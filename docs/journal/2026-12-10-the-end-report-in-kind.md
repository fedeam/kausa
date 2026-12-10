# 2026-12-10 — The end report in kind

## Request

Add the bar scripts 0029's conditions still lacked, then run every mode of
`tests/bench/measure-ends.sh` and the end-to-end test in kind, and record the result of each bar
against 0029's wording. The Raspberry Pis are a later part.

## What was done

- **The missing scripts**, on 2026-12-09: a `bar1` mode that runs one scenario with the previous
  build, this one and a release without the correction of `Pods now`, and compares the logs,
  Events, messages and `/metrics` as raw text after a normalisation the how-to lists; `bar3` and
  `bar4` modes; and `tests/e2e/run.sh` runs its `can-i` rows again with `incidents.reportEnd` on.
- **The runs**, on 2026-12-09 and 2026-12-10, a fresh kind cluster for each mode, recorded in [The
  end report in kind](../research/2026-12-10-incident-end-report-in-kind.md). Every bar run here
  held but bar 3, not shown, and bar 4's RSS readings, not shown; bar 4 held as computed bytes.
  Bar 6 held with 391 of its 500 `closed` messages dropped from a full queue, which its wording
  counts; each end stayed in the `incident closed` log line and `kausa_incident_ends_total`.
- **Script faults**, each fixed in its own commit, with what it measures kept: a bare `wait` that
  waited on the fake endpoint (`bar10`); a fixture whose Pods PodGC failed, so that kausa read one
  ReplicaSet a check instead of four (`bar5-held`); a scraper ended by `pipefail` at its first
  failed scrape; a precondition that waited for a third incident no release writes (`bar1`); a
  `/metrics` comparison of two gauges whose values hang on when the scrape falls (`bar1`); a
  precondition that counted sent messages where kausa takes a Remediation before queuing its
  message (`bar4`); `bar6`'s Deployments passing their 600 s deadline, its endpoint's first-hook
  503 and its onset rate; `D011`'s closing looked for under the wrong name (`bar7`); a wait too
  short for the 290 s watch timeout (`bar8`); a wait for `bar5-held`'s outcomes counted from the
  acceptance, where each check's window runs from its own baseline; and `bar9`'s new term, which
  may be the killed Pod's own container.
- **One fix to kausa**, `6e7b82c`: a 403 in an open watch stream is a refusal. With kube 4.2.1 a
  refused watch, open or resumed, arrives as `WatchFailed`, which `forbidden()` did not take, so
  bar 8's revoked grant closed nothing. `528464a` corrects the comment in `src/run.rs` and adds an
  update to [0013](../adr/0013-namespaced-install-mode.md).
- **The host slept** through one run of `bar5-held` with its lid closed. From then on each run's
  window was checked against the power log, and the host kept awake.

## Decisions

- [0029](../adr/0029-incident-end-report.md), not yet accepted, was reworded where kind showed a
  bar could not hold as written: bar 4's drop times at 32 listed namespaces, the most kausa
  accepts; bar 6's relists against the scenario with `reportEnd` off; bar 5's spacing of the read
  slot's `get`s by kausa's clock, shown by a paused-time test, with the API server's receipts
  recorded; bar 9's close at the first tick more than 330 s after the last signal.

## Follow-ups

- The Raspberry Pis: every bar on k3s, bar 1's idle memory and bar 6 there.
- Bar 3 in kind: no run filled the fact queue.
- Bar 9 with the other Pod taking the term over.
