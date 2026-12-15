# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- **Breaking: the minimum Kubernetes is now 1.33** (the chart's `kubeVersion` is `>=1.33.0-0`; it
  was 1.32): kausa is built with `kube` 5.3.0 and `k8s-openapi` 0.29.0, whose oldest API is 1.33.
  **Upgrade note: on a 1.32 cluster `helm upgrade` refuses the chart; upgrade the cluster first.**
- rustls 0.23.49, which deprecates ring's provider; kausa keeps ring, as
  [ADR 0010](docs/adr/0010-packaging.md)'s update of 2026-12-15 records.

## [0.7.0] - 2026-12-14

Every settled incident is now reported as facts, with or without a model: a `Detected` Event, and
with a webhook a `detected` message (0027, stage 1 of 0026). The model's text is marked as the
model's. **Breaking for `json` receivers: the notification schema is `v2`. Upgrade note: a
release without an endpoint starts writing `Detected` Events on upgrade, and its role gains
`create` and `patch` on Events; set `events: false` to keep it silent.** The statement is not in
the request to the model provider; the only change in that request is `D013`'s name (below).

### Added

- The `Detected` Event: for each settled incident, unless `--no-events` and never in `--dry-run`,
  a Warning Event (reason `Detected`, action `Detect`) on the top-level owner, with the sample Pod
  as `related`, whose note is the incident's **fact statement**, one line of facts that kausa read
  (the detection, the sample's container and reason, the exit code, the Pods seen failing and
  now, the Deployment's revision), never text a tenant or a model wrote ([Fact
  statements](docs/reference/rules.md#fact-statements)). It is written by a fact slot from a
  queue of 1024 that never waits for the model, the budget, the breaker or an explanation, with
  or without `--endpoint`. The `incident` log line gains `statement`, the same text. How kausa
  names what it does not watch: [What kausa watches, and what it does
  not](docs/reference/rules.md#what-kausa-watches-and-what-it-does-not).
- `--notify-url-file` no longer needs `--endpoint`, and the chart's `notifications.enabled` no
  longer needs `model.endpoint`: a release without a model posts one `detected` message per
  settled incident, once per fingerprint per `--dedup-hours`. It is still a usage error with
  `--dry-run`.
- `--notify-max-per-hour` (the chart's `notifications.maxPerHour`; 30 by default, 1 to 3600): at
  most that many `detected` messages start in any 60 minutes. Over it a message is not sent and
  is counted, and at most once an hour kausa posts one fixed `capped` message that says not every
  incident is posted and that its log has every one; a message dropped by the full queue of 16
  or the fact queue owes it too. A `detected` message never pushes an `explained` one out of the
  queue. `explained` messages keep the call budget as their bound.
- Metrics: `kausa_events_written_total{reason="Detected"}`,
  `kausa_notifications_total{outcome="capped"}`, `kausa_facts_dropped_total` (a fact dropped from
  the full queue of 1024) and `kausa_fact_reasons_omitted_total` (a reason outside kausa's list,
  left out of a statement). Log lines: `fact dropped` and `notification capped`.
- The fuzz target `fact`, and `src/fact.rs` and `src/report.rs`.
- **Incidents, off by default** ([0028](docs/adr/0028-incident-resource-and-remediation-report.md),
  accepted on 2026-12-07; [Incident resource](docs/reference/incident-resource.md)): `--incidents`
  creates one immutable Incident object (`incidents.kausa.fedeam.com`, `v1alpha1`) per settled
  incident in its namespace, named `kausa.<fingerprint>.<first-seen Unix seconds>`, after its
  `Detected` Event and `detected` message, with or without `--endpoint`: the facts of the statement
  and the typed values of its schema, never a model's text. At most one per fingerprint per
  `--dedup-hours`, at most 500 per process in any 6 hours, each value checked against the schema
  before the request; a sweep at the start of each term and hourly deletes those older than
  `--incident-days` (1 by default, 1 to 30) or beyond 500. Usage errors: `--incident-days` without
  `--incidents`, and `--incidents` with `--dry-run`. The schema is
  `charts/kausa/files/incident-schema.json`.
- The chart's `incidents.enabled` (false), `incidents.days` (1), `incidents.installCRD` (true) and
  `incidents.readers.aggregate` (true): on, they install the CustomResourceDefinition and a reader
  ClusterRole aggregated to `view`, pass the flags, and add `create`, `list` and `delete` on
  `incidents`, last in kausa's rules; with `dryRun` they render nothing. `helm uninstall` or
  turning them off deletes every Incident in the cluster. `NOTES.txt` tells how to read them and
  what turning them off deletes. With the defaults the chart's render is unchanged, byte for byte.
- **What changes for a release that turns incidents on without an endpoint:** the chart then
  passes `--dedup-hours` from `budget.dedupHours`, the window of the Incident gate. It is also the
  window of the `detected` notifications, one window by 0028's point 1: a `budget.dedupHours` set
  without an endpoint had no effect (kausa used 6), and now applies to the notifications and to
  the gate.
- Metrics, with `--incidents` only: `kausa_incidents_refused_total` (`reason`: `table-full`,
  `schema`, `starting`), `kausa_incident_write_errors_total`, `kausa_incidents_deleted_total`
  (`reason`: `age`, `cap`) and `kausa_incident_sweep_errors_total`. Log lines: `incident refused`,
  `incident write failed`, `incident sweep failed` and `incidents swept`. Without `--incidents`
  the exposition is unchanged.
- **The remediation report, off by default**
  ([0028](docs/adr/0028-incident-resource-and-remediation-report.md)'s point 6, accepted on
  2026-12-07): `--report-remediations` (the chart's `incidents.reportRemediations`, false) lists and
  watches kurita's Remediations (`remediations.kurita.fedeam.com`, `v1alpha1`) and posts one
  `remediation` message per Incident kausa created, with the action kurita proposed and when, after
  the checks of [The `remediation`
  message](docs/reference/data-sent-in-notifications.md#the-remediation-message). It needs
  `--incidents` and `--notify-url-file`, and is a usage error with `--dry-run`; the chart refuses
  the same values. The messages wait behind every `detected` and `explained` one, are dropped first
  from the queue of 16, and have their own `--notify-max-per-hour`. kausa never writes a Remediation
  and changes no workload; the chart installs no CustomResourceDefinition of kurita's. Metrics, with
  the switch only: `kausa_remediations_ignored_total` (`reason`),
  `kausa_remediation_notifications_total` (`outcome`) and `kausa_remediation_source_ready`. Log
  lines: `remediation ignored`, `remediation source missing`, `remediation dropped` and `remediation
  capped`. Off, kausa sends no request about Remediations, and its renders, role and metrics are
  unchanged.
- **The end report, off by default** ([0029](docs/adr/0029-incident-end-report.md), accepted on
  2026-12-14): `--report-end` (the chart's `incidents.reportEnd`, false) logs `incident closed` when
  kausa stopped seeing the failure of an Incident it created, and with a webhook posts one `closed`
  message per Incident: how (`stopped-observing` or `source-lost`), on which basis, when it was last
  seen and the Pods held now, never that the failure is resolved. With `--report-remediations` as
  well, it checks within `--outcome-window-minutes` (the chart's `incidents.outcomeWindowMinutes`,
  20 to 360, 60 by default) whether the change of a `rollout-undo`, `raise-memory-limit` or
  `set-image-pull-policy` kurita proposed was seen on the owner's Pods, and logs and posts one
  `outcome` message (`observed`, `not-observed`, `no-pods`, `not-checkable` or `source-lost`).
  `--report-end` needs `--incidents` and is a usage error with `--dry-run`; the window needs both
  switches; the chart refuses the same values. The two messages wait behind every other, never push
  one out, and have their own `--notify-max-per-hour`; closings pending at a restart or a takeover
  are counted lost, not sent. Metrics, with the switch only: `kausa_incident_ends_total` (`kind`,
  `result`), `kausa_end_notifications_total` (`type`, `outcome`),
  `kausa_incident_ends_lost_total` (`kind`) and the gauges `kausa_tick_last_start_timestamp_seconds`
  and `kausa_tick_last_duration_seconds`. Log lines: `incident closed`, `incident outcome`,
  `incident end dropped`, `incident end capped` and `incident end lost`. No permission changes. Off,
  its renders, role and metrics are unchanged.
- Scripts in `tests/bench/` for the measurements 0028 asked before it was accepted:
  `measure-incidents.sh` (bars 4, 5 and 8, with an audit policy for kind), `measure-cel-cost.sh`
  (bar 7), `probe-api.sh` (the API server's answers its "Not verified" section relies on), and
  `measure-start.sh --configs` (idle memory with incidents and the report on); [Measure the Incident
  resource and the remediation report](docs/how-to/measure-incidents.md). All but `probe-api.sh`
  ran, on three Raspberry Pi 4 and in kind ([The Incident resource on Raspberry
  Pi](docs/research/2026-11-30-incident-resource-on-raspberry-pi.md), [The Incident resource in
  kind](docs/research/2026-12-07-incident-resource-in-kind.md)); `probe-api.sh` has not run.

### Changed

- **Breaking for `json` receivers: the notification schema is
  `kausa.fedeam.com/notification/v2`.** `type` is `detected`, `explained` or `capped` (it was
  always `explained`); the new object `facts` is in `detected` and `explained`; `explanation` is
  only in `explained`; the `capped` body holds `schema`, `type`, `kausa_version` and `limit`. An
  explained incident is now two messages, which can arrive in either order. Within `v2` a later
  release may add a value of `type`, and a receiver must ignore a message whose `type` it does not
  know. Change the receiver before upgrading ([Data sent in
  notifications](docs/reference/data-sent-in-notifications.md)).
- The Slack and Telegram texts gain a `Facts:` line after the header and the line `Model's
  explanation, not verified:` before the model's text. The container's name is in the Event and
  the log, not in a notification.
- The `Explained` Event's note starts with `Model's explanation, not verified: `, 35 bytes fewer
  for the model's text in the 1024 (after the notice of a withheld answer, when there is one).
  `ExplanationSkipped` and the Explanation history do not change.
- A release without an endpoint, with `events` true and no `dryRun`, gets `create` and `patch`
  on Events in its role (both scopes) and starts writing `Detected` Events; `events: false` keeps
  it silent ([Upgrade to the `Detected` Event](docs/how-to/install-with-helm.md#upgrade-to-the-detected-event)).
  `history.enabled` still needs an endpoint.
- `D013` is now named "autoscaler cannot read metrics or target scale" (it was "autoscaler cannot
  get metrics"), since its reasons include `FailedGetScale`, a failure to read the target's scale;
  its id stays `D013`. The name is a visible value: in the webhook's `detection.name` and the first
  line of its texts, the request to the model, the Events and their statement, and the `incident`
  log line.
- The description of kausa (the README, the documentation front page, the chart and its Artifact
  Hub page, the crate and the image) now puts the facts first and the model's explanation as
  optional (0026).

### Fixed

- The chart refuses a `budget.dedupHours` that is not a whole number from 0 to 1000000 whenever it
  passes `--dedup-hours` (an endpoint, `dryRun` or `incidents.enabled`), naming the value. Before,
  `2000000` or `-1` rendered and the Pod exited with a usage error, and `7.5` was cut to `7`.
- `Pods now` counts only the Pods of the incident's namespace. A Pod of another namespace that named
  the owner's UID in a controller reference kausa does not follow (a StatefulSet's, say) was
  counted, so the count was too high in the fact statement, the request to the model
  (`pods_total`), the `incident` log line, the `Detected` Event and the webhook.
- A watch that was already open when its grant was revoked now drops its records and starts a new
  watcher, as a refused list or watch start does. kube-runtime reports that refusal as a failed
  watch stream, which kausa did not take for a `403`, so it kept the records it could no longer
  see go away and counted no restart.

### Security

- The owner lookup sends no `get` for a name that is not a DNS-1123 subdomain of at most 253
  characters, or a namespace that is not a DNS-1123 label of at most 63. The name comes from an
  `ownerReference` or an Event's `regarding`, which any writer of those objects chooses; kausa
  already drops an Event whose `regarding.namespace` is not the Event's own, and the namespace
  check makes the lookup hold the rule itself, whoever calls it. Both were kept as a cache key and
  put in the URL path unencoded. Such a name or namespace is never looked up and never cached: the
  lookup fails as any failed one does, so the incident names the `ownerReference` or the Event's
  object as given, and the `owner lookup failed` line, whose name and namespace are now cut at 253
  characters, says why.
- The Slack and Telegram texts replace each control character and each line or paragraph
  separator in the owner's kind and name with U+FFFD. An ownerReference or an Event's `regarding`
  with a line break in them could forge lines of the text, such as `Facts:` or the mark; the
  `json` body escaped them already.
- `kube` 4.2.1, for RUSTSEC-2026-0600: with a cluster CA configured, the `openssl-tls` connector
  of `kube-client` 4.2.0 also trusted OpenSSL's default CA store. kausa builds `kube` with
  `rustls-tls` and without `openssl-tls`, so its connections were not affected; the only source
  change between the two releases is in that connector.
- `serde_json` 1.0.157, for RUSTSEC-2026-0649 and RUSTSEC-2026-0650: a `RawValue` deserialized
  from a `Map` skipped validation, and a crafted `"$serde_json::private::RawValue"` key let a
  `Value` bypass the nesting limit of 128. Both go through `RawValue`; kausa builds `serde_json`
  without its `raw_value` feature. `pin-project-lite` 0.2.19, because 0.2.17 was yanked.

## [0.6.3] - 2026-11-20

Four fixes. One is a fix of redaction: the Pod's UID could reach the model in the kubelet's
back-off message. Nothing to change in values or permissions.

### Fixed

- The Pod's UID no longer reaches the model. The kubelet writes it into the back-off message of a
  waiting container and into the note of its `BackOff` event
  (`pod=<name>_<namespace>(<uid>)`), and `R012` let it through: the hyphens of a UUID kept its
  entropy under the threshold of 4 bits per character, while the same digits without hyphens
  were redacted. A run shaped as a UUID now counts as a hexadecimal run, in requests and in the
  model's answer, so request ids and trace ids shaped as UUIDs in logs and event messages also
  become `<redacted:secret>`.
- A watch error whose text changes no longer loses the repeats folded of the previous text: the
  `pod watch error`, `event watch error` or `deployment watch error` line of the new text is
  preceded by a line of the old text with its `folded` count. Errors whose text carries a key,
  such as k3s's `etcd event received with PrevKv=nil (key=...)`, change text every time.
- `/metrics`, `/healthz` and `/readyz` no longer answer `405` to a `GET` that arrives in pieces.
  kausa decided on its first read of the connection, and a read through the API server's proxy
  (`kubectl get --raw /api/v1/namespaces/<ns>/pods/<pod>:9090/proxy/metrics`) can reach the Pod
  with its first byte on its own: on k3s, about one such read in 170 failed with
  `MethodNotAllowed`. kausa now reads the request line to its end, for up to 2 seconds.
- A watch that the API server ends with an error lists again instead of asking for the same
  resource version until it expires. On k3s the Event watch stalled that way for up to 6 minutes
  at a time, 9% of the time over 60 hours: resuming it failed with `etcd event received with
  PrevKv=nil` on every retry, and a Warning that came meanwhile reached kausa only after the next
  relist. kausa now starts a new watcher after any error inside an open watch, as it did after a
  `403`; the error is still counted in `kausa_watch_errors_total` and the list in
  `kausa_watch_relists_total`, and `kausa_watch_restarts_total` still counts refusals only. The
  delay between tries goes back to its shortest once a watch brings an object, or after 2 minutes
  without an error, and no longer when a list works, so a watch that fails after every list is
  not listed again at the shortest delay.

## [0.6.2] - 2026-11-09

### Fixed

- An expired resource version (`410` in a watch) is no longer a watch error: it gives no
  `pod watch error`, `event watch error` or `deployment watch error` line and is not counted in
  `kausa_watch_errors_total`, since the watcher lists again and `kausa_watch_relists_total`
  counts that. On k3s, which serves the Event watch without a watch cache, it came every few
  minutes and made more than half of that counter (142 of 239 Event watch errors in a day).

- With `replicaCount: 2`, the `lease error` hint on a `404` also names the deploy tools that skip
  Leases: `the chart creates this Lease: run helm upgrade, or create it once if your deploy tool
  skips Leases (Argo CD does)`. Argo CD's default `resource.exclusions` skip
  `coordination.k8s.io/Lease`, so an Application of the chart never creates the Lease and neither
  replica leads; [Install with Helm](docs/how-to/install-with-helm.md) gives the Lease to create
  once ([#79](https://github.com/fedeam/kausa/issues/79)). kausa's permissions do not change: it
  still never creates the Lease (0019).

## [0.6.1] - 2026-11-05

An answer that holds one of six listed destructive command shapes is withheld from every sink and
replaced by a fixed notice at `low` confidence (0025, measured before the release); the alert
`KausaAnswerWithheld` fires when that happens; and the chart is listed on Artifact Hub with a
verified publisher. Nothing to change in values or permissions.

### Added

- The alert `KausaAnswerWithheld` (`increase(kausa_answers_withheld_total[1h]) > 0`), with its
  `promtool` unit test and its section in [Alerts](docs/reference/alerts.md): the measurement of
  0025 withheld no benign answer ([Destructive commands withheld,
  measured](docs/research/2026-11-05-destructive-commands-measured.md)).
- The chart is listed on Artifact Hub: `charts/artifacthub-repo.yml` holds the repository's ID,
  which the release pushes to `ghcr.io/fedeam/charts/kausa:artifacthub.io`, so Artifact Hub shows
  kausa's publisher as verified from the next release.
- An answer that holds one of six listed destructive command shapes (`W001`–`W006`: `kubectl`,
  `oc` or `k` deleting namespaces, projects, nodes, CRDs or everything, with `--all`, `-A`,
  `--force` or a grace period of 0; `helm uninstall`; `rm -rf`; prose that deletes every
  namespace), in a summary, cause or step as a sink gets it after the names are mapped back, has
  that text replaced by
  kausa's fixed notice, which leads the Event note, the Explanation entry and the notification,
  with `low` confidence ([Withheld command shapes](docs/reference/rules.md#withheld-command-shapes),
  0025). The `explanation` log line gains `withheld` and `model_confidence`, and the new counter
  `kausa_answers_withheld_total` counts these answers. No values or permissions change; the Event
  stays `Normal` and `Explained`, and the Explanation and notification schemas are the same.

## [0.6.0] - 2026-11-04

The chart is published at `oci://ghcr.io/fedeam/charts/kausa` as a signed OCI artifact, and each
image gets an attested CycloneDX SBOM of a binary built with `cargo auditable` (0023); kausa
watches itself, with alert rules that `promtool` checks and unit-tests and seven new metrics; an
upgrade test from the latest release and the scripts of a seven-day soak measure its reliability;
and the system message is chosen by detection, as prompt version `3`, with `D008` keeping version
2's (0024). Nothing to change in values or permissions. After the upgrade, the counters with a
fixed set of labels show a `0` series for each label from the start, and their unlabelled `0` line
is gone: a dashboard or query that matched it changes. A copy of the install guide's example
alert `KausaDailyCallBudgetSpent`, which needed a `pod` label, is replaced by the one in
`deploy/prometheus/kausa-alerts.yaml`. New Explanation entries store `promptVersion` `"3"`.

### Added

- Prometheus alerting rules for kausa's own metrics, `deploy/prometheus/kausa-alerts.yaml`: eleven
  alerts in five groups, on a failing model endpoint, failed calls, the spent daily budget, the
  explanation queue, skipped incidents, failing or refused watches, the Lease of two replicas and
  failed notifications. CI checks them with `promtool check rules` and unit-tests each threshold,
  window and `for` with `promtool test rules`. [Alerts](docs/reference/alerts.md) explains each
  alert and what to do when it fires; each alert's `runbook_url` links its section.
- Seven metrics: `kausa_build_info{version, prompt_version}` (always `1`),
  `kausa_model_call_duration_seconds{outcome}` (a histogram of the model calls, whose `_count`
  equals `kausa_model_calls_total`), `kausa_watch_relists_total{watch}` and
  `kausa_watch_restarts_total{watch}` (new watchers after a `403`), `kausa_records{kind}`,
  `kausa_owner_cache_entries` and `kausa_dedup_cache_entries`
  ([Command line and log format](docs/reference/command-line.md#metrics)). No label names a
  namespace, a Pod, a model or a host.
- The chart is published at `oci://ghcr.io/fedeam/charts/kausa` (install with `--version`),
  signed with cosign and with SLSA build provenance; the `.tgz` stays on each GitHub release.
- Each release attests a CycloneDX SBOM to the image of each architecture and attaches both; the
  binary is built with `cargo auditable`, so scanners read its crates from the image.
- The chart has a README and Artifact Hub annotations.

### Changed

- The counters with a fixed set of label values (`kausa_watch_errors_total`,
  `kausa_model_calls_total`, `kausa_explanations_skipped_total`, `kausa_notifications_total` and
  `kausa_leadership_changes_total`) show a `0` series for each value from the start, in the modes
  that can count them, so that the first increase after a start is seen; their unlabelled `0`
  line is gone, and a dashboard that matched it changes.
- The example alert on a spent daily budget, now `KausaDailyCallBudgetSpent`, matches the leader
  gauge with `ignoring(window)` instead of `on (pod)`, so it needs no `pod` label from the scrape.
- The example alert on a flapping Lease, now `KausaLeaderFlapping`, fires at 7 takeovers in an
  hour (`>= 7`) instead of `> 6`, which six takeovers could cross once `increase` extrapolates.
  It and `KausaNoLeader` add up a release's Pods `by (namespace, job)`.
- Requests about a workload controller, a claim or an autoscaler (`D011` to `D013`) and a stalled
  rollout (`D014`) carry one of two new fixed system messages, which say that the request has no
  Pod and, for `D014`, what its fields and events mean. The prompt version is `3`, so new
  Explanation entries store `promptVersion` `"3"`. Requests for the other rules do not change, and
  a failed Job (`D008`) keeps the version 2 message: the paragraph written for it failed bars B1
  and B2 of the before-and-after measurement fixed by
  [0024](docs/adr/0024-system-message-by-detection.md), while the other two passed theirs ([The
  system message by detection,
  measured](docs/research/2026-11-04-system-message-by-detection-measured.md)).

## [0.5.2] - 2026-11-03

A security fix of redaction: the name of a Secret or ConfigMap that a Pod cannot mount could
reach the request in clear. Nothing to change in values or permissions.

### Security

- The name of a Secret or ConfigMap that a Pod cannot mount reached the request and kausa's log in
  clear when the volume was named like a secret key (`credentials`, `api-token`, `password`…):
  `R010` took the kind in the kubelet's `volume "credentials" : secret "<name>" not found` for the
  key's value, so `R003` no longer saw `secret "<name>"`. A kind followed by a quoted name is no
  longer a value for `R010`, and `R003` redacts the name. Found by the known-cause corpus's
  `no-volume` entry; a value was never exposed, only the object's name.

## [0.5.1] - 2026-11-03

A fix for the endpoint check and the breaker with Google's Gemini API, which answers a wrong key
with a `400`. Nothing to change in values or permissions.

### Fixed

- A wrong or missing API key for Google's Gemini API is `key`, a configuration error that opens
  the breaker, instead of `rejected`: its OpenAI-compatible endpoint answers it with a `400`
  (`INVALID_ARGUMENT`) and one of three fixed messages, which kausa now compares byte for byte. The
  check's hint names the key instead of `--no-json-schema`
  ([#72](https://github.com/fedeam/kausa/issues/72)).

## [0.5.0] - 2026-11-03

The model's answer passes the pattern redaction rules before it is written anywhere (0022), the
hourly call budget refills at a steady rate, so that a restart no longer refills it (0021),
`kausa check-endpoint` and the chart's `helm test` check the endpoint, and a breaker holds calls
while it fails (0020), and `D002`, `D004`, `D008` and `D011` explain more failures. Upgrade the
image and the chart together, since the new chart passes `--model-timeout`, which older images
refuse; after the upgrade an Explanation may start a new entry once.

### Added

- `R011` redacts npm (`npm_`), PyPI (`pypi-`) and Docker (`dckr_pat_`, `dckr_oat_`) tokens and
  GitLab's other token prefixes (`gldt-`, `glrt-`, `glcbt-` and the rest), each format taken from
  its issuer's documentation ([#5](https://github.com/fedeam/kausa/issues/5)).
- The model's answer passes the pattern redaction rules `R003`–`R014` before it is logged, put in
  an Event, stored in an Explanation or posted to the webhook: an address, a token, an email
  address, a URL's query or a host outside the allowlist that the model writes, from injected
  cluster text or invented, is written redacted, and kausa keeps no unredacted copy. The rules,
  their order and the details that differ from the request are in [Detection and redaction
  rules](docs/reference/rules.md#on-the-models-answer)
  ([0022](docs/adr/0022-redact-the-answer.md)).
- The counter `kausa_answer_redactions_total{rule}` and the `answer_redactions` field of the
  `explanation` log line count the values replaced in the model's answers, by rule.
- A prompt injection corpus (`tests/bench/injection-corpus.yaml`) with its measurement script, and
  seed corpora for the `redact` and `validate` fuzz targets.
- Two gauges: `kausa_budget_calls_remaining{window}` (`hour`: the calls the refill bucket allows
  now within the 60-minute cap; `day`: what is left of the 24-hour cap), rendered with
  `--endpoint`, and `kausa_explanation_queue_length` (at most 16), rendered with `--endpoint` or
  `--dry-run`. A gauge never set is not rendered.
- An `explanations waiting` log line (`reason`, `queued`, `next_call_in_seconds`), once when
  incidents start waiting for the budget, and a `waiting_for_budget` field on `explanation
  dropped` ([0021](docs/adr/0021-refill-the-call-budget.md)).
- `D008` also explains a Job failed by its `podFailurePolicy` (`PodFailurePolicy`) and an indexed
  Job with failed indexes (`MaxFailedIndexesExceeded`, `FailedIndexes`): every reason the Job
  controller gives a failed Job.
- `D011` also explains a CronJob whose Jobs the API server refuses (a quota, an admission webhook),
  from its `FailedCreate` event; the CronJob is the incident's object.
- `D002` also explains `ErrImageNeverPull`: `imagePullPolicy: Never` and an image the node cannot
  use, absent or not usable with the Pod's credentials.
- `D004` also explains a container whose process the runtime cannot start (`RunContainerError`,
  and `CrashLoopBackOff` after a `StartError`), such as an entrypoint missing from the image.
- `R003` redacts the container and the Pod named in the Job controller's `podFailurePolicy` notes.
- A known-cause corpus in `tests/bench/`: a seeded failure for every detection
  (`seeded-failures.yaml`), its cause written down before any model ran (`known-causes.json`), and
  `score.py`, which replays dry-run requests against an endpoint and grades the answers with a
  fixed rubric; first results in
  [Explanation quality of local models against known causes](docs/research/2026-11-02-explanation-quality.md).
- `kausa check-endpoint`: one synthetic request to the model endpoint, on demand, with no cluster
  and outside the budget, and one `endpoint check` line that names the step that failed, its cause
  and a hint; exit `0` passed, `1` failed, `2` usage error
  ([0020](docs/adr/0020-check-the-endpoint.md)).
- `--model-timeout` on `kausa run` and `kausa check-endpoint`: a call's total timeout, 10 to 600
  seconds, 120 by default; the `started` line shows it as `model_timeout_seconds`.
- The chart's `helm test`: a Pod `<fullname>-endpoint-check` that runs `kausa check-endpoint` with
  no ServiceAccount token, created only by `helm test`, and, with `networkPolicy.enabled`, its own
  NetworkPolicy with egress to DNS and the endpoint only. The values `model.timeoutSeconds` (120)
  and `endpointCheck.enabled` (true).
- Two gauges: `kausa_endpoint_state{state}` (`closed`, `half_open`, `open`) and
  `kausa_model_last_success_timestamp_seconds`; the skip reason `endpoint_unavailable`; the log
  lines `endpoint unavailable` and `endpoint available`; `cause` and `queued` on `explanation
  retried`, and `cause` and `status` on `endpoint error`.

### Changed

- The hourly call budget refills at a steady rate instead of starting full: each start (and, with
  `--leader-lease`, each takeover) allows 3 calls at once, then one every `3600/N` seconds up to
  `N` (`--max-calls-per-hour`), and the 60-minute and daily caps still hold. A restart no longer
  brings a full hour's budget. `--max-calls-per-day`'s help says it counts per process
  ([0021](docs/adr/0021-refill-the-call-budget.md)).
- While the budget waits, incidents wait in the queue instead of being skipped, and a repeat with a
  cached explanation passes them. When 16 are waiting, the oldest is skipped with an
  `ExplanationSkipped` Event (reason `budget`). A spent daily cap and a cap of 0 still skip at once.
- A budget skip no longer reads the container log, so it may come where `context_too_large` came
  before, and delayed retries no longer take the queue past 16.
- A failed model call gets a cause and a class ([Causes](docs/reference/command-line.md#causes)):
  a quota `429` (`insufficient_quota`) and a `402` are no longer retried, nor a redirect, a refused
  key, a missing model or an answer that is not a chat completion; `Retry-After` is honoured on
  `429` and `503`, in seconds, clamped to 30-600 ([0020](docs/adr/0020-check-the-endpoint.md)).
- After 3 transient failures in a row or 1 configuration error, kausa stops calling the endpoint
  and incidents wait, one probing per hold (60 seconds, doubling up to 30 minutes); with 16
  waiting, the oldest is skipped as `endpoint_unavailable`. A transient first failure that opens
  the breaker sends its incident to the back of the queue.
- A `413` is skipped as `context_too_large`, with the note `the endpoint refused the request as too
  large for the model: lower --max-input-tokens`.
- A chat completion with no content (a refusal, a filter, out of output tokens) is still skipped
  at once with reason `endpoint`, now with a fixed note that names the kind.
- A watch error that repeats with the same text is logged at most once every 5 minutes, with a
  `folded` field counting the repeats in between; `kausa_watch_errors_total` still counts every
  one ([#7](https://github.com/fedeam/kausa/issues/7)).
- `R014` also redacts the query and fragment of an HTTP request line without a scheme
  (`GET /orders?page=2 HTTP/1.1` becomes `GET /orders?<redacted:query> HTTP/1.1`), with an
  uppercase method; requests send less.
- The help text of `kausa_redactions_total` says that it counts the requests' redactions; its
  series do not change.
- After the upgrade, an Explanation may start a new entry once: a repeated incident whose
  explanation now redacts differently goes in front instead of counting on the old entry, which
  may push the oldest of the five out. Entries written before keep their text until
  `--history-days` ages them out.
- The Pod, Event and Deployment watches list in pages of 50 objects instead of 500, which bounds
  the memory a page of large objects takes while it is decoded, for about ten times the list
  requests ([List pages](docs/research/2026-11-02-list-pages.md)).
- `D004` is named `container cannot be created or started` and `D011` `workload cannot create pods
  or jobs`; the names are in requests to the model, in Events and in the `detection.name` of
  notifications.
- A container waiting in `CrashLoopBackOff` whose last termination is `StartError` is `D004`, not
  `D001`, as `OOMKilled` is `D003`: one incident with no log read, since the container never ran.
- `D011` about a CronJob itself is an incident at once instead of waiting for the settle window,
  which the CronJob controller's events would never pass. A Job of a CronJob whose Pods are
  refused still waits for the window.

### Fixed

- An incident whose Pods keep being replaced while it is pending no longer keeps a list of Pod
  names that grows without limit: kausa keeps the first 100 names in sorted order, plus the Pods
  failing when it settles ([#6](https://github.com/fedeam/kausa/issues/6)).

## [0.4.1] - 2026-10-30

A fix for Slack notifications, which in v0.4.0 could notify a whole channel, and a stricter
redaction of URLs. Nothing to change in values or permissions.

### Added

- Redaction rule `R014`: the query and fragment of any URL with a scheme in event text or a log
  become `?<redacted:query>` and `#<redacted:fragment>`, whatever they hold. It closes the gap
  where a kubelet `Unhealthy` note quoted a probe URL's query as written
  ([#48](https://github.com/fedeam/kausa/issues/48)).

### Fixed

- A `slack` notification could notify a whole channel: a real post on 2026-10-30 showed that Slack
  turns a plain `@here` or `@channel` in the text into a mention, although kausa sends
  `"parse": "none"` and no `link_names`. The Slack text now carries a word joiner (U+2060) after
  every `@`, as the Telegram text does ([#45](https://github.com/fedeam/kausa/issues/45)).

## [0.4.0] - 2026-10-30

The detection rules `D011` to `D014` (`D014`, a stuck rollout, from a new Deployment watch), a
richer context for the model (0017) and an optional standby replica, off by default (0019).
Upgrade the image and the chart together, since the new image needs the chart's `deployments` rule
to become Ready; the fingerprints of `D001` and `D003` change once, and the default memory limit is
`192Mi`.

### Added

- Detection rule `D011`, workload cannot create Pods: a Warning `FailedCreate` event about a
  ReplicaSet, a Job, a StatefulSet or a DaemonSet (a quota, an admission webhook or Pod Security
  admission refused the Pod), an incident about the Deployment, the CronJob or the controller
  itself, settled like `D006` and `D007`.
- Detection rule `D012`, volume claim cannot be provisioned: a Warning `ProvisioningFailed` event
  about a PersistentVolumeClaim, an incident about the claim. A Pod that waits for that claim is
  still `D005`, a second incident about its workload.
- Detection rule `D013`, autoscaler cannot get metrics: a Warning `FailedGetResourceMetric`,
  `FailedGetContainerResourceMetric`, `FailedGetPodsMetric`, `FailedGetObjectMetric`,
  `FailedGetExternalMetric`, `FailedComputeMetricsReplicas` or `FailedGetScale` event about a
  HorizontalPodAutoscaler, an incident about the autoscaler.
- Detection rule `D014`, rollout does not progress: a Deployment whose `Progressing` condition is
  `False` with reason `ProgressDeadlineExceeded`, not paused and observed at its current
  generation, an incident about the Deployment, with one fingerprint per revision. It yields to an
  explained incident of the same Deployment (a crash loop, a refused Pod), so a stall is explained
  once, and the request carries only the Deployment's replica counts and deadlines (`rollout`)
  ([0018. Explain a Deployment past its progress deadline (`D014`) from a Deployment watch that is
  on by default, and add nothing for StatefulSets or DaemonSets](docs/adr/0018-stuck-rollouts.md)).
- `kausa run --no-rollouts` turns the Deployment watch, and `D014`, off; the `started` line gains
  `rollouts`, and the log `deployment watch error`.
- The chart's `rollouts` value, `true` by default (a missing value means on): `false` passes
  `--no-rollouts` and removes the `deployments` rule.
- An optional standby replica: the chart's `replicaCount` value, `1` by default (a missing value
  or `null` means `1`; anything but `1` or `2` is refused). With `2`, two Pods run with
  `Recreate`, and the chart adds the Lease `<fullname>-leader` (`spec: {}`), a Role and
  RoleBinding of that name with `get` and `patch` on that one Lease in the release namespace (the
  same in both scopes), a PodDisruptionBudget (`maxUnavailable: 1`, `unhealthyPodEvictionPolicy:
  AlwaysAllow`), a preferred pod anti-affinity while `affinity` is empty, and a paragraph in
  `NOTES.txt`. With `1` the chart renders as before, byte for byte ([0019. Offer an optional
  standby replica that takes over through a chart-created Lease, elected by kausa's own
  code](docs/adr/0019-high-availability.md)).
- `kausa run --leader-lease <NAMESPACE>/<NAME>`: act only while holding that Lease, as a standby
  otherwise, in every mode; it needs `POD_NAME`. The `started` line gains `leader_lease`, and the
  log `standby`, `leading`, `leadership lost`, `lease released`, `lease release failed` and
  `lease error`.
- The gauge `kausa_leader` (`1` while the process acts, which is always without
  `--leader-lease`; `0` as a standby), and the counters `kausa_leadership_changes_total{to}` and
  `kausa_lease_errors_total{call}`.
- `/readyz` answers `200` with `standby` on a replica that waits for the Lease.

### Changed

- Requests to the model carry each container's resource requests, each probe's handler, port and
  success threshold, the probe path without its query and fragment for `D001` and `D006`, the image
  pull policy and the number of pull secrets for `D002`, and an unschedulable Pod's node selector,
  affinity and toleration keys (no values but `kubernetes.io/os` and `kubernetes.io/arch`) for
  `D005`; `--dry-run` shows them. Resource quantities are checked against the Kubernetes quantity
  grammar. The prompt version is `2`, so Explanations store `promptVersion` `"2"`. No permission,
  flag or chart value changes. A tight `--max-input-tokens` loses log bytes earlier on `D001`,
  `D003` and `D008` ([0017. Send the model resource requests, probe handlers, image pull settings
  and an unschedulable Pod's scheduling keys, reduced and
  redacted](docs/adr/0017-richer-context-for-the-model.md)).
- `R003` redacts more names in event messages: the quoted name after `pod`, `container` and
  `StorageClass` (every name of a list), after a resource qualified by its API group
  (`deployments.apps "<name>"`), and the quota's name in `exceeded quota: <name>`. These run as a
  second pass after the pattern of 0.3.0, which is unchanged, so they only add redactions.
- The request names a PersistentVolumeClaim or a HorizontalPodAutoscaler that an incident is about
  by its kind (`persistentvolumeclaim-1`, `horizontalpodautoscaler-1`), not as `Object`.
- kausa reads Deployments: the chart grants `list` and `watch` on `deployments` (`apps`) in the
  ClusterRole and in every Role, while `rollouts` is on. No `get`, no write, nothing on
  StatefulSets or DaemonSets.
- kausa runs three watches, Pods, Warning events and Deployments, on the whole cluster or in each
  listed namespace, and `/readyz` answers `200` once all of them have listed (3, or 3 × N; 2 and
  2 × N with `--no-rollouts`). `kausa_watch_errors_total` gains `watch="deployments"`, and an
  ended Deployment watch stops kausa with `the deployment watch ended`.
- Upgrade the chart and the image together: the new image without the `deployments` rule (the
  previous chart's role, RBAC made outside the chart, a read-only proxy) explains everything else
  but is never Ready; add the rule or use `--no-rollouts`.
- The chart's default memory limit is `192Mi` (was `128Mi`): with 10,000 unschedulable Pods at the
  largest scheduling record kausa peaked at 138.8 MiB ([Richer context,
  measured](docs/research/2026-10-29-richer-context-measured.md)).
- An Event write (its create, and on a repeat its list and series patch) gives up after 10 seconds
  and logs `event write failed` with `no answer within 10 seconds`; it had no timeout. Each list
  and delete of the history sweep is bounded to 10 seconds within the sweep's 30. Both hold with
  or without `--leader-lease` ([0019. Offer an optional standby replica that takes over through a
  chart-created Lease, elected by kausa's own code](docs/adr/0019-high-availability.md)).

### Fixed

- The fingerprint of a crash loop (`D001`) or an out-of-memory kill (`D003`) no longer depends on
  whether kausa saw the container waiting in `CrashLoopBackOff` or terminated between restarts:
  it hashes the container's name instead of the message. The same failure kept its Explanation and
  Event names only some of the time, after a restart of kausa for example. These fingerprints
  change once on upgrade, so a failure that was already explained gets one new Explanation.

## [0.3.0] - 2026-10-29

A namespaced install mode, the explanation history and notifications to one webhook, the last two
off by default. Breaking: the chart's `rbac.scope` is required on every install and upgrade.

### Added

- A namespaced install mode ([0013. Offer a namespaced install mode: one watch pair and one Role
  per listed namespace, and nothing cluster-wide](docs/adr/0013-namespaced-install-mode.md)):
  `kausa run --namespace <NAME>`, repeatable up to 32 times, watches only those namespaces, with
  one Pod watch and one event watch each; the chart's `rbac.scope=namespaced` with
  `rbac.namespaces` grants a Role and a RoleBinding in each listed namespace, passes the same list
  as `--namespace`, and creates nothing cluster-scoped. The `started` log line names the watched
  namespaces (`namespaces`, or `null` for the whole cluster), and `pod watch error` and
  `event watch error` name the namespace of the failing watch (`namespace`).
- The explanation history, off by default ([0014. Keep each incident's full explanations in a
  namespaced Explanation resource, off by default](docs/adr/0014-explanation-history.md)):
  `kausa run --history` keeps each explained incident's whole explanations (up to five distinct
  texts, with counts and times) in an Explanation object named `kausa.<fingerprint>` in its
  namespace, and deletes those older than `--history-days` (1 to 30, default 7) or beyond 500
  objects. `--history` needs `--endpoint` and is refused with `--dry-run`. The chart's new
  `history` values (`enabled: false`, `days: 7`, `installCRD: true`, `readers.aggregate: true`)
  install the CustomResourceDefinition `explanations.kausa.fedeam.com`
  (`charts/kausa/files/explanation-schema.json`, `v1alpha1`), a reader ClusterRole aggregated to
  `view`, and the rule `list`, `create`, `patch` and `delete` on `explanations`, only while kausa
  writes history; turning it off or uninstalling deletes the CustomResourceDefinition and every
  Explanation. New counters `kausa_history_writes_total{outcome}`,
  `kausa_history_deleted_total{reason}` and `kausa_history_sweep_errors_total`, and the log lines
  `history write failed`, `history write refused`, `history sweep failed` and `history swept`.
- Notifications, off by default ([0015. Post each new explanation to one optional webhook, as
  JSON, Slack or Telegram](docs/adr/0015-notifications.md)): `kausa run --notify-url-file <PATH>`
  posts each new explanation, after its Event, to the webhook whose URL is in that file, as the
  documented `json` body (schema `kausa.fedeam.com/notification/v1`), a Slack incoming webhook's
  plain text or a Telegram `sendMessage` (`--notify-format json|slack|telegram`,
  `--notify-telegram-chat-id`, `--notify-token-file` for a bearer token with `json`,
  `--notify-allow-http`). Only the namespace's and the top-level owner's real names are sent;
  every other name stays a placeholder, and no field holds a log line or the request ([Data sent
  in notifications](docs/reference/data-sent-in-notifications.md)). Needs `--endpoint`; refused
  with `--dry-run`. The chart's new `notifications` values (`enabled: false`, `format: json`,
  `existingSecret`, `urlKey: url`, `tokenKey`, `telegramChatId`, `allowHttp: false`) mount the
  Secret that holds the URL, and `networkPolicy.notifications` (`to`, `ports`, TCP 443 by default)
  adds an egress rule; no RBAC change. New counters `kausa_notifications_total{outcome}` and
  `kausa_notifications_retried_total`, the log lines `notification sent`, `notification retried`,
  `notification failed` and `notification dropped`, and a `notifications` field in the `started`
  line. The Slack and Telegram formats are not yet tested against the real services.

### Changed

- **The chart's `rbac.scope` is required** (`cluster` or `namespaced`, no default): every
  `helm install` sets it, and so does the first `helm upgrade` of a release installed with an
  earlier chart (v0.2.0 or v0.1.0), `--reuse-values` included, since its stored values have
  none. `--set rbac.scope=cluster` keeps the ClusterRole and the whole-cluster watch. Without it,
  or with an invalid list, the chart refuses to render and Helm changes nothing, so a values
  reset can no longer widen a namespaced install to the whole cluster.
- `/readyz` answers `200` once every watch has listed: the two of the whole cluster, or the two of
  each watched namespace. A watch refused with `403` drops the records it had brought in (its
  namespace's only) and lists again once access is back.
- The chart's `templates/clusterrole.yaml` became `templates/rbac.yaml`, and its rules moved to the
  `kausa.rules` helper, which the ClusterRole and every Role render.
- `/metrics` lists three more counters, `0` unless the history is on:
  `kausa_history_writes_total`, `kausa_history_deleted_total` and
  `kausa_history_sweep_errors_total`.

### Fixed

- A text of an explanation cut at its limit no longer ends in a space or in part of a
  `<redacted:…>` marker, and cleaning a cleaned text gives the same text: a character removed
  between two others can no longer leave a pair that Unicode normalization joins.

## [0.2.0] - 2026-10-28

A security fix for Events about objects in another namespace, two new detection rules (`D009`,
`D010`), fixes to `D001` and `D005`, and the build provenance of the chart as a release asset.

### Added

- Each release also attaches `kausa-X.Y.Z.intoto.jsonl`, the SLSA build provenance of the chart and
  `SHA256SUMS`, which `gh attestation verify --bundle` checks.
- `D009`, pod evicted: a Pod the kubelet evicted in the last 10 minutes (its `ephemeral-storage`
  limits, an `emptyDir` `sizeLimit`, or node pressure) is an incident of its workload, without
  reading logs; the kubelet refusing a new Pod on a node under pressure is not. The request to the
  model now carries each Pod's `status.reason` and `status.message`, both redacted ([0016. Send
  each Pod's status reason and message to the model, redacted and
  bounded](docs/adr/0016-send-the-pod-status-reason-and-message.md)).
- `D010`, pod sandbox cannot be created: the kubelet's Warning event `FailedCreatePodSandBox` about
  a Pod (a `RuntimeClass` handler the nodes do not have, for example), settled like `D006` and
  `D007` and grouped by the Pod's owner, without reading logs. Such a Pod waits in
  `ContainerCreating` and was no incident before.

### Changed

- `D005`, pod cannot be scheduled, also matches a Pending Pod whose `PodScheduled` condition is
  `False` with reason `SchedulerError` (for example a volume the scheduler cannot bind), which
  was no incident before; the incident's reason is the condition's own.

### Fixed

- A Pod in phase `Failed` (evicted, or past its `activeDeadlineSeconds`) whose container had
  restarted at least once is no longer reported as a crash loop (`D001`). Such incidents, which
  grew with every evicted replacement Pod and never cleared, stop after the update; an
  out-of-memory kill in a failed Pod is still `D003`.

### Security

- Warning events whose `regarding` object is in a different namespace from the event itself, or
  that have no namespace, are ignored, so Events created in one namespace can no longer make kausa
  group incidents, look up owners, read logs or write its Event in another.

## [0.1.0] - 2026-10-28

The first release: detection, grouping, redaction, explanations, cost controls, Events, the image
and the Helm chart. The image is `ghcr.io/fedeam/kausa:0.1.0` (linux/amd64 and linux/arm64,
signed with cosign), and the chart is attached to the GitHub release.

### Added

- `kausa run`: watches Pods and Warning events, detects crash loops, image pull failures,
  out-of-memory kills, container creation errors, scheduling failures, probe failures, volume
  failures and failed Jobs (`D001` to `D008`), groups the failures of one workload into one
  incident once they persist for the settle window (`--settle-seconds`, 60 by default), and logs
  each incident as a JSON line with a fingerprint.
- Explanations: with `--endpoint` and `--model`, each incident's context (container states, the
  incident's Warning events and, for crash loops, out-of-memory kills and failed Jobs, the failed
  container's last log lines) is redacted and sent to one OpenAI-compatible endpoint, and the
  validated explanation is logged with the real names mapped back. `--dry-run` logs the exact
  request instead. Redaction rules `R001` to `R013`, `--api-key-file` or `KAUSA_API_KEY`,
  `--allow-http`, `--no-logs` and `--no-json-schema`.
- Cost controls and output: a call budget per hour and per day (`--max-calls-per-hour`,
  `--max-calls-per-day`), a cap on a request's estimated tokens (`--max-input-tokens`), reuse of
  explanations for repeated incidents (`--dedup-hours`), the explanation written as an
  `events.k8s.io/v1` Event on the failing workload (`--no-events` to turn it off), and Prometheus
  metrics with health and readiness endpoints (`--metrics-address`).
- One retry, 30 seconds later, for a call that fails with a timeout, a failed connection, `429`
  or a `5xx` status; a call that never reached the endpoint does not count against the budget.
  The start of the endpoint's error body is logged.
- Counters for retried calls (`kausa_explanations_retried_total`) and watch errors
  (`kausa_watch_errors_total`).
- `kausa --help` and `kausa --version`.
- The controller image (`docker build --target runtime`): a static binary on distroless, non-root,
  for linux/amd64 and linux/arm64.
- A Helm chart in `charts/kausa`, with the permissions of the reference, the restricted Pod
  Security settings, the API key as a file from your Secret, a metrics Service and an optional
  NetworkPolicy.
- Documentation: scope and positioning after a competitive survey, the planned architecture, the
  detection and redaction rules, the permissions and the data sent to the model provider for
  v0.1, how to build from source and run the checks, a security policy with a threat model, a
  contributing guide, and the decision records in `docs/adr/`.

[unreleased]: https://github.com/fedeam/kausa/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/fedeam/kausa/compare/v0.6.3...v0.7.0
[0.6.3]: https://github.com/fedeam/kausa/compare/v0.6.2...v0.6.3
[0.6.2]: https://github.com/fedeam/kausa/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/fedeam/kausa/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/fedeam/kausa/compare/v0.5.2...v0.6.0
[0.5.2]: https://github.com/fedeam/kausa/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/fedeam/kausa/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/fedeam/kausa/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/fedeam/kausa/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/fedeam/kausa/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/fedeam/kausa/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/fedeam/kausa/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/fedeam/kausa/releases/tag/v0.1.0
