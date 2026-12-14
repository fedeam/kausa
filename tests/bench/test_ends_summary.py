"""Tests of ends_summary.py's summaries on synthetic run directories, standard library only. No
cluster and no kausa: each test writes the files a run of measure-ends.sh saves, with made-up
times, and reads the PASS and FAIL lines the summary prints.

Usage: python3 -I -m unittest discover -s tests/bench -p 'test_*.py'
"""
import datetime
import json
import os
import subprocess
import sys
import tempfile
import unittest

SUMMARY = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ends_summary.py")
# A made-up start, 2026-01-01T00:00:00Z.
T0 = 1767225600.0


def stamp(unix):
    """Unix seconds as the RFC 3339 time kausa logs, to the second."""
    at = datetime.datetime.fromtimestamp(int(unix), datetime.timezone.utc)
    return at.strftime("%Y-%m-%dT%H:%M:%SZ")


def summarize(*args):
    """The summary's exit status and output lines."""
    done = subprocess.run([sys.executable, "-I", SUMMARY, *args], capture_output=True,
                          text=True, check=False)
    return done.returncode, done.stdout.splitlines()


def write_lines(path, entries):
    with open(path, "w", encoding="utf-8") as sink:
        for entry in entries:
            sink.write(json.dumps(entry) + "\n")


def ticks(path, begin, end, long_tick=None):
    """The tick gauges scraped once a second, a tick every 5 seconds that takes 10 ms, but for
    the tick that starts at `long_tick`, which takes 1.5 s."""
    with open(path, "w", encoding="utf-8") as sink:
        for at in range(int(begin), int(end)):
            start = begin + (at - begin) // 5 * 5
            took = 1.5 if start == long_tick else 0.01
            sink.write(f"{at} kausa_tick_last_start_timestamp_seconds {start}\n")
            sink.write(f"{at} kausa_tick_last_duration_seconds {took}\n")


def hold_ticks(path, held):
    """Ticks every 5 seconds from T0 to `held`, when the loop is held 15 seconds, then every 5
    seconds from `held` + 15.95. The scrape stamped `held` is answered only after the hold, with
    the first tick after it, as the scraper of a run saw it; the scrapes during the hold fail."""
    with open(path, "w", encoding="utf-8") as sink:
        for at in range(int(T0), int(T0) + 1200):
            if held < at < held + 16:
                continue
            if at < held:
                start = T0 + (at - T0) // 5 * 5
            else:
                start = held + 15.95 + max(0, at - held - 15.95) // 5 * 5
            sink.write(f"{at} kausa_tick_last_start_timestamp_seconds {start}\n")
            sink.write(f"{at} kausa_tick_last_duration_seconds 0.01\n")


def get(name, received, hold):
    return {"namespace": "bench0029-held", "name": name, "status": 200,
            "received": received, "answered": received + hold, "held_s": hold}


def outcome(deployment, result, ended):
    return {"msg": "incident outcome",
            "object": {"kind": "Deployment", "name": deployment},
            "outcome": {"action": "rollout-undo", "result": result, "ended_at": stamp(ended)}}


def names(checks, per_check):
    return [f"held-{c:02d}-{r}" for c in range(checks) for r in range(per_check)]


class Summary(unittest.TestCase):
    def run_dir(self, tag, gets, accepted, outcomes):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        write_lines(os.path.join(run, f"{tag}.jsonl"), gets)
        write_lines(os.path.join(run, f"kausa-{tag}.log"), outcomes)
        with open(os.path.join(run, f"accepted-{tag}.txt"), "w", encoding="utf-8") as sink:
            sink.write(f"{accepted}\n")
        ticks(os.path.join(run, f"ticks-{tag}.txt"), T0, accepted + 1400)
        return run

    def clause(self, lines, start):
        found = [line for line in lines if line.split(": ", 1)[-1].startswith(start)]
        self.assertEqual(len(found), 1, lines)
        return found[0]


class Held(Summary):
    """`held`: 32 checks of 4 ReplicaSets, answers held 2 seconds."""

    def run_dir(self, gets, accepted):
        outcomes = [outcome(f"held-{c:02d}", "not-observed", accepted + 1300) for c in range(32)]
        return super().run_dir("held-2", gets, accepted, outcomes)

    def test_owner_lookups_before_acceptance_are_not_reads_sent_twice(self):
        # Detection's owner lookups read some ReplicaSets, through the same proxy; after the
        # acceptance, the forced reads read every one once, 2.5 seconds apart.
        accepted = T0 + 600
        lookups = [get(n, T0 + 10 + i * 0.5, 2) for i, n in enumerate(names(16, 4))]
        forced = [get(n, accepted + 5 + i * 2.5, 2) for i, n in enumerate(names(32, 4))]
        status, lines = summarize("held", self.run_dir(lookups + forced, accepted), "2", "32", "4")
        self.assertTrue(self.clause(lines, "none is sent twice").startswith("PASS: "), lines)
        self.assertEqual(status, 0, lines)

    def test_a_forced_read_sent_twice_fails_after_lookups_of_every_name(self):
        # Detection read all 128 names, so they are all read once before the acceptance; the
        # clause is about the forced reads after it.
        accepted = T0 + 600
        lookups = [get(n, T0 + 10 + i * 0.5, 2) for i, n in enumerate(names(32, 4))]
        forced = [get(n, accepted + 5 + i * 2.5, 2) for i, n in enumerate(names(32, 4))]
        again = [get("held-00-0", accepted + 7, 2)]
        run = self.run_dir(lookups + forced + again, accepted)
        status, lines = summarize("held", run, "2", "32", "4")
        self.assertTrue(self.clause(lines, "none is sent twice").startswith("FAIL: "), lines)
        self.assertEqual(status, 1, lines)

    def test_a_forced_read_sent_twice_fails(self):
        accepted = T0 + 600
        forced = [get(n, accepted + 5 + i * 2.5, 2) for i, n in enumerate(names(32, 4))]
        again = [get("held-00-0", accepted + 7, 2)]
        status, lines = summarize("held", self.run_dir(forced + again, accepted), "2", "32", "4")
        self.assertTrue(self.clause(lines, "none is sent twice").startswith("FAIL: "), lines)
        self.assertEqual(status, 1, lines)


class HeldPastFive(Summary):
    """`held` at 6 seconds: bar 5 states only the tick clauses for answers held past 5 seconds."""

    def test_only_the_tick_clauses_are_judged(self):
        accepted = T0 + 600
        forced = [get(f"held-{c:02d}-0", accepted + 5 + c * 6, 6) for c in range(32)]
        outcomes = [outcome(f"held-{c:02d}", "not-checkable", accepted + 15 + c * 6)
                    for c in range(32)]
        run = super().run_dir("held-6", forced, accepted, outcomes)
        status, lines = summarize("held", run, "6", "32", "4")
        judged = [line for line in lines if line.startswith(("PASS: ", "FAIL: "))]
        self.assertEqual(len(judged), 3, lines)
        self.assertTrue(all("kausa_tick_last_" in line or "scrapes" in line for line in judged),
                        lines)
        self.assertEqual(status, 0, lines)


