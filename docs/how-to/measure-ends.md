# Measure the end report

Run `tests/bench/measure-ends.sh`, which measures in kind the "Conditions of acceptance" of [0029.
Report when kausa stopped seeing an incident's failure, and whether the change of a proposed action
was observed, never that the incident was resolved, off by
default](../adr/0029-incident-end-report.md), and read each mode's output against the bar it
answers.

Status as of 2026-12-11: every mode has run in kind, with the results in [The end report in
kind](../research/2026-12-10-incident-end-report-in-kind.md); none has run on the Raspberry Pis.
No run filled bar 3's fact queue, which holds as computed by its unit test.
The summaries have tests on synthetic run directories, with no cluster:
`python3 -I -m unittest discover -s tests/bench -p 'test_*.py'`.

## What every mode shares

The script follows [Measure the Incident resource and the remediation
report](measure-incidents.md) ("What every script shares"), with these differences:

- **The prefix is `bench0029`.** kausa is the release `kausa` in `bench0029-kausa`, with
  `rbac.scope=cluster` unless a mode says otherwise. The run's directory is
  `tests/bench/runs/<date>-0029-ends-<mode>-<commit>-<server version>-<time>/`. A run that
  exits with an error after installing kausa, before its mode saves kausa's log, leaves that log
  in `kausa-at-exit.log` there, read before the uninstall.
- **Kind only.** Every mode reads the kind node through Docker (kausa's memory, its process, the
  audit log), so `--not-kind` is not taken.
- **The end report is on.** Every mode but `bar5-held` installs kausa with
  `incidents.enabled`, `incidents.reportRemediations`, `incidents.reportEnd` and
  `incidents.outcomeWindowMinutes` at `--window`, and a webhook: the fake endpoint of
  `tests/e2e/lib.sh` on the host, in the `json` format, with `notifications.maxPerHour=3600`
  unless a mode says otherwise. Its URL and fake token go from a temporary directory into the
  Secret `kausa-notify`; neither is printed.
- **Remediations are written by the admin of the context**, the test principal of 0028's scripts,
  against kurita's CustomResourceDefinition from `tests/e2e/fixtures/kurita-remediation-crd.yaml`:
  one per Incident, named `kurita.<suffix of the Incident's name>`, `mode: proposed`,
  `decider: table`, built by `tests/bench/ends_summary.py remediations` from the Incidents.
- **Cluster-scoped objects** a mode creates when absent, and deletes on exit only then: kurita's
  and kausa's CustomResourceDefinitions, and `bar8`'s RuntimeClass `bench0029-no-handler`.
- **Finalizers.** `bar12` gives a Pod the finalizer `bench.example.com/hold`, and
  `bar5-peak` pads ReplicaSets with finalizers. On exit, before the namespaces are deleted, the
  script scales the Deployments of every `bench0029-*` namespace that holds one to 0 and removes
  the finalizers.
- **The output.** Every mode ends with `tests/bench/ends_summary.py`, which prints one
  `PASS:` or `FAIL:` line per clause of the bar, worded as the bar is, and `RECORD:` lines for the
  figures the bar asks to record; `summary.txt` keeps them, and the script's status is 1 when a
  clause failed. A clause the run cannot resolve, such as a bound below the readings' noise,
  prints `NOT SHOWN:` with the reason, and neither passes nor fails. Hooks are saved without
  their `authorization` header.

Options: `--image` (kausa's image, every mode but `bar5-held`), `--tools-image` (an image with
`sh`, `sleep`, `tail` and `dd`, required by `bar7`, `bar8`, `bar9`, `bar10` and `bar12`; both
loaded into the cluster), `--binary` (`bar5-held`, default `target/release/kausa`), `--pods`
(10000), `--checks` (`bar4` and `bar5`, 500, at most 500), `--window` (20, from 20 to 360
minutes), `--holds` (`"2 3 4 6"`) and `--peak-bytes` (1500000). A repeated mode, an unknown
argument or a value out of range exits 2 before anything is created.

## Prepare a kind cluster

As in [Measure the Incident resource and the remediation report](measure-incidents.md)
("Prepare a kind cluster"); `measure-ends.sh kind-config` prints the same configuration, whose
audit log `bar5` reads. Load the tools image too:

