#!/usr/bin/env python3
"""Reconcile the W-A planning dashboard at one shift and seven days."""
import argparse
import json
from pathlib import Path
import sqlite3

from run_weekly_des import ROOT, END, mcp, prepare_run, require, run_week, save_json, scenario, successful


DUE = {"ARRIVAL-1": 480, "ARRIVAL-2": 640, "ARRIVAL-3": 630, "WO-1": 450}


def verify(binary, database, scope, evidence, cutoff):
    results = []
    for run in (evidence["status"]["run_id"], evidence["restored_run"]):
        with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as ledger:
            row = ledger.execute("SELECT state FROM mes_runs WHERE run=?", (run,)).fetchone()
            state = json.loads(row[0])
        eligible = {order: due for order, due in DUE.items()
                    if order in state["orders"] and due <= cutoff}
        qualified = {entry["work_order"]: entry["minute"] for entry in state["ledger"]
                     if entry["kind"] == "finished_output_receipt"}
        expected = sum(order in qualified and qualified[order] <= due for order, due in eligible.items())
        with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
            overview = successful(call, "read_planning_overview", run_id=run, from_minute=0)
            cohort = successful(call, "read_planning_orders", run_id=run, view="due")
            overdue = successful(call, "read_planning_orders", run_id=run, view="overdue")
        require(overview["delivery"]["due_orders"] == len(eligible) > 0, overview)
        require(overview["delivery"]["on_time_orders"] == expected, overview)
        require({order["work_order"] for order in cohort["items"]} == eligible.keys(), cohort)
        require("WO-1" in {order["work_order"] for order in overdue["items"]}, overdue)
        require(sum(bucket["qualified_completions"] for bucket in overview["buckets"]) == len(qualified), overview)
        result = {field: overview[field] for field in ("delivery", "backlog", "buckets")}
        results.append(result)
    require(results[0] == results[1], "Planning evidence changed after snapshot restore")
    return results[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    binary = args.binary.resolve()
    definition = scenario()
    definition["analysis_plan"] = {"due": {order: [{"effective_minute": 0, "due_minute": due}]
                                           for order, due in DUE.items()}}
    evidence = {}
    for name, cutoff in (("shift", 480), ("week", END)):
        folder = output / name
        folder.mkdir()
        database, scope = prepare_run(binary, folder, definition=definition)
        run = run_week(binary, database, scope, end=cutoff)
        evidence[name] = verify(binary, database, scope, run, cutoff)
        print(f"{name} ({cutoff} minutes): {evidence[name]['delivery']}", flush=True)
    save_json(output / "planning.json", evidence)


if __name__ == "__main__":
    main()
