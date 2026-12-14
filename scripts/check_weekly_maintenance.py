#!/usr/bin/env python3
"""Replay two seven-day W-A runs and reconcile planned, fault and repair evidence."""

import argparse
import hashlib
import json
from pathlib import Path
import sqlite3
from datetime import datetime, timedelta
from math import isclose
from statistics import mean
from zoneinfo import ZoneInfo

from analyze_weekly_des import stamp, stock_history
from run_weekly_des import DAY, END, ROOT, SEED, START, mcp, prepare_run, require, run_week, save_json, scenario, successful, verify_readback


ASSET = "VMC-01"
CENTER = "WA-VMC"
SITE = "SITE-A"
ZONE = "America/Vancouver"
STOP_MINUTES = 45
PLANNED = [(day * DAY + 720, day * DAY + 720 + STOP_MINUTES) for day in range(7)]
SHIFT_HOURS = {CENTER: [("A1", "06:00", "10:00"), ("A2", "10:45", "14:00"), ("B", "14:00", "22:00")]}
EQUIPMENT_EVENTS = {"cnc_equipment_stopped", "cnc_repair_started", "cnc_repair_completed"}


def definition():
    value = scenario()
    value["title"] = "W-A · 计划停机与故障修复周验收"
    # One machining device makes the routing and clock reconciliation unambiguous.
    flow = value["production_flow"]
    flow["devices"] = [d for d in flow["devices"] if d["work_center"] != CENTER or d["id"] == ASSET]
    value["analysis_plan"] = {"planned_stops": {
        ASSET: [{"from_minute": start, "to_minute": end} for start, end in PLANNED],
        "HMC-01": [],
    }}
    return value


def read_calendar(binary, database, scope, run):
    local = datetime.fromisoformat(START).astimezone(ZoneInfo(ZONE)).date()
    planned, staffed = set(), set()
    records = []
    with mcp(binary, "stdio", "--db", str(database), "--world-protocol", "--world-run", run,
             "--world-analysis-reads", *scope) as (call, exchange):
        tools = {tool["name"] for tool in exchange("tools/list", {})["tools"]}
        require("world.query" in tools and "advance_to" not in tools, tools)
        for day in range(8):
            result = call("world.query", operation="mes.equipment.read_calendar",
                          arguments={"equipment_id": ASSET, "local_date": (local + timedelta(days=day)).isoformat()})
            data = result["data"]
            require(data["equipment_id"] == ASSET and data["timezone"] == ZONE, result)
            records.append(data)
            for field, minutes in [("shift_windows", staffed), ("planned_stop_windows", planned)]:
                for window in data[field]:
                    start, end = window["start_minute"], window["end_minute"]
                    clipped = set(range(max(0, start), min(END, end)))
                    require(start < end and not clipped & minutes, ("invalid or duplicate calendar window", window))
                    minutes.update(clipped)
        denied = call("world.query", operation="mes.equipment.read_calendar",
                      arguments={"equipment_id": ASSET, "local_date": local.isoformat(), "site": "SITE-B"})
        require(denied.get("code") == "INVALID_ARGUMENT", denied)
    expected_plan = {minute for start, end in PLANNED for minute in range(start, end)}
    nominal = {minute for minute in range(END) if minute % DAY >= 480}
    require(planned == expected_plan and staffed == nominal - planned, "calendar differs from the approved shift split")
    return records, planned, staffed, nominal


