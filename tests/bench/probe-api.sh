#!/bin/bash
# The probes of ADR 0028's "Not verified"
# (docs/adr/0028-incident-resource-and-remediation-report.md) that need only an API server and,
# for some, kausa installed by the chart. Each prints what it sent and what came back, and
# everything it created is removed on exit. docs/how-to/measure-incidents.md says what each one
# answers.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: KAUSA_BENCH_CONTEXT=<context> probe-api.sh <probe> [--image <repository:tag>] [--not-kind]

Probes:
  owner-uid     a Pod whose ownerReferences[0].uid is "x", naming a Deployment of zero replicas:
                whether the API server accepts it, and how long the garbage collector takes to
                delete it (at most 600 seconds)
  event-uid     an Event with regarding.uid "x" and reason Unhealthy, about a Pod that exists:
                whether the API server accepts it
  names         kausa's ServiceAccount's own token: metadata gets of a ReplicaSet named
                directly, through "..", through "%2E%2E", as "x?y" and as "x%3Fy", each
                answer's status and object; and a Pod whose ownerReferences[0].name is 254
                characters long (needs --image)
  revision      a Deployment rolled out and back, each ReplicaSet's revision after each step; then
                the sample's ReplicaSet deleted with --cascade=orphan and recreated under its
                name, and the Incident of an incident about its Pod within 600 seconds of the
                cached read (needs --image)
  kind-pattern  a CustomResourceDefinition of kind fooBar and a Pod failing under an object of
                it: the API server's answer, kausa's schema refusal, and its Detected Event (and,
                on kind, its detected message) (needs --image)
  all           every probe above, in that order, with one installation of kausa

Options:
  --image I     kausa's image, already loaded into the cluster (kind load docker-image I)
  --not-kind    run against a context that is not a kind cluster; kind-pattern then posts no
                detected message

Everything created lives in namespaces named bench0028-*, but for the cluster-scoped
CustomResourceDefinition foobars.bench.example.com of kind-pattern; the run's files go to one
directory under tests/bench/runs/.
EOF
}

PROBE=""
IMAGE=""
NOT_KIND_FLAG=no
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --image) IMAGE=${2:-}; shift ;;
    --not-kind) NOT_KIND_FLAG=yes ;;
    owner-uid | event-uid | names | revision | kind-pattern | all)
      [ -z "$PROBE" ] || { usage >&2; exit 2; }
      PROBE=$1
      ;;
    *) usage >&2; exit 2 ;;
  esac
  shift
done
[ -n "$PROBE" ] || { usage >&2; exit 2; }
case $PROBE in
  owner-uid | event-uid) ;;
  *)
    [ -n "$IMAGE" ] || { echo "$PROBE needs --image" >&2; exit 2; }
    [[ $IMAGE == *:* ]] || { echo "--image takes repository:tag" >&2; exit 2; }
    ;;
esac

cd "$(dirname "$0")/../.."
. tests/bench/bench-lib.sh
NOT_KIND=$NOT_KIND_FLAG
trap bench_cleanup EXIT
bench_context
echo "prefix: every namespace this run creates is named $PREFIX-*"
no_leftovers
bench_run_dir "probe-$PROBE"
on_exit 'delete_namespaces'
# Everything printed from here on goes to the run's summary too. Not a pipe into tee: the probes
# register their cleanups, which a subshell would lose.
exec > >(tee "$RUN/summary.txt") 2>&1

FOOBAR_CRD=foobars.bench.example.com
INCIDENTS=incidents.kausa.fedeam.com
KAUSA=no
NOTIFY=no

# A namespace of this run, named PREFIX-$1.
namespace() {
  k create namespace "$PREFIX-$1" >/dev/null
  echo "$PREFIX-$1"
}

# Sends manifest $1 (a file) with kubectl create, printing it and the answer with its exit code.
# Returns the exit code.
send() {
  local out rc=0
  echo "sent:"
  sed 's/^/  /' "$1"
  out=$(k create -f "$1" 2>&1) || rc=$?
  echo "answer, exit $rc: $out"
  return "$rc"
}

