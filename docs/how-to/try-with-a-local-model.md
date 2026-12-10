# Try kausa against a cluster with a local model

Run `kausa run` from your machine against a cluster you can read, with a model served by Ollama on
the same machine, so that nothing leaves it; and, if you want, through a `kubectl proxy` that only
lets kausa's own reads through.

Status as of 2026-12-10, for the commands below with kausa's default options (v0.6.3 and `main`):
kausa logs each incident, the redacted request and the model's explanation, and writes the
explanation as an Event on the failing workload unless `--no-events`. Tested on 2026-10-26
with Ollama 0.9.2 and the model `qwen3:0.6b` against Kubernetes v1.36.5 (k3s). The Deployment
watch, released in v0.4.0, adds a path to the proxy of step 2 (two with
`--namespace`); kausa ran through that proxy in kind on 2026-10-29 (below).

## Before you start

- A cluster you may read, and `kubectl` working against it. kausa reads Pods, Warning events,
  Deployments (unless `--no-rollouts`), the metadata of ReplicaSets and Jobs, and the logs of
  failed containers, and writes Events
  ([Permissions](../reference/permissions.md)). To keep it strictly read-only, add `--no-events`.
- [Ollama](https://ollama.com) installed, and a model pulled (`ollama pull qwen3:4b` is about
  2.5 GB, `qwen3:0.6b` about 500 MB; see [Which model is good enough](#which-model-is-good-enough)).
- kausa built from source ([Set up a development environment and run the
  checks](develop.md)): `cargo build --locked --release`.

## Steps

1. **Start the model server** and check its OpenAI-compatible endpoint, which lists the pulled
   models:

   ```sh
   OLLAMA_HOST=127.0.0.1:11434 ollama serve &
   curl -s http://127.0.0.1:11434/v1/models
   ```

   Then check it the way kausa calls it (from v0.5.0), with one synthetic request and no cluster:

   ```sh
   ./target/release/kausa check-endpoint --endpoint http://127.0.0.1:11434/v1 --allow-http \
     --model qwen3:0.6b
   ```

   It prints one `endpoint check` line and exits `0` when the model answered with kausa's JSON;
   otherwise the line's `cause` and `hint` say what to fix ([Command line and log
   format](../reference/command-line.md#kausa-check-endpoint)). On 2026-11-02, with Ollama 0.9.2,
   `qwen3:0.6b` and `qwen3:4b` passed in about 2 and 4 seconds, a model that is not pulled
   failed with `cause` `not_found`, the URL without `/v1` with `not_found` too, and a port with
   nothing listening with `connection`. `qwen3:0.6b` with `--no-json-schema` failed with
   `invalid_answer`: without structured output, its answer was not JSON.

2. **Optionally, put a read-only proxy between kausa and the cluster.** `kubectl proxy` uses your
   own credentials, so kausa gets none; the filters let through only the requests kausa makes and
   refuse every write. Replace `<context>` with the context of the cluster you mean:

   ```sh
   kubectl --context=<context> proxy --address=127.0.0.1 --port=18001 \
     --reject-methods='^(POST|PUT|PATCH|DELETE)$' \
     --accept-paths='^/version$|^/api/v1/pods$|^/apis/events\.k8s\.io/v1/events$|^/apis/apps/v1/deployments$|^/apis/apps/v1/namespaces/[^/]+/replicasets/[^/]+$|^/apis/batch/v1/namespaces/[^/]+/jobs/[^/]+$|^/api/v1/namespaces/[^/]+/pods/[^/]+/log$' &
   ```

   `^/apis/apps/v1/deployments$` is the Deployment watch's list and watch; without it, run kausa
   with `--no-rollouts`, or it is never ready (it keeps explaining the rest). `--accept-paths`
   matches the path without its query (`?watch=true&…`): on 2026-10-29, kausa built from the v0.4
   branch, with `--dry-run --no-events`, ran through this proxy against a kind cluster (Kubernetes
   v1.36.4) holding more than 320 Deployments, became ready, and the proxy (`-v=4`) rejected none of its
   requests. The namespaced paths below were not run. The filter fits the default options only:
   `--history`, `--incidents`, `--leader-lease` and `--report-remediations`, all off by default,
   send requests to more paths (kausa's Explanations and Incidents under
   `kausa.fedeam.com/v1alpha1`, the Lease under `coordination.k8s.io/v1` and kurita's Remediations
   under `kurita.fedeam.com/v1alpha1`). The first three write, so behind this proxy they need
   their paths in `--accept-paths` and `--reject-methods` relaxed; `--report-remediations` only
   reads the Remediations, but it needs `--incidents`. None of that was tried.

   Then a kubeconfig with no credentials that points at it:

   ```sh
   cat > kubeconfig-proxy <<'EOF'
   apiVersion: v1
   kind: Config
   clusters: [{name: proxy, cluster: {server: "http://127.0.0.1:18001"}}]
   users: [{name: none, user: {}}]
   contexts: [{name: proxy, context: {cluster: proxy, user: none}}]
   current-context: proxy
   EOF
   export KUBECONFIG=$PWD/kubeconfig-proxy
   ```

   This proxy refuses every write, so run kausa with `--no-events` behind it. To let it write its
   Events in one namespace only (`<namespace>`), use `--reject-methods='^(PUT|DELETE)$'` and add
   `|^/apis/events\.k8s\.io/v1/namespaces/<namespace>/events(/[^/]+)?$` to `--accept-paths`: the
   other accepted paths are kausa's reads, and kausa sends no writes to them.

   To watch only some namespaces (step 3's `--namespace`), let through the namespaced paths of the
   two watches instead of the cluster-wide ones: replace `^/api/v1/pods$` with
   `^/api/v1/namespaces/<namespace>/pods$` and `^/apis/events\.k8s\.io/v1/events$` with
   `^/apis/events\.k8s\.io/v1/namespaces/<namespace>/events$`, and `^/apis/apps/v1/deployments$`
   with `^/apis/apps/v1/namespaces/<namespace>/deployments$` (or
   `^/apis/apps/v1/namespaces/[^/]+/deployments$`), one set per namespace (or
   `(shop|payments)` in place of `<namespace>`). The other paths are already per namespace, and
   kausa only follows them in the namespaces it watches.

   Without the proxy, kausa uses the current context of your kubeconfig: check
   `kubectl config current-context` first.

3. **See what would leave**, without sending anything:

   ```sh
   ./target/release/kausa run --dry-run
   ```

   Each `request` line holds the exact body kausa would send: placeholders instead of names,
   `<redacted:…>` markers instead of addresses and secrets, and the counts per redaction rule.

   To look at some namespaces only, add `--namespace <name>` once per namespace, for example
   `./target/release/kausa run --dry-run --namespace shop`; the `started` line lists them.

4. **Ask the local model:**

   ```sh
   ./target/release/kausa run --endpoint http://127.0.0.1:11434/v1 --model qwen3:0.6b --allow-http \
     --metrics-address 127.0.0.1:9090
   ```

   `--allow-http` is needed because the endpoint is plain HTTP on your machine. Each incident gets
   an `explanation` line with the real names mapped back and the tokens the endpoint reported, and
   an Event: `kubectl describe deployment <name>` shows it next to the Deployment's own events.
   Behind step 2's read-only proxy, add `--no-events`: the Event appears only without the proxy,
   or with the proxy's one-namespace write filter.
   `curl -s 127.0.0.1:9090/metrics` shows the counters.

5. **Stop** kausa with Ctrl-C, then the proxy and the model server.

## Which model is good enough

Use `qwen3:4b` or a larger model; `qwen3:0.6b` only to see the flow work. On 2026-11-02 both ran
against 20 seeded failures with a known cause, at least one per detection, graded by a fixed
keyword rubric ([Explanation quality of local models against known
causes](../research/2026-11-02-explanation-quality.md)): `qwen3:4b` passed every criterion on 15
of 20 and `qwen3:0.6b` on 10, both always with valid JSON. `qwen3:0.6b` named wrong causes for
plain signatures (a missing ConfigMap key read as CPU) and invented objects; `qwen3:4b` missed
causes that sat in a failed Job's log. Once each, an order of magnitude: one run per model, not a
benchmark. To grade another model the same way, replay a dry-run's requests with
`tests/bench/score.py` (its header shows how).

## Verify

- `started` has the server version; each failing workload gives one `incident` line once it has
  failed for a minute (a failed Job at once), then one `request` (dry-run) or `explanation`.
- With the proxy, run it with `-v=4` and look for `Filter rejecting`: kausa's requests should never
  be among them.

## If something fails

- **`cannot configure the Kubernetes client`** → no kubeconfig at `KUBECONFIG` or
  `~/.kube/config` → point `KUBECONFIG` at one.
- **`the endpoint uses plain HTTP`** → add `--allow-http`, only for an endpoint on your machine,
  in the cluster or in the same private network.
- **`kausa check-endpoint` fails** → its `cause` and `hint` say which step: `connection` (is `ollama
  serve` running, on that port?), `not_found` (`ollama pull` the model, and keep `/v1` in the URL),
  `timeout` (a large model on slow hardware: `--model-timeout 300`), `invalid_answer` (try a larger
  model, or drop `--no-json-schema`).
- **`explanation skipped` with `invalid answer`** → the model did not answer the expected JSON.
  Try `--no-json-schema` if the server does not support structured output, or a larger model.
- **`log read failed`** → the container's log is gone (the Pod was deleted, or it never ran);
  the explanation is built without it.
- **No incident at all** → nothing has been failing for a minute: kausa explains current
  failures only, not old events.
