#!/bin/bash
# ADR 0029's bars 1 and 3 to 10 and 12 (docs/adr/0029-incident-end-report.md, "Conditions of
# acceptance"), measured in a kind cluster: docs/how-to/measure-ends.md says what each mode needs,
# creates and prints, and which scripts cover bars 2 and 11. Every mode ends with one PASS or
# FAIL line per clause of its bar, worded as the bar is, from tests/bench/ends_summary.py.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: KAUSA_BENCH_CONTEXT=<context> measure-ends.sh <mode> [--image <repository:tag>]
         [--tools-image <repository:tag>] [options]
       measure-ends.sh kind-config

Modes:
  bar1        every 0029 switch off: one scenario (two unschedulable Deployments, one named by
              a Pod of another namespace, one Remediation) run by --previous-image and by
              --image with this chart, their logs, Events, messages and /metrics compared after
              the normalisation the how-to lists; then by --count-image with --count-chart, the
              count of the shared owner's Pods before the correction
  bar3        measure-incidents.sh bar4 with the switches on and the longest names: the fact
              queue's length, derived, and the memory the burst added
  bar4        the table at --checks Incidents, each with a pending rollout-undo check, at the
              longest names in 32 listed namespaces, the most kausa accepts, with reportEnd off
              and then on in one install: the memory each phase's table added, and the
              difference
  bar5        about 10,000 parked Pods and 500 failing Deployments, 500 rollout-undo
              Remediations created at once, kausa stopped once for 15 seconds: the ticks their
              acceptances spread over (from their creates in the audit log), the tick gauges,
              the read slot's gets (from the audit log too), r per tick, memory
  bar5-held   kausa on the host (--binary) behind a proxy that holds every ReplicaSet get from
              the acceptance on --holds seconds; 32 checks of 4 ReplicaSets each awaiting their
              baselines: the tick gauges, the gets per name, the baselines; then 64 checks held
              4 seconds: the checks whose baselines are not taken in 900 seconds
  bar5-peak   3 checks whose ReplicaSets carry about --peak-bytes of metadata: peak memory
              against the chart's limit
  bar6        500 Incidents closing within one minute, with reportEnd off and then on
  bar7        the acting rows, W at --window: D001 undone, left alone and undone before its
              Remediation; D003 by a rollout and by an in-place resize; D002; D014; scaled to 0;
              D009; D008; D011
  bar8        a revoked Pods permission in a listed namespace, with open D001, D005, D006, D007
              and D010 incidents and a pending check
  bar9        killing the leader of two replicas during an open D001 with a pending check
  bar10       31 acting Remediations within an hour, one a minute, against a bound of 30
  bar12       a Pod in another namespace whose controller ownerReference names a Deployment of
              an Incident
  kind-config print the kind cluster configuration that turns on the audit log bar5 reads (the
              one of measure-incidents.sh); keep it under tests/bench/runs/, which git ignores

Options:
  --image I        kausa's image, loaded into the cluster (every mode but bar5-held)
  --tools-image I  an image with sh, sleep, tail and dd, loaded into the cluster (bar7, bar8,
                   bar9, bar10, bar12)
  --binary PATH    bar5-held: kausa's release binary (default target/release/kausa)
  --pods N         bar5: parked Pods, rounded up to 60 a step (default 10000)
  --checks N       bar4, bar5: failing Deployments and Remediations, at most 500
                   (default 500)
  --previous-image R:T  bar1: the previous release's image, run with this chart
  --count-image R:T     bar1: a release without the correction of Pods now
  --count-chart DIR     bar1: that release's chart
  --window M       the outcome window in minutes, 20 to 360 (default 20)
  --holds "S ..."  bar5-held: the seconds each run holds the gets, 1 to 60 (default "2 3 4 6")
  --peak-bytes N   bar5-peak: the metadata bytes each ReplicaSet is padded to (default 1500000)
  --cpu-limit C    bar5: kausa's CPU limit instead of the chart's, to tell throttling from work;
                   a diagnostic, not the bar's result

Everything created lives in namespaces named bench0029-*, besides the CustomResourceDefinitions
and the RuntimeClass a mode creates when absent, which it deletes on exit; the run's files go to
one directory under tests/bench/runs/.
EOF
}

MODE=""
IMAGE=""
TOOLS=""
PREVIOUS=""
COUNT_IMAGE=""
COUNT_CHART=""
BINARY=target/release/kausa
PODS=10000
CHECKS=500
WINDOW=20
HOLDS="2 3 4 6"
PEAK_BYTES=1500000
CPU_LIMIT=""
number() { [[ ${2:-} =~ ^[1-9][0-9]*$ ]] || { echo "$1 needs a positive number" >&2; exit 2; }; }
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --image) IMAGE=${2:-}; shift ;;
    --tools-image) TOOLS=${2:-}; shift ;;
    --previous-image) PREVIOUS=${2:-}; shift ;;
    --count-image) COUNT_IMAGE=${2:-}; shift ;;
    --count-chart) COUNT_CHART=${2:-}; shift ;;
    --binary) BINARY=${2:-}; shift ;;
    --pods) number "$1" "${2:-}"; PODS=$2; shift ;;
    --checks) number "$1" "${2:-}"; CHECKS=$2; shift ;;
    --window) number "$1" "${2:-}"; WINDOW=$2; shift ;;
    --holds) HOLDS=${2:-}; shift ;;
    --peak-bytes) number "$1" "${2:-}"; PEAK_BYTES=$2; shift ;;
    --cpu-limit) CPU_LIMIT=${2:-}; shift ;;
    bar1 | bar3 | bar4 | bar5 | bar5-held | bar5-peak | bar6 | bar7 | bar8 | bar9 | bar10 | bar12 \
      | kind-config)
      [ -z "$MODE" ] || { usage >&2; exit 2; }
      MODE=$1
      ;;
    *) usage >&2; exit 2 ;;
  esac
  shift
done
[ -n "$MODE" ] || { usage >&2; exit 2; }
[ "$CHECKS" -le 500 ] || { echo "--checks takes at most 500, the table's size" >&2; exit 2; }
[ "$WINDOW" -ge 20 ] && [ "$WINDOW" -le 360 ] ||
  { echo "--window takes 20 to 360 minutes" >&2; exit 2; }
for hold in $HOLDS; do
  [[ $hold =~ ^[1-9][0-9]?$ ]] && [ "$hold" -le 60 ] ||
    { echo "--holds takes whole seconds, 1 to 60" >&2; exit 2; }
done
[ -n "$HOLDS" ] || { echo "--holds takes at least one number" >&2; exit 2; }
[ -z "$CPU_LIMIT" ] || [[ $CPU_LIMIT =~ ^[1-9][0-9]*m?$ ]] ||
  { echo "--cpu-limit takes a CPU quantity, such as 1 or 500m" >&2; exit 2; }

cd "$(dirname "$0")/../.."

if [ "$MODE" = kind-config ]; then
  exec tests/bench/measure-incidents.sh kind-config
fi

if [ "$MODE" != bar5-held ]; then
  [ -n "$IMAGE" ] || { echo "--image is required" >&2; exit 2; }
  [[ $IMAGE == *:* ]] || { echo "--image takes repository:tag" >&2; exit 2; }
fi
case $MODE in
  bar7 | bar8 | bar9 | bar10 | bar12)
    [ -n "$TOOLS" ] || { echo "--tools-image is required by $MODE" >&2; exit 2; }
    [[ $TOOLS == *:* ]] || { echo "--tools-image takes repository:tag" >&2; exit 2; }
    ;;
esac
if [ "$MODE" = bar1 ]; then
  for image in "$PREVIOUS" "$COUNT_IMAGE"; do
    [[ $image == *:* ]] ||
      { echo "bar1 needs --previous-image and --count-image, as repository:tag" >&2; exit 2; }
  done
  [ -f "$COUNT_CHART/Chart.yaml" ] || { echo "bar1 needs --count-chart, a chart" >&2; exit 2; }