class Deadline(Summary):
    """`deadline`: 64 checks of 4 ReplicaSets, answers held 4 seconds, read one at a time in the
    order of the checks; the baselines of checks 56 to 63 are not taken in 900 seconds."""

    accepted = T0 + 600
    first = accepted + 3

    def reads(self):
        found = []
        for i, name in enumerate(names(64, 4)):
            came = self.first + i * 4
            if came + 4 > self.first + 900:
                break
            found.append(get(name, came, 4))
        return found

    def outcomes(self, late_end):
        return [outcome(f"held-{c:02d}", "not-observed", self.accepted + 1300) if c < 56
                else outcome(f"held-{c:02d}", "not-checkable", late_end) for c in range(64)]

    def judge(self, gets, outcomes):
        run = self.run_dir("deadline-4", gets, self.accepted, outcomes)
        status, lines = summarize("deadline", run, "4", "64", "4")
        return status, self.clause(lines, "a check whose baseline is not taken"), lines

    def test_late_checks_end_not_checkable_within_a_tick_of_900_seconds(self):
        status, line, lines = self.judge(self.reads(), self.outcomes(self.first + 902))
        self.assertTrue(line.startswith("PASS: "), lines)
        self.assertIn("(8 such checks", line)
        self.assertEqual(status, 0, lines)

    def test_a_late_check_that_ends_a_minute_after_900_seconds_fails(self):
        status, line, lines = self.judge(self.reads(), self.outcomes(self.first + 960))
        self.assertTrue(line.startswith("FAIL: "), lines)
        self.assertEqual(status, 1, lines)

    def test_a_check_with_its_baseline_that_ends_not_checkable_fails(self):
        outcomes = self.outcomes(self.first + 902)
        outcomes[0] = outcome("held-00", "not-checkable", self.first + 902)
        status, line, lines = self.judge(self.reads(), outcomes)
        self.assertTrue(line.startswith("FAIL: "), lines)
        self.assertEqual(status, 1, lines)

    def test_a_run_where_every_baseline_is_taken_fails(self):
        reads = [get(n, self.first + i * 2, 2) for i, n in enumerate(names(64, 4))]
        outcomes = [outcome(f"held-{c:02d}", "not-observed", self.accepted + 1300)
                    for c in range(64)]
        status, line, lines = self.judge(reads, outcomes)
        self.assertTrue(line.startswith("FAIL: "), lines)
        self.assertIn("(0 such checks", line)
        self.assertEqual(status, 1, lines)


def rfc3339(unix):
    """Unix seconds as the audit log's RFC 3339 time, to the microsecond."""
    at = datetime.datetime.fromtimestamp(unix, datetime.timezone.utc)
    return at.isoformat().replace("+00:00", "Z")


