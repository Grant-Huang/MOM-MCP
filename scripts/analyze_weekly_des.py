#!/usr/bin/env python3
"""Derive and verify the five analysis views from a completed W-A weekly run."""

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timedelta
import json
from pathlib import Path
from statistics import mean, median

from run_weekly_des import DAY, END, ROOT, SCENARIO, START, mcp, require, save_json, successful

ORIGIN = datetime.fromisoformat(START)
MATERIAL = "LOT-1"
ASSET = "VMC-01"
RAW_LOCATION = "RAW-01"
QTY = 10
QUANTITY_SCALE = 1000  # Repository inventory stored as thousandths of the unit.


def stamp(minute):
    return (ORIGIN + timedelta(minutes=minute)).isoformat(timespec="seconds")


def openings(evidence):
    return [record["raw_stock"] for record in evidence["daily"]]


def group_orders(snapshot, ledger, events):
    arrival_events = [event for event in events if event["kind"] == "work_order_arrival"]
    # The scenario assigns order IDs from the full event cursor, including intervening faults and completions.
    arrivals = {f"ARRIVAL-{event['cursor']}": event["minute"] for event in arrival_events}
    created = {row["id"] for row in snapshot["tables"]["scenario_created_orders"]}
    require(set(arrivals) == created, "arrival events do not match created order IDs")

    orders = defaultdict(dict)
    rework = (
        snapshot.get("definition", {})
        .get("manufacturing", {})
        .get("automatic_inspection", {})
        .get("quality_facts")
    )
    for entry in ledger:
        order = entry.get("work_order")
        if order not in arrivals:
            continue
        kind = entry["kind"]
        key = (entry.get("operation") or "machining") + "_start"
        if kind == "operation_start" or (kind == "operation_dispatch" and entry["operation"] == "inspection"):
            orders[order][key] = entry["minute"]
        elif kind == "operation_complete":
            orders[order][entry["operation"] + "_end"] = entry["minute"]
        elif kind in ("work_order_release", "work_order_complete", "inspection", "finished_output_receipt"):
            # Rework records a second inspection. Keep the latest result for output reconciliation.
            if kind == "inspection" and kind in orders[order] and isinstance(rework, dict):
                orders[order][kind] = entry
                continue
            require(kind not in orders[order], ("duplicate terminal event", order, kind))
            orders[order][kind] = entry

    for order, minute in arrivals.items():
        orders[order]["arrival"] = minute
    return orders


def stock_history(snapshot, state, events, evidence):
    event_minutes = {event["cursor"]: event["minute"] for event in events}
    movements = [
        (event_minutes[entry["event_cursor"]], entry["delta"])
        for entry in state["ledger"]
        if entry["kind"] in ("receipt", "consumption") and entry["batch"] == MATERIAL
    ]
    opening = snapshot["definition"]["manufacturing"]["initial_stock"]
    closing = state["stock"]
    received = sum(delta for _, delta in movements if delta > 0)
    consumed = -sum(delta for _, delta in movements if delta < 0)
    require(opening + received - consumed == closing, "raw stock does not reconcile")
    require([(minute, delta) for minute, delta in movements if delta > 0] == [(9520, QTY)],
            "expected one posted replenishment of 10 at minute 9520")
    require([opening + sum(delta for minute, delta in movements if minute <= day)
             for day in range(DAY, END + 1, DAY)] == openings(evidence),
            "event movements disagree with sampled day-end book stock")
    return opening, closing, received, consumed, sorted(movements)


def fault_history(events):
    failures = []
    for event in events:
        if event["payload"] is None or event["payload"].get("asset") != ASSET:
            continue
        minute = event["minute"]
        if event["kind"] == "cnc_equipment_stopped":
            require(not failures or failures[-1]["end"] is not None, "overlapping single-asset stops")
            failures.append({"ref": f"FAULT-{event['cursor']}", "start": minute, "end": None})
        elif event["kind"] == "cnc_repair_completed":
            require(failures and failures[-1]["end"] is None, "repair without an open failure")
            require(minute - failures[-1]["start"] >= 5, "repair violated positive delay bound")
            failures[-1]["end"] = minute

    closed = [fault for fault in failures if fault["end"] is not None]
    intervals = [right["start"] - left["end"] for left, right in zip(failures, failures[1:])]
    require(len(closed) >= 10 and len(set(intervals)) > 1 and min(intervals) >= 60,
            "fault interval test did not exercise the configured timing")
    return failures, intervals


