# The Incident resource in kind

The "Conditions of acceptance" of [0028. Publish each incident as an immutable Incident that only
kausa writes, and report by webhook what kurita proposed for it, both off by
default](../adr/0028-incident-resource-and-remediation-report.md) were run on 2026-12-07 in kind,
the half that [The Incident resource on Raspberry
Pi](2026-11-30-incident-resource-on-raspberry-pi.md) left out. Bars 5 and 8 held, bar 8 through
kausa's hourly sweep rather than the start sweep the how-to expects; bar 7 held on kind's Kubernetes
version only, and bar 4 held for kausa's half, with its `get`s counted. Bar 1's memory **did not
hold** as worded: with incidents off, every run of the candidate sat above the previous release's
range; a probe on macOS puts the difference in the code mapped from a larger binary, which on Linux
is a hypothesis. As amended on 2026-12-07, bounding the dirty memory and recording the code, it held
on the probe's three rounds of the macOS host process. Bars 2 and 3 hold in their unit tests and are
**not shown** in kind: no run filled the fact queue, and the memory beside the full table is an
upper bound above the bar. kurita's half of bar 4 was not read.

## What was run

- **Code:** kausa at `0b65ebb` as the candidate (its image `kausa:bench` and its host binary,
  release builds), v0.6.3 as the previous release, and `4b85369`, `main` after 0027, for the split
  of bar 1. The scripts ran at `94b690d` (bar 1) and `63748af` (bars 4 to 8), which change only
  `tests/bench/` against `0b65ebb`; `9224362` changes only bar 8's summary, whose new line was
  read here from kausa's log.
- **Where:** kind v0.33.0 with the node image `.github/workflows/e2e.yml` pins,
  `kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed`,
  with the audit log of "Prepare a kind cluster" in [Measure the Incident resource and the
  remediation report](../how-to/measure-incidents.md); Docker with 8 GiB of memory and 16 CPUs on
  an Apple silicon Mac. A fresh cluster for bar 1, for bar 4, for bars 5 and 7, and for bar 8.
- **How:** the scripts of that how-to, with `KAUSA_BENCH_CONTEXT=kind-bench`. Each run's
  directory under `tests/bench/runs/` stays local: it holds the cluster's names.

## Result, bar by bar

