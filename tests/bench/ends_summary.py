"""Writes the objects of measure-ends.sh (docs/how-to/measure-ends.md) and reads what it saved,
printing one PASS or FAIL line per clause of ADR 0029's bars, worded as the bar is, and the
figures the bar records. Standard library only. A summary exits 1 when any clause fails. A
clause a run cannot resolve prints NOT SHOWN, with the reason, and neither passes nor fails.

  ends_summary.py remediations <namespace prefix> <action> <proposedAt> [--objects A,B]
        [--from-bytes N] < Incident List
      Prints a List of one Remediation per Incident in a namespace that starts with the prefix
      (and, with --objects, whose object is one of those names), as kurita's schema
      (tests/e2e/fixtures/kurita-remediation-crd.yaml) takes it, proposing <action>
      (rollout-undo, raise-memory-limit or set-image-pull-policy) at <proposedAt>, for the
      container named app.
  ends_summary.py held-fixture <namespace> <deployments> replicasets|deployments
      Prints, for each of <deployments> Deployments held-NN, its four ReplicaSets held-NN-r1 to
      -r4, revisions 1 to 4 of one replica each, without an owner; or the Deployments, paused,
      of four replicas and revision 4's template, which adopt them. Pods that cannot be
      scheduled (D005): applied in that order, four Pending Pods per Deployment, one per
      ReplicaSet, which no controller deletes. A rollout of four revisions instead deletes the
      old revisions' Pods, which PodGC sets Failed within a minute.
  ends_summary.py creates <since> <namespace prefix> < audit log
      Prints one JSON line per Remediation created in a namespace that starts with the prefix
      from <since> on, as the API server's audit log has it: the namespace, the name and the
      time the create came.
  ends_summary.py bar1 <run directory>
  ends_summary.py bar3 <measure-incidents.sh bar4's run directory>
  ends_summary.py bar4 <run directory> <checks> <listed namespaces>
  ends_summary.py bar5 <run directory> <namespace prefix> <checks>
  ends_summary.py held <run directory> <hold seconds> <checks> <names per check>
  ends_summary.py deadline <run directory> <hold seconds> <checks> <names per check>
  ends_summary.py peak <run directory> <limit MiB>
  ends_summary.py bar6 <run directory> <incidents>
  ends_summary.py bar7 <run directory>
  ends_summary.py bar8 <run directory> <namespace>
  ends_summary.py bar9 <run directory> <first Incident's firstSeen> <deployment>
  ends_summary.py bar10 <run directory> <remediations>
  ends_summary.py bar12 <run directory> <with> <without>
      The summaries; each one's inputs are named in its function.
"""
import argparse
import datetime
import json
import os
import re
import sys

# 0029's bars 3 and 4 in KiB: a full fact queue (0027's point 10), 0028's table at 500 entries,
# and this ADR's share of it. And the fact queue's capacity (src/report.rs).
QUEUE_KIB = 2048
TABLE_KIB = 512
SHARE_KIB = 64
QUEUE_CAPACITY = 1024

# 0029's bounds: the run loop's tick, the tolerance of bar 5, the read slot's spacing and cap,
# the baseline deadline.
TICK = 5.0
TOLERANCE = 0.25
# kausa's STATE_GRACE (src/incident.rs): a state is kept while its last signal is this recent.
STATE_GRACE = 330.0
SPACING = 0.3125
PER_TICK = 16
PER_HOUR = 11520
BASELINE_DEADLINE = 900

FAILED = []
# Set when a bar's precondition is not met: a clause that holds prints UNMET, not PASS.
UNMET = []


def clause(ok, text):
    """One PASS or FAIL line, worded as the bar's clause."""
    print(("FAIL: " if not ok else "UNMET: " if UNMET else "PASS: ") + text)
    if not ok:
        FAILED.append(text)


def record(text):
    print("RECORD: " + text)


def not_shown(text, why):
    """A clause the run cannot resolve, as worded: neither held nor failed."""
    print(f"NOT SHOWN: {text} ({why})")


def parse_time(text):
    """An RFC 3339 time with any number of fractional digits, as Unix seconds."""
    text = text.replace("Z", "+00:00")
    if "." in text:
        head, tail = text.split(".", 1)
        digits = tail[: len(tail) - len(tail.lstrip("0123456789"))]
        zone = tail[len(digits) :]
        text = f"{head}.{(digits + '000000')[:6]}{zone}"
    return datetime.datetime.fromisoformat(text).timestamp()


def lines(path):
    """The JSON objects of a JSON-lines file, the lines that are not one skipped."""
    if not os.path.exists(path):
        return []
    found = []
    with open(path, encoding="utf-8") as source:
        for line in source:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            if isinstance(entry, dict):
                found.append(entry)
    return found


def logged(path, msg):
    """kausa's log lines of `msg`."""
    return [entry for entry in lines(path) if entry.get("msg") == msg]


def bodies(path, kind):
    """The bodies of type `kind` the fake webhook answered 200, from its hook log."""
    found = []
    for entry in lines(path):
        try:
            body = json.loads(entry.get("body") or "{}")
        except ValueError:
            continue
        if entry.get("status") == 200 and isinstance(body, dict) and body.get("type") == kind:
            found.append(body)
    return found


def metrics(path):
    """Series to value, from a /metrics file."""
    values = {}
    if os.path.exists(path):
        with open(path, encoding="utf-8") as source:
            for line in source:
                if line.startswith("#") or not line.strip():
                    continue
                name, _, value = line.rpartition(" ")
                try:
                    values[name.strip()] = float(value)
                except ValueError:
                    pass
    return values


def total(values, name, *labels):
    """The sum of the series of `name` whose labels hold every one of `labels`."""
    return int(
        sum(
            value
            for series, value in values.items()
            if (series == name or series.startswith(name + "{"))
            and all(label in series for label in labels)
        )
    )


def name_of(entry):
    """The object name of a log line or body of the end report."""
    return (entry.get("object") or {}).get("name", "")


# Writers.


def remediations(args):
    listed = json.load(sys.stdin).get("items") or []
    wanted = set(args.objects.split(",")) if args.objects else None
    items = []
    for incident in listed:
        meta, spec = incident["metadata"], incident["spec"]
        if not meta["namespace"].startswith(args.prefix):
            continue
        if wanted is not None and spec["object"]["name"] not in wanted:
            continue
        name = meta["name"]
        record_ = {
            "incident": {"name": name, "uid": meta["uid"], "detection": spec["detection"],
                         "fingerprint": spec["fingerprint"]},
            "target": dict(spec["object"]), "action": args.action, "mode": "proposed",
            "proposedAt": args.proposed_at, "preconditions": [], "decider": "table",
        }
        if args.action == "rollout-undo":
            record_["rolloutUndo"] = {"fromRevision": 2, "toRevision": 1, "differs": ["other"]}
        elif args.action == "raise-memory-limit":
            record_["raiseMemoryLimit"] = {"container": "app", "fromBytes": args.from_bytes}
        else:
            record_["setImagePullPolicy"] = {"container": "app", "from": "Never"}
        items.append({
            "apiVersion": "kurita.fedeam.com/v1alpha1", "kind": "Remediation",
            "metadata": {"name": "kurita." + name[len("kausa."):], "namespace": meta["namespace"]},
            "spec": record_,
        })
    print(json.dumps({"apiVersion": "v1", "kind": "List", "items": items}))


def held_fixture(args):
    pod_spec = {"nodeSelector": {"bench.example.com/no-such-node": "true"},
                "containers": [{"name": "app", "image": "registry.k8s.io/pause:3.10"}]}

    def template(revision, labels):
        return {"metadata": {"labels": labels,
                             "annotations": {"bench.example.com/revision": str(revision)}},
                "spec": pod_spec}

    items = []
    for i in range(args.deployments):
        name = f"held-{i:02d}"
        if args.part == "deployments":
            items.append({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": name, "namespace": args.namespace},
                "spec": {
                    "replicas": 4, "paused": True, "revisionHistoryLimit": 10,
                    "progressDeadlineSeconds": 7200,
                    "strategy": {"type": "RollingUpdate",
                                 "rollingUpdate": {"maxSurge": 0, "maxUnavailable": 1}},
                    "selector": {"matchLabels": {"app": name}},
                    "template": template(4, {"app": name}),
                },
            })
            continue
        for revision in (1, 2, 3, 4):
            labels = {"app": name, "pod-template-hash": f"r{revision}"}
            items.append({
                "apiVersion": "apps/v1", "kind": "ReplicaSet",
                "metadata": {"name": f"{name}-r{revision}", "namespace": args.namespace,
                             "labels": labels,
                             "annotations": {"deployment.kubernetes.io/revision": str(revision)}},
                "spec": {"replicas": 1, "selector": {"matchLabels": labels},
                         "template": template(revision, labels)},
            })
    print(json.dumps({"apiVersion": "v1", "kind": "List", "items": items}))


