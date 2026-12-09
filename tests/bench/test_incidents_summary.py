"""Tests of incidents_summary.py's readers on synthetic run directories, standard library only.

Usage: python3 -I -m unittest discover -s tests/bench -p 'test_*.py'
"""
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import incidents_summary  # noqa: E402


class MemoryAdded(unittest.TestCase):
    def run_dir(self, text):
        run = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", run], check=True))
        with open(os.path.join(run, "memory.txt"), "w", encoding="utf-8") as sink:
            sink.write(text)
        return run

    def test_the_after_hwm_less_the_before_rss(self):
        run = self.run_dir("before rss_kib=100000 hwm_kib=100500\n"
                           "after rss_kib=120000 hwm_kib=150000\n")
        self.assertEqual(incidents_summary.memory_added(run), "50000 KiB")

    def test_blank_lines_are_skipped(self):
        run = self.run_dir("\nbefore rss_kib=100000 hwm_kib=100500\n\n"
                           "after rss_kib=120000 hwm_kib=150000\n\n")
        self.assertEqual(incidents_summary.memory_added(run), "50000 KiB")


if __name__ == "__main__":
    unittest.main()
