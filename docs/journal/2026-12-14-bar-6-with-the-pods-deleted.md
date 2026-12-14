# 2026-12-14 — Bar 6 with the Pods deleted

## Request

Keep bar 6's premise of 0029 and change how its scenario ends the signals, so that the cluster's
pace of deleting Pods is out of the way, then run bar 6 again in kind.

## What was done

- **The scenario** (`9dad137`): in the four namespaces at once, the Deployments are scaled to 0,
  then their ReplicaSets, then each namespace's Pods are deleted in one `deletecollection`, and
  the phase waits up to 300 s for none to be left. The ReplicaSets are scaled after their
  Deployments so that none recreates a Pod after the deletion. The cluster's flags are unchanged.
  The scripts have no shell tests; `shellcheck` is clean.
- **A first run**, at `9dad137`, stopped in the phase with `reportEnd` off, short of 500 Incidents
  after 40 minutes, before the new step ran. The host had not slept, by the power log; its
  5-minute load was about 94 from other work, so the run was not repeated until it stayed under
  12. kausa's log was lost with the uninstall.
- **kausa's log on an early exit** (`8538538`, `7d87cbd`): every install registers a cleanup that,
  on a failing exit, saves kausa's log to `kausa-at-exit.log` in the run's directory before the
  uninstall.
- **Bar 6 held** at `7d87cbd` (exit 0, 5,210 s), with the image of the 2026-12-11 runs and a
  fresh cluster, the host awake through the run by the power log. The signals' `last_seen` spread
  over 50.000 s, within the premise's 55, each namespace's over the same 50; the last `incident
  closed` line came 45.005 s after the first, against 60. Every other clause held: 0 relists, no
  watch error or restart, 439 of 500 `closed` messages dropped from the full queue and counted,
  500 `detected` messages in each phase. [The end report in
  kind](../research/2026-12-10-incident-end-report-in-kind.md) and [Measure the end
  report](../how-to/measure-ends.md) record it.
- **The host's load during the run:** its 1-minute load went over 30 from other work, up to 52.8,
  from about 21 to 48 minutes into the run, at the end of the phase with `reportEnd` off and the
  start of the one with it on, and was 12 to 15 from the scale-down to the last closing. That
  this load did not change the verdict is a hypothesis.

## Decisions

- No new ADR. The premise of bar 6, the signals within 55 s, stays as [Measure the end
  report](../how-to/measure-ends.md) words it; only the scenario that meets it changed.

## Follow-ups

- The Raspberry Pis: every bar on k3s, bar 1's idle memory and bar 6 there, with this scenario.
- Bar 9 with the other Pod taking the term over; the bar does not require it.
- Bar 3 in kind: no run filled the fact queue.
