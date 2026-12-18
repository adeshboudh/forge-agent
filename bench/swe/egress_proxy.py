#!/usr/bin/env python3
"""A CONNECT-only proxy that lets a benchmark container reach named hosts and nothing else.

Why: a benchmark task must not be able to read the upstream fix. Docker gives
every container internet access by default, so the runner puts task containers
on an `--internal` network (no route out) and this proxy is the only way out.
It tunnels HTTPS to the allowed hosts (the model API) and answers 403 to
everything else, including plain HTTP.

Standard library only, and written for Python 3.6 because it runs inside the
task images, whose Python is old.

Usage: egress_proxy.py --allow api.meta.ai [--allow host ...] [--port 3128]
Denied requests are logged to stderr as `DENY ...`.
"""

import argparse
import socket
import socketserver
import sys
import threading


def pump(src, dst):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
    except OSError:
        pass
    finally:
        for s in (src, dst):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


class Handler(socketserver.StreamRequestHandler):
    allowed = set()

    def deny(self, what):
        print("DENY " + what[:100], file=sys.stderr, flush=True)
        self.wfile.write(b"HTTP/1.1 403 Forbidden\r\n\r\n")

    def handle(self):
        self.request.settimeout(30)
        try:
            line = self.rfile.readline(4096).decode("latin-1").strip()
            while self.rfile.readline(4096).strip():  # discard the request headers
                pass
        except OSError:
            return
        parts = line.split()
        if len(parts) < 2 or parts[0] != "CONNECT":
            return self.deny(line)
        host, _, port = parts[1].rpartition(":")
        if host.lower() not in self.allowed or port != "443":
            return self.deny(parts[1])
        try:
            upstream = socket.create_connection((host, 443), timeout=15)
        except OSError:
            self.wfile.write(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
            return
        self.request.settimeout(None)
        upstream.settimeout(None)
        self.wfile.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
        self.wfile.flush()
        t = threading.Thread(target=pump, args=(upstream, self.request), daemon=True)
        t.start()
        pump(self.request, upstream)
        t.join()
        upstream.close()


class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--allow", action="append", required=True)
    p.add_argument("--port", type=int, default=3128)
    args = p.parse_args()
    Handler.allowed = {h.lower() for h in args.allow}
    print("allowing %s on :%d" % (sorted(Handler.allowed), args.port), file=sys.stderr, flush=True)
    Server(("0.0.0.0", args.port), Handler).serve_forever()


if __name__ == "__main__":
    main()