fi
if [ "$MODE" = bar5-held ]; then
  [ -x "$BINARY" ] || { echo "no executable kausa at $BINARY" >&2; exit 2; }
fi

. tests/bench/bench-lib.sh
PREFIX=bench0029
NAMESPACE=$PREFIX-kausa
BENCH_ADR=0029
trap bench_cleanup EXIT
bench_context
[ "$ON_KIND" = yes ] || fail "$MODE reads the kind node through Docker: it runs on kind only"
echo "prefix: every namespace this run creates is named $PREFIX-*"
no_leftovers
bench_run_dir "ends-$MODE"
on_exit 'delete_namespaces'
# Runs before the namespaces are deleted: the Pods and ReplicaSets some modes hold by a
# finalizer would keep them terminating.
on_exit 'release_finalizers'

AUDIT_LOG=/var/log/kubernetes/kube-apiserver-audit.log
SA_USER=system:serviceaccount:$NAMESPACE:kausa
INCIDENTS=incidents.kausa.fedeam.com
REMEDIATIONS=remediations.kurita.fedeam.com
SUMMARY="python3 -I tests/bench/ends_summary.py"
GOOD='["sleep", "3600"]'
# Pods that no node is ever chosen for name it, so it is never pulled.
PAUSE=registry.k8s.io/pause:3.10
BAD='["sh", "-c", "exit 1"]'
# The end report's own metrics and those its bars read, scraped once a second.
SCRAPED='^kausa_(tick_last_|incident_ends|end_notifications|notifications_total|watch_|records)'

# Removes the finalizers this script gives Pods and ReplicaSets in PREFIX-* namespaces, after
# scaling their Deployments to 0 so that none is created again.
release_finalizers() {
  k get pods,replicasets -A -o json 2>/dev/null | python3 -I -c '
import json, sys
prefix = sys.argv[1]
for item in json.load(sys.stdin)["items"]:
    meta = item["metadata"]
    if meta["namespace"].startswith(prefix) and meta.get("finalizers"):
        print(meta["namespace"], item["kind"].lower() + "/" + meta["name"])
' "$PREFIX-" > "$WORK/held.txt" || return 0
  local ns object
  awk '{ print $1 }' "$WORK/held.txt" | sort -u | while read -r ns; do
    k -n "$ns" scale deploy --all --replicas=0 >/dev/null 2>&1
  done
  while read -r ns object; do
    k -n "$ns" patch "$object" --type=merge -p '{"metadata":{"finalizers":null}}' \
      >/dev/null 2>&1
  done < "$WORK/held.txt"
}

# Creates a cluster-scoped object from stdin when absent, and deletes it on exit only then.
create_owned() {
  local kind=$1 name=$2
  if ! k get "$kind" "$name" >/dev/null 2>&1; then
    k create -f - >/dev/null
    on_exit "k delete $kind $name --wait=false >/dev/null 2>&1"
  else
    cat >/dev/null
  fi
}

# kurita's Remediation CRD (the fixture of tests/e2e/run.sh) and kausa's Incident CRD from the
# chart, for a kausa the chart does not install.
remediation_crd() {
  create_owned crd "$REMEDIATIONS" < tests/e2e/fixtures/kurita-remediation-crd.yaml
  k wait --for condition=established --timeout=60s "crd/$REMEDIATIONS" >/dev/null
}
incident_crd() {
  # The chart renders nothing without rbac.scope; only the CRD is kept.
  h template "$RELEASE" charts/kausa --kube-version "$SERVER_VERSION" --set rbac.scope=cluster \
    --set incidents.enabled=true --show-only templates/incident-crd.yaml |
    create_owned crd "$INCIDENTS"
  k wait --for condition=established --timeout=60s "crd/$INCIDENTS" >/dev/null
}

# Installs kausa with the end report, the remediation report and a webhook (the fake endpoint
# of tests/e2e/lib.sh, on the host), and the helm arguments given; later ones override.
ends_install() { ends_install_with "$IMAGE" "$@"; }
ends_install_with() {
  local image=$1
  shift
  start_endpoint
  k create namespace "$NAMESPACE" >/dev/null
  # The webhook's URL and fake token go from files in WORK into the Secret, never to the output.
  k -n "$NAMESPACE" create secret generic kausa-notify --from-file=url="$WORK/notify-url" \
    --from-file=token="$WORK/notify-token" >/dev/null
  remediation_crd
  install_kausa "$image" "${ENDS_VALUES[@]}" "$@"
}
# The values of ends_install, for every mode that installs with it; bar1 also installs its
# current phase with them through install_kausa.
ENDS_VALUES=(--set incidents.enabled=true --set incidents.reportRemediations=true
  --set incidents.reportEnd=true --set incidents.outcomeWindowMinutes="$WINDOW"
  --set notifications.enabled=true --set notifications.format=json
  --set notifications.existingSecret=kausa-notify --set notifications.tokenKey=token
  --set notifications.allowHttp=true --set notifications.maxPerHour=3600)

# The number of Incidents in the namespaces whose names start with $1.
incidents_in() {
  k get "$INCIDENTS" -A --no-headers 2>/dev/null | awk -v p="$1" 'index($1, p) == 1' | wc -l |
    tr -d ' '
}

# Waits up to $3 seconds for $2 Incidents in the namespaces named $1*; returns 1 otherwise.
wait_incidents() {
  local deadline=$((SECONDS + $3))
  until [ "$(incidents_in "$1")" -ge "$2" ]; do
    [ "$SECONDS" -lt "$deadline" ] || return 1
    sleep 5
  done
}

# Writes, as the admin (the test principal of 0028's scripts), one Remediation proposing $2 for
# each Incident in the namespaces named $1*, with the options of ends_summary.py after them.
remediate() {
  local prefix=$1 action=$2
  shift 2
  k get "$INCIDENTS" -A -o json |
    $SUMMARY remediations "$prefix" "$action" "$(utc_now)" "$@" | k create -f - >/dev/null
}

# Returns once kausa_tick_last_start_timestamp_seconds changes, as a tick starts; fails after
# 30 seconds.
wait_tick_start() {
  local first
  first=$(metric_now kausa_tick_last_start_timestamp_seconds)
  for _ in $(seq 1 300); do
    [ "$(metric_now kausa_tick_last_start_timestamp_seconds)" = "$first" ] || return 0
    sleep 0.1
  done
  fail "no tick started within 30 seconds"
}

# As remediate, but right after a tick starts and by 20 kubectl processes at once, so that one
# tick accepts them all (bar 5's precondition): one create after another took 7.7 seconds for
# 500, more than a tick.
remediate_at_once() {
  local prefix=$1 action=$2 file pids=() pid
  k get "$INCIDENTS" -A -o json |
    $SUMMARY remediations "$prefix" "$action" "$(utc_now)" > "$WORK/remediations.json"
  python3 -I -c '
import json, sys
items = json.load(open(sys.argv[1], encoding="utf-8"))["items"]
for i in range(20):
    with open(f"{sys.argv[2]}/remediations-{i:02d}.json", "w", encoding="utf-8") as sink:
        json.dump({"apiVersion": "v1", "kind": "List", "items": items[i::20]}, sink)
' "$WORK/remediations.json" "$WORK"
  wait_tick_start
  for file in "$WORK"/remediations-[0-9][0-9].json; do
    k create -f "$file" >/dev/null &
    pids+=("$!")
  done
  # Only these children: a bare wait would wait for the metrics scraper too.
  for pid in "${pids[@]}"; do wait "$pid" || fail "a create of Remediations failed"; done
}

# The number of kausa's log lines in file $1 whose msg is $2.
logged() {
  python3 -I -c '
import json, sys
n = 0
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    try:
        n += json.loads(line).get("msg") == sys.argv[2]
    except (ValueError, AttributeError):
        pass
print(n)
' "$1" "$2"
}

