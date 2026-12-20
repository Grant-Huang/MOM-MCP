#!/usr/bin/env python3
"""Execute an isolated workbench preheat and publish reconciled business evidence."""

import argparse
from datetime import timedelta
import fcntl
import json
import os
from pathlib import Path
import sqlite3
from statistics import median
import threading
import sys

from analyze_weekly_des import ORIGIN, QTY, QUANTITY_SCALE, group_orders
from preheat_evidence import first_pass, metric
from run_weekly_des import (
    DAY,
    END,
    mcp,
    prepare_run,
    publish,
    require,
    run_week,
    successful,
    verify_readback,
)

# Align with simulation::HOST_COMMAND_LIMIT (20_160), minus open/setup headroom.
# Longer Mock horizons need coarse-grain or multi-segment runs (#261 / #392).
MOCK_PREHEAT_MAX = 20_160 - 240
EXTERNAL_PREHEAT_MAX = 7 * DAY


def equipment_stops(events):
    faults = []
    active = {}
    for row in events:
        if row["kind"] == "cnc_equipment_stopped":
            asset = row["payload"]["asset"]
            require(asset not in active, "overlapping stops on one device")
            active[asset] = {"ref": f"FAULT-{row['cursor']}", "asset": asset,
                             "minute": row["minute"], "end": None}
            faults.append(active[asset])
        elif row["kind"] == "cnc_repair_completed":
            asset = row["payload"]["asset"]
            require(asset in active, "repair without corresponding stop")
            active.pop(asset)["end"] = row["minute"]
    return faults