class Bar5(unittest.TestCase):
    """`bar5`: the gets of replicasets from the audit log, owner lookups and all, and the
    precondition that one tick accepted the 500 checks."""

    def judge(self, gets, made=None, held_ticks=False, long_tick=None, throttled=None,
              hold=True, completed=True):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        held = T0 + 300
        if held_ticks:
            hold_ticks(os.path.join(run, "metrics-1hz.txt"), held)
        else:
            ticks(os.path.join(run, "metrics-1hz.txt"), T0, T0 + 1200, long_tick)
        with open(os.path.join(run, "loop-held.txt"), "w", encoding="utf-8") as sink:
            sink.write(f"stop {held} cont {held + 15}\n" if hold else "")
        write_lines(os.path.join(run, "audit.jsonl"), [
            {"verb": "get", "resource": "replicasets", "namespace": "bench0029-failing-0",
             "name": f"rs-{i % 500}", "received": rfc3339(at)} for i, at in enumerate(gets)])
        # By default the 500 Remediations are created within 2 seconds of the tick at T0 + 5,
        # each completed 2 ms after it was received.
        made = [T0 + 5.1 + i * 0.004 for i in range(500)] if made is None else made
        write_lines(os.path.join(run, "creates.jsonl"), [
            {"namespace": f"bench0029-failing-{i}", "name": f"kurita.{i}", "received": rfc3339(at),
             **({"completed": rfc3339(at + 0.002)} if completed else {})}
            for i, at in enumerate(made)])
        if throttled is not None:
            # cpu.stat once a second, each reading the counters at its time: 10 periods a
            # second, each throttled 8 ms for the two seconds from `throttled`.
            with open(os.path.join(run, "cpu-stat-1hz.txt"), "w", encoding="utf-8") as sink:
                hit = 0
                for at in range(int(T0), int(T0) + 1200):
                    hit += 10 if throttled < at <= throttled + 2 else 0
                    sink.write(f"{at} usage_usec {at - int(T0)}\n{at} nr_periods "
                               f"{10 * (at - int(T0))}\n{at} nr_throttled {hit}\n"
                               f"{at} throttled_usec {8000 * hit}\n")
        return summarize("bar5", run, "bench0029-failing-", "500")

    def reads(self):
        return [T0 + 10 + i * 0.5 for i in range(1000)]

    def test_reads_of_the_read_slot_pass(self):
        status, lines = self.judge(self.reads())
        self.assertEqual(status, 0, lines)
        self.assertFalse([line for line in lines if "owner lookup, which" in line], lines)

    def test_a_receipt_under_the_spacing_is_recorded_not_judged(self):
        status, lines = self.judge(self.reads() + [T0 + 10.1])
        self.assertEqual(status, 0, lines)
        self.assertIn("RECORD: receipts: 1 of 1000 gaps under 312.5 ms, smallest 100.0 ms (the "
                      "bar is kausa's own starts, which the paused-time test shows)", lines)
        self.assertIn(f"RECORD: receipts: 100.0 ms at {T0 + 10:.3f}; the gap before it: none, "
                      "the first", lines)
        self.assertFalse([line for line in lines if "312.5 ms apart" in line], lines)

    def test_a_late_receipt_after_the_hold_is_recorded_with_the_gap_before_it(self):
        # The first get after the CONT reaches the server 40 ms late, the next on time.
        held = T0 + 300
        gets = [t for t in self.reads() if not held <= t < held + 20]
        gets += [held + 16.04, held + 16.3125]
        status, lines = self.judge(gets)
        self.assertEqual(status, 0, lines)
        for where in ("", " also after the run loop was held"):
            self.assertIn(f"RECORD: receipts{where}: 272.5 ms at {held + 16.04:.3f}; the gap "
                          "before it: 16540.0 ms", lines)

    def test_more_than_16_in_5_seconds_fail_also_after_the_hold(self):
        held = T0 + 300
        burst = [held + 20 + i * 0.25 for i in range(17)]
        status, lines = self.judge([t for t in self.reads() if not held + 19 < t < held + 25]
                                   + burst)
        self.assertEqual(status, 1, lines)
        self.assertTrue([line for line in lines if line.startswith(
            "FAIL: at most 16 started in any half-open 5 seconds (most: 17)")], lines)
        self.assertTrue([line for line in lines if line.startswith(
            "FAIL: at most 16 started in any half-open 5 seconds also after the run loop was "
            "held (")], lines)
        self.assertTrue([line for line in lines if "owner lookup, which" in line], lines)

    def test_the_first_get_after_the_last_create_is_recorded(self):
        # The last create at T0 + 7.096, the tick at T0 + 10, the first get at T0 + 10.
        status, lines = self.judge(self.reads())
        self.assertIn("RECORD: the first get after the creates: the first get of replicasets "
                      "2.904 s after the last create of a Remediation, 0.000 s after the tick "
                      "start before it, the wait for the next tick, not the watch's delivery",
                      lines)

    def test_no_get_after_the_last_create_is_recorded_not_shown(self):
        status, lines = self.judge([T0 + 1, T0 + 2])
        self.assertIn("RECORD: the first get after the creates: not shown, no get of replicasets "
                      "after the last create of a Remediation", lines)

    def test_no_get_after_the_hold_leaves_the_bar_unmet(self):
        held = T0 + 300
        status, lines = self.judge([t for t in self.reads() if not held - 10 < t < held + 90])
        self.assertIn("UNMET: at most 16 started in any half-open 5 seconds also after the "
                      "run loop was held (no get in the 60 s after it, 1 holds in "
                      "loop-held.txt)", lines)
        self.assertFalse([line for line in lines if "also after the run loop was held" in line
                          and line.startswith(("PASS", "FAIL"))], lines)
        self.assertFalse([line for line in lines if "may come from an owner lookup" in line],
                         lines)
        self.assertEqual(status, 1, lines)

    def test_no_hold_leaves_the_bar_unmet(self):
        status, lines = self.judge(self.reads(), hold=False)
        self.assertIn("UNMET: at most 16 started in any half-open 5 seconds also after the "
                      "run loop was held (no get in the 60 s after it, 0 holds in "
                      "loop-held.txt)", lines)
        self.assertEqual(status, 1, lines)

    def test_a_scrape_stamped_as_the_loop_is_held_does_not_judge_the_hold(self):
        status, lines = self.judge(self.reads(), held_ticks=True)
        self.assertTrue([line for line in lines if line.startswith(
            "PASS: every difference of two successive kausa_tick_last_start_timestamp_seconds")],
            lines)
        self.assertEqual(status, 0, lines)

    def test_a_long_tick_away_from_the_hold_fails(self):
        status, lines = self.judge(self.reads(), long_tick=T0 + 600)
        self.assertTrue([line for line in lines if line.startswith(
            "FAIL: every kausa_tick_last_duration_seconds under 1 second (max 1.5000 s")], lines)
        self.assertEqual(status, 1, lines)

    def test_the_throttling_around_a_long_tick_is_recorded(self):
        _, lines = self.judge(self.reads(), long_tick=T0 + 600, throttled=T0 + 600)
        self.assertIn("RECORD: cpu.stat over 1199 s: nr_periods 11990, nr_throttled 20, "
                      "throttled_usec 160000", lines)
        self.assertIn(f"RECORD: tick at {T0 + 600:.2f} took 1.5000 s; cpu.stat from "
                      f"{int(T0) + 600} to {int(T0) + 603}: nr_throttled 20 of 30 periods, "
                      "throttled_usec 160000", lines)

    def test_remediations_created_within_one_tick_pass_the_precondition(self):
        status, lines = self.judge(self.reads())
        self.assertIn("PASS: 500 checks accepted in one tick (the creates completed 2.902 s "
                      "before the first get, which came 0.000 s after the first tick start after "
                      "the last create; 500 ReplicaSets got, their first gets over 249.500 s "
                      "with no pause longer than 5 s but across a hold, the longest 0.500 s)",
                      lines)
        self.assertEqual(status, 0, lines)

    def unmet(self, lines, reason):
        self.assertIn(f"UNMET: 500 checks accepted in one tick ({reason})", lines)
        self.assertFalse([line for line in lines if line.startswith("PASS: ")], lines)
        self.assertTrue([line for line in lines if line.startswith("UNMET: every ")], lines)

    def test_remediations_created_across_a_tick_leave_the_bar_unmet(self):
        # 500 creates 20 ms apart take 10 seconds, and the read slot's first get, in the tick at
        # T0 + 10, comes before the last of them: an earlier tick accepted the first checks.
        status, lines = self.judge(self.reads(), [T0 + 5.1 + i * 0.02 for i in range(500)])
        self.unmet(lines, "the last create completed 5.082 s after the first get; the first get "
                          "not between the first tick start after the last create and the next "
                          "(-10.000 s from the first)")
        self.assertEqual(status, 1, lines)

    def test_a_create_completed_after_the_first_get_leaves_the_bar_unmet(self):
        made = [T0 + 5.1 + i * 0.004 for i in range(499)] + [T0 + 9.999]
        status, lines = self.judge(self.reads(), made)
        self.unmet(lines, "the last create completed 0.001 s after the first get")
        self.assertEqual(status, 1, lines)

    def test_creates_with_no_completion_time_leave_the_bar_unmet(self):
        status, lines = self.judge(self.reads(), completed=False)
        self.unmet(lines, "500 creates with no completion time in creates.jsonl")
        self.assertEqual(status, 1, lines)

    def test_a_first_get_a_tick_late_leaves_the_bar_unmet(self):
        # The reads start in the tick at T0 + 15, the second after the last create.
        status, lines = self.judge([t + 5 for t in self.reads()])
        self.unmet(lines, "the first get not between the first tick start after the last create "
                          "and the next (+5.000 s from the first)")
        self.assertEqual(status, 1, lines)

    def test_fewer_replicasets_than_checks_leave_the_bar_unmet(self):
        status, lines = self.judge(self.reads()[:499])
        self.unmet(lines, "499 ReplicaSets got, not 500")
        self.assertEqual(status, 1, lines)

    def test_a_pause_among_the_first_gets_leaves_the_bar_unmet(self):
        # The first gets pause 6 seconds after T0 + 100, away from the hold: a later tick
        # accepted the checks read after it.
        reads = [t if t <= T0 + 100 else t + 5.5 for t in self.reads()]
        status, lines = self.judge(reads)
        self.unmet(lines, f"a pause of 6.000 s after the first get at {T0 + 100:.3f}")
        self.assertEqual(status, 1, lines)

    def test_a_pause_across_the_hold_does_not_count(self):
        # The first gets run on into the hold at T0 + 300, which pauses them 20 seconds.
        reads = [T0 + 10 + i * 0.6 for i in range(1000)]
        reads = [t if t < T0 + 300 else t + 20 for t in reads]
        status, lines = self.judge(reads)
        self.assertTrue([line for line in lines if line.startswith(
            "PASS: 500 checks accepted in one tick (") and "the longest 0.600 s)" in line], lines)

    def test_missing_creates_leave_the_bar_unmet(self):
        status, lines = self.judge(self.reads(), [])
        self.assertTrue([line for line in lines
                         if line.startswith("UNMET: 500 checks accepted in one tick (0 creates")],
                        lines)
        self.assertEqual(status, 1, lines)


