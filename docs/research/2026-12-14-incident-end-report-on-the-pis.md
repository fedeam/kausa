# The end report on the Raspberry Pis

The "Conditions of acceptance" of [0029. Report when kausa stopped seeing an incident's failure,
and whether the change of a proposed action was observed, never that the incident was resolved,
off by default](../adr/0029-incident-end-report.md) were run on 2026-12-11 and 2026-12-14 on a k3s
cluster of Raspberry Pis, in six runs with the candidate at `98ae1dd`. Bars 1 and 2 held on the
three Raspberry Pi 4 Model B. Bar 6 held on every clause of the ADR, but two premises of [Measure
the end report](../how-to/measure-ends.md) were not met, so its summary printed `UNMET`, and
"within one minute" is shown in kind, not on the Pis. The `404` metadata `get` that 0029's "Not
verified" lists was measured, under load and settled. This is the Pi half only; [The end report in
kind](2026-12-10-incident-end-report-in-kind.md) records the other.

## What was run

- **Code:** kausa at `98ae1dd` as the candidate; its `src/`, `charts/`, `Cargo.*` and
  `Dockerfile` are those of `528464a`. `dcd209a`, `main` after 0028, is the "0028" of bars 1 and
  2, and v0.6.3 is the previous release. The same four images, by digest, served every run:
  built once on 2026-12-11 and pushed to a private registry.
- **Where:** k3s v1.36.5+k3s1, arm64, with its default datastore and about 100 Pods of its own;
  kubectl v1.37.1 and Helm v3.16.1. The cluster had three Raspberry Pi 4 Model B (8 GB) until
  2026-12-14, when a fourth node joined (below).
- **How:** an operator ran a procedure kept outside this repository, with scripts of its own and
  the candidate's `tests/bench/ends_summary.py`. kausa's chart was namespaced. The webhook was an
  in-cluster Deployment behind a Service; in kind it runs on the host. Bar 6's two phases,
  `reportEnd` off and on, were two installs over disjoint namespaces, each starting with a
  10-minute idle window. Deleting namespaces whose Events are less than an hour old is a hazard on
  this datastore. A watcher sampled the cluster every 15 seconds: nodes, requests, `/readyz`, and
  the restarts and readiness of every Pod outside the run's namespaces. It aborted the run on any
  loss, and every abort went straight to the teardown, which removed everything the run created.
  Memory is the kubelet's `rssBytes` of the container.
- **The fourth node.** It joined on 2026-12-14, during run 5. It is an arm64 node with 16 GB that
  runs the Raspberry Pi kernel, and it is not a Raspberry Pi 4 Model B. Runs 1 to 4 had the three
  Pi 4 Model B only. In run 6, all of these ran on the new node: bar 6's kausa Pods in both
  phases, the webhook, and both probe Pods of the `404` item. The node of bar 2's two kausa Pods
  was not recorded. Bars 1 and 2's figures come from runs with the three Pi 4 Model B only: runs
  1 and 2 for bar 1 and run 3 for bar 2. Bar 2 was repeated in runs 5 and 6.

## Result, bar by bar

| Bar | Result against 0029's wording | Numbers | Run, commit |
|---|---|---|---|
| 1, idle memory | Held, under the reading 0028's Pi run took | `rssBytes`, 10 rounds each, min / median / max: v0.6.3 420 / 424 / 456 KiB, `dcd209a` 420 / 424 / 428, the candidate 420 / 426 / 428. The candidate's median lies inside both ranges. Restarts 0. | Run 2, 2026-12-11, `98ae1dd` |
| 1, `can-i` | Held | Live, as kausa's ServiceAccount in three namespaces: the candidate equal to `dcd209a`. v0.6.3 differs only in the watched namespace, by 0027's rule (`create` and `patch` on `events.k8s.io` `events`). The renders, offline, in both scopes: the same. | Run 1, 2026-12-11, `98ae1dd` |
| 1, byte identity | Not run here | kind only. | — |
| 2 | Held | Live: `dcd209a` with 0028's switches on and the candidate with `reportEnd` too, equal in three namespaces (24, 31 and 24 lines). Offline: equal in both scopes (51 and 53 lines). Restarts 0. No webhook line after the bar. | Runs 3, 5 and 6, 2026-12-14, `98ae1dd` |
| 6 | Every clause held; two premises of the how-to unmet, so "within one minute" is not shown here (below) | No watch error or restart. Relists of the Event watch: 4 with `reportEnd` on, 4 with it off. 96 `closed` received plus 404 counted `dropped` equal 500, 0 `no-incident`. 0 lost, 0 repeated. `detected` sent: 108 against 108. | Run 6, 2026-12-14, `98ae1dd` |
| "Not verified", the `404` `get` | Measured: every `get` answered `404` within 312.5 ms, far inside the timeout of 5 s | Below. | Under load: runs 3, 5 and 6. Settled: run 6. All 2026-12-14, `98ae1dd` |
| 3, 4, 5 and 7 to 12 | Not run here | kind only. | — |

