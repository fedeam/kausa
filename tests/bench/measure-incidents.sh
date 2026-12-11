#!/bin/bash
# ADR 0028's bars 4, 5 and 8 (docs/adr/0028-incident-resource-and-remediation-report.md,
# "Conditions of acceptance"), measured in a kind cluster with kausa installed by the chart:
# docs/how-to/measure-incidents.md says what each mode needs, takes, creates and prints.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: KAUSA_BENCH_CONTEXT=<context> measure-incidents.sh <mode> --image <repository:tag>
         [--not-kind] [options]
       measure-incidents.sh kind-config

Modes:
  bar4        1,024 failing Deployments among about 10,000 parked Pods: drain time, the
              ReplicaSet gets of the owner lookup and their times (from the API server's audit
              log), the fact queue's length derived from the counters, memory before and at
              the peak, and the watch counters, which must not move
  bar4-slow   bar4 with the first 256 failing Deployments padded to the largest annotation, so
              that their ReplicaSets' gets return 256,000 bytes more (untested hypothesis)
  bar5        1,000 Incidents created as the admin, kausa restarted: the sweep's deleted-by-cap
              count and its time from the started line
  bar8        failing Jobs with distinct fingerprints, one every --interval seconds: Incidents
              created (500 at most), table-full refusals, Detected Events and detected messages
              (to a fake webhook on the host), memory with the table full; then a restart and
              the count after its sweep
  kind-config print a kind cluster configuration that turns on the audit log bar4 reads; it
              holds this checkout's absolute path, so keep it under tests/bench/runs/, which
              git ignores

Options:
  --image I     kausa's image, already loaded into the cluster (kind load docker-image I)
  --not-kind    run against a context that is not a kind cluster (bar5 only)
  --owners N    bar4: failing Deployments (default 1024)
  --pods N      bar4: parked Pods besides them, rounded up to 60 a step (default 10000)
  --seed N      bar5: Incidents to create (default 1000)
  --jobs N      bar8: failing Jobs (default 520)
  --interval S  bar8: seconds between two Jobs (default 6; 520 take 52 minutes)
  --refill      bar8: after the restart, as many Jobs again under new names, then a second
                restart, whose sweep must bring 1,000 Incidents back to 500
  --longest     bar4: the failing Deployments, their namespaces and containers at the longest
                names that still yield Pods (thousands-of-pods.py --longest)
  --set K=V     a chart value for kausa's install, after the mode's own, repeatable (ADR
                0029's bar 3 runs bar4 with its switches on); run.txt records each one
  --notify      bar4: notifications on, in the json format, to the fake endpoint of
                tests/e2e/lib.sh, as bar8 has them (incidents.reportRemediations needs them)

Everything created lives in namespaces named bench0028-*; the run's files go to one directory
under tests/bench/runs/.
EOF
}

MODE=""
IMAGE=""
OWNERS=1024
PODS=10000
SEED=1000
JOBS=520
INTERVAL=6
REFILL=no
NOT_KIND_FLAG=no
SETS=()
LONGEST=()
NOTIFY=no
number() { [[ ${2:-} =~ ^[1-9][0-9]*$ ]] || { echo "$1 needs a positive number" >&2; exit 2; }; }
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --image) IMAGE=${2:-}; shift ;;
    --not-kind) NOT_KIND_FLAG=yes ;;
    --owners) number "$1" "${2:-}"; OWNERS=$2; shift ;;
    --pods) number "$1" "${2:-}"; PODS=$2; shift ;;
    --seed) number "$1" "${2:-}"; SEED=$2; shift ;;
    --jobs) number "$1" "${2:-}"; JOBS=$2; shift ;;
    --interval) number "$1" "${2:-}"; INTERVAL=$2; shift ;;
    --refill) REFILL=yes ;;
    --longest) LONGEST=(--longest) ;;
    --notify) NOTIFY=yes ;;
    --set)
      [[ ${2:-} =~ ^[A-Za-z][A-Za-z0-9.]*=[A-Za-z0-9.-]*$ ]] ||
        { echo "--set takes key=value, a dotted key and a plain value" >&2; exit 2; }
      SETS+=(--set "$2")
      shift
      ;;
    bar4 | bar4-slow | bar5 | bar8 | kind-config)
      [ -z "$MODE" ] || { usage >&2; exit 2; }
      MODE=$1
      ;;
    *) usage >&2; exit 2 ;;
  esac
  shift
