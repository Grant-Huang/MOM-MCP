#!/usr/bin/env python3
"""Reconcile the W-A equipment dashboard against events and a restored run."""

import argparse
from math import isclose
from pathlib import Path

from check_weekly_maintenance import ASSET, CENTER, PLANNED, SHIFT_HOURS
from run_weekly_des import END, ROOT, mcp, prepare_run, read_events, require, run_week, save_json, scenario, successful


def definition(equipment_facts):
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
    if equipment_facts:
        value["model_parameters"] = {"alarm_enabled": False}
        value["equipment_facts"] = {"devices": {
            ASSET: {"component": {
                "id": "SPINDLE-01",
                "random_failure_delay": {"distribution": "truncated_normal", "mean_minutes": 250,
                                         "standard_deviation_minutes": 65, "min_minutes": 60},
                "repair_delay": {"distribution": "truncated_normal", "mean_minutes": 20,
                                 "standard_deviation_minutes": 5, "min_minutes": 5},
            }},
            "VMC-02": {},
            "VMC-03": {"changeovers": [{"from_minute": 500, "to_minute": 515,
                                       "from_part": "PART-A", "to_part": "PART-B"}]},
        }}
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
    transitions = {}
    for event in events:
        if event["kind"] == "equipment_state_changes":
            for change in event["payload"]["changes"]:
                transitions.setdefault(change["asset"], []).append((event["minute"], change["state"]))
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
        if device in transitions:
            changes = transitions[device]
            expected = []
            for index, (left, state) in enumerate(changes):
                right = changes[index + 1][0] if index + 1 < len(changes) else None
                if left < end and (right is None or right > start):
                    expected.append((left, right, "starved" if state == "waiting_material" else state))
            actual = [(row["start_minute"], row["end_minute"], row.get("state")) for row in spans]
            require(actual == expected, ("source state intervals differ", device, start, end))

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
    if new_faults and down["operating_minutes"] is not None:
        require(isclose(down["mtbf_minutes"], down["operating_minutes"] / new_faults), down)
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
                      "intervals": len(intervals), "devices_with_state_facts": len(transitions)}


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("output", type=Path)
    args.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    args.add_argument("--equipment-facts", action="store_true", help="Use component-driven DES states")
    options = args.parse_args()
    output = options.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    binary = options.binary.resolve()
    database, scope = prepare_run(binary, output, definition=definition(options.equipment_facts),
                                  shift_hours=SHIFT_HOURS)
    with mcp(binary, "stdio", "--db", str(database), "--scenario-tools", "--control-tools", *scope) as (control, _):
        evidence = run_week(binary, database, scope, event_call=control if options.equipment_facts else None)
        restored, original = evidence["run_id"], evidence["status"]["run_id"]
        events = read_events(control, original, 0, evidence["status"]["event_cursor"])
        result = successful(control, "inspect_run", run_id=restored)
        require(result["replay_verified"], "restored equipment run did not replay")
    with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
        shift, shift_checks = verify(call, original, 480, 960, events)
        week, week_checks = verify(call, original, 0, END, events)
        for before, intervals in [shift, week]:
            after, restored_intervals = read_dashboard(call, restored, before["from_minute"], before["to_minute"])
            require({**after, "run_id": original} == before, "dashboard changed after snapshot restoration")
            require(restored_intervals == intervals, "state intervals changed after snapshot restoration")
    if options.equipment_facts:
        require(week_checks["devices_with_state_facts"] == 3, week_checks)
    result = {"shift": shift_checks, "week": week_checks, "replay_verified": True}
    save_json(output / "equipment-dashboard-reconciliation.json", result)
    print(result, flush=True)


if __name__ == "__main__":
    main()