# An RFC 3339 time in UTC with microseconds, an Event's eventTime.
micro_now() {
  python3 -c 'import datetime as d
print(d.datetime.now(d.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ"))'
}

# Writes to $WORK/$1.yaml a Pod named $1 in namespace $2 that asks for a scheduler that does not
# exist, so that no node is needed and no rule of kausa's fires on it, with the metadata lines
# in $3 (indented by four spaces) and the spec lines in $4 (indented by two).
pod_file() {
  cat > "$WORK/$1.yaml" <<EOF
apiVersion: v1
kind: Pod
metadata:
  name: $1
  namespace: $2
${3:-}
spec:
  schedulerName: bench-parked
${4:-}
  containers: [{name: app, image: registry.k8s.io/pause:3.10}]
EOF
}

# Writes to $WORK/$1.yaml an Event named $1 in namespace $2, of reason $3, about Pod $4 whose UID
# is given as $5, with eventTime now.
event_file() {
  cat > "$WORK/$1.yaml" <<EOF
apiVersion: events.k8s.io/v1
kind: Event
metadata: {name: $1, namespace: $2}
eventTime: "$(micro_now)"
type: Warning
reason: $3
note: forged by probe-api.sh
action: Probe
reportingController: bench.example.com/probe-api
reportingInstance: probe-api
regarding: {apiVersion: v1, kind: Pod, name: $4, namespace: $2, uid: "$5"}
EOF
}

# Installs kausa once, with Incidents and a settle time of 10 seconds; on kind also with
# notifications to the fake webhook on the host, at the highest hourly cap.
ensure_kausa() {
  [ "$KAUSA" = no ] || return 0
  local notify=()
  if [ "$ON_KIND" = yes ]; then
    start_endpoint
    k create namespace "$NAMESPACE" >/dev/null
    # The webhook's URL and fake token go from files in WORK into the Secret, never to the output.
    k -n "$NAMESPACE" create secret generic kausa-notify --from-file=url="$WORK/notify-url" \
      --from-file=token="$WORK/notify-token" >/dev/null
    notify=(--set notifications.enabled=true --set notifications.format=json
      --set notifications.existingSecret=kausa-notify --set notifications.tokenKey=token
      --set notifications.allowHttp=true --set notifications.maxPerHour=3600)
    NOTIFY=yes
  fi
  # ${a[@]+...}: bash 3.2, macOS's, calls an empty array unbound under set -u.
  install_kausa "$IMAGE" --set incidents.enabled=true --set settleSeconds=10 \
    ${notify[@]+"${notify[@]}"}
  KAUSA=yes
}

# Prints the Incidents in namespace $1 of detection $2 as one JSON line each: name, the sample,
# missing. Empty when there is none.
incidents_of() {
  k -n "$1" get "$INCIDENTS" -o json | python3 -c '
import json, sys
for item in json.load(sys.stdin)["items"]:
    spec = item.get("spec", {})
    if spec.get("detection") == sys.argv[1]:
        print(json.dumps({"name": item["metadata"]["name"], "object": spec.get("object"),
                          "sample": spec.get("sample"), "missing": spec.get("missing")}))
' "$2"
}

# Waits up to $3 seconds for an Incident of detection $2 in namespace $1 and prints it.
wait_incident() {
  local found
  for _ in $(seq 1 "$3"); do
    found=$(incidents_of "$1" "$2" 2>/dev/null || true)
    if [ -n "$found" ]; then
      echo "$found"
      return 0
    fi
    sleep 2
  done
  return 1
}

# --- an ownerReference's uid "x" ------------------------------------------------------------------
probe_owner_uid() {
  local ns rc=0 start
  echo "=== owner-uid: a Pod whose ownerReferences[0].uid is x"
  ns=$(namespace probe-owner)
  k -n "$ns" create deployment owner --image registry.k8s.io/pause:3.10 --replicas 0 >/dev/null
  echo "Deployment owner in $ns, UID $(k -n "$ns" get deploy owner -o jsonpath='{.metadata.uid}')"
  pod_file orphan "$ns" \
    '  ownerReferences: [{apiVersion: apps/v1, kind: Deployment, name: owner, uid: x}]'
  start=$(date +%s)
  send "$WORK/orphan.yaml" || rc=$?
  if [ "$rc" != 0 ]; then
    echo "result owner-uid: the API server refused uid x"
    return 0
  fi
  echo "stored ownerReferences:" \
    "$(k -n "$ns" get pod orphan -o jsonpath='{.metadata.ownerReferences}' 2>&1 || true)"
  for _ in $(seq 1 300); do
    if ! k -n "$ns" get pod orphan >/dev/null 2>&1; then
      echo "result owner-uid: accepted; deleted by the garbage collector" \
        "$(($(date +%s) - start)) seconds after the create (polled every 2 seconds)"
      return 0
    fi
    sleep 2
  done
  echo "result owner-uid: accepted; still present after 600 seconds"
}

# --- an Event whose regarding.uid is "x" ----------------------------------------------------------
probe_event_uid() {
  local ns rc=0
  echo "=== event-uid: an Event with regarding.uid x about a Pod that exists"
  ns=$(namespace probe-event)
  pod_file subject "$ns"
  k create -f "$WORK/subject.yaml" >/dev/null
  echo "Pod subject in $ns, UID $(k -n "$ns" get pod subject -o jsonpath='{.metadata.uid}')"
  event_file forged-uid "$ns" Unhealthy subject x
  send "$WORK/forged-uid.yaml" || rc=$?
  if [ "$rc" != 0 ]; then
    echo "result event-uid: the API server refused regarding.uid x"
    return 0
  fi
  echo "result event-uid: accepted; stored regarding.uid:" \
    "$(k -n "$ns" get events.events.k8s.io forged-uid -o jsonpath='{.regarding.uid}')"
}

# --- ".." and "?" in a looked-up name, and an owner name of 254 characters ------------------------
# The API server's address and how to check its certificate, from the kubeconfig's context,
# kept in variables and in WORK: neither is printed.
api_access() {
  local ca_file
  SERVER=$(k config view --minify -o jsonpath='{.clusters[0].cluster.server}')
  TLS=(--cacert "$WORK/ca.crt")
  k config view --minify --raw -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' |
    python3 -c 'import base64, sys; sys.stdout.buffer.write(base64.b64decode(sys.stdin.read()))' \
      > "$WORK/ca.crt"
  [ -s "$WORK/ca.crt" ] && return 0
  # No data: the context may name the certificate authority's file instead.
  ca_file=$(k config view --minify -o jsonpath='{.clusters[0].cluster.certificate-authority}')
  [ -n "$ca_file" ] ||
    fail "context $CONTEXT names no certificate authority; the probe will not skip the check" \
      "of the API server's certificate"
  [ -r "$ca_file" ] && [ -s "$ca_file" ] ||
    fail "the certificate authority file of context $CONTEXT is missing or unreadable"
  TLS=(--cacert "$ca_file")
}

# Sends GET $1 to the API server with TOKEN, asking for metadata only as kausa's lookup does, and
# prints the path sent and the status and object that came back. The token and the address go
# to curl on its standard input, never in its arguments.
api_get() {
  local code rc=0
  echo "sent: GET $1 (metadata only, kausa's ServiceAccount's token)"
  code=$(printf 'header = "Authorization: Bearer %s"\nurl = "%s%s"\n' "$TOKEN" "$SERVER" "$1" |
    curl -sS --path-as-is "${TLS[@]}" -m 30 -o "$WORK/answer.json" -w '%{http_code}' \
      -H 'Accept: application/json;as=PartialObjectMetadata;g=meta.k8s.io;v=v1,application/json' \
      -K - 2>&1) || rc=$?
  if [ "$rc" != 0 ]; then
    echo "answer: curl exit $rc"
    return 0
  fi
  echo "answer: status $code, $(python3 -c '
import json, sys
try:
    body = json.load(open(sys.argv[1]))
except ValueError:
    print("a body that is not JSON")
    sys.exit()
meta = body.get("metadata", {})
if body.get("kind") == "Status":
    print("Status reason=%s message=%s" % (body.get("reason"), str(body.get("message"))[:200]))
else:
    print("kind=%s namespace=%s name=%s uid=%s" % (body.get("kind"), meta.get("namespace"),
                                                  meta.get("name"), meta.get("uid")))
' "$WORK/answer.json")"
}

probe_names() {
  local n m sa rc=0
  echo "=== names: '..' and '?' in a looked-up name, with kausa's ServiceAccount"
  ensure_kausa
  n=$(namespace probe-n)
  m=$(namespace probe-m)
  cat > "$WORK/rs-x.yaml" <<EOF
apiVersion: apps/v1
kind: ReplicaSet
metadata: {name: x, namespace: $m}
spec:
  replicas: 0
  selector: {matchLabels: {app: x}}
  template:
    metadata: {labels: {app: x}}
    spec: {containers: [{name: app, image: registry.k8s.io/pause:3.10}]}
EOF
  k create -f "$WORK/rs-x.yaml" >/dev/null
  echo "ReplicaSet x in $m, UID $(k -n "$m" get rs x -o jsonpath='{.metadata.uid}'); none in $n"
  sa=$(k -n "$NAMESPACE" get deploy kausa -o jsonpath='{.spec.template.spec.serviceAccountName}')
  api_access
  # The token lives in this variable only, for ten minutes, and is never printed.
  TOKEN=$(k -n "$NAMESPACE" create token "$sa" --duration 10m)
  api_get "/apis/apps/v1/namespaces/$m/replicasets/x"
  api_get "/apis/apps/v1/namespaces/$n/replicasets/../../../namespaces/$m/replicasets/x"
  api_get "/apis/apps/v1/namespaces/$n/replicasets/%2E%2E/%2E%2E/%2E%2E/namespaces/$m/replicasets/x"
  api_get "/apis/apps/v1/namespaces/$m/replicasets/x?y"
  api_get "/apis/apps/v1/namespaces/$m/replicasets/x%3Fy"
  TOKEN=""
  echo "--- a Pod whose ownerReferences[0].name is 254 characters long"
  pod_file long-owner "$n" "  ownerReferences: [{apiVersion: apps/v1, kind: ReplicaSet,
      name: $(printf 'r%.0s' $(seq 1 254)), uid: 00000000-0000-4000-8000-000000000254}]"
  send "$WORK/long-owner.yaml" || rc=$?
  if [ "$rc" = 0 ]; then
    echo "result names: the 254-character owner name was accepted; stored length" \
      "$(k -n "$n" get pod long-owner -o jsonpath='{.metadata.ownerReferences[0].name}' |
        wc -c | tr -d ' ')"
  else
    echo "result names: the 254-character owner name was refused"
  fi
}