def write(path, text):
    with open(path, "w", encoding="utf-8") as sink:
        sink.write(text)


class Bar1(unittest.TestCase):
    """measure-ends.sh bar1's run directory: two phases of one scenario and a count phase. A
    falsified run (a key reordered, a field of an Event changed, a metric's value changed, a line
    that is not JSON) must fail."""

    def incident(self, name, namespace, total, pod_hash="7c9d8f6b5", suffix="abcde"):
        return {"ts": stamp(T0), "level": "info", "msg": "incident", "namespace": namespace,
                "owner": {"apiVersion": "apps/v1", "kind": "Deployment", "name": name},
                "pods_total": total, "first_seen": stamp(T0),
                "sample": {"pod": f"{name}-{pod_hash}-{suffix}"},
                "statement": f"{name} cannot be scheduled. Pods now: {total}."}

    def event(self, later, suffix, note, shared):
        return {"kind": "Event", "apiVersion": "events.k8s.io/v1",
                "metadata": {"name": "kausa.detected.0123456789abcdef.89abcdef",
                             "namespace": "bench0029-n",
                             "uid": f"{later:08x}-1111-4000-8000-000000000000",
                             "resourceVersion": str(1000 + later),
                             "creationTimestamp": stamp(T0 + later)},
                "eventTime": stamp(T0 + later), "action": "Detect", "reason": "Detected",
                "note": note, "type": "Warning",
                "regarding": {"apiVersion": "apps/v1", "kind": "Deployment",
                              "namespace": "bench0029-n", "name": "alone",
                              "uid": f"{later:08x}-0000-4000-8000-000000000000"},
                "related": {"apiVersion": "v1", "kind": "Pod", "namespace": "bench0029-n",
                            "name": f"alone-7c9d8f6b5-{suffix}"},
                "series": {"count": 2, "lastObservedTime": stamp(T0 + later + 60)},
                "reportingController": "kausa",
                "reportingInstance": f"kausa-5d8f7c6b9-{suffix}"}

    def phase(self, run, phase, shared, suffix, extra=None, note="alone cannot be scheduled.",
              event=None, metric=3, raw=None, held=(4, 2), tracked=1):
        later = {"previous": 0, "current": 3600, "count": 7200}[phase]
        log = [{"ts": stamp(T0 + later), "level": "info", "msg": "started", "version": "1"},
               self.incident("alone", "bench0029-n", 1, suffix=suffix),
               self.incident("shared", "bench0029-n", shared, suffix=suffix)] + (extra or [])
        write(os.path.join(run, f"kausa-{phase}.log"),
              "".join(json.dumps(line) + "\n" for line in log) + (raw or ""))
        if phase == "count":
            return
        found = self.event(later, suffix, note, shared)
        if event:
            event(found)
        write(os.path.join(run, f"events-{phase}-n.json"), json.dumps({"items": [found]}))
        write(os.path.join(run, f"events-{phase}-m.json"), json.dumps({"items": []}))
        body = {"type": "detected", "object": {"namespace": "bench0029-n", "name": "shared"},
                "facts": {"podsNow": shared}, "at": stamp(T0 + later)}
        write_lines(os.path.join(run, f"hooks-{phase}.jsonl"),
                    [{"status": 200, "path": "/hook/x", "body": json.dumps(body)}])
        write(os.path.join(run, f"metrics-{phase}.txt"),
              "# TYPE kausa_incidents_total counter\n"
              f"kausa_incidents_total{{detection=\"D005\"}} {metric}\n"
              "# TYPE kausa_tick_last_start_timestamp_seconds gauge\n"
              f"kausa_tick_last_start_timestamp_seconds {T0 + later + 0.25}\n"
              "# TYPE kausa_records gauge\n"
              f"kausa_records{{kind=\"events\"}} {held[0]}\n"
              "# TYPE kausa_owner_cache_entries gauge\n"
              f"kausa_owner_cache_entries {held[1]}\n"
              "# TYPE kausa_tracked_incidents gauge\n"
              f"kausa_tracked_incidents {tracked}\n")
        warnings = [{"type": "Warning", "reportingController": controller,
                     "series": {"lastObservedTime": stamp(T0 + later - age)}}
                    for controller, age in (("default-scheduler", 30),
                                            ("default-scheduler", 900), ("kausa", 30))]
        write(os.path.join(run, f"events-{phase}-all.json"), json.dumps({"items": warnings}))

    def run_dir(self, count=2, **current):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        self.phase(run, "previous", 1, "abcde")
        self.phase(run, "current", 1, "fghij", **current)
        self.phase(run, "count", count, "lmnop")
        return run

    def verdicts(self, run):
        code, lines = summarize("bar1", run)
        found = [line.split(": ", 1)[0] for line in lines
                 if "byte-identical" in line or "before and after" in line]
        self.assertEqual(len(found), 5, lines)
        self.assertEqual(len([line for line in lines if line.startswith("NOT SHOWN: ")]), 4,
                         lines)
        return code, found, lines

    def test_runs_differing_only_in_times_uids_pod_suffixes_and_versions_pass(self):
        code, found, _ = self.verdicts(self.run_dir())
        self.assertEqual((code, found), (0, ["PASS"] * 5))

    def test_a_note_that_differs_fails_the_events_and_shows_both(self):
        code, found, lines = self.verdicts(self.run_dir(note="alone is pending."))
        self.assertEqual((code, found), (1, ["PASS", "FAIL", "PASS", "PASS", "PASS"]))
        self.assertTrue(any(line.startswith("RECORD: Events: first difference, this one:")
                            and "alone is pending." in line for line in lines), lines)

    def test_a_log_line_only_in_this_release_fails_the_logs(self):
        extra = [{"ts": stamp(T0), "level": "info", "msg": "something new"}]
        code, found, _ = self.verdicts(self.run_dir(extra=extra))
        self.assertEqual((code, found), (1, ["FAIL", "PASS", "PASS", "PASS", "PASS"]))

    def test_a_line_that_is_not_json_fails_the_logs(self):
        code, found, _ = self.verdicts(self.run_dir(raw="thread 'main' panicked at src/x.rs\n"))
        self.assertEqual((code, found), (1, ["FAIL", "PASS", "PASS", "PASS", "PASS"]))

    def test_a_log_line_with_its_keys_reordered_fails_the_logs(self):
        moved = {"msg": "started", "ts": stamp(T0), "level": "info", "version": "1"}
        run = self.run_dir()
        self.phase(run, "current", 1, "fghij", raw=json.dumps(moved) + "\n")
        self.phase(run, "previous", 1, "abcde", raw=json.dumps(
            {"ts": stamp(T0), "level": "info", "msg": "started", "version": "1"}) + "\n")
        code, found, _ = self.verdicts(run)
        self.assertEqual((code, found), (1, ["FAIL", "PASS", "PASS", "PASS", "PASS"]))

    def test_one_source_s_lines_out_of_order_fail_the_logs(self):
        ended = {"ts": stamp(T0), "level": "info", "msg": "ended", "namespace": "bench0029-n",
                 "owner": {"name": "alone"}}
        run = self.run_dir()
        self.phase(run, "previous", 1, "abcde", extra=[ended])
        write(os.path.join(run, "kausa-current.log"), "".join(json.dumps(line) + "\n" for line in [
            {"ts": stamp(T0), "level": "info", "msg": "started", "version": "1"},
            self.incident("shared", "bench0029-n", 1, suffix="fghij"), ended,
            self.incident("alone", "bench0029-n", 1, suffix="fghij")]))
        code, found, _ = self.verdicts(run)
        self.assertEqual((code, found), (1, ["FAIL", "PASS", "PASS", "PASS", "PASS"]))

    def test_lines_of_different_sources_in_another_order_pass(self):
        run = self.run_dir()
        later = [self.incident("alone", "bench0029-n", 1, suffix="fghij")]
        write(os.path.join(run, "kausa-current.log"), "".join(json.dumps(line) + "\n" for line in [
            {"ts": stamp(T0), "level": "info", "msg": "started", "version": "1"},
            self.incident("shared", "bench0029-n", 1, suffix="fghij")] + later))
        code, found, _ = self.verdicts(run)
        self.assertEqual((code, found), (0, ["PASS"] * 5))

    def test_an_event_with_its_keys_reordered_fails_the_events(self):
        def reorder(event):
            event["series"] = {"lastObservedTime": event["series"]["lastObservedTime"],
                               "count": 2}
        code, found, _ = self.verdicts(self.run_dir(event=reorder))
        self.assertEqual((code, found), (1, ["PASS", "FAIL", "PASS", "PASS", "PASS"]))

    def test_a_changed_event_name_related_or_series_fails_the_events(self):
        changes = [lambda e: e["metadata"].update(name="kausa.detected.0123456789abcdef.0"),
                   lambda e: e["related"].update(name="alone-6b5c4d3e2-fghij"),
                   lambda e: e["series"].update(count=3)]
        for change in changes:
            code, found, _ = self.verdicts(self.run_dir(event=change))
            self.assertEqual((code, found), (1, ["PASS", "FAIL", "PASS", "PASS", "PASS"]))

    def test_a_changed_metric_value_fails_the_metrics(self):
        code, found, _ = self.verdicts(self.run_dir(metric=4))
        self.assertEqual((code, found), (1, ["PASS", "PASS", "PASS", "FAIL", "PASS"]))

    def test_held_gauges_that_differ_pass_and_are_recorded(self):
        """kausa_records samples the cluster at the last tick."""
        code, found, lines = self.verdicts(self.run_dir(held=(5, 2)))
        self.assertEqual((code, found), (0, ["PASS"] * 5))
        for line in ('RECORD: previous: held at the last tick, not compared: '
                     'kausa_records{kind="events"} 4',
                     'RECORD: current: held at the last tick, not compared: '
                     'kausa_records{kind="events"} 5',
                     "RECORD: current: Warnings of any namespace, not kausa's, last seen at most "
                     "600 s before the last tick: 1"):
            self.assertIn(line, lines)
        self.assertFalse([line for line in lines if "kausa_owner_cache_entries" in line])

    def test_an_owner_cache_that_differs_fails_the_metrics(self):
        """kausa_owner_cache_entries is compared: it was equal in every bar1 run."""
        code, found, _ = self.verdicts(self.run_dir(held=(4, 3)))
        self.assertEqual((code, found), (1, ["PASS", "PASS", "PASS", "FAIL", "PASS"]))

    def test_any_other_gauge_that_differs_fails_the_metrics(self):
        code, found, _ = self.verdicts(self.run_dir(tracked=2))
        self.assertEqual((code, found), (1, ["PASS", "PASS", "PASS", "FAIL", "PASS"]))

    def test_the_shared_count_differs_only_where_the_exception_allows(self):
        run = self.run_dir()
        self.phase(run, "current", 2, "fghij")
        code, found, _ = self.verdicts(run)
        self.assertEqual(found[:4], ["PASS"] * 4)
        self.assertEqual(found[4], "FAIL")

    def test_a_count_equal_before_and_after_fails(self):
        code, found, _ = self.verdicts(self.run_dir(count=1))
        self.assertEqual((code, found[-1]), (1, "FAIL"))

    def test_phases_with_one_incident_line_leave_the_comparisons_unmet(self):
        """Without shared's incident the count has no after, which fails."""
        run = self.run_dir()
        for phase, suffix in (("previous", "abcde"), ("current", "fghij")):
            write(os.path.join(run, f"kausa-{phase}.log"), "".join(
                json.dumps(line) + "\n" for line in [
                    {"ts": stamp(T0), "level": "info", "msg": "started", "version": "1"},
                    self.incident("alone", "bench0029-n", 1, suffix=suffix)]))
        code, found, lines = self.verdicts(run)
        self.assertEqual(found, ["UNMET"] * 4 + ["FAIL"], lines)
        self.assertIn("RECORD: UNMET: current: fewer than 2 incidents, or no Event or message",
                      lines)


