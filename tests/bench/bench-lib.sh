# shellcheck shell=bash disable=SC2034
# The helpers of the measurement scripts of ADR 0028 (docs/how-to/measure-incidents.md) and ADR
# 0029 (docs/how-to/measure-ends.md): sourced from the repository root by measure-start.sh,
# measure-incidents.sh, measure-cel-cost.sh, probe-api.sh and measure-ends.sh, never run. It
# sources tests/e2e/lib.sh for k, h, fail, start_endpoint, the readers of kausa's log and metrics
# and restart_kausa, and replaces what does not fit a measurement: the context comes from
# KAUSA_BENCH_CONTEXT and never from the kubeconfig's current context, everything created lives in
# namespaces named PREFIX-*, and the cleanup removes what the script created instead of deleting
# the cluster.

. tests/e2e/lib.sh

# Every namespace a script creates starts with this prefix and a dash.
PREFIX=bench0028
NAMESPACE=$PREFIX-kausa
RELEASE=kausa
REPLICAS=1
# Pass --not-kind to run against a cluster that is not kind (the oldest k3s of bar 7, a test
# cluster on Raspberry Pis); the steps that read the kind node through Docker are then skipped.
NOT_KIND=no
ON_KIND=no
# Commands run on exit, last registered first.
CLEANUPS=()

# Registers a command line to run on exit, also on failure.
on_exit() { CLEANUPS+=("$1"); }

