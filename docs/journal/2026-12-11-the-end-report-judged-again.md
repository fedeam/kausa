# 2026-12-11 — The end report judged again

## Request

Judge 0029's kind runs again with the summaries' last fixes, give each bar whose run cannot show
its premise an `UNMET` verdict instead of a pass or a fail, and run bars 5, 6 and 9 again with
the fixed scripts, one at a time.

## What was done

- **The summaries**, each fix to `tests/bench/` its own commit: bar 1 compares
  `kausa_owner_cache_entries` (`7da311f`); bar 6 counts a relist as a `410`'s only in a phase with
  no logged watch error (`6afb882`), checks that the 500 closings come within one minute
  (`cee4b1f`), and judges that minute only with the signals' `last_seen` within 55 s
  (`15048e2`); bar 5 judges its one tick from the audit log, with the creates' completion times
  (`d05a8de`, `d101ed4`); bar 9 kills the leader only once its metrics show the Remediation's
  message sent and no outcome, and leaves the bar unmet without that evidence (`3555970`,
  `9074e8b`, `8eae097`). Bar 6's scenario scales its four namespaces at once (`fa2f428`).
- **Bars 3 and 4's computed bounds** read each allocation's slot from musl 1.2.5's source, the
  allocator of the image, in [The end report in
  kind](../research/2026-12-10-incident-end-report-in-kind.md) and in the comments of
  `src/report.rs` and `src/outcome.rs` (`1a746b4`, `19b0261`): bar 3 at 2,011,136 B against
  2,097,152, bar 4 at 502,208 B against 524,288. Both stay held as computed, not measured.
- **The first runs judged again:** bar 5's lack the creates' completion times, bar 6's signals
  ended 95 s apart, and bar 9's has no evidence that the killed leader had accepted its
  Remediation; all three unmet.
- **Bars 5, 6 and 9 run again** in kind from a clone at `19b0261` with the image of the final
  runs (`src/` differs only in comments), the chart's default CPU limit, the host awake through
  each run's window by the power log. A first attempt, from a tree with no `.git`, stopped in
  33 s before measuring anything.
  - **Bar 5 held** (exit 0, 2,603 s): the creates completed 2.716 s before kausa's first `get` of
    `replicasets`, 0.302 s after the first tick start after the last create; 500 ReplicaSets got;
    at most 16 `get`s in any 5 s; the longest tick 0.4127 s, under the chart's CPU limit of 200m.
  - **Bar 6 unmet** (exit 1, 5,143 s): with the namespaces scaled at once the signals' `last_seen`
    still spread over 85 s, each namespace's over about the same 85 s, against 55. Every other
    clause held: 0 relists, no watch error or restart, 404 of 500 `closed` messages dropped from
    the full queue of 16 and counted, each end in the log and the metrics.
  - **Bar 9 held** (exit 0, 550 s): the kill came once the leader's metrics showed 1
    `remediation` notification sent and no outcome, and no end came for that Incident; the new
    Incident closed 330.001 s after its last signal, at the first tick past 330 s. The killed
    container came back and led the new term, so the takeover by the other Pod was not exercised.

## Decisions

- [0029](../adr/0029-incident-end-report.md), not yet accepted, was reworded for bar 6's relists
  (`5defc9f`). The premises the summaries now check, bar 6's 55 s among them, are in [Measure the
  end report](../how-to/measure-ends.md), not in the ADR.
- A bar whose run cannot show its premise prints `UNMET` and exits 1. It is neither a pass nor a
  failure of kausa.

## Follow-ups

- Bar 6's minute in kind: neither scenario ended the 500 signals within 55 s; a hypothesis is the
  pace at which the cluster deletes the Pods, about 6 a second.
- The Raspberry Pis: every bar on k3s, bar 1's idle memory and bar 6 there.
- Bar 9 with the other Pod taking the term over.
- Bar 3 in kind: no run filled the fact queue.