class Bar3(unittest.TestCase):
    """measure-incidents.sh bar4's run directory, as bar3 reads it."""

    def run_dir(self, queue, after_hwm=150000, values=("reportRemediations", "reportEnd"),
                longest=True):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        told = [f"chart value: incidents.{v}=true" for v in values]
        write(os.path.join(run, "run.txt"),
              "\n".join(told + (["longest names: yes"] if longest else [])) + "\n")
        write(os.path.join(run, "summary.txt"), f"queue length, derived, max: {queue}\n")
        write(os.path.join(run, "memory.txt"), "before rss_kib=100000 hwm_kib=100500\n"
              f"after rss_kib=120000 hwm_kib={after_hwm}\n")
        return run

    def verdict(self, lines):
        found = [line for line in lines if "a full fact queue" in line]
        self.assertEqual(len(found), 1, lines)
        return found[0].split(": ", 1)[0]

    def test_a_queue_never_full_is_not_shown(self):
        code, lines = summarize("bar3", self.run_dir(12))
        self.assertEqual((code, self.verdict(lines)), (0, "NOT SHOWN"))
        self.assertIn("RECORD: added, the high-water mark after the drain less the RSS before: "
                      "50000 KiB, an upper bound that holds the burst's watches, Events and "
                      "Incidents too", lines)

    def test_a_full_queue_within_the_bound_passes(self):
        code, lines = summarize("bar3", self.run_dir(1024, after_hwm=101000))
        self.assertEqual((code, self.verdict(lines)), (0, "PASS"))

    def test_a_full_queue_above_the_bound_is_not_shown_since_it_is_an_upper_bound(self):
        code, lines = summarize("bar3", self.run_dir(1024))
        self.assertEqual((code, self.verdict(lines)), (0, "NOT SHOWN"))

    def test_switches_off_leave_it_not_shown(self):
        code, lines = summarize("bar3", self.run_dir(1024, after_hwm=101000,
                                                     values=("reportEnd",)))
        self.assertEqual((code, self.verdict(lines)), (0, "NOT SHOWN"))

    def test_short_names_leave_it_not_shown(self):
        code, lines = summarize("bar3", self.run_dir(1024, after_hwm=101000, longest=False))
        self.assertEqual((code, self.verdict(lines)), (0, "NOT SHOWN"))


