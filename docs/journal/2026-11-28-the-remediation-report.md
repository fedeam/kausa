# 2026-11-28 — The remediation report and the incident measurements

## Request

Make the remediation report of [0028. Publish each incident as an immutable Incident that only
kausa writes, and report by webhook what kurita proposed for it, both off by
default](../adr/0028-incident-resource-and-remediation-report.md) (point 6) something a user can
turn on, in the binary and in the chart, without changing anything with the defaults, and
document it.

## What was done

- **The switch**: `--report-remediations` and the chart's `incidents.reportRemediations`, false
  by default. The flag needs `--incidents` and `--notify-url-file` and is a usage error with
  `--dry-run`; the chart refuses the same values, and a value that is not a boolean, in
  `kausa.validate`, naming the value. One helper, `kausa.reportsRemediations`, gives the argument
  and the rule, so the switch is never on in the values and off in the Pod.
- **The watch** (`src/remediations.rs`): `list` and `watch` of `remediations` in
  `kurita.fedeam.com/v1alpha1`, cluster-wide or one per namespace, in pages of 50, only with the
  switch and only while the term holds. Each object is reduced as it is read to the fields the
  parse needs, each a string of at most 253 bytes, and nothing of it is stored. Delete events are
  ignored; a relist evaluates every record again, and the table's mark keeps each Incident to one
  message. The watch is not one `/readyz` waits for and counts nothing in the `kausa_watch_*`
  counters. A failed list (`404`, `403` or any other) is logged as `remediation source missing` at
  most once an hour, sets `kausa_remediation_source_ready` to 0, and is retried after a wait of 1
  second doubling to 30, reset by an object.
- **Per record**: `remediation::check`, then `enqueue_low`, and `mark_reported` only when the
  message is queued; an ignored record counts its reason and writes a `remediation ignored` line,
  at most once a minute per reason.
- **Delivery**: the notify loop takes a `remediation` message only when no `detected` or
  `explained` message waits, and counts its outcomes in `kausa_remediation_notifications_total`.
  The `cfg(test)` gates of the parts written before the watch are gone.
- **Metrics**, rendered only with the switch, after the Incidents' counters:
  `kausa_remediations_ignored_total{reason}`, `kausa_remediation_notifications_total{outcome}`
  and `kausa_remediation_source_ready`.
- **The defaults are pinned**: the start exposition (`tests/golden/metrics-start.prom`), the
  default chart renders of both scopes (`tests/golden/chart-default-*.yaml`), a render with the
  value `false` equal to one without the key, and a test in `src/run.rs` that leads a term against
  a fake API server with the report off, incidents on and off, and checks that no request names
  `remediations` and no metric names a remediation.
- **The kind cases** of the report are written in `tests/e2e/run.sh`, against
  `tests/e2e/fixtures/kurita-remediation-crd.yaml`, which this change does not write: the suite
  fails, naming the file, while it is missing. **They have never run**: no cluster and no Docker
  were used in this session, nor the image build (`docker build --target ci .`).
- **The documentation**: [Data sent in notifications](../reference/data-sent-in-notifications.md)
  (the `remediation` message, its fields and sources, and the table of the actions kausa reports,
  each pinned by a unit test), [Send notifications to a
  webhook](../how-to/send-notifications.md), [Alerts](../reference/alerts.md),
  [Rules](../reference/rules.md), [Command line and log format](../reference/command-line.md),
  [Helm chart](../reference/helm-chart.md), [Permissions](../reference/permissions.md),
  [Incident resource](../reference/incident-resource.md), the [Security
  policy](../../SECURITY.md), invariants 5 and 11 of [ARCHITECTURE.md](../../ARCHITECTURE.md), the
  README's design principle, [Architecture](../explanation/architecture.md), the front page,
  `AGENTS.md` and the changelog.
- **0028's line references** to `src/notify.rs`, `src/notification.rs`, `src/run.rs`,
  `src/incidents.rs` and `charts/kausa/values.yaml` in points 4, 6 and 10 and its costs now point
  at the code they name. 0028 stays `proposed`.

## Decisions

