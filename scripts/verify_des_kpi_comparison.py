#!/usr/bin/env python3
"""Reconcile the DES KPI experiment and cross-check all ratios through read-only MCP."""

import argparse
from collections import Counter
from datetime import datetime, timedelta
import json
from math import isclose
from pathlib import Path

from run_weekly_des import ROOT, START, mcp, require, save_json

ORIGIN = datetime.fromisoformat(START)
SCENARIOS = ("normal", "shortage", "faults", "rework", "combined")


def timestamp(minute):
    return (ORIGIN + timedelta(minutes=minute)).isoformat(timespec="seconds")


def verify_machine(run, config):
    day_minutes, end = config["day_minutes"], config["minutes"]
    daily = [Counter() for _ in range(end // day_minutes)]
    prior = 0
    for entry in run["intervals"]:
        start, stop, state = entry["start"], entry["end"], entry["state"]
        require(prior == start < stop <= end, ("machine gap or overlap", entry))
        require(state in {"off_shift", "running", "idle", "fault", "material_wait"}, entry)
        for minute in range(start, stop):
            day, within = divmod(minute, day_minutes)
            planned = within >= 480
            fault = any(f["start"] <= minute < f["end"] for f in config["fault_calendar"])
            require((state == "off_shift") == (not planned), ("shift overlap", minute, state))
            require((state == "fault") == (planned and fault and run["name"] in ("faults", "combined")),
                    ("fault calendar mismatch", minute, state))
            if planned:
                daily[day]["planned"] += 1
                daily[day][state] += 1
        prior = stop
    require(prior == end, "incomplete machine coverage")
    for observed, expected in zip(daily, run["machine"], strict=True):
        require(all(observed[key] == value for key, value in expected.items()), (observed, expected))
    return sum(daily, Counter())


def verify_stock(run, config):
    on_hand = config["opening_stock"]
    moves = Counter()
    reserved = set()
    issued = set()
    receipts = []
    orders = {order["id"]: order for order in run["orders"]}
    prior = 0
    for entry in run["stock_moves"]:
        minute, kind, order, quantity = (entry[k] for k in ("minute", "kind", "order", "quantity"))
        require(prior <= minute < config["minutes"] and quantity > 0, entry)
        prior = minute
        if kind == "receipt":
            require(order is None, entry)
            on_hand += quantity
            receipts.append((minute, quantity))
        elif kind == "reserve":
            require(order in orders and order not in reserved | issued and quantity == config["qty"], entry)
            require(orders[order]["reserved_at"] == minute and orders[order]["arrival"] <= minute, entry)
            reserved.add(order)
        elif kind == "issue":
            require(order in reserved and orders[order]["start"] == minute and quantity == config["qty"], entry)
            reserved.remove(order)
            issued.add(order)
            on_hand -= quantity
        else:
            raise RuntimeError(f"unexpected inventory movement: {entry}")
        moves[kind] += quantity
        require(on_hand >= len(reserved) * config["qty"], ("over-reservation", entry))
    require(issued == {oid for oid, order in orders.items() if order["start"] is not None}, "missing issue")
    require(reserved | issued == {oid for oid, order in orders.items() if order["reserved_at"] is not None},
            "missing reservation")
    day_minutes = config["day_minutes"]
    require(receipts == [(day * day_minutes + 480, 70) for day in range(7)
            if not (run["name"] in ("shortage", "combined") and day in (1, 2, 3))], "receipt plan mismatch")
    require(on_hand == run["closing_book"] and len(reserved) * config["qty"] == run["closing_reserved"],
            "ordered ledger disagrees with stock balances")
    return moves


def verify_orders(run, config, machine):
    completed = 0
    first_results = 0
    passed = 0
    reworked = 0
    rework_minutes = 0
    due = []
    occupied = []
    running_intervals = [(interval["start"], interval["end"]) for interval in run["intervals"]
                         if interval["state"] == "running"]

    def running_between(start, stop):
        return sum(max(0, min(stop, end) - max(start, begin)) for begin, end in running_intervals)

    for order in run["orders"]:
        start, first, finish = (order[name] for name in ("start", "first_result_at", "finished_at"))
        require(order["due"] == order["arrival"] + 780, order)
        if start is not None:
            require(order["arrival"] <= start < config["minutes"], order)
            occupied.append((start, finish if finish is not None else config["minutes"]))
        if first is None:
            require(finish is None and order["first_pass"] is None and order["rework_minutes"] == 0, order)
        else:
            require(start < first <= config["minutes"], order)
            require(running_between(start, first) == 135, ("first-stage running time", order))
            first_results += 1
            expected_pass = not (run["name"] in ("rework", "combined") and order["id"] % 4 == 0)
            require(order["first_pass"] is expected_pass, order)
            passed += expected_pass
            reworked += not expected_pass
            if finish is not None:
                completed += 1
                require(first <= finish <= config["minutes"], order)
                require(order["rework_minutes"] == (0 if expected_pass else config["rework_minutes"]), order)
            if expected_pass:
                require(finish == first, ("passing order must complete at first result", order))
            else:
                actual = running_between(first, finish if finish is not None else config["minutes"])
                require(actual == order["rework_minutes"] and (finish is not None or actual < config["rework_minutes"]),
                        ("rework does not match running time", order))
            rework_minutes += order["rework_minutes"]
        if order["due"] <= config["minutes"]:
            due.append(order)
    occupied.sort()
    require(all(a[1] <= b[0] for a, b in zip(occupied, occupied[1:])), "machine has overlapping jobs")
    require(sum(running_between(start, stop) for start, stop in occupied) == machine["running"],
            "unassigned machine running time")
    productive_minutes = first_results * config["ideal_seconds_per_piece"] * config["qty"] // 60
    require(0 <= machine["running"] - productive_minutes - rework_minutes < 135,
            "first-pass and rework minutes do not reconcile to running time")
    return completed, first_results, passed, reworked, rework_minutes, due


def analysis_snapshot(run, config):
    machine = verify_machine(run, config)
    moves = verify_stock(run, config)
    completed, first, passed, reworked, rework_minutes, due = verify_orders(run, config, machine)
    quantity = config["qty"]
    through = timestamp(config["minutes"])
    window = {"from": timestamp(0), "until": through}
    flow = {
        str(order["id"]): {
            "work_order": f"WO-{order['id']}", "released_at": timestamp(order["arrival"]),
            "due_at": timestamp(order["due"]),
            "completed_at": None if order["finished_at"] is None else timestamp(order["finished_at"]),
            "finished_quantity": None if order["finished_at"] is None else quantity,
            "scrapped_quantity": None, "unit": "each", "segments": None,
        }
        for order in due
    }
    available = run["closing_book"] - run["closing_reserved"]
    snapshot = {
        "source": "Comparison cell production records", "site": "SITE-A", "observed_at": through,
        "material": {}, "lots": {}, "flow": flow,
        "equipment": {"CELL": {
            **window, "resource": "VMC-01", "scope": "equipment",
            "planned_seconds": machine["planned"] * 60, "running_seconds": machine["running"] * 60,
            "ideal_seconds_per_piece": config["ideal_seconds_per_piece"],
            "total_pieces": first * quantity, "good_pieces": passed * quantity,
        }},
        "inventory": {"RAW": {
            **window, "item": "WA-RAW", "location": "RAW-01", "unit": "each",
            "opening_on_hand": config["opening_stock"], "closing_on_hand": run["closing_book"],
            "closing_issuable": available, "layers": None,
            "movements": {"receipts": moves["receipt"], "production_issues": moves["issue"],
                          "transfers_in": 0, "transfers_out": 0, "other_net": 0},
        }},
    }
    summary = {
        "name": run["name"], "orders": len(run["orders"]), "completed": completed,
        "due": len(due), "onTime": sum(o["finished_at"] is not None and o["finished_at"] <= o["due"] for o in due),
        "openDue": sum(o["finished_at"] is None for o in due),
        "planned": machine["planned"], "running": machine["running"], "fault": machine["fault"],
        "materialWait": machine["material_wait"], "idle": machine["idle"],
        "firstPieces": first * quantity, "goodFirstPieces": passed * quantity,
        "reworkedOrders": reworked, "reworkMinutes": rework_minutes, "receipts": moves["receipt"],
        "issues": moves["issue"], "book": run["closing_book"], "reserved": run["closing_reserved"],
        "available": available,
    }
    return snapshot, summary


def verify_mcp(binary, file, summary, config):
    with mcp(binary, str(file.resolve())) as (call, exchange):
        names = {tool["name"] for tool in exchange("tools/list", {})["tools"]}
        require({"read_equipment_efficiency", "read_inventory_window", "read_work_order_flow"} <= names
                and "advance_to" not in names, names)
        result = call("read_equipment_efficiency", reference="CELL")["evidence"]["ratios"]
        a = summary["running"] / summary["planned"]
        p = config["ideal_seconds_per_piece"] * summary["firstPieces"] / (summary["running"] * 60)
        q = summary["goodFirstPieces"] / summary["firstPieces"]
        for key, expected in (("availability", a), ("performance", p), ("quality", q), ("oee", a * p * q)):
            require(isclose(result[key], expected), (key, result, expected))
        stock = call("read_inventory_window", reference="RAW")["evidence"]
        days = summary["available"] * (config["minutes"] / 1440) / summary["issues"]
        require(stock["closing_variance"] == "0" and isclose(stock["historical_coverage_days"], days), stock)
        outcomes = [call("read_work_order_flow", reference=ref)["evidence"]["on_time"]
                    for ref in json.loads(file.read_text())["flow"]]
        require(outcomes.count(True) == summary["onTime"] and outcomes.count(None) == summary["openDue"], outcomes)
        require(call("read_work_order_flow", reference="OTHER-SITE")["code"] == "NOT_VISIBLE", "scope leakage")
        error = exchange("tools/call", {"name": "advance_to", "arguments": {}}, accept_error=True)
        require(error.get("code") == -32602, "unexpected write tool")
    summary.update(oee=result["oee"], availability=a, performance=p, quality=q,
                   onTimeRate=outcomes.count(True) / len(outcomes), coverageDays=stock["historical_coverage_days"])


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("raw", type=Path)
    cli.add_argument("--analysis", type=Path, default=ROOT / "target/debug/examples/analysis_snapshot")
    cli.add_argument("--workbench-data", type=Path)
    args = cli.parse_args()
    config = json.loads(args.raw.read_text())
    runs = config["runs"]
    require(config["minutes"] == 10080 and config["day_minutes"] == 1440, "seven days required")
    require(tuple(run["name"] for run in runs) == SCENARIOS, "missing experiment groups")
    common = lambda run: [(order["id"], order["arrival"], order["due"]) for order in run["orders"]]
    require(all(common(run) == common(runs[0]) for run in runs), "demand or commitments differ")
    summaries = []
    for run in runs:
        snapshot, summary = analysis_snapshot(run, config)
        file = args.raw.parent / f"{run['name']}-analysis.json"
        save_json(file, snapshot)
        verify_mcp(args.analysis.resolve(), file, summary, config)
        summaries.append(summary)
    normal, shortage, faults, rework, combined = summaries
    require(normal["fault"] == normal["materialWait"] == normal["reworkMinutes"] == 0, normal)
    require(shortage["materialWait"] > 0 and shortage["fault"] == shortage["reworkMinutes"] == 0, shortage)
    require(faults["fault"] == combined["fault"] > 0 and faults["materialWait"] == faults["reworkMinutes"] == 0, faults)
    require(rework["reworkMinutes"] > 0 and rework["fault"] == rework["materialWait"] == 0, rework)
    require(combined["materialWait"] > 0 and combined["reworkMinutes"] > 0, combined)
    export = {"minutes": config["minutes"], "from": timestamp(0), "until": timestamp(config["minutes"]),
              "idealMinutesPerBatch": 135, "quantityPerBatch": config["qty"], "groups": summaries}
    save_json(args.raw.parent / "comparison.json", export)
    if args.workbench_data:
        with args.workbench_data.open("x", encoding="utf-8") as script:
            script.write("// Generated by scripts/verify_des_kpi_comparison.py after MCP readback.\n")
            script.write("const kpiEvidence = " + json.dumps(export, ensure_ascii=False, indent=2) + ";\n")
    for item in summaries:
        print(f"{item['name']:9} OEE {item['oee']:.2%} / OTD {item['onTimeRate']:.2%} / "
              f"coverage {item['coverageDays']:.2f} d ({item['onTime']}/{item['due']} orders)")


if __name__ == "__main__":
    main()