def breakdown(snapshot, evidence):
    events = snapshot["des"]["timeline"]["events"]
    state = json.loads(snapshot["tables"]["mes_runs"][0]["state"])
    require(snapshot["watermarks"]["committed_minute"] == END, "weekly window is incomplete")
    require(snapshot["definition"]["scenario_id"] == SCENARIO and
            snapshot["settings"]["start_seconds"] == int(ORIGIN.timestamp()), "unexpected weekly run scope")
    require([event["cursor"] for event in events] == list(range(1, len(events) + 1)),
            "DES event history is not contiguous")
    orders = group_orders(snapshot, state["ledger"], events)
    arrivals = [event["minute"] for event in events if event["kind"] == "work_order_arrival"]
    arrival_intervals = [after - before for before, after in zip([0] + arrivals, arrivals)]
    require(len(set(arrival_intervals)) > 1 and min(arrival_intervals) >= 16,
            "arrival timing did not exercise the configured distribution")
    opening, closing, received, consumed, moves = stock_history(snapshot, state, events, evidence)
    faults, intervals = fault_history(events)
    movement_by_minute = Counter()
    for minute, delta in moves:
        movement_by_minute[minute] += delta
    book = opening
    stock_zero_at = None
    for minute, delta in sorted(movement_by_minute.items()):
        book += delta
        if book == 0 and stock_zero_at is None:
            stock_zero_at = minute
    require(stock_zero_at is not None, "the configured raw stock exhaustion did not occur")

    # Inspection cohort uses entry into the inspection station, not only finished units.
    outcomes = Counter()
    for order in orders.values():
        if "inspection_start" not in order:
            continue
        result = order.get("inspection", {}).get("result")
        outcomes[result or "unknown"] += QTY
    require(outcomes["pass"] > 0 and outcomes["fail"] > 0, "quality anomaly not exercised")

    output_rows = snapshot["tables"]["stock_work_order_output"]
    posted = {row["work_order"]: row for row in output_rows}
    require(len(posted) == len(output_rows), "multiple output receipts for the same work order")
    receipts = {row["receipt"]: row for row in snapshot["tables"]["stock_receipts"]}
    require(set(posted) == {ref for ref, order in orders.items() if "finished_output_receipt" in order},
            "finished-output receipts disagree with the manufacturing ledger")
    require(len({row["receipt"] for row in posted.values()}) == len(posted), "duplicate output receipt")
    all_serials = set()
    for ref, row in posted.items():
        require(orders[ref]["inspection"]["result"] == "pass", ("failed inspection entered stock", ref))
        ledger_output = orders[ref]["finished_output_receipt"]
        receipt = receipts[row["receipt"]]
        require(ledger_output["receipt_id"] == row["receipt"] and receipt["lot"] == ledger_output["lot_id"],
                ("missing output receipt or batch link", ref))
        serials = set(json.loads(row["serial_numbers"]))
        require(receipt["quantity"] == len(serials) * QUANTITY_SCALE and
                ledger_output["quantity"] == len(serials) == QTY, ("receipt quantity/serial mismatch", ref))
        require(all_serials.isdisjoint(serials), ("serial was posted by another order", ref))
        all_serials.update(serials)
    require(evidence["trend"][-1] == [END, len(posted) * QTY] and
            len(posted) * QTY == outcomes["pass"], "passed units, inventory receipts and trend disagree")

    # The source does not expose a reliable running-minute series or due dates.
    # Use elapsed lookup values and leave operating MTBF/OEE and delivery claims unfilled.
    waits = [row["machining_start"] - row["arrival"] for row in orders.values()
             if "machining_start" in row]
    cycles = [row["work_order_complete"]["minute"] - row["arrival"] for row in orders.values()
              if "work_order_complete" in row]
    require(waits and min(waits) >= 0 and max(waits) > 0 and cycles, "missing weekly flow evidence")

    days = []
    for day, row in enumerate(evidence["daily"], 1):
        low, high = (day - 1) * DAY, row["minute"]
        includes = lambda minute: low < minute <= high
        touched = [order for order in orders.values() if "machining_start" in order and
                   includes(order["machining_start"])]
        inspected = [order["inspection"]["result"] for order in orders.values() if "inspection" in order
                     and includes(order["inspection"]["minute"])]
        end_good = evidence["trend"][high - 1][1]
        prior_good = evidence["trend"][low - 1][1] if low else 0
        days.append({
            "day": day, "date": stamp(low)[:10], "arrivals": sum(includes(o["arrival"]) for o in orders.values()),
            "good": end_good - prior_good,
            "prestart": round(median(o["machining_start"] - o["arrival"] for o in touched), 1) if touched else None,
            "faults": sum(includes(f["start"]) for f in faults),
            "stopMinutes": sum(max(0, min(high, f["end"] or END) - max(low, f["start"])) for f in faults),
            "rawClosing": row["raw_stock"], "rawReceipts": sum(d for m, d in moves if includes(m) and d > 0),
            "rawConsumed": -sum(d for m, d in moves if includes(m) and d < 0),
            "passed": inspected.count("pass") * QTY, "failed": inspected.count("fail") * QTY,
        })
    require(sum(day["good"] for day in days) == len(posted) * QTY, "daily output does not sum")
    require(sum(day["failed"] for day in days) == outcomes["fail"], "daily quality does not sum")
    return orders, outcomes, faults, intervals, days, {
        "orders": len(orders), "started": len(waits),
        "closed": len(cycles), "good": len(posted) * QTY, "events": len(events),
        "medianPrestart": round(median(waits), 1), "medianFlow": round(median(cycles), 1),
        "faults": len(faults), "restored": sum(f["end"] is not None for f in faults),
        "stockOpening": opening, "stockClosing": closing, "stockReceived": received, "stockConsumed": consumed,
        "stockZeroAt": stock_zero_at, "replenishedAt": next(minute for minute, delta in moves if delta > 0),
        "passed": outcomes["pass"], "failed": outcomes["fail"], "awaitingResult": outcomes["unknown"],
        "awaitingDispatch": sum("assembly_end" in order and "inspection_start" not in order
                                for order in orders.values()),
        "unstarted": len(orders) - len(waits),
    }



