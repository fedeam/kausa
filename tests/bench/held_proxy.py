"""A delaying proxy for bar 5 of ADR 0029 (docs/how-to/measure-ends.md, mode bar5-held), standard
library only. It listens on 127.0.0.1 and forwards every request to `kubectl proxy` on another
127.0.0.1 port, streaming the answers, watches included. Once the file --hold-after names exists,
it holds the metadata `get` of one ReplicaSet, GET
/apis/apps/v1/namespaces/<namespace>/replicasets/<name> with no watch: the answer is read from the
API server at once and sent to kausa --hold seconds after the request came. Nothing else is held.

measure-ends.sh creates that file just before it creates the Remediations, so the owner lookups of
the incidents' detection, which read the same ReplicaSets, are answered at once. Every such `get`
after it is held: the read slot's forced reads, and an owner lookup too, should kausa make one
(for a new Pod, or once a cache entry is older than its 600 seconds, which the forced reads
refill).

For each held request it appends one JSON line to the log: the namespace, the name, the HTTP
status, the times the request came and its answer left (Unix seconds) and the seconds it was held.
No header, query or body is logged, and nothing about any other request.

Usage: python3 -I held_proxy.py --port P --upstream-port U --hold SECONDS --hold-after FILE
         --log FILE
"""
import argparse
import http.client
import json
import os
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

HELD = re.compile(r"^/apis/apps/v1/namespaces/([a-z0-9-]{1,63})/replicasets/([a-z0-9.-]{1,253})$")
# Hop-by-hop headers (RFC 9110, 7.6.1), never forwarded.
HOP = {"connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding",
       "upgrade"}
LOCK = threading.Lock()


def options():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--upstream-port", type=int, required=True)
    parser.add_argument("--hold", type=float, required=True)
    parser.add_argument("--hold-after", required=True)
    parser.add_argument("--log", required=True)
    args = parser.parse_args()
    if not 0 <= args.hold <= 60:
        parser.error("--hold takes 0 to 60 seconds")
    return args


ARGS = None


def held(method, target):
    """The namespace and name of a ReplicaSet get to hold, or None."""
    if method != "GET":
        return None
    parts = urlsplit(target)
    match = HELD.match(parts.path)
    if not match or "watch" in parse_qs(parts.query):
        return None
    if not os.path.exists(ARGS.hold_after):
        return None
    return match.group(1), match.group(2)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def forward(self):
        came = time.time()
        hold = held(self.command, self.path)
        length = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(length) if length else None
        headers = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
        upstream = http.client.HTTPConnection("127.0.0.1", ARGS.upstream_port)
        try:
            upstream.request(self.command, self.path, body=body, headers=headers)
            answer = upstream.getresponse()
            if hold is not None:
                data = answer.read()
                wait = came + ARGS.hold - time.time()
                if wait > 0:
                    time.sleep(wait)
                self.send_response(answer.status, answer.reason)
                for key, value in answer.getheaders():
                    if key.lower() not in HOP and key.lower() != "content-length":
                        self.send_header(key, value)
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                left = time.time()
                line = {"namespace": hold[0], "name": hold[1], "status": answer.status,
                        "received": round(came, 6), "answered": round(left, 6),
                        "held_s": round(left - came, 6)}
                with LOCK, open(ARGS.log, "a", encoding="utf-8") as log:
                    log.write(json.dumps(line) + "\n")
                return
            self.send_response(answer.status, answer.reason)
            for key, value in answer.getheaders():
                if key.lower() not in HOP and key.lower() != "content-length":
                    self.send_header(key, value)
            self.send_header("transfer-encoding", "chunked")
            self.end_headers()
            while True:
                chunk = answer.read1(65536)
                if not chunk:
                    break
                self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                self.wfile.flush()
            self.wfile.write(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True
        finally:
            upstream.close()

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = forward

    def log_message(self, *_):
        pass


def main():
    global ARGS
    ARGS = options()
    server = ThreadingHTTPServer(("127.0.0.1", ARGS.port), Handler)
    server.daemon_threads = True
    print(f"held_proxy: 127.0.0.1:{ARGS.port} -> 127.0.0.1:{ARGS.upstream_port}, "
          f"ReplicaSet gets held {ARGS.hold} s once {ARGS.hold_after} exists", file=sys.stderr,
          flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