class Bar4(unittest.TestCase):
    """measure-ends.sh bar4's run directory."""

    def run_dir(self, off, on, spread=0, sent=500, dropped=0, ignored=0, duplicates=0, ended=0):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        rows = []
        for phase, added in (("off", off), ("on", on)):
            for i, step in enumerate((0, spread, 0), 1):
                rows.append(f"{phase}-idle-{i} rss_kib={50000 + step} hwm_kib=60000")
                rows.append(f"{phase}-full-{i} rss_kib={50000 + added + step} hwm_kib=90000")
            write(os.path.join(run, f"metrics-{phase}-before.txt"),
                  'kausa_remediation_notifications_total{outcome="sent"} 0\n')
            write(os.path.join(run, f"metrics-{phase}-after.txt"),
                  f'kausa_remediation_notifications_total{{outcome="sent"}} {sent}\n'
                  f'kausa_remediation_notifications_total{{outcome="dropped"}} {dropped}\n'
                  f'kausa_remediations_ignored_total{{reason="duplicate"}} {duplicates}\n'
                  f'kausa_remediations_ignored_total{{reason="invalid"}} {ignored}\n')
            write_lines(os.path.join(run, f"kausa-{phase}.log"),
                        [outcome("fail-0000", "fixed", T0)] * ended)
        write(os.path.join(run, "memory.txt"), "\n".join(rows) + "\n")
        return run

    def verdicts(self, run, namespaces="32", checks="500"):
        code, lines = summarize("bar4", run, checks, namespaces)
        table = [line for line in lines if f"0028's table at {checks} entries" in line]
        share = [line for line in lines if "this ADR's share" in line]
        self.assertEqual((len(table), len(share)), (1, 1), lines)
        return code, table[0].split(": ", 1)[0], share[0].split(": ", 1)[0]

    def test_fewer_than_500_entries_leave_both_not_shown(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440, sent=496), checks="496"),
                         (0, "NOT SHOWN", "NOT SHOWN"))

    def test_a_table_and_a_share_within_the_bars_pass(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440)), (0, "PASS", "PASS"))

    def test_a_share_within_the_noise_is_not_shown(self):
        self.assertEqual(self.verdicts(self.run_dir(300, 350, spread=40)),
                         (0, "PASS", "NOT SHOWN"))

    def test_the_share_s_margin_is_four_times_the_spread(self):
        # 40 KiB, ±32: within 64 by twice the spread, not by four times.
        self.assertEqual(self.verdicts(self.run_dir(300, 340, spread=8)),
                         (0, "PASS", "NOT SHOWN"))

    def test_the_table_s_margin_is_twice_the_spread(self):
        # 500 KiB, ±20: within 512 by the spread, not by twice it.
        self.assertEqual(self.verdicts(self.run_dir(495, 500, spread=10)),
                         (0, "NOT SHOWN", "PASS"))

    def test_a_share_beyond_the_noise_fails(self):
        self.assertEqual(self.verdicts(self.run_dir(300, 500, spread=4)),
                         (1, "PASS", "FAIL"))

    def test_a_table_above_its_bar_is_not_shown_since_it_is_an_upper_bound(self):
        self.assertEqual(self.verdicts(self.run_dir(600, 640)), (0, "NOT SHOWN", "PASS"))

    def test_remediations_whose_messages_the_full_queue_dropped_are_taken(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440, sent=2, dropped=498)),
                         (0, "PASS", "PASS"))

    def test_fewer_remediations_taken_than_entries_leave_both_not_shown(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440, sent=2, dropped=497)),
                         (0, "NOT SHOWN", "NOT SHOWN"))

    def test_a_share_negative_beyond_the_noise_is_not_shown(self):
        # -212 KiB, ±16: RSS cannot attribute memory the ADR's fields would have saved.
        self.assertEqual(self.verdicts(self.run_dir(412, 200, spread=4)),
                         (0, "PASS", "NOT SHOWN"))

    def test_duplicates_from_a_relist_do_not_unmeet_it(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440, duplicates=500)),
                         (0, "PASS", "PASS"))

    def test_an_ignored_remediation_leaves_both_not_shown(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440, ignored=1)),
                         (0, "NOT SHOWN", "NOT SHOWN"))

    def test_an_ended_check_leaves_both_not_shown(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440, ended=1)),
                         (0, "NOT SHOWN", "NOT SHOWN"))

    def test_too_few_namespaces_leave_both_not_shown(self):
        self.assertEqual(self.verdicts(self.run_dir(400, 440), namespaces="31"),
                         (0, "NOT SHOWN", "NOT SHOWN"))


