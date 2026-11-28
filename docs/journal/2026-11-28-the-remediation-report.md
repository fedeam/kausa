# 2026-11-28 — The remediation report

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