```sh
kind load docker-image "$TOOLS_IMAGE" --name bench
export KAUSA_BENCH_CONTEXT=kind-bench
```

`TOOLS_IMAGE` is any image you trust with `sh`, `sleep`, `tail` and `dd` (a busybox image, for
one), pinned by digest; the script pulls nothing. `bar5-held`, `bar5-peak` and `bar7`'s `D008`
Job name `registry.k8s.io/pause:3.10` for Pods that no node is ever chosen for, so it is never
pulled.

## Bar 1: every switch off

```sh
tests/bench/measure-ends.sh bar1 --image kausa:bench --previous-image kausa:previous \
  --count-image kausa:count --count-chart <that release's charts/kausa>
```

One scenario, run three times: Deployments `alone` and `shared` in `bench0029-n`, whose Pods ask
for a node label no node has (`D005`), and a Pod `stray` in `bench0029-m` whose controller
reference names `shared`'s UID, kept by a finalizer as in `bar12`; one `rollout-undo` Remediation
about `alone`; two minutes after the second `incident` line, kausa's log, the Events in both
namespaces, the messages and `/metrics` are saved, and the scenario goes. The two lines are
about `alone` and `shared` in `bench0029-n`: kausa groups `stray` by `shared`'s UID, and no
release writes an incident of its own about it in `bench0029-m`. The first run is
`--previous-image`, the second `--image`, both with this chart, `incidents.enabled`,
`incidents.reportRemediations` and a JSON webhook on and `incidents.reportEnd` off (the chart's
render with 0029's switches off is the previous release's). The fake endpoint answers its first
hook 503; the script takes it before the first run, so that both see only 200. The third run is
`--count-image` with `--count-chart` and its defaults: a release without the correction of
`Pods now`, whose `incident` line carries `pods_total`.

The summary compares four things, each as raw text after this normalisation and no other: RFC
3339 times become `<TIME>`, UIDs `<UID>`, a scenario Pod's random suffix `<POD>` (its
ReplicaSet's hash is the template's, the same in both runs), kausa's own Pod name `kausa-<POD>`,
an Event's `resourceVersion` `<RV>` (the API server's counter); and, as the ADR's exception, in
every line that names `shared`, `Pods now: N`, `pods_total`, `podsNow` and `pods_now` become
`<COUNT>`, and the statement's hash in a `Detected` Event's name `<STATEMENT>` (it hashes the
statement, which holds `Pods now`). The four: kausa's log, every line, JSON or not, as written;
the Events kausa wrote, whole (`metadata.name`, `related` and `series` included), in kubectl's
order and key order; the webhook's messages, their status, path and raw body; and `/metrics`,
every line in the order served, values included, scraped after the two minutes in which the
scenario settles, with only the values of the `_timestamp_seconds` gauges as `<TIME>` and those
of `kausa_records` as `<HELD>`. That gauge samples what the last tick held across the whole
cluster (`kausa_records{kind="events"}` counts every fresh Warning of any namespace), so its
values hang on when the scrape falls; the summary prints them per run,
with the number of Warnings of any namespace, not kausa's, last seen at most 10 minutes before
the last tick, from `events-<run>-all.json`, which stays in the run directory. Log lines
and messages are compared per source (the object a line is about, or kausa itself for its own
lines and for lines that are not JSON), in the order written within each source: lines about
different objects are written concurrently, and their order across sources is timing. A
difference prints the first differing line of each side and the two lengths. The count clause
holds when the release without the correction counted the stray Pod for `bench0029-n`'s `shared`
and this release does not: before is after plus one. The idle memory, the `kubectl auth can-i`
matrix, the 10,000 Pods and the Raspberry Pis print NOT SHOWN: this run does not resolve them.
About 20 minutes.

Bar 1's other halves are elsewhere: idle memory from `measure-start.sh --configs`'s `-defaults`
line against the previous release's binary on the same cluster (`bar1` records three readings
per run, too), and the `kubectl auth can-i` matrix from the kind end-to-end test, in CI.

## Bars 2 and 11

The script has no mode for these; each is covered elsewhere:

