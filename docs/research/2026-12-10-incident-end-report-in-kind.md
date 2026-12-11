# The end report in kind

The "Conditions of acceptance" of [0029. Report when kausa stopped seeing an incident's failure,
and whether the change of a proposed action was observed, never that the incident was resolved,
off by default](../adr/0029-incident-end-report.md) were run on 2026-12-09 and 2026-12-10 in kind,
the half without the Raspberry Pis. Bar 1 held in kind: the scenario's logs, Events, messages
and `/metrics` with every switch off equal 0028's, the count of the stray Pod goes from 2 to 1,
and the idle memory sits inside 0028's range. Bar 2 held in the end-to-end test. Bar 3 held as
computed heap bytes, 1,725,440 B for a full fact queue at the longest names, which 0029 leaves
unchanged; in kind it is **not shown**: no run filled the queue, and the memory beside it is an
upper bound above the bar.
Bar 4 held as computed heap bytes, 448,000 B for the table and 60,848 B for this ADR's share; its
RSS readings are **not shown**. Bar 5 held on every clause, with the spacing of the read slot's
`get`s shown by kausa's clock in a paused-time test and the API server's receipts recorded. With
answers held, every baseline completed under 5 s, and `deadline-4`'s untaken checks ended
`not-checkable` at 900 s. Bar 6 held, with 391 of the 500 `closed` messages dropped from a full
queue and counted, as its wording allows; every end stayed in kausa's log and metrics. Bars 7, 8,
10 and 12 held on every clause, bar 8 after a fix to kausa (`6e7b82c`); bar 9 held, with the close
at the first tick more than 330 s after the last signal, and the takeover by the other Pod not
exercised. Bar 11 is a unit test, run in CI.

## What was run

- **Code:** kausa at `6cc35b6`, the part's base, for the runs at `7a6ef1d` and `3a4c10d` (image
  `kausa:p9-base`, and the e2e test's own build), and at `530bd3f` for the final runs of bars 1,
  4, 5, 6, 8, 9 and 10 (image `kausa:p9-head`). The two differ in `src/` by one commit, `6e7b82c`
  (bar 8), the only change to kausa in this part, and in `Cargo.lock` by `main`'s serde 1.0.230
  (`0374f9b`, merged as `512dc6c`). After `530bd3f`, the commits up to `9b4bc34` change only
  `tests/bench/`, `docs/` and, in `528464a`, comments in `src/run.rs`: built in one checkout,
  `530bd3f` and `528464a` give byte-identical host binaries. `dcd209a`, `main` after 0028, was the
  previous release of bar 1 (its image and its host binary), and v0.6.3 the release without the
  correction of `Pods now`. The scripts ran at the commit each method names; a bar
  whose summary was fixed after its run was judged again on that run's files with the fixed
  summary, as its method says.
- **Where:** kind v0.33.0, the node image `.github/workflows/e2e.yml` pins,
  `kindest/node:v1.36.4@sha256:099e049362a1526b2db71494e1947aae99bd16290d7c895f2b7ea312e3cbfaed`,
  Helm v3.16.1, Docker 29.10.1 with 8 GiB of memory and 16 CPUs on an Apple silicon Mac. A fresh
  cluster for each mode. Each run's window was checked against the host's power log: a run with a
  sleep inside it was void and run again.
- **How:** `tests/bench/measure-ends.sh` and `tests/e2e/run.sh` as [Measure the end
  report](../how-to/measure-ends.md) gives them, with `KAUSA_BENCH_CONTEXT=kind-bench`. Each run's
  directory under `tests/bench/runs/` stays local: it holds the cluster's names. CI was green on
  `cf954c2`: the checks on both architectures, the fuzz build, the image, the kind test in its
  three variants, and the upgrade test.

## Result, bar by bar