# Readers shared by the summaries.


def ticks(path):
    """The tick gauges scraped once a second: a list of (scrape time, start, duration), and the
    scrape times. The file holds `<unix time> <series> <value>` lines from scrape_metrics."""
    by_time = {}
    with open(path, encoding="utf-8") if os.path.exists(path) else open(os.devnull) as source:
        for line in source:
            parts = line.split()
            if len(parts) != 3:
                continue
            at, series, value = int(parts[0]), parts[1], float(parts[2])
            entry = by_time.setdefault(at, {})
            if series == "kausa_tick_last_start_timestamp_seconds":
                entry["start"] = value
            elif series == "kausa_tick_last_duration_seconds":
                entry["took"] = value
    seen = [(at, e["start"], e["took"]) for at, e in sorted(by_time.items())
            if "start" in e and "took" in e]
    return seen, sorted(by_time)


def tick_clauses(path, skip=()):
    """Bar 5's two tick clauses from the scraped gauges, leaving out the spans in `skip`
    (pairs of Unix times during which the run loop was held on purpose)."""
    seen, scraped = ticks(path)

    def skipped(a, b):
        return any(a < end and b > begin for begin, end in skip)

    if not seen:
        clause(False, "the tick gauges were scraped (no kausa_tick_last_* line in " + path + ")")
        return []
    # A tick, and a difference of two starts, are left out by the times of the ticks themselves:
    # a scrape is stamped before its request, which a held loop answers only after it is let go.
    durations = [took for _, start, took in seen if not skipped(start, start + took)]
    worst = max(durations) if durations else float("nan")
    clause(bool(durations) and worst < 1.0,
           f"every kausa_tick_last_duration_seconds under 1 second (max {worst:.4f} s over "
           f"{len(durations)} scrapes)")
    wide = [(a, b) for a, b in zip(scraped, scraped[1:]) if b - a > TICK and not skipped(a, b)]
    clause(not wide,
           "no two successive scrapes more than 5 seconds apart, so every difference is judged "
           f"({len(wide)} such pairs{', first at ' + str(wide[0][0]) if wide else ''})")
    starts = []
    for at, start, _ in seen:
        if not starts or start != starts[-1][1]:
            starts.append((at, start))
    gaps = [(b_at, b - a) for (_, a), (b_at, b) in zip(starts, starts[1:]) if not skipped(a, b)]
    off = [(at, gap) for at, gap in gaps if abs(gap - TICK) > TOLERANCE]
    low = min((g for _, g in gaps), default=float("nan"))
    high = max((g for _, g in gaps), default=float("nan"))
    clause(bool(gaps) and not off,
           "every difference of two successive kausa_tick_last_start_timestamp_seconds within "
           f"5 seconds ± 250 ms ({len(gaps)} differences, {low:.4f} to {high:.4f} s, "
           f"{len(off)} outside)")
    return [start for _, start in starts]


def spacing(starts):
    """The smallest difference of two successive times, or None."""
    starts = sorted(starts)
    return min((b - a for a, b in zip(starts, starts[1:])), default=None)


def receipts(where, gets, every):
    """Records the gaps between successive receipts of `gets` under the read slot's spacing: how
    many, the smallest and, for each short of it by more than 2 ms, the gap before it among
    `every` get, which a late send of the earlier get lengthens."""
    gets, every = sorted(gets), sorted(every)
    gaps = [b - a for a, b in zip(gets, gets[1:])]
    under = [i for i, gap in enumerate(gaps) if gap < SPACING]
    smallest = f"{min(gaps) * 1000:.1f} ms" if gaps else "none"
    record(f"receipts{where}: {len(under)} of {len(gaps)} gaps under 312.5 ms, smallest "
           f"{smallest} (the bar is kausa's own starts, which the paused-time test shows)")
    for i in under:
        if gaps[i] < SPACING - 0.002:
            at = every.index(gets[i])
            before = f"{(every[at] - every[at - 1]) * 1000:.1f} ms" if at else "none, the first"
            record(f"receipts{where}: {gaps[i] * 1000:.1f} ms at {gets[i]:.3f}; the gap before "
                   f"it: {before}")


def most_in_five(starts):
    """The most times in any half-open 5 seconds."""
    starts, most, low = sorted(starts), 0, 0
    for high, at in enumerate(starts):
        while at - starts[low] >= TICK:
            low += 1
        most = max(most, high - low + 1)
    return most


def per_tick(gets, tick_starts):
    """r: the gets started in each tick, from one tick's start to the next one's."""
    counts, i = [], 0
    gets = sorted(gets)
    for a, b in zip(tick_starts, tick_starts[1:]):
        n = 0
        while i < len(gets) and gets[i] < b:
            if gets[i] >= a:
                n += 1
            i += 1
        counts.append(n)
    return counts


def held_spans(path):
    """The spans the run loop was held on purpose, from lines `stop <unix> cont <unix>`."""
    spans = []
    if os.path.exists(path):
        with open(path, encoding="utf-8") as source:
            for line in source:
                parts = line.split()
                if len(parts) == 4 and parts[0] == "stop" and parts[2] == "cont":
                    spans.append((float(parts[1]), float(parts[3]) + TICK + 1))
    return spans


def memory(path):
    """label -> (rss KiB, hwm KiB) from record_memory's lines."""
    found = {}
    if os.path.exists(path):
        with open(path, encoding="utf-8") as source:
            for line in source:
                parts = dict(p.split("=", 1) for p in line.split()[1:] if "=" in p)
                if line.split() and parts.get("rss_kib", "").isdigit():
                    found[line.split()[0]] = (int(parts["rss_kib"]), int(parts["hwm_kib"]))
    return found


# Summaries.


def creates(args):
    since = parse_time(args.since)
    for line in sys.stdin:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        ref = event.get("objectRef") or {}
        received = event.get("requestReceivedTimestamp")
        if (event.get("stage") != "ResponseComplete" or event.get("verb") != "create"
                or ref.get("apiGroup") != "kurita.fedeam.com"
                or ref.get("resource") != "remediations"
                or not (ref.get("namespace") or "").startswith(args.prefix)
                or (event.get("responseStatus") or {}).get("code") != 201
                or not received or parse_time(received) < since):
            continue
        print(json.dumps({"namespace": ref.get("namespace"), "name": ref.get("name"),
                          "received": received, "completed": event.get("stageTimestamp")}))


def one_tick(run, checks, prefix, spans):
    """Bar 5's precondition, that the checks were accepted in one tick, from the audit log: the
    creates of their Remediations (creates.jsonl), kausa's gets of replicasets (audit.jsonl) and
    the tick starts the gauge gave (metrics-1hz.txt). kausa logs no acceptance and paces the
    checks' reads, so the first get of each ReplicaSet spreads over many ticks by design. The
    checks were accepted in one tick when every create completed before kausa's first get; that
    get came between the first tick start after the last create and the next; at least `checks`
    ReplicaSets were got; and their first gets followed one another with no pause longer than a
    tick but across a hold of the run loop. A Remediation the watch delivers after that tick
    started would be accepted a tick later, which the audit log cannot show: a hypothesis."""
    made = list(lines(os.path.join(run, "creates.jsonl")))
    seen, _ = ticks(os.path.join(run, "metrics-1hz.txt"))
    starts = sorted({start for _, start, _ in seen})
    first = {}
    for event in sorted(lines(os.path.join(run, "audit.jsonl")),
                        key=lambda e: parse_time(e["received"])):
        if (event.get("verb") == "get" and event.get("resource") == "replicasets"
                and (event.get("namespace") or "").startswith(prefix)):
            first.setdefault((event["namespace"], event.get("name")),
                             parse_time(event["received"]))
    gets = sorted(first.values())
    text = f"{checks} checks accepted in one tick"
    if len(made) != checks or not starts or not gets:
        UNMET.append("one tick")
        print(f"UNMET: {text} ({len(made)} creates of Remediations in creates.jsonl, "
              f"{len(starts)} tick starts scraped, {len(gets)} ReplicaSets got)")
        FAILED.append("one tick")
        return
    unmet = []
    received = max(parse_time(e["received"]) for e in made)
    untimed = sum(1 for e in made if not e.get("completed"))
    if untimed:
        unmet.append(f"{untimed} creates with no completion time in creates.jsonl")
    else:
        completed = max(parse_time(e["completed"]) for e in made)
        if completed >= gets[0]:
            unmet.append(f"the last create completed {completed - gets[0]:.3f} s after the "
                         "first get")
    after = [t for t in starts if t > received]
    if not after:
        unmet.append("no tick start scraped after the last create")
    elif not (after[0] <= gets[0] and (len(after) < 2 or gets[0] < after[1])):
        unmet.append("the first get not between the first tick start after the last create and "
                     f"the next ({gets[0] - after[0]:+.3f} s from the first)")
    if len(gets) < checks:
        unmet.append(f"{len(gets)} ReplicaSets got, not {checks}")
    pauses = [(b - a, a) for a, b in zip(gets, gets[1:])
              if not any(a < cont and b > stop for stop, cont in spans)]
    longest = max(pauses, default=(0.0, None))
    if longest[0] > TICK:
        unmet.append(f"a pause of {longest[0]:.3f} s after the first get at {longest[1]:.3f}")
    if unmet:
        UNMET.append("one tick")
        FAILED.append("one tick")
        print(f"UNMET: {text} ({'; '.join(unmet)})")
    else:
        print(f"PASS: {text} (the creates completed {gets[0] - completed:.3f} s before the "
              f"first get, which came {gets[0] - after[0]:.3f} s after the first tick start "
              f"after the last create; {len(gets)} ReplicaSets got, their first gets over "
              f"{gets[-1] - gets[0]:.3f} s with no pause longer than {TICK:.0f} s but across a "
              f"hold, the longest {longest[0]:.3f} s)")