# Waits up to $3 seconds for $2 log lines whose msg is $1, saving the log of Pod $5 (the
# Deployment's when empty) to $4 every 30 seconds; returns 1 when they did not come.
wait_logged() {
  local deadline=$((SECONDS + $3))
  while :; do
    save_log "${5:-}" "$4"
    [ "$(logged "$4" "$1")" -ge "$2" ] && return 0
    [ "$SECONDS" -lt "$deadline" ] || return 1
    sleep 30
  done
}

# The hooks received from line $1 on, without their authorization header, into $2.
hooks_copy() {
  tail -n +"$1" "$WORK/hooks.jsonl" | python3 -I -c '
import json, sys
for line in sys.stdin:
    entry = json.loads(line)
    entry.pop("authorization", None)
    print(json.dumps(entry))
' > "$2"
}

# A Deployment $1 in namespace $2 of one replica running command $4 (JSON) in container app,
# its Pod template marked revision $3; $5 and $6 are extra lines of the Pod spec (6 spaces in)
# and of the container (10 spaces in). maxSurge 0 and maxUnavailable 1: a rollout deletes the old
# Pod first. IMAGE_OF overrides the tools image, PROGRESS the progress deadline.
deploy_manifest() {
  cat <<EOF
apiVersion: apps/v1
kind: Deployment
metadata: {name: $1, namespace: $2}
spec:
  replicas: ${REPLICAS_OF:-1}
  progressDeadlineSeconds: ${PROGRESS:-600}
  strategy: {type: RollingUpdate, rollingUpdate: {maxSurge: 0, maxUnavailable: 1}}
  selector: {matchLabels: {app: $1}}
  template:
    metadata:
      labels: {app: $1}
      annotations: {bench.example.com/revision: "$3"}
    spec:
      terminationGracePeriodSeconds: 0
${5:-}
      containers:
        - name: app
          image: ${IMAGE_OF:-$TOOLS}
          command: $4
${6:-}
EOF
}

# Deployment $1 in namespace $2: a healthy revision 1, rolled out, then revision 2 with command
# $3 (BAD by default) and the extra lines $4 and $5, as deploy_manifest takes them.
two_revisions() {
  deploy_manifest "$1" "$2" 1 "$GOOD" | k apply -f - >/dev/null
  k -n "$2" rollout status "deploy/$1" --timeout 180s >/dev/null
  deploy_manifest "$1" "$2" 2 "${3:-$BAD}" "${4:-}" "${5:-}" | k apply -f - >/dev/null
}

# Rolls Deployment $1 in namespace $2 back by hand, appending "$3 <unix time> <seconds the
# rollout took>" to RUN/acts.txt.
undo() {
  local at
  at=$(date +%s)
  k -n "$2" rollout undo "deploy/$1" >/dev/null
  k -n "$2" rollout status "deploy/$1" --timeout 300s >/dev/null || true
  echo "$3 $at $(($(date +%s) - at))" >> "$RUN/acts.txt"
}

# The Incidents of namespace $1 as "<object> <detection> <firstSeen>" lines.
incident_lines() {
  k -n "$1" get "$INCIDENTS" -o json | python3 -I -c '
import json, sys
for i in json.load(sys.stdin)["items"]:
    print(i["spec"]["object"]["name"], i["spec"]["detection"], i["spec"]["firstSeen"])
'
}

# Waits up to $3 seconds for an Incident about object $2 in namespace $1; returns 1 otherwise.
wait_incident_of() {
  local deadline=$((SECONDS + $3))
  until incident_lines "$1" | awk -v o="$2" '$1 == o { f = 1 } END { exit !f }'; do
    [ "$SECONDS" -lt "$deadline" ] || return 1
    sleep 5
  done
}

# Holds kausa's process for $1 seconds with SIGSTOP and SIGCONT on the kind node, appending
# "stop <unix> cont <unix>" to RUN/loop-held.txt. It is stopped right after the API server's audit
# log shows one of kausa's gets of a ReplicaSet in the namespaces named $2*: the read slot's next
# get is at least 312.5 ms away then, so no get is sent before the hold and received after it.
# Fails when no such get comes within 300 seconds.
hold_after_get() {
  local pid stop
  pid=$(node_pids "$(kausa_pod)" | head -n 1)
  [ -n "$pid" ] || fail "no kausa process on the node"
  on_exit "node_signal CONT $pid 2>/dev/null"
  # The audit log holds finished requests only (tests/bench/audit-policy.yaml), one JSON object
  # a line; objectRef's resource comes before its namespace.
  stop=$(docker exec -i "$CLUSTER-control-plane" sh -s "$AUDIT_LOG" "$SA_USER" "$2" "$pid" <<'NODE'
d=$(mktemp -d)
mkfifo "$d/lines"
timeout 300 tail -n 0 -F "$1" > "$d/lines" &
t=$!
grep --line-buffered -F "\"username\":\"$2\"" < "$d/lines" |
  grep --line-buffered -F '"verb":"get"' | {
    if grep -q -F "\"resource\":\"replicasets\",\"namespace\":\"$3"; then
      kill -STOP "$4"
      date +%s
    fi
    kill "$t" 2>/dev/null
  }
rm -r "$d"
NODE
  )
  [ -n "$stop" ] || fail "no get of a ReplicaSet by kausa within 300 seconds"
  sleep "$1"
  node_signal CONT "$pid"
  echo "stop $stop cont $(date +%s)" >> "$RUN/loop-held.txt"
}

# Writes the cpu.stat of kausa's container's cgroup (cgroup v2), read on the kind node once a
# second, to $1, each line prefixed with the Unix time, while kausa's process lives. Read-only.
sample_cpu_stat() {
  local pid
  pid=$(node_pids "$(kausa_pod)" | head -n 1)
  [ -n "$pid" ] || fail "no kausa process on the node"
  docker exec "$CLUSTER-control-plane" sh -c '
c=/sys/fs/cgroup$(sed -n "s/^0:://p" /proc/"$1"/cgroup)
[ -f "$c/cpu.stat" ] || { echo "0 no cpu.stat at $c"; exit 0; }
while [ -d /proc/"$1" ]; do
  t=$(date +%s)
  sed "s/^/$t /" "$c/cpu.stat"
  sleep 1
done' sh "$pid" >> "$1" &
  CPU_PID=$!
  on_exit "kill $CPU_PID 2>/dev/null"
}

# Prints the summary of the mode and keeps it in RUN/summary.txt; the script's status is its.
summarize() {
  local status=0
  $SUMMARY "$@" | tee "$RUN/summary.txt" || status=$?
  return "$status"
}

# Bar 3: measure-incidents.sh bar4 (1,024 failing Deployments among about 10,000 parked Pods)
# with the remediation report and the end report on and the longest names, in a run directory of
# its own, which RUN/incidents-run.txt names; this script's summary reads it.
bar3() {
  local status=0 inner
  remediation_crd
  tests/bench/measure-incidents.sh bar4 --image "$IMAGE" --longest --notify \
    --set incidents.reportRemediations=true --set incidents.reportEnd=true \
    2>&1 | tee "$RUN/incidents-bar4.txt" || status=$?
  echo "measure-incidents.sh bar4 exit: $status" | tee -a "$RUN/incidents-bar4.txt"
  inner=$(sed -n 's/^output: //p' "$RUN/incidents-bar4.txt" | head -n 1)
  [ -n "$inner" ] && [ -d "$inner" ] || fail "measure-incidents.sh bar4 named no run directory"
  echo "$inner" > "$RUN/incidents-run.txt"
  # The inner run's failure is this one's too, after the summary has read what it left.
  summarize bar3 "$inner" || return
  return "$status"
}

