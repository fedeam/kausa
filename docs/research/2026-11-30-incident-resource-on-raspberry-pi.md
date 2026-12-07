# The Incident resource on Raspberry Pi

The "Conditions of acceptance" of [0028. Publish each incident as an immutable Incident that only
kausa writes, and report by webhook what kurita proposed for it, both off by
default](../adr/0028-incident-resource-and-remediation-report.md) were run on 2026-11-30 on three
Raspberry Pi 4 Model B (8 GB) with k3s v1.36.5, and bar 7 on a local k3s v1.32.0 in Docker. Bars
5 and 7 held as worded and bar 4 held for its burst, with its `get`s not counted; bar 1's memory
held only under a reading of "run-to-run spread", and its `can-i` matrix differed from the
previous release's by 0027's rule; bars 2 and 3 were **not shown**. This is the Pi half only:
the kind half with 10,000 Pods, and bar 8, were not run here; [The Incident resource in
kind](2026-12-07-incident-resource-in-kind.md) records them.

## What was run

- **Code:** kausa at `62cfcce`, the head of the pull request that implements 0028, as the
  candidate, and v0.6.3 as the previous release; kurita at its commit `8c37571`. kurita's ADRs
  are cited by number and title, without links: kurita is not published as of 2026-12-07.
- **Where:** three Raspberry Pi 4 Model B (8 GB) with k3s v1.36.5 and its default datastore,
  about 100 Pods of their own; and a local k3s v1.32.0 in Docker, for bar 7 and the stored bytes
  of bar 6. A health check (nodes Ready, no pressure, requests at most 90%, no restart or
  readiness change of any Pod outside the run's namespaces) ran every 60 seconds through the
  loaded parts: 100 samples, all ok.
- **How:** both charts namespaced, kurita at its chart's defaults, kausa with
  `incidents.readers.aggregate=false`. Memory is the kubelet's `rssBytes` of the container, which
  lags 11 to 19 seconds; the scripts of [Measure the Incident resource and the remediation
  report](../how-to/measure-incidents.md) where they take `--not-kind`, and by hand where they
  read memory or the audit log through a kind node.

## Result, bar by bar

| Bar | Result against 0028's wording | Numbers |
|---|---|---|
| 1, idle memory | Held, **under a reading** (below) | `rssBytes`, 10 rounds each: v0.6.3 min 420, median 420, max 428 KiB; the candidate min 416, median 426, max 460 KiB. Restarts 0. |
| 1, `can-i` matrix | **Changed** against v0.6.3, by 0027's rule only (below) | Unchanged in kausa's namespace and in `default`. In the watched namespace the candidate adds `create` and `patch` on `events.k8s.io` `events`. |
| 2, a full fact queue | **Not shown** | Peak minus idle 6.69 MiB. The queue's length, derived, peaked at 48 of 1,024: it was never full, so the figure does not test the bar. Names `fail-NNNN`, not the longest. |
| 3, the table at 500 | **Not shown** | The table full minus idle, 6.68 MiB: an upper bound, above the bar's 0.5 MiB, that holds what the allocator kept from the drain. kausa idle median 1.58 MiB, peak 8.27 MiB. |
| 4, as 0028 words it | Held for the burst, with the `get`s not counted | 1,024 failing Deployments: 1,024 `incident` lines and `Detected` Events, 0 event write errors, 0 facts dropped; 500 Incidents, 524 refused `table-full`, 0 refused `schema` or `starting`, 0 write errors. During the burst no watch error, relist or restart in kausa or kurita, no OOM kill. Drain 184.7 s, against the 7.9 to 21.5 s of Events alone in kind. The queue's length peaked at 48. kurita: 500 Remediations. |
| 4, kurita's half (its ADR 0008) | Held | 1,024 Incident creates in 15.555 s, drained in 51.872 s; 500 Remediations created, 524 ignored at the cap. Relists, watch restarts and leadership changes 0, in the burst and at idle. |
| 5, a sweep of 1,000 | Held, 3 runs | Each: 1,000 to 500, `deleted_by_cap` 500, by age 0, 0 sweep errors, 0 relists, 0 watch errors; 6.589, 7.146 and 7.119 s from start. |
| 6, stored sizes | Served on the Pis; stored locally only | Incident served 1,385 to 1,386 B, `managedFields` 541 B; Remediation served 1,141 B (1,635 to 1,636 B for some), `managedFields` 420 B (704 B). Local k3s v1.32.0: an Incident served 1,146 B, `managedFields` 474 B, **1,122 B stored** in the datastore. All under the estimates of 2.5 KB and 7 KB. |
| 7, the CEL cost | Held | k3s v1.32.0, the oldest the chart allows (`kubeVersion: >=1.32.0-0`): both CustomResourceDefinitions `ACCEPTED and Established`. The Pis' v1.36.5 too, as a supplement. |
| 8 | Not run | kind only. |

Method, bar by bar:

- **Bar 1.** Each release installed in turn over an empty namespace, incidents off, 10 rounds of
  `rssBytes` at idle; `kubectl auth can-i` as kausa's ServiceAccount in three namespaces, and the
  RBAC both charts render, compared offline.
- **Bars 2 and 3.** Read from the joint bar 4 run: idle is the median of the minute before the
  burst, the peak the highest sample from the burst to 20 s after the drain, and "the table full"
  the median from 20 to 80 s after the drain, while the 500 Incidents are still in the table.
- **Bar 4, as 0028 words it.** 1,024 Deployments over eight namespaces, each Pending on a node
  label no node has and with `progressDeadlineSeconds` 7200, so that only `D005` fired; kausa and
  kurita installed together; the counters read before, during and after.
- **Bar 4, kurita's half.** 1,024 Incidents written by one client about one crash-looping
  workload, with no kausa, as kurita's own research did in kind.
- **Bar 5.** 1,000 Incidents seeded, then kausa started; three runs.
- **Bar 6.** The served object read back with `kubectl get -o json`; the stored bytes read from
  the local k3s's datastore, of an Incident created by hand with `--field-manager=kausa`.
- **Bar 7.** `tests/bench/measure-cel-cost.sh --not-kind` against each k3s.

## Readings, and the wording of condition 1

- **Bar 1's memory is a reading.** The ADR does not define "the run-to-run spread". The run took
  it as the previous release's range over its 10 rounds: the candidate's median, 426 KiB, falls
  inside 420 to 428 KiB. Its maximum, 460 KiB, does not. Whether that reading is the bar's is the
  maintainer's call.
- **Condition 1's `can-i` matrix.** The condition read, at `62cfcce`: "With incidents off:
  kausa's idle memory within the run-to-run spread of its previous release, and the `kubectl
  auth can-i` matrix unchanged." Against v0.6.3 the matrix changes, by the rule of 0027's point 7
  (`create` and `patch` on `events.k8s.io` `events` in the watched namespaces, with or without an
  endpoint), merged and accepted in `4b85369`, after v0.6.3. 0028 does not add that rule: with
  incidents off, the RBAC the chart renders at `62cfcce` and at `4b85369` is the same in both
  scopes. Checked on 2026-12-07, for each of `v0.6.3`, `4b85369` and `62cfcce`:

  ```sh
  git archive <commit> charts/kausa | tar -x -C <dir>
  # --set rbac.scope=cluster, or --set rbac.scope=namespaced --set 'rbac.namespaces={team-a,team-b}'
  helm template kausa <dir>/charts/kausa --namespace kausa --kube-version 1.36.4 <scope values> |
    yq -o=json -I=0 'select(.kind == "ClusterRole" or .kind == "Role" or
      .kind == "ClusterRoleBinding" or .kind == "RoleBinding") |
      del(.metadata.labels) | del(.metadata.annotations)' | sort > <commit>-<scope>.rbac
  # then compare the files of two commits, scope by scope, with cmp and diff
  ```

  Result: `62cfcce` and `4b85369` render the same RBAC in each scope (2 objects in the cluster
  scope, 4 in the namespaced one); against v0.6.3 the only difference, in each Role or
  ClusterRole, is that rule. So the condition's wording was made explicit after the run: what
  0028 must not change is the matrix of `main` after 0027 (`4b85369`), and against v0.6.3 the
  only difference is 0027's rule. The run itself is not repeated, and no bar is marked as passed
  in the ADR.

## Findings for kausa

- **8 relists of the Event watch at idle.** In the joint run's 10-minute idle window, before the
  burst, `kausa_watch_relists_total{watch="events"}` went from 0 to 8, one for each watched
  namespace, while those namespaces had no Events; the Pod and Deployment watches stayed at 0,
  with no watch error or restart, and the count did not move during the burst. Cause not
  determined. Hypothesis: the Event watch's `resourceVersion` goes stale on k3s's datastore in a
  namespace with no Events. kurita's relists at idle: 0. Bar 4 counts relists during the burst,
  where there were none; whether these 8 count against it is the maintainer's call.
- **Not measured:**
  - the stored bytes on the Pis, and the size of their datastore before and after: they needed a
    shell on a node, which was not used;
  - the backdrop of 10,000 Pods, which the conditions put in kind, not on the Pis;
  - bar 4's `get`s of point 3's read and the time they held the slot: the Pis have no audit log.
    The API server's own counters give an upper bound: 1,024 `GET`s on ReplicaSets, a mean of
    5.3 ms, from all clients.

## Also seen

- The Events' time to live is one hour: the last Event of the run's namespaces was gone about an
  hour after their workloads were deleted.
- kausa's `Detected` Events carry `reportingComponent: kausa`; kurita's `Proposed` Events have an
  empty `reportingComponent` and `source.component: kurita`.
- At the end every object of the run was gone, the Pod count was back to the cluster's own, and
  the kubeconfig used was unchanged.
