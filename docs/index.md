# kausa — a tiny Kubernetes controller that explains failing workloads with an LLM

kausa is a Kubernetes controller for people who run small clusters and want to know why a workload
fails: it watches Warning events, Pod status and Deployments, groups the failures of one workload
into one incident and reports it as facts in a `Detected` Event on the failing object, with or
without a model. With a model endpoint it also sends a redacted context to one OpenAI-compatible
endpoint within a call and token budget and writes the explanation as another Event, marked as the
model's and not verified; neither Event waits for the other, so either can be written first. It
never reads Secrets or ConfigMaps, never changes a workload, and writes nothing but its own Events
(none with `--no-events`) and, with `--history` (off by default), its own Explanation objects,
with `--incidents` (off by default; since v0.7.0), its own immutable Incident objects, and,
with `--leader-lease` (the chart's `replicaCount: 2`), a merge patch of the `spec` of its one Lease. With
`--notify-url-file` (off by default) it also posts each new explanation to one webhook and,
since v0.7.0, each settled incident too, with or without a model.
With `--report-remediations` as well (off by default; since v0.7.0),
it reads kurita's Remediations and posts what kurita proposed for each of its Incidents; it never
acts on one.
With `--report-end` (off by default; since v0.7.0, accepted in 0029 on 2026-12-14 after its
measurement in kind and on the Raspberry Pis), it also logs and posts when
it stopped seeing an Incident's failure and, with the remediation report, whether the change of
kurita's proposed action was seen; never that the failure is resolved.

Status as of 2026-12-14: **in development** (pre-alpha). The latest release is v0.7.0
(2026-12-14), which brought the `Detected` Event, facts without a model, `--incidents`,
`--report-remediations` and `--report-end` ([Changelog](../CHANGELOG.md)). The four
implementation weekends of v0.1
are done: `kausa run` watches Pods and Warning events, groups failures by
workload, redacts their context, explains them with an OpenAI-compatible model within a call
budget (or logs the request with `--dry-run`) and writes each explanation as an Event on the
failing workload. The image and the Helm chart exist, the kind test passes, and the first
release, [v0.1.0](https://github.com/fedeam/kausa/releases/tag/v0.1.0), came out on 2026-10-28
([2026-10-28 — First release](journal/2026-10-28-first-release.md)), followed the same day by
[v0.2.0](https://github.com/fedeam/kausa/releases/tag/v0.2.0), and on 2026-10-29 by
[v0.3.0](https://github.com/fedeam/kausa/releases/tag/v0.3.0) ([2026-10-29 —
Notifications](journal/2026-10-29-notifications.md), "v0.3.0"), and on 2026-10-30 by
[v0.4.0](https://github.com/fedeam/kausa/releases/tag/v0.4.0) ([2026-10-30 — Release
v0.4.0](journal/2026-10-30-release-v0-4-0.md)), and the same day by
[v0.4.1](https://github.com/fedeam/kausa/releases/tag/v0.4.1), with the Slack fix and `R014`, and on
2026-11-03 by [v0.5.0](https://github.com/fedeam/kausa/releases/tag/v0.5.0) ([2026-11-03 — Release
v0.5.0](journal/2026-11-03-release-v0-5-0.md)), and the same day by
[v0.5.1](https://github.com/fedeam/kausa/releases/tag/v0.5.1), which recognizes a wrong Gemini key,
and [v0.5.2](https://github.com/fedeam/kausa/releases/tag/v0.5.2), a security fix of redaction,
and on 2026-11-04 by [v0.6.0](https://github.com/fedeam/kausa/releases/tag/v0.6.0), the first with
the chart on GHCR ([2026-11-04 — A system message chosen by
detection](journal/2026-11-04-system-message-by-detection.md), "Release v0.6.0"), and on 2026-11-05
by [v0.6.1](https://github.com/fedeam/kausa/releases/tag/v0.6.1), which withholds listed destructive
commands from the model's answer ([2026-11-05 — Artifact
Hub](journal/2026-11-05-artifact-hub.md), "Release v0.6.1"), and on 2026-11-09 by
[v0.6.2](https://github.com/fedeam/kausa/releases/tag/v0.6.2), which no longer counts an expired
resource version as a watch error and names Argo CD in the hint of a missing Lease ([2026-11-09 —
Release v0.6.2](journal/2026-11-09-release-v0-6-2.md)), and on 2026-11-20 by
[v0.6.3](https://github.com/fedeam/kausa/releases/tag/v0.6.3), which redacts the Pod's UID and
lists again after an error in an open watch ([2026-11-20 — Release
v0.6.3](journal/2026-11-20-release-v0-6-3.md)), and on 2026-12-14 by
[v0.7.0](https://github.com/fedeam/kausa/releases/tag/v0.7.0), which reports each incident as facts
with or without a model and adds the Incident resource, the remediation report and the end report,
all off by default ([2026-12-14 — Bar 6 with the Pods
deleted](journal/2026-12-14-bar-6-with-the-pods-deleted.md), its last part). The
repository is public on GitHub, with a private copy on the maintainer's Gitea instance, and
contributions and merges happen on GitHub ([0007. Take contributions and merge pull requests on
GitHub](adr/0007-contributions-and-merges-on-github.md)). The CI on Gitea passes since 2026-10-26
([2026-10-26 — GitHub repository and first CI
runs](journal/2026-10-26-github-repository-and-first-ci.md)). GitHub Actions run since the repository became
public, on 2026-10-27: the checks, both images and the kind test passed on their first run.
The namespaced install mode of 0013 (`kausa run --namespace`, the chart's required
`rbac.scope`) is in v0.3.0; the kind test passed in both scopes on 2026-10-28
([2026-10-28 — First release](journal/2026-10-28-first-release.md), "the namespaced install
mode"). The explanation history of 0014 (`kausa run --history`, the chart's `history` values and
the Explanation resource) is in v0.3.0 too, off by default; the kind
test passed in both scopes with it on 2026-10-28 (same journal, "explanation history"). The
notifications of 0015 (`kausa run --notify-url-file`, the chart's `notifications` values) are in
v0.3.0 too, off by default; the kind test passed in both scopes with
the `json` format against a fake receiver on 2026-10-29, the `telegram` format was posted to a
real Telegram chat the same day, and the `slack` format to a real Slack incoming webhook on
2026-10-30, where a plain `@here` and `@channel` notified the channel; the fix, a word joiner after
each `@`, is in v0.4.1 ([2026-10-29 — Notifications](journal/2026-10-29-notifications.md),
[2026-10-30 — Release v0.4.0](journal/2026-10-30-release-v0-4-0.md)).
In v0.4.0: the detection rules `D011` to
`D013`, and `D014`, a Deployment past its progress
deadline, from a watch on Deployments that is on by default (`kausa run --no-rollouts`, the
chart's `rollouts` value); the kind test passed in both scopes with it on 2026-10-29 (same
journal, "stuck rollouts"). Also in v0.4.0, the richer context for the model of 0017 and an
optional standby replica (the chart's `replicaCount=2`, `kausa run --leader-lease`), whose kind
test was left to GitHub Actions (same journal, "a standby replica") and whose takeover times were
measured in kind on 2026-10-29 ([Standby and failover](research/2026-10-29-standby-and-failover.md)).

## Key facts

- **What it is:** a Rust controller on kube-rs, one static binary for linux/amd64 and
  linux/arm64, in a distroless non-root image published at `ghcr.io/fedeam/kausa` with a Helm
  chart in `charts/kausa`, attached to each GitHub release and, from v0.6.0, published at
  `oci://ghcr.io/fedeam/charts/kausa`.
- **URL:** none: kausa runs in its users' clusters.
- **Repository:** [`fedeam/kausa`](https://github.com/fedeam/kausa) on GitHub, public since
  2026-10-27. A private copy on the maintainer's Gitea instance, synced by
  the maintainer after each merge, runs the arm64 CI; its issues and pull requests are disabled.
- **Contributions:** on GitHub: issues, pull requests and reviews, the maintainer's own changes
  included. Pull requests are squash-merged, and the pull request title, a Conventional Commit
  with a scope, becomes the commit header on `main`, with GitHub's ` (#<number>)` after it
  ([Contributing to kausa](../CONTRIBUTING.md)).
- **Maintainer:** FedeAM (GitHub: `fedeam`).
- **License:** `MIT OR Apache-2.0` ([`LICENSE-MIT`](../LICENSE-MIT),
  [`LICENSE-APACHE`](../LICENSE-APACHE)).
- **CI:** `docker build --target ci .` on two forges, then the image (`--target runtime`).
  GitHub Actions (the checks on linux/amd64 and linux/arm64, both images and the kind tests)
  checks every pull request; Gitea Actions (linux/arm64) checks `main` after each
  sync and once a week.
- **Dependency updates:** Dependabot on GitHub, weekly, for Cargo, GitHub Actions, and the
  `rust` image together with `rust-toolchain.toml`; the tools pinned in the `Dockerfile` and the
  e2e workflow, and the distroless digest, by hand ([Maintain the repository](how-to/maintain.md)).
- **Changelog:** [`CHANGELOG.md`](../CHANGELOG.md), in the Keep a Changelog format.
- **Deploy:** none from this repository; users install kausa in their clusters.
- **Secrets:** none needed to build or test. To run against a hosted provider, its API key, in a
  Kubernetes Secret of the user's that the kubelet passes to the container; with notifications,
  the webhook URL and an optional bearer token, in another Secret of the user's, mounted the same
  way. CI uses the automatic
  job token.
- **Language:** everything in the repository is in English.

## How to run it

To build kausa, run it against the cluster of the kubeconfig's current context (it
writes only its own Events; `--dry-run --no-events` writes nothing), and run the same checks as CI:

```sh
cargo build --locked
cargo run --locked -- run
docker build --target ci .
```

Flags, exit codes and log lines: [Command line and log format](reference/command-line.md).

The full list of checks and the tools they need: [Set up a development environment and run the
checks](how-to/develop.md).

## Start here

- [0001. Build a small, read-only explainer that writes one redacted explanation per
  incident](adr/0001-scope-and-positioning.md): why kausa exists, what is in and out of scope,
  and the roadmap.
- [Competitive landscape](research/2026-10-23-competitive-landscape.md): k8sgpt, HolmesGPT, kagent
  and the others, and the gap that is left; [Tokens per incident compared with
  k8sgpt](research/2026-10-26-tokens-compared-with-k8sgpt.md): the same five failures, the same
  model, calls and tokens counted; [Memory and CPU on a Raspberry Pi
  4](research/2026-10-26-resource-use-on-a-raspberry-pi.md); [Memory and CPU with
  explanations](research/2026-11-09-resource-use-with-explanations.md); [Seven days of v0.5.1 in
  dry-run](research/2026-11-23-seven-days-in-dry-run.md); [The scale
  gate](research/2026-11-24-the-scale-gate.md); [Thousands of
  Pods](research/2026-10-28-thousands-of-pods.md); [Thirty-two
  namespaces](research/2026-10-28-32-namespaces.md); [Ninety-six
  watches](research/2026-10-29-96-watches.md); [Richer context,
  measured](research/2026-10-29-richer-context-measured.md); [Standby and
  failover](research/2026-10-29-standby-and-failover.md); [List
  pages](research/2026-11-02-list-pages.md); [Explanation quality of six local models against known
  causes](research/2026-11-03-explanation-quality-more-models.md); [The system message by detection,
  measured](research/2026-11-04-system-message-by-detection-measured.md); [Destructive commands
  withheld, measured](research/2026-11-05-destructive-commands-measured.md); [The fact statement
  prototype, measured](research/2026-11-20-fact-statement-prototype.md); [The Incident resource on
  Raspberry Pi](research/2026-11-30-incident-resource-on-raspberry-pi.md): 0028's bars on three
  Raspberry Pi 4 and the oldest k3s; [The Incident resource in
  kind](research/2026-12-07-incident-resource-in-kind.md): 0028's bars in kind, with 10,000 Pods
  and the table at 500; [The end report in
  kind](research/2026-12-10-incident-end-report-in-kind.md): 0029's bars in kind; [The end report
  on the Raspberry Pis](research/2026-12-14-incident-end-report-on-the-pis.md): 0029's bars 1, 2
  and 6 on k3s; [Slack and Telegram for
  notifications](research/2026-10-28-slack-and-telegram-for-notifications.md).
- [ARCHITECTURE.md](../ARCHITECTURE.md): the map of the code, its invariants and the path of each
  kind of change.
- [Architecture](explanation/architecture.md): the pipeline, the model call, cost
  controls, the Event output and the safety model.
- [Data sent to the provider](reference/data-sent-to-the-provider.md) and
  [Permissions](reference/permissions.md): what leaves the cluster and what kausa may read.
- [Data sent in notifications](reference/data-sent-in-notifications.md): what kausa posts to the
  webhook, in each format, and what it never posts; [Send notifications to Slack, Telegram or a
  webhook](how-to/send-notifications.md).
- [Explanation resource](reference/explanation-resource.md): what the history keeps, for how
  long, and what it never stores.
- [Incident resource](reference/incident-resource.md): the Incident object of each settled
  incident, off by default: what it holds, who may read it, and when kausa deletes it.
- [Pair kausa with kurita](how-to/pair-with-kurita.md): install kurita v0.1.0 next to kausa
  v0.7.0, see kurita's Remediation for an Incident and kausa's report of it, and turn it off.
- [Try kausa against a cluster with a local model](how-to/try-with-a-local-model.md): a
  read-only run with Ollama.
- [Add a detection or redaction rule](how-to/add-a-rule.md): the files, tests and docs to change.
- [Alerts](reference/alerts.md): the Prometheus alerting rules for kausa's own metrics
  (`deploy/prometheus/kausa-alerts.yaml`), what each alert means and what to do when it fires.
- [Run the soak](how-to/run-the-soak.md): seven days of the pinned release on a test cluster,
  sampled every 30 seconds, and the rule, fixed before any measurement, that decides the chart's
  memory limit.
- [Measure the Incident resource and the remediation
  report](how-to/measure-incidents.md): the scripts for 0028's conditions of acceptance and the
  API server probes of its "Not verified" section, what each creates and removes, and what each
  figure means against its bar.
- [Measure the end report](how-to/measure-ends.md): `tests/bench/measure-ends.sh`'s modes for
  0029's conditions of acceptance, which scripts cover bars 1 to 4, and what each mode prints.
- [Install kausa with Helm](how-to/install-with-helm.md) and the [Helm
  chart](reference/helm-chart.md) values; [0010. Ship a static binary on distroless, with a Helm
  chart, built in CI and not published yet](adr/0010-packaging.md); [0011. Scan the code with
  CodeQL's default setup](adr/0011-code-scanning-with-codeql.md); [0012. Release from a tag: a
  signed image on GHCR and the chart on the GitHub release](adr/0012-releases.md). Shipped in
  v0.3.0: [0013. Offer a namespaced install mode: one watch pair and one Role per listed namespace,
  and nothing cluster-wide](adr/0013-namespaced-install-mode.md), [0014. Keep each incident's full
  explanations in a namespaced Explanation resource, off by
  default](adr/0014-explanation-history.md) and [0015. Post each new explanation to one optional
  webhook, as JSON, Slack or Telegram](adr/0015-notifications.md).
  [0016. Send each Pod's status reason and message to the model, redacted and
  bounded](adr/0016-send-the-pod-status-reason-and-message.md) came with v0.2.0's detection rules.
  Shipped in v0.4.0: [0017. Send the model resource requests, probe handlers, image pull settings
  and an unschedulable Pod's scheduling keys, reduced and
  redacted](adr/0017-richer-context-for-the-model.md), [0018. Explain a Deployment past its
  progress deadline (`D014`) from a Deployment watch that is on by default, and add nothing for
  StatefulSets or DaemonSets](adr/0018-stuck-rollouts.md) and [0019. Offer an optional standby
  replica that takes over through a chart-created Lease, elected by kausa's own
  code](adr/0019-high-availability.md). Shipped in v0.5.0: [0020. Check the model endpoint on
  demand with `kausa check-endpoint` and `helm test`, and hold calls behind a breaker while it
  fails](adr/0020-check-the-endpoint.md), [0021. Refill the hourly call budget at a steady rate
  from a start burst of three, and let incidents wait for it in the queue, so that a restart does
  not refill it](adr/0021-refill-the-call-budget.md) and [0022. Pass the model's answer through
  the pattern redaction rules before it is written anywhere, and redact the query of an HTTP
  request line](adr/0022-redact-the-answer.md). Shipped in v0.6.0: [0023. Publish the chart as a
  signed OCI artifact at `oci://ghcr.io/fedeam/charts/kausa`, list it on Artifact Hub, and attest a
  CycloneDX SBOM of an auditable binary to each image](adr/0023-oci-chart-and-sbom.md) and [0024.
  Send one of four fixed system messages, chosen by detection, as `PROMPT_VERSION`
  3](adr/0024-system-message-by-detection.md), measured on 2026-11-04 with a partial verdict: it
  ships with three messages, `D008` keeping the v2 one ([The system message by detection,
  measured](research/2026-11-04-system-message-by-detection-measured.md)). Accepted for v0.6.x:
  [0025. Replace the model's text that holds one of six listed destructive command shapes with a
  fixed notice, show the notice first, and give that answer `low`
  confidence](adr/0025-withhold-destructive-commands.md). Accepted on 2026-11-19, as a direction
  whose stages each need their own ADR: [0026. Report every incident as facts without a model,
  keep the explanation optional, and widen coverage one bounded source at a
  time](adr/0026-facts-before-the-model.md).
  Accepted on 2026-11-24, after its measurement in kind and on a Raspberry Pi 4 ([The fact statement
  prototype, measured](research/2026-11-20-fact-statement-prototype.md)), and implemented in
  v0.7.0 as the stage 1 of 0026: [0027. Report each settled incident as a fact
  statement in its own `Detected` Event and webhook message, with or without a model, and mark the
  model's text as a model's](adr/0027-fact-statement-for-the-detections.md).
  Proposed on 2026-11-24 and accepted on 2026-12-07, with kurita's ADR 0008 as its other half:
  [0028. Publish
  each incident as an immutable Incident that only kausa writes, and report by webhook what kurita
  proposed for it, both off by default](adr/0028-incident-resource-and-remediation-report.md).
  Proposed on 2026-11-24 and accepted on 2026-12-14, after 0028: [0029. Report when kausa stopped
  seeing an incident's failure, and whether the change of a proposed action was observed, never
  that the incident was resolved, off by default](adr/0029-incident-end-report.md).
- [Maintain the repository](how-to/maintain.md): triage, merges on GitHub, the sync to Gitea,
  the pinned tools.
- [2026-10-23 — Repository setup](journal/2026-10-23-repository-setup.md): what was set up first
  and what is pending; [2026-10-26 — GitHub repository and first CI
  runs](journal/2026-10-26-github-repository-and-first-ci.md): the first push and CI runs;
  [2026-10-27 — First run of the kind test](journal/2026-10-27-first-kind-run.md);
  [2026-10-27 — Publication](journal/2026-10-27-publication.md);
  [2026-10-28 — First release](journal/2026-10-28-first-release.md);
  [2026-10-29 — Notifications](journal/2026-10-29-notifications.md);
  [2026-10-30 — Release v0.4.0](journal/2026-10-30-release-v0-4-0.md);
  [2026-11-02 — The good first issues](journal/2026-11-02-good-first-issues.md);
  [2026-11-03 — Releases v0.5.0 to v0.5.2](journal/2026-11-03-release-v0-5-0.md);
  [2026-11-04 — A system message chosen by
  detection](journal/2026-11-04-system-message-by-detection.md), with the release of v0.6.0;
  [2026-11-05 — Artifact Hub](journal/2026-11-05-artifact-hub.md), with the measurement of 0025
  and the release of v0.6.1;
  [2026-11-09 — Release v0.6.2](journal/2026-11-09-release-v0-6-2.md);
  [2026-11-18 — The soak sampler on macOS](journal/2026-11-18-the-soak-sampler-on-macos.md): two
  windows of the dry-run soak lost to macOS's local network privacy, the launcher and the
  coverage check that came of it, and the stalls of the Event watch on k3s;
  [2026-11-19 — Facts before the model](journal/2026-11-19-facts-before-the-model.md): 0026
  proposed and accepted;
  [2026-11-20 — Release v0.6.3](journal/2026-11-20-release-v0-6-3.md);
  [2026-11-24 — The fact statement](journal/2026-11-24-the-fact-statement.md): 0027 measured on a
  Raspberry Pi 4, accepted and implemented; 0028 proposed, with kurita's ADR 0008 as its other
  half, and 0029, how kausa says an incident ended;
  [2026-11-28 — The remediation report and the incident
  measurements](journal/2026-11-28-the-remediation-report.md): 0028's point 6 in the code, off by
  default, with its kind cases written and not run, and the scripts for 0028's bars and probes,
  written and not yet run;
  [2026-12-07 — The remediation report in kind, and 0028 on Raspberry
  Pi](journal/2026-12-07-the-remediation-report-in-kind.md): kurita's CustomResourceDefinition as
  the e2e fixture, the report's kind cases run and five faults of the test fixed, 0028's
  conditions on three Raspberry Pi 4, and later the same day their kind half, with three faults
  of the measurement scripts fixed;
  [2026-12-10 — The end report in kind](journal/2026-12-10-the-end-report-in-kind.md): 0029's
  conditions run in kind, the scripts' faults fixed, and one fix to kausa for a refused watch;
  [2026-12-14 — Bar 6 with the Pods deleted](journal/2026-12-14-bar-6-with-the-pods-deleted.md):
  0029's bar 6 rerun in kind with the Pods deleted, 0029 on the Raspberry Pis and its acceptance,
  and the release of v0.7.0.
