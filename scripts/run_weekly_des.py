#!/usr/bin/env python3
"""Run the W-A weekly acceptance on an isolated MOM-MCP database over standard I/O."""

import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import shlex
import sqlite3
import subprocess
import time

ROOT = Path(__file__).resolve().parent.parent
DAY = 1440
END = 7 * DAY
SCENARIO = "wa-weekly-analysis"
START = "2030-01-01T06:00:00Z"
SEED = 43


def require(condition, context):
    if not condition:
        raise RuntimeError(context)


def save_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n")


@contextmanager
def mcp(binary, *arguments):
    with subprocess.Popen(
        [str(binary), *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        text=True, encoding="utf-8",
    ) as process:
        sequence = 0

        def exchange(method, params, notify=False, accept_error=False):
            nonlocal sequence
            sequence += 1
            request = {"jsonrpc": "2.0", "method": method, "params": params}
            if not notify:
                request["id"] = sequence
            process.stdin.write(json.dumps(request) + "\n")
            process.stdin.flush()
            if notify:
                return None
            response = json.loads(process.stdout.readline())
            require(response.get("id") == sequence, response)
            if accept_error and "error" in response:
                return response["error"]
            require("result" in response, response)
            return response["result"]

        exchange("initialize", {
            "protocolVersion": "2025-03-26", "capabilities": {},
            "clientInfo": {"name": "weekly-analysis-acceptance", "version": "1"},
        })
        exchange("notifications/initialized", {}, notify=True)

        def call(tool, **arguments):
            result = exchange("tools/call", {"name": tool, "arguments": arguments})
            payload = result.get("structuredContent")
            if payload is None:
                payload = json.loads(result["content"][0]["text"])
            return payload

        try:
            yield call, exchange
        finally:
            process.stdin.close()
            try:
                require(process.wait(timeout=10) == 0, f"MCP process failed: {arguments[0]}")
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise


def successful(call, tool, **arguments):
    result = call(tool, **arguments)
    require(result.get("ok") is True, (tool, result))
    # Trusted-execute manager reads wrap world.query-shaped envelopes; unwrap for callers
    # that expect the ordinary business body (e.g. read_events → events at the top level).
    if "protocol_version" in result and isinstance(result.get("data"), dict):
        return result["data"]
    return result


def scenario():
    definition = json.loads((ROOT / "fixtures/wa-cnc.json").read_text())
    definition.update(scenario_id=SCENARIO, title="W-A · 七天运营分析")
    definition["model_parameters"] = {
        "asset": "VMC-01", "stop_on_alarm": True,
        "alarm_delay": {"distribution": "truncated_normal", "mean_minutes": 250,
                        "standard_deviation_minutes": 65, "min_minutes": 60},
        "repair_delay": {"distribution": "truncated_normal", "mean_minutes": 20,
                         "standard_deviation_minutes": 5, "min_minutes": 5},
    }
    definition["manufacturing"].update(equipment_events=True, initial_stock=2550)
    definition["capabilities"].append("request_maintenance")
    definition["event_rules"] = [
        {"event": "work_order_arrival", "delay": {
            "distribution": "truncated_normal", "mean_minutes": 35,
            "standard_deviation_minutes": 7, "min_minutes": 16,
        }},
        {"event": "receipt_arrival", "repeat": False, "delay": {
            "distribution": "uniform", "min_minutes": 9519.1, "max_minutes": 9519.2,
        }},
    ]
    return definition


def configure_shifts(binary, database, definition, shift_hours=None):
    centers = [{"work_center": item["id"], "active": True}
               for item in definition["production_flow"]["work_centers"]]
    standard = [("A", "06:00", "14:00"), ("B", "14:00", "22:00")]
    shift_hours = shift_hours or {}
    shifts = [
        {"shift_id": f"{item['work_center']}-{label}", "work_center": item["work_center"],
         "start_local": start, "end_local": end}
        for item in centers
        for label, start, end in shift_hours.get(item["work_center"], standard)
    ]
    with mcp(binary, "settings-stdio", "--site", "SITE-A", "--draft-tools",
             "--activation-actor", "planner", "--db", str(database)) as (call, _):
        successful(call, "create_mes_settings_draft", draft_id="WA-WEEK", base_version=1,
                   idempotency_key="draft", work_centers=centers, shifts=shifts)
        preview = successful(call, "preview_mes_settings_draft", draft_id="WA-WEEK")
        successful(call, "activate_mes_settings_draft", draft_id="WA-WEEK",
                   idempotency_key="activate", reason="Weekly DES acceptance",
                   candidate_fingerprint=preview["candidate_fingerprint"])


def read_events(call, run, after, through):
    records = []
    while after < through:
        page = successful(call, "read_events", run_id=run, after=after, limit=100)
        events = page["events"]
        require(bool(events), ("missing event page", after, through))
        require(events[0]["cursor"] == after + 1, ("event cursor gap", after))
        records.extend(events)
        after = events[-1]["cursor"]
    require(after == through, ("unexpected events beyond commit", after, through))
    return records


def run_week(binary, database, scope, *, end=END, seed=SEED, progress=None, event_call=None):
    with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
        base = successful(call, "open_scenario", scenario_id=SCENARIO, version=1)
        run = successful(call, "open_from_base", run_id=base["run_id"], seed=seed,
                         idempotency_key="week-seed")["run_id"]
        after = 0
        daily = []
        repair_requests = []
        started = time.monotonic()
        for minute in range(1, end + 1):
            result = successful(call, "advance_to", run_id=run, target_minute=minute)
            require(result["committed_minute"] == minute, result)
            cursor = result["business_cursor"]
            for event in read_events(event_call or call, run, after, result["event_cursor"]):
                if event["kind"] == "cnc_equipment_stopped" and minute < end:
                    asset = event["payload"]["asset"]
                    repair = successful(
                        call, "call_tool", run_id=run, name="request_maintenance",
                        authorization_ref=f"weekly-repair-{event['cursor']}",
                        arguments={"asset": asset, "expected_cursor": cursor,
                                   "idempotency_key": f"repair-{event['cursor']}"},
                    )
                    repair_requests.append({"minute": minute, "asset": asset, "accepted": repair["ok"]})
            after = result["event_cursor"]
            if progress and (minute == end or minute % 60 == 0):
                progress(minute)
            if minute % DAY == 0 or minute == end:
                with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
                    row = connection.execute("SELECT state FROM mes_runs WHERE run=?", (run,)).fetchone()
                    # The mock allocates the MES state only after its first business change.
                    stock = json.loads(row[0])["stock"] if row else scenario()["manufacturing"]["initial_stock"]
                daily.append({"minute": minute, "raw_stock": stock})
                if not progress:
                    print(f"Committed day {minute // DAY}/{end // DAY} ({minute} minutes)", flush=True)

        require(successful(call, "advance_to", run_id=run, target_minute=end) == result,
                "retry changed the final receipt")
        status = successful(call, "get_run", run_id=run)
        snapshot = successful(call, "save_snapshot", run_id=run, idempotency_key="week-snapshot",
                              expected_committed_minute=end, expected_event_cursor=status["event_cursor"],
                              expected_business_cursor=status["cursor"])
        fork = successful(call, "open_from_snapshot", snapshot_id=snapshot["snapshot_id"],
                          idempotency_key="week-fork")
        require(fork["run_id"] != run and fork["committed_minute"] == end, fork)
        for field in ("event_cursor", "business_cursor", "scenario_fingerprint"):
            require(fork[field] == snapshot[field], (field, fork, snapshot))
        evidence = {"status": status, "snapshot": snapshot["snapshot_id"], "run_id": fork["run_id"], "restored_run": fork["run_id"],
                    "daily": daily, "repair_requests": repair_requests,
                    "advance_seconds": round(time.monotonic() - started, 2)}
    return evidence


def verify_readback(binary, database, scope, evidence, *, end=END):
    run = evidence["restored_run"]
    flags = ["stdio", "--db", str(database), "--world-read-only", "--world-read-run", run, *scope]
    with mcp(binary, *flags) as (call, exchange):
        names = {tool["name"] for tool in exchange("tools/list", {})["tools"]}
        require("read_production_trend" in names and "advance_to" not in names, names)
        require(call("advance_to", run_id=run, target_minute=end + 1)["code"] == "UNKNOWN_TOOL",
                "read-only endpoint accepted a write")
        status = successful(call, "get_run", run_id=run)
        require(status["clock"] == end, status)
        points = []
        after = 0
        while True:
            page = successful(call, "read_production_trend", run_id=run, after_minute=after)
            points.extend(page["trend"]["series"][0]["points"])
            if not page["has_more"]:
                break
            require(page["next_after_minute"] > after, page)
            after = page["next_after_minute"]
        require([minute for minute, _ in points] == list(range(1, end + 1)), "trend has gaps")
    evidence["trend"] = points


def prepare_run(binary, output, *, definition=None, shift_hours=None):
    database = output / "runs.sqlite"
    settings = output / "settings.sqlite"
    if definition is None:
        definition = scenario()
    path = output / "scenario.json"
    save_json(path, definition)
    subprocess.run([str(binary), "register-scenario", "--db", str(database), "--file", str(path)],
                   check=True)
    configure_shifts(binary, settings, definition, shift_hours)
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings),
             "--production-start", START]
    return database, scope

def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("output", type=Path, help="New output directory for the isolated run")
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    cli.add_argument("--days", type=int, choices=range(1, END // DAY + 1), default=END // DAY,
                     help="Virtual days to capture (default: 7)")
    args = cli.parse_args()
    binary = args.binary.resolve()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    database, scope = prepare_run(binary, output)
    end = args.days * DAY
    evidence = run_week(binary, database, scope, end=end)
    verify_readback(binary, database, scope, evidence, end=end)
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        row = connection.execute("SELECT payload FROM scenario_run_snapshots WHERE id=?",
                                 (evidence["snapshot"],)).fetchone()
        require(row is not None, "snapshot was not stored")
        snapshot = json.loads(row[0])
    require(snapshot["watermarks"]["committed_minute"] == end, snapshot["watermarks"])
    save_json(output / "snapshot.json", snapshot)
    save_json(output / "run-evidence.json", evidence)
    # Reopen the restored run with its frozen start time.
    launch = [str(binary), "stdio", "--db", str(database), "--world-protocol",
              "--world-run", evidence["run_id"], "--production-site", "SITE-A",
              "--production-settings-db", str(output / "settings.sqlite")]
    print(shlex.join(launch))


if __name__ == "__main__":
    main()
