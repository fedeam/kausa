#!/bin/bash
# The scale measurement (docs/research/2026-10-28-thousands-of-pods.md, and the list pages of
# docs/research/2026-11-02-list-pages.md), and the idle memory of ADR 0028's bar 1
# (docs/how-to/measure-incidents.md). macOS only: the peak comes from /usr/bin/time -l.
#
# It runs kausa through a logging kubectl proxy against the cluster of context
# KAUSA_BENCH_CONTEXT, and reports time to ready, the slowest /healthz answer while starting,
# owner lookups made, resident memory once ready, peak resident memory from start to stop
# (peak_rss_kib), and the list requests made (list_requests: GETs with limit=, one per page).
# With --configs it does so three times, with kausa's defaults, with --incidents and with the
# report of kurita's remediations, one line each, labelled <label>-defaults, <label>-incidents
# and <label>-report. The files of a run go to one directory under tests/bench/runs/.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: KAUSA_BENCH_CONTEXT=<context> measure-start.sh [--not-kind] [--configs] <kausa> <label>

  <kausa>     the kausa binary built for this host
  <label>     the label of the printed line (with --configs, its prefix)
  --configs   measure three configurations: the defaults, --incidents, and --incidents with
              --report-remediations. It creates the Incident CustomResourceDefinition and
              deletes it on exit, and refuses to start when the cluster already has it or with
              --not-kind: kausa with --incidents sweeps every Incident in the cluster and writes
              Events and Incidents wherever Pods fail. Use a kind cluster kept for the bench.
  --not-kind  run against a context that is not a kind cluster (not with --configs)

Refuses to start when anything listens on 127.0.0.1:18010 (the proxy) or 127.0.0.1:19095
(kausa's metrics).

Prints, per configuration, one line:
  <label>: ready_s=.. max_healthz_s=.. replicaset_lookups=.. rss_kib=.. peak_rss_kib=..
  list_requests=..
EOF
}

CONFIGS=no
ARGS=()
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --configs) CONFIGS=yes ;;
    --not-kind) NOT_KIND_FLAG=yes ;;
    -*) usage >&2; exit 2 ;;
    *) ARGS+=("$1") ;;
  esac
  shift
