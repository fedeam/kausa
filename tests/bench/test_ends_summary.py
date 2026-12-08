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


class Held(unittest.TestCase):
    """`held`: 32 checks of 4 ReplicaSets, answers held 2 seconds."""

    def run_dir(self, gets, accepted):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        write_lines(os.path.join(run, "held-2.jsonl"), gets)
        write_lines(os.path.join(run, "kausa-held-2.log"),
                    [outcome(f"held-{c:02d}", "not-observed", accepted + 1300)
                     for c in range(32)])
        with open(os.path.join(run, "accepted-held-2.txt"), "w", encoding="utf-8") as sink:
            sink.write(f"{accepted}\n")
        ticks(os.path.join(run, "ticks-held-2.txt"), T0, accepted + 1400)
        return run

    def clause(self, lines, start):
        found = [line for line in lines if line.split(": ", 1)[-1].startswith(start)]
        self.assertEqual(len(found), 1, lines)
        return found[0]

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


if __name__ == "__main__":
    unittest.main()