class Bar6(unittest.TestCase):
    """`bar6`: 500 Incidents closing within one minute, with reportEnd off and then on."""

    def run_dir(self, relists=(1, 1), dropped=(0, 0), restarts=(0, 0), no_incident=0,
                errors=(0, 0), logs=("kausa-off.log", "kausa.log"), spread=59.9, closed=500,
                signals=50, unseen=0):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        for i, log in enumerate(logs):
            write_lines(os.path.join(run, log),
                        [{"ts": stamp(T0), "level": "info", "msg": "started"}]
                        + [{"ts": stamp(T0 + 1), "level": "warn", "msg": "event watch error",
                            "namespace": None, "error": "fake"}] * errors[i]
                        + [{"ts": rfc3339(T0 + 400 + spread * k / max(closed - 1, 1)),
                            "level": "info", "msg": "incident closed",
                            "closed": {"basis": "state"} if k < unseen else {
                                "basis": "state",
                                "last_seen": stamp(T0 + 60 + signals * k / max(closed - 1, 1))}}
                           for k in range(closed if log == "kausa.log" else 0)])
        for i, phase in enumerate(("off", "on")):
            write(os.path.join(run, f"metrics-{phase}-before.txt"), "")
            ended = 500 if phase == "on" else 0
            write(os.path.join(run, f"metrics-{phase}-after.txt"),
                  f"kausa_watch_errors_total 0\n"
                  f"kausa_watch_relists_total {relists[i]}\n"
                  f'kausa_watch_restarts_total{{watch="pods"}} {restarts[i]}\n'
                  f'kausa_notifications_total{{outcome="sent"}} {500 - dropped[i]}\n'
                  f'kausa_notifications_total{{outcome="dropped"}} {dropped[i]}\n'
                  f'kausa_incident_ends_total{{kind="closed",result="reported"}} {ended}\n'
                  f'kausa_incident_ends_total{{kind="closed",result="no-incident"}} '
                  f'{no_incident if phase == "on" else 0}\n')
        write_lines(os.path.join(run, "hooks-on.jsonl"), [
            {"status": 200, "body": json.dumps({
                "type": "closed", "fingerprint": f"fp-{i}", "first_seen": stamp(T0),
                "object": {"namespace": "bench0029-on-failing-0", "name": f"fail-{i:04d}"}})}
            for i in range(500)])
        return summarize("bar6", run, "500")

    def test_as_many_relists_as_with_reportend_off_pass(self):
        status, lines = self.run_dir()
        self.assertIn("PASS: no more relists (1) than the same scenario with reportEnd off (1)",
                      lines)
        self.assertEqual(status, 0, lines)

    def test_more_relists_than_with_reportend_off_fail(self):
        status, lines = self.run_dir(relists=(0, 1))
        self.assertIn("FAIL: no more relists (1) than the same scenario with reportEnd off (0)",
                      lines)
        self.assertEqual(status, 1, lines)

    def test_relists_in_phases_with_no_logged_watch_error_pass(self):
        status, lines = self.run_dir()
        for phase, log in (("off", "kausa-off.log"), ("on", "kausa.log")):
            self.assertIn(f"PASS: reportEnd {phase}: a relist counts as a 410's only in a phase "
                          f"with no logged watch error (1 relists, 0 watch error lines in {log})",
                          lines)

    def test_a_relist_beside_a_logged_watch_error_fails(self):
        status, lines = self.run_dir(errors=(0, 1))
        self.assertIn("FAIL: reportEnd on: a relist counts as a 410's only in a phase with no "
                      "logged watch error (1 relists, 1 watch error lines in kausa.log)", lines)
        self.assertEqual(status, 1, lines)

    def test_a_relist_without_the_phase_log_is_not_shown(self):
        status, lines = self.run_dir(logs=("kausa-off.log",))
        self.assertIn("NOT SHOWN: reportEnd on: a relist counts as a 410's only in a phase with "
                      "no logged watch error (1 relists) (no kausa.log)", lines)

    def test_closings_within_one_minute_pass(self):
        status, lines = self.run_dir()
        self.assertIn("PASS: the 500 Incidents closing within one minute: the last incident "
                      "closed line 59.900 s after the first, at most 60 s (the signals' "
                      "last_seen within 50.000 s)", lines)
        self.assertEqual(status, 0, lines)

    def test_closings_over_one_minute_fail(self):
        status, lines = self.run_dir(spread=60.5, signals=55)
        self.assertIn("FAIL: the 500 Incidents closing within one minute: the last incident "
                      "closed line 60.500 s after the first, at most 60 s (the signals' "
                      "last_seen within 55.000 s)", lines)
        self.assertEqual(status, 1, lines)

    def test_signals_ended_over_55_seconds_leave_the_minute_unmet(self):
        status, lines = self.run_dir(spread=95, signals=95)
        self.assertIn("UNMET: the 500 Incidents closing within one minute: the last incident "
                      "closed line 95.000 s after the first (the signals' last_seen 95.000 s "
                      "apart, not within 55 s)", lines)
        self.assertIn("RECORD: UNMET: the signals' last_seen 95.000 s apart, not within 55 s: "
                      "the scenario's premise for the closings' minute", lines)
        self.assertFalse([line for line in lines if line.startswith(("PASS: ", "FAIL: "))],
                         lines)
        self.assertEqual(status, 1, lines)

    def test_a_closed_line_with_no_last_seen_leaves_the_minute_unmet(self):
        status, lines = self.run_dir(unseen=1)
        self.assertIn("UNMET: the 500 Incidents closing within one minute: the last incident "
                      "closed line 59.900 s after the first (the signals' last_seen within 55 s "
                      "not shown, 1 closed lines with no last_seen)", lines)
        self.assertEqual(status, 1, lines)

    def test_missing_closed_lines_leave_the_minute_not_shown(self):
        status, lines = self.run_dir(closed=499)
        self.assertIn("NOT SHOWN: the 500 Incidents closing within one minute: the last incident "
                      "closed line at most 60 s after the first (499 incident closed lines in "
                      "kausa.log, not 500)", lines)

    def test_a_restart_fails(self):
        status, lines = self.run_dir(restarts=(0, 1))
        self.assertTrue([line for line in lines
                         if line.startswith("FAIL: reportEnd on: no watch error or restart")],
                        lines)
        self.assertEqual(status, 1, lines)

    def test_a_dropped_detected_message_leaves_the_bar_unmet(self):
        status, lines = self.run_dir(dropped=(0, 3))
        self.assertTrue([line for line in lines if line.startswith(
            "RECORD: UNMET: reportEnd on: 3 detected messages dropped by the queue")], lines)
        self.assertFalse([line for line in lines if line.startswith("PASS: ")], lines)
        self.assertTrue([line for line in lines if line.startswith("UNMET: no more relists")],
                        lines)

    def test_a_closing_with_no_incident_leaves_the_bar_unmet(self):
        status, lines = self.run_dir(no_incident=270)
        self.assertTrue([line for line in lines if line.startswith(
            "RECORD: UNMET: 270 closings counted no-incident, not 0")], lines)
        self.assertFalse([line for line in lines if line.startswith("PASS: ")], lines)
        self.assertTrue([line for line in lines if line.startswith(
            "FAIL: the closed messages received (500)")], lines)
        self.assertEqual(status, 1, lines)


class Creates(unittest.TestCase):
    """`creates`: the creates of Remediations from the API server's audit log."""

    def event(self, **change):
        entry = {"stage": "ResponseComplete", "verb": "create",
                 "objectRef": {"apiGroup": "kurita.fedeam.com", "resource": "remediations",
                               "namespace": "bench0029-failing-0", "name": "kurita.a"},
                 "responseStatus": {"code": 201}, "requestReceivedTimestamp": rfc3339(T0 + 10),
                 "stageTimestamp": rfc3339(T0 + 10.002)}
        entry.update(change)
        return json.dumps(entry)

    def test_only_created_remediations_of_the_prefix_since_the_start(self):
        other = {"apiGroup": "kurita.fedeam.com", "resource": "remediations",
                 "namespace": "bench0029-other", "name": "kurita.b"}
        audit = "\n".join([
            self.event(),
            "not json",
            self.event(stage="ResponseStarted"),
            self.event(verb="list"),
            self.event(objectRef=other),
            self.event(responseStatus={"code": 409}),
            self.event(requestReceivedTimestamp=rfc3339(T0 - 10)),
        ]) + "\n"
        done = subprocess.run([sys.executable, "-I", SUMMARY, "creates", rfc3339(T0),
                               "bench0029-failing-"], input=audit, capture_output=True,
                              text=True, check=True)
        self.assertEqual([json.loads(line) for line in done.stdout.splitlines()],
                         [{"namespace": "bench0029-failing-0", "name": "kurita.a",
                           "received": rfc3339(T0 + 10), "completed": rfc3339(T0 + 10.002)}])



