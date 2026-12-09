"""Tests of held_proxy.py against a fake upstream on 127.0.0.1, standard library only. No cluster
and no kubectl: the upstream answers each path with a fixed status, and the tests read what the
proxy sends, on one kept-alive connection where the framing matters.

Usage: python3 -I -m unittest discover -s tests/bench -p 'test_*.py'
"""
import http.client
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PROXY = os.path.join(os.path.dirname(os.path.abspath(__file__)), "held_proxy.py")
HELD_PATH = "/apis/apps/v1/namespaces/bench0029-held/replicasets/held-00-0"


class Upstream(BaseHTTPRequestHandler):
    """Answers /204 and /304 with that status, anything else 200 with a body of 5 bytes."""

    protocol_version = "HTTP/1.1"

    def answer(self):
        status = {"/204": 204, "/304": 304}.get(self.path, 200)
        self.send_response(status)
        if status == 200:
            self.send_header("content-length", "5")
        elif status == 304:
            self.send_header("etag", '"a"')
        self.end_headers()
        if status == 200 and self.command != "HEAD":
            self.wfile.write(b"hello")

    do_GET = do_HEAD = answer

    def log_message(self, *_):
        pass


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class Proxy(unittest.TestCase):
    hold = 0.3

    def start(self, upstream_port):
        work = tempfile.mkdtemp()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", work], check=True))
        self.mark = os.path.join(work, "accepted")
        self.log = os.path.join(work, "held.jsonl")
        port = free_port()
        proxy = subprocess.Popen(
            [sys.executable, "-I", PROXY, "--port", str(port), "--upstream-port",
             str(upstream_port), "--hold", str(self.hold), "--hold-after", self.mark,
             "--log", self.log], stderr=subprocess.DEVNULL)
        self.addCleanup(proxy.wait)
        self.addCleanup(proxy.terminate)
        deadline = time.time() + 10
        while True:
            try:
                socket.create_connection(("127.0.0.1", port), timeout=1).close()
                break
            except OSError:
                if time.time() > deadline:
                    raise
                time.sleep(0.05)
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        self.addCleanup(connection.close)
        return connection

    def with_upstream(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return self.start(server.server_address[1])

    def ask(self, connection, method, path):
        connection.request(method, path)
        answer = connection.getresponse()
        return answer.status, dict(answer.getheaders()), answer.read()

    def test_bodiless_answers_keep_the_connection_framed(self):
        connection = self.with_upstream()
        # Each bodiless answer is followed, on the same connection, by a GET whose body must
        # come whole: a stray chunk left by the one before would break it.
        for method, path, status in [("HEAD", "/x", 200), ("GET", "/204", 204),
                                     ("GET", "/304", 304)]:
            got, headers, body = self.ask(connection, method, path)
            self.assertEqual((got, body), (status, b""), (method, path))
            self.assertNotIn("transfer-encoding", {k.lower() for k in headers}, headers)
            self.assertEqual(self.ask_tail(connection), (200, b"hello"), (method, path))

    def logged(self, count):
        """The log's entries once it holds `count`: the proxy appends a line after the answer
        has left, so the client can read the answer before the line is written."""
        deadline = time.time() + 5
        while True:
            entries = []
            if os.path.exists(self.log):
                with open(self.log, encoding="utf-8") as source:
                    entries = [json.loads(line) for line in source if line.endswith("\n")]
            if len(entries) >= count or time.time() > deadline:
                return entries
            time.sleep(0.02)

    def ask_tail(self, connection):
        got, _, body = self.ask(connection, "GET", "/x")
        return got, body

    def test_a_head_keeps_the_upstream_length(self):
        connection = self.with_upstream()
        _, headers, _ = self.ask(connection, "HEAD", "/x")
        self.assertEqual({k.lower(): v for k, v in headers.items()}.get("content-length"), "5")

    def test_an_unreachable_upstream_answers_502(self):
        connection = self.start(free_port())
        got, headers, body = self.ask(connection, "GET", "/x")
        self.assertEqual((got, body), (502, b""))
        self.assertEqual({k.lower(): v for k, v in headers.items()}.get("connection"), "close")

    def test_a_held_get_after_the_mark_is_held_and_logged(self):
        connection = self.with_upstream()
        began = time.time()
        self.assertEqual(self.ask_tail(connection), (200, b"hello"))
        got, _, _ = self.ask(connection, "GET", HELD_PATH)
        self.assertLess(time.time() - began, self.hold, "before the mark, no hold")
        self.assertEqual(got, 200)
        self.assertFalse(os.path.exists(self.log))
        with open(self.mark, "w", encoding="utf-8") as sink:
            sink.write("0\n")
        began = time.time()
        got, _, body = self.ask(connection, "GET", HELD_PATH)
        self.assertGreaterEqual(time.time() - began, self.hold)
        self.assertEqual((got, body), (200, b"hello"))
        self.assertEqual([(e["namespace"], e["name"], e["status"]) for e in self.logged(1)],
                         [("bench0029-held", "held-00-0", 200)])

    def test_a_held_get_with_no_upstream_answers_502_after_the_hold(self):
        connection = self.start(free_port())
        with open(self.mark, "w", encoding="utf-8") as sink:
            sink.write("0\n")
        began = time.time()
        got, _, _ = self.ask(connection, "GET", HELD_PATH)
        self.assertGreaterEqual(time.time() - began, self.hold)
        self.assertEqual(got, 502)
        self.assertEqual([entry["status"] for entry in self.logged(1)], [502])


if __name__ == "__main__":
    unittest.main()
