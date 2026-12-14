# kausa

![repository: public](https://img.shields.io/badge/repository-public-bc4c00) ![internet: no](https://img.shields.io/badge/internet-no-0969da "kausa serves nothing on the internet") ![status: in development](https://img.shields.io/badge/status-in%20development-9a6700)

![license: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-0969da) ![rust: 1.99+](https://img.shields.io/badge/rust-1.99%2B-0969da) [![CI](https://github.com/fedeam/kausa/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/fedeam/kausa/actions/workflows/ci.yml) [![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/fedeam/kausa/badge)](https://scorecard.dev/viewer/?uri=github.com/fedeam/kausa) [![OpenSSF Best Practices](https://www.bestpractices.dev/projects/16024/badge)](https://www.bestpractices.dev/projects/16024)

> **What it does:** when a workload fails, kausa groups its failures into one incident and reports
> it as facts in a Kubernetes Event on the failing object, with or without a model (on `main`, not
> yet released); with a model
> endpoint it adds a redacted, budgeted LLM explanation, marked as the model's.
>
> **Who it is for:** people who run Kubernetes and want a readable first answer in `kubectl
> describe`, from a model of their choice, including one served inside the cluster.
>
> **Status: pre-alpha.** The latest release,
> [v0.6.3](https://github.com/fedeam/kausa/releases/tag/v0.6.3), publishes a signed image for
> linux/amd64 and linux/arm64 and the Helm chart; see [Limits / Known gaps](#limits--known-gaps).
> Status as of 2026-12-10: the `Detected` Event, facts without a model, `--incidents` and
> `--report-remediations` are on `main`, not yet released; they are under `Unreleased` in the
> [Changelog](CHANGELOG.md), and v0.6.3 writes only the model's `Explained` Event.
>
> The `internet: no` badge means kausa serves nothing on the internet: it only calls the Kubernetes
> API server, the model endpoint you configure and, if you set one, one webhook.

A tiny Kubernetes controller that reports failing workloads and, optionally, explains them with an LLM: one `Detected` Event of facts per incident, with or without a model (on `main`, not yet released), and with a model endpoint one redacted, budgeted explanation, marked as the model's, written as an Event on the object itself. It reads the cluster and writes nothing but its own Events and, with `--history` (off by default), its own Explanation objects, with `--incidents` (off by default; on `main`, not yet released), its own Incident objects and, with `--leader-lease` (the chart's `replicaCount: 2`), a merge patch of the `spec` of its one Lease.

## The problem

A Deployment's three replicas are crashing. The facts are spread over several places:

```text
$ kubectl get pods -n shop
NAME                   READY   STATUS             RESTARTS      AGE
api-7d9c8b6f4d-2xkqp   0/1     CrashLoopBackOff   6 (40s ago)   7m
api-7d9c8b6f4d-8hn2w   0/1     CrashLoopBackOff   6 (35s ago)   7m
api-7d9c8b6f4d-wq7lc   0/1     CrashLoopBackOff   6 (38s ago)   7m

$ kubectl logs -n shop api-7d9c8b6f4d-2xkqp --previous
Error: connect ECONNREFUSED 192.0.2.10:5432
    at TCPConnectWrapper.afterConnect [as oncomplete] (node:net:1555:16)
```

Someone has to connect the crash loop, the exit code, the log line and the owner, and know what
they usually mean.

## What kausa does

kausa watches Warning events, Pod status and Deployments. When a failure persists, it groups the
failing Pods of one workload into one incident, takes the relevant status, events and last log
lines. On `main`, not yet released, it writes a `Detected` Event on the Deployment with the facts it read, such as the
detection, the reason and the exit code, with or without a model. With `--endpoint` it also
redacts the context and asks one OpenAI-compatible model endpoint for an explanation, within a
call and token budget, and writes the answer as another Event, marked `Model's explanation, not
verified:`. Neither Event waits for the other, so either can be written first:

```text
$ kubectl describe deployment -n shop api
...
Events:
  Type     Reason     Age   From   Message
  ----     ------     ----  ----   -------
  Warning  Detected   45s   kausa  crash loop (D001). Sample: container api, reason
                                   CrashLoopBackOff, exit code 1. Pods seen failing: 3. Pods
                                   now: 3.
  Normal   Explained  20s   kausa  Model's explanation, not verified: 3 of 3 pods crash on
                                   start: the app cannot reach its PostgreSQL server
                                   (connection refused on port 5432). Likely cause: the
                                   database is down or the address in the app's configuration
                                   is wrong. Check: 1. the database Service has ready
                                   endpoints 2. the host and port the app uses (confidence:
                                   medium)
```

The `Detected` Event and the `Model's explanation, not verified:` mark are on `main`, not yet
released: v0.6.3 writes only the `Explained` Event, without the mark, and only with `--endpoint`.
The `Explained` Event of this shape was seen on a live cluster on 2026-10-26, before the mark; the
wording is the model's. The `Detected` line is written by hand from the format of [Detection and
redaction rules](docs/reference/rules.md#fact-statements), not seen live. What the model saw was
`deployment-1` in `namespace-1` and `<redacted:ip>:5432`; kausa maps the names back before writing
the Event.

## Try it

In a throwaway [kind](https://kind.sigs.k8s.io) cluster, with Docker, kind, kubectl and Helm. In
dry-run kausa logs the redacted request of each incident and sends nothing:

```sh
kind create cluster --name kausa-try
helm install kausa oci://ghcr.io/fedeam/charts/kausa --version 0.6.3 \
  -n kausa --create-namespace --set rbac.scope=cluster --set dryRun=true
kubectl create deployment crasher --image=ghcr.io/fedeam/kausa:0.6.3 -- /kausa --no-such-flag
kubectl -n kausa logs deploy/kausa -f    # an incident and its request after about a minute
kind delete cluster --name kausa-try
```

To have it explain, point it at a model: [Install kausa with
Helm](docs/how-to/install-with-helm.md). Then, with a chart that has the test (from v0.5.0), check
the endpoint, the key and the model with one synthetic request, which prints the step that failed
and a hint:

```sh
helm test kausa -n kausa --logs
```

## What leaves the cluster

The context of an incident goes only to the one endpoint you configure, and only after three
deterministic steps:

1. **An allowlist of fields:** detection, kinds, container states and exit codes, restart counts,
   Warning events of the incident and, for crash loops, out-of-memory kills and failed Jobs, a
   capped log tail. Never labels,
   annotations, environment variables, command lines or anything from a Secret or a ConfigMap,
   which kausa cannot read.
2. **Pseudonyms for names:** namespaces, workloads, Pods, containers, nodes and private registries
   become `namespace-1`, `deployment-1` and so on, numbered deterministically.
3. **Pattern redaction** of free text: IP addresses, email addresses, credentials in URLs, bearer
   tokens, JWTs, private keys, values of secret-named keys, known token formats, high-entropy
   strings and hostnames.

Point the endpoint at a model served in your cluster (Ollama, vLLM or any OpenAI-compatible
server) and nothing leaves it. `--dry-run` shows the exact requests without sending them. The
full list: [Data sent to the provider](docs/reference/data-sent-to-the-provider.md).

Optionally, and off by default (since v0.3.0), kausa also posts to one webhook of yours, as JSON,
to a Slack incoming webhook or to a Telegram chat, each new explanation and, since the release
after v0.6.3, each settled incident, with or without a model: the rule, the facts, the fingerprint
and the explanation when there is one, with the real names of the namespace and the workload only,
never a log line or the request ([Data sent in
notifications](docs/reference/data-sent-in-notifications.md)).

## Design principles

- **Read-only, except for its Events.** It reads Pods, Events, and the metadata of ReplicaSets
  and Jobs to follow owners, and Deployments for stuck rollouts (`--no-rollouts` turns that off);
  `pods/log` only for crash loops, out-of-memory kills and failed Jobs, and that can be turned
  off. It never reads Secrets or ConfigMaps, and the only thing it
  writes is Events and, with `--history`, its own Explanations, with `--incidents` (the chart's
  `incidents.enabled`), its own Incidents, and, with `--leader-lease` (the
  chart's `replicaCount: 2`), a merge patch of the `spec` of its one Lease
  ([Permissions](docs/reference/permissions.md)). With `--report-remediations` (the chart's
  `incidents.reportRemediations`), it also reads kurita's Remediations, to report what kurita
  proposed for an Incident. It still changes no workload, executes nothing, and never acts on a
  model's answer or on a Remediation: it only reports one.
- **Deterministic before the model.** Detection, grouping, fingerprints and redaction are rules,
  tested like code. One incident is one request.
- **Cluster text is untrusted.** Logs and event messages are data inside the prompt. The model
  gets no tools, its answer must match a schema, and kausa never acts on it.
- **Budgeted.** Caps on calls per hour and per day and on tokens per request; the hourly budget
  refills at a steady rate from a start burst of three calls, so a restart does not refill it, and
  incidents wait in the queue for it; repeated incidents reuse the stored explanation.
- **Small.** One static binary for linux/amd64 and linux/arm64, a distroless non-root image of
  about 4.5 MB compressed (4.3 MB for arm64, 4.6 MB for amd64), and a small record per Pod and
  per Warning event instead of a cache of whole objects: 2 MiB and 0.67 seconds of CPU in 22
  minutes on a Raspberry Pi 4 with 96 Pods, in dry-run, and 31 MiB with 10,000 Pods, ready 1.6
  seconds after start (once each: [Memory and CPU on a Raspberry Pi
  4](docs/research/2026-10-26-resource-use-on-a-raspberry-pi.md), [Thousands of
  Pods](docs/research/2026-10-28-thousands-of-pods.md)).
- **No UI.** Events, logs and Prometheus metrics, which every existing tool already reads.

## How it relates to other tools

Checked on 2026-10-23 against each project's repository, charts and documentation; the details and
sources are in [Competitive landscape](docs/research/2026-10-23-competitive-landscape.md).

- **[k8sgpt](https://github.com/k8sgpt-ai/k8sgpt)** and its
  **[operator](https://github.com/k8sgpt-ai/k8sgpt-operator)** (CNCF Sandbox) run deterministic
  analyzers and explain their results with a model, from many providers including local ones. The
  operator reconciles on a 30-second interval and stores results in a custom resource; its
  anonymization masks object names but not log or event text, and the roles it installs read
  Secrets. kausa watches instead of polling, groups a workload's failures into one request,
  redacts the content as well as the names, and never reads Secrets. k8sgpt does much more: many
  analyzers, an MCP server, integrations and a large community.
- **[HolmesGPT](https://github.com/HolmesGPT/holmesgpt)** (CNCF Sandbox) is an agentic
  investigator: the model calls tools (Kubernetes, Prometheus, logs and more) in a loop and can
  dig into hard problems. kausa makes one tool-less call per incident, which costs less, is
  easier to bound and gives injected text fewer ways in, but sees only what it sends.
- **[kagent](https://github.com/kagent-dev/kagent)** (CNCF Sandbox) is a framework for building AI
  agents that run in Kubernetes. kausa is a single-purpose controller, not a framework.
- **[kwatch](https://github.com/abahmed/kwatch)** watches for failures, correlates them and sends
  notifications, without a model, under the Elastic License 2.0. kausa adds the explanation and is
  `MIT OR Apache-2.0`.

## Status

Pre-alpha. v0.6.3 is released (2026-11-20). What there is, with what is on `main` and not yet
released marked as such (the `Detected` Event, the webhook without a model, `--notify-max-per-hour`,
`--incidents` and `--report-remediations`; see `Unreleased` in the [Changelog](CHANGELOG.md)):

- **Detection, facts and explanation:** `kausa run` watches Pods, Warning events and Deployments,
  in the whole cluster or in a list of namespaces, and groups failures by workload. On `main`, not
  yet released, for each settled incident it writes a `Detected` Event on the failing workload,
  with or without a model: one line of facts that kausa read, never text a tenant or a model wrote ([Detection and redaction
  rules](docs/reference/rules.md#fact-statements)). With `--endpoint` it also builds a redacted
  context with the failed container's log, asks the model within a call budget (or logs the
  request with `--dry-run`), reuses explanations of repeated incidents and writes each explanation
  as another Event, marked as the model's and not verified; neither Event waits for the other, so
  either can be written first. What kausa does not watch is listed in [Detection and redaction
  rules](docs/reference/rules.md#what-kausa-watches-and-what-it-does-not).
- **Metrics:** Prometheus metrics with `--metrics-address`, with alert rules for them in
  `deploy/prometheus/` ([Alerts](docs/reference/alerts.md)); the log lines are JSON ([Command line
  and log format](docs/reference/command-line.md)).
- **Optional, off by default:** with `--history`, each incident's explanations are kept in an
  Explanation object; with `--notify-url-file`, each new explanation is posted to one webhook (on
  `main`, not yet released: each settled incident too, with or without a model); with the chart's `replicaCount: 2`, a standby
  replica takes over through a Lease.
- **Safety of the answer:** it redacts the model's answer as it redacts the request, withholds an
  answer that holds a listed destructive command, and holds its calls behind a breaker while the
  endpoint fails; `kausa check-endpoint` (the chart's `helm test`) checks the endpoint on demand.
- **Distribution:** the image is published at `ghcr.io/fedeam/kausa`, signed with cosign and with
  SLSA build provenance, and the chart is attached to each [GitHub
  release](https://github.com/fedeam/kausa/releases), next to its signed checksums; how to verify
  them is in the release notes. From v0.6.0 the chart is also published at
  `oci://ghcr.io/fedeam/charts/kausa`, signed and with provenance, and each image gets an attested
  CycloneDX SBOM of a binary built with `cargo auditable`, whose crate list scanners can read from
  the image.
- **Measured, once each and on small setups:** on five seeded failures with the same small local
  model, kausa used 5 model calls and 2,948 tokens where k8sgpt used 12 calls and 5,128 ([Tokens
  per incident compared with k8sgpt](docs/research/2026-10-26-tokens-compared-with-k8sgpt.md)); on
  a Raspberry Pi 4 it used about 2 MiB of memory ([Memory and CPU on a Raspberry Pi
  4](docs/research/2026-10-26-resource-use-on-a-raspberry-pi.md)), and 4.4 MiB while explaining
  21 incidents ([Memory and CPU with
  explanations](docs/research/2026-11-09-resource-use-with-explanations.md)).
- **Tested with:** Ollama and small local models, and on 2026-10-30 with a hosted provider over
  HTTPS: the released v0.4.0 image against the OpenAI-compatible endpoint of Google's Gemini API
  (`gemini-3.5-flash-lite`).

What is missing is listed under [Limits / Known gaps](#limits--known-gaps). What has changed so
far, release by release, is in the [Changelog](CHANGELOG.md).

## Limits / Known gaps

- **Small models explain in generic terms.** In the scored runs, the small local models missed
  signatures a fixed rule could state from fields already sent, invented a Pod or a workload for
  the incidents whose request has no Pod, and treated a Job's failure reason and its log as
  competing causes ([Explanation quality of local models against known
  causes](docs/research/2026-11-02-explanation-quality.md)). The wording is the model's; kausa
  does not check that it is right.
- **A fixed set of rules.** Only the failures the detection rules cover are explained; the list is
  in [Detection and redaction rules](docs/reference/rules.md), and a new rule needs a change to
  kausa ([Add a detection or redaction rule](docs/how-to/add-a-rule.md)).
- **It does not look at metrics or traces.** It sends one tool-less request built from the
  cluster's Pods, Events, Deployments and a capped log tail, so it sees only what it sends.
  Reading metrics backends is out of scope ([0001. Build a small, read-only explainer that writes
  one redacted explanation per incident](docs/adr/0001-scope-and-positioning.md)); for an
  investigation that calls tools, see HolmesGPT above.
- **The soak ran in dry-run, on v0.5.1.** Over seven days on a small ARM cluster, two replicas
  did not restart, stayed under 10 MiB of working set and did not grow ([Seven days of v0.5.1 in
  dry-run](docs/research/2026-11-23-seven-days-in-dry-run.md)). They called no model, so how the
  call budget, the queue and the breaker behave over days is not measured, and neither is a
  later release. The peak at scale kept the chart's memory limit at `192Mi`: with 10,000
  unschedulable Pods the chart's Pod peaked at 120 MiB, too close to `128Mi` ([The scale
  gate](docs/research/2026-11-24-the-scale-gate.md)).
- **Argo CD and the standby replica.** With `replicaCount: 2`, Argo CD's default
  `resource.exclusions` skip `coordination.k8s.io/Lease`, so an Application of the chart never
  creates the Lease and neither replica leads. The fix, released in v0.6.2
  ([Changelog](CHANGELOG.md)), makes the error hint name this case; the Lease is created once by
  hand, as [Install kausa with Helm](docs/how-to/install-with-helm.md) describes
  ([#79](https://github.com/fedeam/kausa/issues/79)). kausa still never creates the Lease.

## Build from source

With Rust installed through [rustup](https://rustup.rs), which picks up the toolchain pinned in
`rust-toolchain.toml`:

```sh
cargo build --locked
cargo run --locked -- --help
# Watch the cluster of the kubeconfig's current context, log incidents and write their
# Detected Events (add --no-events to write nothing):
cargo run --locked -- run
# Also log the redacted request each incident would send:
cargo run --locked -- run --dry-run
# Ask a model served by Ollama on this machine:
cargo run --locked -- run --endpoint http://127.0.0.1:11434/v1 --model qwen3:0.6b --allow-http
```

`kausa run` uses the current context of your kubeconfig and needs read access to Pods, their
logs, Events, ReplicaSets, Jobs and, unless `--no-rollouts`, Deployments, and, without
`--no-events` or `--dry-run`, permission to create and patch Events; it has no flag to pick a
context, so check `kubectl config current-context` first, or follow [Try kausa against a cluster
with a local model](docs/how-to/try-with-a-local-model.md) to put a read-only proxy in front of
it.

To run it in a cluster, install the released chart, which uses the published image: [Install
kausa with Helm](docs/how-to/install-with-helm.md). To run your own build, build the image
(`docker build --target runtime -t <registry>/kausa:<tag> .`), push it, and install the chart with
`--set rbac.scope=cluster --set image.repository=<registry>/kausa --set image.tag=<tag>`
(`rbac.scope` is required; `namespaced` with `rbac.namespaces` limits kausa to those namespaces).

## Documentation

- [Documentation front page](docs/index.md)
- [Architecture](docs/explanation/architecture.md) and the [map of the code](ARCHITECTURE.md)
- [Detection and redaction rules](docs/reference/rules.md)
- [Data sent to the provider](docs/reference/data-sent-to-the-provider.md)
- [Permissions](docs/reference/permissions.md)
- [Command line and log format](docs/reference/command-line.md)
- [Alerts](docs/reference/alerts.md)
- [Helm chart](docs/reference/helm-chart.md)
- [Explanation resource](docs/reference/explanation-resource.md)
- [Data sent in notifications](docs/reference/data-sent-in-notifications.md)
- [Install kausa with Helm](docs/how-to/install-with-helm.md)
- [Send notifications to Slack, Telegram or a webhook](docs/how-to/send-notifications.md)
- [Try kausa against a cluster with a local model](docs/how-to/try-with-a-local-model.md)
- [Set up a development environment and run the checks](docs/how-to/develop.md)
- [Add a detection or redaction rule](docs/how-to/add-a-rule.md)
- [Competitive landscape](docs/research/2026-10-23-competitive-landscape.md),
  [tokens compared with k8sgpt](docs/research/2026-10-26-tokens-compared-with-k8sgpt.md) and
  [memory and CPU on a Raspberry Pi 4](docs/research/2026-10-26-resource-use-on-a-raspberry-pi.md)
- [Security policy](SECURITY.md)
- [Changelog](CHANGELOG.md)
- [Instructions for coding agents](AGENTS.md)

## Contributing

Issues, pull requests and reviews happen on GitHub, at <https://github.com/fedeam/kausa>. Pull
requests are squash-merged there, so the pull request title, with GitHub's ` (#<number>)` after
it, becomes the commit header on `main` and follows Conventional Commits with a scope
(`type(scope): subject`). See [Contributing to kausa](CONTRIBUTING.md); notable changes go in the
[Changelog](CHANGELOG.md). Everyone taking part follows the [Contributor Covenant Code of
Conduct](CODE_OF_CONDUCT.md).

## Maintainer

kausa is made by [FedeAM](https://fedeam.com), who writes about it and other projects at
[fedeam.com/proyectos](https://fedeam.com/proyectos/) (in Spanish).

## License

Licensed under either of

 * Apache License, Version 2.0
   ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
 * MIT license
   ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option. The same two texts are in [`LICENSES/`](LICENSES/), the layout of the REUSE
specification, for tools that look for it.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