class Bar9(unittest.TestCase):
    """The new term's Incident detected by the tick stamped SEEN, its close `gap` seconds later."""

    SEEN = T0 + 1000.988

    def run_dir(self, gap, after=0, killed_log=True, failed=False, sent=1, outcomes=0,
                scraped=True, unkilled=False):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        crash = {"apiVersion": "apps/v1", "kind": "Deployment", "name": "crash"}
        killed = {"ts": rfc3339(T0 + 100.5), "msg": "incident", "owner": crash,
                  "first_seen": rfc3339(T0 + 35.5)}
        write_lines(os.path.join(run, "kausa-a-killed.log"), [killed] if killed_log else [])
        if failed:
            write_lines(os.path.join(run, "killed-log-failed.txt"), [])
        if unkilled:
            write_lines(os.path.join(run, "not-killed.txt"), [])
        if scraped:
            with open(os.path.join(run, "metrics-before-kill.txt"), "w", encoding="utf-8") as sink:
                sink.write(f'kausa_remediation_notifications_total{{outcome="sent"}} {sent}\n'
                           'kausa_remediation_notifications_total{outcome="dropped"} 0\n'
                           'kausa_incident_ends_total{kind="closed",result="observed"} 0\n'
                           'kausa_incident_ends_total{kind="outcome",result="observed"} '
                           f"{outcomes}\n")
        first = self.SEEN - 65
        last = self.SEEN + after * 5
        detected = {"ts": rfc3339(self.SEEN), "msg": "incident", "owner": crash,
                    "first_seen": rfc3339(first)}
        closed = {"ts": rfc3339(self.SEEN + gap), "msg": "incident closed", "object": crash,
                  "first_seen": stamp(first),
                  "closed": {"at": stamp(self.SEEN + gap), "last_seen": stamp(last)}}
        write_lines(os.path.join(run, "kausa-a.log"), [detected, closed])
        write_lines(os.path.join(run, "hooks.jsonl"),
                    [{"status": 200, "body": json.dumps({"type": "closed"})}])
        return summarize("bar9", run, stamp(T0 + 35.5), "crash")

    def close_clause(self, out):
        return [line for line in out if "first tick more than 330 s" in line]

    def kill_clause(self, out):
        return [line for line in out if "killing the leader" in line]

    def test_the_killed_leaders_log_with_no_close_passes(self):
        status, out = self.run_dir(334.999)
        self.assertEqual(status, 0, out)
        self.assertTrue(self.kill_clause(out)[0].startswith("PASS"), out)

    def test_a_failed_logs_previous_leaves_the_kill_clause_not_shown(self):
        status, out = self.run_dir(334.999, failed=True)
        self.assertEqual(status, 0, out)
        self.assertTrue(self.kill_clause(out)[0].startswith("NOT SHOWN"), out)

    def unmet(self, out, why):
        """Both clauses UNMET, held or not, and the premise recorded with its reason."""
        self.assertTrue(self.kill_clause(out)[0].startswith("UNMET"), out)
        self.assertTrue(self.close_clause(out)[0].startswith("UNMET"), out)
        premise = [line for line in out if "the scenario's premise for the kill" in line]
        self.assertEqual(len(premise), 1, out)
        self.assertTrue(premise[0].startswith("RECORD: UNMET: "), out)
        self.assertIn(why, premise[0])

    def test_no_remediation_sent_before_the_kill_leaves_the_bar_unmet(self):
        status, out = self.run_dir(334.999, sent=0)
        self.assertEqual(status, 1, out)
        self.unmet(out, "0 remediation notifications sent, 0 outcomes")

    def test_an_outcome_before_the_kill_leaves_the_bar_unmet(self):
        status, out = self.run_dir(334.999, outcomes=1)
        self.assertEqual(status, 1, out)
        self.unmet(out, "1 remediation notifications sent, 1 outcomes")

    def test_no_metrics_before_the_kill_leave_the_bar_unmet(self):
        status, out = self.run_dir(334.999, scraped=False)
        self.assertEqual(status, 1, out)
        self.unmet(out, "no metrics from the leader before the kill")

    def test_an_unmet_premise_does_not_hide_a_close_that_fails(self):
        status, out = self.run_dir(340.0, sent=0)
        self.assertEqual(status, 1, out)
        self.assertTrue(self.close_clause(out)[0].startswith("FAIL"), out)

    def test_a_leader_not_killed_leaves_the_bar_unmet_with_no_clause_judged(self):
        status, out = self.run_dir(334.999, sent=0, unkilled=True)
        self.assertEqual(status, 1, out)
        self.unmet(out, "the leader not killed, the leader before the kill: 0 remediation")
        self.assertTrue(self.kill_clause(out)[0].endswith("(the leader not killed)"), out)
        self.assertTrue(self.close_clause(out)[0].endswith("(the leader not killed)"), out)

    def test_an_empty_killed_log_leaves_the_kill_clause_not_shown(self):
        status, out = self.run_dir(334.999, killed_log=False)
        self.assertEqual(status, 0, out)
        self.assertTrue(self.kill_clause(out)[0].startswith("NOT SHOWN"), out)

    def test_a_close_a_millisecond_under_335_seconds_passes(self):
        status, out = self.run_dir(334.999)
        self.assertEqual(status, 0, out)
        self.assertTrue(self.close_clause(out)[0].startswith("PASS"), out)
        self.assertIn("(334.999 s, the tick before at 329.999 s, nominal: the gap less 5 s, no "
                      "line stamps that tick;", self.close_clause(out)[0])

    def test_a_close_just_over_330_seconds_passes_as_the_first_tick_over(self):
        status, out = self.run_dir(330.0004)
        self.assertEqual(status, 0, out)
        self.assertTrue(self.close_clause(out)[0].startswith("PASS"), out)

    def test_a_close_whose_tick_before_was_already_over_330_seconds_fails(self):
        status, out = self.run_dir(335.4)
        self.assertEqual(status, 1, out)
        self.assertTrue(self.close_clause(out)[0].startswith("FAIL"), out)

    def test_a_close_a_tick_past_the_first_one_over_fails(self):
        status, out = self.run_dir(340.0)
        self.assertEqual(status, 1, out)
        self.assertTrue(self.close_clause(out)[0].startswith("FAIL"), out)

    def test_a_close_at_330_seconds_or_sooner_fails(self):
        status, out = self.run_dir(330.0)
        self.assertEqual(status, 1, out)
        self.assertTrue(self.close_clause(out)[0].startswith("FAIL"), out)

    def test_a_last_signal_ticks_after_the_detecting_one_is_counted_from_its_tick(self):
        status, out = self.run_dir(334.999 + 10, after=2)
        self.assertEqual(status, 0, out)
        self.assertIn("RECORD: the last signal 2 ticks after the tick that logged the Incident",
                      out)
        self.assertIn("RECORD: the closes' gaps to their last signal, from their fields to the "
                      "second: [335.0] s", out)


if __name__ == "__main__":
    unittest.main()
