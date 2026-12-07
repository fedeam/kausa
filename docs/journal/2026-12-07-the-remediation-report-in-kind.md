# 2026-12-07 — The remediation report in kind, and 0028 on Raspberry Pi

## Request

Add kurita's Remediation CustomResourceDefinition as the end-to-end fixture, run the kind test with
the remediation report's cases for the first time, record the run of 0028's conditions on three
Raspberry Pi 4, and make the baseline of 0028's condition 1 explicit.

## What was done

- **The fixture**: `tests/e2e/fixtures/kurita-remediation-crd.yaml`, the output of kurita's chart
  (the template `charts/kurita/templates/remediation-crd.yaml` at kurita's commit `55d9957`, the
  merge of its chart and its wiring), rendered with the chart's defaults, `--kube-version 1.36.4`
  (the e2e's node image) and `rbac.scope=cluster`, which the chart requires and the
  CustomResourceDefinition does not read: the namespaced render is the same. A header names the
  source and the one command that regenerates it. This closes the follow-up "Add the fixture …"
  of [2026-11-28 — The remediation report and the incident
  measurements](2026-11-28-the-remediation-report.md). kurita's schema file, which
  `src/remediation.rs` copies its rules from at `64d8a35`, is unchanged at `55d9957`.
- **The kind runs**, on the maintainer's machine with the node image `.github/workflows/e2e.yml`
  pins: both scopes and the standby run, then `tests/e2e/upgrade.sh` in both scopes, since it
  shares the changed `cleanup`. All passed after five faults, all in the test, each fixed in its
  own commit, with no check weakened and the fixture untouched:
  - On macOS's `/bin/bash` 3.2, `set -u` takes `"${a[@]}"` of an empty array for an unbound
    variable. `incident_elsewhere`, empty in the cluster scope since 2026-11-25, and the `places`
    copied from it stopped `run.sh` before the Incidents' rows with incidents on.
  - That stop exited 0: bash 3.2 runs the EXIT trap with status 0 after a `set -u` error, so the
    first run read as passed. `run.sh` and `upgrade.sh` now set `FINISHED` before their last line,
    and `cleanup` fails a run that exits 0 without it.
  - The report's `can-i` rows ran before kurita's CustomResourceDefinition was applied. Without
    it, `kubectl auth can-i` cannot resolve `remediations.kurita.fedeam.com` and answers no to
    every row about it, so the grant failed while the rule was in the ClusterRole, and the "never"
    rows about remediations proved nothing. They now run once the CustomResourceDefinition is
    Established.
  - The check that a `remediation ignored` line holds no field of a record allowed `time`, where
    every kausa line has `ts` (`src/log.rs`). It now allows `ts`.
  - One cluster-scope run, at the same code as one that had passed, failed the row that `view`
    lists the crasher's Incident while the Incident was there. The row piped `kubectl`'s output
    into `grep -q`, which exits at its match; a `kubectl` still writing died of SIGPIPE, and
    `pipefail` failed the row. The mechanism was reproduced in bash 3.2 without a cluster; that it
    was this run's cause is inferred. The row now reads the list whole first, as the
    Explanations' row does. No other `kubectl` output in the e2e scripts is piped into `grep -q`.
- **The Pi numbers**: [The Incident resource on Raspberry
  Pi](../research/2026-11-30-incident-resource-on-raspberry-pi.md), bar by bar against 0028's
  wording, with bars 2 and 3 not shown and bar 1's memory held only under a reading.
- **Condition 1**: its `can-i` matrix is now compared with that of `main` after 0027 (`4b85369`).
  The chart's RBAC with incidents off is the same at `4b85369` and at `62cfcce` in both scopes,
  and against v0.6.3 differs only by 0027's rule; the research note quotes the old wording and
  the command.
- [Measure the Incident resource and the remediation report](../how-to/measure-incidents.md)
  points at the fixture where it said the repository did not hold kurita's resource.

## Decisions

- None new. Condition 1's wording names the baseline the run showed; no bar is marked as passed,
  and 0028 stays proposed.

## Follow-ups

- Bars 2 and 3, the backdrop of 10,000 Pods and bar 8 in kind; the cause of the 8 relists of the
  Event watch at idle on the Pis.
- While kurita's CustomResourceDefinition is absent, `incident_rows`' "never" rows about
  remediations answer no whatever the role grants: with incidents on and the report off they are
  checked again with the resource installed, but not before the report's cases.
- [Measure the Incident resource and the remediation report](../how-to/measure-incidents.md)
  still says bar 4 needs kurita "at its pinned version"; 0028 pins none.
- `cargo deny --locked check` and `cargo audit` fail on 2026-12-07 with a `Cargo.lock` this part
  did not change: `serde_json` 1.0.154 has RUSTSEC-2026-0649 and RUSTSEC-2026-0650, published on
  2026-12-06 and fixed in 1.0.157, and `pin-project-lite` 0.2.17 is yanked. kausa parses the
  model's answers with `serde_json`, so the bump is a change of its own, ahead of this one.

## Later the same day: 0028's conditions in kind

### Request

Run the kind half of 0028's conditions of acceptance at `0b65ebb`, with the node image
`.github/workflows/e2e.yml` pins, and record it bar by bar, without changing kausa or the ADR.

### What was done

- **The runs**: bar 1 against v0.6.3 and `4b85369`, bars 4, 5 and 7, and bar 8 with `--refill`,
  each on a fresh kind cluster, and the unit tests of bars 2 and 3. [The Incident resource in
  kind](../research/2026-12-07-incident-resource-in-kind.md) holds the numbers, a probe of where
  bar 1's memory goes, and what was not measured.
- **Three faults of the measurement scripts**, each fixed in its own commit, with no measurement
  weakened:
  - Helm 3.16 renders for Kubernetes 1.31 unless told otherwise, and the chart requires 1.32, so
    `measure-start.sh` and `measure-cel-cost.sh` stopped before their first round. They now
    render the Incident CustomResourceDefinition for the API server's version (`94b690d`).
  - Bar 4's parked Deployments kept the default `progressDeadlineSeconds` of 600, and creating
    10,000 Pods took longer: 23 of them reported `ProgressDeadlineExceeded`, kausa's `D014`, and
    took Incident slots, so the first run exited 0 without measuring the bar. They now wait 7,200
    s (`63748af`), and bar 4 ran again.
  - Bar 8's second phase ends more than an hour after restart 1, so the restarted process's
    hourly sweep brought 1,000 Incidents back to 500 before restart 2, whose sweep deleted none.
    The summary said only that restart 2's sweep logged nothing; it now prints that hourly sweep
    (`9224362`). The run was not repeated: its log holds the line.

### Decisions

- None new. Bar 1 is recorded as not held by its wording; no bar is marked as passed, and 0028
  stays proposed.

### Follow-ups

- Bar 1 is not held as worded, and what follows from it is the maintainer's decision; that the
  difference is the binary's mapped code on Linux too is a hypothesis.
- Bars 2 and 3 are not shown in kind: no run filled the fact queue, and the memory beside the
  full table is an upper bound above 0.5 MiB.
- kurita's half of bar 4 is not read: the script installs no kurita.
- [Measure the Incident resource and the remediation report](../how-to/measure-incidents.md) still
  says restart 2's sweep is bar 8's, which its defaults do not allow.
- The relist of the Event watch at idle, once in bar 4, as on the Pis.
