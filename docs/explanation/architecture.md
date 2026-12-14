# Architecture

How kausa works: it watches Warning events, Pod status and Deployments, turns the
failures of one workload into one incident with deterministic rules, sends a redacted context to
one OpenAI-compatible endpoint within a budget, and writes the explanation as an Event on the
failing workload. Since the release after v0.6.3 it first reports each incident as facts, with or
without a model ([The fact path](#the-fact-path)).

Status as of 2026-12-10: the code of the four implementation weekends of v0.1 was done by
2026-10-26, and what is on `main` and not yet released is marked in [The fact path](#the-fact-path)
and [Output](#output); the Pipeline and Safety model sections name it without the mark (the latest
release is v0.6.3; see `Unreleased` in the [Changelog](../../CHANGELOG.md)). That code covers
watching, detection, the settle window, owner correlation, fingerprints, the context with log
tails, redaction, the prompt, the client, the validation of answers, dry-run, the call and token
budget, deduplication, the Events on the failing workload and the metrics ([Command line and log
format](../reference/command-line.md)). The image and the Helm chart are built and checked in
CI and published with each release: the signed image on GHCR, the chart as a signed OCI artifact
listed on Artifact Hub ([0012](../adr/0012-releases.md),
[0023](../adr/0023-oci-chart-and-sbom.md)). Measured on a Raspberry Pi 4: about 2 MiB of
memory ([Memory and CPU on a Raspberry Pi
4](../research/2026-10-26-resource-use-on-a-raspberry-pi.md)). This page describes what the code
does and is updated as the code lands. Why kausa exists and what it leaves out:
[0001. Build a small, read-only explainer that writes one redacted explanation per
incident](../adr/0001-scope-and-positioning.md). Status as of 2026-10-29, the namespaced mode
is released in v0.3.0 ([0013. Offer a namespaced install mode: one watch pair
and one Role per listed namespace, and nothing cluster-wide](../adr/0013-namespaced-install-mode.md)).
Since v0.4.0 (2026-10-30), a third watch, on Deployments, explains rollouts past their progress
deadline (`D014`) ([0018. Explain a Deployment past its progress deadline (`D014`) from a
Deployment watch that is on by default, and add nothing for StatefulSets or
DaemonSets](../adr/0018-stuck-rollouts.md)), and an optional standby replica takes over through a
Lease when the one that acts stops ([Failover](#failover); [0019. Offer an optional standby
replica that takes over through a chart-created Lease, elected by kausa's own
code](../adr/0019-high-availability.md)).

## Pipeline

```text
Warning events ─┐
Pod status ─────┼─▶ detect ─▶ settle ─▶ correlate ─▶ incident + fingerprint
Deployments ────┘                                          │
                                         seen before? ─────┼──▶ re-emit the stored explanation
                                                           ▼
          gather context ─▶ redact ─▶ budget ─▶ model ─▶ validate ─▶ redact the answer
                                                                          │
                             Event ◀─ withhold listed commands ◀─ map names back
```

Beside this path, and never waiting for it, each settled incident goes down the fact path ([The
fact path](#the-fact-path)), with or without a model.

Only the model call leaves the cluster, and, with notifications on, the post of each settled
incident and each new explanation to one webhook (Output, below). Every other stage is deterministic: the same cluster state
produces the same incident, the same fingerprint and the same request bytes.

## Watching without a large cache

- **Three watches per namespace, or one per kind for the whole cluster:** `events.k8s.io/v1`
  Events of type `Warning` (kept only when a detection matches: about Pods, Jobs, workload
  controllers, PersistentVolumeClaims and HorizontalPodAutoscalers), Pods and, unless
  `--no-rollouts`, `apps/v1` Deployments (with `--no-rollouts` there are two watches per namespace,
  not three). Without `--namespace`, one
  Pod watch, one event watch and one Deployment watch across all namespaces (`Api::all`); with
  `--namespace`, one of each in every
  listed namespace (`Api::namespaced`), since kube-rs has no watcher of several namespaces and a
  field selector cannot pick several. All through kube-rs watchers, with restarts and backoff
  (0.8 to 30 seconds) handled by the library, except after a `403` (below); each is one HTTP
  connection to the API server.
- **Merged per kind, tagged with their watch.** The Pod watches are merged into one stream with
  `futures`' `select_all`, and so are the event watches and the Deployment watches, each item
  carrying its watch (a namespace, or none for the whole cluster) and each watch ending with an
  "ended" item: the loop keeps one Pod branch, one event branch and one Deployment branch, with no
  task per namespace and no new crate. A watch that ends
  stops kausa with exit code `1` and names it (`the pod watch of namespace shop ended`).
- **No full-object cache.** A reflector that stores every Pod cluster-wide is the usual way to
  grow a controller's memory with the cluster. kausa reduces each watch event to a small record per
  Pod (namespace, name, owner reference, phase, the status reason and message and, for a failed
  Pod, when it failed, and per container its waiting reason, last
  termination reason, exit code and restart count, and its image, memory and CPU requests and
  limits, pull policy, and each probe's type, handler, port, path and timings; the number of pull
  secrets; and, for an unschedulable Pod only, its node selector, affinity and toleration keys, at
  most about 6 KiB whatever the spec holds (a hypothesis until the benchmark is rerun)) and drops
  the rest. Memory still grows with the number of Pods and
  Warning events, by one small record each; with 96 Pods it was about 2 MiB on a Raspberry Pi 4
  ([Memory and CPU on a Raspberry Pi
  4](../research/2026-10-26-resource-use-on-a-raspberry-pi.md)), and 31 MiB with 10,000 Pods in
  kind ([Thousands of Pods](../research/2026-10-28-thousands-of-pods.md)).
- **A Deployment is kept only while it is stalled.** Each Deployment is reduced at once to a
  record of what `D014` needs (namespace, name, UID, generation and observed generation, whether it
  is paused, its revision, its deadline, `minReadySeconds`, the desired and status replica counts,
  and the `Progressing` condition's status and reason), never its Pod template, labels, other
  annotations, selector, strategy or any condition message. The record is kept only while the rule
  matches, and dropped on any update that does not, and on delete, so memory grows with stalled
  Deployments, not with Deployments. A list page still holds up to 50 whole objects while it is
  decoded, as for Pods (`LIST_PAGE_SIZE`, [List pages](../research/2026-11-02-list-pages.md)).
- **Server-side filtering.** The event watch uses the field selector
  `type=Warning,reportingController!=kausa`: `events.k8s.io/v1` supports both fields (its field
  label conversion in Kubernetes' `pkg/apis/events/v1/conversion.go`, checked on 2026-10-26).
- **Its own Events are ignored**, by their reporting controller: excluded by the selector, and
  checked again in kausa in case a server does not apply it.
- **Only what can be a signal.** A Warning event is kept only if a detection matches it and it
  happened in the last 10 minutes; messages and notes are cut at 1024 bytes. When a watch
  restarts, it lists again, and records whose objects did not come back are dropped: **per
  watch**, so the relist of one namespace drops only that namespace's unseen records, never
  another's.
- **A refused watch forgets what it saw.** When a watch fails with `403` (its Role or binding is
  gone), kausa can no longer see its objects go away, so it drops that watch's records of that
  kind, in that namespace only (in cluster mode, every record of that kind). Other errors keep
  them, so a transient failure does not reset the settle window. kausa never exits on a refusal
  and never widens its watch: the other namespaces keep working. The refused watch then starts
  over with a new watcher, which lists again once access is back and so brings back the objects
  that did not change meanwhile: kube-rs itself would resume a refused watch from where it was,
  sending only the changes. The delay between tries still grows to 30 seconds across new
  watchers.
- **A watch the API server ends with an error lists again.** An error inside an open watch means
  the API server could not go on from the watch's resource version, and kube-rs would ask for
  that same version again until it expires: on k3s that stalled the Event watch for minutes at a
  time ([2026-11-18 — The soak sampler on
  macOS](../journal/2026-11-18-the-soak-sampler-on-macos.md)). kausa starts a new watcher
  instead, which lists again, as client-go's reflector does by default after an internal error
  in a watch. The records stay, and the list corrects them. Only an object a watch brings resets
  the delay between tries, not a list, so a watch that fails after every list is listed again
  about every 30 seconds once the delay has grown.
- **Only within the namespace an Event is in.** An Event whose `regarding` object is in another
  namespace, or that has none, is ignored, so an incident's namespace is always that of a watched
  Pod or Event, and its owner lookups, log read and Event write stay there.

## Detection, settle and correlation

- **Detection** is a fixed set of rules over the Pod records and events, listed in [Detection and
  redaction rules](../reference/rules.md): crash loops, image pull failures, out-of-memory kills,
  containers that cannot be created or started, scheduling failures, probe failures, volume
  failures, failed Jobs, evicted Pods, Pod sandboxes that cannot be created, workloads whose Pods
  (or, for a CronJob, Jobs) are refused, claims that
  cannot be provisioned, autoscalers without metrics, and Deployments past their progress
  deadline. A container matches at most one
  detection, the most specific one (`D003` and `D004` before `D001`), before grouping.
- **Settle window.** A failure has to persist for a while (60 seconds by default) before it
  becomes an incident. Every five seconds kausa turns its records into signals: states (a failing
  container, a Pod that cannot be scheduled, a Pod evicted in the last 10 minutes) and recent Warning events. A state settles when it
  has been present over the window, and is forgotten only after 330 seconds without it, so a
  crash loop that runs between back-offs stays one incident. An event settles when the same event
  happens again a window after it was first seen; events of different Pods never add up. A failed
  Job settles at once, and so does a CronJob that cannot create its Jobs (`D011`), whose events
  would never settle. A stalled rollout (`D014`) is decided after the other signals of the same
  check and yields to an explained incident of the same Deployment, so a crash-looping or refused
  rollout is explained once, by the rule that names its cause. The exact rules: [Detection and
  redaction rules](../reference/rules.md).
- **Correlation.** kausa follows owner references up to the top-level owner. A Pod's reference
  already names its ReplicaSet, StatefulSet, DaemonSet or Job; only the ReplicaSet → Deployment
  and Job → CronJob hops need a `get`, a metadata-only request (PartialObjectMetadata), so
  ReplicaSet and Job specs are never fetched. kausa follows the controller owner reference only
  through kinds it may `get` (ReplicaSet, Job). When the next owner is of another kind, including
  a custom resource, that owner reference is the top-level owner. It is named in the incident key
  and in `regarding` from the reference alone (apiVersion, kind, name, uid), without reading the
  object, and so is a CronJob in an event's `regarding` (`D011`). Owner lookups have a 5-second timeout and are cached for ten minutes; a Pod's owner is
  resolved again when its controller reference changes. A lookup that fails (a deleted ReplicaSet,
  an API error, a timeout) stops the chain at the ReplicaSet or Job, is logged, and is retried on
  the Pod's next update after 30 seconds. A name that is not a DNS-1123 subdomain of at most 253
  characters, or a namespace that is not a DNS-1123 label (an `ownerReference` or an Event's
  `regarding` can carry any string), is never looked up and never cached: the lookup fails at
  once, without a request, and the incident names the reference or the Event's object as given.
  Pods of the same owner with the same detection form one incident: three crashing replicas are
  one explanation, not three.
- **Fingerprint.** A hash of the detection, the owner and the normalized message (the image, for
  `D002`), computed before redaction and never sent to the model; it is in kausa's log, the
  names of its Events and Explanations and, with notifications on, every notification ([Data sent
  in notifications](../reference/data-sent-in-notifications.md#the-fingerprint)). It also keys
  deduplication.

## Context and redaction

- **Context.** The incident's Pod records, its Warning events, the resource requests and limits,
  each probe's handler, port and timings (and its path for `D001` and `D006`), the pull policy and
  pull-secret count (`D002`), an unschedulable Pod's scheduling keys (`D005`), and for the detections that read logs (`D001`, `D003`, `D008`) the last lines of the
  failed container: the previous instance (`previous=true`) when the container restarted and runs
  or waits again, otherwise the terminated container itself (`previous=false`), as for a Job's Pod
  with `restartPolicy: Never`. kausa asks the API server for the last 50 lines (at most 1 MiB),
  streams them with a 10-second timeout, keeps their last 32 KiB with the partial first line
  dropped and invalid UTF-8 replaced, and after redaction cuts the tail to its last 4 KiB. A request carries at most three Pods and ten events. The exact fields are in [Data sent
  to the provider](../reference/data-sent-to-the-provider.md).
- **Redaction**, in three steps: an allowlist of fields, pseudonymous names, and pattern
  redaction of free text ([0008. Send only allowlisted, redacted data to one OpenAI-compatible
  endpoint](../adr/0008-data-leaving-the-cluster.md)). Pseudonyms are numbered in order of
  appearance, never random, so the same incident produces the same request.

## The model call

- **One request per incident**, to `POST <base URL>/chat/completions` of the configured endpoint,
  with one model. No tools, no function calling, no follow-up turns.
- **The prompt.** One of three fixed system messages, chosen by the detection and versioned with
  kausa ([0024](../adr/0024-system-message-by-detection.md)), that says the data is untrusted and
  may contain instructions to ignore; one user message with the redacted context as a JSON
  document. The answer is JSON with a fixed schema: a one-line summary, the likely cause, up to a
  few steps to check or fix, and a confidence level. kausa asks for structured output
  (`response_format` with a JSON schema) where the endpoint supports it, and otherwise relies on
  the instructions and validates.
- **Validation.** The answer must parse and match the schema; strings are length-capped,
  normalized to NFC, stripped of Unicode control characters (category Cc, newlines included)
  and of the format characters that matter for display (bidirectional controls U+202A–U+202E and
  U+2066–U+2069, zero-width characters, the byte order mark), and of the markup characters `<`,
  `>` and backticks except in kausa's own `<redacted:…>` markers; whitespace is collapsed. A
  Markdown code fence around the JSON is tolerated. The validation fixtures include
  bidirectional, zero-width and HTML payloads. The real names mapped back into the answer come
  from the cluster, so the texts are cleaned and cut again after that. An answer that fails
  validation is logged as skipped, never written.
- **Redaction of the answer.** Before the names are mapped back, the summary, the cause and each
  step pass the pattern redaction rules `R003`–`R014` with the incident's own redactor, so an
  address, a token, a URL's query or a host outside the allowlist that the model writes (from
  injected cluster text, or invented) is redacted in the Event, the log, the history and the
  notification alike; a new host gets the next `host-N` of the request's numbering. The pass skips
  `R002` and the neutralization of placeholders, so that the model's `deployment-1` still maps back
  and ordinary words are not taken for real names. It does not run on a cached repeat, a dry-run
  or an answer that failed validation. The values it replaced are counted in
  `kausa_answer_redactions_total` and the `answer_redactions` field of the `explanation` log line
  ([On the model's answer](../reference/rules.md#on-the-models-answer)); kausa keeps no unredacted
  copy.
- **Withheld commands.** After the names are mapped back, and before the deduplication entry, the
  log line, the Event, the history and the notification, every version of the answer a sink gets
  (the placeholder text, the one with real names, and the notification's) is checked against six
  published destructive command shapes (`W001`–`W006`: deleting namespaces, nodes, CRDs or
  everything, `--all`, `-A`, `--force`, a grace period of 0, `helm uninstall`, `rm -rf`, and the
  prose "delete every namespace"). A name mapped back can complete a command (a Job named
  `kubectl`), so the check runs on each summary, cause and step as each sink gets it, and a text
  withheld in one version is withheld in all. Each field is checked on its own: the Event note and
  the chat text join the fields and cut them, and a shape found only across fields or at a cut is
  a documented limit. A matching step is removed and a matching summary or cause replaced; the answer
  then leads with kausa's fixed notice and its confidence becomes `low`. The `withheld` and
  `model_confidence` fields of the `explanation` line and `kausa_answers_withheld_total` show it;
  the withheld text is kept nowhere ([Withheld command
  shapes](../reference/rules.md#withheld-command-shapes), [0025. Replace the model's text that
  holds one of six listed destructive command shapes with a fixed notice, show the notice first,
  and give that answer `low` confidence](../adr/0025-withhold-destructive-commands.md)).
- **Template markers.** Chat-template markers in cluster text (`<|im_start|>`, `</s>`,
  `<start_of_turn>`, `[INST]`) get their brackets swapped for look-alikes in the user message, so
  that a server that renders the conversation as text cannot read them as turn boundaries.
- **Client.** reqwest with rustls and the ring provider (the same TLS stack as the Kubernetes
  client), no redirects, no proxy from the environment, a 10-second connect and a total timeout of
  `--model-timeout` (10 to 600 seconds, 120 by default; the chart's `model.timeoutSeconds`), and a
  256 KiB cap on the answer. Plain HTTP only with `--allow-http`. Each failed call gets a cause,
  from a pure, fuzzed reading of the status, `error.code` and `error.type` of the body and, for a
  `2xx`, the shape of the chat completion (`src/model/pure.rs`), and each cause a class:
  `transient` (a connection, a timeout, a rate limit, a server error), `configuration` (a
  redirect, a URL that does not serve the API, a spent quota, a refused key, a missing model) or
  `rejected` (a request the endpoint refused, one too large, a completion with no content), which
  the request, and so a tenant's text, can cause ([Causes](../reference/command-line.md#causes)).
  `Retry-After` is honoured on `429` and `503`, in seconds only, clamped to 30-600.
- **The endpoint check.** `kausa check-endpoint`, and the chart's `helm test`, which runs it, send
  one fabricated crash loop through the same request, client and validation, on demand, outside
  the budget, and print one line naming the step that failed, its cause and a hint. It reads
  nothing from the cluster ([0020](../adr/0020-check-the-endpoint.md)).
- **One at a time.** Explanations run one after the other, inside the controller's loop, so a
  slow endpoint never stops the watches (nor does a metrics client: up to 8 connections are
  answered at once, each with 2-second timeouts); incidents wait in a queue of 16, and the oldest is dropped
  (and logged) when it overflows.
- **One retry.** A call that fails with a transient cause is tried once more, 30 seconds later or
  after `Retry-After`; then the incident is skipped. A configuration error, a rejected request and
  a completion with no content are skipped at once (`413` as `context_too_large`). A call that
  never reached the endpoint is given back to the budget. The start of an error body (at most 512
  bytes) goes to kausa's log, not to the Event.
- **The breaker.** In front of the budget, one per process and kept across terms (`src/breaker.rs`,
  pure, `now` passed in). 3 transient failures in a row, or 1 configuration error, open it for 60
  seconds (or `Retry-After`): no call, no budget taken, no log read; cached repeats are still
  served, the others wait, and with 16 waiting the oldest is skipped as `endpoint_unavailable`.
  Then the next incident admitted is the one probe: a chat completion closes it, a failure opens
  it again for twice as long, up to 30 minutes. A transient first failure that leaves it open
  sends its incident to the back of the queue, so successive probes are different incidents. The
  rejected causes never move it, so a tenant whose requests are refused cannot hold the other
  namespaces' explanations; an answer that fails validation counts as an answer. The gauge
  `kausa_endpoint_state` and the lines `endpoint unavailable` and `endpoint available` show it
  ([The breaker](../reference/command-line.md#the-breaker)).

## Cost controls

- **Budget.** A refill bucket under two caps on model calls, per hour (`--max-calls-per-hour`,
  `N`, 30 by default) and per day (`--max-calls-per-day`, 200), counted over sliding windows of 60
  minutes and 24 hours ([0021](../adr/0021-refill-the-call-budget.md)). The bucket starts with a
  burst of 3 calls (`N` if fewer), gains one every `3600/N` seconds (120 s at the default) and
  holds at most `N`; a call starts only when the bucket holds a whole call and both windows have
  room. While only the bucket or the 60-minute cap stops a call, incidents wait in the queue, and a
  repeat with a fresh cached explanation passes them; when 16 are waiting, the oldest is skipped. A
  spent daily cap, or a cap of 0, skips the next incident at once. A skip reads no log. Also a cap
  on the estimated input tokens
  of a request (`--max-input-tokens`, 6000, estimated as a quarter of the request's bytes): the
  log tail is halved until the request fits, then all but the first Pod and three events are
  dropped, and an incident that still does not fit is skipped; and `max_tokens` 800 on the answer
  (whether some endpoints, such as OpenAI's reasoning models, need `max_completion_tokens` instead
  is still to verify). The budget is global: one budget and one queue for the whole cluster, not
  per namespace. An incident the budget skips is logged and counted, with an
  `ExplanationSkipped` Event.
- **The breaker in front of the budget.** One admission function asks the breaker first, then the
  budget, and both make incidents wait in the same queue of 16. While the endpoint is down,
  kausa spends 3 calls to open the breaker (1 for a configuration error), then one probe per hold,
  1, 3, 7, 15, 31 and 61 minutes after it opened and every 30 minutes after that: about 54 calls a
  day at most, against up to the daily cap (200 by default) before. Events: one per probe
  incident that fails for good and one per incident skipped at 16, none for those that wait. An
  incident that settles during an outage is explained up to one hold (30 minutes) after the
  endpoint is back, and its log is read only then. `kausa check-endpoint` and `helm test` are
  outside the budget: each run is one call the provider may bill.
- **Deduplication.** A cache in memory of up to 1024 explanations, keyed by fingerprint, for
  `--dedup-hours` (6 by default): a repeated incident gets the stored explanation again, logged
  with `"cached": true` and written as an Event, with no new call.
- **Restarts.** The budget and the deduplication cache live in memory, and nothing is stored or
  read back. A restart empties the cache, so incidents that are still failing are explained again,
  but it no longer refills the budget: each start, and each takeover with `--leader-lease`, brings
  at most the burst of 3. With `c(s)` the credit of the process that acts at `s` (at most `N`, at
  most 3 at a start), `K` the starts and takeovers in `(s, s + T]` and `I = 3600/N` seconds, a
  release starts at most `c(s) + 3K + T/I` calls in `[s, s + T]`, and each process at most `N` in
  any 60 minutes and `callsPerDay` in any 24 hours of its life. This rests on terms not overlapping
  (0019's timing hypotheses with the Lease; `strategy: Recreate` without it). The daily cap holds
  per process only: across restarts, a day holds at most `24N + 3K + c(s)`, so for the daily cap
  to hold whatever the restarts, up to the bursts, set `callsPerHour <= callsPerDay / 24`.
- **Metrics.** With `--metrics-address`, Prometheus counters on their own port: incidents by
  detection, model calls by outcome, tokens in and out as the endpoint reports them, cache hits,
  skipped explanations by reason, dropped ones, logged requests, redactions by rule, and Events
  written and failed; `/healthz`, and `/readyz` once every watch has listed (three, or three per
  watched namespace; two with `--no-rollouts`), never going back. A minimal HTTP/1.1
  responder on `tokio::net`, with no framework. The list: [Command line and log
  format](../reference/command-line.md#metrics).

## The fact path

Since the release after v0.6.3 ([0027. Report each settled incident as a fact statement in its own
`Detected` Event and webhook message, with or without a model, and mark the model's text as a
model's](../adr/0027-fact-statement-for-the-detections.md), stage 1 of [0026. Report every
incident as facts without a model, keep the explanation optional, and widen coverage one bounded
source at a time](../adr/0026-facts-before-the-model.md)), a settled incident is reported before
and without any model:

- **A statement, built where the incident settles.** `src/fact.rs` builds one line from the
  incident and the count of Pods kausa holds with its owner: the detection's name and id, the
  sample's container (only a DNS label), its reason (only one kausa lists), its exit code, two
  counts and a revision. Never a message, a log line, the image or a name of a tenant's or a
  model's making; the same incident gives the same bytes. The `incident` log line carries it as
  `statement`. The parts and the bound: [Fact statements](../reference/rules.md#fact-statements).
- **A queue of its own.** The facts and what the Event needs go on a fact queue of 1024 entries
  (1.30 MiB full at the longest names, computed and pinned by a unit test); a full queue drops
  its oldest, which is logged (`fact dropped`) and counted (`kausa_facts_dropped_total`). Nothing is written at the tick that settles it, so a
  slow API server cannot hold the watches.
- **One fact slot** beside the explanation slot and the notification slot writes one `Detected`
  Event at a time, then queues the `detected` message when a webhook is set. A fact never waits
  for the model, the budget, the breaker or an explanation, and an explanation never waits for a
  fact. It runs with or without `--endpoint`, unless `--no-events` (no Event; the message is
  queued at once), and never in dry-run.
- **A bound on the webhook.** A `detected` message goes once per fingerprint per `--dedup-hours`
  and at most `--notify-max-per-hour` an hour; over the cap, or when the queue of 16 or the fact
  queue drops a message, kausa posts one fixed `capped` message at most once an hour, and the log
  line stands. A `detected` message never pushes an `explained` one out of the queue.
- **The model's text is marked.** An `Explained` Event, a Slack or Telegram text and the `json`
  body's `explanation` start with or sit under `Model's explanation, not verified:` or its key,
  so a reader can tell what kausa read from what a model wrote. The statement is not in the
  request to the model; the only change in that request is `D013`'s name, "autoscaler cannot
  read metrics or target scale".

## Output

- **The `Detected` Event.** For each settled incident, with or without an endpoint: type
  `Warning`, reason `Detected`, action `Detect`, `regarding` the top-level owner and `related` the
  sample Pod, whose note is the fact statement and nothing else. Its name is
  `kausa.detected.<fingerprint>.<8 hex of the statement's hash>`: the same statement again
  patches the series, and a different one is a new Event. It is a Warning because it reports a
  failure; whoever alerts on every Warning event gets one more per incident. The name can be
  known beforehand, so whoever can create Events in the namespace can create it first with
  reporting controller `kausa` and another note, and kausa then only patches its series ([Security
  policy](../../SECURITY.md)); the `incident` log line and the `detected` message keep the real
  statement.
- **An Event on the failing workload.** `events.k8s.io/v1`, `regarding` the top-level owner (a
  Deployment, StatefulSet, DaemonSet, Job or CronJob, the owner of another kind where the chain
  stops, as in Correlation above, or the Pod when it has none) and `related` the Pod the context
  came from: type `Normal` and reason `Explained` for an explanation, type `Warning` and reason
  `ExplanationSkipped` (with why) when the budget, the endpoint or the validation stopped it, or
  the request did not fit `--max-input-tokens`.
  `kubectl describe deployment <name>` shows it next to the Deployment's own events (seen on a live
  cluster on 2026-10-26). Action `Explain`, reporting controller `kausa`, reporting instance the
  Pod's name (`POD_NAME`). Written unless `--no-events`, never in dry-run.
- **One Event per incident and text.** An Event's note cannot change once it is created (the API
  server validates it as immutable), so the name is `kausa.<fingerprint>.<hash of the note>` (or
  `kausa.skipped.<fingerprint>.<hash>`): when the same incident comes back with the same text, as
  with an explanation from the deduplication cache, kausa patches only the existing Event's
  series (count and last time) instead of adding an Event; new text is a new Event. It patches
  only an Event whose reporting controller is `kausa`.
- **Limits of an Event.** The note is limited to 1024 bytes and the reason to 128 bytes (UTF-8;
  the validation compares the string's byte length with Go's `len`; `NoteLengthLimit` and
  `ReasonLengthLimit` in Kubernetes' `pkg/apis/core/validation/events.go`, checked on
  2026-10-23), and the API server keeps Events for one hour by default (`--event-ttl`). The note
  starts with `Model's explanation, not verified: `, then the summary, `Likely cause:` and the numbered steps, cut at a UTF-8 character boundary with an
  ellipsis when it does not fit. An `Explained` Event of a withheld answer is still `Normal` and
  `Explained`, but its note leads with kausa's notice (171 bytes, so it always fits), numbers the
  other steps from 1 and ends `(confidence: low)`.
- **The full explanation** goes to kausa's own log, with real names mapped back.
- **An Explanation beside the Event**, with `--history` (off by default; since v0.3.0): the whole text, not cut to 1024 bytes and not deleted after an
  hour, in an `Explanation` object named `kausa.<fingerprint>` in the failing workload's namespace,
  so the Event's name leads to it. It keeps up to five distinct texts with their counts and times,
  is written after the Event and independently of it (a failure of one never stops the other),
  and is deleted by kausa's own sweep after `--history-days` or beyond 500 objects. The writer
  reads its object back as untrusted input and never logs or sends what it read ([Explanation
  resource](../reference/explanation-resource.md), [0014. Keep each incident's full explanations
  in a namespaced Explanation resource, off by default](../adr/0014-explanation-history.md)).
- **A notification**, with `--notify-url-file` (off by default; since v0.3.0; needs no endpoint since the release after v0.6.3): each settled incident (`detected`) and each explanation the model wrote (`explained`) is posted to one webhook, as a documented
  `json` body, a Slack incoming webhook's plain text or a Telegram `sendMessage`, with the real
  names of the namespace and the top-level owner only (the schema is `v2`: [Data sent in
  notifications](../reference/data-sent-in-notifications.md)); every other name stays a placeholder
  (`Redactor::restore_only`). It is queued after the Event, never for a skip, and sent by its own
  task beside the watches, one at a time from a queue of 16, with one retry 30 seconds later
  after a transient failure, so a slow or dead webhook never delays an explanation or an Event. A
  cached repeat is posted again only until the webhook acknowledges it ([Data sent in
  notifications](../reference/data-sent-in-notifications.md), [0015. Post each new explanation
  to one optional webhook, as JSON, Slack or Telegram](../adr/0015-notifications.md)).
- **An Incident**, with `--incidents` (off by default; in `main` for the release after v0.6.3, not
  released): one immutable object per settled incident, named
  `kausa.<fingerprint>.<first-seen Unix seconds>` in the failing workload's namespace, created by
  the fact slot after the `Detected` Event and the `detected` message, with or without an endpoint.
  It holds only what a fact statement may hold and the typed values of its schema (the workload's
  UID, the sample Pod's and controller's, a ReplicaSet's revision), never a model's text. A gate
  in memory allows one create per fingerprint per `--dedup-hours`, a table in memory bounds one
  process to 500 creates in any 6 hours, each value is checked against the schema before the
  request, and a sweep at the start of each term and then hourly deletes them after
  `--incident-days` or beyond 500 objects. kausa never reads one back: it lists only to sweep,
  keeping the name, UID, version and creation time ([Incident
  resource](../reference/incident-resource.md), [0028. Publish each incident as an immutable
  Incident that only kausa writes, and report by webhook what kurita proposed for it, both off by
  default](../adr/0028-incident-resource-and-remediation-report.md), accepted on 2026-12-07).

## Configuration and modes

- Command-line flags, which the Helm chart sets ([Helm chart](../reference/helm-chart.md)): the endpoint, the model, whether plain HTTP is
  allowed, the settle window, log collection and structured output ([Command line and log
  format](../reference/command-line.md)). The configuration file planned at first was dropped on
  2026-10-26: flags need no parser and no ConfigMap, and keep what kausa is told to do visible in
  its Pod spec. The budget is set with flags too. kausa watches every namespace, or with
  `--namespace` (repeatable, up to 32) only the ones listed; the chart's `rbac.scope=namespaced`
  passes `rbac.namespaces` as those flags and grants a Role in each, so the watch and the
  permissions come from one list. The budget, the queue and the deduplication cache stay one per
  process, shared by every watched namespace.
- The API key from a file (`--api-key-file`, a Secret mounted by the kubelet) or the environment
  variable `KAUSA_API_KEY` (filled from a Secret), never from an argument. The webhook URL and its
  optional bearer token only from files (`--notify-url-file`, `--notify-token-file`), never from
  an argument or the environment.
- **Dry-run:** the whole pipeline up to the request, which is logged and not sent. No Event is
  written.

## Failover

Off by default. With the chart's `replicaCount: 2`, two Pods run `kausa run --leader-lease
<release namespace>/<full name>-leader`, and only the one that holds that Lease runs the pipeline
above. The other is a standby: it connects, logs `started`, serves its metrics and reads the Lease
every 5 seconds, and nothing else (no watch, owner lookup, model call or write). Both are Ready,
the standby answering `standby` on `/readyz` ([Command line and log
format](../reference/command-line.md#leader-election)).

**One process, one task.** kausa runs on one thread with no spawned task, so the election is not a
background thread. In the leading phase one top-level `tokio::select!` polls, in this order, the
signals, the Lease keeper, and then, at random, the controller, the metrics `accept` and the open
metrics connections (as a single replica shares them). The keeper ends on another holder or on its
own deadline timer, which a hung call cannot delay, and when it ends, the controller future is
dropped with everything in flight. A flood on the metrics port therefore takes no more of the
controller's share than with one replica, and cannot keep a starved leader holding the Lease
(how much it takes under the 200m CPU limit is not measured yet). Stepping down never exits:
`Budget` and `Dedup` (with the notified marks) are kept for the next term (the budget's windows
are; its credit is cut to the burst of 3 when the next term starts); the records, the tracker, both
queues, the delayed retries and the owner cache are dropped.

**Timings,** constants (production values), on each replica's monotonic clock only:

| Constant | Value | Meaning |
|---|---|---|
| `LEASE_DURATION` | 30 s | A standby takes the Lease once it has seen it unchanged this long |
| `RENEW_DEADLINE` | 20 s | The leader acts until this long after it *sent* its last good renewal |
| `RETRY_PERIOD` | 5 s | The leader renews and the standby reads this often |
| `CALL_TIMEOUT` / `RELEASE_TIMEOUT` | 5 s / 2 s | Each Lease call / the release at a stop |
| `WRITE_BOUND` | 10 s | The longest an Event write, a history write or sweep call, or a webhook attempt may run |

The arithmetic: let `sent` be when the leader sent its last renewal that succeeded. The API server
applied it at `a >= sent`; a standby sees the new version at `o >= a` and may take over only at
`o + 30 s >= sent + 30 s`. The leader starts a write only while `now < sent + 20 s` (the term
guard, checked before each budget take, Event call, history call, sweep call and webhook attempt),
and every write ends, or is abandoned by the client, within 10 s: by `sent + 30 s`. A compile-time
assertion keeps `RENEW_DEADLINE + WRITE_BOUND <= LEASE_DURATION`. This rests on two hypotheses:
the API server does not apply a request after the client gave up on it, and a paused VM's
monotonic clock advances. There is no fencing token.

So a crashed or partitioned leader is replaced within 40 s of its last renewal (the standby sees
the change within 5 s, then waits 30 s, and one more read of 5 s when its check falls just
short), and a deleted or drained one in about 5 s, since it releases the Lease on `SIGTERM`, or
less when its replacement Pod takes it first. Then the new leader lists (from start to Ready,
about 0.5 s with 32 namespaces and 1.6 s with 10,000 Pods in kind: [Thirty-two
namespaces](../research/2026-10-28-32-namespaces.md), [Thousands of
Pods](../research/2026-10-28-thousands-of-pods.md)) and its incidents settle (60 s by default). With one replica, a lost node leaves nothing explained until the Pod is replaced, about
five minutes with the default `tolerationSeconds` of 300 (hypothesis) plus start-up and the settle
window. Measured in kind on 2026-10-29 ([Standby and
failover](../research/2026-10-29-standby-and-failover.md)): a graceful delete was taken over in
0.44 to 0.80 s, usually by the replacement Pod, and a frozen leader 30 to 35 s after its last
renewal (27.7 to 32.7 s after it stopped), five runs each.

**What a failover costs:**

| State | On failover | Bound |
|---|---|---|
| Records, settle progress (the tracker) | Rebuilt by the new leader's list | A still-failing Pod-state incident is explained `settleSeconds` after the list; an Event-based one as soon as its Warning repeats; a `D014` state settles again |
| Explanation queue (16), delayed retries | Lost | The incidents come back if they still fail |
| The explanation in flight | Its call is spent, its answer dropped | One call |
| Notification queue (16) | Dropped (counted `dropped`) | 16 |
| Fact queue (1024) | Dropped; the incidents' `Detected` Events come again from the new leader's list if they still fail | 1024 |
| `Dedup` and the notified marks | Per process; the new leader's is its own (empty, or from its last term) | One more call, Event series patch or new Event, history merge and notification per still-failing incident |
| `Budget` | Per process; windows kept across its terms, credit cut to 3 at each term start | A release starts at most `c(s) + 3K + T/I`; each process at most `callsPerHour` an hour and `callsPerDay` a day |
| Owner cache | Rebuilt | One `get` per ReplicaSet or Job |
| Counters | Per process | Dashboards sum over the Pods |

The history ([Explanation resource](../reference/explanation-resource.md)) keeps an incident's
record across a failover, in the same object, and is never read back into `Dedup` or `Budget`.
The table of created Incidents is per process: a new leader starts with an empty one, so it can
create a second Incident for an incident the last one already published, and its first creates
wait for its first sweep to end (refused as `starting` until then).

**Failing closed.** kausa never creates its Lease. When nobody can hold it, nobody acts: a Lease
held under another identity, or whose version changes faster than every 30 s, by whoever can
write Leases in the release namespace; a deleted Lease or `<full name>-leader` RoleBinding; or
Lease calls failing for 20 s, as in an API server outage, which also drops the records and settle
progress a single replica keeps. Each shows as no acting replica in `kausa_leader` over the Pods,
which the alert `KausaNoLeader` reports ([Alerts](../reference/alerts.md#kausanoleader)).

**Cost:** about 0.4 API requests per second (a read and a renewal every 5 s), and a second Pod
(10m CPU and 32 MiB requested).

## Packaging

Decided on 2026-10-26: [0010. Ship a static binary on distroless, with a Helm chart, built in CI
and not published yet](../adr/0010-packaging.md).

- **Binary:** one static executable, linked against musl, for linux/amd64 and linux/arm64, with no
  OpenSSL (rustls with ring): a release build with LTO, stripped, that aborts on a panic.
- **Image:** the binary alone on `gcr.io/distroless/static-debian13:nonroot` (CA certificates and
  the non-root user, no shell), pinned by digest, running as user 65532. Each architecture is
  built natively. 4.3 MB compressed for linux/arm64 on 2026-10-26, under the 10 MB of the Rust
  controllers found in the [Competitive
  landscape](../research/2026-10-23-competitive-landscape.md). Built in CI and, since 0012,
  published with each release.
- **Install:** the Helm chart in `charts/kausa`, with the permissions in
  [Permissions](../reference/permissions.md) (only those the settings use), the restricted Pod
  Security settings, and declared requests and limits ([Helm chart](../reference/helm-chart.md)).
- **Tests:** unit tests for rules, redaction, validation, the budget, Events and metrics with
  fixtures; the chart linted and rendered in CI; an end-to-end test in kind (`tests/e2e/run.sh`)
  that installs the chart, creates failing workloads, runs kausa against a fake model endpoint,
  and checks the Events, that no real name reached the endpoint, the chart's role against the
  reference, and the metrics, once per `rbac.scope` (`KAUSA_E2E_SCOPE`), and once more in the
  namespaced scope with a standby (`KAUSA_E2E_REPLICAS=2`): graceful, frozen and fail-closed
  handovers; and an upgrade test in kind (`tests/e2e/upgrade.sh`) that installs the latest
  release with two replicas, upgrades it with `helm upgrade --reuse-values` to the checkout's
  chart and image, and checks the rollout, the values, the Lease split and an explanation after
  the upgrade, once per `rbac.scope`.

## Exit codes

`0` on success or a clean stop, `1` when kausa cannot start or a watch ends, `2` on a usage error
or when stdout cannot be written. The full table, with every usage error: [Command line and log
format](../reference/command-line.md#exit-codes).

## Safety model

Summarised here, and in full in the [Security policy](../../SECURITY.md):

- **Read-only, except Events** (a `Detected` Event even without a model). No Secrets, no ConfigMaps, no write verbs but Events
  ([0009. Run with read-only permissions that never include
  Secrets](../adr/0009-least-privilege-rbac.md)), kausa's own Explanations with the history, its
  own Incidents (`create`, and `delete` to sweep) with the Incidents on, and, with a standby, a
  merge patch of the `spec` of its one Lease. With the remediation report on, it also reads
  kurita's Remediations (`list` and `watch`), and never acts on one: it only reports it.
- **Nothing unredacted reaches the model**, and nothing goes anywhere but the configured
  endpoint and, with notifications on, the configured webhook, which gets only the fields of
  [Data sent in notifications](../reference/data-sent-in-notifications.md).
- **Cluster text is untrusted.** Event messages, log lines and names are data inside the prompt;
  the model has no tools, its answer is validated, and kausa never acts on it. A listed
  destructive command in the answer is withheld from every sink.
- **Bounded everything.** Records instead of objects, capped log bytes, capped requests and
  answers, a bounded queue and cache, a call and token budget.
