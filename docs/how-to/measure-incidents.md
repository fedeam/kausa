# Measure the Incident resource and the remediation report

Run the scripts in `tests/bench/` that measure the "Conditions of acceptance" of [0028. Publish
each incident as an immutable Incident that only kausa writes, and report by webhook what kurita
proposed for it, both off by default](../adr/0028-incident-resource-and-remediation-report.md),
and the probes of the API server answers its "Not verified" section relies on, and read each
script's output against the bar it answers.

Status as of 2026-12-07: all but `probe-api.sh` have run, on three Raspberry Pi 4 ([The Incident
resource on Raspberry Pi](../research/2026-11-30-incident-resource-on-raspberry-pi.md)) and in kind
([The Incident resource in kind](../research/2026-12-07-incident-resource-in-kind.md));
`probe-api.sh` has not run.

## What every script shares

- **The context is named, never defaulted.** Every `kubectl` and `helm` call uses the context in
  `KAUSA_BENCH_CONTEXT`, which the script requires. The script refuses a context that is not
  named `kind-<cluster>`, whose cluster `kind get clusters` does not list, or whose server is not
  the one `kind get kubeconfig` gives for that cluster, unless `--not-kind` is passed. Off kind,
  the scripts that read kausa's memory or the audit log through the kind node refuse to run, or
  print `not-read` for those figures.
- **One prefix.** Everything a script creates in a namespace lives in namespaces named
  `bench0028-*`, printed at the start. kausa is installed by the chart as the release `kausa` in
  `bench0028-kausa`, with `rbac.scope=cluster`. A script refuses to start while a namespace of
  that prefix is left from an earlier run. The cluster-scoped objects a script creates are named
  in its section below.
- **Cleanup on exit, also on failure:** the release uninstalled, every `bench0028-*` namespace
  deleted (waiting at most 300 seconds, then a warning), the cluster-scoped objects deleted, and
  any process it started (a metrics scraper, a fake webhook, a proxy) stopped. An interrupted run
  can still leave a namespace terminating; the next run then refuses to start until it is gone.
- **One output directory per run:**
  `tests/bench/runs/<date>-0028-<script>-<commit>-<server version>-<time>/`, whose `run.txt`
  holds the script, the full commit (and `worktree: modified` when the tree differs from it), the
  date, the API server's version and whether the context is kind. git ignores these directories
  (`.gitignore`), unlike the earlier runs under `tests/bench/runs/`: they hold kausa's logs and
  the API server's audit lines, with the cluster's own names in them, so a figure goes to a
  research page or the ADR, never the run itself.
- **No secret is printed or written.** The webhook's URL and token stay in a temporary
  directory; `probe-api.sh names` takes kausa's ServiceAccount token from `kubectl create token`
  into a variable and hands it to `curl` on standard input; no script reads a kubeconfig file.
- **No download.** The scripts use the image you give them, `tests/e2e/lib.sh`'s fake webhook and
  the Remediation CustomResourceDefinition file you pass; none fetches anything.

## Prepare a kind cluster

The bars measured in kind (1 to 5 and 8) need a kind cluster whose API server writes an audit
log, and kausa's image loaded into it:

```sh
mkdir -p tests/bench/runs/kind-0028-config
tests/bench/measure-incidents.sh kind-config > tests/bench/runs/kind-0028-config/kind-bench.yaml
kind create cluster --name bench --config tests/bench/runs/kind-0028-config/kind-bench.yaml \
  --image "$KIND_NODE_IMAGE"
docker build --target runtime -t kausa:bench .
kind load docker-image kausa:bench --name bench
export KAUSA_BENCH_CONTEXT=kind-bench
```

`KIND_NODE_IMAGE` is a `kindest/node` image pinned by digest, as in
[Set up a development environment and run the checks](develop.md). The configuration goes under
`tests/bench/runs/`, which git ignores, because it holds this checkout's absolute path. It mounts
`tests/bench/audit-policy.yaml` into the node and turns on the audit log at
`/var/log/kubernetes/kube-apiserver-audit.log`: one line per finished request, at the Metadata
level (no bodies), for ReplicaSets, Incidents and Events, and for the creates of kurita's
Remediations, which [Measure the end report](measure-ends.md) reads. kubeadm's
`ClusterConfiguration` takes `extraArgs` as a list of name and value from `v1beta4` (Kubernetes
1.31 and later) and as a map before; the configuration writes the list, and which form the node
image's kind writes is a hypothesis: if the cluster does not start, write the map. Delete the
cluster afterwards: parked Pods and failed Jobs are deleted with their namespaces, but a fresh
cluster keeps one run's leftovers out of the next.