# Bar 1's scenario in phase $1 (previous, current or count): Deployments alone and shared in
# PREFIX-n, Pending for good, and a Pod in PREFIX-m whose controller reference names shared's UID,
# kept by a finalizer when the garbage collector deletes it, as in bar12; with $2 "remediate", one
# rollout-undo Remediation about alone. Two incident lines, alone and shared in PREFIX-n: the
# stray Pod is grouped by shared's UID and has none of its own. Then kausa's log, Events,
# messages and /metrics, and the scenario goes.
bar1_scenario() {
  local phase=$1 n=$PREFIX-n m=$PREFIX-m uid lines=1 pin
  pin='      nodeSelector: {bench.example.com/no-such-node: "true"}'
  [ -f "$WORK/hooks.jsonl" ] && lines=$(($(wc -l < "$WORK/hooks.jsonl") + 1))
  sleep 30
  memory_thrice "$phase-idle"
  k create namespace "$n" >/dev/null
  k create namespace "$m" >/dev/null
  IMAGE_OF=$PAUSE deploy_manifest alone "$n" 1 "$GOOD" "$pin" | k apply -f - >/dev/null
  IMAGE_OF=$PAUSE deploy_manifest shared "$n" 1 "$GOOD" "$pin" | k apply -f - >/dev/null
  uid=$(k -n "$n" get deploy shared -o jsonpath='{.metadata.uid}')
  cat <<EOF | k create -f - >/dev/null
apiVersion: v1
kind: Pod
metadata:
  name: stray
  namespace: $m
  finalizers: [bench.example.com/hold]
  ownerReferences:
    - {apiVersion: apps/v1, kind: Deployment, name: shared, uid: $uid, controller: true}
spec:
  nodeSelector: {bench.example.com/no-such-node: "true"}
  containers: [{name: app, image: $PAUSE, command: $GOOD}]
EOF
  wait_logged incident 2 900 "$RUN/kausa-$phase.log" ||
    echo "$phase: fewer than 2 incident lines after 15 minutes"
  if [ "${2:-}" = remediate ]; then
    wait_incident_of "$n" alone 300 || fail "$phase: no Incident about alone"
    remediate "$n" rollout-undo --objects alone
  fi
  sleep 120
  save_log "" "$RUN/kausa-$phase.log"
  kausa_metrics > "$RUN/metrics-$phase.txt"
  # Every Warning of the cluster, which kausa_records{kind="events"} samples; it holds other
  # namespaces' Events, so the summary reads only its count.
  k get events.events.k8s.io -A --field-selector type=Warning -o json \
    > "$RUN/events-$phase-all.json"
  k -n "$n" get events.events.k8s.io -o json > "$RUN/events-$phase-n.json"
  k -n "$m" get events.events.k8s.io -o json > "$RUN/events-$phase-m.json"
  [ -f "$WORK/hooks.jsonl" ] && hooks_copy "$lines" "$RUN/hooks-$phase.jsonl"
  k -n "$m" patch pod stray --type=merge -p '{"metadata":{"finalizers":null}}' >/dev/null
  k delete namespace "$n" "$m" --wait=true --timeout=300s >/dev/null
  h uninstall "$RELEASE" -n "$NAMESPACE" --wait --timeout 300s >/dev/null
}

# Bar 1: the previous release's image and this one's, every 0029 switch off, with this chart
# (whose render with them off is the previous release's); then a release without the
# correction of Pods now, with its own chart and its defaults, for the count before it.
bar1() {
  local image
  for image in "$PREVIOUS" "$COUNT_IMAGE"; do
    kind load docker-image "$image" --name "$CLUSTER" >/dev/null
  done
  ends_install_with "$PREVIOUS" --set incidents.reportEnd=false
  # The fake endpoint answers its first hook 503: taken here, so that both phases see only 200.
  curl -fsS -o /dev/null -X POST --data '{}' "http://127.0.0.1:$PORT$HOOK_PATH" 2>/dev/null ||
    [ "$(wc -l < "$WORK/hooks.jsonl")" -eq 1 ] || fail "the fake endpoint took no first hook"
  bar1_scenario previous remediate
  install_kausa "$IMAGE" "${ENDS_VALUES[@]}" --set incidents.reportEnd=false
  bar1_scenario current remediate
  on_exit "h uninstall $RELEASE -n $NAMESPACE --wait --timeout 300s >/dev/null 2>&1"
  on_exit 'save_log_on_failure'
  h install "$RELEASE" "$COUNT_CHART" -n "$NAMESPACE" --set rbac.scope=cluster \
    --set image.repository="${COUNT_IMAGE%:*}" --set image.tag="${COUNT_IMAGE##*:}" \
    --set image.pullPolicy=Never >/dev/null
  k -n "$NAMESPACE" rollout status deploy/kausa --timeout 180s >/dev/null
  wait_ready
  bar1_scenario count
  summarize bar1 "$RUN"
}

# The documents of kind $1 in the YAML stream on stdin, which thousands-of-pods.py writes.
documents_of() {
  python3 -I -c '
import sys
docs = sys.stdin.read().split("---\n")
print("---\n".join(d for d in docs if ("\nkind: " + sys.argv[1] + "\n") in "\n" + d))
' "$1"
}

# Three readings of kausa's memory 10 seconds apart, labelled $1-1 to $1-3.
memory_thrice() {
  local i
  for i in 1 2 3; do
    record_memory "$1-$i" "$RUN/memory.txt"
    [ "$i" = 3 ] || sleep 10
  done
}

# One phase of bar4, reportEnd $1: the Deployments of WORK/fixture.yaml, their Incidents, one
# rollout-undo Remediation each, the memory before and with them; then the Deployments, the
# Remediations and the Incidents go, and the namespaces stay listed.
bar4_phase() {
  local phase=$1 ns
  sleep 60
  kausa_metrics > "$RUN/metrics-$phase-before.txt"
  memory_thrice "$phase-idle"
  documents_of Deployment < "$WORK/fixture.yaml" | k create -f - >/dev/null
  wait_incidents "$PREFIX-failing-" "$CHECKS" 2400 ||
    fail "$phase: fewer than $CHECKS Incidents after 40 minutes"
  echo "$phase: creating $CHECKS rollout-undo Remediations at once"
  remediate "$PREFIX-failing-" rollout-undo
  sleep 60
  memory_thrice "$phase-full"
  kausa_metrics > "$RUN/metrics-$phase-after.txt"
  save_log "" "$RUN/kausa-$phase.log"
  for ns in $(tr ',' ' ' < "$WORK/listed.txt"); do
    k -n "$ns" delete deploy --all --wait=true --timeout=300s >/dev/null
    k -n "$ns" delete "$REMEDIATIONS,$INCIDENTS" --all --wait=true --timeout=300s >/dev/null
  done
}

bar4() {
  # 32 listed namespaces, the most kausa accepts (MAX_NAMESPACES in src/cli.rs).
  local per=$(((CHECKS + 31) / 32)) namespaces
  namespaces=$(((CHECKS + per - 1) / per))
  python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX" --failing "$CHECKS" --longest \
    --per-namespace "$per" > "$WORK/fixture.yaml"
  documents_of Namespace < "$WORK/fixture.yaml" | k create -f - >/dev/null
  k get namespaces -o name | sed -n "s|^namespace/\($PREFIX-failing-.*\)|\1|p" |
    paste -sd, - > "$WORK/listed.txt"
  echo "$namespaces listed namespaces of the longest names, $CHECKS Deployments"
  ends_install --set incidents.reportEnd=false --set rbac.scope=namespaced \
    --set "rbac.namespaces={$(cat "$WORK/listed.txt")}"
  bar4_phase off
  h upgrade "$RELEASE" charts/kausa -n "$NAMESPACE" --reuse-values \
    --set incidents.reportEnd=true >/dev/null
  k -n "$NAMESPACE" rollout status deploy/kausa --timeout 180s >/dev/null
  wait_ready
  bar4_phase on
  summarize bar4 "$RUN" "$CHECKS" "$namespaces"
}

