#!/usr/bin/env python3
"""Loopback-only prototype bridge to a single approved, read-only MCP snapshot."""
import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import re

from run_weekly_des import ROOT, mcp

ASSETS = ROOT / "docs/prototypes/work-order-delay"
FILES = {"/": ("index.html", "text/html"), "/work-order.css": ("work-order.css", "text/css"),
         "/work-order.js": ("work-order.js", "text/javascript")}
NUMBER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._/-]{0,63}")


def read_delay(binary, snapshot, order_number):
    with mcp(binary, str(snapshot), "--work-order-assistant") as (call, _):
        found = call("find_work_order", order_number=order_number)
        if "code" in found:
            return {"lookup": found}
        return {"lookup": found, "delay": call("read_work_order_delay", reference=found["reference"])}


class WorkOrderPrototype(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(10)

    def send_payload(self, status, body, media_type):
        self.send_response(status)
        self.send_header("Content-Type", f"{media_type}; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Content-Security-Policy",
                         "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(body)

    def send_json(self, status, payload):
        self.send_payload(status, json.dumps(payload, ensure_ascii=False).encode("utf-8"), "application/json")

    def permitted_host(self):
        return self.headers.get("Host") == f"127.0.0.1:{self.server.server_port}"

    def do_GET(self):
        if not self.permitted_host() or self.path not in FILES:
            self.send_error(404)
            return
        filename, media_type = FILES[self.path]
        self.send_payload(200, (ASSETS / filename).read_bytes(), media_type)

    def do_POST(self):
        expected_origin = f"http://127.0.0.1:{self.server.server_port}"
        if not self.permitted_host() or self.headers.get("Origin") != expected_origin:
            self.send_json(403, {"code": "UNAVAILABLE"})
            return
        if self.path != "/api/work-order-delay" or self.headers.get_content_type() != "application/json":
            self.send_json(404, {"code": "UNAVAILABLE"})
            return
        order = None
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if 0 < size <= 512:
                payload = json.loads(self.rfile.read(size))
                if isinstance(payload, dict) and list(payload) == ["order_number"]:
                    order = payload["order_number"]
        except (ValueError, UnicodeError):
            pass
        if not isinstance(order, str) or not NUMBER.fullmatch(order):
            self.send_json(400, {"code": "INVALID_ORDER_NUMBER"})
            return
        try:
            result = read_delay(self.server.binary, self.server.snapshot, order)
        except (OSError, ValueError, RuntimeError):
            self.send_json(503, {"code": "UNAVAILABLE"})
            return
        self.send_json(200, result)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("snapshot", type=Path)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/examples/analysis_snapshot")
    cli.add_argument("--port", type=int, default=4174)
    args = cli.parse_args()
    with HTTPServer(("127.0.0.1", args.port), WorkOrderPrototype) as server:
        server.binary = args.binary.resolve(strict=True)
        server.snapshot = args.snapshot.resolve(strict=True)
        print(f"http://127.0.0.1:{server.server_port}/", flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
