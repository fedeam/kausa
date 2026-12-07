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
