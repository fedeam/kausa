{{- define "kausa.name" -}}
{{- .Chart.Name | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "kausa.fullname" -}}
{{- if contains .Chart.Name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}

{{- define "kausa.selectorLabels" -}}
app.kubernetes.io/name: {{ include "kausa.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "kausa.labels" -}}
{{ include "kausa.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "kausa.serviceAccountName" -}}
{{- default (include "kausa.fullname" .) .Values.serviceAccount.name }}
{{- end }}

{{/* replicaCount as a string, 1 when missing (a release's stored v0.3 values, helm upgrade
--reuse-values, or --set replicaCount=null); kausa.validate allows only 1 and 2. hasKey, not
default, which would turn a 0 into 1. A number from a values file is a float64: toString of 2.0 is
2. */}}
{{- define "kausa.replicas" -}}
{{- if hasKey .Values "replicaCount" }}{{ .Values.replicaCount | toString }}{{ else }}1{{ end }}
{{- end }}

{{/* The Lease that two replicas elect their leader with (docs/adr/0019-high-availability.md). */}}
{{- define "kausa.leaderLease" -}}
{{- printf "%s-leader" (include "kausa.fullname" .) }}
{{- end }}

{{- define "kausa.image" -}}
{{- if .Values.image.digest }}
{{- printf "%s@%s" .Values.image.repository .Values.image.digest }}
{{- else }}
{{- printf "%s:%s" .Values.image.repository (default .Chart.AppVersion .Values.image.tag) }}
{{- end }}
{{- end }}

{{/* kausa explains incidents (and so may read logs) with an endpoint or in dry-run. */}}
{{- define "kausa.explains" -}}
{{- if or .Values.model.endpoint .Values.dryRun }}true{{ end }}
{{- end }}

{{/* kausa writes Events, with or without an endpoint (the Detected Event,
docs/adr/0027-fact-statement-for-the-detections.md), outside dry-run, unless events is false. */}}
{{- define "kausa.writesEvents" -}}
{{- if and .Values.events (not .Values.dryRun) }}true{{ end }}
{{- end }}

{{/* kausa watches Deployments for stalled rollouts (D014) unless rollouts is false. A missing
value, null, or a release's stored v0.3 values (helm upgrade --reuse-values) mean on. */}}
{{- define "kausa.rollouts" -}}{{- if ne (toString .Values.rollouts) "false" }}true{{- end }}{{- end }}

{{/*
The history map is read nil-safe: a release made before it (helm upgrade --reuse-values) or
--set history=null has none. The keys that default to something other than false default with
hasKey, never with default, which would turn a false into true.
*/}}

{{/* kausa writes the history with history.enabled, an endpoint and outside dry-run. */}}
{{- define "kausa.writesHistory" -}}
{{- $h := .Values.history | default dict }}
{{- if and $h.enabled .Values.model.endpoint (not .Values.dryRun) }}true{{ end }}
{{- end }}

{{/* history.days as a string, 7 when missing; kausa.validate checks it. */}}
{{- define "kausa.historyDays" -}}
{{- $h := .Values.history | default dict }}
{{- if hasKey $h "days" }}{{ toString $h.days }}{{ else }}7{{ end }}
{{- end }}

{{/* The chart installs the Explanation CRD while kausa writes the history, unless installCRD is
false (another release or a cluster administrator installs it). */}}
{{- define "kausa.installsCRD" -}}
{{- $h := .Values.history | default dict }}
{{- $install := true }}
{{- if hasKey $h "installCRD" }}{{ $install = $h.installCRD }}{{ end }}
{{- if and (include "kausa.writesHistory" .) $install }}true{{ end }}
{{- end }}

{{/*
The incidents map is read nil-safe, like the history map
(docs/adr/0028-incident-resource-and-remediation-report.md): a release made before it (helm
upgrade --reuse-values) or --set incidents=null has none.
*/}}

{{/* kausa creates Incidents with incidents.enabled outside dry-run, with or without an endpoint;
dryRun turns them off, as it turns off the history. */}}
{{- define "kausa.writesIncidents" -}}
{{- $i := .Values.incidents | default dict }}
{{- if and $i.enabled (not .Values.dryRun) }}true{{ end }}
{{- end }}

{{/* kausa reports kurita's Remediations with incidents.reportRemediations, which kausa.validate
allows only with the Incidents and the notifications on
(docs/adr/0028-incident-resource-and-remediation-report.md, point 7). */}}
{{- define "kausa.reportsRemediations" -}}
{{- $i := .Values.incidents | default dict }}
{{- if and (eq (toString $i.reportRemediations) "true") (include "kausa.writesIncidents" .) (include "kausa.notifies" .) }}true{{ end }}
{{- end }}

{{/* kausa reports the end of its Incidents with incidents.reportEnd, which kausa.validate allows
only with the Incidents on (docs/adr/0029-incident-end-report.md, point 7). */}}
{{- define "kausa.reportsEnd" -}}
{{- $i := .Values.incidents | default dict }}
{{- if and (eq (toString $i.reportEnd) "true") (include "kausa.writesIncidents" .) }}true{{ end }}
{{- end }}

{{/* kausa checks the outcome of a reported remediation with incidents.reportEnd and
incidents.reportRemediations both on (docs/adr/0029-incident-end-report.md, point 7). */}}
{{- define "kausa.checksOutcomes" -}}
{{- if and (include "kausa.reportsEnd" .) (include "kausa.reportsRemediations" .) }}true{{ end }}
{{- end }}

{{/* incidents.outcomeWindowMinutes as a string, 60 when missing; kausa.validate checks it. */}}
{{- define "kausa.outcomeWindowMinutes" -}}
{{- $i := .Values.incidents | default dict }}
{{- if hasKey $i "outcomeWindowMinutes" }}{{ toString $i.outcomeWindowMinutes }}{{ else }}60{{ end }}
{{- end }}

{{/* incidents.days as a string, 1 when missing; kausa.validate checks it. */}}
{{- define "kausa.incidentDays" -}}
{{- $i := .Values.incidents | default dict }}
{{- if hasKey $i "days" }}{{ toString $i.days }}{{ else }}1{{ end }}
{{- end }}

{{/* budget.dedupHours as a string: a whole number that YAML read as a float (2000000 is 2e+06) is
written out whole, anything else as it is; kausa.validate checks it while the chart passes
--dedup-hours. Read nil-safe. */}}
{{- define "kausa.dedupHours" -}}
{{- $b := .Values.budget | default dict }}
{{- $v := $b.dedupHours }}
{{- if and (kindIs "float64" $v) (eq $v (float64 (int64 $v))) }}{{ int64 $v }}{{ else }}{{ toString $v }}{{ end }}
{{- end }}

{{/* The chart installs the Incident CRD while kausa creates Incidents, unless
incidents.installCRD is false (another release or a cluster administrator installs it). */}}
{{- define "kausa.installsIncidentCRD" -}}
{{- $i := .Values.incidents | default dict }}
{{- $install := true }}
{{- if hasKey $i "installCRD" }}{{ $install = $i.installCRD }}{{ end }}
{{- if and (include "kausa.writesIncidents" .) $install }}true{{ end }}
{{- end }}

{{/*
The notifications map and networkPolicy.notifications are read nil-safe, like the history map: a
release made before them (helm upgrade --reuse-values) or --set notifications=null has none.
*/}}

{{/* kausa posts each new explanation to a webhook with notifications.enabled. */}}
{{- define "kausa.notifies" -}}
{{- $n := .Values.notifications | default dict }}
{{- if $n.enabled }}true{{ end }}
{{- end }}

{{/* notifications.maxPerHour as a string, empty when missing or null (kausa's default, 30,
applies); kausa.validate allows 1-3600. A number from a values file is a float64: toString of
30.0 is 30. */}}
{{- define "kausa.notifyMaxPerHour" -}}
{{- $n := .Values.notifications | default dict }}
{{- if and (hasKey $n "maxPerHour") (not (kindIs "invalid" $n.maxPerHour)) }}{{ toString $n.maxPerHour }}{{ end }}
{{- end }}

{{/* notifications.format as a string, json when missing; kausa.validate checks it. */}}
{{- define "kausa.notifyFormat" -}}
{{- $n := .Values.notifications | default dict }}
{{- $n.format | default "json" | toString }}
{{- end }}

{{/* notifications.telegramChatId as a string, empty when missing. An unquoted number in a values
file is a float64, which toString writes in scientific notation: it is written as a whole number. */}}
{{- define "kausa.notifyChatId" -}}
{{- $n := .Values.notifications | default dict }}
{{- $id := $n.telegramChatId }}
{{- if kindIs "float64" $id }}{{ printf "%.0f" $id }}
{{- else if not (kindIs "invalid" $id) }}{{ toString $id }}
{{- end }}
{{- end }}

{{/*
The endpoint check (docs/adr/0020-check-the-endpoint.md). model.timeoutSeconds and endpointCheck
are read nil-safe with hasKey, like the history map: a release made before them (helm upgrade
--reuse-values from v0.4.1) or --set endpointCheck=null has neither, and renders the defaults.
*/}}

{{/* model.timeoutSeconds as a string, 120 when missing or null; kausa.validate allows 10-600. A
number from a values file is a float64: toString of 120.0 is 120. */}}
{{- define "kausa.modelTimeout" -}}
{{- $m := .Values.model | default dict }}
{{- if and (hasKey $m "timeoutSeconds") (not (kindIs "invalid" $m.timeoutSeconds)) }}{{ toString $m.timeoutSeconds }}{{ else }}120{{ end }}
{{- end }}

{{/* endpointCheck.enabled as a string, true when missing or null; kausa.validate allows only true
and false, and refuses an endpointCheck that is set but neither a map nor null. */}}
{{- define "kausa.endpointCheckEnabled" -}}
{{- $e := .Values.endpointCheck | default dict }}
{{- if and (kindIs "map" $e) (hasKey $e "enabled") (not (kindIs "invalid" $e.enabled)) }}{{ toString $e.enabled }}{{ else }}true{{ end }}
{{- end }}

{{/* The helm test Pod and its NetworkPolicy render with endpointCheck.enabled, an endpoint and
outside dry-run. */}}
{{- define "kausa.endpointCheck" -}}
{{- if and (eq (include "kausa.endpointCheckEnabled" .) "true") .Values.model.endpoint (not .Values.dryRun) }}true{{ end }}
{{- end }}

{{/* The name of the helm test Pod and of its NetworkPolicy. */}}
{{- define "kausa.endpointCheckName" -}}
{{- printf "%s-endpoint-check" (include "kausa.fullname" .) }}
{{- end }}

{{/* The labels the test's NetworkPolicy selects the test Pod by. */}}
{{- define "kausa.endpointCheckSelectorLabels" -}}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: endpoint-check
{{- end }}

{{/* The test Pod's labels. Never app.kubernetes.io/name: no selector built on
kausa.selectorLabels (the Service, the PodDisruptionBudget, the anti-affinity, kausa's
NetworkPolicy) may match the test Pod. */}}
{{- define "kausa.endpointCheckLabels" -}}
{{ include "kausa.endpointCheckSelectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
The rules of the ClusterRole (rbac.scope=cluster) and of every Role (rbac.scope=namespaced): the
permissions in docs/reference/permissions.md, and nothing else. A later feature adds its rules
only here, so that both scopes grant the same.
*/}}
{{- define "kausa.rules" -}}
- apiGroups: [""]
  resources: ["pods"]
  verbs: ["get", "list", "watch"]
{{- if and .Values.logs (include "kausa.explains" .) }}
- apiGroups: [""]
  resources: ["pods/log"]
  verbs: ["get"]
{{- end }}
- apiGroups: ["events.k8s.io"]
  resources: ["events"]
  verbs: ["list", "watch"]
{{- if include "kausa.writesEvents" . }}
- apiGroups: ["events.k8s.io"]
  resources: ["events"]
  verbs: ["create", "patch"]
{{- end }}
- apiGroups: ["apps"]
  resources: ["replicasets"]
  verbs: ["get"]
{{- if include "kausa.rollouts" . }}
- apiGroups: ["apps"]
  resources: ["deployments"]
  verbs: ["list", "watch"]
{{- end }}
- apiGroups: ["batch"]
  resources: ["jobs"]
  verbs: ["get"]
{{- if include "kausa.writesHistory" . }}
- apiGroups: ["kausa.fedeam.com"]
  resources: ["explanations"]
  verbs: ["list", "create", "patch", "delete"]
{{- end }}
{{- if include "kausa.writesIncidents" . }}
- apiGroups: ["kausa.fedeam.com"]
  resources: ["incidents"]
  verbs: ["create", "list", "delete"]
{{- end }}
{{- if include "kausa.reportsRemediations" . }}
- apiGroups: ["kurita.fedeam.com"]
  resources: ["remediations"]
  verbs: ["list", "watch"]
{{- end }}
{{- end }}

{{/*
Refuses to render with a reason. The rbac checks come first, in this order: the scope, the list
against the scope, every name, the first repeat, and the count. rbac is read nil-safe: a v0.1
release's stored values and --set rbac=null have no rbac map, and must reach the "not set"
message, not a nil-pointer error. history.days, incidents.days, replicaCount,
model.timeoutSeconds, endpointCheck (a map or null) and endpointCheck.enabled come next, with or
without an endpoint, then incidents.reportRemediations, incidents.reportEnd and
incidents.outcomeWindowMinutes, and the notification checks last, only with notifications.enabled.
*/}}
{{- define "kausa.validate" -}}
{{- $rbac := .Values.rbac | default dict }}
{{- $scope := $rbac.scope | default "" | toString }}
{{- $namespaces := $rbac.namespaces | default list }}
{{- $max := 32 }}
{{- if not $scope }}
{{- fail "rbac.scope is not set: set rbac.scope=cluster to let kausa read every namespace, or rbac.scope=namespaced with rbac.namespaces" }}
{{- end }}
{{- if not (has $scope (list "cluster" "namespaced")) }}
{{- fail (printf "rbac.scope must be cluster or namespaced, not '%s'" $scope) }}
{{- end }}
{{- if and (eq $scope "namespaced") (not $namespaces) }}
{{- fail "rbac.scope=namespaced needs rbac.namespaces: the namespaces kausa may read" }}
{{- end }}
{{- if and (eq $scope "cluster") $namespaces }}
{{- fail "rbac.namespaces is set but rbac.scope is cluster, which grants every namespace: set rbac.scope=namespaced" }}
{{- end }}
{{- range $namespaces }}
{{- $name := toString . }}
{{- if not (regexMatch "^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$" $name) }}
{{- fail (printf "rbac.namespaces: '%s' is not a namespace name (lowercase letters, digits and '-', at most 63 characters)" $name) }}
{{- end }}
{{- end }}
{{- $seen := dict }}
{{- range $namespaces }}
{{- $name := toString . }}
{{- if hasKey $seen $name }}
{{- fail (printf "rbac.namespaces: '%s' is listed twice" $name) }}
{{- end }}
{{- $_ := set $seen $name true }}
{{- end }}
{{- if gt (len $namespaces) $max }}
{{- fail (printf "rbac.namespaces lists %d namespaces; kausa watches at most %d (use rbac.scope=cluster instead)" (len $namespaces) $max) }}
{{- end }}
{{- if and .Values.model.endpoint (not .Values.model.name) }}
{{- fail "model.name is required with model.endpoint" }}
{{- end }}
{{- if and (hasPrefix "http://" .Values.model.endpoint) (not .Values.model.allowHttp) }}
{{- fail "model.endpoint is plain http://: set model.allowHttp=true (only for an endpoint in the cluster or on the same private network)" }}
{{- end }}
{{- if and .Values.networkPolicy.enabled (not .Values.networkPolicy.apiServer.cidrs) }}
{{- fail "networkPolicy.apiServer.cidrs is required with networkPolicy.enabled: without it kausa cannot reach the API server" }}
{{- end }}
{{- if and .Values.networkPolicy.enabled .Values.model.endpoint (not .Values.dryRun) (not .Values.networkPolicy.endpoint.to) }}
{{- fail "networkPolicy.endpoint.to is required with networkPolicy.enabled and model.endpoint: without it kausa cannot reach the model" }}
{{- end }}
{{- $days := include "kausa.historyDays" . }}
{{- if not (regexMatch "^([1-9]|[12][0-9]|30)$" $days) }}
{{- fail (printf "history.days must be a whole number of days from 1 to 30, not '%s'" $days) }}
{{- end }}
{{- $incidentDays := include "kausa.incidentDays" . }}
{{- if not (regexMatch "^([1-9]|[12][0-9]|30)$" $incidentDays) }}
{{- fail (printf "incidents.days must be a whole number of days from 1 to 30, not '%s'" $incidentDays) }}
{{- end }}
{{- if or .Values.model.endpoint .Values.dryRun (include "kausa.writesIncidents" .) }}
{{- $dedupHours := include "kausa.dedupHours" . }}
{{- if not (regexMatch "^(0|[1-9][0-9]{0,5}|1000000)$" $dedupHours) }}
{{- fail (printf "budget.dedupHours must be a whole number of hours from 0 to 1000000, not '%s'" $dedupHours) }}
{{- end }}
{{- end }}
{{- $replicas := include "kausa.replicas" . }}
{{- if not (has $replicas (list "1" "2")) }}
{{- fail (printf "replicaCount must be 1 or 2, not '%s': a second replica is a standby that takes over through a Lease (docs/adr/0019-high-availability.md)" $replicas) }}
{{- end }}
{{- $timeout := include "kausa.modelTimeout" . }}
{{- if not (regexMatch "^([1-9][0-9]|[1-5][0-9][0-9]|600)$" $timeout) }}
{{- fail (printf "model.timeoutSeconds must be a whole number of seconds from 10 to 600, not '%s'" $timeout) }}
{{- end }}
{{- $e := .Values.endpointCheck }}
{{- if and (hasKey .Values "endpointCheck") (not (kindIs "invalid" $e)) (not (kindIs "map" $e)) }}
{{- fail (printf "endpointCheck must be a map with enabled: true or false, not '%s'" (toString $e)) }}
{{- end }}
{{- $check := include "kausa.endpointCheckEnabled" . }}
{{- if not (has $check (list "true" "false")) }}
{{- fail (printf "endpointCheck.enabled must be true or false, not '%s'" $check) }}
{{- end }}
{{- $report := (.Values.incidents | default dict).reportRemediations }}
{{- if not (or (kindIs "invalid" $report) (kindIs "bool" $report)) }}
{{- fail (printf "incidents.reportRemediations must be true or false, not '%s'" (toString $report)) }}
{{- end }}
{{- if $report }}
{{- if .Values.dryRun }}
{{- fail "incidents.reportRemediations is not used with dryRun: kausa writes no Incident and sends no message" }}
{{- end }}
{{- if not (include "kausa.writesIncidents" .) }}
{{- fail "incidents.reportRemediations needs incidents.enabled: a remediation is reported only for an Incident kausa created" }}
{{- end }}
{{- if not (include "kausa.notifies" .) }}
{{- fail "incidents.reportRemediations needs notifications.enabled: a remediation is reported only to the webhook" }}
{{- end }}
{{- end }}
{{- $reportEnd := (.Values.incidents | default dict).reportEnd }}
{{- if not (or (kindIs "invalid" $reportEnd) (kindIs "bool" $reportEnd)) }}
{{- fail (printf "incidents.reportEnd must be true or false, not '%s'" (toString $reportEnd)) }}
{{- end }}
{{- if $reportEnd }}
{{- if .Values.dryRun }}
{{- fail "incidents.reportEnd is not used with dryRun: kausa writes no Incident" }}
{{- end }}
{{- if not (include "kausa.writesIncidents" .) }}
{{- fail "incidents.reportEnd needs incidents.enabled: an end is reported only for an Incident kausa created" }}
{{- end }}
{{- end }}
{{- $window := include "kausa.outcomeWindowMinutes" . }}
{{- if not (regexMatch "^(2[0-9]|[3-9][0-9]|[12][0-9][0-9]|3[0-5][0-9]|360)$" $window) }}
{{- fail (printf "incidents.outcomeWindowMinutes must be a whole number of minutes from 20 to 360, not '%s'" $window) }}
{{- end }}
{{- if include "kausa.notifies" . }}
{{- $n := .Values.notifications | default dict }}
{{- $format := include "kausa.notifyFormat" . }}
{{- $chatId := include "kausa.notifyChatId" . }}
{{- $npNotify := .Values.networkPolicy.notifications | default dict }}
{{- if not $n.existingSecret }}
{{- fail "notifications.existingSecret is required with notifications.enabled: the Secret that holds the webhook URL" }}
{{- end }}
{{- if not (has $format (list "json" "slack" "telegram")) }}
{{- fail (printf "notifications.format must be json, slack or telegram, not '%s'" $format) }}
{{- end }}
{{- if and (eq $format "telegram") (not $chatId) }}
{{- fail "notifications.telegramChatId is required with notifications.format=telegram" }}
{{- end }}
{{- if and (ne $format "telegram") $chatId }}
{{- fail "notifications.telegramChatId is used only with notifications.format=telegram" }}
{{- end }}
{{- if and (ne $format "json") $n.tokenKey }}
{{- fail "notifications.tokenKey is used only with notifications.format=json" }}
{{- end }}
{{- if and (hasKey $n "maxPerHour") (not (kindIs "invalid" $n.maxPerHour)) }}
{{- $perHour := toString $n.maxPerHour }}
{{- if not (regexMatch "^([1-9][0-9]{0,2}|[12][0-9]{3}|3[0-5][0-9]{2}|3600)$" $perHour) }}
{{- fail (printf "notifications.maxPerHour must be a whole number from 1 to 3600, not '%s'" $perHour) }}
{{- end }}
{{- end }}
{{- if .Values.dryRun }}
{{- fail "notifications.enabled is not used with dryRun: no explanation is written" }}
{{- end }}
{{- if and .Values.networkPolicy.enabled (not $npNotify.to) }}
{{- fail "networkPolicy.notifications.to is required with networkPolicy.enabled and notifications.enabled: without it kausa cannot reach the webhook" }}
{{- end }}
{{- end }}
{{- end }}