### Bar 1

The ADR does not define "the run-to-run spread". The run took the maintainer's reading: the
candidate's median of round medians inside the previous release's minimum to maximum over its 10
rounds. Run 1 stopped after 2 rounds and showed nothing: in those, the candidate's median, 426
KiB, was above the 424 KiB top of v0.6.3's and `dcd209a`'s round medians. That `rssBytes` on
cgroup v2 is about the container's anonymous memory, the quantity 0028's amended bar 1 names, is a
hypothesis.

### Bar 6

- **The scenario.** 500 failing Deployments per phase, 128, 128, 128 and 116 in four namespaces,
  with a progress deadline of 7200 seconds. The 500 Incidents were raised 166 s after the load
  with `reportEnd` off and 167 s after it with `reportEnd` on. Then the four namespaces' Deployments
  were scaled to 0 in parallel, which took 23.8 and 24.1 s, and the cluster deleted the Pods. This
  is the scenario of `98ae1dd`. The one that also scales the ReplicaSets and deletes the Pods
  itself (`9dad137`), under which bar 6 held in kind, was not run on the Pis.
- **The clauses**, as 0029 words them, all held:
  - errors 0 and restarts 0 in both phases;
  - relists of the Event watch: 4 in the idle window and 4 under load, in each phase;
  - 500 closings, all `stopped-observing`, 0 `no-incident` and 0 lost;
  - 96 `closed` messages received and 404 counted `dropped` from the full queue, 0 `failed` and
    0 `capped`;
  - no Incident in two `closed` messages;
  - 108 `detected` messages sent in each phase, which the webhook saw as 107 `detected` bodies
    and one `capped` notice, all answered 200.

  The procedure read the clause in its older wording, "no watch error, relist or restart", which
  any relist fails. 0028's Pi run had also seen relists of the Event watch at idle.
- **The premises, not met.** [Measure the end report](../how-to/measure-ends.md) asks two things
  the run did not give:
  - **No `detected` message dropped by the queue.** 393 were dropped in each phase: on this
    hardware the onsets came faster than the webhook took them, one message a second from a
    queue of 16. So the summary printed `UNMET` on each clause that held, not `PASS`.
  - **The minute's premise.** The 500 `incident closed` lines came 330.3 s to 410.3 s after the
    scale, a spread of 80.0 s, against the 60 s the bar names. In kind, at `7d87cbd`, they spread
    45.005 s. An Incident closes at the first tick more than 330 s after its last signal, so the
    closings spread as the signals did, within one tick. The signals' `last_seen` was not read:
    the candidate's summary predates the check of the 55 s premise (`15048e2`). That the signals
    spread over about 80 s, past the 55 s the premise asks, is derived from the close times.
- **The owner's decision**, recorded in the ADR's bar 6 on 2026-12-14: bar 6 on the Pis is
  accepted on the ADR's clauses, with both unmet premises written down. "Within one minute" is
  shown in kind and not on the Pis.

### The `404` metadata `get`

A probe Pod ran as kausa's ServiceAccount and sent, to the address kausa's client uses, the
metadata `get` of a ReplicaSet that does not exist. It used Python's `http.client` over TLS with
keep-alive, not kausa's own client. Each run made five repetitions of four kinds: one cold `get`,
one warm, 16 back to back (burst16) and 16 at the read slot's spacing of 312.5 ms (spaced16).
Every `get` answered `404`, with no error.

| Run | Kind | n | Median | Max | Over 312.5 ms |
|---|---|---|---|---|---|
| 3, under load | cold / warm | 5 / 5 | 65.1 / 39.2 ms | 146.2 / 143.7 ms | 0 |
| 3, under load | burst16 / spaced16 | 80 / 80 | 8.4 / 8.4 ms | 172.9 / 307.6 ms | 0 |
| 5, under load | cold / warm | 5 / 5 | 20.0 / 5.8 ms | 180.6 / 101.7 ms | 0 |
| 5, under load | burst16 / spaced16 | 80 / 80 | 7.2 / 5.3 ms | 136.6 / 53.7 ms | 0 |
| 6, under load | cold / warm | 5 / 5 | 10.1 / 3.8 ms | 22.3 / 4.4 ms | 0 |
| 6, under load | burst16 / spaced16 | 80 / 80 | 3.4 / 4.0 ms | 8.3 / 9.9 ms | 0 |
| 6, settled | cold / warm | 5 / 5 | 12.8 / 3.7 ms | 23.0 / 5.1 ms | 0 |
| 6, settled | burst16 / spaced16 | 80 / 80 | 3.1 / 3.5 ms | 7.6 / 10.3 ms | 0 |