done
[ ${#ARGS[@]} = 2 ] || { usage >&2; exit 2; }
BIN=${ARGS[0]}
LABEL=${ARGS[1]}
[ -x "$BIN" ] || { echo "not an executable: $BIN" >&2; exit 2; }
BIN=$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")
if [ "$CONFIGS" = yes ] && [ "${NOT_KIND_FLAG:-no}" = yes ]; then
  echo "--configs runs kausa with --incidents: it refuses --not-kind" >&2
  exit 2
fi

cd "$(dirname "$0")/../.."
. tests/bench/bench-lib.sh
NOT_KIND=${NOT_KIND_FLAG:-no}
trap bench_cleanup EXIT
bench_context
bench_run_dir start
D=$RUN

# A webhook URL that nobody answers: the report needs one, and an idle kausa sends nothing.
printf '%s' 'http://127.0.0.1:9/' > "$WORK/notify-url"

PROXY_PORT=18010
METRICS_PORT=19095
# Whether anything listens on 127.0.0.1:$1.
listening() {
  python3 -c 'import socket, sys
s = socket.socket()
s.settimeout(1)
sys.exit(0 if s.connect_ex(("127.0.0.1", int(sys.argv[1]))) == 0 else 1)' "$1"
}
# Refuses a port that is taken: kausa would talk to, or be read from, another program.
free_port() {
  if listening "$1"; then
    fail "something already listens on 127.0.0.1:$1; stop it, then run this script again"
  fi
}
free_port "$PROXY_PORT"
free_port "$METRICS_PORT"

# The processes of the measurement under way, stopped on exit only while measure() has not
# reaped them: a reaped process's PID may belong to another process by then.
PROXY=""
T=""
K=""
stop_measure() {
  [ -z "$K" ] || kill "$K" 2>/dev/null
  [ -z "$T" ] || kill "$T" 2>/dev/null
  [ -z "$PROXY" ] || kill "$PROXY" 2>/dev/null
}
on_exit stop_measure

INCIDENT_CRD=incidents.kausa.fedeam.com
if [ "$CONFIGS" = yes ]; then
  if k get crd "$INCIDENT_CRD" >/dev/null 2>&1; then
    fail "the CustomResourceDefinition $INCIDENT_CRD exists: kausa with --incidents would" \
      "sweep Incidents this run did not create. Use a kind cluster kept for the bench"
  fi
  h template kausa charts/kausa --show-only templates/incident-crd.yaml \
    --kube-version "$SERVER_VERSION" \
    --set incidents.enabled=true --set rbac.scope=cluster > "$WORK/incident-crd.yaml"
  k create -f "$WORK/incident-crd.yaml" >/dev/null
  on_exit "k delete crd $INCIDENT_CRD --wait=true >/dev/null"
  k wait --for condition=Established --timeout 60s "crd/$INCIDENT_CRD" >/dev/null
  echo "created the CustomResourceDefinition $INCIDENT_CRD for this run"
fi

# Measures kausa run with the flags after $1, the line's label.
measure() {
  local label=$1
  shift
  free_port "$PROXY_PORT"
  free_port "$METRICS_PORT"
  kubectl --context "$CONTEXT" proxy --port="$PROXY_PORT" -v=6 > "$D/proxy-$label.log" 2>&1 &
  PROXY=$!
  # The proxy, and no other program, must answer before kausa is pointed at it.
  for _ in $(seq 1 20); do
    kill -0 "$PROXY" 2>/dev/null || fail "kubectl proxy exited; see $D/proxy-$label.log"
    [ "$(curl -s -m 2 -o /dev/null -w '%{http_code}' "127.0.0.1:$PROXY_PORT/version" ||
      true)" = 200 ] && break
    sleep 0.5
  done
  kill -0 "$PROXY" 2>/dev/null || fail "kubectl proxy exited; see $D/proxy-$label.log"
  [ "$(curl -s -m 2 -o /dev/null -w '%{http_code}' "127.0.0.1:$PROXY_PORT/version" ||
    true)" = 200 ] || fail "kubectl proxy does not answer on 127.0.0.1:$PROXY_PORT"
  printf '%s\n' 'apiVersion: v1' 'kind: Config' \
    "clusters: [{name: p, cluster: {server: \"http://127.0.0.1:$PROXY_PORT\"}}]" \
    'users: [{name: n, user: {}}]' 'contexts: [{name: p, context: {cluster: p, user: n}}]' \
    'current-context: p' > "$WORK/kc-proxy"
  START=$(python3 -c 'import time;print(time.time())')
  # time writes the child's rusage to its own file when the child exits; on macOS the maximum
  # resident set size is in bytes.
  KUBECONFIG=$WORK/kc-proxy /usr/bin/time -l -o "$D/time-$label.txt" "$BIN" run \
    --metrics-address "127.0.0.1:$METRICS_PORT" "$@" > "$D/kausa-$label.jsonl" 2>&1 &
  T=$!
  K=""
  while [ -z "$K" ]; do
    sleep 0.05
    K=$(pgrep -P "$T" || true)
    kill -0 "$T" 2>/dev/null || fail "kausa exited; see $D/kausa-$label.jsonl"
  done
  MAXLAT=0
  READY=""
  for _ in $(seq 1 1200); do
    t=$(curl -s -o /dev/null -m 5 -w '%{time_total}' "127.0.0.1:$METRICS_PORT/healthz" \
      2>/dev/null || echo 0)
    MAXLAT=$(python3 -c "print(max($MAXLAT, float('$t' or 0)))")
    if [ -z "$READY" ] &&
      [ "$(curl -s -m 5 -o /dev/null -w '%{http_code}' "127.0.0.1:$METRICS_PORT/readyz" ||
        true)" = 200 ]
    then
      READY=$(python3 -c "import time;print(round(time.time()-$START,2))")
      sleep 3
      break
    fi
    sleep 0.05
  done
  RSS=$(ps -o rss= -p "$K" | tr -d ' ')
  LOOKUPS=$(grep -c -E 'GET .*/apis/apps/v1/namespaces/[^/]+/replicasets/' \
    "$D/proxy-$label.log" || true)
  # The proxy logs each request it forwards, with its query, in one of two formats by kubectl
  # version.
  LISTS=$(grep -c -E '(verb="GET" url=|\] GET )[^ ]*limit=' "$D/proxy-$label.log" || true)
  # Stop kausa itself, not only the time wrapper, so that time reports its rusage and exits.
  kill "$K" 2>/dev/null || true
  wait "$T" 2>/dev/null || true
  kill "$PROXY" 2>/dev/null || true
  wait "$PROXY" 2>/dev/null || true
  # Reaped: stop_measure must not kill these PIDs again.
  K=""
  T=""
  PROXY=""
  PEAK=$(awk '/maximum resident set size/ {print int($1 / 1024)}' "$D/time-$label.txt")
  echo "$label: ready_s=$READY max_healthz_s=$MAXLAT replicaset_lookups=$LOOKUPS" \
    "rss_kib=$RSS peak_rss_kib=$PEAK list_requests=$LISTS" | tee -a "$D/summary.txt"
}

if [ "$CONFIGS" = no ]; then
  measure "$LABEL"
else
  measure "$LABEL-defaults"
  measure "$LABEL-incidents" --incidents
  measure "$LABEL-report" --incidents --report-remediations \
    --notify-url-file "$WORK/notify-url" --notify-allow-http
fi
