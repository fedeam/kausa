# Data sent in notifications

Exactly what kausa posts to the notification webhook for each settled incident, each new
explanation, with `--report-remediations` each remediation kurita proposed for one of kausa's
Incidents and, with `--report-end`, when kausa stopped seeing an Incident's failure and whether the
change of a proposed action was seen, in each of its three formats, and what a notification never
contains.

Status as of 2026-11-28: **released in v0.3.0, off by default; schema `v2` since the release after
v0.6.3; the `remediation` message not released, off by default, and its kind cases not run**
(`src/notification.rs` renders the bodies, `src/notify.rs` sends them). Why it works this way:
[0015. Post each new explanation to one optional webhook, as JSON, Slack or
Telegram](../adr/0015-notifications.md) and [0027. Report each settled incident as a fact statement
in its own `Detected` Event and webhook message, with or without a model, and mark the model's text
as a model's](../adr/0027-fact-statement-for-the-detections.md). The `json` body is checked by unit
tests and by the kind test (`tests/e2e/run.sh`) against a fake receiver; the `slack` and `telegram`
bodies are checked by unit tests only. **Nothing has been posted to a real Slack workspace or
Telegram chat with the `v2` texts yet**: a receiver is supported only once it has been tested with a
real webhook. The `remediation` message comes from [0028. Publish each incident as an immutable
Incident that only kausa writes, and report by webhook what kurita proposed for it, both off by
default](../adr/0028-incident-resource-and-remediation-report.md), point 6, accepted on 2026-12-07
(`src/remediation.rs` checks a Remediation, `src/remediations.rs` watches them); its bodies are
checked by unit tests, and the kind cases that post one passed in both scopes on 2026-12-07. The
`closed` and `outcome` messages come from [0029. Report when kausa stopped seeing an incident's
failure, and whether the change of a proposed action was observed, never that the incident was
resolved, off by default](../adr/0029-incident-end-report.md), **accepted on 2026-12-14, not
released, and off by default** (`src/end.rs` builds them, `src/outcome.rs` runs the checks); their
bodies and lines are checked by unit tests, and the webhook of 0029's measurement received them in
kind and, the `closed` ones, on the Raspberry Pis. How to turn them on: [Send notifications to
Slack, Telegram or a webhook](../how-to/send-notifications.md).

## Where it goes

To one URL, the content of the file given with `--notify-url-file` (the chart's
`notifications.existingSecret`), and nowhere else. Notifications are off unless that flag is
given; they need no `--endpoint`. The model endpoint stays the only destination of the context of
an incident ([Data sent to the provider](data-sent-to-the-provider.md)); the webhook gets only
what this page lists.

Every request is a `POST` of a JSON body with:

- `content-type: application/json` and `user-agent: kausa/<version>`, in every format;
- `Authorization: Bearer <token>` only with `--notify-format json` and `--notify-token-file`;
- no cookies, no redirects followed, and no proxy (`HTTP_PROXY` and the like are ignored).

kausa reads only the status code of the answer, never its body.

## When

There are three messages about incidents, a fourth with `--report-remediations`, and two more
with `--report-end`:

- **`detected`**, once per settled incident, with kausa's facts and no text of a model, queued
  after its `Detected` Event (at once with `--no-events`), with or without `--endpoint`. It is
  posted once per fingerprint per `--dedup-hours` (6 by default; with `0`, every occurrence): a
  table of at most 1024 fingerprints, each marked only after a `2xx`, dropping the oldest. So a
  workload that fails, recovers and fails again posts once per window, while its Event's count
  goes up.
- **`explained`**, once per explanation the model wrote, after its Event, with the facts too.
  Never for an `ExplanationSkipped` outcome. A repeated incident explained from the deduplication
  cache is posted again only while the webhook has not acknowledged that explanation with a
  `2xx`, and then with the same text. So `explained` notifications acknowledged with a `2xx` are
  at most the model calls, which `--max-calls-per-hour` and `--max-calls-per-day` bound (30 and
  200 by default). An explained incident is therefore two messages.
- **`capped`**: says that messages were not sent, so that the channel never reads as the whole
  picture. At most `--notify-max-per-hour` `detected` messages start in any 60 minutes (the
  chart's `notifications.maxPerHour`; 30 by default, 1 to 3600). Over it, a `detected` message is
  not sent, is counted as `capped` and logged (`notification capped`), and its Event and log line
  stand. A message dropped by a full queue (below) and an incident whose fact was dropped from the
  fact queue (`fact dropped`, so it has no `Detected` Event and no `detected` message) are not
  sent either. Any of the three owes the fixed `capped` message, which kausa posts before the
  messages still queued, at most once in 60 minutes; a message not sent after it owes the next
  one. Its `limit` is the cap in force, whichever bound it was. Every incident keeps its
  `incident` line in kausa's log. `explained` messages are bounded by the call budget, not by
  this cap, so a release with both sends at most the sum. `capped` never covers `remediation`
  messages: they have their own cap, and one not sent never owes it ([The `remediation`
  message](#the-remediation-message)).
- **`remediation`**, only with `--report-remediations` (the chart's
  `incidents.reportRemediations`, which needs incidents and notifications on and no `--dry-run`):
  what kurita proposed for one of the Incidents this kausa process created, read from kurita's
  Remediation and checked first ([The `remediation` message](#the-remediation-message)).
- **`closed`**, only with `--report-end` (the chart's `incidents.reportEnd`, which needs incidents
  on and no `--dry-run`): kausa stopped seeing the failure of one of the Incidents this process
  created, how, on which basis and when ([The `closed` and `outcome`
  messages](#the-closed-and-outcome-messages)).
- **`outcome`**, only with `--report-end` and `--report-remediations` together: whether the change
  that kurita's proposed action makes was seen on the owner's Pods within a window
  (`--outcome-window-minutes`, 60 minutes by default) ([The `closed` and `outcome`
  messages](#the-closed-and-outcome-messages)).

Never in `--dry-run` (a usage error with notifications), and never at start (there is no test
message). Both tables live in memory and hold per process: after a restart or a takeover, each
incident that still fails is posted once more, within the cap. A receiver that answers after the
10-second timeout can get duplicates: see [Compatibility](#compatibility).

kausa sends one notification at a time, from an in-memory queue of 16 that both kinds share. When it
is full, one more drops the oldest `detected` message; a `detected` message never drops an
`explained` one, so with 16 `explained` messages queued the new `detected` one is dropped; an
`explained` message drops the oldest `explained` one only when no `detected` message is queued. Each
drop is counted as `dropped`, logged (`notification dropped`) and owes the `capped` message. The
queue is sent in the order it was filled, the `capped` message ahead of it when it is owed and due
(`take_next` in `src/notify.rs`). A `detected` message is queued by the fact slot after its
`Detected` Event, and an `explained` one by the explanation's path after its Event; neither waits
for the other, so the two messages of one incident can be queued, and arrive, in either order. kausa
starts each send at least 1 second after the previous one (3 seconds with `telegram`, which allows a
bot 20 messages a minute in a group). A send that times out, cannot connect, or is answered `429` or
`5xx` is tried once more 30 seconds later; any other failure is final.
Notifications still queued are dropped when kausa stops or its lease term ends, and those owe
no `capped` message: the process that would post it is no longer the one that notifies. The log lines and counters are in
[Command line and log format](command-line.md#notifications).

### The `remediation` message

kausa lists and watches `remediations.kurita.fedeam.com/v1alpha1` (in the namespaces it watches)
and, for each Remediation it reads, checks it against its own memory of the Incidents this process
created (at most 500, none dropped before it is 6 hours old). The checks, in this order; a record
that fails one is counted in `kausa_remediations_ignored_total{reason}` with the reason of the
first that fails, and nothing of it is sent:

1. kausa's strict parse of the fields it reads: the name is `kurita.<rest>`, `spec.incident.name`
   is `kausa.<rest>`, `spec.mode` is `proposed`, and every field has the pattern and length of
   kurita's schema (`invalid`);
2. kausa created the Incident `kausa.<rest>` in the Remediation's namespace, with the UID of
   `spec.incident.uid` (`incident-unknown`). kausa reads no Incident back: the lookup is in its
   memory, so a Remediation in one namespace cannot make kausa report about another's Incident,
   and after a restart or a takeover the earlier Incidents are unknown;
3. `spec.incident.detection` and `spec.incident.fingerprint` are the Incident's (`invalid`);
4. the action is one kausa knows (`unknown-action`);
5. the action is allowed for the Incident's detection by [the actions
   table](#the-actions-kausa-reports)
   (`invalid`);
6. `spec.target` is the Incident's object (`target-mismatch`);
7. `spec.proposedAt` is within the Incident's first-seen time and now, both included
   (`time-out-of-range`);
8. no `remediation` message was queued for the Incident before (`duplicate`).

A record that passes them with the action `none` (kurita found nothing to propose) is not sent and
not counted. Any other is queued, and the Incident is marked once it is: **at most one
`remediation` message per Incident**. So delivery is at most once: a message dropped, capped or
failed after it was queued is never queued again, not even at a relist, where its record counts as
`duplicate`. A record that fails is logged as `remediation ignored`, with
its reason and its namespace and name, each checked against its pattern first, at most once a
minute per reason. A relist of the watch checks every record again, so a record already sent
counts once more as `duplicate`, and one of an Incident kausa does not hold as `incident-unknown`.
A deleted Remediation changes nothing.

A `remediation` message never costs a `detected` or an `explained` one anything. It shares the
queue of 16, but is dropped first when the queue is full (the oldest queued `remediation`, else the
new one), and it is taken only when no `detected` or `explained` message waits. At most
`--notify-max-per-hour` `remediation` messages start in any 60 minutes, counted apart from the
`detected` ones. Over the cap it is not sent; dropped or over the cap, it is counted and logged
(`remediation dropped`, `remediation capped`, each at most once an hour), and it never owes the
`capped` message, whose text is about incidents. It is sent and retried as the other messages are.
Its outcomes are counted in `kausa_remediation_notifications_total{outcome}` (`sent`, `failed`,
`dropped`, `capped`), never in `kausa_notifications_total`. At the default of 30, the webhook
carries in any 60 minutes at most 30 `detected` messages, 30 `remediation` messages and 1 `capped`
message, plus the `explained` ones.

### The `closed` and `outcome` messages

Neither says that the failure is resolved, fixed or over, that it will not come back, that anyone
acted, or that a change caused anything: a test checks that no value and no fixed text holds
`healthy`, `fixed`, `resolved`, `recovered`, `ok`, `success`, `worked`, `applied`, `succeeded`,
`remediated` or `restored`.

**`closed`** says that kausa stopped counting the signal of one detection for one Incident it
created in this lease term. An incident closes at the tick where kausa's tracker drops it:

| Detection | `closed.basis` | Closes |
|---|---|---|
| `D001` to `D005`, `D014` | `state` | More than 330 and at most 335 seconds after the last tick that counted the state (for `D014`, once the Deployment no longer matches the rule) |
| `D009` | `recent-state` | More than 330 and at most 335 seconds after the last tick that counted an evicted Pod of the owner, which counts it for 10 minutes |
| `D006`, `D007`, `D010` to `D013` | `event` | At the first tick with no fresh matching Event: at most 605 seconds after its last occurrence, or within 5 seconds of the Event or its Pod being deleted |
| `D008` | none | Never: a failed Job is a terminal fact |

`closed.how` is `source-lost` when a watch that covers the namespace dropped its records on a `403`
after the last signal, and `stopped-observing` otherwise. The watch is the Pods watch for `D001` to
`D005` and `D009`, the Deployments watch for `D014`, and the Events watch for the `event` basis, with
the Pods watch as well for `D006`, `D007` and `D010`, whose Events count only while kausa holds
their Pod. **For `D011` to `D013`, a `closed` message can come while the failure goes on,** because
Kubernetes was seen to stop updating their Events while the failure was still there; its return
within `--dedup-hours` is silent, as for any repeated incident ([Detection and redaction rules](rules.md#when-an-incident-closes)).

**`outcome`** has a check only for an Incident whose Remediation passed every check of [The
`remediation` message](#the-remediation-message) (whether that message was then sent or not) with
an action that changes a workload. The action id chooses the check, and `proposedAt` is only
reported; nothing else of the Remediation is read:

| Action | `outcome.condition` | Seen when, at a tick within the window |
|---|---|---|
| `rollout-undo` | `revision-changed` | Every non-terminal Pod of the owner has a controller ReplicaSet whose revision is not one of those at acceptance (at most 4) |
| `raise-memory-limit` | `memory-limit-changed` | Every non-terminal Pod with the reported container has a memory limit that differs, as written, from the one at acceptance |
| `set-image-pull-policy` | `pull-policy-not-never` | Every non-terminal Pod with the reported container has a pull policy other than `Never` |

The Pods of the owner are those kausa holds in the Incident's namespace whose top-level owner has
the Incident's UID; non-terminal means neither `Failed` nor `Succeeded`. The window is
`--outcome-window-minutes` (20 to 360, 60 by default), from acceptance. `outcome.result` is one of:

- `observed`: the condition held at a tick of the window. Not who made the change, nor that it
  caused anything or stayed.
- `not-observed`: the window ended with at least one non-terminal Pod held and the condition never
  held. Not that nobody acted, nor that the failure goes on.
- `no-pods`: the window ended with no non-terminal Pod of the owner held.
- `not-checkable`: kausa had no single baseline at acceptance (for `rollout-undo`, the revisions of
  at most 4 ReplicaSets; for `raise-memory-limit`, one memory limit of the container, equal in every
  non-terminal Pod that has it; for `set-image-pull-policy`, the policy `Never` in every such Pod),
  decided at once; or, for `rollout-undo` only, its reads of the ReplicaSets had not all ended 900
  seconds after acceptance, or the condition was not decided at any tick of the window's last 600
  seconds.
- `source-lost`: the Pods watch of the namespace dropped its records on a `403` during the window.

**At most one of each per Incident**, each queued after its log line (`incident closed`, `incident
outcome`), in either order. They are one class in the queue of 16, ranked after `remediation`: an
end message never evicts another kind of message and is taken only when no other waits, and any
message that arrives with the queue full evicts the oldest queued end message first. At most
`--notify-max-per-hour` `closed` and `outcome` messages together start in any 60 minutes, counted
apart from the others; over it, or dropped by the full queue, a message is not sent, is counted in
`kausa_end_notifications_total{type, outcome}` and logged (`incident end capped`, `incident end
dropped`, each at most once an hour), and never owes the `capped` message. At the default of 30,
the webhook carries in any 60 minutes at most 30 `detected`, 30 `remediation` and 30 end messages
and 1 `capped` message, plus the `explained` ones.

**A missing `closed` message is not an open failure.** Closings and checks live in kausa's memory
for the lease term: at the end of a term (`SIGTERM`, the lease lost) those not yet taken are counted
in `kausa_incident_ends_lost_total` and dropped; after a crash or a restart, nothing is counted.
An incident held back by `--dedup-hours`, and one whose entry kausa dropped after 6 hours, closes
with no message, counted as `no-incident`; `D008` never closes. kausa reads nothing back: a new
leader closes only the Incidents it created.

## The `json` body

`--notify-format json` (the default). The `explained` body of an example, with invented values:

```json
{
  "schema": "kausa.fedeam.com/notification/v2",
  "type": "explained",
  "kausa_version": "0.7.0",
  "detection": {"id": "D001", "name": "crash loop"},
  "object": {"apiVersion": "apps/v1", "kind": "Deployment", "namespace": "shop", "name": "web"},
  "fingerprint": "5d0c2b7e9a1f4c38",
  "first_seen": "2026-10-28T11:59:00Z",
  "facts": {"reason": "CrashLoopBackOff", "exit_code": 1, "pods_seen": 2,
            "pods_seen_is_minimum": false, "pods_now": 3, "revision": null},
  "explanation": {
    "summary": "The container exits right after it starts.",
    "cause": "It is started with a flag it does not know.",
    "steps": ["Check the container's args in the Deployment."],
    "confidence": "medium"
  }
}
```

The `detected` body of the same incident is the same without `explanation`, and with another
`type`:

```json
{
  "schema": "kausa.fedeam.com/notification/v2",
  "type": "detected",
  "kausa_version": "0.7.0",
  "detection": {"id": "D001", "name": "crash loop"},
  "object": {"apiVersion": "apps/v1", "kind": "Deployment", "namespace": "shop", "name": "web"},
  "fingerprint": "5d0c2b7e9a1f4c38",
  "first_seen": "2026-10-28T11:59:00Z",
  "facts": {"reason": "CrashLoopBackOff", "exit_code": 1, "pods_seen": 2,
            "pods_seen_is_minimum": false, "pods_now": 3, "revision": null}
}
```

The `capped` body has four fields:

```json
{
  "schema": "kausa.fedeam.com/notification/v2",
  "type": "capped",
  "kausa_version": "0.7.0",
  "limit": 30
}
```

The `remediation` body, with `--report-remediations`:

```json
{
  "schema": "kausa.fedeam.com/notification/v2",
  "type": "remediation",
  "kausa_version": "0.8.0",
  "detection": {"id": "D003", "name": "out of memory"},
  "object": {"apiVersion": "apps/v1", "kind": "Deployment", "namespace": "shop", "name": "web"},
  "fingerprint": "5d0c2b7e9a1f4c38",
  "remediation": {"action": "raise-memory-limit", "result": "proposed",
                  "time": "2026-11-24T10:00:12Z"}
}
```

The `closed` body, with `--report-end`, and the `outcome` body, with `--report-end` and
`--report-remediations`:

```json
{"schema": "kausa.fedeam.com/notification/v2", "type": "closed", "kausa_version": "0.9.0",
 "detection": {"id": "D003", "name": "out of memory"},
 "object": {"apiVersion": "apps/v1", "kind": "Deployment", "namespace": "shop", "name": "web"},
 "fingerprint": "5d0c2b7e9a1f4c38", "first_seen": "2026-11-24T09:30:05Z",
 "closed": {"how": "stopped-observing", "basis": "state",
            "last_seen": "2026-11-24T09:58:42Z", "at": "2026-11-24T10:04:12Z", "pods_now": 3},
 "remediation": {"recorded": "yes", "action": "raise-memory-limit", "result": "proposed",
                 "time": "2026-11-24T09:41:20Z"}}
```

```json
{"schema": "kausa.fedeam.com/notification/v2", "type": "outcome", "kausa_version": "0.9.0",
 "detection": {"id": "D003", "name": "out of memory"},
 "object": {"apiVersion": "apps/v1", "kind": "Deployment", "namespace": "shop", "name": "web"},
 "fingerprint": "5d0c2b7e9a1f4c38", "first_seen": "2026-11-24T09:30:05Z",
 "outcome": {"action": "raise-memory-limit", "result_of_record": "proposed",
             "time": "2026-11-24T09:41:20Z", "condition": "memory-limit-changed",
             "window_seconds": 3600, "result": "observed", "ended_at": "2026-11-24T09:55:40Z"}}
```

The unit tests `the_json_body_is_the_reference_example`,
`the_detected_json_body_is_the_reference_example_without_an_explanation`,
`the_capped_json_body_is_the_reference_example` and `the_remediation_json_body_is_the_adr_example`
in `src/notification.rs` compare the bodies kausa builds with these examples, parsed, and
`the_reference_page_holds_the_golden_bodies` checks that this page holds them verbatim;
`the_end_json_bodies_are_the_adr_examples` and `the_reference_page_holds_the_end_bodies_and_lines`
do the same for the `closed` and `outcome` bodies. kausa
serializes the keys of each object in alphabetical order;
their order carries no meaning.

**Whose is what:** `facts` is kausa's, read from the cluster; `explanation` is the model's, and
not verified. In a `remediation` body, `remediation.action` and `remediation.time` are kurita's,
taken from its Remediation after the checks; the detection, the object and the fingerprint come
from kausa's own memory of the Incident, never from the Remediation or from the Incident read
back. In a `closed` or `outcome` body, `remediation.action`, `remediation.time`, `outcome.action`
and `outcome.time` are kurita's, the same two values; everything else is kausa's own memory of the
Incident and its own observation.

| Field | What it holds |
|---|---|
| `schema` | Always `kausa.fedeam.com/notification/v2`. Another version is another string |
| `type` | `detected`, `explained`, `capped`, `remediation`, `closed` or `outcome` |
| `kausa_version` | The version of the kausa binary that sent it |
| `detection.id`, `detection.name` | The rule, from [Detection and redaction rules](rules.md). Not in `capped`; in `remediation`, the Incident's |
| `object` | The incident's top-level owner, the object of the Event's `regarding`: `apiVersion`, `kind`, and its real `namespace` and `name`. No UID. Not in `capped`; in `remediation`, the Incident's `object` as kausa created it |
| `fingerprint` | The incident fingerprint, 16 hexadecimal digits, the one in kausa's `incident` log line and in the Event's name. Not in `capped`; in `remediation`, the Incident's |
| `first_seen` | When the failure was first seen, RFC 3339 in UTC, the same string as in the `incident` log line. In `detected`, `explained`, `closed` and `outcome` |
| `facts` | In `detected` and `explained`: what the [fact statement](rules.md#fact-statements) says but the detection and the container. `reason`, the sample's reason when it is on kausa's list, else `null`; `exit_code`, the sample's exit code or `null`; `pods_seen`, the Pods seen failing (`0` for a detection about the owner itself), and `pods_seen_is_minimum`, `true` when kausa may have seen only some of them; `pods_now`, the owner's Pods kausa holds now, in the incident's namespace; `revision`, the rollout's revision for `D014`, else `null` |
| `explanation` | Only in `explained`. The model's `summary`, `cause`, `steps` (zero to five) and `confidence` (`low`, `medium` or `high`), validated, cleaned and passed through the pattern redaction rules `R003`–`R014` as for the Event ([On the model's answer](rules.md#on-the-models-answer)), with only the namespace's and the object's names mapped back ([Names](#names)). When a text held one of the [withheld command shapes](rules.md#withheld-command-shapes), in this version or in the Event's, `steps[0]` is kausa's notice, the step that held it is gone, a `summary` or `cause` that held it is kausa's other fixed text, and `confidence` is `low`: the same fields, `type` and `schema` |
| `limit` | Only in `capped`: the value of `--notify-max-per-hour` |
| `remediation` | In `remediation`: `action`, the Remediation's `spec.action`, one of [the actions table](#the-actions-kausa-reports) other than `none`; `result`, always `proposed`, kausa's fixed word, since kurita only proposes; `time`, the Remediation's `spec.proposedAt`, RFC 3339 in UTC to the second. In `closed`: `recorded`, `yes` (a record was accepted for the Incident), `no` (none; kausa reads kurita's records), `not-read` (`--report-remediations` is off) or `source-missing` (kausa cannot read kurita's records now), and, only with `yes`, `action` (any of the table, `none` included), `result` (`proposed`) and `time` |
| `closed` | Only in `closed`: `how` (`stopped-observing` or `source-lost`), `basis` (`state`, `recent-state` or `event`), `last_seen` (the last tick that counted the signal), `at` (the closing tick) and `pods_now` (the owner's Pods kausa held in the namespace at the closing tick, 0 to 1,000,000; absent for `D012` and `D013`, whose owner owns no Pod) |
| `outcome` | Only in `outcome`: `action` (`rollout-undo`, `raise-memory-limit` or `set-image-pull-policy`), `result_of_record` (`proposed`), `time` (the Remediation's `spec.proposedAt`), `condition` (fixed by the action), `window_seconds` (1,200 to 21,600), `result` (one of the five above) and `ended_at` (the tick at which the condition held or the window ended) |

The times of `closed` and `outcome` are RFC 3339 in UTC to the second. Nothing else is in the body.

## The text of `slack` and `telegram`

Both formats send one plain-text rendering of the same fields, with no markup (`telegram` adds
invisible joiners to it, below). The `explained` example:

```text
kausa: crash loop (D001) in shop, Deployment web
Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.
Model's explanation, not verified:
The container exits right after it starts.
Likely cause: It is started with a flag it does not know.
Check:
1. Check the container's args in the Deployment.
Confidence: medium · fingerprint 5d0c2b7e9a1f4c38
```

The `detected` one:

```text
kausa: crash loop (D001) in shop, Deployment web
Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.
fingerprint 5d0c2b7e9a1f4c38
```

And the `capped` one, fixed but for the limit:

```text
kausa: not every incident is posted here (more than 30 in an hour, or more at once than kausa queues); kausa's log has every one
```

And the `remediation` one, a single line of the same fields as its `json` body but `result` and
`time`:

```text
kausa: kurita proposed raise-memory-limit for out of memory (D003) in shop, Deployment web
```

And the `closed` and `outcome` ones, one fixed line per combination of their fields (all 48 are
in `tests/golden/notification-end-lines.txt`, pinned by `the_end_lines_are_the_golden_file`); the
`event` basis says "a fresh Warning event" and never why it stopped, `D012` and `D013` carry no
count of Pods, and with `--report-remediations` off the `closed` line says nothing of kurita:

```text
kausa: stopped seeing out of memory (D003) in shop, Deployment web at 10:04:12 UTC (last seen 09:58:42; 3 Pods held). kurita proposed raise-memory-limit at 09:41:20.
```

```text
kausa: stopped seeing a fresh Warning event for volume claim cannot be provisioned (D012) in shop, Deployment web at 10:04:12 UTC (last seen 09:58:42). kurita proposed inspect at 09:41:20.
```

```text
kausa: kurita proposed raise-memory-limit at 09:41:20 UTC for out of memory (D003) in shop, Deployment web; at 09:55:40 kausa observed that the memory limit of the reported container changed in every non-terminal Pod.
```

- The `remediation` line needs no cut: its values are fixed words and the names of kausa's own
  Incident, bounded by their patterns. Its kind and name are replaced as in the first line of the
  others (below), and its `slack` and `telegram` bodies carry the same joiners and escapes. So do
  the `closed` and `outcome` lines, whose values are fixed words, times and the same names.
- The lines are joined with a newline, with none at the end. The `Facts:` line is the fact
  statement without its first sentence and without the container; it is left out when it would
  hold nothing. The `Check:` block is left out when the explanation has no steps.
- In the first line, each control character (a line break among them) and each line or paragraph
  separator (U+2028, U+2029) in the owner's kind and name becomes U+FFFD (REPLACEMENT
  CHARACTER), so that an owner cannot add lines to the text. The `json` body keeps the value.
- `Model's explanation, not verified:` is fixed, and marks where kausa's facts end and the
  model's text begins.
- When the first step is kausa's notice for a withheld answer ([Withheld command
  shapes](rules.md#withheld-command-shapes)), it is its own line right after the mark, and the
  `Check:` block numbers the other steps from 1 (it is left out when there are none); the last
  line reads `Confidence: low`:

  ```text
  kausa: job failed (D008) in shop, Job import
  Facts: reason BackoffLimitExceeded.
  Model's explanation, not verified:
  Withheld by kausa: a suggested command that deletes or forces broadly. Text in this workload's logs or events may have steered this answer; check them before acting on it.
  The import Job failed.
  Likely cause: The input archive is truncated.
  Check:
  1. Check the archive the Job reads.
  Confidence: low · fingerprint 5d0c2b7e9a1f4c38
  ```

  The separator in the last line is U+00B7 (middle dot).
- The text is then cut, with no marker, at a character boundary so that it holds at most 4,000
  UTF-16 code units (a character outside the Basic Multilingual Plane, such as most emoji, counts
  two).
- For `slack` only, U+2060 (WORD JOINER) follows every `@`, since a real post on 2026-10-30 showed
  that Slack turns a plain `@here` or `@channel` into a mention that notifies the channel, with
  `"parse": "none"` too; a second post, with the joiner, showed them as plain text. The
  joiners are added after the cut, and the cut counts them. Then `&`, `<` and `>` become `&amp;`,
  `&lt;` and `&gt;`, and nothing else is escaped. The Slack text is therefore at most 20,000
  units, and an entity is never cut in two.
- For `telegram` only, U+2060 (WORD JOINER, invisible, one UTF-16 unit) follows every `@` and
  every `/`, so that the text looks the same and Telegram should find no `@username` mention,
  `/command` or `/command@bot` in it (a hypothesis until the first post to a real chat: see [What
  Slack and Telegram do with it](#what-slack-and-telegram-do-with-it)). The joiners are added
  after the cut, and the cut counts them, so the Telegram text, joiners included, is at most
  4,000 units: with many `/` it is cut earlier than the Slack text. Taking the joiners out of
  either gives a prefix of the same text.

## The three bodies

| Format | Body |
|---|---|
| `json` | The [`json` body](#the-json-body) above |
| `slack` | `{"text": <the text with its joiners, escaped>, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false, "parse": "none"}` |
| `telegram` | `{"chat_id": <the chat>, "text": <the text with its joiners>, "link_preview_options": {"is_disabled": true}}`, with no `parse_mode`. `chat_id` is a JSON number for an integer chat id (`-1001234567890`) and a string for a channel's username (`"@kausa_alerts"`), from `--notify-telegram-chat-id` |

`mrkdwn: false` turns Slack's formatting off, `unfurl_links` and `unfurl_media` its previews, and
`"parse": "none"` its turning of a plain URL into a link (Slack does not say that incoming
webhooks honour `parse`; one that ignores it is no worse off). The unit tests
`the_slack_body_is_the_reference_text_with_formatting_links_and_previews_off` and
`the_telegram_body_is_plain_text_with_previews_off` compare both bodies of the `explained`
example, `the_capped_text_is_fixed_but_for_the_limit` those of the `capped` one, and
`the_remediation_text_is_the_adr_line` those of the `remediation` one.

The `telegram` body of the `explained` example, with the chat id `-1001234567890` (its text has
no `@` or `/`, so it carries no joiner):

```json
{
  "chat_id": -1001234567890,
  "text": "kausa: crash loop (D001) in shop, Deployment web\nFacts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.\nModel's explanation, not verified:\nThe container exits right after it starts.\nLikely cause: It is started with a flag it does not know.\nCheck:\n1. Check the container's args in the Deployment.\nConfidence: medium · fingerprint 5d0c2b7e9a1f4c38",
  "link_preview_options": {"is_disabled": true}
}
```

The `slack` body of the example is the same text under `text` (it has no `&`, `<` or `>`), with
`"mrkdwn": false`, `"unfurl_links": false`, `"unfurl_media": false` and `"parse": "none"`.

## The actions kausa reports

kausa's copy of the actions kurita may propose for each detection (`ALLOWED` in
`src/remediation.rs`), equal to the rules of kurita's Remediation schema. A Remediation whose action
is not in it is counted as `unknown-action`, and one whose action is not allowed for its Incident's
detection as `invalid`; neither is sent. `none` is allowed for every detection and never sent. A new
action, or an action for one more detection, is sent only after a kausa change adds it here and to
the table in the code. The unit test `the_reference_page_lists_the_allowed_table` checks that this
table is the code's, and `the_allowed_table_equals_kuritas_cel_rules` that the code's is kurita's.
An action allowed for no detection is shown with a dash (—): kausa reports it for none.

| Action | Allowed for |
|---|---|
| `none` | `D001`, `D002`, `D003`, `D004`, `D005`, `D006`, `D007`, `D008`, `D009`, `D010`, `D011`, `D012`, `D013`, `D014` |
| `needs-human` | `D001`, `D002`, `D003`, `D004`, `D005`, `D006`, `D007`, `D008`, `D009`, `D010`, `D011`, `D012`, `D013`, `D014` |
| `inspect` | `D001`, `D002`, `D003`, `D004`, `D005`, `D006`, `D007`, `D008`, `D010`, `D011`, `D012`, `D013` |
| `rollout-undo` | `D001`, `D002`, `D003`, `D004`, `D005`, `D014` |
| `delete-evicted-pods` | — |
| `raise-memory-limit` | `D003` |
| `set-image-pull-policy` | `D002` |

## Names

A notification holds no real name but the namespace's and the top-level owner's. The `facts` and
the `Facts:` line are the fact statement without its container: the container's name is in the
`Detected` Event and in kausa's log, not in a notification.

The Event and kausa's log map every placeholder of the explanation back to the real name. A
notification maps back only two, through `Redactor::restore_only`:

| Name | In a notification |
|---|---|
| The incident's namespace (`namespace-1`) | The real name |
| The top-level owner (`deployment-1`, `job-1`, …; `pod-1` when the owner is a bare Pod) | The real name |
| Pods, containers, nodes, service accounts (`pod-1`, `container-1`, `node-1`, `serviceaccount-1`) | Stay placeholders |
| Images from private registries (`registry-1/image-1:tag`) | Stay placeholders |
| Images from public registries and Docker Hub | As the model wrote them: they were never placeholders |
| Values that redaction removed (`<redacted:ip>`, …), from the context or from the model's answer | Stay redacted |
| Hosts `R013` replaced (`host-1`), in the context or in the answer | Stay placeholders: never mapped back |

A placeholder the model capitalized (`Deployment-1`) is matched as `restore` matches it. A
container that has the owner's name is the same placeholder and so shows the owner's real name.
Node names and private registry hosts often are internal hostnames: whoever needs the Pod or the
node finds them in the Event or in kausa's log.

## What a notification never contains

- Log lines, event messages, Pod status messages or the incident's `sample.message`, as a field.
- The request to the model or any part of its context, and the pseudonym mapping.
- Real names other than the namespace's and the top-level owner's: no container, Pod, node or
  image name in `facts` or in the `Facts:` line.
- In `facts`, any text but a reason of kausa's own list ([Fact
  statements](rules.md#fact-statements)): a reason outside it is `null`.
- Labels, annotations, UIDs, redaction counts, token counts, the prompt version, the model's
  name, the endpoint, the API key and kausa's configuration.
- The webhook's URL or token, which kausa also never logs.
- Of a Remediation, anything but its action and its `proposedAt`: not its name or namespace (the
  body's come from kausa's Incident), its `reason`, its parameters, its `preconditions`, its
  `decider`, or any name in it. Nothing read back from an Incident.
- In a `closed` or `outcome` message, any container name, revision, memory limit or pull policy:
  the checks compare them in kausa's memory and send only the result.

"Never logs" means that no field holds a log line. The explanation is the model's text, which can
repeat the redacted context the model was given (log and event text, probe paths, label keys), up
to the explanation's caps (2,400 characters in all), whether the model is verbose or injected text
asks it to. kausa cannot tell a quote from a summary. Since v0.5.0 the answer passes the pattern
redaction rules before any of it is written, so a value they recognize (an address, a token, a
URL's query, a host outside the allowlist) is redacted even when the model writes it out of the
context or invents it; text they do not recognize, such as a command, is posted as written. The kind test checks that no body carries a log line of the requests, but
its fake model never echoes its input, so it cannot catch a model that does.

## Compatibility

- Within `v2`, fields and values of `type` are only added; a field is never removed, renamed or
  given another type or meaning.
- Receivers must ignore the fields they do not know, and a message whose `type` they do not know.
- Anything else is `v3`, a new `schema` string, announced in the [Changelog](../../CHANGELOG.md);
  a release sends one version.
- `remediation` is a value of `type` added within `v2`: a receiver that does not know it ignores
  the message. kausa sends it only with `--report-remediations`.
- `closed` and `outcome` are values of `type` added within `v2` the same way. kausa sends them only
  with `--report-end`, and `outcome` only with `--report-remediations` as well.
- **From `v1`:** `type` is `detected`, `explained` or `capped` instead of always `explained`;
  `facts` is new in `detected` and `explained`; `explanation` is only in `explained`; `capped`
  carries `limit` and none of the incident's fields. A receiver of `v1` that reads `explanation`
  without checking `type` must check it first. The `slack` and `telegram` texts gain the `Facts:`
  line and the mark. `D013`'s name, in `detection.name` and the texts' first line, is now
  `autoscaler cannot read metrics or target scale` (it was `autoscaler cannot get metrics`). kausa
  sends `v1` up to v0.6.3 and `v2` from the next release on; no release sends both.
- To drop duplicates (a send that timed out after the receiver took it, then the retry, or a
  later occurrence of the same incident), key on `fingerprint` and `first_seen`; for a
  `remediation` message, which kausa sends at most once per Incident, on `type` and `fingerprint`;
  for a `closed` or `outcome` message, also sent at most once per Incident, on `type`,
  `fingerprint` and `first_seen`.

## The fingerprint

The fingerprint is FNV-1a, a non-cryptographic 64-bit hash of the rule, the namespace, the
owner's kind and name and a normalized message (or the image, for `D002`, and the container's
name, for `D001` and `D003`, and `revision <n>`, for `D014`), computed before
redaction ([Detection and redaction rules](rules.md)). It was already in the names of kausa's
Events and Explanations; notifications take it out of the cluster. It hides nothing: whoever can
guess the inputs can compute it and confirm a guess. It is an identifier for joining a
notification with the Event and the log, not a secret.

## What Slack and Telegram do with it

ADR 0015 listed what the formats rely on as hypotheses, and they were checked against the official
documentation on 2026-10-28 ([Slack and Telegram for
notifications](../research/2026-10-28-slack-and-telegram-for-notifications.md), which also has the
quotes and the commits of the code that was read). Documentation, not a test: nothing was posted
to Slack or Telegram. Three results changed the design, in the `Update 2026-10-29` of ADR 0015:
the Telegram joiners, the 3-second interval for `telegram`, and `"parse": "none"` for `slack`.

| Hypothesis | Result on 2026-10-28 | Source |
|---|---|---|
| Incoming webhooks honour `mrkdwn: false` | Verified by Slack's general rule for messages; not stated for webhooks by name | [Formatting message text](https://docs.slack.dev/messaging/formatting-message-text/), [Sending messages using incoming webhooks](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/) |
| Incoming webhooks honour `unfurl_links` and `unfurl_media` | Verified, for webhooks by name | [Unfurling links in messages](https://docs.slack.dev/messaging/unfurling-links-in-messages/) |
| Slack escapes `&`, `<` and `>`, and only those | Verified | [Formatting message text](https://docs.slack.dev/messaging/formatting-message-text/) |
| Slack truncates a text at 40,000 characters | Verified | [chat.postMessage](https://docs.slack.dev/reference/methods/chat.postMessage/) |
| Plain `@here`, `@channel` or `@everyone` acts in Slack | Refuted for kausa's body by the documentation: only with `link_names`, which kausa does not send. A real post on 2026-10-30 showed the opposite: a plain `@here` and `@channel` notified the channel. kausa puts a word joiner after every `@` of the Slack text since then | [Formatting message text](https://docs.slack.dev/messaging/formatting-message-text/), [chat.postMessage](https://docs.slack.dev/reference/methods/chat.postMessage/) |
| A plain URL is a clickable link in Slack | Verified: escaping does not stop it, `"parse": "none"` does. kausa sends `"parse": "none"` since 2026-10-29; that incoming webhooks honour it is not stated by name, but a real post on 2026-10-30 showed the URL as plain text | [Formatting message text](https://docs.slack.dev/messaging/formatting-message-text/), [chat.postMessage](https://docs.slack.dev/reference/methods/chat.postMessage/) |
| Slack allows about one message per second | Verified for incoming webhooks; above it, `429` | [Rate limits](https://docs.slack.dev/apis/web-api/rate-limits/) |
| Telegram's field names (`chat_id` as an integer or a string, `text`, `link_preview_options.is_disabled`; `parse_mode` optional) | Verified (`link_preview_options` since Bot API 7.0) | [Bot API](https://core.telegram.org/bots/api), [Bot API changelog](https://core.telegram.org/bots/api-changelog) |
| Telegram's limit is 4,096 characters, and its unit | The limit is verified; the unit is not documented. The Bot API server's code counts code points, and 4,000 UTF-16 units are at most 4,000 code points, so the cut holds either way | [Bot API](https://core.telegram.org/bots/api), [tdlib/td](https://github.com/tdlib/td) |
| A channel's username is 5 to 32 characters | Verified (`A-z`, `0-9` and `_`). kausa also requires a letter first, which the documentation does not say; an integer chat id always works | [account.checkUsername](https://core.telegram.org/method/account.checkUsername) |
| Telegram's HTTP status follows `error_code` | Verified for the open-source Bot API server; that the hosted `api.telegram.org` behaves the same stays a hypothesis | [tdlib/telegram-bot-api](https://github.com/tdlib/telegram-bot-api), [Bot API](https://core.telegram.org/bots/api) |
| Telegram turns @mentions, URLs, hashtags and bot commands in plain text into entities, and a mention notifies the member | Verified: plain text can mention a member of a Telegram group, who is notified even with the group muted, and `sendMessage` has no parameter that turns detection off. kausa therefore puts a word joiner after every `@` and `/` of the Telegram text since 2026-10-29; that this stops the detection is a hypothesis until a real post | [Bot API](https://core.telegram.org/bots/api), [Telegram FAQ](https://telegram.org/faq) |
| Telegram allows about one message per second | Partly refuted: one per second in a chat, but at most 20 messages a minute in a group; above it, `429`. kausa starts `telegram` sends at least 3 seconds apart since 2026-10-29 | [Bots FAQ](https://core.telegram.org/bots/faq) |
| Telegram bot chats are not end-to-end encrypted | Partly verified: cloud chats use server-client encryption; that bots cannot take part in secret chats is not stated | [Telegram FAQ](https://telegram.org/faq) |

What follows for a reader: in Slack, a real post on 2026-10-30 showed a URL as plain text, and the
escaped `<!everyone>` and `<!channel>` as `!everyone` and `!channel`, but a plain `@here` and
`@channel` notified the channel. kausa now puts a word joiner after every `@`, and a second real
post the same day showed `@here`, `@channel` and `@everyone` as plain text ([Security
policy](../../SECURITY.md), "What kausa cannot promise"). In Telegram, a real post on
2026-10-29 showed it: with the joiners, Telegram found no mention and no bot command in the text,
only the URL, which stays a link (without the joiners it found all three).