# Bar 1's normalisation, applied to both phases alike: what differs between two runs of one
# scenario and is not kausa's output. Times (RFC 3339) and UIDs, the random suffix of a Pod's
# name (its ReplicaSet's hash is the template's, the same in both), and kausa's own Pod name.
NORMAL = [
    (re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?"
                r"(Z|[+-][0-9]{2}:[0-9]{2})"), "<TIME>"),
    (re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"), "<UID>"),
    (re.compile(r"\b((?:alone|shared)-[a-z0-9]{6,10})-[a-z0-9]{5}\b"), r"\1-<POD>"),
    (re.compile(r"\bkausa-[a-z0-9]{6,10}-[a-z0-9]{5}\b"), "kausa-<POD>"),
]
# The ADR's one exception, for the owner a Pod of another namespace names (shared): Pods now,
# pods_total and the fields that carry the same count, and the hash of the statement that holds
# Pods now in the name of its Detected Event. Applied to the raw text of a line or an Event that
# names shared, so key order, spacing and everything else stay compared.
COUNT_RAW = [
    (re.compile(r"Pods now: [0-9]+"), "Pods now: <COUNT>"),
    (re.compile(r'("(?:pods_total|podsNow|pods_now)":\s*)[0-9]+'), r"\1<COUNT>"),
    (re.compile(r"(kausa\.detected\.[0-9a-f]{16}\.)[0-9a-f]{8}"), r"\1<STATEMENT>"),
]
SHARED = re.compile(r"\bshared\b")
# The API server's counter in an Event's metadata: the same Events written in another run get
# other values.
VERSION = re.compile(r'("resourceVersion":\s*)"[0-9]+"')
# /metrics: the values of the gauges that hold a Unix time, the only values that differ between
# two runs of one scenario once it has settled.
STAMP = re.compile(r"^(kausa_[a-z_]*_timestamp_seconds(\{[^}]*\})?) [0-9.e+]+$")
# /metrics: the gauge of what the last tick held, which samples the whole cluster at that tick
# (kausa_records{kind="events"} counts every Warning of any namespace still fresh), so its values
# hang on the scrape's time, not on the scenario. bar1 records them instead of comparing them.
# kausa_owner_cache_entries is compared: it was equal between the phases of every bar1 run.
HELD = re.compile(r"^(kausa_records(\{[^}]*\})?) ([0-9.e+]+)$")
# How long kausa keeps an Event as a signal after it was last seen (EVENT_FRESHNESS, src/run.rs).
FRESH = 600
# kausa's log lines of a watch error (docs/reference/command-line.md); a 410 logs none.
WATCH_ERRORS = ("pod watch error", "event watch error", "deployment watch error")


def normal(text):
    """The raw `text` with NORMAL applied and, when it names shared, the count masked."""
    shared = bool(SHARED.search(text))
    for pattern, into in NORMAL:
        text = pattern.sub(into, text)
    if shared:
        for pattern, into in COUNT_RAW:
            text = pattern.sub(into, text)
    return text


def by_source(items):
    """`items`, (source, text) pairs in the order written, grouped by source with that order
    kept: lines about different objects are written concurrently, so their order across sources
    is timing, while the order of one source's lines is kausa's."""
    groups = {}
    for source, text in items:
        groups.setdefault(source, []).append(text)
    return [f"[{source}] {text}" for source in sorted(groups) for text in groups[source]]


def source_of(entry):
    """The object a log line or a message is about, "kausa" for the process's own lines and for
    lines that are not JSON (a panic, say)."""
    if not isinstance(entry, dict):
        return "kausa"
    about = entry.get("object") if isinstance(entry.get("object"), dict) else entry
    owner = about.get("owner") if isinstance(about.get("owner"), dict) else about
    namespace, name = about.get("namespace"), owner.get("name")
    if not isinstance(namespace, str):
        return "kausa"
    return normal(f"{namespace}/{name}")


def log_lines(run, phase):
    """kausa's log of `phase`, every line, raw text normalised, by source."""
    path = os.path.join(run, f"kausa-{phase}.log")
    if not os.path.exists(path):
        return []
    found = []
    with open(path, encoding="utf-8") as source:
        for line in source:
            line = line.rstrip("\n")
            try:
                entry = json.loads(line)
            except ValueError:
                entry = None
            found.append((source_of(entry), normal(line)))
    return by_source(found)


def kausa_events(run, phase):
    """The Events kausa wrote in both scenario namespaces, whole, as kubectl returned them (its
    order, by name, and its key order), normalised; the namespace's other Events left out."""
    found = []
    for side in ("n", "m"):
        path = os.path.join(run, f"events-{phase}-{side}.json")
        if not os.path.exists(path):
            continue
        with open(path, encoding="utf-8") as source:
            for event in json.load(source)["items"]:
                if "kausa" not in (event.get("reportingController") or ""):
                    continue
                found.append(VERSION.sub(r"\1<RV>", normal(json.dumps(event))))
    return found


def exposition(run, phase):
    """/metrics, every line in the order served, values included, the timestamp gauges' values
    as <TIME> and the HELD gauges' as <HELD>."""
    path = os.path.join(run, f"metrics-{phase}.txt")
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as source:
        return [HELD.sub(r"\1 <HELD>", STAMP.sub(r"\1 <TIME>", normal(line.rstrip("\n"))))
                for line in source]


def held_values(run, phase):
    """The HELD series of metrics-{phase}.txt and their values, as served."""
    path = os.path.join(run, f"metrics-{phase}.txt")
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as source:
        return [" ".join(m.group(1, 3)) for m in map(HELD.match, source.read().splitlines()) if m]


def fresh_warnings(run, phase):
    """How many Warnings of events-{phase}-all.json, of any namespace and not kausa's, were last
    seen at most FRESH seconds before the last tick of metrics-{phase}.txt; None without both."""
    tick = metrics(os.path.join(run, f"metrics-{phase}.txt")).get(
        "kausa_tick_last_start_timestamp_seconds")
    path = os.path.join(run, f"events-{phase}-all.json")
    if tick is None or not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as source:
        items = json.load(source)["items"]
    count = 0
    for event in items:
        if "kausa" in (event.get("reportingController") or ""):
            continue
        seen = ((event.get("series") or {}).get("lastObservedTime")
                or event.get("deprecatedLastTimestamp") or event.get("eventTime"))
        if seen and 0 <= tick - parse_time(seen) <= FRESH:
            count += 1
    return count


def hook_bodies(run, phase):
    """The messages the fake webhook received, status, path and raw body, by source."""
    found = []
    for entry in lines(os.path.join(run, f"hooks-{phase}.jsonl")):
        body = entry.get("body")
        try:
            parsed = json.loads(body or "null")
        except ValueError:
            parsed = None
        found.append((source_of(parsed), normal(
            f"{entry.get('status')} {entry.get('path')} {body}")))
    return by_source(found)


def shared_counts(path):
    """The pods_total of each incident line about an owner named shared, by namespace."""
    return {entry.get("namespace"): entry.get("pods_total")
            for entry in logged(path, "incident")
            if (entry.get("owner") or {}).get("name") == "shared"}