def verify_factory_readback(binary, folder, evidence, orders, totals):
    database = (folder / "runs.sqlite").resolve()
    settings = (folder / "settings.sqlite").resolve()
    run = evidence["restored_run"]
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings),
             "--production-start", START]
    with mcp(binary, "stdio", "--db", str(database), "--world-read-only",
             "--world-read-run", run, *scope) as (call, _):
        statuses = {}
        for ref, order in orders.items():
            expected = ("QUALITY_HOLD" if order.get("inspection", {}).get("result") == "fail"
                        else None)
            if expected is None and "machining_start" in order:
                continue
            row = successful(call, "call_tool", run_id=run, name="mes_status",
                             arguments={"work_order": ref})
            if expected:
                require(row["blocking"] == expected, (ref, row))
            statuses[ref] = row["blocking"]
        require(list(statuses.values()).count("QUALITY_HOLD") * QTY == totals["failed"],
                "quality holds do not match the inspection cohort")
        shortages = list(statuses.values()).count("MATERIAL_SHORTAGE")
        require(shortages > 0, "expected end-of-window material shortages were not observed")
        totals["shortages"] = shortages
    with mcp(binary, "stdio", "--db", str(database), "--scenario-tools", "--control-tools",
             *scope) as (call, _):
        replay = successful(call, "inspect_run", run_id=evidence["status"]["run_id"])
        require(replay["replay_verified"] is True, "weekly DES replay did not match the committed run")
    return statuses

