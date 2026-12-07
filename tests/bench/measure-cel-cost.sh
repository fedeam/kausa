#!/bin/bash
# ADR 0028's bar 7 (docs/adr/0028-incident-resource-and-remediation-report.md, "Conditions of
# acceptance"): whether the API server accepts the Incident CustomResourceDefinition, rendered
# from the chart, and a Remediation CustomResourceDefinition from a file the operator gives,
# within the CEL cost budget. It prints what was sent and what the API server answered, first to
# a server-side dry run and then to the create, and deletes on exit what it created. It never
# downloads anything. docs/how-to/measure-incidents.md says how to run it.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: KAUSA_BENCH_CONTEXT=<context> measure-cel-cost.sh [--not-kind] <remediation-crd.yaml>

  <remediation-crd.yaml>  the Remediation CustomResourceDefinition, a file the operator brings
                          (kurita's, at the version under test); it is read, never copied
  --not-kind              run against a context that is not a kind cluster, such as the oldest
                          supported k3s, which is what bar 7 asks

Both CustomResourceDefinitions are cluster-scoped: the script refuses to start when either one
already exists, creates them, and deletes them on exit. It creates no namespace. Prints, per
CustomResourceDefinition, the file sent, the dry run's and the create's answers with their exit
codes, the conditions the API server set, and one verdict line.
EOF
}

NOT_KIND_FLAG=no
ARGS=()
while [ $# -gt 0 ]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --not-kind) NOT_KIND_FLAG=yes ;;
    -*) usage >&2; exit 2 ;;
    *) ARGS+=("$1") ;;
  esac
  shift
done
[ ${#ARGS[@]} = 1 ] || { usage >&2; exit 2; }
REMEDIATION_FILE=${ARGS[0]}
[ -f "$REMEDIATION_FILE" ] || { echo "not a file: $REMEDIATION_FILE" >&2; exit 2; }
REMEDIATION_FILE=$(cd "$(dirname "$REMEDIATION_FILE")" && pwd)/$(basename "$REMEDIATION_FILE")

cd "$(dirname "$0")/../.."
. tests/bench/bench-lib.sh
NOT_KIND=$NOT_KIND_FLAG
trap bench_cleanup EXIT
bench_context
echo "prefix: this script creates no namespace; it creates two cluster-scoped" \
  "CustomResourceDefinitions and deletes them on exit"
bench_run_dir cel-cost

INCIDENT_FILE=$WORK/incident-crd.yaml
h template kausa charts/kausa --show-only templates/incident-crd.yaml \
  --kube-version "$SERVER_VERSION" \
  --set incidents.enabled=true --set rbac.scope=cluster > "$INCIDENT_FILE"
# The rendered chart is the repository's: a copy of it goes with the run.
cp "$INCIDENT_FILE" "$RUN/incident-crd.yaml"

# The name of the one object in file $1, read by kubectl without creating it.
crd_name() { k create --dry-run=client -f "$1" -o jsonpath='{.metadata.name}'; }

INCIDENT_CRD=$(crd_name "$INCIDENT_FILE")
REMEDIATION_CRD=$(crd_name "$REMEDIATION_FILE")
[ "$(k create --dry-run=client -f "$REMEDIATION_FILE" -o jsonpath='{.kind}')" = \
  CustomResourceDefinition ] || fail "$REMEDIATION_FILE holds no CustomResourceDefinition"
for crd in "$INCIDENT_CRD" "$REMEDIATION_CRD"; do
  if k get crd "$crd" >/dev/null 2>&1; then
    fail "the CustomResourceDefinition $crd exists: this script would delete it on exit"
  fi
done

# Sends file $1 (CustomResourceDefinition $2, labelled $3): a server-side dry run, then the
# create, each printed with its answer and exit code; then the conditions and a verdict line.
send() {
  local file=$1 crd=$2 label=$3 out rc
  echo "--- $label: $crd"
  echo "sent: $file (sha256 $(shasum -a 256 "$file" | cut -d ' ' -f 1))"
  rc=0
  out=$(k create --dry-run=server -f "$file" 2>&1) || rc=$?
  echo "dry run (server), exit $rc: $out"
  rc=0
  out=$(k create -f "$file" 2>&1) || rc=$?
  echo "create, exit $rc: $out"
  if [ "$rc" != 0 ]; then
    if printf '%s' "$out" | grep -qi 'cost'; then
      echo "verdict $label: REFUSED, and the answer names the cost budget"
    else
      echo "verdict $label: REFUSED, for a reason other than the cost budget (read the answer)"
    fi
    return 0
  fi
  on_exit "k delete crd $crd --wait=true >/dev/null"
  k wait --for condition=Established --timeout 60s "crd/$crd" >/dev/null 2>&1 || true
  echo "conditions: $(k get crd "$crd" \
    -o jsonpath='{range .status.conditions[*]}{.type}={.status} ({.reason}) {end}')"
  if [ "$(k get crd "$crd" \
    -o jsonpath='{.status.conditions[?(@.type=="Established")].status}')" = True ]; then
    echo "verdict $label: ACCEPTED and Established"
  else
    echo "verdict $label: created but not Established within 60 seconds"
  fi
}

# Not a pipe into tee: send registers its deletes, which a subshell would lose.
exec > >(tee "$RUN/summary.txt") 2>&1
echo "server: $(grep '^server:' "$RUN/run.txt" | cut -d ' ' -f 2)"
send "$INCIDENT_FILE" "$INCIDENT_CRD" incident
send "$REMEDIATION_FILE" "$REMEDIATION_CRD" remediation
