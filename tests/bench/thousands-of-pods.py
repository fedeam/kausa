"""Writes the objects of the scale measurement
(docs/research/2026-10-28-thousands-of-pods.md) to stdout: a fake node with no kubelet, and
namespaces of Deployments whose Pods are bound to it, so that the API server holds thousands of
Pods and ReplicaSets and no container runs. Apply it to a throwaway kind cluster only: Pods
bound to a node without a kubelet cannot be deleted.

Two options, added on 2026-10-29 for the measurement of
docs/research/2026-10-29-richer-context-measured.md (0017's larger records):

- --probes gives each container requests and limits and an HTTP liveness, readiness and startup
  probe whose paths are each as long as kausa keeps (128 bytes).
- --unschedulable writes, in namespaces named unsched-NN instead of scale-NN, Deployments whose
  Pods are bound to no node and that the scheduler cannot place, with the scheduling record at
  its caps (src/record.rs): 8 node selector keys, 8 required node affinity requirements, 4
  required Pod affinity and 4 anti-affinity terms and 8 tolerations, each key 128 bytes long. No
  node has the labels, so the Pods stay Pending. They can be deleted, with their namespaces.

One more, added on 2026-11-02 for the measurement of the list pages
(docs/research/2026-11-02-list-pages.md):

- --forged N writes only a namespace forged-00 with N Deployments forged-NNN of zero replicas,
  each with one annotation, bench.example.com/padding, of 256,000 bytes (under the API server's
  256 KiB limit for all of an object's annotations), so that a list page of Deployments is as
  large as the API server allows. Create them with `kubectl create -f -`, never `kubectl apply`:
  apply would add a last-applied-configuration annotation holding the whole object again, which
  doubles the size and goes over the limit. Run it after the other objects, in the same cluster.
  The Deployment controller copies the annotation to each Deployment's ReplicaSet, so 500 of
  them take about 256 MB of etcd; kausa lists Deployments, never ReplicaSets.

Four more, added on 2026-11-28 for the measurements of ADR 0028
(docs/how-to/measure-incidents.md):

- --prefix P puts every namespace under P: P-scale-NN, P-unsched-NN, P-parked-NN, P-failing-NN
  and P-forged-00, so that a measurement can find and delete all of them.
- --parked writes, in namespaces named parked-NN, Deployments whose Pods ask for a scheduler that
  does not exist (schedulerName bench-parked): they stay Pending with no PodScheduled condition,
  so no rule of kausa's fires on them, no node or kubelet is needed, and they can be deleted with
  their namespaces. No fake node is written. Their progressDeadlineSeconds is 7200: with the
  default 600, a Deployment still waiting for its Pods ten minutes after it was created reports
  ProgressDeadlineExceeded, which is kausa's D014, and 10,000 Pods take longer than that.
- --failing N writes only N Deployments fail-NNNN of one replica, 128 to a namespace failing-NN,
  whose Pods ask for a node label no node has: each Pod becomes Unschedulable, so each Deployment
  is one D005 incident with its own fingerprint once it has settled. They can be deleted.
- --padded M, with --failing, gives the first M of them the 256,000-byte annotation of --forged,
  which the Deployment controller copies to each one's ReplicaSet: the owner lookup's metadata
  get of such a ReplicaSet returns it.

Two more, added on 2026-12-09 for ADR 0029's bars 3 and 4 (docs/how-to/measure-ends.md):

- --longest, with --failing, gives each namespace, Deployment and container the longest name
  that still yields Pods: a namespace and a container name are DNS labels of 63 bytes; a
  Deployment's name is 242 bytes, since its ReplicaSet's name adds a dash and a hash of up to 10
  characters and must stay within 253 (a reading of the Deployment controller, not tested
  beyond a run). The selector label keeps the short name, since a label value is at most 63.
- --per-namespace K, with --failing, puts K Deployments in each failing-NN namespace instead of
  128: 500 Deployments at 5 a namespace fill 100 namespaces.

One more, added on 2026-12-10 for ADR 0029's bar 6:

- --deadline S, with --failing, gives each Deployment progressDeadlineSeconds S instead of the
  default 600: a Deployment created more than ten minutes before its Pods are gone reports
  ProgressDeadlineExceeded, kausa's D014, which its own D005 handles and whose closing kausa
  counts no-incident.

Usage: python3 thousands-of-pods.py [--prefix P] [--probes] [--unschedulable | --parked]
       [namespaces] [deployments per namespace] [replicas]
       python3 thousands-of-pods.py [--prefix P] --forged N
       python3 thousands-of-pods.py [--prefix P] --failing N [--padded M] [--longest]
       [--per-namespace K] [--deadline S]
"""
import sys

