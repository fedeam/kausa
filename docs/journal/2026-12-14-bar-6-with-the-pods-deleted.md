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

## Later the same day: 0029 on the Raspberry Pis, and its acceptance

### Request

Record the Pi half of 0029's conditions, bar 6 there as the owner decided, and accept 0029.

### What was done

- **The Pi runs** (`98ae1dd`, k3s): bar 1 from 2026-12-11, bar 2 three times, bar 6 in run 6,
  the only run of the day that did not stop, and the `404` metadata `get` under load in runs 3, 5
  and 6 and settled in run 6. Runs 3 and 5 stopped
  on a storage driver's Pod restarting and on a fourth node joining the cluster, and run 4 did
  not start; each stop is the procedure's own, not a failure of kausa. [The end report on the
  Raspberry Pis](../research/2026-12-14-incident-end-report-on-the-pis.md) records them.
- **Bar 6 on the Pis:** every clause held, with 4 relists in each phase, 96 `closed` received
  and 404 dropped, and 108 `detected` sent in each phase. Two premises of [Measure the end
  report](../how-to/measure-ends.md) were unmet: 393 `detected` dropped by the full queue in each
  phase, and the closings 80.0 s apart. The scenario was the one before the Pods were deleted.
- **The fourth node:** not a Raspberry Pi 4 Model B; every kausa Pod of run 6 ran on it. Bars 1
  and 2's figures come from runs with the three Pi 4 Model B only.
- **0029 accepted on 2026-12-14**, with the state of each item of its "Not verified", and an
  `Update 2026-12-14` line in 0015, 0026, 0027 and 0028; the pages that said "proposed" now say
  accepted and not released.

### Decisions

- Bar 6 on the Pis is accepted on its clauses, with both premises written down; "within one
  minute" is shown in kind and not on the Pis. Recorded under bar 6 in
  [0029](../adr/0029-incident-end-report.md), with the fourth node in its "Conditions of
  acceptance".
- This day's Pi work is a section of this day's entry, not a second entry for the day.

### Follow-ups

- Bar 6 on the Pis with the scenario that deletes the Pods (`9dad137`) and no `detected` message
  dropped, on the three Pi 4 Model B, if "within one minute" is wanted there.
- `measure-ends.sh` on a context that is not kind.
- The items of 0029's "Not verified" left open.

## Later the same day: release v0.7.0

### Request

Cut v0.7.0 once 0029 was accepted, as [Maintain the repository](../how-to/maintain.md) ("Cut a
release") describes.

### What was done

- Since v0.6.3, on `main`:
  - [#129](https://github.com/fedeam/kausa/pull/129): the `Detected` Event and the webhook's `v2`
    schema (0027), breaking for `json` receivers;
  - [#133](https://github.com/fedeam/kausa/pull/133): the Incident resource and the remediation
    report (0028);
  - [#137](https://github.com/fedeam/kausa/pull/137): the end report (0029);
  - [#122](https://github.com/fedeam/kausa/pull/122): the upgrade test pinned to v0.6.3;
  - [#132](https://github.com/fedeam/kausa/pull/132): owner names checked and Pods counted by
    namespace;
  - dependencies: [#127](https://github.com/fedeam/kausa/pull/127),
    [#134](https://github.com/fedeam/kausa/pull/134) and
    [#135](https://github.com/fedeam/kausa/pull/135) for advisories, and
    [#138](https://github.com/fedeam/kausa/pull/138) for a yanked `serde`;
  - docs: [#126](https://github.com/fedeam/kausa/pull/126),
    [#128](https://github.com/fedeam/kausa/pull/128),
    [#130](https://github.com/fedeam/kausa/pull/130),
    [#131](https://github.com/fedeam/kausa/pull/131)
    and [#139](https://github.com/fedeam/kausa/pull/139).
- [#140](https://github.com/fedeam/kausa/pull/140): version 0.7.0 in `Cargo.toml`, `Cargo.lock`
  and the chart, the changelog's Unreleased entries under `[0.7.0] - 2026-12-14`, and every
  living page that said "not yet released" or "since the release after v0.6.3" for one of those
  entries now says v0.7.0. ADRs, research notes and journal entries kept their text.

### Decisions

- 0.7.0 and not 0.6.4: the notification schema is `v2`, which breaks `json` receivers.

### After the tag

- **Release:** the tag `v0.7.0` is on `fef1e3a`, the merge of #140. The Release workflow passed
  from 23:16 to 23:22 UTC, its `artifacthub` job included.
- **Verification:** every command of the v0.7.0 notes passed on 2026-12-14, except `helm install`,
  which was not run. With no login: the `cosign` block (image signature and provenance, both
  SBOMs, chart signature and provenance), `cosign verify-blob` of `SHA256SUMS`, and an anonymous
  `helm pull` of the OCI chart that matched it. Logged in: the five `gh attestation verify`
  commands. The registry served the index of `ghcr.io/fedeam/kausa:0.7.0` without a login.
- **Upgrade:** the `upgrade` jobs of #140 upgraded the v0.6.3 release to the code of v0.7.0, in
  the cluster and the namespaced modes.
- **Artifact Hub:** at 23:25 UTC it still listed 0.6.3; it picks up a new OCI version when it next
  processes the repository.
- **Next:** `tests/e2e/upgrade-from.txt` pins v0.7.0.

### Follow-ups

- The reference's status line names the `--notify-*` flags as v0.3.0's, but
  `--notify-max-per-hour` came with v0.7.0; fixed in the pull request that pins the upgrade test.