| Bar | Result against 0029's wording | Numbers |
|---|---|---|
| 1, byte identity | Held | `530bd3f`'s run, judged with `053ec2a`'s summary: logs (5 lines each), Events (2) and messages (3) byte-identical to `dcd209a`'s after the normalisation the how-to names; `/metrics`, 135 lines each, identical with the values of `kausa_records` and `kausa_owner_cache_entries` masked (`kausa_records{kind="events"}` read 4 and 5). Run again from `996d700`'s tree, with the fixed summary in place: exit 0, 847 s, the same counts, and `pods_total` 2, 1 and 1 again. |
| 1, the count | Held | `pods_total` of the incident about `shared` in `bench0029-n`: 2 with v0.6.3, 1 with `dcd209a` and 1 with this release. |
| 1, idle memory | Held | 10 interleaved rounds of `measure-start.sh` with kausa's defaults, the macOS host process: `dcd209a` 11,840 to 12,112 KiB (median 11,960), `6cc35b6` 11,936 to 12,032 KiB (median 11,984). Every reading of this release is inside the previous one's range. |
| 1, `can-i` | Held | `tests/e2e/run.sh` in both scopes, with every switch off: `e2e: ok`. |
| 2 | Held | The same runs, whose `can-i` rows run again with `incidents.reportEnd` on (`f15652e`): `e2e: ok` in both scopes. |
| 3, computed | Held as computed (unit test), not measured | `a_full_queue_of_the_longest_entries_is_within_the_computed_bound` (`src/report.rs`): 1,024 entries at the longest names, with incidents on, 1,725,440 B asked of the allocator against 2,097,152; 1,685 B an entry, of which a `Fact` 280 B and its Incident data 88 B, pinned with `size_of`. 0029's switches add nothing to an entry: `src/report.rs` and `src/fact.rs` are unchanged since `dcd209a`, and so is the function that fills one, `src/run.rs:2239-2301`. In musl 1.2.5's slots: each entry's 10 blocks, 1,405 B asked, take 1,680 B, and the queue's buffer of 286,720 B, over `MMAP_THRESHOLD`, takes 290,816 B in 4 KiB pages: 2,011,136 B; with the groups' headers and meta areas, estimated, 2,070,912 B, a margin of 26,240 B. |
| 3, in kind | **Not shown** | High-water mark after the drain less the RSS before: 10,684 KiB, an upper bound against 2,048 that holds the burst's watches, Events and Incidents too; the queue's length peaked at 57 of 1,024, never full. |
| 4, computed | Held as computed (unit test), not measured | `this_adr_share_of_a_full_table_is_within_bar_4` (`src/outcome.rs`): the table at 500 entries 448,000 B against 524,288; this ADR's share 60,848 B against 65,536, a margin of 4,688 B, 9.4 B an entry, each `Box<Check>` at 80 B. In musl 1.2.5's slots: the table 502,208 B, about 514,880 B with the groups' overhead, estimated; the share 61,232 B, about 62,672 B. |
| 4, RSS | **Not shown** | The table: 6,584 KiB ±8 against 512, an upper bound. The share: −212 KiB ±16, a difference RSS cannot attribute. Each phase took 500 Remediations: with `reportEnd` off 3 messages sent and 497 dropped, on 2 and 498. |
| 5, the tick | Held | 500 checks accepted in one tick (created over 0.217 s). Longest tick 0.1994 s over 1,298 scrapes; 274 differences of starts, 4.9916 to 5.0083 s, 0 outside 5 s ± 250 ms, 0 scrape pairs more than 5 s apart. |
| 5, the `get`s | Held | 1,005 `get`s in the hour, against at most 11,520; at most 16 in any 5 s, over the hour and in the 60 s after the hold (208 `get`s). Spacing by kausa's clock: the paused-time test. Receipts at the API server, recorded: 10 of 1,004 gaps under 312.5 ms, smallest 272.8 ms. r: at most 16, mean 3.63 over 277 ticks. |
| 5, the read slot's size | Recorded | kausa exposes no figure of it; RSS from before to after the acceptance +176 KiB, the table's 500 entries included (0029's Costs compute 4,608 B). |
| 5, held answers | Held | Held 2, 3 and 4 s: 128 of 128 names answered 200, every check `not-observed`, none sent twice; 268, 277 and 279 `get`s from the acceptance, at most 3 a name; smallest start-to-start 2,000.5, 3,000.9 and 4,000.4 ms. Held 6 s: the 32 checks `not-checkable`, 14 to 324 s after the acceptance. `deadline-4`: 8 of 64 checks with a name unanswered at 900 s, each `not-checkable` 903 s after the acceptance; 0 of the 55 taken by then ended early; 64 of 64 outcomes. Every run: the longest tick 0.0020 s, 0 starts outside 5 s ± 250 ms. |
| 5, peak memory | Held | VmHWM 10,236 KiB against the chart's 192 MiB, with three ReplicaSets of 1,558,611 to 1,558,613 B of metadata. |
| 6 | Held | No watch error or restart and 0 relists in either phase. `closed`: 109 received, 391 dropped (the queue full), 0 failed, 0 capped, 0 `no-incident`, against the 500 closings the tracker counted; 0 lost; no Incident in two messages. `detected` sent in the hour: 500 with `reportEnd` on, 500 off. |
| 7 | Held | All 11 clauses, `D001` undone with its `ended_at` 2 s after the undo, the rollout 1 s; `D011` with `basis: event`. |
| 8 | Held | The revoked grant closed `D001` and `D005`, and `D006`, `D007` and `D010`, `source-lost`; the pending check ended `source-lost`. |
| 9 | Held | No `closed` and no `outcome` for the first Incident (0 lines); the new one closed 334.999 s after its last signal, the tick before at 329.999 s; 1 body received. |
| 10 | Held | 30 `outcome` messages sent and 30 received, 1 counted `capped`, 0 change of a `detected` count, 0 closings. |
| 11 | In CI | A unit test; CI ran it on `cf954c2`. |
| 12 | Held | `observed` and `observed`; `pods_now` 1 and 1; `Pods now` 1 and 1 in the `Detected` Events and the Incidents' `podsNow`. |

Method, bar by bar, with the run's exit code and time:

- **Bar 1.** `measure-ends.sh bar1` at `530bd3f` (exit 1, 849 s: the `/metrics` clause compared
  `kausa_records`, whose value hangs on when the scrape falls; `053ec2a` masks it and records it,
  and the run's files judged again exit 0; run again from `996d700`'s tree, exit 0, 847 s). The
  idle memory: the `mem` rounds at `7a6ef1d` (exit 0, 134 s), `measure-start.sh` with the host
  binaries of `dcd209a` (7,324,176 B) and `6cc35b6` (7,390,320 B), on one empty cluster. Its own
  three readings, recorded: `dcd209a` 6,488, this release 6,656, v0.6.3 5,860 KiB. The `can-i`
  rows: `tests/e2e/run.sh`, `KAUSA_E2E_SCOPE=cluster` at `3a4c10d` (exit 0, 1,119 s) and
  `namespaced` at `7a6ef1d` (exit 0, 662 s), each building kausa from its tree.
- **Bar 3.** `measure-ends.sh bar3` at `7a6ef1d` (exit 0, 1,313 s). The computed figure is 0027's
  method for its point 10 after the prototype, and 0028's for its fact queue: the unit test counts
  the bytes each entry asks of the allocator, its 280 B in the queue's buffer and 10 heap blocks,
  at the longest names. The slots those blocks get are read from musl 1.2.5's source, below.
- **Bar 4.** `measure-ends.sh bar4` at `530bd3f` (exit 0, 1,051 s), judged again with `0d72e23`'s
  summary, which takes a Remediation as taken by the sum of its message outcomes, sent or
  dropped: kausa records the acceptance before it queues the message. The method of 0028's bar 3,
  the computed bytes, isolates the table: `this_adr_share_of_a_full_table_is_within_bar_4`
  (`src/outcome.rs`) beside 0028's `a_full_table_of_the_longest_entries_is_within_bar_3`. It pins
  the marks at 24 B, the pointer at 8 B and a `Check` at 64 B with `size_of`, and counts each
  `Box<Check>` at 80 B, its slot in musl's malloc, below. It counts the drop times at 100
  namespaces, 4,848 B, more than the 1,584 B of the 32 the bar names. The RSS readings: three
  each, idle and full, with `reportEnd` off and on.
- **The allocator, for bars 3 and 4.** The image links musl's malloc, mallocng (`x86_64` and
  `aarch64-unknown-linux-musl`, no global allocator): the `libc.a` that the build stage's Rust
  1.99.1 installs for `aarch64-unknown-linux-musl` holds `donate.lo` and defines
  `__malloc_context` and `__malloc_alloc_meta`; the `x86_64` archive was not listed. Rust 1.99.1
  builds it from musl 1.2.5 (`MUSL=musl-1.2.5`, `src/ci/docker/scripts/musl.sh:30` in Rust's
  tree; its CVE patches touch no malloc file). Rust's `System` allocator calls `malloc(size)`
  when the alignment is at most 16 and at most the size (`library/std/src/sys/alloc/unix.rs:30-31`),
  which holds for every block counted here. In musl 1.2.5's `src/malloc/mallocng/`, `meta.h:14-15`
  set `UNIT` to 16 and `IB`, the in-band header, to 4; `size_to_class` (`meta.h:229-238`) takes
  a request n to the class of `(n + IB - 1) >> 4` units in `size_classes[]` (`malloc.c:12-25`),
  and the slot is that class's units times 16. A 64 B `Box<Check>` gets class 4, 80 B: the
  hypothesis the unit test took is a fact. A fact entry's blocks, 63, 63, 317, 63, 253, 36, 253,
  16, 88 and 253 B, get 80, 80, 400, 80, 288, 48, 288, 32, 96 and 288 B: 1,680 B for 1,405 asked.
  A block over `MMAP_THRESHOLD`, 131,052 B (`meta.h:12`), is mapped in whole pages: the queue's
  buffer of 286,720 B takes 290,816 B. The table's slots buffer of 76,000 B is under it, but its
  class's group is over half a page, so with low usage it gets a mapping of its own in whole
  pages (`malloc.c:210`, `:237-246`): 77,824 B. Bar 3 at its slots: 1,024 × 1,680 + 290,816 =
  2,011,136 B. Bar 4 at its slots: the slots buffer 77,824, the names 368,000 (736 B × 500),
  `ends` 12,288, the checks' vector 4,096 and the boxes 40,000, 502,208 B; the share 12,288 +
  4,096 + 40,000 + 4,848 = 61,232 B. Each group of slots adds a 16 B header, its unused slots
  and a meta entry: estimated from `small_cnt_tab` and `med_cnt_tab` (`malloc.c:26-38`), at full
  groups, 2,070,912 B for bar 3 and about 514,880 and
  62,672 B for bar 4, each under its bar. The estimate leaves out the smaller groups musl starts a
  class with, and assumes 4 KiB pages; with 16 KiB pages, which a Raspberry Pi 5's kernel may use
  (a hypothesis), the mapped buffer rounds to 294,912 B.