- **Under load:** 67 to 80 s after bar 6's load, with 5 to 21 Incidents raised.
- **Settled:** 2 s after the phase with `reportEnd` on ended, with kausa installed and the 500
  Deployments at 0.
- **Burst totals:** the longest burst of 16 took 1.287 s in run 3, 1.253 s in run 5 and 0.088 s
  in run 6.
- **Server side:** over each window the API server counted 175 `404`s on ReplicaSets, the probe's
  own, beside other clients' `get`s.
- **Run 6's figures are several times lower than runs 3 and 5,** with the probe on the fourth node.
  Read them against that node.
- **Not measured:** how long kausa's own `get_metadata` takes. The Pis have no audit log, and
  kausa does not log a lookup's time.

## The runs that stopped

Each stop was the procedure's conservative stop: the watcher or the operator ended the run on
something outside it, and the teardown removed everything the run had created. None is a failure
of kausa.

- **Run 1, 2026-12-11:** in bar 1's third round, an unrelated Deployment's rollout, which the
  watcher then took for a loss; the procedure now lists a rollout instead.
- **Run 2, 2026-12-11:** after bar 1, with its watcher orphaned; its bar 1 figures are quoted
  in run 3's record.
- **Run 3, 2026-12-14:** installing the phase with `reportEnd` on, a storage driver's
  snapshotter Pod restarted; a hypothesis, not checked: the cluster's snapshot clean-up CronJob
  and the off phase's churn slowed the API server, and the Pod lost its leader lease.
- **Run 4, 2026-12-14:** not started, since bar 6 needs a setup step that was not run; nothing
  was created on the cluster.
- **Run 5, 2026-12-14:** the fourth node joined in the idle window of the phase with `reportEnd`
  on, and its first metrics were missing, which the watcher counts as failed samples.

## The procedure's hypotheses

- **Confirmed:**
  - the Events' time to live is one hour: runs 1, 3, 5 and 6;
  - the clone carries the candidate, `dcd209a` and v0.6.3: every run;
  - kausa sends no notification at start-up: runs 3, 5 and 6;
  - detection of 500 takes well under 40 minutes: 166 to 179 s;
  - the scale to 0 of four namespaces finishes well under a minute: 23.8 to 41.0 s;
  - the API server's request metrics are readable, the ServiceAccount token is readable by kausa's
    user, no policy blocks the hook or probe Pods, the API server's certificate carries the
    address kausa's client uses, and no request of the procedure timed out;
  - in run 6, an Event watch in one namespace is not affected by Events expiring in another: the
    relists with `reportEnd` on equalled those with it off while the off phase's Events were
    still live;
  - in run 6, the fourth node pulled the images and reported metrics in every sample.
- **Refuted:**
  - that the re-pushed v0.6.3 image has the digest of 2026-11-30: it differs (run 1);
  - all 500 `detected` and 500 `closed` messages are sent at a bound of 3600 an hour: the queue
    dropped 381, 384 and 393 `detected` messages in runs 3, 5 and 6, and 404 `closed` in run 6.
- **As warned:** an unrelated rollout, a restart outside the procedure and a node joining stopped
  runs 1, 3 and 5. Run 6 listed one rollout and did not count it as a loss.
- **Not settled by a run:**
  - that `rssBytes` is about anonymous memory;
  - that kausa's client speaks HTTP/1.1 with keep-alive and asks for partial object metadata;
  - that 10 interleaved rounds absorb drift;
  - that the watcher's own load is negligible: `/readyz` reached at most 4.04 s in run 3 and
    1.00 s in run 6, and the run cannot tell the watcher's share from the cluster's load.

## Not measured

- Bars 3, 4, 5 and 7 to 12 on the Pis: the procedure ran bars 1, 2 and 6 and the `404` item there,
  as the conditions place them.
- Bar 1's byte identity on the Pis, and the backdrop of 10,000 Pods: kind only.
- "Within one minute" on the Pis. It needs:
  - the signals within 55 s, with the scenario that deletes the Pods itself (`9dad137`);
  - no `detected` message dropped, which needs onsets slower than the webhook on that hardware.
- Bar 6 on the three Pi 4 Model B: in run 6 kausa ran on the fourth node.
- kausa's own time for the `404` `get`: the probe measured the API server's answer to the same
  request over another client.