# --- revisions, and a ReplicaSet recreated under its name -----------------------------------------
# Prints the ReplicaSets of Deployment $1 in namespace $2: name, UID and revision.
replica_sets() {
  local revision='{.metadata.annotations.deployment\.kubernetes\.io/revision}'
  k -n "$2" get rs -l "app=$1" -o "jsonpath={range .items[*]}  {.metadata.name}\
 uid={.metadata.uid} revision=$revision{\"\\n\"}{end}"
}

# Waits until Deployment $1 in namespace $2 has observed its latest generation.
observed() {
  local generation observed
  for _ in $(seq 1 60); do
    generation=$(k -n "$2" get deploy "$1" -o jsonpath='{.metadata.generation}')
    observed=$(k -n "$2" get deploy "$1" -o jsonpath='{.status.observedGeneration}')
    [ "$generation" = "$observed" ] && return 0
    sleep 1
  done
  fail "Deployment $1 did not observe generation $generation"
}

# Prints step $3's revisions of Deployment $1 in namespace $2.
revisions() {
  observed "$1" "$2"
  sleep 2
  echo "after $3: Deployment revision" \
    "$(k -n "$2" get deploy "$1" -o \
      jsonpath='{.metadata.annotations.deployment\.kubernetes\.io/revision}')"
  replica_sets "$1" "$2"
}