- **Bar 5.** `measure-ends.sh bar5` at `530bd3f` (exit 1, 2,568 s, from the two spacing clauses
  as first worded; judged again with `d96deb3`'s summary, exit 0). The spacing as 0029 words it
  since `98ce2fe` is by kausa's clock:
  `the_read_slot_starts_its_gets_at_least_312_5_ms_apart_also_after_the_loop_was_held`
  (`src/run.rs`). The start is taken when the read is scheduled (`ReadSlot::start`); the request
  leaves on the future's first poll, up to about 40 ms later after a hold or an idle spell, a
  reading of the code. The three short receipt gaps fit it: 278.7 ms after a 15,110 ms gap (the
  hold), 294.6 ms after 334.6 ms, and 272.8 ms after 447,418.9 ms idle. The tick ran under the
  chart's CPU limit of 200m: `cpu.stat` 82 of 2,589 periods throttled, 4.45 s in all, 2 of them
  around the longest tick. Memory, recorded: 39,152, 39,328 and 39,484 KiB before, after the
  acceptance and after; high-water mark 41,884 KiB. The held answers: `measure-ends.sh
  bar5-held` from `9b4bc34`'s tree with `530bd3f`'s binary (exit 0, 7,746 s; the commits between
  change one comment in `src/`), 32 checks a hold through a proxy that holds each ReplicaSet
  `get`, then `deadline-4` with 64 and answers held 4 s. A ninth `deadline-4` check ended
  `not-checkable` with the 8: its last name was answered within a tick of 900 s, a band the
  clause judges neither way. The peak: `measure-ends.sh bar5-peak` at `7a6ef1d` (exit 0, 208 s).
- **Bar 6.** `measure-ends.sh bar6` at `996d700` (exit 0, 5,224 s): the scenario with `reportEnd`
  off, then the chart upgraded to on and the scenario again, each 500 failing Deployments created
  5 every 20 s and then scaled to 0. The drops are the lower classes' queue of 16 (`QUEUE_LIMIT`,
  `src/notify.rs`) full in the burst, each evicting the oldest `End` message, with one `dropped`
  line logged; `kausa_notifications_total{outcome="dropped"}` read 0.
