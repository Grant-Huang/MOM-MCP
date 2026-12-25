#!/usr/bin/env python3
"""Classify read-only world outcomes without retrying or changing the run."""

import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

from run_five_domain_template import (
    ALL_DESKTOPS,
    MINUTES,
    advance,
    prepare,
    query,
    template,
    write_binding,
)
from run_weekly_des import ROOT, mcp, require, successful

BINARY = ROOT / "target/debug/mom-mcp"
QUALITY = "mes.quality.read_overview"
SHIFT = "mes.production.read_shift_capacity_snapshot"
SAMPLE_PATH = ROOT / "fixtures/read-reliability-samples.json"
RETRY = {
    "success": False,
    "empty": False,
    "missing_evidence": False,
    "rejected": False,
    "invalid_argument": False,
    "not_connected": False,
    "not_visible": False,
    "unauthorized": False,
    "access_denied": False,
    "offline": False,
    "timeout": False,
    "rate_limited": False,
    "structure": False,
}


class Source(BaseHTTPRequestHandler):
    status = 200
    delay = 0
    calls = 0

    def do_POST(self):
        type(self).calls += 1
        length = int(self.headers.get("Content-Length", "0"))
        self.rfile.read(length)
        if self.delay:
            time.sleep(self.delay)
        self.send_response(self.status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        if self.status == 200:
            body = (
                b'[{"id":17,"name":"EXT-1","company_id":[7,"Company"],'
                b'"product_id":[24,"Bracket"],"state":"confirmed"}]'
            )
        else:
            body = b'{"error":"private upstream message"}'
        try:
            self.wfile.write(body)
        except BrokenPipeError:
            return

    def log_message(self, *_args):
        return


def classify(response=None, http_status=None, timed_out=False):
    if timed_out:
        return "timeout"
    if http_status == 401:
        return "unauthorized"
    if http_status == 429:
        return "rate_limited"
    if not isinstance(response, dict):
        return "structure"
    if response.get("ok") is True:
        data = response.get("data") or {}
        if data.get("items") == []:
            return "empty"
        rework = data.get("rework") or {}
        if rework.get("coverage") == "REWORK_FACTS_UNAVAILABLE":
            return "missing_evidence"
        if response.get("protocol_version") != 1:
            return "structure"
        return "success"
    code = response.get("code")
    return {
        "INVALID_ARGUMENT": "invalid_argument",
        "UNSUPPORTED_CAPABILITY": "not_connected",
        "NOT_VISIBLE": "not_visible",
        "NO_DATA_IN_WINDOW": "empty",
        "ACCESS_DENIED": "access_denied",
        "WORLD_UNAVAILABLE": "offline",
    }.get(code, "structure")


def cursor_of(database, run):
    connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
    try:
        row = connection.execute(
            "SELECT cursor FROM scenario_runs WHERE id = ?", (run,)
        ).fetchone()
    finally:
        connection.close()
    require(row, run)
    return row[0]


def redacted(text, secrets):
    for secret in secrets:
        require(secret not in text, secret)


def record(rows, name, outcome, started, calls):
    rows.append({
        "case": name,
        "outcome": outcome,
        "retry": RETRY[outcome],
        "calls": calls,
        "elapsed_ms": int((time.monotonic() - started) * 1000),
    })


def http_describe(url, token, timeout):
    body = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "world.describe", "arguments": {}},
    }).encode()
    request = urllib.request.Request(
        url,
        data=body,
        headers={
            "Authorization": "Bearer " + token,
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": "2025-11-25",
        },
    )
    started = time.monotonic()
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            payload = json.loads(response.read())
            return response.status, payload, False, started
    except urllib.error.HTTPError as error:
        return error.code, None, False, started
    except TimeoutError:
        return None, None, True, started