done
[ -n "$MODE" ] || { usage >&2; exit 2; }

cd "$(dirname "$0")/../.."

# The audit log's path on the kind node, and where the policy is mounted there.
AUDIT_LOG=/var/log/kubernetes/kube-apiserver-audit.log
POLICY_DIR=/etc/kubernetes/policies

if [ "$MODE" = kind-config ]; then
  # The mount's hostPath is this checkout's absolute path, which names the runner's home: the
  # output is meant for tests/bench/runs/, which git ignores, never for a committed file.
  # kubeadm's ClusterConfiguration v1beta3 takes extraArgs as a map; v1beta4 (Kubernetes 1.31
  # and later) as a list of name and value. Which one kind writes is not checked here: if the
  # cluster does not start, write extraArgs in the other form.
  cat <<EOF
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
    extraMounts:
      - hostPath: $(pwd)/tests/bench/audit-policy.yaml
        containerPath: $POLICY_DIR/audit-policy.yaml
        readOnly: true
    kubeadmConfigPatches:
      - |
        kind: ClusterConfiguration
        apiServer:
          extraArgs:
            - name: audit-policy-file
              value: $POLICY_DIR/audit-policy.yaml
            - name: audit-log-path
              value: $AUDIT_LOG
          extraVolumes:
            - name: audit-policies
              hostPath: $POLICY_DIR
              mountPath: $POLICY_DIR
              readOnly: true
              pathType: DirectoryOrCreate
            - name: audit-logs
              hostPath: /var/log/kubernetes
              mountPath: /var/log/kubernetes
              readOnly: false
              pathType: DirectoryOrCreate
EOF
  exit 0
fi

[ -n "$IMAGE" ] || { echo "--image is required" >&2; exit 2; }
[[ $IMAGE == *:* ]] || { echo "--image takes repository:tag" >&2; exit 2; }

. tests/bench/bench-lib.sh
NOT_KIND=$NOT_KIND_FLAG
trap bench_cleanup EXIT
bench_context
if [ "$ON_KIND" != yes ] && [ "$MODE" != bar5 ]; then
  fail "$MODE reads the kind node through Docker: it runs on kind only"
fi
echo "prefix: every namespace this run creates is named $PREFIX-*"
no_leftovers
bench_run_dir "incidents-$MODE"
for set in ${SETS[@]+"${SETS[@]}"}; do
  [ "$set" = --set ] || echo "chart value: $set" >> "$RUN/run.txt"