def reconcile_faults(events, ledger, requests):
    faults = []
    transitions = [event for event in events if event["kind"] in EQUIPMENT_EVENTS]
    for event in transitions:
        kind, minute = event["kind"], event["minute"]
        require(event["payload"]["asset"] == ASSET, event)
        if kind == "cnc_equipment_stopped":
            require(event["payload"]["reason"] == "VIBRATION_LIMIT", event)
            if faults:
                require(faults[-1]["end"] is not None and minute - faults[-1]["end"] >= 60,
                        ("fault interval or overlap", event))
            faults.append({"ref": f"FAULT-{event['cursor']}", "start": minute, "repair": None, "end": None})
        elif kind == "cnc_repair_started":
            require(faults and faults[-1]["repair"] is None and faults[-1]["end"] is None
                    and minute >= faults[-1]["start"], ("repair without a new fault", event))
            faults[-1]["repair"] = minute
        else:
            require(faults and faults[-1]["repair"] is not None and faults[-1]["end"] is None
                    and minute - faults[-1]["repair"] >= 5, ("invalid or duplicate restoration", event))
            faults[-1]["end"] = minute
    require(len(faults) >= 10, "fault sample too small")
    require([row["minute"] for row in requests if row["asset"] == ASSET and row["accepted"]]
            == [row["repair"] for row in faults if row["repair"] is not None],
            "maintenance command receipts do not match repair starts")
    # The MES stores state transitions for stop and completion; repair start belongs to the DES history.
    expected = [(e["kind"], e["cursor"], e["minute"]) for e in transitions if e["kind"] != "cnc_repair_started"]
    actual = [(e["kind"], e["event_cursor"], e["minute"]) for e in ledger
              if e["kind"] in EQUIPMENT_EVENTS and e["asset"] == ASSET]
    require(actual == expected, "MES equipment transitions do not match the DES event history")
    return faults


def machining_minutes(ledger, staffed, down, expected_cycle):
    dispatch = {}
    starts = {}
    occupied = set()
    through_break = 0
    through_fault = 0
    for entry in ledger:
        kind = entry["kind"]
        operation = entry.get("operation")
        work_order = entry.get("work_order")
        if kind == "operation_dispatch" and operation == "machining":
            require(entry["device"] == ASSET and work_order not in dispatch, entry)
            dispatch[work_order] = entry["minute"]
        elif kind == "operation_start" and operation in (None, "machining"):
            # The automatic first-operation start has no operation label; its dispatch names the asset.
            require(dispatch.pop(work_order, None) == entry["minute"] and work_order not in starts
                    and entry["minute"] in staffed and entry["minute"] not in down,
                    ("machining began while unavailable", entry))
            starts[work_order] = entry["minute"]
        elif kind == "operation_complete" and operation == "machining":
            require(work_order in starts, ("completion without a start", entry))
            start = starts.pop(work_order)
            stop = entry["minute"]
            # The first execution tick is the minute after dispatch. The completion tick counts.
            window = set(range(start + 1, stop + 1))
            ticks = (window & staffed) - down
            require(len(ticks) == expected_cycle and not ticks & occupied,
                    ("machining ticks disagree with the committed cycle", work_order, start, stop, len(ticks)))
            occupied.update(ticks)
            through_break += any(start < end and begin < stop for begin, end in PLANNED)
            through_fault += bool(window & staffed & down)
    require(not dispatch and through_break > 0 and through_fault > 0,
            "unstarted dispatch or missing machining coverage for an outage category")
    return {"completed_running_minutes": len(occupied), "completed_crossing_planned": through_break,
            "completed_crossing_fault": through_fault}