probe_revision() {
  local ns pod pod_uid rs old_uid new_uid owner_uid read_at
  echo "=== revision: a Deployment rolled out and back"
  ns=$(namespace probe-rev)
  k -n "$ns" create deployment roll --image registry.k8s.io/pause:3.10 --replicas 0 >/dev/null
  revisions roll "$ns" "the create"
  k -n "$ns" set image deploy/roll pause=registry.k8s.io/pause:3.9 >/dev/null
  revisions roll "$ns" "a new image"
  k -n "$ns" rollout undo deploy/roll >/dev/null
  revisions roll "$ns" "rollout undo"
  echo "=== revision: the sample's ReplicaSet deleted with --cascade=orphan and recreated"
  ensure_kausa
  cat > "$WORK/subject.yaml" <<EOF
apiVersion: apps/v1
kind: Deployment
metadata: {name: subject, namespace: $ns}
spec:
  replicas: 1
  selector: {matchLabels: {app: subject}}
  template:
    metadata: {labels: {app: subject}}
    spec:
      schedulerName: bench-parked
      containers: [{name: app, image: registry.k8s.io/pause:3.10}]
EOF
  k create -f "$WORK/subject.yaml" >/dev/null
  for _ in $(seq 1 60); do
    pod=$(k -n "$ns" get pods -l app=subject -o jsonpath='{.items[0].metadata.name}' 2>/dev/null ||
      true)
    [ -n "$pod" ] && break
    sleep 1
  done
  [ -n "$pod" ] || fail "no Pod of Deployment subject"
  pod_uid=$(k -n "$ns" get pod "$pod" -o jsonpath='{.metadata.uid}')
  rs=$(k -n "$ns" get pod "$pod" -o jsonpath='{.metadata.ownerReferences[0].name}')
  old_uid=$(k -n "$ns" get rs "$rs" -o jsonpath='{.metadata.uid}')
  echo "Pod $pod, ReplicaSet $rs with UID $old_uid"
  event_file probe-unhealthy "$ns" Unhealthy "$pod" "$pod_uid"
  send "$WORK/probe-unhealthy.yaml"
  echo "waiting for the D006 Incident (settle time 10 seconds), at most 180 seconds"
  wait_incident "$ns" D006 90 || fail "no D006 Incident in $ns within 180 seconds"
  read_at=$(date +%s)
  k -n "$ns" delete rs "$rs" --cascade=orphan --wait=true >/dev/null
  echo "deleted ReplicaSet $rs with --cascade=orphan"
  new_uid=""
  for _ in $(seq 1 120); do
    new_uid=$(k -n "$ns" get rs "$rs" -o jsonpath='{.metadata.uid}' 2>/dev/null || true)
    [ -n "$new_uid" ] && [ "$new_uid" != "$old_uid" ] && break
    sleep 1
  done
  echo "recreated under the name $rs: UID ${new_uid:-none within 120 seconds}"
  for _ in $(seq 1 60); do
    owner_uid=$(k -n "$ns" get pod "$pod" -o jsonpath='{.metadata.ownerReferences[0].uid}')
    [ "$owner_uid" = "$new_uid" ] && break
    sleep 1
  done
  echo "Pod $pod's owner UID now: $owner_uid ($([ "$owner_uid" = "$new_uid" ] &&
    echo adopted || echo "not adopted within 60 seconds"))"
  event_file probe-mount "$ns" FailedMount "$pod" "$pod_uid"
  send "$WORK/probe-mount.yaml"
  echo "waiting for the D007 Incident, at most 180 seconds"
  wait_incident "$ns" D007 90 || fail "no D007 Incident in $ns within 180 seconds"
  echo "result revision: the D007 Incident above came $(($(date +%s) - read_at)) seconds after" \
    "the D006 Incident's read; ADR 0028 expects revision-lookup-failed in its missing"
}