done
[ ${#LONGEST[@]} -eq 0 ] || echo "longest names: yes" >> "$RUN/run.txt"
[ "$NOTIFY" = no ] || echo "notifications: json, to the fake endpoint" >> "$RUN/run.txt"
on_exit 'delete_namespaces'

# kausa's ServiceAccount, as the audit log names it.
SA_USER=system:serviceaccount:$NAMESPACE:kausa
# The metrics bar4 and bar8 scrape once a second.
SCRAPED='^kausa_(incidents_total|events_written_total|event_write_errors_total|facts_dropped_total'
SCRAPED=$SCRAPED'|incidents_refused_total|incident_write_errors_total|incidents_deleted_total'
SCRAPED=$SCRAPED'|notifications_total|watch_)'

# The number of Incidents in the namespaces whose names start with $1.
incidents_in() {
  k get incidents.kausa.fedeam.com -A --no-headers 2>/dev/null |
    awk -v p="$1" 'index($1, p) == 1' | wc -l | tr -d ' '
}

# The number of Pods in the namespaces whose names start with $1.
pods_in() {
  k get pods -A --no-headers 2>/dev/null | awk -v p="$1" 'index($1, p) == 1' | wc -l |
    tr -d ' '
}

# Waits up to $1 seconds for the 'incidents swept' line in the log of Pod $2 (pod/<name>),
# saving the log to $3. Prints nothing; returns 1 when the line did not come.
wait_swept() {
  for _ in $(seq 1 "$1"); do
    save_log "$2" "$3"
    [ -n "$(log_time "$3" "incidents swept")" ] && return 0
    sleep 1
  done
  return 1
}

# Prints the sweep figures of the new process, whose log is $1, for line label $2.
sweep_report() {
  local started swept
  started=$(log_time "$1" started)
  swept=$(log_time "$1" "incidents swept")
  if [ -z "$swept" ]; then
    echo "$2: no 'incidents swept' line (the sweep deleted nothing, or did not finish)"
    return 0
  fi
  echo "$2: deleted_by_cap=$(log_field "$1" "incidents swept" deleted_by_cap)" \
    "deleted_by_age=$(log_field "$1" "incidents swept" deleted_by_age)" \
    "sweep_s_from_started=$(seconds_between "$started" "$swept")"
}

bar4() {
  local padded=${1:-0} step deployments expected before_incidents since notify=()
  if [ "$NOTIFY" = yes ]; then
    start_endpoint
    k create namespace "$NAMESPACE" >/dev/null
    # As in bar8: the URL and fake token go from files in WORK into the Secret, never to the
    # output.
    k -n "$NAMESPACE" create secret generic kausa-notify --from-file=url="$WORK/notify-url" \
      --from-file=token="$WORK/notify-token" >/dev/null
    notify=(--set notifications.enabled=true --set notifications.format=json
      --set notifications.existingSecret=kausa-notify --set notifications.tokenKey=token
      --set notifications.allowHttp=true --set notifications.maxPerHour=3600)
  fi
  install_kausa "$IMAGE" --set incidents.enabled=true ${notify[@]+"${notify[@]}"} \
    ${SETS[@]+"${SETS[@]}"}
  # Parked Pods: 20 namespaces of Deployments of 3 replicas, enough of them for PODS.
  step=60
  deployments=$(((PODS + step - 1) / step))
  expected=$((deployments * step))
  echo "creating $expected parked Pods in $PREFIX-parked-*"
  python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX" --parked 20 "$deployments" 3 |
    k create -f - >/dev/null
  for _ in $(seq 1 900); do
    [ "$(pods_in "$PREFIX-parked-")" -ge "$expected" ] && break
    sleep 2
  done
  [ "$(pods_in "$PREFIX-parked-")" -ge "$expected" ] ||
    fail "fewer than $expected parked Pods after 30 minutes"
  # Let kausa's watches take them in before anything is read.
  sleep 60
  kausa_metrics > "$RUN/metrics-before.txt"
  before_incidents=$(metric_sum kausa_incidents_total "$RUN/metrics-before.txt")
  echo "incidents logged before the failing owners: $before_incidents"
  record_memory before "$RUN/memory.txt"
  since=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  scrape_metrics "$RUN/metrics-1hz.txt" "$SCRAPED"
  echo "creating $OWNERS failing Deployments in $PREFIX-failing-* ($padded padded)"
  if [ "$padded" -gt 0 ]; then
    python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX" --failing "$OWNERS" \
      --padded "$padded" ${LONGEST[@]+"${LONGEST[@]}"} | k create -f - >/dev/null
  else
    python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX" --failing "$OWNERS" \
      ${LONGEST[@]+"${LONGEST[@]}"} | k create -f - >/dev/null
  fi
  # Done when every owner was logged as an incident, every fact was handled (Event written,
  # failed or dropped) and every incident was created or refused: at most 40 minutes.
  local done=no incidents handled decided
  for _ in $(seq 1 480); do
    sleep 5
    kausa_metrics > "$WORK/m.txt"
    incidents=$(($(metric_sum kausa_incidents_total "$WORK/m.txt") - before_incidents))
    handled=$(($(metric_sum kausa_events_written_total "$WORK/m.txt" Detected) +
      $(metric_sum kausa_event_write_errors_total "$WORK/m.txt") +
      $(metric_sum kausa_facts_dropped_total "$WORK/m.txt") -
      $(metric_sum kausa_events_written_total "$RUN/metrics-before.txt" Detected) -
      $(metric_sum kausa_event_write_errors_total "$RUN/metrics-before.txt") -
      $(metric_sum kausa_facts_dropped_total "$RUN/metrics-before.txt")))
    decided=$(($(incidents_in "$PREFIX-failing-") +
      $(metric_sum kausa_incidents_refused_total "$WORK/m.txt") +
      $(metric_sum kausa_incident_write_errors_total "$WORK/m.txt")))
    if [ "$incidents" -ge "$OWNERS" ] && [ "$handled" -ge "$OWNERS" ] &&
      [ "$decided" -ge "$OWNERS" ]; then
      done=yes
      break
    fi
  done
  sleep 5
  kausa_metrics > "$RUN/metrics-after.txt"
  record_memory after "$RUN/memory.txt"
  save_log "" "$RUN/kausa.log"
  [ "$done" = yes ] || echo "WARNING: not drained after 40 minutes; the figures are partial"
  if docker exec "$CLUSTER-control-plane" test -f "$AUDIT_LOG"; then
    docker exec "$CLUSTER-control-plane" cat "$AUDIT_LOG" |
      python3 tests/bench/incidents_summary.py audit "$since" "$SA_USER" > "$RUN/audit.jsonl"
  else
    echo "no audit log at $AUDIT_LOG: create the cluster with the configuration of" \
      "'measure-incidents.sh kind-config' to read the gets"
  fi
  python3 tests/bench/incidents_summary.py bar4 "$RUN" "$OWNERS" "$PREFIX-failing-" |
    tee "$RUN/summary.txt"
}

bar5() {
  local before after
  install_kausa "$IMAGE" --set incidents.enabled=true ${SETS[@]+"${SETS[@]}"}
  k create namespace "$PREFIX-seed" >/dev/null
  echo "creating $SEED Incidents in $PREFIX-seed as the admin"
  python3 tests/bench/incidents_summary.py seed tests/golden/incident-create-deployment.json \
    "$PREFIX-seed" "$SEED" | k create -f - >/dev/null
  before=$(incidents_in "$PREFIX-seed")
  echo "Incidents before the restart: $before" | tee "$RUN/summary.txt"
  restart_kausa
  wait_swept 120 "$pod" "$RUN/kausa.log" || true
  sweep_report "$RUN/kausa.log" sweep | tee -a "$RUN/summary.txt"
  kausa_metrics > "$RUN/metrics-after.txt"
  after=$(incidents_in "$PREFIX-seed")
  {
    echo "Incidents after the sweep: $after"
    echo "kausa_incidents_deleted_total{reason=\"cap\"}:" \
      "$(metric_sum kausa_incidents_deleted_total "$RUN/metrics-after.txt" 'reason="cap"')"
    echo "kausa_incident_sweep_errors_total:" \
      "$(metric_sum kausa_incident_sweep_errors_total "$RUN/metrics-after.txt")"
    echo "kausa_watch_relists_total (new process):" \
      "$(metric_sum kausa_watch_relists_total "$RUN/metrics-after.txt")"
  } | tee -a "$RUN/summary.txt"
}

# A Job named $1 in namespace $2 that fails at once with DeadlineExceeded (D008): its Pod asks
# for a node label no node has, and the Job may run for one second.
job_manifest() {
  cat <<EOF
apiVersion: batch/v1
kind: Job
metadata: {name: $1, namespace: $2}
spec:
  activeDeadlineSeconds: 1
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      nodeSelector: {bench.example.com/no-such-node: "true"}
      containers: [{name: app, image: registry.k8s.io/pause:3.10}]
EOF
}

# Creates JOBS Jobs named $1-NNNN in PREFIX-jobs, one every INTERVAL seconds, then waits until
# each one is an incident and the last one's Events are no longer fresh (600 seconds, so that a
# restart detects none of them again). Prints a line labelled $1.
job_phase() {
  local name=$1 start before i incidents
  kausa_metrics > "$RUN/metrics-$name-before.txt"
  before=$(metric_sum kausa_incidents_total "$RUN/metrics-$name-before.txt" D008)
  start=$(date +%s)
  echo "$name: creating $JOBS Jobs, one every $INTERVAL seconds"
  for ((i = 0; i < JOBS; i++)); do
    job_manifest "$(printf '%s-%04d' "$name" "$i")" "$PREFIX-jobs" | k create -f - >/dev/null
    while [ "$(date +%s)" -lt $((start + (i + 1) * INTERVAL)) ]; do sleep 1; done
  done
  echo "$name: last Job created after $(($(date +%s) - start)) seconds"
  for _ in $(seq 1 120); do
    incidents=$(($(metric_now kausa_incidents_total D008) - before))
    [ "$incidents" -ge "$JOBS" ] && break
    sleep 5
  done
  echo "$name: waiting 600 seconds, until the last Job's Events are no longer fresh"
  sleep 600
  kausa_metrics > "$RUN/metrics-$name-after.txt"
}

# Prints the figures of a job phase named $1 against its metrics files.
phase_report() {
  local b=$RUN/metrics-$1-before.txt a=$RUN/metrics-$1-after.txt name series=""
  delta() { echo $(($(metric_sum "$1" "$a" "${2:-}") - $(metric_sum "$1" "$b" "${2:-}"))); }
  echo "$1: D008 incidents=$(delta kausa_incidents_total D008)"
  echo "$1: Incidents in $PREFIX-jobs=$(incidents_in "$PREFIX-jobs")"
  echo "$1: refused table-full=$(delta kausa_incidents_refused_total 'reason="table-full"')" \
    "schema=$(delta kausa_incidents_refused_total 'reason="schema"')" \
    "starting=$(delta kausa_incidents_refused_total 'reason="starting"')" \
    "write_errors=$(delta kausa_incident_write_errors_total)"
  echo "$1: Detected Events written=$(delta kausa_events_written_total Detected)" \
    "event_write_errors=$(delta kausa_event_write_errors_total)" \
    "facts_dropped=$(delta kausa_facts_dropped_total)"
  for name in sent failed dropped capped; do
    series="$series $name=$(delta kausa_notifications_total "outcome=\"$name\"")"
  done
  echo "$1: notifications$series"
  echo "$1: detected messages answered 200 by the webhook, all phases:" \
    "$(python3 tests/bench/incidents_summary.py hooks detected < "$WORK/hooks.jsonl")"
}

bar8() {
  start_endpoint
  k create namespace "$NAMESPACE" >/dev/null
  # The webhook's URL and fake token go from files in WORK into the Secret, never to the output.
  k -n "$NAMESPACE" create secret generic kausa-notify --from-file=url="$WORK/notify-url" \
    --from-file=token="$WORK/notify-token" >/dev/null
  install_kausa "$IMAGE" --set incidents.enabled=true --set notifications.enabled=true \
    --set notifications.format=json --set notifications.existingSecret=kausa-notify \
    --set notifications.tokenKey=token --set notifications.allowHttp=true \
    --set notifications.maxPerHour=3600 ${SETS[@]+"${SETS[@]}"}
  k create namespace "$PREFIX-jobs" >/dev/null
  record_memory idle "$RUN/memory.txt"
  scrape_metrics "$RUN/metrics-1hz.txt" "$SCRAPED"
  job_phase job
  record_memory table-full "$RUN/memory.txt"
  phase_report job | tee "$RUN/summary.txt"
  save_log "" "$RUN/kausa-1.log"
  restart_kausa
  sleep 60
  save_log "$pod" "$RUN/kausa-2.log"
  sweep_report "$RUN/kausa-2.log" "restart 1 sweep" | tee -a "$RUN/summary.txt"
  echo "restart 1: Incidents in $PREFIX-jobs after its sweep: $(incidents_in "$PREFIX-jobs")" |
    tee -a "$RUN/summary.txt"
  [ "$REFILL" = yes ] || return 0
  job_phase job2
  phase_report job2 | tee -a "$RUN/summary.txt"
  save_log "$pod" "$RUN/kausa-2.log"
  # The process of restart 1 sweeps again an hour after its start. When that sweep comes
  # before restart 2, it is the one that brings 1,000 Incidents back to 500, and restart 2's
  # finds none to delete: its last 'incidents swept' line, with its seconds from the start.
  python3 -c '
import json, sys
last = None
for line in open(sys.argv[1]):
    try:
        entry = json.loads(line)
    except ValueError:
        continue
    if isinstance(entry, dict) and entry.get("msg") == "incidents swept":
        last = entry
if last:
    print(last.get("ts", ""), last.get("deleted_by_cap", ""), last.get("deleted_by_age", ""))
' "$RUN/kausa-2.log" | while read -r ts cap age; do
    echo "restart 1 process, its last sweep before restart 2: deleted_by_cap=$cap" \
      "deleted_by_age=$age" \
      "s_from_started=$(seconds_between "$(log_time "$RUN/kausa-2.log" started)" "$ts")"
  done | tee -a "$RUN/summary.txt"
  restart_kausa
  wait_swept 120 "$pod" "$RUN/kausa-3.log" || true
  sweep_report "$RUN/kausa-3.log" "restart 2 sweep" | tee -a "$RUN/summary.txt"
  echo "restart 2: Incidents in $PREFIX-jobs after its sweep: $(incidents_in "$PREFIX-jobs")" |
    tee -a "$RUN/summary.txt"
}

case $MODE in
  bar4) bar4 0 ;;
  bar4-slow) bar4 256 ;;
  bar5) bar5 ;;
  bar8) bar8 ;;
esac
