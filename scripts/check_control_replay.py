#!/usr/bin/env python3
"""Compare committed W-A evidence at the same minute under three trusted clocks."""
import argparse
import json
import sqlite3
import tempfile
from pathlib import Path

from run_weekly_des import (ROOT, SCENARIO, SEED, mcp, open_run, prepare_run,
                            read_events, require, successful)

TARGET = 360
BUDGET = 5
HOST = "2026-01-01T18:00:00Z"


def drive(call, mode):
    if mode == "manual":
        for minute in range(1, TARGET + 1):
            call("advance_to", target_minute=minute)
        return
    if mode == "pace":
        call("set_run_pace", mono_now_ms=0, rate=10.0, paused=False)
    else:
        call("set_run_follow", mono_now_ms=0, utc_anchor="2026-01-01T11:00:00Z",
             safety_margin_seconds=60, required_sources=["mes"],
             watermarks={"mes": "2026-01-01T17:00:00Z"}, host_utc=HOST)
    for committed in range(BUDGET, TARGET + 1, BUDGET):
        status = call("tick_run_control", mono_now_ms=TARGET * 6000,
                      max_minutes=BUDGET, host_utc=HOST)
        require(status["committed_minute"] == committed and status["target_minute"] == TARGET,
                (mode, "incorrect backlog", committed))


def replay(binary, mode):
    with tempfile.TemporaryDirectory() as folder:
        db, scope = prepare_run(binary, Path(folder))
        with mcp(binary, "stdio", "--db", str(db), "--world-execute", *scope) as (call, _):
            run = open_run(call, SCENARIO, SEED, "fixed")

            def command(name, **args):
                return successful(call, name, run_id=run, **args)

            drive(command, mode)
            state = command("get_run")
            require(state["clock"] == TARGET, (mode, "wrong committed minute"))
            events = read_events(call, run, 0, state["event_cursor"])
            require(events and len(events) == state["event_cursor"], (mode, "event stream"))
            args = dict(idempotency_key="control-check", expected_committed_minute=TARGET,
                        expected_event_cursor=state["event_cursor"], expected_business_cursor=state["cursor"])
            receipt = command("save_snapshot", **args)
            require(command("save_snapshot", **args) == receipt, (mode, "snapshot retry"))
        with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as conn:
            payload, = conn.execute("SELECT payload FROM scenario_run_snapshots WHERE id=?",
                                    (receipt["snapshot_id"],)).fetchone()
        saved = json.loads(payload)
        tables = saved["tables"]
        require(tables["scenario_created_orders"], (mode, "empty order ledger"))
        for rows in tables.values():
            rows.sort(key=lambda row: json.dumps(row, sort_keys=True))
        print(mode, len(events), "events,", len(tables["scenario_created_orders"]), "orders,",
              len(tables), "tables")
        return events, saved["watermarks"], tables


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    binary = parser.parse_args().binary.resolve()
    events, marks, tables = replay(binary, "manual")
    for mode in ("pace", "follow"):
        actual, watermark, ledger = replay(binary, mode)
        require(events == actual, (mode, "event history changed"))
        require(marks == watermark, (mode, "watermarks changed"))
        require(tables.keys() == ledger.keys(), (mode, "table set changed"))
        for key, rows in tables.items():
            require(rows == ledger[key], (mode, key, "ledger changed"))


if __name__ == "__main__":
    main()