def start_http(binding, token_file):
    process = subprocess.Popen(
        [
            str(BINARY),
            "world-adapter",
            "--binding",
            str(binding),
            "--http-listen",
            "127.0.0.1:0",
            "--http-token-file",
            str(token_file),
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
        env={**os.environ, "MOM_EMIT_LISTENER": "1"},
    )
    line = process.stderr.readline()
    match = re.search(r"(127\.0\.0\.1:\d+)", line or "")
    require(match, line)
    return process, f"http://{match.group(1)}/MCP"


def main():
    write_samples = "--write-samples" in sys.argv
    root = Path(tempfile.mkdtemp(prefix="mom-read-reliability-"))
    rows = []
    secrets = []
    source = None
    http = None
    try:
        definition = template()
        run_dir = root / "run"
        database, settings = prepare(BINARY, run_dir, definition)
        run, _ = advance(
            BINARY, database, settings, definition["scenario_id"], MINUTES
        )
        binding = run_dir / "binding.json"
        write_binding(binding, database, settings, run, ALL_DESKTOPS)
        before = cursor_of(database, run)
        secrets.extend([str(database), str(settings), run])

        with mcp(BINARY, "world-adapter", "--binding", str(binding)) as (
            call,
            _,
        ):
            started = time.monotonic()
            described = successful(call, "world.describe")
            record(rows, "discover", "success", started, 1)
            redacted(json.dumps(described), secrets)

            started = time.monotonic()
            quality = query(call, QUALITY, {"from_minute": 0})
            outcome = classify(quality)
            require(outcome == "success", quality)
            record(rows, "quality_success", outcome, started, 1)

            started = time.monotonic()
            invalid = query(call, QUALITY, {"from": "yesterday"})
            outcome = classify(invalid)
            require(outcome == "invalid_argument", invalid)
            record(rows, "invalid_window", outcome, started, 1)

            started = time.monotonic()
            missing = query(
                call,
                SHIFT,
                {
                    "line": "LINE-A",
                    "shift": "SHIFT-0",
                    "local_date": "2026-03-09",
                },
            )
            outcome = classify(missing)
            require(outcome == "not_visible", missing)
            record(rows, "unknown_shift_date", outcome, started, 1)

        denied_desktops = dict(ALL_DESKTOPS)
        denied_desktops["quality"] = False
        denied = run_dir / "denied.json"
        write_binding(denied, database, settings, run, denied_desktops)
        with mcp(BINARY, "world-adapter", "--binding", str(denied)) as (
            call,
            _,
        ):
            started = time.monotonic()
            rejected = query(call, QUALITY, {"from_minute": 0})
            outcome = classify(rejected)
            require(outcome == "not_connected", rejected)
            record(rows, "quality_denied", outcome, started, 1)

        missing_facts = json.loads(json.dumps(definition))
        missing_facts["scenario_id"] = "wa-five-domain-no-rework"
        inspection = missing_facts["manufacturing"]["automatic_inspection"]
        inspection.pop("quality_facts")
        facts_dir = root / "no-rework"
        facts_db, facts_settings = prepare(BINARY, facts_dir, missing_facts)
        facts_run, _ = advance(
            BINARY,
            facts_db,
            facts_settings,
            missing_facts["scenario_id"],
            MINUTES,
        )
        facts_binding = facts_dir / "binding.json"
        write_binding(
            facts_binding,
            facts_db,
            facts_settings,
            facts_run,
            ALL_DESKTOPS,
        )
        with mcp(
            BINARY, "world-adapter", "--binding", str(facts_binding)
        ) as (call, _):
            started = time.monotonic()
            quality = query(call, QUALITY, {"from_minute": 0})
            outcome = classify(quality)
            require(outcome == "missing_evidence", quality)
            require(quality["data"]["rework"]["quantity"] is None, quality)
            record(rows, "missing_rework", outcome, started, 1)

        fresh_dir = root / "fresh"
        fresh_db, fresh_settings = prepare(BINARY, fresh_dir, definition)
        scope = [
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            str(fresh_settings),
            "--production-start",
            "2026-03-08T08:00:00Z",
        ]
        with mcp(
            BINARY, "stdio", "--db", str(fresh_db), "--world-execute", *scope
        ) as (host, _):
            base = successful(
                host,
                "open_scenario",
                scenario_id=definition["scenario_id"],
                version=1,
            )["run_id"]
            fresh_run = successful(
                host,
                "open_from_base",
                run_id=base,
                seed=7,
                idempotency_key="fresh",
            )["run_id"]
            successful(
                host,
                "call_tool",
                run_id=fresh_run,
                name="create_item",
                authorization_ref="product",
                arguments={
                    "item_id": "FRAME",
                    "base_unit": "each",
                    "expected_cursor": 0,
                    "idempotency_key": "product",
                },
            )
            successful(host, "advance_to", run_id=fresh_run, target_minute=1)
        fresh_binding = fresh_dir / "binding.json"
        write_binding(
            fresh_binding, fresh_db, fresh_settings, fresh_run, ALL_DESKTOPS
        )
        with mcp(
            BINARY, "world-adapter", "--binding", str(fresh_binding)
        ) as (call, _):
            started = time.monotonic()
            empty = query(call, QUALITY, {"from_minute": 0})
            outcome = classify(empty)
            require(outcome == "empty", empty)
            record(rows, "empty_quality", outcome, started, 1)

        token = "a" * 64
        token_file = root / "token"
        token_file.write_text(token)
        token_file.chmod(0o600)
        secrets.append(token)
        http, url = start_http(binding, token_file)
        status, payload, timed_out, started = http_describe(url, "b" * 64, 5)
        outcome = classify(payload, status, timed_out)
        require(outcome == "unauthorized", status)
        record(rows, "bad_token", outcome, started, 1)
        status, payload, timed_out, started = http_describe(url, token, 5)
        structured = payload["result"]["structuredContent"]
        outcome = classify(structured, status, timed_out)
        require(outcome == "success", structured)
        record(rows, "http_discover", outcome, started, 1)
        redacted(json.dumps(payload), secrets)
        http.terminate()
        http.wait(timeout=5)
        http = None

        source = HTTPServer(("127.0.0.1", 0), Source)
        threading.Thread(target=source.serve_forever, daemon=True).start()
        os.environ["MOM_TEST_ODOO"] = "local-test"
        external = {
            "mes": {
                "kind": "odoo",
                "instance": "plant-A",
                "url": f"http://127.0.0.1:{source.server_port}",
                "database": "private-orders-db",
                "company_id": 7,
                "token_env": "MOM_TEST_ODOO",
            }
        }
        other = {
            "mes": {
                "kind": "snapshot",
                "instance": "release-A",
                "path": str(ROOT / "fixtures/work-order-delay-demo.json"),
            }
        }
        external_path = root / "external.json"
        other_path = root / "other.json"
        external_path.write_text(json.dumps(external))
        other_path.write_text(json.dumps(other))
        secrets.extend([
            "private-orders-db",
            "local-test",
            "private upstream message",
        ])
        with mcp(
            BINARY, "world-adapter", "--binding", str(external_path)
        ) as (call, _):
            Source.calls = 0
            started = time.monotonic()
            observed = call(
                "world.observe",
                selection={"type": "work_order"},
                limit=1,
            )
            outcome = classify(observed)
            require(outcome == "success", observed)
            require(Source.calls == 1, Source.calls)
            record(rows, "source_success", outcome, started, Source.calls)

            Source.status = 403
            Source.calls = 0
            started = time.monotonic()
            denied_source = call(
                "world.observe",
                selection={"type": "work_order"},
                limit=1,
            )
            outcome = classify(denied_source)
            require(outcome == "access_denied", denied_source)
            require(Source.calls == 1, Source.calls)
            record(rows, "source_denied", outcome, started, Source.calls)
            redacted(json.dumps(denied_source), secrets)

            Source.status = 200
            Source.delay = 9
            Source.calls = 0
            started = time.monotonic()
            timed = call(
                "world.observe",
                selection={"type": "work_order"},
                limit=1,
            )
            outcome = classify(timed)
            require(outcome == "offline", timed)
            require(Source.calls == 1, Source.calls)
            record(rows, "source_timeout", "timeout", started, Source.calls)
            Source.delay = 0

            source.shutdown()
            source.server_close()
            source = None
            started = time.monotonic()
            offline = call(
                "world.observe",
                selection={"type": "work_order"},
                limit=1,
            )
            outcome = classify(offline)
            require(outcome == "offline", offline)
            record(rows, "source_offline", outcome, started, 1)

        with mcp(BINARY, "world-adapter", "--binding", str(other_path)) as (
            call,
            _,
        ):
            started = time.monotonic()
            other_read = successful(
                call,
                "world.query",
                operation="mes.work_order.find",
                arguments={"order_number": "WO-123"},
            )
            require(other_read["work_order"] == "WO-123", other_read)
            record(rows, "other_source_after_offline", "success", started, 1)

        source = HTTPServer(("127.0.0.1", 0), Source)
        Source.status = 200
        Source.delay = 0
        threading.Thread(target=source.serve_forever, daemon=True).start()
        external["mes"]["url"] = f"http://127.0.0.1:{source.server_port}"
        external_path.write_text(json.dumps(external))
        with mcp(
            BINARY, "world-adapter", "--binding", str(external_path)
        ) as (call, _):
            started = time.monotonic()
            recovered = call(
                "world.observe",
                selection={"type": "work_order"},
                limit=1,
            )
            outcome = classify(recovered)
            require(outcome == "success", recovered)
            record(rows, "source_recovered", outcome, started, 1)

        fixture_started = time.monotonic()
        require(classify(http_status=429) == "rate_limited", 429)
        record(rows, "rate_limit_fixture", "rate_limited", fixture_started, 0)
        fixture_started = time.monotonic()
        require(classify({"ok": True, "data": {}}) == "structure", "structure")
        record(rows, "structure_fixture", "structure", fixture_started, 0)

        after = cursor_of(database, run)
        require(before == after, (before, after))
        require(all(row["retry"] is False for row in rows), rows)
        latencies = sorted(row["elapsed_ms"] for row in rows if row["calls"])
        rank = max(1, (len(latencies) * 95 + 99) // 100)
        index = min(len(latencies) - 1, rank - 1)
        summary = {
            "contract": "read_reliability@1",
            "local_simulation": True,
            "deployment_verified": False,
            "logical_requests": sum(1 for row in rows if row["calls"]),
            "first_success": sum(
                1 for row in rows if row["outcome"] == "success"
            ),
            "rejected": sum(
                1
                for row in rows
                if row["outcome"]
                in {
                    "invalid_argument",
                    "not_connected",
                    "not_visible",
                    "unauthorized",
                    "access_denied",
                }
            ),
            "empty": sum(1 for row in rows if row["outcome"] == "empty"),
            "missing_evidence": sum(
                1 for row in rows if row["outcome"] == "missing_evidence"
            ),
            "timeout": sum(1 for row in rows if row["outcome"] == "timeout"),
            "p95_ms": latencies[index],
            "cursor_unchanged": True,
            "automatic_retry": False,
            "cases": rows,
            "unverified": [
                "部署入口",
                "AgentPod 重试预算",
                "真实限流响应",
            ],
        }
        if write_samples:
            SAMPLE_PATH.write_text(
                json.dumps(summary, ensure_ascii=False, indent=2) + "\n"
            )
        elif SAMPLE_PATH.exists():
            saved = json.loads(SAMPLE_PATH.read_text())
            require(saved["contract"] == summary["contract"], saved)
            require(saved["automatic_retry"] is False, saved)
            require(saved["cursor_unchanged"] is True, saved)
        print(json.dumps({
            "ok": True,
            "logical_requests": summary["logical_requests"],
            "p95_ms": summary["p95_ms"],
        }, ensure_ascii=False))
    finally:
        if http is not None:
            http.terminate()
            http.wait(timeout=5)
        if source is not None:
            source.shutdown()
            source.server_close()
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