bench_cleanup() {
  status=$?
  set +e
  local i
  for ((i = ${#CLEANUPS[@]} - 1; i >= 0; i--)); do
    eval "${CLEANUPS[i]}"
  done
  [ -n "${ENDPOINT_PID:-}" ] && kill "$ENDPOINT_PID" 2>/dev/null
  rm -rf "$WORK"
  exit "$status"
}

# Checks KAUSA_BENCH_CONTEXT and sets CONTEXT and CLUSTER from it. Without --not-kind the context
# must be named kind-<cluster>, kind must list <cluster>, and the context's server must be the one
# kind gives for <cluster>: a context renamed kind-* that points elsewhere is refused.
bench_context() {
  [ -n "${KAUSA_BENCH_CONTEXT:-}" ] ||
    fail "set KAUSA_BENCH_CONTEXT to the kubeconfig context to use; no default is taken"
  CONTEXT=$KAUSA_BENCH_CONTEXT
  CLUSTER=${CONTEXT#kind-}
  if [ "$NOT_KIND" = yes ]; then
    echo "context: not checked to be kind (--not-kind)"
    return 0
  fi
  case $CONTEXT in
    kind-*) ;;
    *) fail "context $CONTEXT is not named kind-<cluster>; pass --not-kind to use it anyway" ;;
  esac
  command -v kind >/dev/null || fail "kind is not installed; pass --not-kind to run without it"
  kind get clusters 2>/dev/null | grep -qxF -- "$CLUSTER" ||
    fail "kind lists no cluster $CLUSTER; pass --not-kind to use $CONTEXT anyway"
  local server kind_server
  server=$(k config view --minify -o jsonpath='{.clusters[0].cluster.server}')
  # Only the server line of kind's kubeconfig is kept; the rest holds credentials.
  kind_server=$(kind get kubeconfig --name "$CLUSTER" 2>/dev/null |
    awk '$1 == "server:" { print $2; exit }')
  [ -n "$server" ] && [ "$server" = "$kind_server" ] ||
    fail "the server of context $CONTEXT is not the one kind gives for cluster $CLUSTER;" \
      "pass --not-kind to use $CONTEXT anyway"
  ON_KIND=yes
}

# Refuses to start while a namespace of PREFIX is left from an earlier run.
no_leftovers() {
  left=$(k get namespaces -o name | grep -c "^namespace/$PREFIX-" || true)
  [ "$left" = 0 ] ||
    fail "$left namespaces named $PREFIX-* exist: remove them, or the leftovers of a failed run"
}

# Deletes every namespace named PREFIX-*, waiting at most 300 seconds.
delete_namespaces() {
  local names=()
  # A namespace's name holds no space, so one name per line is one word.
  read -r -d '' -a names < <(k get namespaces -o name | grep "^namespace/$PREFIX-") || true
  [ ${#names[@]} -gt 0 ] || return 0
  k delete --wait=true --timeout=300s "${names[@]}" >/dev/null ||
    echo "WARNING: namespaces named $PREFIX-* are still terminating" >&2
}

# Creates the run's output directory, RUN, under tests/bench/runs/: named after the date, the
# script ($1), the commit and the API server's version, which run.txt also holds. git ignores it.
# The ADR's number in the name is BENCH_ADR's, 0028 when unset.
# The version stays in SERVER_VERSION, for the chart's renders: helm template does not ask the
# cluster, and a Helm whose default is below the chart's kubeVersion refuses to render.
bench_run_dir() {
  local commit version date
  commit=$(git rev-parse --short=12 HEAD)
  version=$(k version -o json | python3 -c \
    'import json, sys; print(json.load(sys.stdin)["serverVersion"]["gitVersion"])')
  SERVER_VERSION=$version
  date=$(date -u +%Y-%m-%d)
  RUN=tests/bench/runs/$date-${BENCH_ADR:-0028}-$1-$commit-$version-$(date -u +%H%M%S)
  mkdir -p "$RUN"
  {
    echo "script: $1"
    echo "commit: $(git rev-parse HEAD)"
    git diff --quiet HEAD -- || echo "worktree: modified"
    echo "date: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "server: $version"
    echo "kind: $ON_KIND"
  } > "$RUN/run.txt"
  echo "output: $RUN"
}

# Installs the chart as RELEASE in NAMESPACE with image $1 (repository:tag, already loaded into
# the cluster's nodes) and the extra helm arguments after it, and waits for kausa to be Ready.
install_kausa() {
  local image=$1
  shift
  # Registered first, so that an install that fails halfway is removed too; with no release the
  # uninstall fails, and the cleanup goes on.
  on_exit "h uninstall $RELEASE -n $NAMESPACE --wait --timeout 300s >/dev/null 2>&1"
  # Registered after the uninstall, so it runs before it: a run that fails, an install that does
  # not get ready included, keeps kausa's log, the only record of why. A mode's own logs are saved
  # by name; this file is only written on a failing exit, by the last install to have a log.
  on_exit 'save_log_on_failure'
  h install "$RELEASE" charts/kausa -n "$NAMESPACE" --create-namespace \
    --set rbac.scope=cluster \
    --set image.repository="${image%:*}" --set image.tag="${image##*:}" \
    --set image.pullPolicy=Never "$@" >/dev/null
  k -n "$NAMESPACE" rollout status deploy/kausa --timeout 180s >/dev/null
  wait_ready
}

# Waits up to 180 seconds for kausa's /readyz to answer 200.
wait_ready() {
  local pod
  for _ in $(seq 1 180); do
    pod=$(kausa_pods | head -n 1)
    if [ -n "$pod" ] && pod_get "$pod" readyz >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  fail "kausa did not become ready within 180 seconds"
}

# The one kausa Pod's name.
kausa_pod() { kausa_pods | head -n 1; }

# The sum of every series of metric $1 in the metrics file $2 whose labels contain $3 (all of
# them when $3 is empty): 0 when none.
metric_sum() {
  awk -v name="$1" -v labels="${3:-}" '
    $1 == name || index($1, name "{") == 1 {
      if (labels == "" || index($1, labels) > 0) sum += $2
    }
    END { printf "%d\n", sum + 0 }' "$2"
}

# The sum of metric $1's series whose labels contain $2 in kausa's metrics now.
metric_now() {
  kausa_metrics > "$WORK/metrics-now.txt"
  metric_sum "$1" "$WORK/metrics-now.txt" "${2:-}"
}

# Writes kausa's metrics once a second, each line prefixed with the Unix time of its scrape, to
# $1, until the script exits. The metrics kept are those named by the pattern $2.
scrape_metrics() {
  local out=$1 pattern=$2
  (
    while :; do
      now=$(date +%s)
      kausa_metrics 2>/dev/null | awk -v t="$now" -v p="$pattern" '$1 ~ p { print t, $0 }'
      sleep 1
    done
  ) >> "$out" &
  SCRAPER_PID=$!
  on_exit "kill $SCRAPER_PID 2>/dev/null"
}

# Writes VmRSS and VmHWM, in KiB, of kausa in its Pod as read on the kind node, as one line
# "label rss_kib=N hwm_kib=N" appended to $2 and printed. Skipped off kind.
record_memory() {
  local label=$1 out=$2 pod pid line
  if [ "$ON_KIND" != yes ]; then
    echo "$label rss_kib=not-read hwm_kib=not-read (not kind)" | tee -a "$out"
    return 0
  fi
  pod=$(kausa_pod)
  pid=$(node_pids "$pod" | head -n 1)
  [ -n "$pid" ] || fail "no process of Pod $pod on the node $CLUSTER-control-plane"
  line=$(docker exec "$CLUSTER-control-plane" sh -c \
    'awk "/^VmRSS:/ { r = \$2 } /^VmHWM:/ { h = \$2 } END { print r, h }" /proc/"$1"/status' \
    sh "$pid")
  echo "$label rss_kib=${line% *} hwm_kib=${line#* }" | tee -a "$out"
}

# Saves kausa's log, from the Pod named $1 (pod/<name>) or the Deployment, to $2.
save_log() { k -n "$NAMESPACE" logs "${1:-deploy/kausa}" > "$2"; }

# On a failing exit ($status, set by bench_cleanup), saves kausa's log to kausa-at-exit.log in the
# run's directory, unless an earlier call already did.
save_log_on_failure() {
  [ "${status:-0}" -ne 0 ] && [ -n "${RUN:-}" ] && [ -d "$RUN" ] || return 0
  [ -s "$RUN/kausa-at-exit.log" ] || save_log "" "$RUN/kausa-at-exit.log" 2>/dev/null
}

# The time (RFC 3339) of the first line of kausa's log $1 whose msg is $2, or of the last one when
# $3 is "last"; empty when there is none.
log_time() {
  python3 -c '
import json, sys
found = []
for line in open(sys.argv[1]):
    try:
        entry = json.loads(line)
    except ValueError:
        continue
    if isinstance(entry, dict) and entry.get("msg") == sys.argv[2]:
        found.append(entry.get("ts") or entry.get("timestamp") or entry.get("time") or "")
if found:
    print(found[-1] if sys.argv[3:] == ["last"] else found[0])
' "$@"
}

# The value of field $3 of the first line of kausa's log $1 whose msg is $2.
log_field() {
  python3 -c '
import json, sys
for line in open(sys.argv[1]):
    try:
        entry = json.loads(line)
    except ValueError:
        continue
    if isinstance(entry, dict) and entry.get("msg") == sys.argv[2]:
        print(entry.get(sys.argv[3], ""))
        break
' "$@"
}

# Seconds from RFC 3339 time $1 to RFC 3339 time $2, to the millisecond.
seconds_between() {
  python3 -c '
import datetime as d, sys
def t(s):
    s = s.replace("Z", "+00:00")
    if "." in s:
        head, tail = s.split(".", 1)
        digits = tail[:len(tail) - len(tail.lstrip("0123456789"))]
        zone = tail[len(digits):]
        s = head + "." + (digits + "000000")[:6] + zone
    return d.datetime.fromisoformat(s)
print(round((t(sys.argv[2]) - t(sys.argv[1])).total_seconds(), 3))
' "$1" "$2"
}