- None new: everything follows 0028. Where it is silent, the reading taken:
  `kausa_remediation_source_ready` is one series with no label, 0 at the start of each term, at its
  end and after a failed list, and 1 once every watch of the term (the cluster's, or one per
  namespace) has listed since its last failure; the retry wait is 1 second doubling to 30;
  `remediation source missing` names one of four fixed reasons and never an error's text; the three
  metrics come after the Incidents' counters; the usage errors come after the Incidents' and before
  the notifications'; the chart's rule comes after the `incidents` rule and the argument right after
  the `--incident-days` value.

## Follow-ups

- Add the fixture `tests/e2e/fixtures/kurita-remediation-crd.yaml`, kurita's
  CustomResourceDefinition, and run the kind test in both scopes on GitHub Actions before 0028 is
  accepted.

## The incident measurements


### Request

Write the scripts that measure the "Conditions of acceptance" of [0028. Publish each incident as
an immutable Incident that only kausa writes, and report by webhook what kurita proposed for it,
both off by default](../adr/0028-incident-resource-and-remediation-report.md) and probe the API
server answers its "Not verified" section relies on, without running them.

### What was done

- **The scripts**, in `tests/bench/`, with their shared helpers in `bench-lib.sh`:
  - `measure-start.sh --configs`: bar 1, kausa's idle memory with its defaults, with
    `--incidents` and with the remediation report, through a logging `kubectl proxy`;
  - `measure-incidents.sh bar4`: 1,024 failing Deployments among about 10,000 parked Pods, read
    through the API server's audit log (`audit-policy.yaml`) and kausa's counters: the drain
    time, the owner lookup's `get`s and their times, the fact queue's length derived from the
    counters, memory before and after, and the watch counters; `bar4-slow` pads the first 256
    with the largest annotation the API server allows;
  - `measure-incidents.sh bar5`: a sweep of 1,000 Incidents seeded as the admin;
  - `measure-incidents.sh bar8`: more than 500 fingerprints settling within an hour, against a
    fake webhook, with a restart and, with `--refill`, a second one;
  - `measure-cel-cost.sh`: bar 7, both CustomResourceDefinitions against the CEL cost budget;
  - `probe-api.sh`: an ownerReference's `uid` of `x`, an Event's `regarding.uid` of `x`, `..`
    and `?` in a looked-up name with kausa's own token, a ReplicaSet's revisions, and
    `object.kind`'s pattern against a kind `fooBar`;
  - `incidents_summary.py`, which reads a run's files into the bars' figures.
- **Their safety**: the context only from `KAUSA_BENCH_CONTEXT`, checked to be kind by name, by
  `kind get clusters` and by its server unless `--not-kind` is passed; everything in namespaces
  named `bench0028-*`; cleanup on exit, also on failure; no token, kubeconfig or certificate
  printed; `measure-start.sh --configs` refuses an existing Incident CustomResourceDefinition and
  `--not-kind`, since kausa's start sweep lists every Incident, and checks its ports free before
  each start; `probe-api.sh` checks the API server's certificate with the context's certificate
  authority, as data or as a file, or refuses.
- **The documentation**: [Measure the Incident resource and the remediation
  report](../how-to/measure-incidents.md), linked from the front page, from [Set up a development
  environment and run the checks](../how-to/develop.md) and from the ADR's "Conditions of
  acceptance"; a line in the changelog.
- **What was checked**: each script passes `shellcheck -x` and `bash -n`, the Python passes
  `py_compile`, each `--help` runs under macOS's `/bin/bash` 3.2, and the refusals that need no
  cluster were run. **None of the scripts has been run against a cluster**: no cluster and no
  Docker were used, so no figure of the ADR comes from them yet, and no workflow runs them.

### Decisions

- **Bar 4's figure**: the table holds 500 entries, so one process cannot make 1,024 Incident
  creates. The bar now reads 1,024 failing workloads; 500 Incident creates, then 524 answered
  `refused{table-full}`, and their 1,024 `Detected` Events in a row. 0028 stays `proposed`.
- **The runs are not committed**: `tests/bench/runs/*-0028-*/` is ignored, since a run holds
  kausa's log and audit lines with the cluster's own names; the figures go to the ADR or a
  research page. The kind configuration goes there too, as it holds the checkout's absolute
  path.

### Follow-ups

- Run every script on a kind cluster kept for the bench, then the Raspberry Pi half of bars 1
  to 4 and bar 7 on the oldest supported k3s, and record the figures in 0028.
- The bullets of "Not verified" with no script, listed in the how-to, stay open.