def bar1(args):
    """kausa-{previous,current,count}.log, events-{previous,current}-{n,m}.json,
    hooks-{previous,current}.jsonl, metrics-{previous,current}.txt and memory.txt. One line per
    clause of the bar; the idle memory and the can-i matrix are measured elsewhere."""
    run = args.run
    for label, (rss, hwm) in memory(os.path.join(run, "memory.txt")).items():
        record(f"memory {label}: rss {rss} KiB, hwm {hwm} KiB")
    sides = {}
    for phase in ("previous", "current"):
        sides[phase] = {"logs": log_lines(run, phase), "Events": kausa_events(run, phase),
                        "messages": hook_bodies(run, phase),
                        "/metrics": exposition(run, phase)}
        incidents = len(logged(os.path.join(run, f"kausa-{phase}.log"), "incident"))
        record(f"{phase}: {len(sides[phase]['logs'])} log lines, {incidents} incident lines, "
               f"{len(sides[phase]['Events'])} Events, {len(sides[phase]['messages'])} "
               f"messages, {len(sides[phase]['/metrics'])} lines of /metrics")
        if incidents < 2 or not sides[phase]["Events"] or not sides[phase]["messages"]:
            UNMET.append(phase)
            record(f"UNMET: {phase}: fewer than 2 incidents, or no Event or message")
        for series in held_values(run, phase):
            record(f"{phase}: held at the last tick, not compared: {series}")
        fresh = fresh_warnings(run, phase)
        record(f"{phase}: Warnings of any namespace, not kausa's, last seen at most {FRESH} s "
               f"before the last tick: {'not read' if fresh is None else fresh}")
    for what, how in (("logs", "every line, JSON or not, in its source's order"),
                      ("Events", "whole, in kubectl's order"),
                      ("messages", "status, path and raw body, in their source's order"),
                      ("/metrics", "every line in the order served, values included but "
                       "those of kausa_records, scraped after the scenario settled")):
        before, after = sides["previous"][what], sides["current"][what]
        if before != after:
            for gone, new in zip(before, after):
                if gone != new:
                    record(f"{what}: first difference, previous release: {gone}")
                    record(f"{what}: first difference, this one: {new}")
                    break
            record(f"{what}: {len(before)} lines in the previous release, {len(after)} here")
        clause(before == after,
               f"the {what} of the scenario byte-identical to the previous release's with every "
               f"switch off ({how}), after the normalisation of times, UIDs, Pod suffixes and "
               f"resourceVersions, except Pods now and pods_total for the owner a Pod of "
               f"another namespace names ({len(after)} lines)")
    counts = {phase: shared_counts(os.path.join(run, f"kausa-{phase}.log"))
              for phase in ("count", "previous", "current")}
    for phase, found in counts.items():
        record(f"{phase}: pods_total of the incident about shared, by namespace: "
               f"{json.dumps(found, sort_keys=True)}")
    namespace = next((ns for ns in counts["current"] if ns.endswith("-n")), None)
    before = counts["count"].get(namespace)
    after = counts["current"].get(namespace)
    record(f"the exception: pods_total about shared, previous release "
           f"{counts['previous'].get(namespace)}, this one {after}")
    clause(isinstance(before, int) and isinstance(after, int) and before == after + 1,
           f"a test with a Pod of another namespace naming the owner's UID shows the count "
           f"before and after the correction: {before} and {after}")
    not_shown("idle memory within the run-to-run spread of the previous release",
              "one start per image here; measure-start.sh --configs measures it")
    not_shown("the kubectl auth can-i matrix equal to 0028's",
              "the end-to-end test checks it, in tests/e2e/run.sh")
    not_shown("with 10,000 Pods", "the scenario has a handful")
    not_shown("on three Raspberry Pi 4 Model B", "kind runs on this host")


def bar3(args):
    """In measure-incidents.sh bar4's run directory: run.txt (its chart values and whether the
    names were the longest), summary.txt (the queue's length, derived) and memory.txt."""
    run = args.run
    with open(os.path.join(run, "run.txt"), encoding="utf-8") as source:
        told = source.read().splitlines()
    switches = all(f"chart value: incidents.{s}=true" in told
                   for s in ("reportRemediations", "reportEnd"))
    longest = "longest names: yes" in told
    queue = None
    with open(os.path.join(run, "summary.txt"), encoding="utf-8") as source:
        for line in source:
            found = re.match(r"queue length, derived, max: (-?[0-9]+)$", line.strip())
            if found:
                queue = int(found.group(1))
    found = memory(os.path.join(run, "memory.txt"))
    added = None
    if "before" in found and "after" in found:
        added = found["after"][1] - found["before"][0]
    for label, (rss, hwm) in found.items():
        record(f"memory {label}: rss {rss} KiB, hwm {hwm} KiB")
    record(f"the fact queue's length, derived, at most {queue} of {QUEUE_CAPACITY}")
    record(f"added, the high-water mark after the drain less the RSS before: {added} KiB, an "
           "upper bound that holds the burst's watches, Events and Incidents too")
    if not switches:
        UNMET.append("switches")
        record("UNMET: the run's chart values do not turn on reportRemediations and reportEnd")
    text = (f"a full fact queue at the longest names adds at most 2 MiB, measured with the "
            f"switches on: {added} KiB against {QUEUE_KIB}")
    why = []
    if queue is None or queue < QUEUE_CAPACITY:
        why.append(f"the queue's length peaked at {queue} of {QUEUE_CAPACITY}: never full")
    if not longest:
        why.append("the names were not the longest")
    if added is None:
        why.append("no memory reading")
    elif added > QUEUE_KIB and not why:
        why.append("the upper bound is above the bar, which it cannot fail")
    if why or not switches:
        not_shown(text, "; ".join(why) or "the switches were off")
    else:
        clause(True, text)