def analysis_input(orders, outcomes, faults, totals):
    # A clean first-operation interval lets the analysis tool distinguish known processing
    # from unclassified time without labelling off-shift time or faults as processing.
    sample = next((ref, order) for ref, order in orders.items()
                  if "work_order_complete" in order and "machining_end" in order and
                  order["machining_end"] - order["machining_start"] == 135)
    ref, order = sample
    quantity = outcomes["pass"] + outcomes["fail"] + outcomes["unknown"]
    quality = {
        **dict.fromkeys(["passed_after_rework", "scrapped_after_rework", "scrapped_without_rework",
                         "in_rework", "passed_with_first_result_unknown", "scrapped_with_first_result_unknown"], 0),
        "entered": quantity, "passed_first": outcomes["pass"],
        "failed_awaiting_disposition": outcomes["fail"], "both_results_unknown": outcomes["unknown"],
    }
    from_time, until = stamp(0), stamp(END)
    return {
        "source": "W-A production records", "site": "SITE-A", "observed_at": until,
        "material": {}, "lots": {}, "equipment": {},
        "flow": {ref: {
            "work_order": ref, "released_at": stamp(order["work_order_release"]["minute"]), "due_at": None,
            "completed_at": stamp(order["work_order_complete"]["minute"]), "finished_quantity": QTY,
            "scrapped_quantity": None, "unit": "each", "segments": [
                {"from": stamp(order["machining_start"]), "until": stamp(order["machining_end"]),
                 "work_center": "WA-VMC", "activity": "processing"},
            ],
        }},
        "maintenance": {"WA-VMC-01-WEEK": {
            "equipment": ASSET, "from": from_time, "until": until, "operating_seconds": None,
            "failures": [{"failure_ref": f["ref"], "reason": "VIBRATION_LIMIT",
                          "stopped_at": stamp(f["start"]), "restored_at": stamp(f["end"]) if f["end"] else None}
                         for f in faults if f["start"] < END],
        }},
        "inventory": {"WA-RAW-WEEK": {
            "item": MATERIAL, "location": RAW_LOCATION, "unit": "each", "from": from_time, "until": until,
            "opening_on_hand": totals["stockOpening"], "closing_on_hand": totals["stockClosing"],
            "closing_issuable": None, "layers": None, "movements": {
                "receipts": totals["stockReceived"], "production_issues": totals["stockConsumed"],
                "transfers_in": 0, "transfers_out": 0, "other_net": 0,
            },
        }},
        "quality": {"WA-INSPECTION-WEEK": {
            "item": "WA-PART", "operation": "inspection", "work_center": "WA-QA",
            "entered_from": from_time, "entered_until": until, "outcomes_as_of": until, "outcomes": quality,
        }},
        "demand": {"WA-FINISHED-WEEK": {
            "item": "WA-PART", "fulfillment_scope": "SITE-A", "unit": "each",
            "from": from_time, "until": until, "firm_due_quantity": None,
            "opening_eligible_quantity": None, "other_eligible_receipts": None,
            "released_good_production": totals["good"],
        }},
    }