# --- object.kind's pattern against a kind fooBar --------------------------------------------------
probe_kind_pattern() {
  local ns rc=0 owner_uid before_refused before_detected before_hooks refused
  echo "=== kind-pattern: an owner of kind fooBar"
  if k get crd "$FOOBAR_CRD" >/dev/null 2>&1; then
    fail "the CustomResourceDefinition $FOOBAR_CRD exists: this probe would delete it on exit"
  fi
  cat > "$WORK/foobar-crd.yaml" <<EOF
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: $FOOBAR_CRD}
spec:
  group: bench.example.com
  scope: Namespaced
  names: {plural: foobars, singular: foobar, kind: fooBar, listKind: fooBarList}
  versions:
    - name: v1
      served: true
      storage: true
      schema: {openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}}
EOF
  send "$WORK/foobar-crd.yaml" || rc=$?
  if [ "$rc" != 0 ]; then
    echo "result kind-pattern: the API server refused kind fooBar"
    return 0
  fi
  on_exit "k delete crd $FOOBAR_CRD --wait=true >/dev/null"
  k wait --for condition=Established --timeout 60s "crd/$FOOBAR_CRD" >/dev/null
  ensure_kausa
  ns=$(namespace probe-kind)
  printf '%s\n' 'apiVersion: bench.example.com/v1' 'kind: fooBar' \
    "metadata: {name: owner, namespace: $ns}" > "$WORK/foobar.yaml"
  send "$WORK/foobar.yaml"
  owner_uid=$(k -n "$ns" get foobars.bench.example.com owner -o jsonpath='{.metadata.uid}')
  kausa_metrics > "$WORK/kind-before.txt"
  before_refused=$(metric_sum kausa_incidents_refused_total "$WORK/kind-before.txt" schema)
  before_detected=$(metric_sum kausa_events_written_total "$WORK/kind-before.txt" Detected)
  before_hooks=0
  if [ "$NOTIFY" = yes ]; then
    before_hooks=$(python3 tests/bench/incidents_summary.py hooks detected < "$WORK/hooks.jsonl")
  fi
  # Unschedulable (D005): no node has the label it asks for.
  cat > "$WORK/kind-pattern.yaml" <<EOF