| Bar | Result against 0028's wording | Numbers |
|---|---|---|
| 1, idle memory | **Not held** as worded | Idle RSS with incidents off, 10 interleaved rounds each: v0.6.3 min 11,520, median 11,576, max 11,632 KiB; `4b85369` 11,616, 11,656, 11,744 KiB; `0b65ebb` 11,728, 11,808, 11,872 KiB. The candidate's minimum is above v0.6.3's maximum. |
| 1, idle memory as amended on 2026-12-07 | **Held on the probe's three rounds, on macOS's host process** | The amended wording (the ADR's condition 1) bounds the idle anonymous (dirty) memory and records the growth of the resident code. Dirty memory (`footprint`): v0.6.3 4,320 to 4,384 KiB, `0b65ebb` 4,288 to 4,384 KiB, of which `Malloc Small` 2,096 to 2,128 and 2,064 to 2,144 KiB. The binary's resident `__TEXT` and `__DATA_CONST`, recorded: 3,872 KiB with v0.6.3, 3,936 KiB with `4b85369` and 4,128 KiB with `0b65ebb`. Three rounds each, on one cluster, not ten; the Pis' Linux process was not split this way, and this is the measurement's limit. The row above, as first written, stays not held. |
| 1, `can-i` matrix | Not run here | See "Not measured". |
| 2, a full fact queue | Unit test holds; **not shown** in kind | The unit test's full queue, incidents on, 1,725,440 B (1.65 MiB) against 2 MiB. In bar 4 the queue's length, derived, peaked at 12 of 1,024: never full. RSS beside it, an upper bound of everything the burst added: 7,668 KiB. |
| 3, the table at 500 | Unit test holds; **not shown** in kind | The unit test's full table, 392,000 B against 524,288 B. In bar 8, the table full less idle: 544 KiB of RSS, an upper bound above the bar's 512 KiB, which holds the 520 incidents' Events and notifications and what the allocator kept (idle 6,340 KiB, full 6,884 KiB, high-water mark 7,756 KiB). |
| 4, as 0028 words it | Held for kausa's half | 1,024 failing Deployments among 10,020 parked Pods: 1,024 `incident` lines and `Detected` Events, 0 event write errors, 0 facts dropped; 500 Incident creates (audit, all 201), 524 refused `table-full`, 0 `schema` or `starting`, 0 write errors. 1,024 ReplicaSet `get`s, 926.8 ms in all, median 0.727 ms, longest 9.984 ms. Drain 190.0 s (audit) and 189.8 s (counters), recorded against the 7.9 to 21.5 s of Events alone, as the bar asks: a record, not a limit. The queue's length peaked at 12. No watch error, relist or restart in kausa during the burst. |
| 4, kurita's half | **Not read** | The script installs no kurita, and the how-to gives no command to read its metrics in the same run. |
| 5, a sweep of 1,000 | Held | 1,000 to 500: `deleted_by_cap` 500, by age 0, 0.758 s from `started`, 0 sweep errors, 0 relists in the new process. |
| 6, stored sizes | Not run | k3s only: see the Pi note. |
| 7, the CEL cost | Held on kind's version only | Kubernetes v1.36.4: both CustomResourceDefinitions `ACCEPTED and Established`, dry run and create exit 0. An early signal: the oldest k3s was the Pi part's. |
| 8 | Held | 520 Jobs, one every 6 s, settled in 3,120 s; after restart 1, as many again. Each phase: 520 `D008` incidents and `Detected` Events, 20 refused `table-full`, so 500 creates, 0 `schema` or `starting`, 0 write errors, 0 facts dropped; 520 notifications sent, 0 failed, dropped or capped; the webhook answered 200 to all 1,040 `detected` messages, the first after one retry, 30 s after its 503. Restart 1 found 500 Incidents and deleted none. Its process created 500 more, and its hourly sweep, 3,601.1 s after its `started` line, deleted 500 by cap and 0 by age, in at most 1.1 s; restart 2, 3 minutes later, found 500 and deleted none. |

Method, bar by bar:

- **Bar 1.** `measure-start.sh` with the host binary of each release through a logging `kubectl
  proxy`, RSS from `ps` 3 s after `/readyz`, all on one cluster. 10 rounds each, as on the Pis, so
  that the spread is measured, and interleaved (v0.6.3, `4b85369`, `0b65ebb` in turn), so that a
  drift of the host falls on all three. An earlier series of 10 rounds of v0.6.3 and the candidate's
  three configurations (`--configs`), on the same cluster, gave v0.6.3 11,456 to 11,664 KiB
  (median 11,608) and the candidate's defaults 11,728 to 11,856 KiB (median 11,808); with
  `--incidents` 11,920 to 12,064 KiB (median 11,992), and with the report 12,032 to 12,208 KiB
  (median 12,152). The RSS is the macOS host process's, not a container's.
- **Bars 2 and 3.** The unit tests are the bars:
  `report::tests::a_full_queue_of_the_longest_entries_is_within_the_computed_bound` pins a `Fact`
  at 280 B and an `IncidentData` at 88 B, an entry at 1,344 B with incidents off and 1,685 B on,
  and a full queue at 1,376,256 and 1,725,440 B, and asserts the latter is at most 2 MiB;
  `incident_resource::table::tests::a_full_table_of_the_longest_entries_is_within_bar_3` pins an
  `Option<Entry>` at 152 B, an entry's heap at 632 B, an empty table at 76,000 B and a full one at
  392,000 B, and asserts at most 524,288 B. Both passed at `63748af`
  (`cargo test --locked --all-features`). Bar 2's RSS is bar 4's `memory.txt`: the high-water mark
  after the drain, 43,136 KiB, less the RSS before the failing owners, 35,468 KiB, read from
  `/proc` on the node. Bar 3's is bar 8's: the RSS after the first phase and its 600 s
  wait, with 500 Incidents in the table, less the RSS after the install, before the first Job.
- **Bar 4.** `measure-incidents.sh bar4 --image kausa:bench`: the counters, scraped once a second,
  and the audit log of kausa's ServiceAccount.
- **Bar 5.** `measure-incidents.sh bar5 --image kausa:bench`.
- **Bar 7.** `measure-cel-cost.sh tests/e2e/fixtures/kurita-remediation-crd.yaml`, on kind.
- **Bar 8.** `measure-incidents.sh bar8 --image kausa:bench --refill`: its counters before and
  after each phase, and kausa's log. The hourly sweep began no earlier than an hour after the
  start sweep, which follows the `started` line, so its `incidents swept` line, 1.1 s past that
  hour, bounds how long it took.

## Bar 1: where the difference is

0027 adds about 80 KiB at the median and 0028 about 152 KiB. A probe, which is not a bar, split
the idle process's memory: on bar 4's first cluster, 3 rounds of each binary with its defaults,
run as `measure-start.sh` runs it, and 3 s after `/readyz`, `vmmap -wide <pid>` (the resident
column of the regions mapped from the binary itself) and `footprint <pid>` (dirty memory by
category).

| | v0.6.3 | `4b85369` | `0b65ebb` |
|---|---|---|---|
| The binary's `__TEXT`, resident | 3,616 KiB | 3,680 KiB | 3,856 KiB |
| The binary's `__DATA_CONST`, resident | 256 KiB | 256 KiB | 272 KiB |
| Dirty memory (footprint), 3 rounds | 4,320 to 4,384 KiB | 4,384 to 4,496 KiB | 4,288 to 4,384 KiB |
| of which `Malloc Small` | 2,096 to 2,128 KiB | 2,128 to 2,192 KiB | 2,064 to 2,144 KiB |
| RSS (`ps`) | 11,584 to 11,632 KiB | 11,712 to 11,808 KiB | 11,776 to 11,872 KiB |
| The release binary | 7,175,296 B | 7,191,856 B | 7,324,176 B |

The binary's resident pages were the same in each round. They grow by 64 KiB with 0027 and by
192 KiB more with 0028; the dirty memory does not grow. So the difference is the code mapped from
a larger binary, not an allocation that 0028 makes with incidents off. That this holds in a
container on Linux, where the Pis measured, is a hypothesis: the probe ran on macOS only.

## The first run of bar 4

The first run, at `94b690d`, exited 0 but did not measure the bar. 23 of the parked Deployments
reported `ProgressDeadlineExceeded`, kausa's `D014`: their `progressDeadlineSeconds` was the
default 600, and creating 10,000 Pods took longer than that. 18 of those incidents took Incident
slots before the failing owners were created, so the run counted 482 creates and 547 refusals for
1,029 `Detected` Events. `63748af` gives the parked Deployments a deadline of 7,200 s, longer than
a run, and nothing else; the run above is the second. Its other figures were close to the
second's: drain 195.0 s, the queue's length 46, the `get`s 1,248.1 ms in all, the longest
53.3 ms.

## Also seen

- **One relist of the Event watch at idle.** In bar 4, `kausa_watch_relists_total{watch="events"}`
  read 1 before the burst: kausa started at 16:42:05Z, while the parked Pods were created, and the
  first incident was at 16:59:15Z. It did not move during the burst; the Pod and Deployment
  watches stayed at 0. Its cause is not part of this run.
- Three measurement scripts were fixed, each in its own commit: `94b690d` renders the Incident
  CustomResourceDefinition for the API server's version, since Helm 3.16 renders for 1.31 by
  default and the chart requires 1.32; `63748af` is the deadline above; and `9224362` makes bar
  8's summary print the hourly sweep below, which it missed.

## Where the how-to and the ADR differ

The ADR wins. Bar 4 asks for "no watch error, relist or restart in kausa or kurita"; the how-to
reads kurita's half "from kurita's own metrics during the same run", but its script installs no
kurita, so that half is not read here. Bar 7 asks for the oldest supported k3s; the how-to's kind
run is an early signal only. For bar 8, the how-to says restart 2's sweep is the bar's; but with
its defaults, 520 Jobs one every 6 s and a wait of 600 s, the second phase ends more than an hour
after restart 1, so the hourly sweep of the process restart 1 started comes first and leaves
restart 2 nothing to delete. The ADR asks that "after a restart that adds 500 more, one sweep
returns the count to 500 inside its 30 seconds", and that hourly sweep did.

## Not measured

- kurita's half of bar 4: its watch errors, relists and restarts.
- Bar 1's `kubectl auth can-i` half: not run in this part. The kind end-to-end test runs it in CI;
  the Pi note records its comparison with `4b85369` and v0.6.3.
- Bar 6, on k3s only, and bar 7 on the oldest k3s: in the Pi note.
- A full fact queue in kind, at the longest names: no run filled it.
- `bar4-slow`, the hypothesis of the how-to: not run.
- A start sweep of 1,000 Incidents after a restart, in bar 8: the hourly sweep came first. Bar 5
  measures a start sweep of 1,000 apart.