- **Where a dropped `closed` message's end is still seen.** A reader of the webhook alone misses
  most ends of a mass recovery, by design: the queue is 0027's, bounded at 16, and an `End`
  message is the first one evicted. In this run each of the 500 ends shows in two places:
  - **the log**: 500 `incident closed` lines with `reportEnd` on, one per closing, the dropped
    ones included. kausa writes the line, with the `closed` message's fields, before it queues
    the message (`src/run.rs:1800-1807`);
  - **the metrics**: `kausa_incident_ends_total{kind="closed",result="stopped-observing"}`
    read 500, counted at the closing whatever becomes of the message (`src/run.rs:1799`), beside
    `kausa_end_notifications_total` with 109 `sent` and 391 `dropped`.

  The Incident object does not show the end: kausa writes it once, with no label, no annotation
  and no `status` (`src/incidents.rs:764-765`). It deletes an Incident only in the sweep, by
  age or by cap (`src/incidents.rs:629`, `src/history/pure.rs:433-440`), never at a closing. This
  run did not read the Incidents.
- **Bar 7.** `measure-ends.sh bar7` at `7a6ef1d` (exit 1, 1,453 s: the summary looked for `D011`'s
  closing under a ReplicaSet's name; `e2180c1` finds it under the Deployment's, and the run's files
  judged again exit 0).
