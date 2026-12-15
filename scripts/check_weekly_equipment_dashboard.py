#!/usr/bin/env python3
"""Reconcile the W-A equipment dashboard against events and a restored run."""

import argparse
from math import isclose
from pathlib import Path

from check_weekly_maintenance import ASSET, CENTER, PLANNED, SHIFT_HOURS
from run_weekly_des import END, ROOT, mcp, prepare_run, read_events, require, run_week, save_json, scenario, successful


def definition():
    value = scenario()
    for device in value["production_flow"]["devices"]:
        if device["work_center"] == CENTER:
            device["equipment_type"] = "vertical_mill"
    value["analysis_plan"] = {
        "planned_stops": {ASSET: [{"from_minute": start, "to_minute": end} for start, end in PLANNED]},
        "standards": [{"equipment_class": "vertical_mill", "operation": "machining",
                       "route_version": "route-1", "standard_cycle_seconds": 8100, "cycle_quantity": 10,
                       "quantity_unit": "件", "standard_source_ref": "WA-VMC-STANDARD"}],
        "preventive_tasks": {ASSET: [{"task_id": "WA-VMC-01-PREVENTIVE", "due_minute": 500}]},
    }
    return value


def read_dashboard(call, run, start, end):
    query = {"run_id": run, "from_minute": start, "to_minute": end}
    overview = successful(call, "read_equipment_overview", **query, limit=100)
    require(overview["next_cursor"] is None, "device list exceeded acceptance page")
    cursor, intervals = None, []
    while True:
        page = successful(call, "read_equipment_state_intervals", **query, limit=100,
                          **({"cursor": cursor} if cursor else {}))
        require(page["committed_minute"] == overview["committed_minute"] and
                page["event_cursor"] == overview["event_cursor"], "interval waterline changed")
        intervals.extend(page["items"])
        cursor = page["next_cursor"]
        if not cursor:
            break
    return overview, intervals


def verify(call, run, start, end, events):
    overview, intervals = read_dashboard(call, run, start, end)
    devices = {row["equipment_id"]: row for row in overview["items"]}
    asset = devices[ASSET]
    by_device = {device: [] for device in devices}
    for row in intervals:
        by_device[row["equipment_id"]].append(row)
    for device, spans in by_device.items():
        edge = start
        minutes = {key: 0 for key in devices[device]["states"]["minutes"]}
        missing = 0
        for span in spans:
            left = max(start, span["start_minute"])
            right = min(end, span["end_minute"] if span["end_minute"] is not None else end)
            require(edge == left < right, ("uncovered or overlapping interval", device, span, edge))
            edge = right
            if "state" in span:
                minutes[span["state"]] += right - left
                require(span["ongoing"] == (span["end_minute"] is None), span)
            else:
                missing += right - left
        require(edge == end and devices[device]["states"]["minutes"] == minutes and
                devices[device]["states"]["unobserved_minutes"] == missing, (device, edge, minutes))

    faults = []
    for event in events:
        if (event["payload"] or {}).get("asset") != ASSET or event["minute"] > end:
            continue
        if event["kind"] == "cnc_equipment_stopped":
            faults.append([event["minute"], None, event["cursor"]])
        if event["kind"] == "cnc_repair_completed":
            faults[-1][1] = event["minute"]
    def overlap(a, b, c, d):
        return max(0, min(b, d) - max(a, c))

    downtime = sum(overlap(a, b or end, start, end) for a, b, _ in faults)
    down = asset["reliability"]
    require(down["fault_minutes"] == downtime, down)
    require(down["planned_fault_overlap_minutes"] == sum(
        overlap(max(a, start), min(b or end, end), c, d) for a, b, _ in faults for c, d in PLANNED
    ), down)
    recovered = [b - a for a, b, _ in faults if b is not None and start < b <= end]
    if recovered:
        require(isclose(down["mttr_minutes"], sum(recovered) / len(recovered)), down)
    new_faults = sum(start <= a < end for a, _, _ in faults)
    if new_faults:
        require(isclose(down["mtbf_minutes"], asset["states"]["minutes"]["running"] / new_faults), down)
    require(asset["maintenance"]["preventive_backlog"][0]["overdue_minutes"] == end - 500, asset)

    machining = {}
    peer_quantity = 0
    for event in events:
        if event["kind"] != "machining_operations_completed":
            continue
        for row in event["payload"]["completions"]:
            machining[row["work_order"]] = row["device"]
            if (row["work_center"] == CENTER and row["device"] != ASSET and start <= event["minute"] < end
                    and any(a <= event["minute"] < (b or end) for a, b, _ in faults)):
                peer_quantity += row["quantity"]
    actual_peer = sum(row["output"]["quantity_during_peer_fault"] for row in devices.values())
    require(actual_peer == peer_quantity, (actual_peer, peer_quantity))
    candidates = []
    for device, row in devices.items():
        rate = row["efficiency"]
        if rate["oee"] is None:
            continue
        inspected = [completion for event in events if event["kind"] == "inspection_operations_completed"
                     and start <= event["minute"] < end for completion in event["payload"]["completions"]
                     if machining.get(completion["work_order"]) == device]
        require(rate["inspected_quantity"] == sum(c["quantity"] for c in inspected) and
                rate["first_pass_quantity"] == sum(c["quantity"] for c in inspected if c["result"] == "pass"), row)
        require(isclose(rate["oee"], rate["availability"] * rate["performance"] * rate["quality"]), row)
        candidates.append(device)
    if end == END:
        require(peer_quantity > 0 and candidates and downtime > 0, (peer_quantity, candidates, downtime))
    return (overview, intervals), {"fault_minutes": downtime, "faults_recovered": len(recovered),
                      "peer_completed_quantity": peer_quantity, "equipment_with_oee": len(candidates),
                      "intervals": len(intervals)}


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("output", type=Path)
    args.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    options = args.parse_args()
    output = options.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    binary = options.binary.resolve()
    database, scope = prepare_run(binary, output, definition=definition(), shift_hours=SHIFT_HOURS)
    evidence = run_week(binary, database, scope)
    restored, original = evidence["run_id"], evidence["status"]["run_id"]
    with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
        events = read_events(call, original, 0, evidence["status"]["event_cursor"])
        shift, shift_checks = verify(call, original, 480, 960, events)
        week, week_checks = verify(call, original, 0, END, events)
        for before, intervals in [shift, week]:
            after, restored_intervals = read_dashboard(call, restored, before["from_minute"], before["to_minute"])
            require({**after, "run_id": original} == before, "dashboard changed after snapshot restoration")
            require(restored_intervals == intervals, "state intervals changed after snapshot restoration")
    with mcp(binary, "stdio", "--db", str(database), "--scenario-tools", "--control-tools", *scope) as (call, _):
        result = successful(call, "inspect_run", run_id=restored)
        require(result["replay_verified"], "restored equipment run did not replay")
    result = {"shift": shift_checks, "week": week_checks, "replay_verified": True}
    save_json(output / "equipment-dashboard-reconciliation.json", result)
    print(result, flush=True)


if __name__ == "__main__":
    main()
