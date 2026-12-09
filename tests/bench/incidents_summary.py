"""Reads what measure-incidents.sh saved (docs/how-to/measure-incidents.md) and prints the
figures of ADR 0028's bars. Standard library only.

  incidents_summary.py audit <since> <user> < audit log > audit.jsonl
      Keeps the finished requests of <user> (kausa's ServiceAccount) received at <since> (RFC 3339)
      or later, one JSON line each: verb, resource, namespace, name, code, received, completed and
      ms. Source addresses, user agents and annotations are left out.
  incidents_summary.py bar4 <run directory> <owners> <namespace prefix>
      Prints bar 4's figures from audit.jsonl, kausa.log, metrics-before.txt,
      metrics-after.txt and metrics-1hz.txt in the run directory.
  incidents_summary.py hooks <type> < hook log
      Prints how many notifications of <type> the fake webhook answered 200.
  incidents_summary.py seed <golden Incident> <namespace> <count>
      Prints a List of <count> Incidents named bench-seed-NNNN in <namespace>, each with the
      spec of the golden Incident, for an admin to create.
"""
import datetime
import json
import sys


def parse_time(text):
    """An RFC 3339 time with any number of fractional digits."""
    text = text.replace("Z", "+00:00")
    if "." in text:
        head, tail = text.split(".", 1)
        digits = tail[: len(tail) - len(tail.lstrip("0123456789"))]
        zone = tail[len(digits) :]
        text = f"{head}.{(digits + '000000')[:6]}{zone}"
    return datetime.datetime.fromisoformat(text)


def audit(since, user):
    since = parse_time(since)
    for line in sys.stdin:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if event.get("stage") != "ResponseComplete":
            continue
        if (event.get("user") or {}).get("username") != user:
            continue
        received = event.get("requestReceivedTimestamp")
        completed = event.get("stageTimestamp")
        if not received or not completed or parse_time(received) < since:
            continue
        ref = event.get("objectRef") or {}
        ms = (parse_time(completed) - parse_time(received)).total_seconds() * 1000
        print(
            json.dumps(
                {
                    "verb": event.get("verb"),
                    "resource": ref.get("resource"),
                    "namespace": ref.get("namespace"),
                    "name": ref.get("name"),
                    "code": (event.get("responseStatus") or {}).get("code"),
                    "received": received,
                    "completed": completed,
                    "ms": round(ms, 3),
                }
            )
        )


def metrics(path):
    """A metrics file as {series: value}, comments left out."""
    values = {}
    with open(path, encoding="utf-8") as lines:
        for line in lines:
            if line.startswith("#") or not line.strip():
                continue
            series, _, value = line.rstrip("\n").rpartition(" ")
            values[series] = float(value)
    return values


def total(values, name, labels=""):
    return sum(
        v
        for series, v in values.items()
        if (series == name or series.startswith(name + "{")) and labels in series
    )


def bar4(run, owners, prefix):
    owners = int(owners)
    before, after = metrics(f"{run}/metrics-before.txt"), metrics(f"{run}/metrics-after.txt")

    def delta(name, labels=""):
        return int(total(after, name, labels) - total(before, name, labels))

    incidents = []
    with open(f"{run}/kausa.log", encoding="utf-8") as lines:
        for line in lines:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            if (
                isinstance(entry, dict)
                and entry.get("msg") == "incident"
                and str(entry.get("namespace", "")).startswith(prefix)
            ):
                incidents.append(parse_time(entry["ts"]))
    requests = []
    try:
        with open(f"{run}/audit.jsonl", encoding="utf-8") as lines:
            requests = [json.loads(line) for line in lines if line.strip()]
    except FileNotFoundError:
        pass
    gets = [r for r in requests if r["verb"] == "get" and r["resource"] == "replicasets"]
    creates = [r for r in requests if r["verb"] == "create" and r["resource"] == "incidents"]
    writes = [
        r for r in requests if r["resource"] == "events" and r["verb"] in ("create", "patch")
    ]
    print(f"owners: {owners}")
    print(f"incident lines: {len(incidents)}")
    print(f"detected events written: {delta('kausa_events_written_total', 'Detected')}")
    print(f"event write errors: {delta('kausa_event_write_errors_total')}")
    print(f"facts dropped: {delta('kausa_facts_dropped_total')}")
    for reason in ("table-full", "schema", "starting"):
        refused = delta("kausa_incidents_refused_total", f'reason="{reason}"')
        print(f"incidents refused {reason}: {refused}")
    print(f"incident write errors: {delta('kausa_incident_write_errors_total')}")
    created = sum(1 for r in creates if r["code"] == 201)
    print(f"incident creates (audit): {len(creates)}, answered 201: {created}")
    print(f"event writes (audit): {len(writes)}")
    if gets:
        times = sorted(r["ms"] for r in gets)
        print(
            f"replicaset gets (audit): {len(gets)}, total_ms={round(sum(times), 1)}, "
            f"median_ms={times[len(times) // 2]}, max_ms={times[-1]}"
        )
    else:
        print("replicaset gets (audit): 0, or no audit log")
    if incidents:
        first = min(incidents)
        ends = [parse_time(r["completed"]) for r in creates + writes]
        if ends:
            print(f"drain_s (audit): {round((max(ends) - first).total_seconds(), 3)}")
        else:
            print("drain_s (audit): not read, no audit log")
        print(f"drain_s (counters): {drain_by_counters(run, first)}")
        print(f"queue length, derived, max: {queue_max(run)}")
    print(f"memory added, after hwm less before rss: {memory_added(run)}")
    for name in ("kausa_watch_errors_total", "kausa_watch_relists_total"):
        moved = delta(name)
        print(f"{name}: {'unchanged' if moved == 0 else f'MOVED by {moved}'}")
    moved = delta("kausa_watch_restarts_total")
    print(f"kausa_watch_restarts_total: {'unchanged' if moved == 0 else f'MOVED by {moved}'}")