argv = sys.argv[1:]
if argv in (["-h"], ["--help"]):
    print(__doc__)
    sys.exit(0)


def option(name, digits=True):
    """Removes option `name` and its value from argv and returns the value, or None."""
    if name not in argv:
        return None
    at = argv.index(name)
    if at + 1 >= len(argv) or (digits and not argv[at + 1].isdigit()):
        sys.exit(f"{name} needs a {'count' if digits else 'value'}")
    value = argv[at + 1]
    del argv[at : at + 2]
    return int(value) if digits else value


forged = option("--forged")
failing = option("--failing")
padded = option("--padded")
per_namespace = option("--per-namespace")
if per_namespace is not None and not 1 <= per_namespace <= 128:
    sys.exit("--per-namespace takes 1 to 128")
failing_deadline = option("--deadline")
if failing_deadline is not None and failing_deadline < 1:
    sys.exit("--deadline takes 1 or more")
longest = "--longest" in argv
if longest:
    argv.remove("--longest")
ns_prefix = option("--prefix", digits=False)
if ns_prefix is not None and not ns_prefix.replace("-", "").isalnum():
    sys.exit("--prefix takes letters, digits and dashes")
flags = {a for a in argv if a.startswith("--")}
unknown = flags - {"--probes", "--unschedulable", "--parked"}
if unknown:
    sys.exit(f"unknown option: {sorted(unknown)[0]}")
positional = [a for a in argv if not a.startswith("--")]
if forged is not None and (flags or positional or failing is not None):
    sys.exit("--forged takes no other option or argument")
if failing is not None and (flags or positional):
    sys.exit("--failing takes no other option or argument but --padded and --prefix")
if padded is not None and failing is None:
    sys.exit("--padded needs --failing")
if (longest or per_namespace is not None or failing_deadline is not None) and failing is None:
    sys.exit("--longest, --per-namespace and --deadline need --failing")
if {"--unschedulable", "--parked"} <= flags:
    sys.exit("--unschedulable and --parked exclude each other")
args = positional + ["20", "50", "3"][len(positional) :]
namespaces, deployments, replicas = (int(a) for a in args)
probes, unschedulable = "--probes" in flags, "--unschedulable" in flags
parked = "--parked" in flags


def namespace(kind):
    """A namespace's name prefix, under --prefix when given."""
    return kind if ns_prefix is None else f"{ns_prefix}-{kind}"


def key(kind, index):
    """A qualified name of exactly 128 bytes, MAX_KEY_BYTES: a 64-byte DNS subdomain prefix, a
    slash and a 63-byte name. Invented, and on no node."""
    prefix = f"bench-{kind}-{index}".ljust(56, "y") + ".example"
    name = f"{kind}-{index}-".ljust(63, "x")
    return f"{prefix}/{name}"


def path(kind):
    """An HTTP probe path of exactly 128 bytes, MAX_PROBE_PATH_BYTES."""
    return f"/bench-{kind}-probe-".ljust(128, "p")


def probe(kind):
    return f"{kind}Probe: {{httpGet: {{path: {path(kind)}, port: 8080}}}}"


def container(name="app"):
    fields = [f"name: {name}", "image: registry.k8s.io/pause:3.10"]
    if probes:
        fields += [
            "resources: {requests: {cpu: 5m, memory: 8Mi}, limits: {cpu: 50m, memory: 32Mi}}",
        ] + [probe(kind) for kind in ("liveness", "readiness", "startup")]
    return "{" + ", ".join(fields) + "}"