apiVersion: v1
kind: Pod
metadata:
  name: kind-pattern
  namespace: $ns
  ownerReferences:
    - {apiVersion: bench.example.com/v1, kind: fooBar, name: owner, uid: $owner_uid,
       controller: true}
spec:
  nodeSelector: {bench.example.com/no-such-node: "true"}
  containers: [{name: app, image: registry.k8s.io/pause:3.10}]
EOF
  send "$WORK/kind-pattern.yaml"
  echo "waiting for a schema refusal, at most 180 seconds"
  refused=0
  for _ in $(seq 1 90); do
    refused=$(($(metric_now kausa_incidents_refused_total schema) - before_refused))
    [ "$refused" -ge 1 ] && break
    sleep 2
  done
  sleep 10
  kausa_metrics > "$WORK/kind-after.txt"
  save_log "" "$RUN/kausa.log"
  echo "kausa_incidents_refused_total{reason=\"schema\"} moved by $refused"
  python3 -c '
import json, sys
for line in open(sys.argv[1]):
    try:
        entry = json.loads(line)
    except ValueError:
        continue
    if isinstance(entry, dict) and entry.get("msg") in ("incident", "incident refused") \
            and entry.get("namespace") == sys.argv[2]:
        print("log:", json.dumps({k: entry.get(k) for k in
              ("msg", "detection", "owner", "reason", "field", "fingerprint")}))
' "$RUN/kausa.log" "$ns"
  echo "Detected Events written, all namespaces, moved by $(($(metric_sum \
    kausa_events_written_total "$WORK/kind-after.txt" Detected) - before_detected))"
  echo "Detected Events in $ns: $(k -n "$ns" get events --field-selector reason=Detected \
    -o name | wc -l | tr -d ' ')"
  echo "Incidents in $ns: $(k -n "$ns" get "$INCIDENTS" -o name | wc -l | tr -d ' ')"
  if [ "$NOTIFY" = yes ]; then
    echo "detected messages answered 200, moved by" \
      "$(($(python3 tests/bench/incidents_summary.py hooks detected < "$WORK/hooks.jsonl") -
        before_hooks))"
  else
    echo "detected messages: not checked (no fake webhook off kind)"
  fi
  echo "result kind-pattern: ADR 0028 expects one schema refusal, no Incident, and the" \
    "Detected Event and the detected message as for any incident"
}

case $PROBE in
  owner-uid) probe_owner_uid ;;
  event-uid) probe_event_uid ;;
  names) probe_names ;;
  revision) probe_revision ;;
  kind-pattern) probe_kind_pattern ;;
  all)
    probe_owner_uid
    probe_event_uid
    probe_names
    probe_revision
    probe_kind_pattern
    ;;
esac