bar5() {
  local step deployments since
  if [ -n "$CPU_LIMIT" ]; then
    echo "DIAGNOSTIC: kausa's CPU limit is $CPU_LIMIT, not the chart's: not the bar's result" |
      tee -a "$RUN/run.txt"
    ends_install --set resources.limits.cpu="$CPU_LIMIT"
  else
    ends_install
  fi
  step=60
  deployments=$(((PODS + step - 1) / step))
  echo "creating $((deployments * step)) parked Pods and $CHECKS failing Deployments"
  python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX" --parked 20 "$deployments" 3 |
    k create -f - >/dev/null
  python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX" --failing "$CHECKS" |
    k create -f - >/dev/null
  wait_incidents "$PREFIX-failing-" "$CHECKS" 2400 ||
    fail "fewer than $CHECKS Incidents after 40 minutes"
  # Let the parked Pods settle in kausa's watches before anything is measured.
  sleep 60
  scrape_metrics "$RUN/metrics-1hz.txt" "$SCRAPED"
  # Whether long ticks are the CPU limit's throttling or work.
  sample_cpu_stat "$RUN/cpu-stat-1hz.txt"
  record_memory before "$RUN/memory.txt"
  since=$(utc_now)
  echo "creating $CHECKS rollout-undo Remediations at once, right after a tick starts"
  remediate_at_once "$PREFIX-failing-" rollout-undo
  sleep 20
  record_memory accepted "$RUN/memory.txt"
  # The run loop held once while the read slot is busy: its later starts must keep their spacing.
  hold_after_get 15 "$PREFIX-failing-"
  wait_logged "incident outcome" "$CHECKS" $((WINDOW * 60 + 600)) "$RUN/kausa.log" ||
    echo "WARNING: fewer than $CHECKS outcomes; the figures are partial"
  record_memory after "$RUN/memory.txt"
  kausa_metrics > "$RUN/metrics-after.txt"
  if docker exec "$CLUSTER-control-plane" test -f "$AUDIT_LOG"; then
    docker exec "$CLUSTER-control-plane" cat "$AUDIT_LOG" > "$WORK/audit.log"
    python3 tests/bench/incidents_summary.py audit "$since" "$SA_USER" \
      < "$WORK/audit.log" > "$RUN/audit.jsonl"
    # The creates of the Remediations, for bar 5's precondition that one tick accepts them.
    $SUMMARY creates "$since" "$PREFIX-failing-" < "$WORK/audit.log" > "$RUN/creates.jsonl"
    rm -f "$WORK/audit.log"
  else
    echo "no audit log at $AUDIT_LOG: create the cluster with 'measure-ends.sh kind-config'"
  fi
  summarize bar5 "$RUN" "$PREFIX-failing-" "$CHECKS"
}

free_port() {
  python3 -I -c '
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])'
}

# One run of bar5-held, tagged $3, answers held $1 seconds once the Remediations are about to be
# created: kubectl proxy, the delaying proxy and kausa on the host, all on 127.0.0.1, then $2
# checks of four ReplicaSets each.
held_run() {
  local hold=$1 checks=$2 tag=$3 ns=$PREFIX-$3 kport hport mport adopted=0 pending=0 pids=()
  kport=$(free_port)
  hport=$(free_port)
  mport=$(free_port)
  kubectl --context "$CONTEXT" proxy --address=127.0.0.1 --port="$kport" \
    > "$WORK/kubectl-proxy.log" 2>&1 &
  pids+=($!)
  python3 -I tests/bench/held_proxy.py --port "$hport" --upstream-port "$kport" \
    --hold "$hold" --hold-after "$RUN/accepted-$tag.txt" --log "$RUN/$tag.jsonl" \
    2> "$WORK/held-proxy.log" &
  pids+=($!)
  on_exit "kill ${pids[*]} 2>/dev/null"
  # No credential: the proxy in front holds the context's.
  cat > "$WORK/kubeconfig" <<EOF
apiVersion: v1
kind: Config
clusters: [{name: held, cluster: {server: "http://127.0.0.1:$hport"}}]
users: [{name: none, user: {}}]
contexts: [{name: held, context: {cluster: held, user: none}}]
current-context: held
EOF
  k create namespace "$ns" >/dev/null
  echo "$tag: $checks Deployments of four revisions in $ns"
  # The ReplicaSets first, then the paused Deployments, which adopt them: their replicas sum to
  # the Deployment's from its first sync, so it scales none, and no Pod is deleted.
  $SUMMARY held-fixture "$ns" "$checks" replicasets | k apply -f - >/dev/null
  $SUMMARY held-fixture "$ns" "$checks" deployments | k apply -f - >/dev/null
  for _ in $(seq 1 60); do
    # Under pipefail a failed get would end the script: it counts as none.
    adopted=$({ k -n "$ns" get replicasets \
      -o jsonpath='{range .items[*]}{.metadata.ownerReferences[0].kind}{"\n"}{end}' ||
      true; } | grep -c '^Deployment$' || true)
    pending=$({ k -n "$ns" get pods --field-selector=status.phase=Pending --no-headers ||
      true; } 2>/dev/null | wc -l | tr -d ' ')
    [ "$adopted" -ge $((checks * 4)) ] && [ "$pending" -ge $((checks * 4)) ] && break
    sleep 2
  done
  [ "$adopted" -ge $((checks * 4)) ] && [ "$pending" -ge $((checks * 4)) ] ||
    fail "$tag: $adopted adopted ReplicaSets and $pending Pending Pods, not $((checks * 4))"
  KUBECONFIG=$WORK/kubeconfig "$BINARY" run --incidents --report-end --report-remediations \
    --outcome-window-minutes "$WINDOW" --notify-url-file "$WORK/notify-url-host" \
    --notify-token-file "$WORK/notify-token" --notify-allow-http --notify-max-per-hour 3600 \
    --namespace "$ns" --metrics-address "127.0.0.1:$mport" > "$RUN/kausa-$tag.log" 2>&1 &
  pids+=($!)
  on_exit "kill ${pids[*]} 2>/dev/null"
  (
    while :; do
      now=$(date +%s)
      # Under pipefail a failed scrape, before the listener is up, would end this loop.
      curl -fsS --max-time 2 "http://127.0.0.1:$mport/metrics" 2>/dev/null |
        awk -v t="$now" '$1 ~ /^kausa_tick_last_/ { print t, $0 }' || true
      sleep 1
    done
  ) >> "$RUN/ticks-$tag.txt" &
  pids+=($!)
  on_exit "kill ${pids[*]} 2>/dev/null"
  wait_incidents "$ns" "$checks" 900 ||
    fail "$tag: fewer than $checks Incidents after 15 minutes"
  # The acceptance's time, written before the Remediations exist; once the file is there, the
  # proxy holds.
  python3 -I -c 'import time; print(f"{time.time():.6f}")' > "$WORK/accepted"
  mv "$WORK/accepted" "$RUN/accepted-$tag.txt"
  remediate "$ns" rollout-undo
  # Each check's window runs from its own baseline (src/outcome.rs), and the read slot reads one
  # name at a time, each answer held: the last baseline comes up to about $hold seconds per
  # name after the acceptance, so the wait takes those seconds, and one more per name, on top.
  local deadline=$((SECONDS + WINDOW * 60 + checks * 4 * (hold + 1) + 120))
  until [ "$(logged "$RUN/kausa-$tag.log" "incident outcome")" -ge "$checks" ]; do
    [ "$SECONDS" -lt "$deadline" ] ||
      { echo "WARNING: $tag: fewer than $checks outcomes"; break; }
    sleep 30
  done
  kill "${pids[@]}" 2>/dev/null || true
}

bar5_held() {
  "$BINARY" --help 2>/dev/null | grep -q -- --report-end ||
    fail "$BINARY has no --report-end: build it with cargo build --locked --release"
  start_endpoint
  echo "http://127.0.0.1:$PORT$HOOK_PATH" > "$WORK/notify-url-host"
  remediation_crd
  incident_crd
  local hold status=0
  for hold in $HOLDS; do held_run "$hold" 32 "held-$hold"; done
  # 64 checks of 4, answers held 4 seconds: 256 reads one at a time take about 1,024 seconds, so
  # the last checks' baselines are not taken 900 seconds after their acceptance.
  held_run 4 64 deadline-4
  : > "$RUN/summary.txt"
  for hold in $HOLDS; do
    $SUMMARY held "$RUN" "$hold" 32 4 | tee -a "$RUN/summary.txt" || status=1
  done
  $SUMMARY deadline "$RUN" 4 64 4 | tee -a "$RUN/summary.txt" || status=1
  return "$status"
}

