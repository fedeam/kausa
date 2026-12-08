# Helm chart

The values of the chart in `charts/kausa`, what each one turns into, and the objects it creates.

Status as of 2026-11-04: the chart exists and is checked by `helm lint` and renders in CI, by a
server-side dry run against Kubernetes v1.36 (k3s), by one install in dry-run on that cluster
(admitted under the restricted Pod Security Standard), and by the kind test, which installs it
with an endpoint in each `rbac.scope` (both passed on 2026-10-28 on the maintainer's machine).
Since v0.1.0 (2026-10-28) each release attaches the packaged chart to its GitHub release and
publishes the image it uses by default, and the v0.1.0 chart was installed in dry-run in kind with
that image ([Install kausa with Helm](../how-to/install-with-helm.md)). Since v0.6.0 (2026-11-04)
the chart is also published at `oci://ghcr.io/fedeam/charts/kausa`, and it
carries a `README.md` (Artifact Hub's package page and `helm show readme`), its maintainer and
Artifact Hub's annotations in `Chart.yaml`, none of which changes a render ([0023. Publish the
chart as a signed OCI artifact at `oci://ghcr.io/fedeam/charts/kausa`, list it on Artifact Hub,
and attest a CycloneDX SBOM of an auditable binary to each
image](../adr/0023-oci-chart-and-sbom.md)). `rbac.scope` and
`rbac.namespaces` are in the chart since v0.3.0 (2026-10-29): the v0.2.0 and v0.1.0
charts have neither and always create the ClusterRole. The `history` values, the Explanation
CustomResourceDefinition and its reader role came with v0.3.0 too, and the kind test installs
them in both scopes. So did the `notifications` values, which the kind test installs in the
`json` format in both scopes. The `rollouts` value, the Deployment watch for stalled rollouts
(`D014`), came with v0.4.0 (2026-10-30) and is checked by the renders and the kind test in both
scopes ([0018. Explain a Deployment past its progress deadline (`D014`) from a Deployment watch
that is on by default, and add nothing for StatefulSets or
DaemonSets](../adr/0018-stuck-rollouts.md)). The `replicaCount` value, a standby replica behind a
Lease, came with v0.4.0 too and is checked by the renders in both scopes; its kind
test (namespaced, two replicas) runs on GitHub Actions ([0019. Offer an optional standby replica that takes over through a chart-created Lease, elected by
kausa's own code](../adr/0019-high-availability.md)). Why it is built this way: [0010. Ship a static binary
on distroless, with a Helm chart, built in CI and not published
yet](../adr/0010-packaging.md), [0012. Release from a tag: a signed image on GHCR and the
chart on the GitHub release](../adr/0012-releases.md) and [0013. Offer a namespaced install mode:
one watch pair and one Role per listed namespace, and nothing
cluster-wide](../adr/0013-namespaced-install-mode.md) and [0014. Keep each incident's full
explanations in a namespaced Explanation resource, off by default](../adr/0014-explanation-history.md) and [0015. Post each new explanation to one optional webhook, as JSON, Slack or
Telegram](../adr/0015-notifications.md). Since v0.5.0, the values
`model.timeoutSeconds` and `endpointCheck.enabled`, the `helm test` Pod that runs `kausa
check-endpoint` and its NetworkPolicy ([0020. Check the model endpoint on demand with `kausa
check-endpoint` and `helm test`, and hold calls behind a breaker while it
fails](../adr/0020-check-the-endpoint.md)), checked by the renders; the kind test runs `helm
test` in CI. In `main` for the release after v0.6.3 (status as of 2026-11-25), the `incidents`
values, the Incident CustomResourceDefinition and its reader role ([0028. Publish each incident as
an immutable Incident that only kausa writes, and report by webhook what kurita proposed for it,
both off by default](../adr/0028-incident-resource-and-remediation-report.md), accepted on
2026-12-07), checked by the renders; the kind test's cases for them passed in both scopes in CI on
2026-11-25. With the defaults the chart renders byte for byte what it rendered before them, in each
scope ([The Incidents](#the-incidents)). In the code as of 2026-11-28, not released, and run in kind
in both scopes on 2026-12-07, the value `incidents.reportRemediations` (0028's point 6), checked by
the renders; with it `false` or missing the chart renders byte for byte what it rendered before it.
In the code as of 2026-12-07, not released, not run in kind and not measured, the values
`incidents.reportEnd` and `incidents.outcomeWindowMinutes` ([0029. Report when kausa stopped seeing
an incident's failure, and whether the change of a proposed action was observed, never that the
incident was resolved, off by default](../adr/0029-incident-end-report.md), proposed), checked by
the renders; with `reportEnd` `false` or missing the chart renders byte for byte what it rendered
before them.

## Objects

| Object | Name | Notes |
|---|---|---|
| ServiceAccount | the release's full name | `serviceAccount.name` to override |
| ClusterRole and ClusterRoleBinding | the release's full name | Only with `rbac.scope=cluster`. The table in [Permissions](permissions.md); `pods/log` only when kausa explains (an endpoint or `dryRun`) and `logs` is true; `create` and `patch` on Events with `events` true and no `dryRun`, with or without an endpoint (the `Detected` Event of [0027](../adr/0027-fact-statement-for-the-detections.md)); `list` and `watch` on `deployments` only while `rollouts` is on |
| Role and RoleBinding, in each namespace of `rbac.namespaces` | the release's full name | Only with `rbac.scope=namespaced`. The same rules, with the same conditions; the RoleBinding's subject is the ServiceAccount in the release namespace |
| Deployment | the release's full name | `replicaCount` replicas (1 or 2), `Recreate`, the restricted Pod Security settings, a read-only root filesystem, `POD_NAME` from the downward API; with 2, `--leader-lease` and a default pod anti-affinity ([A standby replica](#a-standby-replica)) |
| Lease | `<full name>-leader` | Only with `replicaCount: 2`, in the release namespace, with the chart's labels and `spec: {}`: Helm owns the object, kausa writes its `spec` |
| Role and RoleBinding | `<full name>-leader` | Only with `replicaCount: 2`, in the release namespace, in both `rbac.scope`s: `get` and `patch` on that one Lease, bound to the ServiceAccount ([Permissions](permissions.md#in-kausas-own-namespace-with-two-replicas)) |
| PodDisruptionBudget | the release's full name | Only with `replicaCount: 2`: `maxUnavailable: 1`, `unhealthyPodEvictionPolicy: AlwaysAllow` |
| Service | `<full name>-metrics` | Only with `metrics.enabled` |
| NetworkPolicy | the release's full name | Only with `networkPolicy.enabled` |
| Pod (a `helm test` hook) | `<full name>-endpoint-check` | Only when the endpoint check renders: `endpointCheck.enabled`, `model.endpoint` and not `dryRun`. Created only by `helm test`, never by `helm install` or `helm upgrade`, and left after it ([The endpoint check](#the-endpoint-check)) |
| NetworkPolicy | `<full name>-endpoint-check` | Only when the endpoint check renders and `networkPolicy.enabled`: an ordinary release object, not a hook, that lets the test Pod reach DNS and the model endpoint only |
| CustomResourceDefinition | `explanations.kausa.fedeam.com` | Only while the release writes history (`kausa.writesHistory`) and `history.installCRD` is true. Cluster-scoped, in both `rbac.scope`s. No `helm.sh/resource-policy: keep` ([Explanation resource](explanation-resource.md)) |
| ClusterRole | `<full name>-explanation-reader` | Only with the CustomResourceDefinition and `history.readers.aggregate`: `get`, `list` and `watch` on `explanations`, aggregated to `view` ([Permissions](permissions.md)) |
| CustomResourceDefinition | `incidents.kausa.fedeam.com` | Only while the release creates Incidents (`kausa.writesIncidents`) and `incidents.installCRD` is true. Cluster-scoped, in both `rbac.scope`s. No `helm.sh/resource-policy: keep` ([Incident resource](incident-resource.md)) |
| ClusterRole | `<full name>-incident-reader` | Only with that CustomResourceDefinition and `incidents.readers.aggregate`: `get`, `list` and `watch` on `incidents`, aggregated to `view` ([Permissions](permissions.md#who-reads-the-history-and-the-incidents)) |

The full name is the release name when it contains `kausa`, and `<release>-kausa` otherwise.
Every object is in the release namespace, except the Roles and RoleBindings of `kausa.rules`, which
are in the listed namespaces, and the CustomResourceDefinitions and the reader roles, which are
cluster-scoped. The chart creates no Namespace: each listed one must exist before `helm
install` (a chart that owned them would delete their workloads on `helm uninstall`).

The RBAC objects come from `templates/rbac.yaml`, and their rules from the `kausa.rules` helper in
`templates/_helpers.tpl`, which the ClusterRole and every Role render: a permission added later
goes there only, so that both scopes grant the same. The history's rule (`list`, `create`,
`patch` and `delete` on `explanations` in `kausa.fedeam.com`) is appended after the others, only
while the release writes history, and the Incidents' rule (`create`, `list` and `delete` on
`incidents` in `kausa.fedeam.com`) last, only while the release creates Incidents. The Deployment
watch's rule (`list` and `watch` on `deployments` in `apps`) comes right after the `replicasets`
rule, only while `rollouts` is on; with `rollouts: false` the rules are v0.3.0's, byte for byte. The
one exception is the standby's Role `<full name>-leader` (`templates/leader-election.yaml`), which
is not about the watched namespaces but about kausa's own Lease, and is the same in both scopes.

## Values

| Value | Default | Becomes |
|---|---|---|
| `replicaCount` | `1` | `1`: one replica, as before. `2`: a standby ([A standby replica](#a-standby-replica)): `replicas: 2`, `--leader-lease`, the Lease, its Role and RoleBinding, the PodDisruptionBudget and, while `affinity` is empty, a preferred pod anti-affinity. A missing key (the values of a v0.3 release reused with `--reuse-values`) or `null` means `1`. Scale only through this value |
| `image.repository` | `ghcr.io/fedeam/kausa` | The image, published by each release for linux/amd64 and linux/arm64 |
| `image.tag` | the chart's `appVersion` | |
| `image.digest` | `""` | `repository@digest`, which takes precedence over the tag |
| `image.pullPolicy` | `IfNotPresent` | |
| `imagePullSecrets` | `[]` | |
| `rbac.scope` | none: required | `cluster`: the ClusterRole and ClusterRoleBinding, and no `--namespace`, so kausa watches every namespace. `namespaced`: a Role and a RoleBinding in each namespace of `rbac.namespaces`, nothing cluster-scoped, and one `--namespace` per entry. Set it on every install and upgrade, in a values file or with `--reuse-values` |
| `rbac.namespaces` | `[]` | With `namespaced`: the namespaces kausa watches and is granted, 1 to 32 distinct namespace names, in the order of the `--namespace` arguments. Each must exist before `helm install`. Must be empty with `cluster` |
| `model.endpoint` | `""` | `--endpoint`. Empty, without `dryRun`: kausa writes no explanation; it logs each incident and, with `events`, writes its `Detected` Event |
| `model.name` | `""` | `--model`; required with an endpoint |
| `model.allowHttp` | `false` | `--allow-http`; required for an `http://` endpoint |
| `model.jsonSchema` | `true` | `false` adds `--no-json-schema` |
| `model.apiKey.existingSecret` | `""` | A Secret of yours, mounted read-only at `/var/run/secrets/kausa/api-key` (mode 0440, group 65532) and passed as `--api-key-file` |
| `model.apiKey.key` | `api-key` | The key of that Secret |
| `model.timeoutSeconds` | `120` | `--model-timeout` for kausa (with an endpoint or `dryRun`) and for the test Pod: a call's total timeout in seconds, 10 to 600. A missing key (the values of a v0.4.1 release reused with `--reuse-values`) or `null` means `120`. Above 240, give `helm test` a `--timeout` longer than its 5 minutes: the test Pod's deadline is this value plus 60 seconds |
| `dryRun` | `false` | `--dry-run` |
| `endpointCheck.enabled` | `true` | Render the `helm test` Pod and, with `networkPolicy.enabled`, its NetworkPolicy, only with `model.endpoint` and without `dryRun` ([The endpoint check](#the-endpoint-check)). `true` or `false`; a missing key or map (a v0.4.1 release reused with `--reuse-values`) or `null` means `true`, and `endpointCheck` itself set to anything else (`endpointCheck: false`) is refused |
| `logs` | `true` | `false` adds `--no-logs` and removes `pods/log` |
| `events` | `true` | Write the `Detected` Event of each incident and, with an endpoint, its explanation. `false` adds `--no-events` and removes the Event writes, with or without an endpoint |
| `rollouts` | `true` | Watch Deployments and explain rollouts past their progress deadline (`D014`). `false` adds `--no-rollouts` and removes `list` and `watch` on `deployments` from the ClusterRole or the Roles. Only the value `false` turns it off: a missing value (the values of a v0.3 release reused with `--reuse-values`) or `null` means on. Independent of the endpoint and `dryRun`. No refusal |
| `history.enabled` | `false` | With an endpoint and without `dryRun`: `--history --history-days <days>`, the `explanations` rule, and (with `installCRD`) the CustomResourceDefinition and the reader role. Turning it off, removing the endpoint or setting `dryRun` deletes them, and every Explanation in the cluster |
| `history.days` | `7` | `--history-days`: Explanations older than this many days are deleted, 1 to 30 |
| `history.installCRD` | `true` | Whether this release installs the CustomResourceDefinition and the reader role. `false` when another release or a cluster administrator installs them |
| `history.readers.aggregate` | `true` | The reader role, which lets `view`, `edit` and `admin` read Explanations; `false` leaves it out |
| `incidents.enabled` | `false` | Without `dryRun`, with or without an endpoint: `--incidents --incident-days <days>` (and `--dedup-hours`, the window of their gate, when the endpoint's block does not pass it: without an endpoint, `budget.dedupHours` then sets that window and the `detected` notifications' too, one window by [0028](../adr/0028-incident-resource-and-remediation-report.md)'s point 1), the `incidents` rule, and (with `installCRD`) the CustomResourceDefinition and the reader role ([The Incidents](#the-incidents)). Turning it off or setting `dryRun` deletes them, and every Incident in the cluster |
| `incidents.days` | `1` | `--incident-days`: Incidents created more than this many days ago are deleted, 1 to 30 |
| `incidents.installCRD` | `true` | Whether this release installs the Incident CustomResourceDefinition and its reader role. `false` when another release or a cluster administrator installs them |
| `incidents.readers.aggregate` | `true` | The reader role, which lets `view`, `edit` and `admin` read Incidents; `false` leaves it out |
| `incidents.reportRemediations` | `false` | With `incidents.enabled`, `notifications.enabled` and `dryRun` false (the chart refuses it otherwise): `--report-remediations` after the Incidents' arguments and a rule of `list` and `watch` on `remediations` in `kurita.fedeam.com`, last in `kausa.rules`, in each scope; kausa then posts what kurita proposed for each Incident to the webhook ([0028](../adr/0028-incident-resource-and-remediation-report.md)'s point 6, [Data sent in notifications](data-sent-in-notifications.md)). The chart installs no CustomResourceDefinition for Remediations: kurita does |
| `incidents.reportEnd` | `false` | With `incidents.enabled` and `dryRun` false (the chart refuses it otherwise): `--report-end` after `--report-remediations`, or after the Incidents' arguments without it; kausa then logs when it stopped seeing an Incident's failure and, with notifications, posts it ([0029](../adr/0029-incident-end-report.md)'s point 7, [The `closed` and `outcome` messages](data-sent-in-notifications.md#the-closed-and-outcome-messages)). No rule, object or permission changes |
| `incidents.outcomeWindowMinutes` | `60` | How long, in minutes from 20 to 360, kausa looks for the change of an action kurita proposed. Passed as `--outcome-window-minutes "<n>"` after `--report-end` only while `incidents.reportEnd` and `incidents.reportRemediations` are both on; checked whether they are on or off |
| `notifications.enabled` | `false` | Post each new detection and explanation to one webhook ([Notifications](#notifications)): `--notify-url-file /var/run/secrets/kausa-notify/url --notify-format <format>`, and the Secret volume. With or without `model.endpoint`; not with `dryRun` |
| `notifications.format` | `json` | `--notify-format`: `json`, `slack` or `telegram` |
| `notifications.existingSecret` | `""` | Required when enabled: a Secret of yours in the release namespace that holds the webhook URL, mounted read-only at `/var/run/secrets/kausa-notify/` (mode 0440, group 65532) |
| `notifications.urlKey` | `url` | The key of that Secret that holds the whole URL, mounted as the file `url` |
| `notifications.tokenKey` | `""` | `json` only, optional: the key that holds a bearer token, mounted as the file `token` and passed as `--notify-token-file` |
| `notifications.telegramChatId` | `""` | Required with `telegram`, refused with the others: `--notify-telegram-chat-id`, an integer or `@` and a channel's username |
| `notifications.allowHttp` | `false` | `--notify-allow-http`, for an `http://` webhook in the cluster or on the same private network |
| `notifications.maxPerHour` | `30` | `--notify-max-per-hour`: the most `detected` messages started in any hour, a whole number from 1 to 3600; `explained` messages are bound by the call budget instead. A missing key (the values of an earlier release reused with `--reuse-values`) or `null` leaves the flag out, and kausa's default, 30, applies |
| `settleSeconds` | `60` | `--settle-seconds` |
| `budget.callsPerHour` | `30` | `--max-calls-per-hour`: model calls in any hour, per process. Each start (an install, upgrade, restart or takeover) allows 3 at once, then one every `3600/callsPerHour` seconds, up to `callsPerHour`; incidents wait in the queue for their call |
| `budget.callsPerDay` | `200` | `--max-calls-per-day`: model calls in any 24 hours, per process. For it to hold across restarts, up to the bursts of 3, set `callsPerHour <= callsPerDay / 24` |
| `budget.maxInputTokens` | `6000` | `--max-input-tokens` |
| `budget.dedupHours` | `6` | `--dedup-hours`, a whole number from 0 to 1000000: one window for three things, how long an explanation is reused for a repeated incident, the window of the `detected` notifications and, with `incidents.enabled`, the window of the Incident gate. The chart passes it with an endpoint, with `dryRun` or with `incidents.enabled`; without any of them it has no effect and kausa's default, 6, applies to the `detected` notifications. So turning incidents on without an endpoint makes a `budget.dedupHours` set before apply to the `detected` notifications too |
| `metrics.enabled` | `true` | `--metrics-address <bindAddress>:<port>`, the liveness (`/healthz`) and readiness (`/readyz`) probes, and the Service |
| `metrics.port` | `9090` | |
| `metrics.bindAddress` | `[::]` | IPv4 and IPv6 on Linux (checked in the image on 2026-10-26, also with IPv6 turned off in the container); `0.0.0.0` for nodes booted with `ipv6.disable=1` |
| `metrics.service.type` | `ClusterIP` | |
| `metrics.service.annotations` | `{}` | For example, scrape annotations |
| `serviceAccount.name` | `""` | |
| `serviceAccount.annotations` | `{}` | |
| `resources` | requests `10m` CPU and `32Mi`, limits `200m` and `192Mi` | Room above the 2 MiB and 1m measured on a Raspberry Pi 4 in dry-run ([Memory and CPU on a Raspberry Pi 4](../research/2026-10-26-resource-use-on-a-raspberry-pi.md)) and above the 138.8 MiB peak of 10,000 unschedulable Pods at the largest scheduling record ([Richer context, measured](../research/2026-10-29-richer-context-measured.md)) |
| `networkPolicy.enabled` | `false` | A NetworkPolicy with egress to DNS (port 53), the API server, the model endpoint and, with notifications, the webhook only, and ingress to the metrics port only |
| `networkPolicy.apiServer.cidrs` | `[]` | The API server's addresses; required with the policy |
| `networkPolicy.apiServer.port` | `6443` | |
| `networkPolicy.endpoint.to` | `[]` | NetworkPolicy peers of the model endpoint; required with the policy and an endpoint |
| `networkPolicy.endpoint.ports` | `[]` | Their ports |
| `networkPolicy.notifications.to` | `[]` | NetworkPolicy peers of the webhook; required with the policy and notifications |
| `networkPolicy.notifications.ports` | TCP `443` | Their ports; TCP 443 when missing or empty, never every port |
| `networkPolicy.metricsFrom` | `[]` | Peers allowed to reach the metrics port; empty allows any |
| `podAnnotations`, `podLabels`, `nodeSelector`, `tolerations`, `affinity` | empty | Passed to the Pod |

The chart refuses to render (`helm install`, `helm upgrade` and `helm template` fail with the
reason, and nothing is applied) in these cases, checked in this order, with these messages:

| When | Message |
|---|---|
| `rbac.scope` is empty or missing (the defaults, `--set rbac=null`, `helm upgrade --reset-values`, or a release of the v0.2.0 or v0.1.0 chart upgraded with `--reuse-values`) | `rbac.scope is not set: set rbac.scope=cluster to let kausa read every namespace, or rbac.scope=namespaced with rbac.namespaces` |
| `rbac.scope` is another value | `rbac.scope must be cluster or namespaced, not '<value>'` |
| `namespaced` with an empty list | `rbac.scope=namespaced needs rbac.namespaces: the namespaces kausa may read` |
| `cluster` with a list | `rbac.namespaces is set but rbac.scope is cluster, which grants every namespace: set rbac.scope=namespaced` |
| A name that is not a namespace name (a DNS-1123 label: lowercase letters, digits and `-`, starting and ending with a letter or digit, 1 to 63 characters), the first in list order | `rbac.namespaces: '<name>' is not a namespace name (lowercase letters, digits and '-', at most 63 characters)` |
| A name listed twice, the first repeat | `rbac.namespaces: '<name>' is listed twice` |
| More than 32 names | `rbac.namespaces lists <n> namespaces; kausa watches at most 32 (use rbac.scope=cluster instead)` |
| An endpoint without `model.name` | `model.name is required with model.endpoint` |
| An `http://` endpoint without `model.allowHttp` | `model.endpoint is plain http://: set model.allowHttp=true (only for an endpoint in the cluster or on the same private network)` |
| The NetworkPolicy without the API server's addresses | `networkPolicy.apiServer.cidrs is required with networkPolicy.enabled: without it kausa cannot reach the API server` |
| The NetworkPolicy with an endpoint (outside `dryRun`) and without its peers | `networkPolicy.endpoint.to is required with networkPolicy.enabled and model.endpoint: without it kausa cannot reach the model` |
| `history.days` is not a whole number from 1 to 30, whether the history is on or off (for example `0`, `31`, `abc` or `7.5`) | `history.days must be a whole number of days from 1 to 30, not '<value>'` |
| `incidents.days` is not a whole number from 1 to 30, whether incidents are on or off; a missing key or map is `1` | `incidents.days must be a whole number of days from 1 to 30, not '<value>'` |
| `budget.dedupHours` is not a whole number from 0 to 1000000 (for example `2000000`, `-1`, `abc`, `7.5` or `null`), while the chart passes `--dedup-hours`: with an endpoint, with `dryRun` or with `incidents.enabled`. Otherwise the value is not read | `budget.dedupHours must be a whole number of hours from 0 to 1000000, not '<value>'` |
| `replicaCount` is anything but `1` or `2` (for example `0`, `3`, `two`, `-1` or `1.5`); a missing key or `null` is `1` | `replicaCount must be 1 or 2, not '<value>': a second replica is a standby that takes over through a Lease (docs/adr/0019-high-availability.md)` |
| `model.timeoutSeconds` is not a whole number from 10 to 600, with or without an endpoint (for example `9`, `601`, `abc` or `1.5`); a missing key or `null` is `120` | `model.timeoutSeconds must be a whole number of seconds from 10 to 600, not '<value>'` |
| `endpointCheck.enabled` is anything but `true` or `false` (for example `yes`) | `endpointCheck.enabled must be true or false, not '<value>'` |
| `endpointCheck` is set to anything but a map or `null` (for example `endpointCheck: false` or `--set endpointCheck=false`, meant as off: use `endpointCheck.enabled=false`) | `endpointCheck must be a map with enabled: true or false, not '<value>'` |
| `incidents.reportRemediations` is anything but `true` or `false` (for example `yes`); a missing key or `null` is `false` | `incidents.reportRemediations must be true or false, not '<value>'` |
| `incidents.reportRemediations` with `dryRun` | `incidents.reportRemediations is not used with dryRun: kausa writes no Incident and sends no message` |
| `incidents.reportRemediations` without `incidents.enabled` | `incidents.reportRemediations needs incidents.enabled: a remediation is reported only for an Incident kausa created` |
| `incidents.reportRemediations` without `notifications.enabled` | `incidents.reportRemediations needs notifications.enabled: a remediation is reported only to the webhook` |
| `incidents.reportEnd` is anything but `true` or `false` (for example `yes`, `"true"` or `1`); a missing key or `null` is `false` | `incidents.reportEnd must be true or false, not '<value>'` |
| `incidents.reportEnd` with `dryRun` | `incidents.reportEnd is not used with dryRun: kausa writes no Incident` |
| `incidents.reportEnd` without `incidents.enabled` | `incidents.reportEnd needs incidents.enabled: an end is reported only for an Incident kausa created` |
| `incidents.outcomeWindowMinutes` is not a whole number from 20 to 360, whether the end report is on or off (for example `19`, `361`, `0`, `-1`, `60.5`, `abc`, `1h` or `0060`); a missing key is `60` | `incidents.outcomeWindowMinutes must be a whole number of minutes from 20 to 360, not '<value>'` |
| Notifications without `existingSecret` | `notifications.existingSecret is required with notifications.enabled: the Secret that holds the webhook URL` |
| Notifications with another format | `notifications.format must be json, slack or telegram, not '<value>'` |
| `telegram` without a chat id | `notifications.telegramChatId is required with notifications.format=telegram` |
| A chat id with `json` or `slack` | `notifications.telegramChatId is used only with notifications.format=telegram` |
| `tokenKey` with `slack` or `telegram` | `notifications.tokenKey is used only with notifications.format=json` |
| `notifications.maxPerHour` is not a whole number from 1 to 3600 (for example `0`, `3601`, `abc` or `1.5`) | `notifications.maxPerHour must be a whole number from 1 to 3600, not '<value>'` |
| Notifications with `dryRun` | `notifications.enabled is not used with dryRun: no explanation is written` |
| Notifications and the NetworkPolicy without the webhook's peers | `networkPolicy.notifications.to is required with networkPolicy.enabled and notifications.enabled: without it kausa cannot reach the webhook` |

The checks are in `kausa.validate` (`templates/_helpers.tpl`). `rbac` is read with defaults, so a
missing or null map reaches the first message and never a nil-pointer error.

The notification checks run only with `notifications.enabled`.

## The endpoint check

`helm test <release> -n <namespace> --logs` runs [`kausa
check-endpoint`](command-line.md#kausa-check-endpoint) once in a Pod and prints its one `endpoint
check` line: one request with synthetic data, billed by the provider and outside kausa's budget.
It passes when the line says `"result":"ok"`, and fails otherwise, with the cause and a hint in
the line. It checks the endpoint, the key and the model; it reads nothing from the cluster, and a
pass does not change what the running kausa does (its breaker is its own).

The Pod, `<full name>-endpoint-check` (`templates/tests/endpoint-check.yaml`):

- annotations `helm.sh/hook: test` and `helm.sh/hook-delete-policy: before-hook-creation`, so
  `helm install` and `helm upgrade` never create it and the finished Pod stays, with its log, until
  the next `helm test` replaces it; `helm uninstall` leaves it too (both seen in kind with Helm
  3.16.1 on 2026-11-02). Delete it with `kubectl -n <namespace> delete pod <full
  name>-endpoint-check`;
- labels `app.kubernetes.io/instance`, `app.kubernetes.io/component: endpoint-check`,
  `app.kubernetes.io/version`, `app.kubernetes.io/managed-by` and `helm.sh/chart`, never
  `app.kubernetes.io/name`, `podLabels` or `podAnnotations`: no selector of kausa's (the metrics
  Service, the PodDisruptionBudget, the anti-affinity, kausa's NetworkPolicy) matches it;
- `restartPolicy: Never`, `activeDeadlineSeconds` `model.timeoutSeconds` plus 60 (180 by default);
- no `serviceAccountName` (the namespace's `default`, never kausa's ServiceAccount),
  `automountServiceAccountToken: false` and `enableServiceLinks: false`: no token and no Service
  variables;
- the Deployment's Pod and container security contexts, image, pull policy, `imagePullSecrets`,
  `resources`, `nodeSelector`, `tolerations` and `affinity` (not the standby's anti-affinity); no
  `env`, ports or probes;
- the arguments `check-endpoint --endpoint <model.endpoint> --model <model.name> --model-timeout
  <model.timeoutSeconds>`, plus `--allow-http` with `model.allowHttp`, `--no-json-schema` with
  `model.jsonSchema=false` and `--api-key-file /var/run/secrets/kausa/api-key` with
  `model.apiKey.existingSecret`;
- one volume, only with `model.apiKey.existingSecret`: the API key's Secret, mounted as the
  Deployment mounts it (read-only, one item `api-key`, mode 0440, group 65532). Never the
  notification Secret.

With `networkPolicy.enabled`, the NetworkPolicy `<full name>-endpoint-check` selects the test Pod
by its `instance` and `component` labels, allows no ingress, and allows egress to DNS (UDP and TCP
53) and to `networkPolicy.endpoint.to` on `networkPolicy.endpoint.ports`, rendered exactly as in
kausa's own policy; no API server and no webhook. It is an ordinary object of the release, so it
exists before the test Pod starts and `helm uninstall` deletes it.

`helm test` waits 5 minutes by default; with `model.timeoutSeconds` above 240, pass a longer
`--timeout`. `NOTES.txt` prints the `helm test` and cleanup commands when the Pod renders. How
Argo CD and Flux treat `helm.sh/hook: test` objects is not checked (hypothesis: they skip them); a
release managed by one of them can set `endpointCheck.enabled=false`. Nothing in `kausa.rules`,
`rbac.yaml` or `leader-election.yaml` changes: the test needs no permission.

## Notifications

With `notifications.enabled`, the helper `kausa.notifies` is `true`, and the chart renders:

- **The arguments**, after the history's and before `--metrics-address`, in this order:
  `--notify-url-file /var/run/secrets/kausa-notify/url`, `--notify-format "<format>"`, then
  `--notify-telegram-chat-id "<id>"` with `telegram`, `--notify-token-file
  /var/run/secrets/kausa-notify/token` with a `tokenKey`, `--notify-allow-http` with
  `allowHttp`, and `--notify-max-per-hour "<n>"` with `maxPerHour`. The URL itself is never in the Pod spec.
- **The volume `notify`**: the Secret `existingSecret`, `defaultMode: 0440`, with the item
  `urlKey` as `url` and, with a `tokenKey`, that item as `token`, mounted read-only at
  `/var/run/secrets/kausa-notify` (readable through the Pod's `fsGroup`, 65532). It is never
  optional: a missing Secret or key leaves the Pod in `ContainerCreating` with a `FailedMount`
  event (`secret "<name>" not found`, or `references non-existent secret key: <key>`), not a
  kausa that starts without notifications; once the Secret is fixed, the same Pod starts with no
  restart (seen in kind on 2026-10-29). It shares the `volumes` and `volumeMounts` lists with the
  API key's volume.
- **An egress rule** in the NetworkPolicy, after the model's when there is one (a release without an endpoint has no model rule, and the webhook's is its third), commented `# The notification
  webhook.`: `to` from `networkPolicy.notifications.to`, and always `ports`, from
  `networkPolicy.notifications.ports`, or TCP 443 when they are missing or empty. Unlike
  `networkPolicy.endpoint.ports`, where an empty list leaves the rule without `ports` (every port
  to those peers), an empty list here falls back to 443. A NetworkPolicy cannot select a
  hostname: a hosted receiver needs an `ipBlock`, a CNI with FQDN policies or an egress proxy.
- **A paragraph in `NOTES.txt`** that names the format, the Secret and its `urlKey` (and
  `tokenKey`), and how to find failures: `kausa_notifications_total{outcome="failed"}` and the
  `notification failed` log line, with a `kubectl logs` command.

No RBAC rule changes, in either scope: `kausa.rules` is the same with notifications on or off,
and the ClusterRole and every Role render the same. Notifications need no endpoint: without
one, kausa posts the detections alone.

`notifications` and `networkPolicy.notifications` are read nil-safely (`default dict`): a release
whose stored values have neither (one installed with an earlier chart and upgraded with
`--reuse-values`) renders with notifications off, with no nil-pointer error, and `--reuse-values
--set notifications.enabled=true ...` turns them on, with kausa's own rate limit, because the
stored values have no `maxPerHour`. An unquoted `telegramChatId` in a values file
(`-1001234567890`) reaches the template as a floating-point number; the chart prints it as a whole
number, `"-1001234567890"`, not in exponent notation. Quoting it is clearer.

## A standby replica

With `replicaCount: 2` (off by default), two Pods run and only the one that holds the Lease
`<full name>-leader` watches, explains and writes; the other reads the Lease every 5 seconds and
takes it over once it has seen it unchanged for 30 seconds, or at once after the leader releases
it on a graceful stop ([Architecture](../explanation/architecture.md#failover)). The helper
`kausa.replicas` reads the value with `hasKey`, so a missing key is `1` and a `0` is refused, not
turned into `1`; a number from a values file is a floating-point number, and `2.0` renders as `2`
(Helm v3.16.1, checked by `tests/chart/render.sh`; CI renders with Helm v4.3.1). The chart then
renders:

- **The Deployment**: `replicas: 2`, still `strategy: Recreate` (an upgrade stops both old Pods
  before the new ones start, so two versions never lead in turn), and the arguments
  `--leader-lease "<release namespace>/<full name>-leader"` right before `--settle-seconds`.
  `POD_NAME`, which every Pod already gets from the downward API, is the identity each replica
  holds the Lease with.
- **A preferred pod anti-affinity** while `affinity` is empty: weight 100, topology key
  `kubernetes.io/hostname`, the chart's selector labels, so that the two Pods land on different
  nodes when they can. It is preferred, not required, because a required one leaves the second
  Pod `Pending` on a one-node cluster and makes `helm install --wait` time out (seen in kind on
  2026-10-29). Any `affinity` in the values replaces it entirely, a required anti-affinity
  included.
- **`templates/leader-election.yaml`**: the Lease with `spec: {}`, and the Role and RoleBinding
  `<full name>-leader` with the one rule of [Permissions](permissions.md#in-kausas-own-namespace-with-two-replicas).
  Helm keeps the `spec` kausa wrote across upgrades, recreates a deleted Lease on the next
  upgrade and deletes it on uninstall (seen in kind on 2026-10-29 with Helm v3.16.1). Argo CD
  does not apply it by default: its `resource.exclusions` skip Leases, so create the Lease once by
  hand ([Install with Helm](../how-to/install-with-helm.md), troubleshooting;
  [#79](https://github.com/fedeam/kausa/issues/79)). Going back
  to `1` drops the three objects from the release, so Helm deletes them too (expected from how
  Helm upgrades, not checked in kind).
- **`templates/poddisruptionbudget.yaml`**: `maxUnavailable: 1`, so a drain never evicts both
  Pods, and `unhealthyPodEvictionPolicy: AlwaysAllow`, so a Pod that is not Ready never blocks a
  drain. With one replica there is none: it would block every drain.
- **A paragraph in `NOTES.txt`** that names the Lease, prints `kubectl -n <namespace> get lease
  <full name>-leader -o jsonpath='{.spec.holderIdentity}'` to see the holder, and says that each
  replica keeps its own call budget and that only `replicaCount` should scale kausa.

The Service selects both Pods, so a scrape through it reaches either one; [Install kausa with
Helm](../how-to/install-with-helm.md#run-a-standby-replica) shows how to scrape each Pod. The
NetworkPolicy, the probes, the ServiceAccount and the RBAC of `kausa.rules` do not change, and
with `1` (or no key) the chart renders byte for byte what it rendered before the value existed.

`kubectl scale` bypasses all of this: on a release with `replicaCount: 1` it runs Pods without
`--leader-lease`, each of which acts, and on one with `2` the next `helm upgrade` puts the count
back.

## The history

Three helpers in `templates/_helpers.tpl` decide what the history renders:

| Helper | Gives `true` when | Renders |
|---|---|---|
| `kausa.writesHistory` | `history.enabled`, `model.endpoint` set, and `dryRun` false | `--history --history-days "<days>"` in the Deployment's arguments (after the `--no-events` position), the `explanations` rule in `kausa.rules`, and the history lines of `NOTES.txt` |
| `kausa.historyDays` | (gives the days as a string) | The value of `--history-days` and of the `history.days` check |
| `kausa.installsCRD` | `kausa.writesHistory` and `history.installCRD` | `templates/explanation-crd.yaml`, and with `history.readers.aggregate`, `templates/explanation-reader.yaml` |

`history` is read nil-safely: a release whose stored values have no `history` map (one installed
with an earlier chart and upgraded with `--reuse-values`, which renders with the old chart's
values) renders as `enabled: false`, `days: 7`, `installCRD: true` and `readers.aggregate: true`,
with no nil-pointer error. `days`, `installCRD` and `readers.aggregate` default only when the key
is missing, so an explicit `false` stays false. The NetworkPolicy does not change: the history
goes to the API server only.

**Life cycle.** The CustomResourceDefinition is a template, not in `crds/`, so Helm upgrades it
with the release, and it carries no `helm.sh/resource-policy: keep`. It exists exactly while the
release's kausa writes, and so sweeps, the history. **`helm uninstall`, `history.enabled=false`,
an empty `model.endpoint` or `dryRun=true` deletes the CustomResourceDefinition and every
Explanation in the cluster**; the next explanation after turning the history back on starts it
again. In kind on 2026-10-28, `helm upgrade --reuse-values --set history.enabled=false` and `--set
dryRun=true` removed the rule, the CRD, the reader and every Explanation.

**Two releases in one cluster** (namespaced scope, with disjoint `rbac.namespaces`): exactly one
sets `history.installCRD=true`, the others `false`. Helm refuses to install a second release that
renders the same CustomResourceDefinition (`invalid ownership metadata`, naming the release that
owns it; seen in kind on 2026-10-28). Uninstalling the release that owns it, or turning its
history off, deletes every release's history. Each kausa sweeps only its own namespaces.

**`history.installCRD=false`**, for an installer without the right to create a
CustomResourceDefinition or a ClusterRole: the release renders the flags and the rule but neither
object, and a cluster administrator applies both from the same values:

```sh
helm template kausa charts/kausa --kube-version 1.36.0 -f values.yaml \
  --set history.installCRD=true \
  --show-only templates/explanation-crd.yaml --show-only templates/explanation-reader.yaml |
  kubectl apply -f -
```

That CustomResourceDefinition's lifetime is then the administrator's: uninstalling the release does
not delete it, and nothing prunes its Explanations while no kausa runs with `--history`. Until it
exists, kausa logs `history write failed` and `history sweep failed` naming it, and keeps working.
A namespaced install with `installCRD=false` creates nothing cluster-scoped.

`NOTES.txt`, printed after an install or upgrade, names the scope: in cluster scope its first
lines say that kausa can read Pods, Events and, with `rollouts` on, Deployments (and container
logs, when it explains with `logs` on) in every namespace; in namespaced scope it lists the
namespaces, names the same kinds, and, when kausa writes Events, prints one `kubectl get
events.events.k8s.io -n <namespace> --field-selector reportingController=kausa` per namespace
instead of one with `-A`.
Both remind that `rbac.scope` must be set on every upgrade. When the release writes history,
`NOTES.txt` adds `kubectl get explanations -A` (or one `kubectl get explanations -n <namespace>`
per listed namespace) and `kubectl get explanation -n <namespace> <name> -o yaml`, and says that
uninstalling or turning the history off deletes the CustomResourceDefinition and every
Explanation; with `history.installCRD=false`, it names `explanations.kausa.fedeam.com` and says
that a cluster administrator installs it.

## The Incidents

Six helpers in `templates/_helpers.tpl` decide what the Incidents render, and a seventh gives the
outcome window:

| Helper | Gives `true` when | Renders |
|---|---|---|
| `kausa.writesIncidents` | `incidents.enabled` and `dryRun` false, with or without `model.endpoint` | `--incidents --incident-days "<days>"` in the Deployment's arguments (after the history's, before the notifications' and `--metrics-address`), `--dedup-hours` after `--settle-seconds` when there is no endpoint (from `budget.dedupHours`, which then also sets the window of the `detected` notifications), the `incidents` rule, last in `kausa.rules` but for the `remediations` rule, and the Incidents paragraph of `NOTES.txt` |
| `kausa.incidentDays` | (gives the days as a string, `1` when missing) | The value of `--incident-days` and of the `incidents.days` check |
| `kausa.installsIncidentCRD` | `kausa.writesIncidents` and `incidents.installCRD` | `templates/incident-crd.yaml`, and with `incidents.readers.aggregate`, `templates/incident-reader.yaml` |
| `kausa.reportsRemediations` | `incidents.reportRemediations` is `true`, with `kausa.writesIncidents` and `kausa.notifies` | `--report-remediations` after `--incident-days`, before the notifications' arguments, and the `remediations` rule, after the `incidents` rule |
| `kausa.reportsEnd` | `incidents.reportEnd` is `true`, with `kausa.writesIncidents` | `--report-end` after `--report-remediations` (or `--incident-days`), before the notifications' arguments |
| `kausa.checksOutcomes` | `kausa.reportsEnd` and `kausa.reportsRemediations` | `--outcome-window-minutes "<n>"` after `--report-end`, the value from `kausa.outcomeWindowMinutes` (`60` when missing) |

The rule, the flags and the CustomResourceDefinition come from the same helper, so no value grants
the rule to a kausa that does not use it, or the reverse; with `dryRun`, kausa would refuse
`--incidents`, so the chart renders none of them. `incidents` is read nil-safely, like `history`: a
release whose stored values have no `incidents` map, or `--set incidents=null`, renders as
`enabled: false`, `days: 1`, `installCRD: true`, `readers.aggregate: true` and
`reportRemediations: false`, `reportEnd: false` and `outcomeWindowMinutes: 60`. The NetworkPolicy does not change: Incidents and Remediations go to
and come from the API server only, and a `remediation` message goes to the webhook the
notifications' NetworkPolicy already allows. `NOTES.txt` gains a paragraph only while the
release writes Incidents, as for the history: how to read them, per scope, and that uninstalling
the release or turning its Incidents off deletes the CustomResourceDefinition and every Incident
(or, with `incidents.installCRD=false`, who installs it). With the defaults it does not change.

`incidents.reportRemediations` adds only the argument and the rule, both from
`kausa.reportsRemediations`, and kausa itself refuses `--report-remediations` without
`--incidents` and `--notify-url-file` or with `--dry-run`; the chart refuses the same values
first, with the messages above, so the switch is never on in the values and off in the Pod. The
chart ships no Remediation CustomResourceDefinition and no role to read Remediations for anyone
else: kurita, a separate project, installs it. Until it exists, kausa logs `remediation source
missing` at most once an hour, keeps `kausa_remediation_source_ready` at 0 and keeps trying;
nothing else waits for it ([Command line](command-line.md)). `NOTES.txt` does not change.
`incidents.reportEnd` and `incidents.outcomeWindowMinutes` add only their arguments, and no rule,
object or NetworkPolicy changes; the chart refuses first the values kausa would refuse, and passes
`--outcome-window-minutes` only while kausa takes it, so a window with the switches off needs only
the range check.

**With the defaults, nothing changes.** `tests/golden/chart-default-cluster.yaml` and
`tests/golden/chart-default-namespaced.yaml` are the default renders of each scope from before the
Incidents, with the chart's version replaced by `0.0.0-golden`; `tests/chart/render.sh` checks that
the default render equals them byte for byte.

**Life cycle.** As for the history: the CustomResourceDefinition is a template, its schema
`charts/kausa/files/incident-schema.json` with an empty `status` subresource, and it carries no
`helm.sh/resource-policy: keep`. **`helm uninstall`, `incidents.enabled=false` or `dryRun=true`
deletes the CustomResourceDefinition and every Incident in the cluster.** Two releases in one
cluster: exactly one sets `incidents.installCRD=true`. With `incidents.installCRD=false` the release
renders the flags and the rule but neither object, and a cluster administrator applies both:

```sh
helm template kausa charts/kausa --kube-version 1.36.0 -f values.yaml \
  --set incidents.installCRD=true \
  --show-only templates/incident-crd.yaml --show-only templates/incident-reader.yaml |
  kubectl apply -f -
```

Until it exists, kausa logs `incident sweep failed` naming it and `incident write failed` for each
create, and keeps working.

To lint and render the chart without a cluster:

```sh
helm lint --strict charts/kausa --set rbac.scope=cluster
helm template kausa charts/kausa --kube-version 1.36.0 --set rbac.scope=cluster
helm template kausa charts/kausa --kube-version 1.36.0 \
  --set rbac.scope=namespaced --set 'rbac.namespaces={shop,web}'
```

The Dockerfile's `ci` target renders both scopes, the history toggles, each notification format
with and without the NetworkPolicy, values without a `notifications` map, the `rollouts` value
(the `deployments` rule right after `replicasets` by default, none and one `--no-rollouts` with
`false`, `null` rendered as the default), `replicaCount` (`null` and `1` rendered as the default;
`2` in both scopes, with only the Deployment changed among the existing objects and the Lease, its
Role and RoleBinding and the PodDisruptionBudget added, and with a user affinity), and every
`rbac`, `history.days`, `replicaCount` and notification refusal, and `incidents` on and off (the
rule last, the flags before `--metrics-address`, the CustomResourceDefinition read back equal to its
schema file, with an empty `status` subresource, and `dryRun` rendering as without them), the
remediation report (off rendering as without the key and naming no remediations, on adding only
the rule after the `incidents` rule and `--report-remediations` after the `--incident-days`
value), and
`tests/chart/render.sh` runs a longer set of the same checks (helm only, no cluster), with the
`incidents.days`, `incidents.reportRemediations`, `incidents.reportEnd` and
`incidents.outcomeWindowMinutes` refusals, the end report on and off in both scopes, and the
default-render goldens,
including a comparison of the cluster-scope rules with the v0.1.0 chart's: equal with `rollouts:
false`, and with only the `deployments` rule more by default.

`helm template` without a cluster needs `--kube-version` (1.32 or later): the chart declares
`kubeVersion: ">=1.32.0-0"`, and helm's default version can be older.