def reconcile(binary, folder, database, scope, evidence, end, frozen=None):
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        snapshot, = connection.execute(
            "SELECT payload FROM scenario_run_snapshots WHERE id=?", (evidence["snapshot"],)
        ).fetchone()
    snapshot = json.loads(snapshot)
    watermarks = snapshot["watermarks"]
    require(watermarks["committed_minute"] == end, "snapshot clock mismatch")
    events = snapshot["des"]["timeline"]["events"]
    require([row["cursor"] for row in events] == list(range(1, watermarks["event_cursor"] + 1)),
            "snapshot has an incomplete event history")
    tables = snapshot["tables"]
    opening = snapshot["definition"]["manufacturing"]["initial_stock"]
    # A valid short run may end before any business transaction allocates a state row.
    mes_rows = tables["mes_runs"]
    state = json.loads(mes_rows[0]["state"]) if mes_rows else {"ledger": [], "stock": opening}
    orders = group_orders(snapshot, state["ledger"], events)

    movements = [row["delta"] for row in state["ledger"]
                 if row["kind"] in ("receipt", "consumption") and row["batch"] == "LOT-1"]
    received = sum(delta for delta in movements if delta > 0)
    consumed = -sum(delta for delta in movements if delta < 0)
    closing = state["stock"]
    require(opening + received - consumed == closing == evidence["daily"][-1]["raw_stock"],
            "raw stock does not reconcile")

    posted = {row["work_order"]: row for row in tables["stock_work_order_output"]}
    receipts = {row["receipt"]: row for row in tables["stock_receipts"]}
    require(len(posted) == len(tables["stock_work_order_output"])
            and set(posted) == {ref for ref, order in orders.items() if "finished_output_receipt" in order},
            "output order receipts disagree")
    serials = set()
    for ref, row in posted.items():
        output = orders[ref]["finished_output_receipt"]
        units = set(json.loads(row["serial_numbers"]))
        require(orders[ref]["inspection"]["result"] == "pass" and row["receipt"] == output["receipt_id"]
                and receipts[row["receipt"]]["lot"] == output["lot_id"]
                and receipts[row["receipt"]]["quantity"] == QTY * QUANTITY_SCALE
                and output["quantity"] == len(units) == QTY and serials.isdisjoint(units),
                "output does not reconcile to quality, batch and serial records")
        serials.update(units)
    passed = sum(o.get("inspection", {}).get("result") == "pass" for o in orders.values()) * QTY
    require(evidence["trend"][-1] == [end, len(serials)] and passed == len(serials),
            "read-only trend does not reconcile to quality and output")

    details = []
    waits = []
    with mcp(binary, "stdio", "--db", str(database), "--world-read-only",
             "--world-read-run", evidence["restored_run"], *scope) as (call, _):
        for ref, order in sorted(orders.items(), key=lambda item: item[1]["arrival"]):
            start = order.get("machining_start")
            inspection = order.get("inspection")
            if start is not None:
                waits.append({"ref": ref, "arrival": order["arrival"],
                              "minute": start, "minutes": start - order["arrival"]})
            if start is not None and (not inspection or inspection["result"] != "fail"):
                continue
            row = successful(call, "call_tool", run_id=evidence["restored_run"],
                             name="mes_status", arguments={"work_order": ref})
            blocking = row["blocking"]
            if inspection:
                rework = (
                    snapshot.get("definition", {})
                    .get("manufacturing", {})
                    .get("automatic_inspection", {})
                    .get("quality_facts")
                )
                # A scrapped rework leaves no open hold. Weekly runs without rework still require the hold.
                if not (isinstance(rework, dict) and blocking is None):
                    require(blocking == "QUALITY_HOLD", "quality hold not visible on restored run")
            if blocking in ("MATERIAL_SHORTAGE", "QUALITY_HOLD"):
                details.append({"ref": ref, "kind": "stock" if blocking == "MATERIAL_SHORTAGE" else "quality",
                                "minute": inspection["minute"] if inspection else end, "blocking": blocking})
    faults = equipment_stops(events)
    failed = sum(row["kind"] == "quality" for row in details) * QTY
    inspected = passed + failed
    waiting = sorted(waits, key=lambda row: row["minutes"], reverse=True)
    metrics = {
        "orders": metric("measured", "恢复运行的工单记录"),
        "good": metric("measured", "入库序列号与只读趋势对账"),
        "failed": metric("measured", "首检失败与恢复运行的质量冻结对账"),
        "firstPass": metric("derived", "首检通过件数除以首检总件数",
                            reason=None if inspected else "窗口内无首检结果",
                            numerator=passed, denominator=inspected),
        "shortages": metric("measured", "恢复运行的工单缺料阻塞读回", "快照时点"),
        "stockOpening": metric("measured", "运行起点库存", "运行起点"),
        "stockReceived": metric("derived", "原料入库台账合计"),
        "stockConsumed": metric("derived", "原料消耗台账合计"),
        "stockClosing": metric("measured", "恢复运行的期末原料与台账对账", "快照时点"),
        "medianPrestart": metric("derived", "工单到达与开工时间差的中位数",
                                 reason=None if waiting else "窗口内无已开工工单"),
        "stopMinutes": metric("derived", "运行事件中的停复机区间合计"),
    }

    binding = {}
    if frozen:
        require(snapshot["seed"] == str(frozen["seed"]) or snapshot["seed"] == frozen["seed"],
                "Snapshot seed differs from the frozen input")
        calendar = snapshot["settings"]["calendar"]
        expected = {key: value for key, value in frozen["settings"].items() if key != "ok"}
        require(calendar == expected, "Snapshot settings differ from the frozen input")
        require(opening == frozen["scenario"]["manufacturing"]["initial_stock"],
                "Snapshot stock differs from the frozen input")
        binding = {"input_fingerprint": frozen["fingerprint"], "model_version": frozen["model_version"],
                   "run_id": evidence["committed_run"], "restored_run": evidence["restored_run"],
                   "factory_fingerprint": evidence["status"]["scenario_fingerprint"]}
    publish(folder / "evidence.json", {
        **binding, "snapshot": evidence["snapshot"], "source": "Mock MES",
        "site": frozen["settings"]["site_id"] if frozen and frozen["factory"]["kind"] == "site" else "W-A",
        "from": ORIGIN.isoformat(), "until": (ORIGIN + timedelta(minutes=end)).isoformat(),
        "minutes": end, "totals": {"orders": len(orders), "good": len(serials), "failed": failed,
            "firstPass": first_pass(passed, failed),
            "shortages": sum(row["kind"] == "stock" for row in details),
            "stockOpening": opening, "stockReceived": received, "stockConsumed": consumed,
            "stockClosing": closing, "medianPrestart": median(row["minutes"] for row in waiting) if waiting else None,
            "stopMinutes": sum((row["end"] if row["end"] is not None else end) - row["minute"] for row in faults)},
        "metrics": metrics,
        "details": {"flow": waiting, "equipment": faults,
                    "stock": [row for row in details if row["kind"] == "stock"],
                    "quality": [row for row in details if row["kind"] == "quality"]},
        "checks": ["快照时钟与事件游标", "期初、收货、领用与期末库存", "首检、批次、序列号和入库趋势",
                   "恢复后的只读范围与异常回读"],
    })