- **Bar 2, the switches on:** `tests/e2e/run.sh`, after its rows with `incidents.enabled` and
  `incidents.reportRemediations` on, upgrades with `incidents.reportEnd` on too, checks that kausa
  runs with `--report-end` and `--outcome-window-minutes 60`, and runs the same rows again: the
  roles and the `can-i` matrix stay the remediation report's. Then it turns `reportEnd` off.
- **Bar 11, the vocabulary test:** `cargo test --locked --all-features`, in CI.

## Bar 3: a full fact queue with the switches on

```sh
tests/bench/measure-ends.sh bar3 --image kausa:bench
```

It runs [`measure-incidents.sh bar4`](measure-incidents.md) (about 10,000 parked Pods, then
1,024 failing Deployments) with `--longest`, `--notify` (the chart refuses the remediation report
without notifications) and `--set incidents.reportRemediations=true --set
incidents.reportEnd=true`, in that script's own run directory, which `incidents-run.txt` names;
its output is in `incidents-bar4.txt`, and a failure of that script fails this one, after the
summary. The summary reads that directory: the clause holds when
the derived queue reached its 1,024 entries at the longest names and the memory added, the
`after` high-water mark less the `before` RSS, stayed within 2,048 KiB. That figure is an upper
bound that also holds the burst's watches, Events and Incidents, so a figure above the bar is
`NOT SHOWN`, not `FAIL`; so is a queue that never filled, as in 0028's run, where the queue
peaked at 12, since the upstream paces the failures it reports. The unit test in `src/report.rs`
pins the queue's bytes. 30 to 60 minutes.

## Bar 4: the table at 500 entries with pending checks

```sh
tests/bench/measure-ends.sh bar4 --image kausa:bench
```

It creates 32 namespaces of the longest names, the most kausa accepts (`MAX_NAMESPACES` in
`src/main.rs`), with up to 16 failing Deployments each (`--checks` divided by 32, rounded up),
installs kausa with the end report off and `rbac.scope=namespaced` listing them, then, twice,
first with `incidents.reportEnd=false`, then after `helm upgrade` with it on, which restarts
kausa: one minute idle, three readings of the memory 10 seconds apart, the
Deployments, their Incidents, one `rollout-undo` Remediation each, one minute, three readings
again; then the Deployments, Remediations and Incidents go and the namespaces stay. Each phase's
table is the median of the full readings less the median of the idle ones, `±` twice the largest
spread of three readings, since each median is off by at most that spread. The names are the
longest that still yield Pods: namespaces of 63 bytes and Deployments of 242, since a
ReplicaSet's name adds a dash and a hash of up to 10 characters and must stay within 253 (a
reading of the Deployment controller; a run that reports every Remediation shows that 242
works). The Incidents' apiVersion and kind stay `apps/v1` and `Deployment`, so this is not the
absolute worst case of 253 and 63 bytes in every field: the unit test
`a_full_table_of_the_longest_entries_is_within_bar_3` in `src/incident_resource/table.rs`
pins that one.

The preconditions: `--checks` Remediations taken (`kausa_remediation_notifications_total` of every
outcome; kausa accepts a Remediation, its check pending, before it queues the message, and the 500
created at once against the queue of 16 drop most of their messages, as the queue is meant to: the
summary records each outcome), none ignored but as a duplicate, no `incident outcome` line (each
check still pending), 32 listed namespaces and `--checks` 500, the bar's entries; otherwise both
clauses are `NOT SHOWN`. The table clause holds when the `on` phase's table and its margin are
within 512 KiB; above, it is `NOT SHOWN`, since the figure holds the Pods, Deployments, Events and
messages too. The share, `on` less `off`, a difference of two such differences, holds within 64 KiB
less four times the spread, fails beyond 64 KiB plus four times the spread, and is `NOT SHOWN`
between: an RSS spread of about 100 KiB, as 0028's runs saw, leaves it `NOT SHOWN`. A share below
zero by more than four times the spread is `NOT SHOWN` too: the allocator's state, which RSS cannot
attribute. The unit tests in `src/incident_resource/table.rs` and `src/outcome.rs` pin the bytes.
About 1.5 hours.

## Bar 5: the tick

```sh
tests/bench/measure-ends.sh bar5 --image kausa:bench
```