def verify_analysis(binary, snapshot_path, snapshot, summary, days, faults, intervals):
    calls = {
        "flow": ("read_work_order_flow", next(iter(snapshot["flow"]))),
        "maintenance": ("read_equipment_maintenance", "WA-VMC-01-WEEK"),
        "inventory": ("read_inventory_window", "WA-RAW-WEEK"),
        "quality": ("read_quality_cohort", "WA-INSPECTION-WEEK"),
        "demand": ("read_demand_supply_balance", "WA-FINISHED-WEEK"),
    }
    with mcp(binary, str(snapshot_path)) as (call, exchange):
        available = {tool["name"] for tool in exchange("tools/list", {})["tools"]}
        require({tool for tool, _ in calls.values()} <= available and "advance_to" not in available, available)
        readings = {key: call(tool, reference=reference)["evidence"] for key, (tool, reference) in calls.items()}
        require(call("read_quality_cohort", reference="OTHER-SITE")["code"] == "NOT_VISIBLE",
                "out-of-snapshot record was exposed")
        response = exchange("tools/call", {"name": "advance_to", "arguments": {"reference": "W-A"}},
                            accept_error=True)
        require(response.get("code") == -32602, "analysis endpoint accepted a write")

    flow = readings["flow"]
    require(flow["elapsed_seconds"] >= 135 * 60 and flow["on_time"] is None, flow)
    known = flow["time_breakdown"]["by_activity_seconds"]["processing"]
    require(known == 135 * 60 and flow["time_breakdown"]["unclassified_seconds"] + known ==
            flow["elapsed_seconds"], flow)
    require(readings["inventory"]["closing_variance"] == "0", readings["inventory"])
    require(readings["inventory"]["historical_coverage_days"] is None, "unobserved issuable stock was inferred")
    metric = readings["maintenance"]["metrics"]
    require(metric["observed_failure_downtime_seconds"] == sum(d["stopMinutes"] for d in days) * 60, metric)
    durations = [f["end"] - f["start"] for f in faults if f["end"] is not None]
    require(abs(metric["mean_time_to_restore_seconds"] - mean(durations) * 60) < 1e-9, metric)
    require(metric["observed_operating_seconds_per_failure"] is None, metric)
    quality = readings["quality"]["metrics"]
    require(quality["first_pass_yield_observed"] == summary["passed"] / (summary["passed"] + summary["failed"]),
            quality)
    require(readings["demand"]["quantity_balance"] is None, "invented demand commitments")
    summary.update(
        stopMinutes=round(metric["observed_failure_downtime_seconds"] / 60, 1),
        mttr=round(metric["mean_time_to_restore_seconds"] / 60, 1),
        meanBetween=round(mean(intervals), 1),
        minBetween=min(intervals), maxBetween=max(intervals),
        firstPass=round(quality["first_pass_yield_observed"] * 100, 2),
        firstCoverage=round(quality["first_result_coverage"] * 100, 2),
        flowSample={"order": flow["work_order"]["work_order"], "elapsed": flow["elapsed_seconds"] / 60,
                    "processed": known / 60, "unclassified": flow["time_breakdown"]["unclassified_seconds"] / 60},
    )
    return readings


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("run", type=Path)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    cli.add_argument("--analysis", type=Path, default=ROOT / "target/debug/examples/analysis_snapshot")
    cli.add_argument("--workbench-data", type=Path, help="Write a new static workbench data module")
    args = cli.parse_args()
    folder = args.run
    evidence = json.loads((folder / "run-evidence.json").read_text())
    snapshot = json.loads((folder / "snapshot.json").read_text())
    orders, cohort, faults, intervals, days, totals = breakdown(snapshot, evidence)
    readback = verify_factory_readback(args.binary.resolve(), folder, evidence, orders, totals)
    save_json(folder / "factory-readback.json", readback)
    snapshot_input = analysis_input(orders, cohort, faults, totals)
    save_json(folder / "analysis-input.json", snapshot_input)
    readings = verify_analysis(args.analysis.resolve(), (folder / "analysis-input.json").resolve(),
                               snapshot_input, totals, days, faults, intervals)
    save_json(folder / "analysis-readback.json", readings)
    summary = {"from": stamp(0), "until": stamp(END), "minutes": END,
               "shiftTimezone": snapshot["settings"]["calendar"]["timezone"], "days": days, "totals": totals,
               "faults": faults, "analysisReads": len(readings)}
    save_json(folder / "weekly-evidence.json", summary)
    if args.workbench_data:
        with args.workbench_data.open("x", encoding="utf-8") as module:
            module.write("// Generated by scripts/analyze_weekly_des.py from a verified W-A run.\n")
            module.write("const weeklyEvidence = " + json.dumps(summary, ensure_ascii=False, indent=2) + ";\n")
    print(json.dumps(totals, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