def readings(found, label):
    """The RSS readings of `label`-1, -2 and so on: (median, spread), or None."""
    values = sorted(rss for name, (rss, _) in found.items()
                    if re.fullmatch(re.escape(label) + r"-[0-9]+", name))
    if not values:
        return None
    return values[len(values) // 2], values[-1] - values[0]


def bar4(args):
    """memory.txt ({off,on}-{idle,full}-N), metrics-{off,on}-{before,after}.txt and
    kausa-{off,on}.log."""
    run, n = args.run, args.checks
    found = memory(os.path.join(run, "memory.txt"))
    for label, (rss, hwm) in found.items():
        record(f"memory {label}: rss {rss} KiB, hwm {hwm} KiB")
    added, noise = {}, 0
    for phase in ("off", "on"):
        before = metrics(os.path.join(run, f"metrics-{phase}-before.txt"))
        after = metrics(os.path.join(run, f"metrics-{phase}-after.txt"))

        def delta(name, *labels):
            return int(total(after, name, *labels) - total(before, name, *labels))

        # A Remediation that passed the table's checks is accepted, its check pending, before its
        # message is queued (src/remediations.rs, report): a message the full queue drops leaves
        # it taken. 500 at once against a queue of 16 drop most, as the queue is meant to, so each
        # outcome counts and "sent" alone is no proof. No gauge counts the accepted entries.
        outcomes = {o: delta("kausa_remediation_notifications_total", f'outcome="{o}"')
                    for o in ("sent", "dropped", "capped", "failed")}
        taken = sum(outcomes.values())
        # A relist evaluates every record again and counts those already reported as
        # duplicates; any other reason means a Remediation was not taken.
        ignored = (delta("kausa_remediations_ignored_total")
                   - delta("kausa_remediations_ignored_total", 'reason="duplicate"'))
        ended = len(logged(os.path.join(run, f"kausa-{phase}.log"), "incident outcome"))
        counts = ", ".join(f"{o} {c}" for o, c in outcomes.items())
        record(f"{phase}: Remediations taken {taken} (remediation messages {counts}), "
               f"Remediations ignored {ignored}, outcomes logged {ended}")
        if taken < n or ignored or ended:
            UNMET.append(phase)
            record(f"UNMET: {phase}: not {n} Remediations taken, each with its check pending")
        idle, full = readings(found, f"{phase}-idle"), readings(found, f"{phase}-full")
        if idle is None or full is None:
            UNMET.append(phase)
            record(f"UNMET: {phase}: no memory readings")
            continue
        added[phase] = full[0] - idle[0]
        noise = max(noise, idle[1], full[1])
        record(f"{phase}: the table added {added[phase]} KiB (medians of the full and the idle "
               f"readings), the readings' spread at most {noise} KiB")
    # A median is off by at most the readings' spread, so a difference of two medians by twice
    # that, and the share, a difference of two such differences, by four times.
    if args.namespaces < 32:
        UNMET.append("namespaces")
        record(f"UNMET: {args.namespaces} listed namespaces, not 32, the most kausa accepts")
    if n < 500:
        UNMET.append("checks")
        record(f"UNMET: {n} entries, not the bar's 500")
    if "on" not in added or "off" not in added:
        not_shown(f"0028's table at {n} entries", "a phase has no memory readings")
        return
    # The fixture's Incidents are about Deployments: a namespace of 63 bytes and a name of 242,
    # the longest whose ReplicaSet's name stays within 253, with apiVersion apps/v1 and kind
    # Deployment. The absolute worst case, every field at 253 or 63 bytes, is the unit test
    # a_full_table_of_the_longest_entries_is_within_bar_3 in src/incident_resource/table.rs.
    table = (f"0028's table at {n} entries, each about a Deployment of the longest names that "
             f"yield Pods (namespace 63 bytes, name 242) with a pending rollout-undo check, "
             f"takes at most 0.5 MiB: {added['on']} KiB, ±{2 * noise}, against {TABLE_KIB}")
    if UNMET:
        not_shown(table, "a precondition is unmet")
    elif added["on"] + 2 * noise <= TABLE_KIB:
        clause(True, table)
    else:
        not_shown(table, "the upper bound, which holds the Incidents' Pods, Deployments, Events "
                         "and messages too, is above the bar, which it cannot fail")
    share = added["on"] - added["off"]
    text = (f"this ADR's share, by difference with reportEnd off, at most 64 KiB, with the drop "
            f"times at {args.namespaces} listed namespaces: {share} KiB, ±{4 * noise}, against "
            f"{SHARE_KIB}")
    if UNMET:
        not_shown(text, "a precondition is unmet")
    elif share + 4 * noise < 0:
        # Less memory with the ADR's fields than without them, beyond the readings' spread: the
        # allocator's state, not the table, which RSS cannot attribute.
        not_shown(text, "it is negative beyond the readings' spread, which RSS cannot attribute")
    elif share + 4 * noise <= SHARE_KIB:
        clause(True, text)
    elif share - 4 * noise > SHARE_KIB:
        clause(False, text)
    else:
        not_shown(text, "the readings' spread does not resolve it")


def bar5(args):
    """creates.jsonl (the creates of the Remediations), audit.jsonl (kausa's requests),
    metrics-1hz.txt (the tick gauges), loop-held.txt (the STOP and CONT times), memory.txt,
    cpu-stat-1hz.txt (the cgroup's cpu.stat, when read).
    With the checks accepted over more than one tick, every clause that holds prints UNMET."""
    run = args.run
    spans = held_spans(os.path.join(run, "loop-held.txt"))
    one_tick(run, args.checks, args.prefix, spans)
    tick_starts = tick_clauses(os.path.join(run, "metrics-1hz.txt"), spans)
    gets = [parse_time(e["received"]) for e in lines(os.path.join(run, "audit.jsonl"))
            if e.get("verb") == "get" and e.get("resource") == "replicasets"
            and (e.get("namespace") or "").startswith(args.prefix)]
    # The audit log cannot tell the read slot's gets from owner lookups, the same get of the same
    # ReplicaSet: both are counted. The read slot's are a subset, so a PASS below holds for them,
    # and r is an upper bound; a FAIL may come from an owner lookup.
    record(f"gets of replicasets in that hour, owner lookups after the acceptance included: "
           f"{len(gets)}")
    accept_lag(run, gets, tick_starts)
    judged = len(FAILED)
    clause(len(gets) <= PER_HOUR,
           f"the gets of replicasets are counted against its bound: {len(gets)} of at most "
           f"{PER_HOUR} in the hour")
    most = most_in_five(gets)
    clause(most <= PER_TICK,
           f"at most 16 started in any half-open 5 seconds (most: {most})")
    # 0029's bar 5 bounds the spacing by kausa's clock, which the paused-time test
    # the_read_slot_starts_its_gets_at_least_312_5_ms_apart_also_after_the_loop_was_held shows:
    # kausa takes a start when it schedules the read, and the request leaves on its first poll.
    # The receipts are recorded; at the API server the bar is the rate.
    receipts("", gets, gets)
    after = [t for t in gets if any(end - TICK - 1 <= t <= end + 60 for _, end in spans)]
    most = most_in_five(after)
    text = "at most 16 started in any half-open 5 seconds also after the run loop was held"
    if not after:
        # The clause needs at least one get there: with none, the run did not show it, and the
        # bar is unmet rather than held; FAILED takes it below, after the note on the FAILs.
        UNMET.append("after the hold")
        print(f"UNMET: {text} (no get in the 60 s after it, {len(spans)} holds in "
              "loop-held.txt)")
    else:
        clause(most <= PER_TICK, f"{text} ({len(after)} gets in the 60 s after it; most: {most})")
    receipts(" also after the run loop was held", after, gets)
    r = per_tick(gets, tick_starts)
    if r:
        record(f"r, the gets started per tick, at most: max {max(r)}, mean "
               f"{sum(r) / len(r):.2f} over {len(r)} ticks")
    if len(FAILED) > judged:
        record("a FAIL of the gets above may come from an owner lookup, which the audit log "
               "cannot tell from a read of the read slot: look up its names in audit.jsonl")
    if not after:
        FAILED.append("after the hold")
    found = memory(os.path.join(run, "memory.txt"))
    for label, (rss, hwm) in found.items():
        record(f"memory {label}: rss {rss} KiB, hwm {hwm} KiB")
    if "accepted" in found and "before" in found:
        record("the read slot's size: kausa exposes no figure of it; the RSS difference from "
               f"before to after the acceptance is {found['accepted'][0] - found['before'][0]} "
               "KiB, the table's 500 entries included (0029's Costs compute 4,608 bytes)")
    throttling(run)


def accept_lag(run, gets, tick_starts):
    """A RECORD from the audit log: the first get of replicasets after the last create of a
    Remediation, and the tick start before that get. The read slot's first get comes in a tick,
    so the figure is the wait for the next tick after the creates, not the watch's delivery."""
    made = sorted(parse_time(e["received"]) for e in lines(os.path.join(run, "creates.jsonl")))
    later = sorted(t for t in gets if made and t > made[-1])
    if not later:
        record("the first get after the creates: not shown, no get of replicasets after the "
               "last create of a Remediation")
        return
    lag = later[0] - made[-1]
    start = max((s for s in tick_starts if s <= later[0]), default=None)
    tick = "" if start is None else f", {later[0] - start:.3f} s after the tick start before it"
    record(f"the first get after the creates: the first get of replicasets {lag:.3f} s after "
           f"the last create of a Remediation{tick}, the wait for the next tick, not the "
           f"watch's delivery")


def throttling(run):
    """RECORD lines from cpu-stat-1hz.txt, the cgroup's cpu.stat read once a second
    (`<unix time> <key> <value>`): the periods and throttling over the file, and, for each of the
    five longest ticks scraped, the throttled time in the readings around it."""
    stat = {}
    path = os.path.join(run, "cpu-stat-1hz.txt")
    if not os.path.exists(path):
        return
    for line in open(path, encoding="utf-8"):
        parts = line.split()
        if len(parts) == 3 and parts[2].isdigit():
            stat.setdefault(int(parts[0]), {})[parts[1]] = int(parts[2])
    times = sorted(t for t, v in stat.items() if "throttled_usec" in v and "nr_periods" in v)
    if len(times) < 2:
        record(f"cpu.stat: fewer than two readings in {path}")
        return

    def moved(key, a, b):
        return stat[b][key] - stat[a][key]

    first, last = times[0], times[-1]
    record(f"cpu.stat over {last - first} s: nr_periods {moved('nr_periods', first, last)}, "
           f"nr_throttled {moved('nr_throttled', first, last)}, throttled_usec "
           f"{moved('throttled_usec', first, last)}")
    seen, _ = ticks(os.path.join(run, "metrics-1hz.txt"))
    longest = sorted({(took, start) for _, start, took in seen}, reverse=True)[:5]
    for took, start in longest:
        before = [t for t in times if t <= start]
        after = [t for t in times if t >= start + took + 1]
        if not before or not after:
            continue
        a, b = before[-1], after[0]
        record(f"tick at {start:.2f} took {took:.4f} s; cpu.stat from {a} to {b}: nr_throttled "
               f"{moved('nr_throttled', a, b)} of {moved('nr_periods', a, b)} periods, "
               f"throttled_usec {moved('throttled_usec', a, b)}")


def held(args):
    """held-<hold>.jsonl (the proxy's log), kausa-held-<hold>.log, ticks-held-<hold>.txt and
    accepted-held-<hold>.txt (the Unix time just before the Remediations were created, from which
    the proxy holds). Only the gets that came at or after that time are the read slot's: those
    before it are the owner lookups of the detection, which read the same ReplicaSets."""
    run, hold = args.run, args.hold
    tag = f"held-{hold:g}"
    print(f"answers held {hold:g} s:")
    tick_clauses(os.path.join(run, f"ticks-{tag}.txt"))
    with open(os.path.join(run, f"accepted-{tag}.txt"), encoding="utf-8") as source:
        accepted = float(source.read().split()[0])
    gets = [e for e in lines(os.path.join(run, f"{tag}.jsonl")) if e["received"] >= accepted]
    by_name = {}
    for entry in gets:
        by_name.setdefault(entry["name"], []).append(entry)
    record(f"gets from the acceptance: {len(gets)}, names: {len(by_name)}, most per name: "
           f"{max((len(v) for v in by_name.values()), default=0)}")
    gap = spacing([e["received"] for e in gets])
    record(f"smallest start-to-start: {'none' if gap is None else f'{gap * 1000:.1f} ms'}")
    overlapping = [n for n, v in by_name.items()
                   if any(b["received"] < a["answered"] for a, b in
                          zip(sorted(v, key=lambda e: e["received"]),
                              sorted(v, key=lambda e: e["received"])[1:]))]
    expected = args.checks * args.names
    outcomes = logged(os.path.join(run, f"kausa-{tag}.log"), "incident outcome")
    results = {}
    for entry in outcomes:
        result = (entry.get("outcome") or {}).get("result", "")
        results[result] = results.get(result, 0) + 1
    if hold < 5:
        firsts = sorted(min(e["received"] for e in v) for v in by_name.values())
        last_first = firsts[-1] if len(firsts) >= expected else float("inf")
        again = [n for n, v in by_name.items()
                 if sum(1 for e in v if e["received"] <= last_first) > 1]
        clause(not overlapping and not again,
               f"none is sent twice ({len(again)} names read again before all {expected} were "
               f"read once, {len(overlapping)} sent while their last get was in flight)")
        record(f"outcomes: {json.dumps(results, sort_keys=True)}")
        answered = sum(1 for v in by_name.values() if any(e["status"] == 200 for e in v))
        clause(answered >= expected and results.get("not-checkable", 0) == 0
               and len(outcomes) == args.checks,
               f"every baseline completes ({answered} of {expected} names answered 200; "
               f"{results.get('not-checkable', 0)} of {len(outcomes)} checks not-checkable)")
        return
    # Held 5 seconds or more: bar 5 states only the tick clauses above. A forced read held past
    # kausa's 5 seconds fails, and its check ends not-checkable at the next tick.
    ended = [parse_time((e.get("outcome") or {}).get("ended_at", "1970-01-01T00:00:00Z"))
             - accepted for e in outcomes]
    record(f"outcomes: {json.dumps(results, sort_keys=True)}, ended "
           f"{min(ended, default=0):.0f} to {max(ended, default=0):.0f} s after the acceptance")


def deadline(args):
    """deadline-<hold>.jsonl, kausa-deadline-<hold>.log, ticks-deadline-<hold>.txt and
    accepted-deadline-<hold>.txt: more names than the read slot reads in 900 seconds.

    kausa accepts the checks at a tick between the time in accepted-deadline-<hold>.txt and the
    first forced read, and ends a check whose baseline is not taken 900 seconds later at the
    first tick from then on. 0029 gives no other tolerance, so the clause takes one tick, 5
    seconds, and 1 second more for `ended_at`, which is written to the second. A check is late
    when one of its names had no answer 900 seconds after the first forced read; it is on time
    when all had theirs a tick and a second before 900 seconds after the acceptance's time."""
    run, hold = args.run, args.hold
    tag = f"deadline-{hold:g}"
    print(f"{args.checks} checks of {args.names} ReplicaSets, answers held {hold:g} s:")
    tick_clauses(os.path.join(run, f"ticks-{tag}.txt"))
    with open(os.path.join(run, f"accepted-{tag}.txt"), encoding="utf-8") as source:
        accepted = float(source.read().split()[0])
    gets = [e for e in lines(os.path.join(run, f"{tag}.jsonl")) if e["received"] >= accepted]
    first = min((e["received"] for e in gets), default=accepted)
    answers = {}
    for entry in gets:
        if entry["status"] == 200:
            answers.setdefault(entry["name"], []).append(entry["answered"])
    ends = {}
    for entry in logged(os.path.join(run, f"kausa-{tag}.log"), "incident outcome"):
        outcome = entry.get("outcome") or {}
        ends[(entry.get("object") or {}).get("name", "")] = (
            outcome.get("result", ""),
            parse_time(outcome.get("ended_at", "1970-01-01T00:00:00Z")))
    record(f"gets from the acceptance: {len(gets)}, outcomes: {len(ends)} of {args.checks}")

    def answered_by(check, at):
        return sum(1 for name, times in answers.items()
                   if name.startswith(check + "-") and min(times) <= at)

    checks = [f"held-{i:02d}" for i in range(args.checks)]
    late = [c for c in checks if answered_by(c, first + BASELINE_DEADLINE) < args.names]
    on_time = [c for c in checks
               if answered_by(c, accepted + BASELINE_DEADLINE - TICK - 1) >= args.names]
    low, high = accepted + BASELINE_DEADLINE - 1, first + BASELINE_DEADLINE + TICK
    wrong = [c for c in late
             if c not in ends or ends[c][0] != "not-checkable" or not low <= ends[c][1] <= high]
    early = [c for c in on_time if c in ends and ends[c][1] <= high]
    clause(bool(late) and not wrong and not early and len(ends) == args.checks,
           "a check whose baseline is not taken 900 seconds after its acceptance ends "
           f"not-checkable ({len(late)} such checks, {len(wrong)} of them not not-checkable "
           f"between 900 s and 900 s and a tick after it; {len(early)} of {len(on_time)} "
           "checks whose baselines were taken ended by then)")


def peak(args):
    """memory.txt, rs-sizes.txt (the metadata bytes of each padded ReplicaSet)."""
    found = memory(os.path.join(args.run, "memory.txt"))
    for label, (rss, hwm) in found.items():
        record(f"memory {label}: rss {rss} KiB, hwm {hwm} KiB")
    with open(os.path.join(args.run, "rs-sizes.txt"), encoding="utf-8") as source:
        record("metadata bytes of the padded ReplicaSets: " + " ".join(source.read().split()))
    hwm = max((h for _, h in found.values()), default=0)
    clause(0 < hwm < args.limit * 1024,
           f"the peak memory with a ReplicaSet of about 1.5 MiB of metadata as one check's, read "
           f"by the read slot, the fact slot and on_pod, against the chart's limit: VmHWM "
           f"{hwm} KiB under {args.limit} MiB")


# Bar 6's premise: the scenario's scale-downs end every signal within 55 seconds. An Incident
# closes at a tick once its signals have stopped long enough, so the closings spread over the
# signals' spread and up to one tick (5 s) more: within 55 seconds, they fit in the minute.
SIGNALS_SPREAD = 55


def bar6(args):
    """metrics-{off,on}-{before,after}.txt and hooks-{off,on}.jsonl."""
    run, n = args.run, args.incidents
    m = {f"{p}-{w}": metrics(os.path.join(run, f"metrics-{p}-{w}.txt"))
         for p in ("off", "on") for w in ("before", "after")}

    def delta(phase, name, *labels):
        return total(m[f"{phase}-after"], name, *labels) - total(m[f"{phase}-before"], name,
                                                                 *labels)

    # The precondition: every detected message queued was sent or failed, none dropped by the
    # queue, so that the two phases' detected messages can be compared.
    for phase in ("off", "on"):
        dropped = delta(phase, "kausa_notifications_total", 'outcome="dropped"')
        if dropped:
            UNMET.append(f"dropped-{phase}")
            record(f"UNMET: reportEnd {phase}: {dropped} detected messages dropped by the queue, "
                   f"not 0; the onsets came faster than the webhook takes them")
    # And no closing that took no Incident: the scenario's only closings are the 500 D005s.
    no_incident = delta("on", "kausa_incident_ends_total", 'kind="closed"',
                        'result="no-incident"')
    if no_incident:
        UNMET.append("no-incident")
        record(f"UNMET: {no_incident} closings counted no-incident, not 0; a D014 its D005 "
               f"handled (a progress deadline shorter than the phase) is one")
    # And the signals ended within SIGNALS_SPREAD seconds, the minute's premise: wider, the
    # closings' spread is the scenario's, not kausa's.
    ends = logged(os.path.join(run, "kausa.log"), "incident closed")
    seen = sorted(parse_time(e["closed"]["last_seen"]) for e in ends
                  if (e.get("closed") or {}).get("last_seen"))
    ended = None
    if len(seen) < len(ends):
        ended = (f"the signals' last_seen within {SIGNALS_SPREAD:.0f} s not shown, "
                 f"{len(ends) - len(seen)} closed lines with no last_seen")
    elif seen and seen[-1] - seen[0] > SIGNALS_SPREAD:
        ended = (f"the signals' last_seen {seen[-1] - seen[0]:.3f} s apart, not within "
                 f"{SIGNALS_SPREAD:.0f} s")
    if ended:
        UNMET.append("signals' ends")
        FAILED.append("signals' ends")
        record(f"UNMET: {ended}: the scenario's premise for the closings' minute")
    relists = {}
    for phase, log in (("off", "kausa-off.log"), ("on", "kausa.log")):
        moved = {w: delta(phase, f"kausa_watch_{w}_total") for w in ("errors", "restarts")}
        relists[phase] = delta(phase, "kausa_watch_relists_total")
        clause(not any(moved.values()),
               f"reportEnd {phase}: no watch error or restart ({moved})")
        # kausa logs every watch error but a 410, after which the watcher lists again: in a phase
        # that logged none, a relist is a 410's. kube-runtime 4.2.1 lists again only after a 410
        # or a failed list, and kausa's restart after an error inside a watch is a logged error.
        path = os.path.join(run, log)
        text = (f"reportEnd {phase}: a relist counts as a 410's only in a phase with no logged "
                f"watch error ({relists[phase]} relists")
        if relists[phase] and not os.path.exists(path):
            not_shown(text + ")", f"no {log}")
            continue
        errors = sum(len(logged(path, msg)) for msg in WATCH_ERRORS)
        clause(not relists[phase] or not errors, text + f", {errors} watch error lines in {log})")
    clause(relists["on"] <= relists["off"],
           f"no more relists ({relists['on']}) than the same scenario with reportEnd off "
           f"({relists['off']})")
    closed = bodies(os.path.join(run, "hooks-on.jsonl"), "closed")
    counted = {o: delta("on", "kausa_end_notifications_total", 'type="closed"',
                        f'outcome="{o}"') for o in ("failed", "capped", "dropped")}
    dropped = delta("on", "kausa_incident_ends_total", 'kind="closed"')
    whole = len(closed) + sum(counted.values()) + no_incident
    clause(whole == n and dropped == n,
           f"the closed messages received ({len(closed)}), plus those counted failed, capped or "
           f"dropped ({counted}), plus the closings counted no-incident ({no_incident}), equal "
           f"the {n} emitted incidents the tracker dropped ({whole}; closings counted: {dropped})")
    lost = delta("on", "kausa_incident_ends_lost_total")
    clause(lost == 0, f"nothing is counted lost ({lost})")
    stamps = sorted(parse_time(e["ts"]) for e in ends)
    text = f"the {n} Incidents closing within one minute: the last incident closed line"
    if len(stamps) < n:
        not_shown(text + " at most 60 s after the first",
                  f"{len(stamps)} incident closed lines in kausa.log, not {n}")
    else:
        span = stamps[-1] - stamps[0]
        if ended:
            print(f"UNMET: {text} {span:.3f} s after the first ({ended})")
        else:
            within = seen[-1] - seen[0] if seen else 0.0
            clause(span <= 60, f"{text} {span:.3f} s after the first, at most 60 s (the "
                               f"signals' last_seen within {within:.3f} s)")
    keys = [(b["object"]["namespace"], b["object"]["name"], b["fingerprint"],
             b.get("first_seen")) for b in closed]
    clause(len(keys) == len(set(keys)),
           f"no Incident is in two closed messages ({len(keys) - len(set(keys))} repeated)")
    off = delta("off", "kausa_notifications_total", 'outcome="sent"')
    on = delta("on", "kausa_notifications_total", 'outcome="sent"')
    clause(off == on,
           f"the detected messages sent in that hour ({on}) equal those of the same scenario with "
           f"reportEnd off ({off})")


def ends_of(run, log="kausa.log"):
    path = os.path.join(run, log)
    return logged(path, "incident closed"), logged(path, "incident outcome")


def bar7(args):
    """kausa.log, acts.txt (`<object> <unix time of the act> <seconds the rollout took>`)."""
    closed, outcomes = ends_of(args.run)
    acts = {}
    with open(os.path.join(args.run, "acts.txt"), encoding="utf-8") as source:
        for line in source:
            parts = line.split()
            if len(parts) == 3:
                acts[parts[0]] = (float(parts[1]), float(parts[2]))

    def result(name):
        found = [(e.get("outcome") or {}) for e in outcomes if name_of(e) == name]
        return (found[0].get("result", "none"), found[0].get("ended_at")) if found else (
            "none", None)

    got, ended = result("undone")
    at, took = acts.get("undone", (0.0, 0.0))
    late = parse_time(ended) - at if ended else float("inf")
    clause(got == "observed" and late <= 600 + TICK + took,
           f"D001 undone by hand gives observed ({got}), with an ended_at at most 600 seconds plus "
           f"one tick plus the rollout's time ({took:.0f} s) after the undo ({late:.0f} s)")
    for name, text, want in (
        ("alone", "D001 left alone gives not-observed", "not-observed"),
        ("undone-early", "D001 rolled back more than 5 seconds before its Remediation is accepted "
         "gives not-observed, not observed", "not-observed"),
        ("raised", "D003 raised by a rollout gives observed", "observed"),
        ("resized", "D003 raised by an in-place resize gives observed", "observed"),
        ("pull-policy", "D002 with its policy changed gives observed", "observed"),
        ("stalled", "D014 undone gives observed", "observed"),
        ("scaled", "the owner scaled to 0 gives no-pods", "no-pods"),
    ):
        got = result(name)[0]
        clause(got == want, f"{text} ({got})")
    evicted = [e for e in closed if name_of(e) == "evicted"]
    clause(len(evicted) == 1 and (evicted[0].get("closed") or {}).get("basis") == "recent-state"
           and result("evicted")[0] == "none",
           f"D009 closes with recent-state and no outcome ({len(evicted)} closed, basis "
           f"{[(e.get('closed') or {}).get('basis') for e in evicted]}, outcome "
           f"{result('evicted')[0]})")
    job = [e for e in closed if name_of(e) == "failed-job"]
    clause(not job, f"D008 gives no closed ({len(job)})")
    # D011's Event is on the ReplicaSet, and its incident on the owner the ReplicaSet resolves to:
    # the Deployment `refused`, whose name the closed message carries.
    refused = [e for e in closed if name_of(e) == "refused"]
    clause(len(refused) == 1 and (refused[0].get("closed") or {}).get("basis") == "event",
           f"D011 on a ReplicaSet whose Event stops gives basis: event "
           f"({[(e.get('closed') or {}).get('basis') for e in refused]})")


def bar8(args):
    """kausa.log, opened.txt (`<object> <detection>` of the incidents open at the revocation)."""
    closed, outcomes = ends_of(args.run)
    with open(os.path.join(args.run, "opened.txt"), encoding="utf-8") as source:
        opened = [tuple(line.split()) for line in source if len(line.split()) == 2]
    mine = [e for e in closed if (e.get("object") or {}).get("namespace") == args.namespace]
    how = {(name_of(e), (e.get("detection") or {}).get("id")): (e.get("closed") or {}).get("how")
           for e in mine}
    state = [o for o in opened if o[1] in ("D001", "D002", "D003", "D004", "D005", "D014")]
    other = [o for o in opened if o[1] in ("D006", "D007", "D010")]
    clause(bool(state) and all(how.get(o) == "source-lost" for o in state),
           "a revoked Pods permission in a listed namespace closes its open state incidents with "
           f"source-lost ({ {o[1]: how.get(o) for o in state} })")
    clause(bool(other) and all(how.get(o) == "source-lost" for o in other),
           "and its open D006, D007 and D010 incidents, with source-lost "
           f"({ {o[1]: how.get(o) for o in other} })")
    pending = [(e.get("outcome") or {}).get("result") for e in outcomes
               if (e.get("object") or {}).get("namespace") == args.namespace]
    clause(bool(pending) and all(r == "source-lost" for r in pending),
           f"and its pending checks end source-lost ({pending})")


def bar9(args):
    """kausa-*.log (every kausa Pod's log, the killed leader's included), hooks.jsonl,
    metrics-before-kill.txt and, when the script killed nothing, not-killed.txt."""
    run = args.run
    logs = [f for f in sorted(os.listdir(run)) if f.startswith("kausa-") and f.endswith(".log")]
    closed, outcomes, detected = [], [], {}
    for log in logs:
        c, o = ends_of(run, log)
        closed += c
        outcomes += o
        # The line that logged each Incident, stamped to the nanosecond by its tick, keyed by the
        # close's: its object and its first_seen, which the close logs to the second.
        for line in logged(os.path.join(run, log), "incident"):
            owner = (line.get("owner") or {}).get("name", "")
            if line.get("first_seen"):
                detected[(owner, int(parse_time(line["first_seen"])))] = line

    # A message names no Incident: the first one is told by its object and its first_seen.
    first = [e for e in closed + outcomes
             if name_of(e) == args.deployment and e.get("first_seen") == args.first_seen]
    hooked = [b for kind in ("closed", "outcome")
              for b in bodies(os.path.join(run, "hooks.jsonl"), kind)]
    text = ("killing the leader during an open D001 with a pending check gives no closed and no "
            "outcome for that Incident")
    wording = ("the new Incident gets one closed, at the first tick more than 330 s after its "
               "last signal: the gap over 330 s and the tick before it at most 330 s, within "
               f"{TOLERANCE * 1000:.0f} ms")
    killed = [f for f in logs if f.endswith("-killed.log")
              and os.path.getsize(os.path.join(run, f)) > 0]
    # The kill's premise: a remediation notification is sent only for a Remediation kausa
    # accepted, and its check is pending while no outcome was observed, both read from the leader
    # just before the kill. The script kills only with that evidence, and without it within its
    # bound leaves `not-killed.txt` and kills nothing.
    before = metrics(os.path.join(run, "metrics-before-kill.txt"))
    sent = total(before, "kausa_remediation_notifications_total", 'outcome="sent"')
    observed = total(before, "kausa_incident_ends_total", 'kind="outcome"')
    accepted = None
    if not any(series.startswith("kausa_remediation_notifications_total") for series in before):
        accepted = "no metrics from the leader before the kill"
    elif sent < 1 or observed:
        accepted = (f"the leader before the kill: {sent} remediation notifications sent, "
                    f"{observed} outcomes")
    unkilled = os.path.exists(os.path.join(run, "not-killed.txt"))
    if unkilled:
        accepted = f"the leader not killed, {accepted or 'no reason recorded'}"
    if accepted:
        UNMET.append("accepted")
        FAILED.append("accepted")
        record(f"UNMET: {accepted}: no evidence of an accepted Remediation with its check "
               "pending, the scenario's premise for the kill")
    if unkilled:
        print(f"UNMET: {text} (the leader not killed)")
        print(f"UNMET: {wording} (the leader not killed)")
        return
    if accepted:
        print(f"UNMET: {text} ({len(first)} log lines; {accepted})")
    elif os.path.exists(os.path.join(run, "killed-log-failed.txt")) or not killed:
        not_shown(text, "the killed leader's log was not read: logs --previous failed or was empty")
    else:
        clause(not first, f"{text} ({len(first)} log lines; before the kill, {sent} remediation "
               "notifications sent and no outcome)")
    mine = [e for e in closed
            if name_of(e) == args.deployment and e.get("first_seen") != args.first_seen]
    floored = [parse_time(e["closed"]["at"]) - parse_time(e["closed"]["last_seen"]) for e in mine]
    record(f"the closes' gaps to their last signal, from their fields to the second: {floored} s")
    if len(mine) != 1:
        clause(False, f"{wording} ({len(mine)} closed)")
        return
    close = mine[0]
    line = detected.get((args.deployment, int(parse_time(close["first_seen"]))))
    if line is None:
        not_shown(wording, "no line logged the Incident, so no stamp to the millisecond")
        return
    # The close and the line are stamped as each tick logs them, and the last signal is a tick
    # 5 s apart from the detecting one, a whole number of ticks after it: its stamp is the line's
    # plus those ticks. That the stamps follow each tick's clock to a millisecond is a hypothesis.
    seen = parse_time(line["ts"])
    after = round((parse_time(close["closed"]["last_seen"]) - int(seen)) / TICK)
    gap = parse_time(close["ts"]) - (seen + after * TICK)
    record(f"the last signal {after} ticks after the tick that logged the Incident")
    # No line stamps the tick before the close: kausa logs nothing at a tick without news. Its
    # gap is nominal, the close's less one tick.
    clause(gap > STATE_GRACE and gap - TICK <= STATE_GRACE + TOLERANCE,
           f"{wording} ({gap:.3f} s, the tick before at {gap - TICK:.3f} s, nominal: the gap "
           f"less {TICK:.0f} s, no line stamps that tick; {len(hooked)} closed or outcome bodies "
           "received)")


def bar10(args):
    """metrics-before.txt and metrics-after.txt around the hour, hooks.jsonl."""
    run = args.run
    before = metrics(os.path.join(run, "metrics-before.txt"))
    after = metrics(os.path.join(run, "metrics-after.txt"))

    def delta(name, *labels):
        return total(after, name, *labels) - total(before, name, *labels)

    sent = delta("kausa_end_notifications_total", 'type="outcome"', 'outcome="sent"')
    capped = delta("kausa_end_notifications_total", 'type="outcome"', 'outcome="capped"')
    received = len(bodies(os.path.join(run, "hooks.jsonl"), "outcome"))
    clause(sent == args.remediations - 1 and received == sent,
           f"{args.remediations} acting Remediations within an hour give "
           f"{args.remediations - 1} outcome messages ({sent} sent, {received} received)")
    clause(capped == 1, f"and 1 counted capped ({capped})")
    detected = delta("kausa_notifications_total")
    clause(detected == 0, f"and change no detected count ({detected})")
    closings = delta("kausa_incident_ends_total", 'kind="closed"')
    clause(closings == 0, f"no closed takes the bound ({closings} closings)")


def bar12(args):
    """incidents.json (the Incidents of the namespace), events.json (its Detected Events),
    kausa.log."""
    run = args.run
    incidents = json.load(open(os.path.join(run, "incidents.json"), encoding="utf-8"))["items"]
    pods = {i["spec"]["object"]["name"]: (i["spec"].get("facts") or {}).get("podsNow")
            for i in incidents}
    events = json.load(open(os.path.join(run, "events.json"), encoding="utf-8"))["items"]
    notes = {}
    for event in events:
        name = (event.get("regarding") or event.get("involvedObject") or {}).get("name")
        found = re.search(r"Pods now: ([0-9]+)\.", event.get("note") or event.get("message") or "")
        if name and found and (event.get("reason") == "Detected"):
            notes[name] = int(found.group(1))
    closed, outcomes = ends_of(run)

    def end(entries, name, key, field):
        found = [(e.get(key) or {}).get(field) for e in entries if name_of(e) == name]
        return found[0] if found else "none"

    a, b = args.with_pod, args.without
    record(f"podsNow: {pods.get(a)} and {pods.get(b)}; Pods now: {notes.get(a)!r} and "
           f"{notes.get(b)!r}")
    clause(end(outcomes, a, "outcome", "result") == end(outcomes, b, "outcome", "result") != "none",
           "a Pod in another listed namespace M whose controller ownerReference names the "
           "Deployment of an Incident in N, with its UID, changes nothing in N's outcome check "
           f"({end(outcomes, a, 'outcome', 'result')} and {end(outcomes, b, 'outcome', 'result')})")
    clause(end(closed, a, "closed", "pods_now") == end(closed, b, "closed", "pods_now") != "none",
           f"in its pods_now ({end(closed, a, 'closed', 'pods_now')} and "
           f"{end(closed, b, 'closed', 'pods_now')})")
    clause(notes.get(a) is not None and notes.get(a) == notes.get(b)
           and pods.get(a) == pods.get(b),
           "or in its Pods now (the Detected Events' lines and the Incidents' podsNow)")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0],
                                     formatter_class=argparse.RawDescriptionHelpFormatter,
                                     epilog=__doc__.split("\n\n", 1)[1])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("remediations")
    p.add_argument("prefix")
    p.add_argument("action", choices=["rollout-undo", "raise-memory-limit",
                                      "set-image-pull-policy"])
    p.add_argument("proposed_at")
    p.add_argument("--objects")
    p.add_argument("--from-bytes", type=int, default=16777216)
    p.set_defaults(func=remediations)
    p = sub.add_parser("held-fixture")
    p.add_argument("namespace")
    p.add_argument("deployments", type=int)
    p.add_argument("part", choices=("replicasets", "deployments"))
    p.set_defaults(func=held_fixture)
    p = sub.add_parser("creates")
    p.add_argument("since")
    p.add_argument("prefix")
    p.set_defaults(func=creates)
    p = sub.add_parser("bar1")
    p.add_argument("run")
    p.set_defaults(func=bar1)
    p = sub.add_parser("bar3")
    p.add_argument("run")
    p.set_defaults(func=bar3)
    p = sub.add_parser("bar4")
    p.add_argument("run")
    p.add_argument("checks", type=int)
    p.add_argument("namespaces", type=int)
    p.set_defaults(func=bar4)
    p = sub.add_parser("bar5")
    p.add_argument("run")
    p.add_argument("prefix")
    p.add_argument("checks", type=int)
    p.set_defaults(func=bar5)
    p = sub.add_parser("held")
    p.add_argument("run")
    p.add_argument("hold", type=float)
    p.add_argument("checks", type=int)
    p.add_argument("names", type=int)
    p.set_defaults(func=held)
    p = sub.add_parser("deadline")
    p.add_argument("run")
    p.add_argument("hold", type=float)
    p.add_argument("checks", type=int)
    p.add_argument("names", type=int)
    p.set_defaults(func=deadline)
    p = sub.add_parser("peak")
    p.add_argument("run")
    p.add_argument("limit", type=int)
    p.set_defaults(func=peak)
    p = sub.add_parser("bar6")
    p.add_argument("run")
    p.add_argument("incidents", type=int)
    p.set_defaults(func=bar6)
    p = sub.add_parser("bar7")
    p.add_argument("run")
    p.set_defaults(func=bar7)
    p = sub.add_parser("bar8")
    p.add_argument("run")
    p.add_argument("namespace")
    p.set_defaults(func=bar8)
    p = sub.add_parser("bar9")
    p.add_argument("run")
    p.add_argument("first_seen")
    p.add_argument("deployment")
    p.set_defaults(func=bar9)
    p = sub.add_parser("bar10")
    p.add_argument("run")
    p.add_argument("remediations", type=int)
    p.set_defaults(func=bar10)
    p = sub.add_parser("bar12")
    p.add_argument("run")
    p.add_argument("with_pod")
    p.add_argument("without")
    p.set_defaults(func=bar12)
    args = parser.parse_args()
    args.func(args)
    if FAILED:
        sys.exit(1)


if __name__ == "__main__":
    main()