About 10,000 parked Pods and 500 failing Deployments (`thousands-of-pods.py --parked` and
`--failing`), 500 `D005` Incidents, then 500 `rollout-undo` Remediations created right after a
tick starts (`kausa_tick_last_start_timestamp_seconds` changes) by 20 kubectl processes at once,
so that one tick accepts them, which the summary checks. Twenty seconds later, right after the
audit log shows one of kausa's `get`s of a ReplicaSet, kausa's process is stopped for 15 seconds
on the kind node (`SIGSTOP`, then `SIGCONT`): the run loop held, with the read slot's next `get`
at least 312.5 ms away, so that no `get` is sent before the hold and received after it. It waits
for the 500 outcomes, at most `W` minutes and 10 more. One to two hours.

It scrapes kausa's metrics once a second into `metrics-1hz.txt` and reads the `get`s of
`replicasets` by kausa's ServiceAccount from the audit log, from the acceptance on, into
`audit.jsonl`, and the creates of the Remediations into `creates.jsonl`; the cluster needs the
audit policy of the current `measure-ends.sh kind-config`, which logs those creates.

First, the bar's precondition, that one tick accepted the 500 checks. kubectl creates a List's
items one request at a time (500 took 7.7 seconds in one run), and kausa starts a check when it
takes the Remediation from its watch, between ticks, so the creates can spread over several.
kausa logs no acceptance, and the read slot paces the checks' reads, so the first `get` of each
ReplicaSet spreads over many ticks by design (about 173 seconds at 500). The summary reads the
acceptance from the audit log: one tick accepted the checks when

- every create completed (the audit event's `stageTimestamp`, kept in `creates.jsonl`) before
  kausa's first `get` of a ReplicaSet;
- that `get` came between the first tick start after the last create, from the gauge, and the
  next;
- at least 500 ReplicaSets were got;
- and their first `get`s followed one another with no pause longer than 5 seconds, but across a
  hold of the run loop.

A Remediation the watch delivers after that tick started would be accepted a tick later, which
the audit log cannot show: a hypothesis, which would not lower the peak the bar measures.
Otherwise, or without the 500 creates or their completion times in the audit log, the
precondition is not met: it prints `UNMET` with the reasons, every clause below that holds
prints `UNMET` instead of `PASS`, and the summary exits 1. The clauses:

- every `kausa_tick_last_duration_seconds` under 1 second;
- no two scrapes more than 5 seconds apart;
- every difference of two successive `kausa_tick_last_start_timestamp_seconds` within 5 seconds
  ± 250 ms, the stop excepted;
- the `get`s in that hour within the slot's bound, and at most 16 received in any 5 seconds, also
  in the 60 seconds after the loop was held; with no `get` in those 60 seconds, that part prints
  `UNMET` and the summary exits 1.

The spacing of 312.5 ms is bounded by kausa's clock (ADR 0029's bar 5): kausa takes a read's start
when it schedules it and the request leaves on its first poll, so the API server's receipts can
come closer after a hold or an idle spell. The paused-time test
`the_read_slot_starts_its_gets_at_least_312_5_ms_apart_also_after_the_loop_was_held` in
`src/run.rs` shows the bar; the summary records the receipts' gaps under 312.5 ms, how many, the
smallest and, for each short of it by more than 2 ms, the gap before it.

The start gauge is wall-clock time, the usual unit of a timestamp gauge, and the 5-second clause
is a difference of two of them: a step of the node's clock during a run (an NTP correction, a
suspended laptop) moves a difference by the step, so it invalidates that clause for the run,
whatever it printed. The same holds for `bar5-held`, whose kausa reads the host's clock. A
standby shows no tick gauge: kausa clears both at a step-down, until its next term's first tick.

