#!/usr/bin/env python3
"""Reconcile seven days of warehouse projections against the W-A business ledger."""

import argparse
from decimal import Decimal
import json
from pathlib import Path
import sqlite3

from run_weekly_des import END, ROOT, mcp, prepare_run, require, run_week, save_json, scenario, successful


def reconcile(call, connection, run):
    first_shift = successful(call, "read_inventory_window", run_id=run, from_minute=0, to_minute=480)
    full_week = successful(call, "read_warehouse_overview", run_id=run, from_minute=0)
    positions = {row["position"]["item_id"]: row for row in full_week["items"]}
    raw = positions["WA-RAW"]
    finished = positions["WA-PART"]
    require(raw["position"]["location"] == "RAW-01", raw)
    require(finished["position"]["location"] == "RAW-02", finished)
    stored = connection.execute("SELECT state FROM mes_runs WHERE run=?", (run,)).fetchone()
    state = json.loads(stored[0])
    receipts = sum(entry["delta"] for entry in state["ledger"]
                   if entry["kind"] == "receipt" and entry["batch"] == "LOT-1")
    issues = -sum(entry["delta"] for entry in state["ledger"]
                  if entry["kind"] == "consumption" and entry["batch"] == "LOT-1")
    require(receipts == 10 and issues > 0, (receipts, issues))
    require(raw["window"]["opening"] == "2550", raw)
    require(Decimal(raw["window"]["received"]) == receipts, raw)
    require(Decimal(raw["window"]["issued"]) == issues, raw)
    require(Decimal(raw["on_hand"]) == state["stock"], raw)
    require(Decimal(raw["age"]["unknown"]) == state["stock"], raw)
    require(raw["coverage_days"] == float(Decimal(raw["available"]) * 7 / issues), raw)
    for position in positions.values():
        require(position["window"]["book_variance"] == "0", position)
    require(Decimal(finished["on_hand"]) > 0 and all(
        batch["arrival_minute"] is not None for batch in finished["batches"]), finished)
    require(all(row["window"]["book_variance"] is None for row in first_shift["items"]), first_shift)
    return first_shift["items"], full_week["items"], full_week["blocked_orders"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New output directory")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    binary = args.binary.resolve()
    definition = scenario()
    definition["warehouse_plan"] = {"legacy_raw": {
        "item_id": "WA-RAW", "revision": 1, "location": "RAW-01", "unit": "each",
    }}
    database, scope = prepare_run(binary, output, definition=definition)
    evidence = run_week(binary, database, scope)
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
            first_shift, full_week, blocked = reconcile(call, connection, evidence["status"]["run_id"])
            require(reconcile(call, connection, evidence["restored_run"]) ==
                    (first_shift, full_week, blocked), "Warehouse results changed on snapshot restore")
    save_json(output / "warehouse.json", {
        "committed_minute": END, "snapshot": evidence["snapshot"], "first_shift": first_shift,
        "week": full_week, "blocked_orders": blocked,
    })
    print(f"仓库收发存已对账\uFF1A480 / {END} 分钟，{len(full_week)} 个物料库位，快照恢复一致")


if __name__ == "__main__":
    main()