The scripts also need `kubectl`, `helm`, `python3` (standard library only) and, on kind, `kind`
and `docker` on the host. `measure-start.sh` runs on macOS only.

## Bars 1, 2 and 3: memory

- **Bar 1, idle memory with incidents off.**
  `KAUSA_BENCH_CONTEXT=kind-bench tests/bench/measure-start.sh --configs <kausa> <label>` runs
  the host's kausa binary three times through a logging `kubectl proxy`, printing one line each,
  labelled `<label>-defaults`, `<label>-incidents` and `<label>-report`, with `rss_kib` once
  ready and `peak_rss_kib`. The `-defaults` line, run against the previous release's binary and
  this one on the same cluster, is bar 1's memory half; the run-to-run spread is the spread of
  several runs of each. The `kubectl auth can-i` half is the kind end-to-end test's, in CI. With
  `--configs`, the script creates the Incident CustomResourceDefinition, rendered from the chart,
  and deletes it on exit. It refuses to start when the cluster already has that
  CustomResourceDefinition, and it refuses `--not-kind`: kausa with `--incidents` sweeps every
  Incident in the cluster at its start, so a run would delete Incidents it did not create. Run it
  on a kind cluster used only for the bench. It also refuses to start while anything listens on
  `127.0.0.1:18010` (its proxy) or `127.0.0.1:19095` (kausa's metrics). The report's
  configuration sends to a webhook URL nobody answers; an idle kausa sends nothing, and without
  kurita's CustomResourceDefinition it logs that the source is missing, which is the idle case
  this measures. A few minutes for the three. Without `--configs` it prints the one line it
  always has, after the run directory's path.
- **Bar 2, a full fact queue.** Read from bar 4's run: `memory.txt` holds kausa's `VmRSS` and
  `VmHWM` (the high-water mark) in KiB, read from `/proc` on the kind node, `before` the failing
  owners and `after` the drain. `after hwm_kib` less `before rss_kib` bounds what the queue at
  its longest added. The unit test that pins the queue's bytes at the longest names
  (`src/report.rs`) is the bar; this is the recorded RSS beside it. Bar 4's owner names are
  `fail-NNNN`, not the longest names: the recorded figure is a floor, not the worst case.
- **Bar 3, the table at 500 entries.** Read from bar 8's run: `memory.txt`'s `table-full` line
  less its `idle` line. The unit test that pins the table's bytes is the bar.

## Bar 4: 1,024 failing workloads

```sh
tests/bench/measure-incidents.sh bar4 --image kausa:bench
```

It installs kausa with `incidents.enabled=true` and its defaults otherwise, creates about 10,000
parked Pods (`thousands-of-pods.py --parked`: Deployments whose Pods ask for a scheduler that
does not exist, so they stay Pending and no rule fires), waits for them and one minute more, then
creates 1,024 Deployments `fail-NNNN` of one replica each in `bench0028-failing-*`, whose Pods ask
for a node label no node has: 1,024 `D005` incidents with distinct fingerprints. It scrapes
kausa's counters once a second while they drain, for at most 40 minutes. 30 to 60 minutes in all;
`--owners` and `--pods` change the counts.

Three options added on 2026-12-09 for [0029's](../adr/0029-incident-end-report.md) bar 3, which
`measure-ends.sh bar3` passes: `--longest` gives the failing Deployments, their namespaces and
their containers the longest names that still yield Pods (`thousands-of-pods.py --longest`:
namespaces of 63 bytes, Deployments of 242, containers of 63); `--notify` turns notifications on
in `bar4`, in the `json` format, to the fake endpoint, as `bar8` has them, since the chart refuses
`incidents.reportRemediations` without them; and `--set K=V`, repeatable, adds a chart value to
kausa's install after the mode's own, in `bar4`, `bar5` and `bar8`. `run.txt` records each value,
`longest names: yes` and `notifications: json, to the fake endpoint`.

`summary.txt` holds, from `incidents_summary.py bar4`:

- `incident lines`, `detected events written`, `event write errors`, `facts dropped`, and the
  refusals by reason. The bar is 1,024 failing workloads: 1,024 `Detected` Events, 500 Incident
  creates, then 524 incidents answered `refused{table-full}`, since the table holds 500 entries.
  The bar passes with 1,024 incidents and Events, 500 creates and 524 `table-full` refusals.
- `incident creates (audit)` and `event writes (audit)`: the requests kausa's ServiceAccount
  made, from the audit log.
- `replicaset gets (audit)`: the owner lookup's metadata `get`s, their count, total, median and
  longest time in milliseconds, from the time each request was received to its response. This is
  how long the lookups held the fact slot, without a new metric.
- `drain_s (audit)`, from the first `incident` line to the last Event write or Incident create
  the audit log shows, and `drain_s (counters)`, to the first scrape at which the `Detected`
  Events written reached their final count; both against the 7.9 to 21.5 seconds of Events alone.
- `queue length, derived, max`: incidents logged less facts handled (Events written, writes
  failed, facts dropped) at each scrape. No gauge of the queue exists; this is a derivation.
- `memory added, after hwm less before rss`: `memory.txt`'s `after` high-water mark less its
  `before` RSS, in KiB.
- `kausa_watch_errors_total`, `kausa_watch_relists_total` and `kausa_watch_restarts_total`:
  `unchanged`, or `MOVED by N`, which fails the bar. kurita's watch errors, relists and restarts,
  the bar's other half, are read from kurita's own metrics during the same run.

**`bar4-slow`, an untested hypothesis.** The same run with the first 256 failing Deployments
carrying one 256,000-byte annotation, which the Deployment controller copies to their
ReplicaSets, so that each lookup's `get` returns that much more. It answers two bullets of the
ADR's "Not verified": "That a writer of Pods or ReplicaSets cannot lengthen a metadata `get` by
itself" and "That the reads' wait, added to the `Detected` Event's 10 seconds and the create's 10,
does not fill the fact queue (1,024) for other namespaces".
The ADR's item speaks of 1.5 MiB ReplicaSets; the API server allows at most 256 KiB of
annotations, so this is the largest the script can make, and whether it slows the `get`s at all,
in kind, is not known. A slower network to the API server (`netem` on the kind node) would slow
the `get`s another way; no script does it.

## Bar 5: a sweep of 1,000 Incidents

```sh
tests/bench/measure-incidents.sh bar5 --image kausa:bench
```

It installs kausa with incidents on, creates 1,000 Incidents in `bench0028-seed` as the context's
user (an admin: kausa's role cannot), each with the spec of the golden Incident
`tests/golden/incident-create-deployment.json`, restarts kausa, and waits at most 120 seconds for
the `incidents swept` line. A few minutes. `summary.txt` holds the count before, the sweep's
`deleted_by_cap` and `deleted_by_age`, its seconds from the `started` line, the count after,
`kausa_incidents_deleted_total{reason="cap"}`, `kausa_incident_sweep_errors_total` and the new
process's `kausa_watch_relists_total`. The bar passes with `deleted_by_cap=500` within 30
seconds, 500 left and no relist. It is the one mode that also runs off kind (`--not-kind`), with
no memory figure.

## Bar 7: the CEL cost on the oldest k3s

```sh
KAUSA_BENCH_CONTEXT=<context> tests/bench/measure-cel-cost.sh --not-kind <remediation-crd.yaml>
```

It renders the Incident CustomResourceDefinition from the chart and takes the Remediation
CustomResourceDefinition from the file you give: kurita's, such as
`tests/e2e/fixtures/kurita-remediation-crd.yaml`, rendered from kurita's chart at its commit
`55d9957`, the merge of its chart; the script never downloads or copies it (it prints the file's
path and SHA-256). For each, it prints a server-side dry run's answer and the create's, with their
exit codes, the conditions the API server set, and a verdict: `ACCEPTED and Established`,
`REFUSED, and the answer names the cost budget`, or `REFUSED, for a reason other than the cost
budget`. The bar asks for the oldest k3s kausa supports, whose version is yours to choose and
install; a kind cluster gives an early signal on kind's version only. **Both
CustomResourceDefinitions are cluster-scoped:** the script refuses to start when either exists,
and deletes them on exit, with every object of their kinds. Under a minute.

## Bar 8: more than 500 fingerprints in an hour

```sh
tests/bench/measure-incidents.sh bar8 --image kausa:bench [--refill]
```

It starts `tests/e2e/lib.sh`'s fake webhook on the host (it answers the first message 503 and the
rest 200), stores its URL and token in the Secret `kausa-notify`, and installs kausa with
incidents on and JSON notifications at `notifications.maxPerHour=3600`, the chart's highest. It
creates 520 Jobs in `bench0028-jobs`, one every 6 seconds (`--jobs`, `--interval`), each with a
deadline of one second and a node selector no node matches, so each fails as its own `D008`
incident; then it waits 600 seconds, until their Events are no longer fresh, and restarts kausa.
About 65 minutes. With `--refill`, it creates as many Jobs again under new names and restarts a
second time: about 130 minutes.

`summary.txt` holds, per phase: the `D008` incidents, the Incidents in the namespace (500
expected), the `table-full` refusals (20 or more), the `Detected` Events written against the
incidents, the notifications by outcome and the `detected` messages the webhook answered 200
(every incident's, since the cap is not reached); then, after each restart, its sweep and the
count after it. Restart 1 finds 500 Incidents and deletes none. Restart 2, after `--refill`, is
the bar's: its sweep must bring 1,000 back to 500 within 30 seconds. `memory.txt` holds `idle`
and `table-full` for bar 3.

## Probes of the ADR's "Not verified"

`probe-api.sh <probe> [--image kausa:bench]` prints each manifest it sends and each answer with
its exit code, and deletes what it created. `all` runs every probe with one installation of
kausa; on kind it installs kausa with incidents on, `settleSeconds=10`, and notifications to the
fake webhook.

- **`owner-uid`**, whether an ownerReference's `uid` is asked only to be non-empty: whether a
  Pod with `ownerReferences[0].uid: x`, naming a Deployment of zero replicas, is accepted, and how
  long the garbage collector takes to delete it. Up to 10 minutes.
- **`event-uid`**, an Event with `regarding.uid: x`: whether the API server accepts an
  `Unhealthy` Event whose `regarding.uid` is `x`, about a Pod that exists. Seconds.
- **`names`**, `..` or `?` in a looked-up name and an owner's name over 253 characters: the status
  and object of five metadata `get`s of a ReplicaSet made with kausa's own token (direct, `..`,
  `%2E%2E`, `x?y` and `x%3Fy`), and whether a Pod whose owner's name is 254 characters long is
  accepted. About a minute.
- **`revision`**, whether a ReplicaSet's revision only grows, and a ReplicaSet recreated under its
  name: each ReplicaSet's revision after a rollout and a `rollout undo`; then the sample's
  ReplicaSet deleted with `--cascade=orphan`, recreated and adopted, and the Incident of a new
  incident about its Pod, which should carry `revision-lookup-failed`. Up to 10 minutes.
- **`kind-pattern`**, `object.kind`'s pattern against a kind such as `fooBar`: the API server's
  answer to a CustomResourceDefinition of kind `fooBar`, kausa's `schema` refusal for a Pod owned
  by one of its objects, its `Detected` Event, no Incident, and on kind its `detected` message.
  A few minutes.

`names`, `revision` and `kind-pattern` need `--image`; `owner-uid` and `event-uid` need no
kausa. `names` reads the API server's address and certificate authority from the context's
entry with `kubectl config view --minify`, into a variable and a temporary file, and prints
neither. When the context holds no `certificate-authority-data`, it uses the file its
`certificate-authority` names; with neither, it refuses to run rather than skip the check of the
API server's certificate.
`kind-pattern` creates the cluster-scoped CustomResourceDefinition `foobars.bench.example.com`,
and refuses to start when it exists. The `revision` probe's first half is evidence; reading the
Deployment controller's source is the other half of that item, and no script does it.

## What is not automated

- **Bar 6, stored sizes.** On k3s with its default datastore (kine over SQLite), with one
  Incident and one Remediation stored, open the server node's
  `/var/lib/rancher/k3s/server/db/state.db` read-only with `sqlite3` and read the length of the
  stored value of the newest row whose key is the object's
  (`/registry/kausa.fedeam.com/incidents/<namespace>/<name>`, and kurita's equivalent). That
  value is the object as stored, `managedFields` included. kine's table and column names are not
  checked here (a hypothesis: table `kine`, columns `name` and `value`, newest by `id`); read
  `.schema` first. Record both sizes against the ADR's 2.5 KB and 7 KB. The bar is observational,
  and it reads a datastore on a node by hand, so no script does it.
- **"Whether a rollback onto the sample's ReplicaSet between the tick and the read reaches an
  undo proposal in kurita".** It needs kurita installed at its pinned version: roll the sample's
  Deployment back while one of its incidents is settling, and read whether kurita's Remediation
  for it proposes an undo. By hand, with kurita's own commands.
- **"That a forged Event yields an `inspect` that kurita's cluster window counts".** It needs
  kurita installed: create, as a user who may write Events, a `Detected` Event that kausa did not
  write, and read with kurita's own commands whether it is counted. By hand.
- **"How often the sample's owner-cache entry is absent or expired at the read",** which the ADR
  tests with bar 4 and an Incident about a Pod older than ten minutes, whose
  `sample.controller.revision` must be set. By hand, within a bar 4 run: let one failing Pod age
  past ten minutes before its incident settles (in a namespace named `bench0028-*`, a Deployment
  of one replica whose container exits with an error only after ten minutes, created when the run
  starts), then read its Incident's `spec.sample.controller.revision`, which must be present.
- **"The memory of a relist of the `remediations` watch with objects near the size limit".** It
  needs kurita's CustomResourceDefinition (`tests/e2e/fixtures/kurita-remediation-crd.yaml`,
  from kurita's chart at `55d9957`) and objects at its largest size; not automated.
- **The Raspberry Pi half of bars 1 to 4**, on the measurement cluster: `measure-start.sh` and
  `measure-incidents.sh bar5` take `--not-kind`; the others read memory and the audit log through
  the kind node and do not run there.

The other bullets of the ADR's "Not verified" have no script; each is covered, or not, as
follows:

- **"That one forged Incident every 120 seconds exactly leaves no gap":** the unit test
  `thirty_remediations_every_120_seconds_leave_no_gap_in_the_window` (`src/notify.rs`).
- **"Which Pod an Incident describes while two records of one name are held":** no test; a watch
  gap cannot be caused on demand from outside kausa, so a script could not place the deletion in
  one.
- **"Whether the API server can store an Incident and still give kausa no valid answer":** kausa's
  side only, against a fake server (`a_create_with_no_answer_ends_at_the_write_bound` and
  `a_failed_create_is_counted_keeps_nothing_and_marks_nothing`, `src/incidents.rs`); the kind half
  needs a proxy that holds the create's answer between kausa's Pod and the API server, which the
  bench does not have.
- **"That kausa's wall clock is never ahead of the API server's by more than the day less 6
  hours":** the sweep's age rule is tested with the time given
  (`the_sweep_deletes_by_age_after_the_incident_days_not_after_one_day`, `src/incidents.rs`); no
  script, since kind's nodes share the host's clock and kausa's image cannot set its own.
- **"Whether an admission webhook can put a text of its own in the reason kausa logs":**
  `a_refused_delete_is_logged_without_the_api_servers_message` (`src/history.rs`) covers the
  message, not the reason; no script, since it needs a validating webhook served with TLS inside
  the cluster, which the bench does not have.
- **"That `lead` sweeps the Incidents again once the hour has passed, and how a create answered
  with a success other than `201` is taken":** the pure tests
  `a_sweep_is_due_at_start_and_once_the_interval_has_passed` and
  `an_incident_sweep_that_completes_is_not_run_again_within_its_interval` (`src/run.rs`); no test
  answers a create with `200` or `202`, and no script, since the API server answers a create
  `201` and only a fake server can answer otherwise.
- **"That the restart case tells the new process's Incidents from old ones":** the kind
  end-to-end test, `tests/e2e/run.sh`, in its restart with 500 seeded Incidents; its two
  assumptions are not asserted, and no script could assert them from outside the API server.
- **"That a `/status` write cannot change `metadata` or `spec`, and that root CEL rules run on
  `/status` writes":** the first half is the `/status` patch of `tests/e2e/run.sh`; no case or
  script checks the second, which needs a rule that a `/status` write can break.
- **"Whether the Incident should take as its sample the first signal of the group whose values
  fit":** a choice left open to the implementation, not a behaviour to measure; no script.