# The bytes of ReplicaSet $2's metadata in namespace $1, as JSON.
rs_bytes() {
  k -n "$1" get rs "$2" -o json |
    python3 -I -c 'import json, sys; print(len(json.dumps(json.load(sys.stdin)["metadata"])))'
}

bar5_peak() {
  local ns=$PREFIX-peak i rs count size limit
  limit=$(awk '$1 == "limits:" { l = 1 } l && $1 == "memory:" { print $2; exit }' \
    charts/kausa/values.yaml)
  [[ $limit =~ ^[0-9]+Mi$ ]] || fail "the chart's memory limit is $limit, not in Mi"
  ends_install
  k create namespace "$ns" >/dev/null
  # Zero replicas first, so that kausa reads no ReplicaSet before it is padded.
  for i in 0 1 2; do
    REPLICAS_OF=0 IMAGE_OF=registry.k8s.io/pause:3.10 deploy_manifest "peak-$i" "$ns" 1 '[]' \
      '      nodeSelector: {bench.example.com/no-such-node: "true"}' | k apply -f - >/dev/null
  done
  sleep 10
  : > "$RUN/rs-sizes.txt"
  for rs in $(k -n "$ns" get rs -o name); do
    count=0 size=0
    while [ "$size" -lt "$PEAK_BYTES" ]; do
      count=$((count + 1000))
      python3 -I -c '
import json, sys
names = ["bench.example.com/pad-%05d-%s" % (i, "x" * 50) for i in range(int(sys.argv[1]))]
print(json.dumps({"metadata": {"finalizers": names}}))' "$count" > "$WORK/pad.json"
      k -n "$ns" patch "$rs" --type=merge --patch-file "$WORK/pad.json" >/dev/null ||
        { echo "RECORD: $rs refused at $count finalizers"; break; }
      size=$(rs_bytes "$ns" "${rs#*/}")
    done
    echo "${rs#*/}=$size" >> "$RUN/rs-sizes.txt"
  done
  record_memory idle "$RUN/memory.txt"
  k -n "$ns" scale deploy --all --replicas=1 >/dev/null
  wait_incidents "$ns" 3 600 || fail "fewer than 3 Incidents in $ns after 10 minutes"
  remediate "$ns" rollout-undo
  sleep 60
  record_memory peak "$RUN/memory.txt"
  save_log "" "$RUN/kausa.log"
  summarize peak "$RUN" "${limit%Mi}"
}

