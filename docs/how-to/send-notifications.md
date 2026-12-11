# Send notifications to Slack, Telegram or a webhook

How to have kausa post each settled incident and each new explanation (and, with
`incidents.reportRemediations`, what kurita proposed for them) to one webhook (a receiver of your
own, a Slack
incoming webhook or a Telegram bot), check that it arrives, and turn it off.

Status as of 2026-11-24: released in v0.3.0, off by default; from the release after v0.6.3 it needs no model endpoint and sends `v2` bodies (see [Upgrade from `v1` bodies](#upgrade-from-v1-bodies)).
The `json` format is checked by the kind test against a fake receiver, and the `telegram` format was
posted to a real Telegram chat on 2026-10-29 (the joiners kept mentions and bot commands inert;
URLs stay links). The `slack` format was posted to a real incoming webhook on 2026-10-30: a URL
stayed plain text, but **a plain `@here` or `@channel` in v0.4.0's Slack text notifies the
channel**; v0.4.1 puts a word joiner after every `@`, and a real post with it showed
them as plain text
([Data sent in notifications](../reference/data-sent-in-notifications.md#what-slack-and-telegram-do-with-it)).
Why it works this way: [0015. Post each new explanation to one optional webhook, as JSON, Slack or
Telegram](../adr/0015-notifications.md).

## Before you start

- kausa installed with the chart in its namespace (`kausa` below), with `dryRun` false ([Install
  kausa with Helm](install-with-helm.md)). A model endpoint is optional: without one kausa posts
  a `detected` message for each settled incident, with the facts and no model text, and with one
  it posts an `explained` message too. The chart refuses notifications with `dryRun`.
  `CHART` and `VERSION` below are the chart and the release of that page's step 1: keep the
  version you run, as an upgrade from GHCR without `--version` takes the newest chart and its
  image.
- Read [Data sent in notifications](../reference/data-sent-in-notifications.md) first: a
  notification leaves the cluster with the **real** names of the namespace and the failing
  workload, an enumerated reason, an exit code and counts, and, with a model, the model's text,
  which can repeat redacted log lines. The receiver keeps it under
  its own retention.
- The webhook URL is a secret in every format (Telegram puts the bot token in it, and a Slack
  webhook URL lets anyone post to the channel). It lives in a Secret of yours, which the kubelet
  mounts as a file: never put it in a values file, a `--set`, an environment variable or a shell
  command line. kausa needs no permission on Secrets for it.

## Steps

1. **Get the URL.**
   - **`json`**: your receiver's URL. kausa `POST`s the body of [The `json`
     body](../reference/data-sent-in-notifications.md#the-json-body), optionally with
     `Authorization: Bearer <token>`, and reads only the status code.
   - **`slack`**: create an incoming webhook in your Slack app; Slack gives a URL that starts with
     `https://hooks.slack.com/services/`.
   - **`telegram`**: create a bot with BotFather and add it to the group or channel. The URL is
     `https://api.telegram.org/bot<token>/sendMessage`, with the bot's token, or the same path on
     a self-hosted Bot API server. kausa refuses any other path. You also need the chat id: an
     integer (a group's is negative, for example `-1001234567890`) or `@` and a public channel's
     username.

2. **Create the Secret** in kausa's namespace, from files you write with an editor, so that the
   URL and the token never appear in your shell history. Each file holds only the value (a trailing
   newline is trimmed):

   ```sh
   # webhook-url holds, for example, https://hooks.example.com/kausa
   kubectl -n kausa create secret generic kausa-notify --from-file=url=./webhook-url
   # json only, with a bearer token (webhook-token holds it):
   kubectl -n kausa create secret generic kausa-notify --from-file=url=./webhook-url \
     --from-file=token=./webhook-token
   ```

   Delete the two files afterwards.

3. **Turn notifications on**, keeping your other values. Each format in a values file of its own
   or in the one you install with:

   ```yaml
   # json (the default format), with the optional bearer token
   notifications:
     enabled: true
     format: json
     existingSecret: kausa-notify
     tokenKey: token
   ```

   ```yaml
   # slack
   notifications:
     enabled: true
     format: slack
     existingSecret: kausa-notify
   ```

   ```yaml
   # telegram
   notifications:
     enabled: true
     format: telegram
     existingSecret: kausa-notify
     telegramChatId: "-1001234567890"   # or "@your_channel"
   ```

   ```sh
   helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values -f notifications.yaml
   ```

   `urlKey` (default `url`) names the key of the URL if your Secret uses another. `allowHttp:
   true` allows a plain `http://` URL, only for a receiver inside the cluster or on the same
   private network. A release installed with an earlier chart has no `notifications` values;
   upgraded with `--reuse-values`, it renders with notifications off until you set them. From the
   v0.2.0 or v0.1.0 chart, the first upgrade also needs `--set rbac.scope=cluster` ([Upgrade from a
   chart without rbac.scope](install-with-helm.md#upgrade-from-a-chart-without-rbacscope)). Quote the
   chat id: an unquoted number also works (the chart prints it as a whole number), but a quoted
   string says what it is.

4. **With `networkPolicy.enabled`, allow the webhook.** The chart refuses notifications without
   `networkPolicy.notifications.to`, and adds an egress rule to those peers on TCP 443 (or the
   `networkPolicy.notifications.ports` you give):

   ```yaml
   networkPolicy:
     notifications:
       to:
         - ipBlock:
             cidr: 192.0.2.0/24   # your receiver's addresses
   ```

   A NetworkPolicy cannot select a hostname. A receiver in the cluster takes a `podSelector` and
   `namespaceSelector`; a hosted one (Slack, Telegram) needs an `ipBlock` that covers its
   addresses, a CNI with FQDN policies, or an egress proxy. kausa ignores `HTTP_PROXY` and
   `HTTPS_PROXY`, so a cluster that reaches the internet only through an explicit proxy cannot
   use notifications yet. This page gives no address ranges for Slack or Telegram: whether they
   publish stable ones was not checked.

## Check that it arrives

1. The `started` line names the format and the host, never the path or the token:

   ```sh
   kubectl -n kausa logs deploy/kausa | grep '"msg":"started"'
   # ... "notifications":{"format":"json","host":"hooks.example.com"} ...
   ```

   If the Pod stays in `ContainerCreating`, `kubectl -n kausa get events` shows a `FailedMount`
   for the volume `notify`: the Secret, or its `url` or `token` key, does not exist. The same Pod
   starts once the Secret is fixed, with no restart (seen in kind on 2026-10-29).

2. Make a test workload fail in a watched namespace (`shop` here), and wait for the settle window
   (60 seconds by default). With a model endpoint, also wait for the explanation, which uses one
   model call of the budget:

   ```sh
   kubectl -n shop create deployment kausa-notify-test --image=busybox:1.37 -- sh -c 'exit 1'
   ```

3. Look for the log line and the counter:

   ```sh
   kubectl -n kausa logs deploy/kausa | grep '"msg":"notification'
   kubectl get --raw /api/v1/namespaces/kausa/services/kausa-metrics:9090/proxy/metrics |
     grep kausa_notifications
   ```

   `notification sent` with `"status":200` (and `kausa_notifications_total{outcome="sent"}`)
   means the webhook answered `2xx`. `notification failed` gives the reason: `the webhook answered
   404` (a wrong URL or token), `a redirect is not followed: put the final URL in the file`, or
   `the request failed: ...` after its retry.

4. Delete the test workload:

   ```sh
   kubectl -n shop delete deployment kausa-notify-test
   ```

A repeat of the same incident within `budget.dedupHours` is not posted again once the webhook has
acknowledged it. With a model, an incident is two messages, `detected` and `explained`, which
neither waits for the other: either can arrive first. At most `notifications.maxPerHour` `detected`
messages go out in any 60 minutes (30 by default, 1 to 3600): over it, a message is not sent,
`kausa_notifications_total{outcome="capped"}` counts it, and at most once an hour kausa posts one
fixed `capped` message that says not every incident is posted and that its log has every one. A
burst that fills the queue of 16 owes the same message. Set the value with `--set
notifications.maxPerHour=<n>`.

## Upgrade from `v1` bodies

From the release after v0.6.3 a `json` body has the schema `kausa.fedeam.com/notification/v2`.
This breaks a receiver written for `v1`: `type` is `detected`, `explained` or `capped`,
`explanation` is only in `explained`, and the new object `facts` is in `detected` and
`explained`. Change the receiver before you upgrade; the fields are in [The `json`
body](../reference/data-sent-in-notifications.md#the-json-body). Within `v2` a later release may
add a value of `type`, so a receiver must ignore a message whose `type` it does not know
([Compatibility](../reference/data-sent-in-notifications.md#compatibility)). The Slack and
Telegram texts gain a `Facts:` line and the line `Model's explanation, not verified:`, and need no
change.

`D013` is now named `autoscaler cannot read metrics or target scale` (it was `autoscaler cannot
get metrics`), in `detection.name` and in the first line of the texts: change a receiver or a
filter that matches the old name.

A release without a model endpoint that has notifications on starts posting `detected` messages
on upgrade, and, unless `events: false`, writing `Detected` Events ([Upgrade to the `Detected`
Event](install-with-helm.md#upgrade-to-the-detected-event)).

## Report kurita's remediations

Off by default, and not released as of 2026-11-28 ([0028. Publish each incident as an immutable
Incident that only kausa writes, and report by webhook what kurita proposed for it, both off by
default](../adr/0028-incident-resource-and-remediation-report.md), accepted on 2026-12-07). With
incidents and notifications on, kausa can post what kurita proposed for each of its Incidents, as
one `remediation` message per Incident ([The `remediation`
message](../reference/data-sent-in-notifications.md#the-remediation-message)):

```sh
helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values \
  --set incidents.reportRemediations=true
```

The chart refuses it without `incidents.enabled`, without `notifications.enabled` or with
`dryRun`. It adds `list` and `watch` on `remediations.kurita.fedeam.com` to kausa's role, and
installs no CustomResourceDefinition: kurita does. Until kurita's is installed, kausa stays
Ready, logs `remediation source missing` at most once an hour, keeps
`kausa_remediation_source_ready` at 0 and tries again; once it is, the gauge goes to 1 with no
restart. kausa reports only Remediations of the Incidents the running process created: after a
restart or a takeover, earlier ones are counted as `incident-unknown` and not sent.

Check it with the counters:

```sh
kubectl get --raw /api/v1/namespaces/kausa/services/kausa-metrics:9090/proxy/metrics |
  grep kausa_remediation
```

`kausa_remediation_notifications_total{outcome="sent"}` counts the messages the webhook took, and
`kausa_remediations_ignored_total{reason}` the Remediations kausa checked and did not send, with
the reason of the check that failed; `kubectl -n kausa logs deploy/kausa | grep
'"msg":"remediation'`
shows their `remediation ignored` lines, at most one a minute per reason.

## Report when kausa stopped seeing an incident

Off by default, proposed and not released as of 2026-12-07 ([0029. Report when kausa stopped seeing
an incident's failure, and whether the change of a proposed action was observed, never that the
incident was resolved, off by default](../adr/0029-incident-end-report.md)). With incidents on,
kausa can post one `closed` message per Incident when it stops seeing the failure and, with the
remediation report on as well, one `outcome` message per Incident whose proposed action changes a
workload, saying whether that change was seen within the window ([The `closed` and `outcome`
messages](../reference/data-sent-in-notifications.md#the-closed-and-outcome-messages)):

```sh
helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values \
  --set incidents.reportEnd=true --set incidents.outcomeWindowMinutes=60
```

The chart refuses `incidents.reportEnd` without `incidents.enabled` or with `dryRun`, and a window
outside 20 to 360 minutes; it changes no permission. Without notifications, kausa only logs
`incident closed` and `incident outcome`. Neither message says that the failure is resolved: a
`closed` message says that kausa stopped counting its signal, and for `D011` to `D013` it can come
while the failure goes on. A missing `closed` message is not an open failure either: closings
pending at a restart or a takeover are not sent.

The end messages wait behind every other message in the queue of 16: they never push out another
kind, any new message pushes out the oldest end message first, and `closed` and `outcome` together
have their own cap of `notifications.maxPerHour` (`--notify-max-per-hour`) and never owe the
`capped` message. Check them with the counters:

```sh
kubectl get --raw /api/v1/namespaces/kausa/services/kausa-metrics:9090/proxy/metrics |
  grep -E 'kausa_(incident_ends|end_notifications)'
```

`kausa_incident_ends_total{kind, result}` counts what kausa observed,
`kausa_end_notifications_total{type, outcome}` the messages, and
`kausa_incident_ends_lost_total{kind}` the closings and checks a term ended before they happened.

## Alert on failures

A failed notification is not tried again until its incident comes back, never stops kausa and
never shows in an Event. Alert on it with
[`KausaNotificationsFailing`](../reference/alerts.md#kausanotificationsfailing), one of the
alerting rules of [Alerts](../reference/alerts.md), which fires for about an hour after a failed
notification.

`kausa_notifications_total{outcome="dropped"}` counts notifications pushed out of the queue of 16
by a burst (a `detected` one first; a `detected` one never pushes out an `explained` one),
`kausa_notifications_total{outcome="capped"}` counts `detected` messages over the cap,
and `kausa_notifications_retried_total` counts second attempts.

## Turn it off

```sh
helm upgrade kausa "$CHART" --version "$VERSION" -n kausa --reuse-values --set notifications.enabled=false
kubectl -n kausa delete secret kausa-notify
```

With `incidents.reportRemediations` on, add `--set incidents.reportRemediations=false` to the
upgrade: the chart refuses the report without notifications.

kausa then starts without `--notify-url-file` and posts nothing. If the URL may have leaked,
rotate it at the provider (a new Slack webhook, or a new bot token from BotFather): anyone who has
it can post as kausa.

## Another way: forward the Events

kausa's `Detected` Events carry the facts, and its `Explained` Events the summary, the likely cause
and the steps behind the mark `Model's explanation, not verified:`, cut to 1,024 bytes, for one
hour by default. An event exporter you already run (Robusta, kwatch or another) can forward
them instead, with its own formats and destinations, and kausa then sends nothing but its model
requests. It reads every Event, and must read them before they expire.