def memory_added(run):
    """The after line's VmHWM less the before line's VmRSS in memory.txt, in KiB: an upper bound
    of what the burst, the fact queue at its longest among it, added."""
    lines = {}
    try:
        with open(f"{run}/memory.txt", encoding="utf-8") as source:
            for line in source:
                if not line.strip():
                    continue
                label, *fields = line.split()
                lines[label] = dict(f.split("=", 1) for f in fields if "=" in f)
    except FileNotFoundError:
        return "not read, no memory.txt"
    try:
        return f"{int(lines['after']['hwm_kib']) - int(lines['before']['rss_kib'])} KiB"
    except (KeyError, ValueError):
        return "not read"


def scrapes(run):
    """The 1 Hz scrapes as [(time, {series: value})], in order."""
    by_time = {}
    with open(f"{run}/metrics-1hz.txt", encoding="utf-8") as lines:
        for line in lines:
            parts = line.split()
            if len(parts) != 3:
                continue
            by_time.setdefault(int(parts[0]), {})[parts[1]] = float(parts[2])
    return sorted(by_time.items())


def drain_by_counters(run, first):
    """Seconds from the first incident line to the first scrape at which the Detected Events
    written reached their final value."""
    rows = scrapes(run)
    if not rows:
        return "not read, no scrapes"
    final = total(rows[-1][1], "kausa_events_written_total", "Detected")
    for at, values in rows:
        if total(values, "kausa_events_written_total", "Detected") >= final:
            reached = datetime.datetime.fromtimestamp(at, datetime.timezone.utc)
            return round((reached - first).total_seconds(), 1)
    return "not reached"


def queue_max(run):
    """The fact queue's length at each scrape, derived: incidents logged less facts handled
    (Detected Events written, Event writes failed, facts dropped), since the first scrape. A
    derivation from counters, not a reading: no gauge of the queue exists."""
    rows = scrapes(run)
    if not rows:
        return "not read, no scrapes"

    def handled(values):
        return (
            total(values, "kausa_events_written_total", "Detected")
            + total(values, "kausa_event_write_errors_total")
            + total(values, "kausa_facts_dropped_total")
        )

    base = rows[0][1]
    lengths = [
        (total(v, "kausa_incidents_total") - total(base, "kausa_incidents_total"))
        - (handled(v) - handled(base))
        for _, v in rows
    ]
    return int(max(lengths))


def hooks(kind):
    count = 0
    for line in sys.stdin:
        try:
            entry = json.loads(line)
            body = json.loads(entry.get("body") or "{}")
        except ValueError:
            continue
        if entry.get("status") == 200 and isinstance(body, dict) and body.get("type") == kind:
            count += 1
    print(count)


def seed(golden, namespace, count):
    with open(golden, encoding="utf-8") as source:
        spec = json.load(source)["spec"]
    items = [
        {
            "apiVersion": "kausa.fedeam.com/v1alpha1",
            "kind": "Incident",
            "metadata": {"name": f"bench-seed-{i:04d}", "namespace": namespace},
            "spec": spec,
        }
        for i in range(int(count))
    ]
    print(json.dumps({"apiVersion": "v1", "kind": "List", "items": items}))


COMMANDS = {"audit": (audit, 2), "bar4": (bar4, 3), "hooks": (hooks, 1), "seed": (seed, 3)}

if __name__ == "__main__":
    if sys.argv[1:] in (["-h"], ["--help"]):
        print(__doc__)
        sys.exit(0)
    if len(sys.argv) < 2 or sys.argv[1] not in COMMANDS:
        sys.exit(__doc__)
    command, arity = COMMANDS[sys.argv[1]]
    if len(sys.argv) - 2 != arity:
        sys.exit(__doc__)
    command(*sys.argv[2:])
