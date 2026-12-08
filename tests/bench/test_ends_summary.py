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


def ticks(path, begin, end):
    """The tick gauges scraped once a second, a tick every 5 seconds that takes 10 ms."""
    with open(path, "w", encoding="utf-8") as sink:
        for at in range(int(begin), int(end)):
            start = begin + (at - begin) // 5 * 5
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


class Bar5(unittest.TestCase):
    """`bar5`: the gets of replicasets from the audit log, owner lookups and all."""

    def judge(self, gets):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        held = T0 + 300
        ticks(os.path.join(run, "metrics-1hz.txt"), T0, T0 + 1200)
        with open(os.path.join(run, "loop-held.txt"), "w", encoding="utf-8") as sink:
            sink.write(f"stop {held} cont {held + 15}\n")
        write_lines(os.path.join(run, "audit.jsonl"), [
            {"verb": "get", "resource": "replicasets", "namespace": "bench0029-failing-0",
             "name": f"rs-{i}", "received": datetime.datetime.fromtimestamp(
                 at, datetime.timezone.utc).isoformat().replace("+00:00", "Z")}
            for i, at in enumerate(gets)])
        return summarize("bar5", run, "bench0029-failing-")

    def reads(self):
        return [T0 + 10 + i * 0.5 for i in range(1000)]

    def test_reads_of_the_read_slot_pass(self):
        status, lines = self.judge(self.reads())
        self.assertEqual(status, 0, lines)
        self.assertFalse([line for line in lines if "owner lookup, which" in line], lines)

    def test_an_owner_lookup_beside_a_read_fails_with_its_note(self):
        status, lines = self.judge(self.reads() + [T0 + 10.1])
        self.assertEqual(status, 1, lines)
        self.assertTrue([line for line in lines
                         if line.startswith("FAIL: starts at least 312.5 ms apart (")], lines)
        self.assertTrue([line for line in lines if "owner lookup, which" in line], lines)


if __name__ == "__main__":
    unittest.main()