# Deletes the namespaces named $1*, waiting at most 300 seconds.
delete_prefixed() {
  local names=()
  read -r -d '' -a names < <(k get namespaces -o name | grep "^namespace/$1") || true
  [ ${#names[@]} -gt 0 ] || return 0
  k delete --wait=true --timeout=300s "${names[@]}" >/dev/null
}

# Creates the Deployments of file $1, $2 at a time, one batch every $3 seconds.
create_paced() {
  local chunk
  rm -f "$WORK"/paced-*.yaml
  documents_of Deployment < "$1" | python3 -I -c '
import sys
size, out = int(sys.argv[1]), sys.argv[2]
docs = [d for d in sys.stdin.read().split("---\n") if d.strip()]
for i in range(0, len(docs), size):
    with open(f"{out}/paced-{i // size:04d}.yaml", "w", encoding="utf-8") as sink:
        sink.write("---\n".join(docs[i:i + size]))
' "$2" "$WORK"
  for chunk in "$WORK"/paced-*.yaml; do
    k create -f "$chunk" >/dev/null
    sleep "$3"
  done
  rm -f "$WORK"/paced-*.yaml
}

# One step of bar6's scale-down in one namespace, $1.
bar6_scale_deployments() { k -n "$1" scale deploy --all --replicas=0 >/dev/null; }
bar6_scale_replicasets() { k -n "$1" scale rs --all --replicas=0 >/dev/null; }
bar6_delete_pods() { k delete --raw "/api/v1/namespaces/$1/pods" >/dev/null; }

# Runs the step $3 in each of bar6's namespaces ($2) at once and waits for them all; $1 names the
# phase in a failure.
bar6_each() {
  local phase=$1 namespaces=$2 step=$3 ns pid pids=()
  for ns in $namespaces; do
    "$step" "$ns" &
    pids+=("$!")
  done
  for pid in "${pids[@]}"; do
    wait "$pid" || fail "$phase: $step failed in one namespace"
  done
}

# One phase of bar6, reportEnd $1: 500 failing Deployments, scaled to 0 within one minute once
# their Incidents exist, then 335 seconds and the drain. Their progress deadline, 7200 seconds,
# outlasts the phase: past the default 600, each would also be a D014 that its D005 handles, whose
# closing is counted no-incident beside the 500.
bar6_phase() {
  local phase=$1 ns lines
  kausa_metrics > "$RUN/metrics-$phase-before.txt"
  lines=$(($(wc -l < "$WORK/hooks.jsonl") + 1))
  python3 tests/bench/thousands-of-pods.py --prefix "$PREFIX-$phase" --failing 500 \
    --deadline 7200 > "$WORK/fixture.yaml"
  documents_of Namespace < "$WORK/fixture.yaml" | k create -f - >/dev/null
  # kausa sends one message a second from a queue of 16 (src/notify.rs), and one retry of a
  # transient failure holds the queue for 30 seconds: onsets at a quarter of a message a second,
  # in batches under 16, queue 8 in such a stall and leave no detected message dropped, the
  # summary's precondition. About 2,000 seconds, within the 7200-second progress deadline.
  echo "$phase: creating the 500 failing Deployments, 5 every 20 seconds"
  create_paced "$WORK/fixture.yaml" 5 20
  wait_incidents "$PREFIX-$phase-failing-" 500 2400 ||
    fail "$phase: fewer than 500 Incidents after 40 minutes"
  sleep 30
  echo "$phase: scaling the 500 Deployments to 0 and deleting their Pods"
  # Left to the controller-manager, the Pods went at its pace: scaled one namespace after
  # another, the signals ended over 95 seconds, and all at once over 85, each namespace's over
  # about the same 85, past the 55 seconds the summary's premise allows. So each step runs in the
  # four namespaces at once, and the last deletes each namespace's Pods, all the scenario's, in
  # one deletecollection the API server serves. A ReplicaSet the Deployment controller has not
  # yet scaled down would make its Pod again, so the ReplicaSets are scaled to 0 too, after their
  # Deployments: before, the Deployment controller would scale them back up. The cluster's flags
  # stay as they are: the Raspberry Pis have the same controller-manager.
  local namespaces
  namespaces=$(k get namespaces -o name |
    sed -n "s|^namespace/\($PREFIX-$phase-failing-.*\)|\1|p")
  bar6_each "$phase" "$namespaces" bar6_scale_deployments
  bar6_each "$phase" "$namespaces" bar6_scale_replicasets
  bar6_each "$phase" "$namespaces" bar6_delete_pods
  local left gone=$((SECONDS + 300))
  while :; do
    left=0
    for ns in $namespaces; do
      left=$((left + $(k -n "$ns" get pods --no-headers 2>/dev/null | wc -l)))
    done
    [ "$left" -eq 0 ] && break
    [ "$SECONDS" -lt "$gone" ] || fail "$phase: $left Pods left 300 seconds after the deletion"
    sleep 1
  done
  local deadline=$((SECONDS + 1200))
  sleep 335
  while [ "$phase" = on ] && [ "$SECONDS" -lt "$deadline" ]; do
    kausa_metrics > "$WORK/m.txt"
    [ $(($(metric_sum kausa_incident_ends_total "$WORK/m.txt" 'kind="closed"') -
      $(metric_sum kausa_incident_ends_total "$RUN/metrics-$phase-before.txt" \
        'kind="closed"'))) -ge 500 ] && break
    sleep 10
  done
  # The queue drains.
  sleep 60
  kausa_metrics > "$RUN/metrics-$phase-after.txt"
  hooks_copy "$lines" "$RUN/hooks-$phase.jsonl"
}

bar6() {
  ends_install --set incidents.reportEnd=false
  # The fake endpoint answers its first hook 503, and kausa's retry of it holds the queue for 30
  # seconds: taken here, so that only a real failure makes kausa retry in either phase.
  curl -fsS -o /dev/null -X POST --data '{}' "http://127.0.0.1:$PORT$HOOK_PATH" 2>/dev/null ||
    [ "$(wc -l < "$WORK/hooks.jsonl")" -eq 1 ] || fail "the fake endpoint took no first hook"
  bar6_phase off
  # The upgrade replaces the Pod: its log, the only record of why a detected message was retried
  # or dropped in this phase, is saved first. The fake endpoint's own record is hooks-off.jsonl.
  save_log "" "$RUN/kausa-off.log"
  delete_prefixed "$PREFIX-off-"
  h upgrade "$RELEASE" charts/kausa -n "$NAMESPACE" --reuse-values \
    --set incidents.reportEnd=true >/dev/null
  k -n "$NAMESPACE" rollout status deploy/kausa --timeout 180s >/dev/null
  wait_ready
  bar6_phase on
  save_log "" "$RUN/kausa.log"
  summarize bar6 "$RUN" 500
}

bar7() {
  local ns=$PREFIX-acts name
  ends_install
  k create namespace "$ns" >/dev/null
  : > "$RUN/acts.txt"
  for name in undone alone undone-early scaled; do two_revisions "$name" "$ns"; done
  PROGRESS=20 two_revisions stalled "$ns" "$GOOD" \
    '      schedulingGates: [{name: bench.example.com/hold}]'
  for name in raised resized; do
    deploy_manifest "$name" "$ns" 1 '["tail", "/dev/zero"]' "" \
      '          resources: {requests: {memory: 16Mi}, limits: {memory: 16Mi}}' |
      k apply -f - >/dev/null
  done
  IMAGE_OF=bench.example.com/none:1 deploy_manifest pull-policy "$ns" 1 "$GOOD" "" \
    '          imagePullPolicy: Never' | k apply -f - >/dev/null
  deploy_manifest evicted "$ns" 1 \
    '["sh", "-c", "dd if=/dev/zero of=/scratch/fill bs=1M count=64; sleep 3600"]' \
    '      volumes: [{name: scratch, emptyDir: {sizeLimit: 1Mi}}]' \
    '          volumeMounts: [{name: scratch, mountPath: /scratch}]' | k apply -f - >/dev/null
  deploy_manifest refused "$ns" 1 "$GOOD" "      priorityClassName: $PREFIX-no-such-class" |
    k apply -f - >/dev/null
  cat <<EOF | k apply -f - >/dev/null
apiVersion: batch/v1
kind: Job
metadata: {name: failed-job, namespace: $ns}
spec:
  activeDeadlineSeconds: 1
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      nodeSelector: {bench.example.com/no-such-node: "true"}
      containers: [{name: app, image: registry.k8s.io/pause:3.10}]
EOF
  for name in undone alone undone-early scaled stalled raised resized pull-policy evicted; do
    wait_incident_of "$ns" "$name" 900 || echo "WARNING: no Incident about $name"
  done
  # Rolled back by hand more than 5 seconds before its Remediation is accepted.
  undo undone-early "$ns" undone-early
  sleep 10
  remediate "$ns" rollout-undo --objects undone,alone,undone-early,scaled,stalled
  remediate "$ns" raise-memory-limit --objects raised,resized --from-bytes 16777216
  remediate "$ns" set-image-pull-policy --objects pull-policy
  # Two ticks, so that every check is accepted before the acts.
  sleep 15
  undo undone "$ns" undone
  undo stalled "$ns" stalled
  local app=/spec/template/spec/containers/0
  k -n "$ns" patch deploy raised --type=json \
    -p "[{\"op\":\"replace\",\"path\":\"$app/resources/limits/memory\",\"value\":\"32Mi\"}]" \
    >/dev/null
  k -n "$ns" get pods -l app=resized -o name | while read -r pod; do
    k -n "$ns" patch "$pod" --subresource resize --type=merge -p \
      '{"spec":{"containers":[{"name":"app","resources":{"limits":{"memory":"32Mi"}}}]}}' \
      >/dev/null || echo "WARNING: the resize of $pod was refused"
  done
  k -n "$ns" patch deploy pull-policy --type=json \
    -p "[{\"op\":\"replace\",\"path\":\"$app/imagePullPolicy\",\"value\":\"IfNotPresent\"}]" \
    >/dev/null
  k -n "$ns" scale deploy scaled evicted refused --replicas=0 >/dev/null
  # The window, then D009's ten minutes of recent state and its 335 seconds, and D011's 605.
  wait_logged "incident outcome" 8 $((WINDOW * 60 + 300)) "$RUN/kausa.log" || true
  wait_logged "incident closed" 2 900 "$RUN/kausa.log" || true
  sleep 60
  save_log "" "$RUN/kausa.log"
  summarize bar7 "$RUN"
}

bar8() {
  local ns=$PREFIX-revoked kept=$PREFIX-kept
  # The chart's Roles go in the listed namespaces, so they exist before the install.
  k create namespace "$ns" >/dev/null
  k create namespace "$kept" >/dev/null
  ends_install --set rbac.scope=namespaced --set "rbac.namespaces={$ns,$kept}"
  printf 'apiVersion: node.k8s.io/v1\nkind: RuntimeClass\nmetadata: {name: %s}\nhandler: %s\n' \
    "$PREFIX-no-handler" no-such-handler | create_owned runtimeclass "$PREFIX-no-handler"
  two_revisions crash "$ns"
  deploy_manifest unschedulable "$ns" 1 "$GOOD" \
    '      nodeSelector: {bench.example.com/no-such-node: "true"}' | k apply -f - >/dev/null
  deploy_manifest probe "$ns" 1 "$GOOD" "" \
    '          readinessProbe: {exec: {command: ["false"]}, periodSeconds: 2}' |
    k apply -f - >/dev/null
  deploy_manifest mount "$ns" 1 "$GOOD" \
    '      volumes: [{name: missing, secret: {secretName: bench-no-such-secret}}]' \
    '          volumeMounts: [{name: missing, mountPath: /missing}]' | k apply -f - >/dev/null
  deploy_manifest sandbox "$ns" 1 "$GOOD" "      runtimeClassName: $PREFIX-no-handler" |
    k apply -f - >/dev/null
  for name in crash unschedulable probe mount sandbox; do
    wait_incident_of "$ns" "$name" 900 || echo "WARNING: no Incident about $name"
  done
  remediate "$ns" rollout-undo --objects crash
  sleep 15
  incident_lines "$ns" | awk '{ print $1, $2 }' > "$RUN/opened.txt"
  echo "revoking kausa's Pods permission in $ns"
  k -n "$ns" get role kausa -o json | python3 -I -c '
import json, sys
role = json.load(sys.stdin)
for rule in role["rules"]:
    rule["resources"] = [r for r in rule.get("resources", []) if r != "pods"]
role["rules"] = [r for r in role["rules"] if r["resources"]]
role["metadata"] = {"name": role["metadata"]["name"], "namespace": role["metadata"]["namespace"]}
print(json.dumps(role))
' | k replace -f - >/dev/null
  # An open watch sees the refusal only when it is made again, up to 290 seconds later
  # (kube-runtime's watch timeout); a state incident then closes more than 330 seconds after its
  # last signal.
  wait_logged "incident closed" "$(wc -l < "$RUN/opened.txt")" 900 "$RUN/kausa.log" || true
  sleep 30
  save_log "" "$RUN/kausa.log"
  summarize bar8 "$RUN" "$ns"
}

# Waits up to $3 seconds for a new term after Pod $1, whose container had restarted $2 times, was
# killed: another holder, or Pod $1's restarted container, which takes back at once the Lease that
# still names its Pod (src/leader/pure.rs, standby). Sets new_holder and took.
wait_new_term() {
  local since=$SECONDS
  while :; do
    new_holder=$(holder)
    if [ -n "$new_holder" ] &&
      { [ "$new_holder" != "$1" ] || [ "$(restart_count "$1")" -gt "$2" ]; }; then
      took=$((SECONDS - since))
      return 0
    fi
    [ $((SECONDS - since)) -lt "$3" ] || return 1
    sleep 0.5
  done
}

bar9() {
  local ns=$PREFIX-leader first pid restarts
  # kausa_metrics then reads the Lease holder's Pod.
  REPLICAS=2
  ends_install --set replicaCount=2
  wait_pair 180 "no leader and standby within 180 seconds"
  k create namespace "$ns" >/dev/null
  two_revisions crash "$ns"
  wait_incident_of "$ns" crash 900 || fail "no Incident about crash"
  first=$(incident_lines "$ns" | awk '$1 == "crash" { print $3; exit }')
  remediate "$ns" rollout-undo
  # The kill waits for the evidence that the leader accepted the Remediation and that its check
  # is pending: a remediation notification sent and no outcome, in the leader's metrics, which
  # the last scrape leaves in metrics-before-kill.txt for the summary. Without that evidence
  # within 120 seconds nothing is killed, and the summary leaves the bar unmet.
  local bound=$((SECONDS + 120)) sent=0 outcomes=0
  while :; do
    if kausa_metrics > "$RUN/metrics-before-kill.txt"; then
      sent=$(metric_sum kausa_remediation_notifications_total "$RUN/metrics-before-kill.txt" \
        'outcome="sent"')
      outcomes=$(metric_sum kausa_incident_ends_total "$RUN/metrics-before-kill.txt" \
        'kind="outcome"')
      [ "$sent" -ge 1 ] || [ "$outcomes" -ne 0 ] && break
    fi
    [ "$SECONDS" -lt "$bound" ] || break
    sleep 2
  done
  if [ "$sent" -lt 1 ] || [ "$outcomes" -ne 0 ]; then
    echo "no accepted Remediation with its check pending within 120 seconds ($sent remediation" \
      "notifications sent, $outcomes outcomes): the leader is not killed" |
      tee "$RUN/not-killed.txt"
    k -n "$NAMESPACE" logs "$leader" > "$RUN/kausa-$leader.log" 2>/dev/null || true
    hooks_copy 1 "$RUN/hooks.jsonl"
    summarize bar9 "$RUN" "$first" crash
    return
  fi
  echo "killing the leader, $leader"
  pid=$(node_pids "$leader" | head -n 1)
  [ -n "$pid" ] || fail "no process of the leader $leader on the node"
  restarts=$(restart_count "$leader")
  node_signal KILL "$pid"
  wait_new_term "$leader" "$restarts" 120 || fail "no new term within 120 seconds"
  echo "new leader: $new_holder, after $took seconds"
  local deadline=$((SECONDS + 900))
  until incident_lines "$ns" | awk -v f="$first" '$1 == "crash" && $3 != f { n = 1 }
    END { exit !n }'; do
    [ "$SECONDS" -lt "$deadline" ] || fail "the new leader created no Incident of its own"
    sleep 5
  done
  undo crash "$ns" crash
  wait_logged "incident closed" 1 900 "$RUN/kausa-$new_holder.log" "$new_holder" || true
  # Without the killed leader's log the first clause has nothing to read: a failure is recorded
  # for the summary, which then leaves the clause not shown.
  if ! k -n "$NAMESPACE" logs "$leader" --previous > "$RUN/kausa-$leader-killed.log" 2>/dev/null
  then
    echo "logs --previous of the killed leader failed" | tee "$RUN/killed-log-failed.txt"
  fi
  k -n "$NAMESPACE" logs "$leader" > "$RUN/kausa-$leader.log" 2>/dev/null || true
  hooks_copy 1 "$RUN/hooks.jsonl"
  summarize bar9 "$RUN" "$first" crash
}

bar10() {
  local ns=$PREFIX-cap i start lines pids=()
  ends_install --set notifications.maxPerHour=30
  k create namespace "$ns" >/dev/null
  for i in $(seq -w 0 30); do
    two_revisions "cap-$i" "$ns" &
    pids+=($!)
  done
  # Only these: a bare wait would wait for the fake endpoint too, which never exits.
  wait "${pids[@]}"
  wait_incidents "$ns" 31 900 || fail "fewer than 31 Incidents after 15 minutes"
  sleep 60
  kausa_metrics > "$RUN/metrics-before.txt"
  lines=$(($(wc -l < "$WORK/hooks.jsonl") + 1))
  start=$(date +%s)
  echo "31 rollout-undo Remediations, one a minute"
  for i in $(seq -w 0 30); do
    remediate "$ns" rollout-undo --objects "cap-$i"
    while [ "$(date +%s)" -lt $((start + (10#$i + 1) * 60)) ]; do sleep 1; done
  done
  while [ "$(date +%s)" -lt $((start + 52 * 60)) ]; do
    save_log "" "$RUN/kausa.log"
    [ "$(logged "$RUN/kausa.log" "incident outcome")" -ge 31 ] && break
    sleep 30
  done
  sleep 30
  kausa_metrics > "$RUN/metrics-after.txt"
  save_log "" "$RUN/kausa.log"
  hooks_copy "$lines" "$RUN/hooks.jsonl"
  summarize bar10 "$RUN" 31
}

bar12() {
  local n=$PREFIX-n m=$PREFIX-m uid
  ends_install
  k create namespace "$n" >/dev/null
  k create namespace "$m" >/dev/null
  deploy_manifest with "$n" 1 "$GOOD" | k apply -f - >/dev/null
  deploy_manifest without "$n" 1 "$GOOD" | k apply -f - >/dev/null
  k -n "$n" rollout status deploy/with --timeout 180s >/dev/null
  uid=$(k -n "$n" get deploy with -o jsonpath='{.metadata.uid}')
  # Pending for good, and kept by a finalizer when the garbage collector deletes it for its owner
  # in another namespace.
  cat <<EOF | k create -f - >/dev/null
apiVersion: v1
kind: Pod
metadata:
  name: stray
  namespace: $m
  finalizers: [bench.example.com/hold]
  ownerReferences:
    - {apiVersion: apps/v1, kind: Deployment, name: with, uid: $uid, controller: true}
spec:
  nodeSelector: {bench.example.com/no-such-node: "true"}
  containers: [{name: app, image: $TOOLS, command: $GOOD}]
EOF
  two_revisions with "$n"
  two_revisions without "$n"
  wait_incident_of "$n" with 900 || fail "no Incident about with"
  wait_incident_of "$n" without 900 || fail "no Incident about without"
  remediate "$n" rollout-undo
  sleep 15
  undo with "$n" with
  undo without "$n" without
  wait_logged "incident closed" 2 $((WINDOW * 60 + 300)) "$RUN/kausa.log" || true
  k -n "$m" get pod stray -o json > "$RUN/stray.json" 2>/dev/null || true
  k -n "$n" get "$INCIDENTS" -o json > "$RUN/incidents.json"
  k -n "$n" get events.events.k8s.io -o json > "$RUN/events.json"
  save_log "" "$RUN/kausa.log"
  summarize bar12 "$RUN" with without
}

case $MODE in
  bar1) bar1 ;;
  bar3) bar3 ;;
  bar4) bar4 ;;
  bar5) bar5 ;;
  bar5-held) bar5_held ;;
  bar5-peak) bar5_peak ;;
  bar6) bar6 ;;
  bar7) bar7 ;;
  bar8) bar8 ;;
  bar9) bar9 ;;
  bar10) bar10 ;;
  bar12) bar12 ;;
esac