def scheduling():
    """The Pod spec's scheduling fields at the caps of src/record.rs."""
    selector = ", ".join(f'"{key("selector", i)}": "v"' for i in range(8))
    requirements = ", ".join(
        f'{{key: "{key("affinity", i)}", operator: In, values: ["v"]}}' for i in range(8)
    )
    no_pod = "labelSelector: {matchLabels: {app: bench-no-such-pod}}"
    affinity = ", ".join(f'{{{no_pod}, topologyKey: "{key("topology", i)}"}}' for i in range(4))
    anti = ", ".join(f'{{{no_pod}, topologyKey: "{key("anti", i)}"}}' for i in range(4))
    tolerations = ", ".join(
        f'{{key: "{key("toleration", i)}", operator: Exists, effect: NoSchedule}}'
        for i in range(8)
    )
    return f"""      nodeSelector: {{{selector}}}
      affinity:
        nodeAffinity:
          requiredDuringSchedulingIgnoredDuringExecution:
            nodeSelectorTerms: [{{matchExpressions: [{requirements}]}}]
        podAffinity:
          requiredDuringSchedulingIgnoredDuringExecution: [{affinity}]
        podAntiAffinity:
          requiredDuringSchedulingIgnoredDuringExecution: [{anti}]
      tolerations: [{tolerations}]"""


PADDING_BYTES = 256_000

if forged is not None:
    print(f"apiVersion: v1\nkind: Namespace\nmetadata: {{name: {namespace('forged')}-00}}")
    padding = "x" * PADDING_BYTES
    for d in range(forged):
        print(f"""---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: forged-{d:03d}
  namespace: {namespace('forged')}-00
  annotations: {{bench.example.com/padding: "{padding}"}}
spec:
  replicas: 0
  selector: {{matchLabels: {{app: forged-{d:03d}}}}}
  template:
    metadata: {{labels: {{app: forged-{d:03d}}}}}
    spec:
      containers: [{{name: app, image: registry.k8s.io/pause:3.10}}]""")
    sys.exit(0)

# Deployments in one namespace of --failing.
FAILING_PER_NAMESPACE = 128

if failing is not None:
    step = per_namespace or FAILING_PER_NAMESPACE
    progress = ""
    if failing_deadline is not None:
        progress = f"\n  progressDeadlineSeconds: {failing_deadline}"
    for d in range(failing):
        if d % step == 0:
            n = d // step
            ns = f"{namespace('failing')}-{n:02d}"
            if longest:
                ns = f"{ns}-".ljust(63, "l")
            print(f"---\napiVersion: v1\nkind: Namespace\nmetadata: {{name: {ns}}}")
        name = f"fail-{d:04d}"
        full = f"{name}-".ljust(242, "n") if longest else name
        annotations = ""
        if padded is not None and d < padded:
            annotations = f'\n  annotations: {{bench.example.com/padding: "{"x" * PADDING_BYTES}"}}'
        print(f"""---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: {full}
  namespace: {ns}{annotations}
spec:
  replicas: 1{progress}
  selector: {{matchLabels: {{app: {name}}}}}
  template:
    metadata: {{labels: {{app: {name}}}}}
    spec:
      nodeSelector: {{bench.example.com/no-such-node: "true"}}
      containers: [{container("app-".ljust(63, "c") if longest else "app")}]""")
    sys.exit(0)

if unschedulable:
    placement, prefix = scheduling(), namespace("unsched")
elif parked:
    placement, prefix = "      schedulerName: bench-parked", namespace("parked")
    # Longer than a run: a parked Deployment must not report ProgressDeadlineExceeded (D014).
    deadline = "\n  progressDeadlineSeconds: 7200"
else:
    placement = "      nodeName: fake-1\n      tolerations: [{operator: Exists}]"
    prefix = namespace("scale")
    print("""apiVersion: v1
kind: Node
metadata:
  name: fake-1
  labels: {kubernetes.io/hostname: fake-1}
spec:
  taints: [{key: fake, value: "true", effect: NoSchedule}]""")
if not parked:
    deadline = ""
for n in range(namespaces):
    print(f"---\napiVersion: v1\nkind: Namespace\nmetadata: {{name: {prefix}-{n:02d}}}")
    for d in range(deployments):
        print(f"""---
apiVersion: apps/v1
kind: Deployment
metadata: {{name: app-{d:03d}, namespace: {prefix}-{n:02d}}}
spec:
  replicas: {replicas}{deadline}
  selector: {{matchLabels: {{app: app-{d:03d}}}}}
  template:
    metadata: {{labels: {{app: app-{d:03d}}}}}
    spec:
{placement}
      containers: [{container()}]""")
