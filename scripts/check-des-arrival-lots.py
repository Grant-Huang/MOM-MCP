#!/usr/bin/env python3
"""Verify mixed CNC arrival quantities through the real DES and bound read paths."""

import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from run_weekly_des import (
    configure_shifts, mcp, require, run_week, save_json, scenario, successful, verify_readback,
)

SIZES = (4, 7, 10)
MINUTES = 180
OPENING_STOCK = 180


def check(binary, output):
    database = output / "runs.sqlite"
    settings = output / "settings.sqlite"
    definition = scenario()
    definition["model_parameters"] = {}
    definition["capabilities"].remove("request_maintenance")
    definition["event_rules"] = [{
        "event": "work_order_arrival",
        "delay": {"distribution": "uniform", "min_minutes": 11.1, "max_minutes": 11.2},
    }]
    setup = definition["manufacturing"]
    setup.update(initial_stock=OPENING_STOCK, machining_duration_minutes=6, assembly_duration_minutes=3,
                 equipment_events=False,
                 arrival_lot_sizes=list(SIZES))
    setup["automatic_inspection"].update(duration_minutes=2, reject_every=None)
    path = output / "scenario.json"
    save_json(path, definition)
    subprocess.run([str(binary), "register-scenario", "--db", str(database), "--file", str(path)], check=True)
    configure_shifts(binary, settings, definition)
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings),
             "--production-start", "2030-01-01T14:00:00Z"]
    evidence = run_week(binary, database, scope, end=MINUTES, seed=43, progress=lambda _: None)
    verify_readback(binary, database, scope, evidence, end=MINUTES)
    with sqlite3.connect(database) as connection:
        payload, = connection.execute(
            "SELECT payload FROM scenario_run_snapshots WHERE id=?", (evidence["snapshot"],)
        ).fetchone()
    tables = json.loads(payload)["tables"]
    state = json.loads(tables["mes_runs"][0]["state"])
    issued = {r["work_order"]: r["quantity"] for r in state["ledger"] if r["kind"] == "operation_material_issue"}
    completions = {r["work_order"]: len(json.loads(r["serial_numbers"])) for r in tables["stock_work_order_output"]}
    require(set(completions.values()) == set(SIZES), "The run must finish all three order quantities")
    with mcp(binary, "stdio", "--db", str(database), "--world-protocol", "--world-analysis-reads",
             "--world-run", evidence["restored_run"], *scope) as (call, _):
        for ref, quantity in issued.items():
            expected = SIZES[(int(ref.split("-")[1]) - 1) % len(SIZES)]
            plan = successful(call, "world.query", operation="mes.work_order.read_plan",
                              arguments={"work_order": ref})["data"]
            require(plan["planned_quantity"] == quantity == expected, "Frozen plan and material issue differ")
            if ref in completions:
                require(completions[ref] == quantity, "Finished batch does not match the source quantity")
    consumed = -sum(entry["delta"] for entry in state["ledger"] if entry["kind"] == "consumption")
    require(state["stock"] == OPENING_STOCK - consumed
            and evidence["trend"][-1] == [MINUTES, sum(completions.values())], "Inventory or output did not reconcile")
    return {"minutes": MINUTES, "quantity_options": SIZES, "issued_orders": issued,
            "finished_orders": completions, "finished": sum(completions.values()), "remaining_raw": state["stock"]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/mom-mcp"))
    parser.add_argument("--output", type=Path, default=Path("target/des-arrival-lots"))
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.output.resolve()) as temporary:
        summary = check(args.binary.resolve(), Path(temporary))
    with tempfile.TemporaryDirectory(dir=args.output.resolve()) as temporary:
        replayed = check(args.binary.resolve(), Path(temporary))
    require(summary == replayed, "The same seed produced different quantities")
    save_json(args.output / "evidence.json", summary)
    print(json.dumps(summary, ensure_ascii=False))