Recorded: r, the `get`s started per tick, memory `before` and after the acceptance, and the first
`get` of `replicasets` in the audit log after the last create, from that create and from the tick
start before it. In the runs at `530bd3f` it came 4.183 and 4.125 seconds after the last create, 18
and 21 ms after a tick start, as the read slot's first: the wait for the next tick, not the watch's
delivery. kausa exposes no figure of the read slot's size: the summary records the RSS difference
across the acceptance, which includes the table's 500 entries. The audit log cannot tell the read
slot's `get`s from the owner lookups': both are the same metadata `get` of the same ReplicaSet by
the same client, and the audit policy logs no header. Counting from the acceptance on leaves the
detection's out; any later owner lookup stays in. The clauses stay sound for the read slot: its
`get`s are a subset of those counted, and a subset has no more in the hour, no more in any 5 seconds
and no smaller spacing, so a PASS holds for it. A FAIL may come from an owner lookup; look up the
names involved in `audit.jsonl` before taking it as the read slot's. r is an upper bound for the
same reason.

It also reads, once a second on the kind node, the `cpu.stat` of kausa's container's cgroup
(cgroup v2) into `cpu-stat-1hz.txt`, and records the periods and the throttling over the run and
around the five longest ticks: whether a long tick is the chart's CPU limit throttling kausa or
its own work. `--cpu-limit 1` runs the same with that limit instead of the chart's, to tell the
two apart; such a run is a diagnostic, marked so in `run.txt` and its output, not the bar's
result.

```sh
cargo build --locked --release
tests/bench/measure-ends.sh bar5-held
```