def run_lab_minutes(binary, database, scope, **options):
    # Trusted isolated worker only. Execute-mode reads deliberately hide internal
    # component, stage and warehouse events, so cannot reconcile absolute cursors.
    with mcp(binary, "stdio", "--db", str(database), "--scenario-tools", "--control-tools",
             *scope) as (events, _):
        return run_week(binary, database, scope, event_call=events, **options)


def execute(folder, binary, minutes, seed):
    output = folder / "run"
    frozen_file = folder / "lab_input.json"
    frozen = json.loads(frozen_file.read_text()) if frozen_file.exists() else None
    output.mkdir(parents=True, exist_ok=frozen is not None)
    database, scope = prepare_run(binary, output, frozen=frozen)

    def progress(minute, phase="advancing"):
        publish(folder / "progress.json", {"phase": phase, "minute": minute})

    if not (folder / "progress.json").exists():
        progress(0)
    if frozen:
        require(minutes == frozen["minutes"] and seed == frozen["seed"], "Worker received different frozen inputs")
    scenario = frozen["scenario"] if frozen else None
    evidence = run_lab_minutes(
        binary, database, scope, end=minutes, seed=seed, progress=progress,
        journal=output if frozen else None,
        opening=scenario["manufacturing"]["initial_stock"] if scenario else None,
        scenario_id=scenario["scenario_id"] if scenario else "wa-weekly-analysis",
        scenario_version=scenario.get("version", 1) if scenario else 1,
    )
    progress(minutes, "reconciling")
    verify_readback(binary, database, scope, evidence, end=minutes)
    reconcile(binary, folder, database, scope, evidence, minutes, frozen)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--check-target" and sys.argv[2] in ("odoo", "openmes"):
        from run_external_preheat import check_target
        print(check_target(sys.argv[2]))
        return

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("minutes", type=int)
    parser.add_argument("seed", type=int)
    parser.add_argument("--watch-parent", action="store_true")
    parser.add_argument("--approved-target")
    parser.add_argument("--target", choices=("mock", "odoo", "openmes"), default="mock")
    parser.add_argument("--test-drop-source-receipt", "--test-drop-odoo-receipt",
                        action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    limit = EXTERNAL_PREHEAT_MAX if args.target != "mock" else MOCK_PREHEAT_MAX
    require(1 <= args.minutes <= limit and 0 <= args.seed <= 2**32 - 1,
            "invalid run parameters")
    folder = args.folder.resolve()
    if args.watch_parent:
        def stop_on_parent_exit():
            # Blocking OS read avoids holding a Python stream lock during normal shutdown.
            os.read(0, 1)
            os._exit(1)
        threading.Thread(target=stop_on_parent_exit, daemon=True).start()
    folder.parent.mkdir(parents=True, exist_ok=True)
    # The worker holds its own lock across Web restarts until it has finished or seen EOF.
    with (folder.parent / ".worker.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if args.target != "mock":
            from run_external_preheat import execute as execute_source
            execute_source(folder, args.binary, args.minutes, args.seed, publish, source=args.target,
                           lose_receipt=args.test_drop_source_receipt, approved=args.approved_target)
        else:
            execute(folder, args.binary, args.minutes, args.seed)


if __name__ == "__main__":
    main()