- **Bar 8.** `measure-ends.sh bar8` at `530bd3f` (exit 0, 997 s). The first run, at `7a6ef1d`,
  closed nothing: kausa logged the revoked watch's 403 once and nothing for the 98 s after it.
  With kube 4.2.1, a refused watch comes as `WatchFailed`, open or resumed: `request_events`
  (kube-client `src/client/mod.rs:340-378`) sends it with `send()` (`:217-235`), which does not
  read the status, so the 403 arrives as the stream's first line; kube-runtime's watcher yields
  it in `Watching` (`watcher.rs:703-712`), and a resumed watch (`:635-655`) is refused the same
  way; `WatchStartFailed` comes only from a transport error. kausa's `forbidden()` took only the
  other three. `6e7b82c` takes `WatchFailed`'s 403 too. That kausa would not have relisted without
  it is read from that code; the 98 s of silence fits it; that it logs the same error once is a
  hypothesis. With the fix: the 403 at the open watch, the refused list 1 s later, `D006`, `D007`
  and `D010` closed 5 s after it, `D001` and `D005` 330 s after that.
- **Bar 9.** `measure-ends.sh bar9` at `530bd3f` (exit 0, 558 s), with `replicaCount=2`, judged
  again with `b6ff877`'s summary. A state is kept while its gap is at most 330 s and the tick is
  5 s, so the close comes at the first tick more than 330 s after the last signal, which
  `closings_come_at_the_bounds_of_their_basis` (`src/incident.rs`) shows: a last signal at 100,
  the close at 435. The run's gap is from the log stamps of the `incident` and `incident closed`
  lines, 334.999 s; that those stamps track each tick's clock to within a millisecond is a
  hypothesis (the ticks' phase was .986 to .988 s). The bar as first worded, at most 335 s, had no
  slack: `fef8ef2` words it by tick. The floored figure, 335.0 s, is recorded beside it. The
  killed leader's own container came back and led the new term; the takeover by the other Pod was
  not exercised.
- **Bar 10.** `measure-ends.sh bar10` at `530bd3f` (exit 0, 3,264 s).
- **Bar 12.** `measure-ends.sh bar12` at `7a6ef1d` (exit 0, 474 s).

## The P8b hypotheses

- **`ACCEPT_LAG`, 1 s:** held. Bar 5's 500 Remediations were created in 0.217 s right after a tick
  began, and accepted in that tick; with a CPU limit of 1, in 0.282 s.
- **A `deadline-4` with no late baseline**, which would leave its clause nothing to judge: it did
  not happen. The reads left 8 of 64 baselines untaken 900 s after the first forced read, in both
  runs, the void one at `530bd3f` and the one that counted. kausa's side of it, a `get` never
  answered ending `not-checkable` at 900 s and one answered in 2 s ending nothing then, is pinned
  by the paused-time test
  `a_baseline_not_taken_900_seconds_after_acceptance_ends_not_checkable` (`src/run.rs`).

## Also seen

- **The tick and the CPU limit.** `bar5-cpu1`, a diagnostic and not a bar, ran bar 5 with a CPU
  limit of 1 (exit 1, 2,563 s; judged again with `d96deb3`, exit 0): the longest tick 0.0294 s,
  0 of 2,486 periods throttled, 7 receipt gaps under 312.5 ms, the smallest 272.4 ms. So bar 5's
  0.1994 s is the throttling of the chart's 200m, and the short receipts come after holds and idle
  spells at either limit. The first run's tick of 1.591 s, at `7a6ef1d`, accepted its checks over
  three ticks; it was not seen again.
- **RSS and the allocator.** A difference of RSS can read less than what was allocated when the
  allocator reuses pages already resident: bar 4's share read −212 KiB.
- **Relists.** Bar 6's first run, at `7a6ef1d`, saw one relist of the Event watch in each phase,
  with `reportEnd` off too: a `410` answered by a relist, which is not a watch error. `622235d`
  words bar 6 against the scenario with `reportEnd` off.
- **The runs that did not count.** The first runs, at `0979765`, are void: two images went
  missing from Docker mid-run, and its e2e runs predate the e2e fix `572cf3e`. At `7a6ef1d`,
  `bar10` waited on the fake endpoint for 2 h 20 min (a bare `wait`, `8a19356`); `e2e-cluster`
  failed once on Explanations kausa wrote for kind's own control-plane Pods, whose probes failed
  while an image built, and passed when run again; `bar5-held` was void, its fixture's Pods failed
  by PodGC (`530bd3f`), and a later run of it too, the host asleep. `bar5-held` at `530bd3f`
  (exit 1, 6,082 s) stopped waiting for outcomes too early: it counted the window from the
  acceptance, where each check's runs from its own baseline (`9b4bc34`). `bar6`'s run at `530bd3f`
  counted 270 handled `D014` closings as `no-incident` (its Deployments' 600 s deadline, a
  hypothesis from the arithmetic) and dropped 4 `detected` messages after the fake endpoint's
  first-hook 503; `3d6e90a`, `361b728`, `1afed6b` and `996d700` fix the scenario.
- Every script fix is its own commit, from `0979765` to `9b4bc34`.

## Where the how-to and the ADR differ

The ADR wins, and in this part its wording changed four times, each with its how-to: bar 4's drop
times at 32 listed namespaces, the most kausa accepts, not 100, and bar 6's relists against the
scenario with `reportEnd` off (`622235d`); bar 5's spacing by kausa's clock (`98ce2fe`); bar 9's
close by tick (`fef8ef2`). Bar 1 names "the previous release": no release has 0028, so the
baseline was `dcd209a`, `main` after 0028, and v0.6.3 the release without the correction.

## Not measured

- The Raspberry Pis: bar 1's idle memory and bar 6 there, and every bar's run on k3s.
- Bar 1 with 10,000 Pods: its scenario has a handful.
- A full fact queue in kind (bar 3): computed only, its slots from musl's source and its groups'
  overhead estimated.
- The takeover of a killed leader's term by the other Pod (bar 9).
- That a `Box<Check>` costs 80 B in the image's allocator (bar 4): computed, not measured.