`bar5-held` runs kausa on the host (`--binary`), behind `tests/bench/held_proxy.py`, which
forwards everything to a `kubectl proxy` of the context and holds only
`GET /apis/apps/v1/namespaces/<namespace>/replicasets/<name>`, each answer `--holds` seconds, and only
once the script has written the acceptance's time, just before it creates the Remediations: the
owner lookups of the detection, which read the same ReplicaSets, are answered at once. An owner
lookup after that time would be held too; in these runs kausa makes none, since no Pod is
created then and the forced reads refill the cache entries whose 600 seconds would run out. All
three listen on `127.0.0.1`; kausa's kubeconfig in the temporary directory has no credential.
For each hold, in its own namespace: 32 Deployments of four revisions each (128 ReplicaSets with
one Pending Pod each, on a node no Pod gets), 32 Incidents, 32 `rollout-undo` Remediations. Each
Deployment is paused, of four replicas, and adopts four ReplicaSets the script creates first,
revisions 1 to 4 of one replica each, so that no controller deletes a Pod: a rollout of four
revisions deletes the old revisions' Pods, and PodGC sets a deleted Pod that was never scheduled
`Failed` within a minute, which kausa's check leaves out with its ReplicaSet. It reports
counts and spacing only: the tick clauses as above, and, with answers held under 5 seconds, the
`get`s per name from the acceptance on (those before it are the detection's), none sent twice,
and every baseline completed. Past 5 seconds, bar 5 states only the tick clauses: kausa gives up
on a `get` after 5 seconds, so each check ends `not-checkable` at the next tick, which the
summary records. Each check's window runs from its own baseline, so the last outcomes come
about `W` minutes and the reads' time after the acceptance, and the script waits for them that
long and 2 minutes more. About 30 minutes per hold.

Then one more run, `deadline-4`: 64 Deployments, answers held 4 seconds, so that the 256 forced
reads, one at a time, take about 1,024 seconds, and the last checks' baselines are not taken 900
seconds after their acceptance. The clause: each check with a name not answered 900 seconds
after the first forced read ends `not-checkable` between 900 seconds after the acceptance's
time and 900 seconds and one tick after the first forced read, and no check whose names were all
answered a tick and a second before 900 seconds after the acceptance's time ends by then. 0029
gives no tolerance for "then": the summary takes one tick,
5 seconds, and 1 second more for `ended_at`, which is written to the second. That the order of
the reads leaves some baselines untaken at 900 seconds held in kind on 2026-12-10, 8 of 64; with
none the clause fails. About 40 minutes.

```sh
tests/bench/measure-ends.sh bar5-peak --image kausa:bench
```

`bar5-peak` pads the ReplicaSets of three Deployments with finalizers to about `--peak-bytes` of
metadata each before kausa reads them (`rs-sizes.txt`; a refused patch is recorded), then lets
their Pods fail and accepts a `rollout-undo` check on each, so that the read slot, the fact slot
and `on_pod` read them close together. The clause: `VmHWM` under the chart's
`resources.limits.memory`. That the three reads overlap is a hypothesis; the summary records the
memory, not the overlap.

## Bar 6: 500 Incidents closing within one minute

```sh
tests/bench/measure-ends.sh bar6 --image kausa:bench
```

Twice, first with `incidents.reportEnd=false`, then after `helm upgrade` with it on: 500 failing
Deployments, created 5 every 20 seconds, their Incidents, then, in the four namespaces at once, the
Deployments scaled to 0, their ReplicaSets scaled to 0 and the Pods deleted in one
`deletecollection` per namespace (`kubectl delete --raw /api/v1/namespaces/<ns>/pods`), a wait of up
to 300 seconds for none to be left, and 335 seconds and the drain. The ReplicaSets are scaled after
their Deployments, so that none recreates a Pod after the deletion; the cluster's flags are left as
they are. kausa sends one message a second from a queue of 16 (`src/notify.rs`), and one retry of a
transient failure holds that queue for 30 seconds, so the onsets come at a quarter of that rate: the
precondition is that no `detected` message is dropped by the queue in either phase
(`kausa_notifications_total` with `outcome="dropped"`), otherwise the clauses are `UNMET`. The
Deployments' progress deadline is 7200 seconds (`--deadline` of `thousands-of-pods.py`): with the
default 600, those created more than ten minutes before the scaling are also `D014`s that their
`D005` handles, whose closings are counted `no-incident`, so a second precondition is that no
closing is counted `no-incident`. The third is the minute's premise: the signals' ends, the
`last_seen` of each `incident closed` line, within 55 seconds of one another. An Incident closes at
the first tick more than 330 seconds (`STATE_GRACE`) after its `last_seen`, which is the time of the
last tick that counted its signal: with ticks 5 seconds apart, 330 seconds later when the ticks' few
milliseconds of jitter put that tick past 330, 335 when they leave it short. So the closings spread
over the signals' spread within one tick either way, at most 60 seconds with the signals within 55;
at `7d87cbd` the signals spread over 50 seconds and the closings over 45. Wider, or with a closed
line with no `last_seen`, the bar is `UNMET`: the scenario's failure, not kausa's. Left to the
cluster's own deletion of the Pods, the signals ended over 95 seconds scaled one namespace after
another (`996d700`) and over 85 scaled at once (`19b0261`), so the premise was unmet; with the
deletion above, at `7d87cbd`, over 50 seconds, and the bar held. The clauses: no watch error or
restart, and no more relists with `reportEnd` on than off; in each phase, a relist counts as a 410's
only when that phase's log (`kausa-off.log`, `kausa.log`) has no `pod watch error`, `event watch
error` or `deployment watch error` line: kausa logs every watch error but a 410, and that only a 410
or a failed list makes kube-runtime 4.2.1's watcher list again is a reading of its source, a
hypothesis; with the signals within 55 seconds, the last `incident closed` line of the phase with
`reportEnd` on at most 60 seconds after its first, or `FAIL`; the `closed` messages received plus
those counted `failed`, `capped` or `dropped` plus the closings counted `no-incident` equal 500;
nothing counted lost; no Incident in two `closed` messages; the `detected` messages sent equal in
both phases. About 2 hours.

## Bar 7: one scenario per acting row

```sh
tests/bench/measure-ends.sh bar7 --image kausa:bench --tools-image "$TOOLS_IMAGE"
```

In `bench0029-acts`: `D001` (two revisions, the second exiting) undone by hand, left alone, and
undone 10 seconds before its Remediation; `D003` (`tail /dev/zero` under a 16 MiB limit) raised by
a rollout and by an in-place resize of the Pod; `D002` (an image that is not there with
`imagePullPolicy: Never`) changed to `IfNotPresent`; `D014` (a rollout whose new Pods wait on a
scheduling gate past a 20-second progress deadline) undone; an owner scaled to 0; `D009` (an
`emptyDir` past its size limit) scaled to 0; `D008` (a Job past its deadline); `D011` (a
`priorityClassName` that does not exist) scaled to 0. `acts.txt` holds each act's time and its
rollout's seconds. The clauses are bar 7's, one per row. Each fixture gave its detection in kind
on 2026-12-09, the resize included, on Kubernetes 1.36.4: the `resize` subresource needs 1.33 or
later. About 45 minutes.

## Bar 8: a revoked Pods permission

```sh
tests/bench/measure-ends.sh bar8 --image kausa:bench --tools-image "$TOOLS_IMAGE"
```

kausa with `rbac.scope=namespaced` over `bench0029-revoked` and `bench0029-kept`; in the first,
open `D001` (with a pending check), `D005`, `D006` (a readiness probe that fails), `D007` (a
Secret that does not exist) and `D010` (a RuntimeClass whose handler does not exist). Then the
script removes `pods` from the Role `kausa` there. The clauses: the state incidents, and `D006`,
`D007` and `D010`, close with `source-lost`, and the pending check ends `source-lost`. About 20
minutes.

## Bar 9: killing the leader

```sh
tests/bench/measure-ends.sh bar9 --image kausa:bench --tools-image "$TOOLS_IMAGE"
```

Two replicas; an open `D001` with a pending check; the leader's process killed on the node. The
new term's leader is the standby or the killed Pod's restarted container, which takes back at
once the Lease that still names its Pod; it creates its own Incident; the
Deployment is then undone by hand. The clauses: no
`closed` and no `outcome` for the first Incident, and one `closed` for the new one at the first
tick more than 330 seconds after its last signal: the gap over 330 seconds and the tick before it
at most 330 seconds plus 250 ms. The summary takes both ends from kausa's log stamps, to the
nanosecond: the close's line, and the line that logged the Incident plus 5 seconds for each tick
between it and the last signal. The tick before the close is nominal, the gap less 5 seconds:
kausa logs nothing at a tick without news, so no line stamps it. The close's own fields, floored
to the second, can read 330 or 336 for a close on time, so they are only recorded.

The first clause needs the killed leader's log and evidence of what the kill interrupted. A failed
`logs --previous` is recorded in `killed-log-failed.txt`, and without the killed log the clause
prints `NOT SHOWN`. kausa logs no acceptance and has no gauge of pending checks, but a remediation
notification is queued only for a Remediation kausa accepted, and no outcome observed means its
check is pending: after the Remediation the script scrapes the leader's metrics every 2 seconds,
keeping the last scrape in `metrics-before-kill.txt`, and kills the leader only once they show a
remediation notification sent and no outcome. That is the scenario's premise: without it within 120
seconds the script kills nothing and writes `not-killed.txt`, and without it in the metrics (no
metrics, no notification sent, or an outcome) the bar is `UNMET` and the run fails. A message names
no Incident: the summary tells them apart by `first_seen`. About 20 minutes.

## Bar 10: 31 acting Remediations within an hour

```sh
tests/bench/measure-ends.sh bar10 --image kausa:bench --tools-image "$TOOLS_IMAGE"
```

`notifications.maxPerHour=30`; 31 `D001` Deployments `cap-00` to `cap-30`, their Incidents, then
one Remediation a minute, at minutes 0 to 30, and no Pod changed. The clauses: 30 `outcome`
messages sent and received, 1 counted `capped`, no change in the `detected` count, no `closed`.
About an hour.

## Bar 12: a Pod in another namespace

```sh
tests/bench/measure-ends.sh bar12 --image kausa:bench --tools-image "$TOOLS_IMAGE"
```

Two Deployments, `with` and `without`, in `bench0029-n`, and in `bench0029-m` a Pod whose
controller `ownerReference` names `with` with its UID, Pending and kept by a finalizer (the garbage
collector may delete it, its owner being in another namespace: a hypothesis). Both fail, get a
check, and are undone by hand. The clauses: the same outcome, `pods_now` and `Pods now` for both.
About 30 minutes.

## On the Raspberry Pis

The script refuses a context that is not kind, because it reads kausa's memory and process through
Docker; making those reads optional, as `--not-kind` does for 0028's scripts, is a follow-up. Bars
1, 2 and 6 ran on the Raspberry Pis on 2026-12-11 and 2026-12-14 with a procedure kept outside this
repository and this scenario's older form, which scales the Deployments only: [The end report on the
Raspberry Pis](../research/2026-12-14-incident-end-report-on-the-pis.md).