def summarize(snapshot, evidence, planned, staffed, nominal, analysis, output):
    require(snapshot["watermarks"]["committed_minute"] == END, snapshot["watermarks"])
    events = snapshot["des"]["timeline"]["events"]
    require([event["cursor"] for event in events] == list(range(1, len(events) + 1)), "event cursor discontinuity")
    state = json.loads(snapshot["tables"]["mes_runs"][0]["state"])
    faults = reconcile_faults(events, state["ledger"], evidence["repair_requests"])
    in_window = [fault for fault in faults if fault["start"] < END]
    down = {minute for fault in in_window for minute in range(fault["start"], fault["end"] or END)}
    restored = [f["end"] - f["start"] for f in in_window if f["end"] is not None]
    total = len(nominal)
    overlap = len(down & planned)
    unplanned_staffed = len(down & staffed)
    off_shift = len(down - nominal)
    require(overlap > 0 and unplanned_staffed > 0 and off_shift > 0
            and len(down) == overlap + unplanned_staffed + off_shift
            and total == len(planned) + unplanned_staffed + len(staffed - down),
            "fault and plan minutes do not partition the clock")
    require(restored and len(set(restored)) > 1, "repair distribution did not vary")
    motion = machining_minutes(state["ledger"], staffed, down,
                               snapshot["definition"]["manufacturing"]["machining_duration_minutes"])
    opening, closing, received, consumed, moves = stock_history(snapshot, state, events, evidence)
    overlay = {
        "source": "W-A equipment maintenance evidence", "site": SITE, "observed_at": stamp(END),
        "material": {}, "lots": {}, "equipment": {},
        "maintenance": {ASSET: {"equipment": ASSET, "from": stamp(0), "until": stamp(END),
            "operating_seconds": None, "failures": [
                {"failure_ref": f["ref"], "reason": "VIBRATION_LIMIT", "stopped_at": stamp(f["start"]),
                 "restored_at": stamp(f["end"]) if f["end"] is not None else None} for f in in_window]}},
    }
    path = output / "maintenance-analysis.json"
    save_json(path, overlay)
    with mcp(analysis, str(path)) as (call, exchange):
        tools = {tool["name"] for tool in exchange("tools/list", {})["tools"]}
        require("read_equipment_maintenance" in tools and "advance_to" not in tools, tools)
        metrics = call("read_equipment_maintenance", reference=ASSET)["evidence"]["metrics"]
        require(metrics["failure_count"] == len(in_window) and metrics["restored_failure_count"] == len(restored)
                and metrics["open_failure_count"] == len(in_window) - len(restored)
                and metrics["observed_failure_downtime_seconds"] == len(down) * 60
                and isclose(metrics["mean_time_to_restore_seconds"], mean(restored) * 60)
                and metrics["observed_operating_seconds_per_failure"] is None, metrics)
        require(call("read_equipment_maintenance", reference="OTHER-SITE")["code"] == "NOT_VISIBLE", "maintenance scope leaked")
    summary = {
        "minutes": END, "nominal_shift_minutes": total, "planned_stop_minutes": len(planned),
        "staffed_after_plan_minutes": len(staffed), "failures": len(in_window),
        "repairs": len(restored), "fault_minutes": len(down), "fault_during_planned_minutes": overlap,
        "fault_during_staffed_minutes": unplanned_staffed, "fault_off_shift_minutes": off_shift,
        "staffed_without_fault_minutes": len(staffed - down), "mean_restore_minutes": round(mean(restored), 3),
        "inventory": {"opening": opening, "received": received, "consumed": consumed, "closing": closing},
        "good_output": evidence["trend"][-1][1], "event_count": len(events), **motion,
    }
    return summary, {"events": events, "ledger": state["ledger"], "faults": faults, "moves": moves,
                     "daily": evidence["daily"], "trend": evidence["trend"], "metrics": metrics}


def trial(binary, analysis, output, seed):
    output.mkdir()
    database, scope = prepare_run(binary, output, definition=definition(), shift_hours=SHIFT_HOURS)
    evidence = run_week(binary, database, scope, seed=seed,
                        progress=lambda minute: print(f"{output.name}: day {minute // DAY}/7", flush=True)
                        if minute % DAY == 0 else None)
    verify_readback(binary, database, scope, evidence)
    records, planned, staffed, nominal = read_calendar(binary, database, scope, evidence["restored_run"])
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        payload = connection.execute("SELECT payload FROM scenario_run_snapshots WHERE id=?", (evidence["snapshot"],)).fetchone()
    require(payload, "missing committed snapshot")
    snapshot = json.loads(payload[0])
    summary, canonical = summarize(snapshot, evidence, planned, staffed, nominal, analysis, output)
    with mcp(binary, "stdio", "--db", str(database), "--scenario-tools", "--control-tools", *scope) as (call, _):
        replay = successful(call, "inspect_run", run_id=evidence["status"]["run_id"])
        require(replay["replay_verified"] is True, "committed DES replay differs")
    canonical["calendar"] = records
    return summary, canonical


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("output", type=Path, help="New isolated output directory")
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    cli.add_argument("--analysis", type=Path, default=ROOT / "target/debug/examples/analysis_snapshot")
    cli.add_argument("--seed", type=int, default=SEED)
    args = cli.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True)
    first, evidence = trial(args.binary.resolve(), args.analysis.resolve(), output / "first", args.seed)
    second, rerun = trial(args.binary.resolve(), args.analysis.resolve(), output / "rerun", args.seed)
    require(first == second, "same-seed metrics differ")
    for key in evidence:
        require(evidence[key] == rerun[key], f"same-seed {key} differs")
    digest = hashlib.sha256(json.dumps(evidence, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    result = {"seed": args.seed, "repeated": True, "evidence_sha256": digest, **first}
    save_json(output / "maintenance-reconciliation.json", result)
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
