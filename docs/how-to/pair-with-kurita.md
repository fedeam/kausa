# Pair kausa with kurita

How to run kausa next to kurita, so that kurita proposes a remediation for each Incident kausa
writes and kausa posts to your webhook what kurita proposed, how to see it working, and how to turn
it off.

kausa detects failing workloads and, with `incidents.enabled`, writes each settled incident as an
immutable Incident in its namespace ([Incident resource](../reference/incident-resource.md)); with
notifications on, it posts each one to one webhook. [kurita](https://github.com/fedeam/kurita), a
separate project, reads those Incidents, checks each failure again on the live objects, and records
what it proposes, from a closed list of actions, in an immutable Remediation of its own; kurita
v0.1 only proposes and changes no workload. With `incidents.reportRemediations`, kausa reads
kurita's Remediations and posts one `remediation` message per Incident; it never acts on one.
kausa's half of the contract between the two is [0028. Publish each incident as an immutable
Incident that only kausa writes, and report by webhook what kurita proposed for it, both off by
default](../adr/0028-incident-resource-and-remediation-report.md), and kurita's half is its [0008.
Read kausa's incidents from an immutable Incident that only kausa writes, and record every outcome
in an immutable Remediation that only kurita writes, whose create is the
claim](https://github.com/fedeam/kurita/blob/main/docs/adr/0008-contract-with-kausa.md); both were
accepted on 2026-12-07. [0029. Report when kausa stopped seeing an incident's failure, and whether
the change of a proposed action was observed, never that the incident was resolved, off by
default](../adr/0029-incident-end-report.md) adds the optional end report, which reads kurita's
record too.

Status as of 2026-12-21: kausa's Incidents, the remediation report and the end report are in
v0.7.0 (2026-12-14), all off by default, and v0.7.0 is the minimum for any of them. kurita v0.1.0
was released on 2026-12-21. The tested combination is kausa's release v0.7.0 with kurita at
`cc78839`, the branch of kurita's pull request #24, merged as `95c16d4` with the same `src/` and
`charts/`: kurita's end-to-end tests with kausa, run by hand in kind (node image
`kindest/node:v1.36.4`), installed kausa v0.7.0 with its Incidents, the remediation report and
`incidents.reportEnd`, and kurita's chart and image built at that commit, and passed in both of
kurita's scopes on 2026-12-14 ([Run the end-to-end tests in
kind](https://github.com/fedeam/kurita/blob/main/docs/how-to/run-the-kind-tests.md#with-kausa)).
`cc78839` is before v0.1.0 and before kurita's change of 2026-12-15 (`c440101`) that moved it to
`kube` 5 and `k8s-openapi` 0.29 and its chart's `kubeVersion` to `>=1.33.0-0`. **kurita v0.1.0 as
released has not been run with kausa.** kausa's own kind test checks the report against kurita's
CustomResourceDefinition, not against a running kurita. The commands below were not run as
written: see [Not verified](#not-verified).

## Before you start

- **Kubernetes 1.33 or later.** kurita's chart declares `kubeVersion: ">=1.33.0-0"`. kausa's
  v0.7.0 chart accepts 1.32, and kausa's `main` after v0.7.0 requires 1.33 too (`Unreleased` in
  the [Changelog](../../CHANGELOG.md)).
- **kausa v0.7.0 installed with the chart** and `dryRun` false ([Install kausa with
  Helm](install-with-helm.md)). `CHART` and `VERSION` below are the chart and the release of that
  page's step 1.
- **For the report, notifications on** ([Send notifications to Slack, Telegram or a
  webhook](send-notifications.md)): the chart refuses `incidents.reportRemediations` without
  `incidents.enabled` and `notifications.enabled`, or with `dryRun`. Without a webhook, skip the
  report: leave `--set incidents.reportRemediations=true` out of step 1, or the chart refuses the
  upgrade. kurita still proposes, and you read its Remediations with `kubectl`.
- **The same namespaces for both.** kausa writes an Incident in the namespace of the failing
  workload, and kurita reads Incidents only in its scope: with kausa's `rbac.scope=namespaced`,
  give kurita `rbac.scope=namespaced` with the same `rbac.namespaces`, or give it
  `rbac.scope=cluster`.
- Read [Data sent in notifications](../reference/data-sent-in-notifications.md): a `remediation`
  message leaves the cluster with the real names of the namespace and the workload, as the other
  messages do.

## Steps

1. **Turn on kausa's Incidents and the report**, keeping your other values:

   ```sh
   helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values \
     --set incidents.enabled=true --set incidents.reportRemediations=true
   ```

   `incidents.enabled` installs the CustomResourceDefinition `incidents.kausa.fedeam.com`, which
   kurita needs, unless `incidents.installCRD=false` ([Keep the
   Incidents](install-with-helm.md#keep-the-incidents)). `incidents.reportRemediations` adds
   `list` and `watch` on kurita's `remediations.kurita.fedeam.com` to kausa's role and installs no
   CustomResourceDefinition: kurita does. Until kurita is installed, kausa stays Ready, logs
   `remediation source missing` at most once an hour and keeps `kausa_remediation_source_ready` at
   0 ([Report kurita's remediations](send-notifications.md#report-kuritas-remediations)). Both
   values are `false` by default ([Helm chart](../reference/helm-chart.md)).

2. **Install kurita** v0.1.0 in the scope chosen under [Before you start](#before-you-start), as
   [Install kurita with
   Helm](https://github.com/fedeam/kurita/blob/main/docs/how-to/install-with-helm.md) describes.
   `rbac.scope` has no default there either. In every namespace of the cluster:

   ```sh
   helm install kurita oci://ghcr.io/fedeam/charts/kurita --version 0.1.0 \
     -n kurita --create-namespace --set rbac.scope=cluster
   ```

   kurita's chart installs `remediations.kurita.fedeam.com`. kausa's watch then starts with no
   restart, and `kausa_remediation_source_ready` goes to 1. kurita's page also verifies the
   release by digest before you trust it.

3. **Optionally, report the end of each Incident** and whether the change of kurita's proposed
   action was seen:

   ```sh
   helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values \
     --set incidents.reportEnd=true --set incidents.outcomeWindowMinutes=60
   ```

   `incidents.reportEnd` is `false` by default and `incidents.outcomeWindowMinutes` 60, from 20 to
   360 ([Report when kausa stopped seeing an
   incident](send-notifications.md#report-when-kausa-stopped-seeing-an-incident)).

## Check that it works

Wait for a workload to fail, or make one fail in a test namespace that both scopes cover.

1. **kausa's Incident**, one per settled incident, named `kausa.<fingerprint>.<first-seen Unix
   seconds>`:

   ```sh
   kubectl get incidents -A
   ```

2. **kurita's Remediation**, in the same namespace, named like the Incident with `kurita.` in place
   of `kausa.`, one per Incident. A proposal that spends kurita's budget also has a `Proposed`
   Event on its target ([The `Proposed`
   Event](https://github.com/fedeam/kurita/blob/main/docs/reference/proposed-event.md)):

   ```sh
   kubectl get remediations -A
   ```

   `kurita_incident_source_ready` is 1 while kausa's Incident resource is installed and listed
   ([Metrics and
   logs](https://github.com/fedeam/kurita/blob/main/docs/reference/metrics-and-logs.md)).

3. **kausa's report** of the proposal, at the webhook: one `remediation` message per Incident. In
   the `json` body, `type` is `remediation`, `detection`, `object` and `fingerprint` are the
   Incident's from kausa's own memory, and `remediation` holds kurita's `action` and `time` (the
   Remediation's `spec.action` and `spec.proposedAt`) and `result`, always `proposed`, kausa's fixed
   word, since kurita only proposes. In `slack` and `telegram`, one line:

   ```text
   kausa: kurita proposed raise-memory-limit for out of memory (D003) in shop, Deployment web
   ```

   A Remediation with the action `none` (kurita found nothing to propose) is not sent. The
   counters:

   ```sh
   kubectl get --raw /api/v1/namespaces/kausa/services/kausa-metrics:9090/proxy/metrics |
     grep kausa_remediation
   ```

   `kausa_remediation_notifications_total{outcome="sent"}` counts the messages the webhook took,
   and `kausa_remediations_ignored_total{reason}` the Remediations kausa checked and did not send
   ([The `remediation`
   message](../reference/data-sent-in-notifications.md#the-remediation-message)).

4. **With the end report**, a `closed` message when kausa stopped seeing the failure, whose
   `remediation.recorded` is `yes` with kurita's action and time, and, for `rollout-undo`,
   `raise-memory-limit` or `set-image-pull-policy`, one `outcome` message that says whether the
   change of kurita's proposed action was seen on the owner's Pods within the window: `observed`,
   `not-observed`, `no-pods`, `not-checkable` or `source-lost`. Neither says that the failure is
   resolved, nor who made the change ([The `closed` and `outcome`
   messages](../reference/data-sent-in-notifications.md#the-closed-and-outcome-messages)).

If kurita has a Remediation and kausa sent nothing for it:

- **`incident-unknown`** in `kausa_remediations_ignored_total`: kausa reports only the Incidents
  the running process created, at most 500, each kept at least 6 hours. After a restart or a
  takeover, earlier Incidents are not reported.
- **No Remediation at all** for an Incident: kurita sets aside an Incident 6 hours old or more
  (`too-old`), any Incident while it counts 500 Remediations or more (`at-cap`), and one its parse
  refuses (`version`, `metadata`, `schema`, `vocabulary`, `name` or `rule`), or one over the
  source's size cap (`too-large`), each counted in `kurita_incidents_ignored_total{reason}`.

## Turn it off

1. **Stop the report**, and the end report's outcome check with it:

   ```sh
   helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values \
     --set incidents.reportRemediations=false
   ```

   kausa then reads no Remediation and removes its rule on them.

2. **Uninstall kurita.** It deletes the CustomResourceDefinition `remediations.kurita.fedeam.com`
   and every Remediation in the cluster; export them first if you want to keep them:

   ```sh
   kubectl get remediations -A -o yaml > remediations.yaml
   helm uninstall kurita -n kurita
   ```

   kausa's Incidents stay. If the report is still on, kausa keeps running, logs `remediation source
   missing` and keeps `kausa_remediation_source_ready` at 0 while it cannot list Remediations.

3. **Optionally, turn kausa's Incidents off.** It deletes the CustomResourceDefinition
   `incidents.kausa.fedeam.com` and every Incident in the cluster. The chart refuses
   `incidents.reportRemediations` and `incidents.reportEnd` without `incidents.enabled`, so turn
   them off in the same upgrade:

   ```sh
   helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values \
     --set incidents.enabled=false --set incidents.reportRemediations=false \
     --set incidents.reportEnd=false
   ```

   A kurita still installed then has no Incidents to read: `kurita_incident_source_ready` is 1
   only while kausa's Incident resource is installed and listed. Uninstall it first.

## Not verified

- **kurita v0.1.0 with kausa.** The run with kausa used kurita at `cc78839`, before
  v0.1.0 and its move to `kube` 5 and Kubernetes 1.33; the released chart and image have not run
  next to any kausa release.
- **The commands on this page, as written.** They are taken from [Install kausa with
  Helm](install-with-helm.md), [Send notifications to Slack, Telegram or a
  webhook](send-notifications.md) and kurita's [Install kurita with
  Helm](https://github.com/fedeam/kurita/blob/main/docs/how-to/install-with-helm.md), which says
  that kurita's published chart and its commands were not run from the registry when it was
  written. The run above installed both from images loaded into kind.
- **A kausa release after v0.7.0 with kurita.** Not tested. kurita v0.1.0 reads the Incident
  schema and fact reasons of kausa v0.7.0; it refuses an Incident with a fact reason kausa adds
  later, as `vocabulary`, kurita's [Reading
  incidents](https://github.com/fedeam/kurita/blob/main/docs/reference/reading-incidents.md),
  "Not verified".
- **Every detection.** kurita's tests saw kausa's Incidents for `D001`, `D002` and `D008` only.
