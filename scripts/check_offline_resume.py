#!/usr/bin/env python3
"""Isolated, sparse-order W-A replay with a high-rate independent observation stream."""

import argparse
import json
from pathlib import Path
import resource
import sqlite3
import tempfile
import time

from run_long_preheat import DAY, ROOT, SEED, advance_segment, event_page, prepare_run, require, run, scenario
from run_workbench_preheat import equipment_stops, run_lab_minutes


def profile(days):
    definition = scenario()
    definition["manufacturing"]["initial_stock"] = 30
    definition["event_rules"][0]["delay"] = {
        "distribution": "uniform", "min_minutes": 719.1, "max_minutes": 719.2,
    }
    period = 1 if days == 7 else 8
    definition["event_rules"].append({
        "event": "sensor_sample",
        "delay": {"distribution": "uniform", "min_minutes": period - .9, "max_minutes": period - .8},
    })
    return definition


def compare_equipment(binary, folder):
    definition = scenario()
    definition["model_parameters"] = {"alarm_enabled": False}
    definition["manufacturing"]["initial_stock"] = 30
    definition["manufacturing"]["machining_duration_minutes"] = 6
    definition["event_rules"][0]["delay"] = {
        "distribution": "uniform", "min_minutes": 1.1, "max_minutes": 1.2,
    }
    definition["equipment_facts"] = {"devices": {
        "VMC-01": {"component": {"id": "SPINDLE-01", "wear_life_minutes": 3,
                                  "repair_delay": {"distribution": "uniform",
                                                   "min_minutes": 2.1, "max_minutes": 2.2}}},
        "VMC-02": {"changeovers": [{"from_minute": 5, "to_minute": 10,
                                    "from_part": "PART-A", "to_part": "PART-B"}]},
    }}
    for name in ("live", "archived"):
        path = folder / name
        path.mkdir()
        database, scope = prepare_run(binary, path, definition=definition)
        scope[-1] = "2030-01-01T15:00:00Z"
        if name == "live":
            evidence = run_lab_minutes(binary, database, scope, end=24, seed=SEED, opening=30)
            with sqlite3.connect(database) as db:
                snapshot = json.loads(db.execute(
                    "SELECT payload FROM scenario_run_snapshots WHERE id=?", (evidence["snapshot"],)
                ).fetchone()[0])
            events = snapshot["des"]["timeline"]["events"]
            require(equipment_stops(events), "no equipment stops")
        else:
            advance_segment(binary, database, scope, 0, 6, 24, 0)
            receipt = advance_segment(binary, database, scope, 6, 24, 24, 0)
            require(receipt["minute_workflow"] and event_page(database, 0, 1000) == events,
                    "component path differs from online minutes")


def check(binary, folder, days):
    if days == 7:
        compare_equipment(binary, folder)
        stops = equipment_stops([
            {"kind": kind, "payload": {"asset": asset}, "minute": minute, "cursor": cursor}
            for cursor, (kind, asset, minute) in enumerate([
                ("cnc_equipment_stopped", "A", 1), ("cnc_equipment_stopped", "B", 1),
                ("cnc_repair_completed", "A", 3), ("cnc_repair_completed", "B", 5),
            ], 1)
        ])
        require([row["end"] for row in stops] == [3, 5], "concurrent repairs paired incorrectly")
    started = time.monotonic()
    end = days * DAY
    seam = end - DAY
    definition = profile(days)
    # An independent control crosses the recovery minute without stopping there.
    control = run(binary, folder / "control", end, 0 if days == 7 else seam,
                  7 * DAY, 3 * DAY, definition=definition)
    fork = folder / "checkpoint"
    mixed = run(binary, folder / "mixed", end, seam, 5 * DAY, seam,
                fork=fork, definition=definition, budget=3500)
    restored = run(binary, fork, end, seam, DAY // 2, seam, definition=definition)
    for key in ("events", "final", "timeline", "mes", "orders"):
        require(control[key] == mixed[key] == restored[key], f"{days} days differ in {key}")
    require(restored["points"] == mixed["points"] == [
        p for p in control["points"] if p["minute"] > seam or p["minute"] % 60 == 0
    ], "hourly/minute witnesses differ")
    require(len(mixed["events"]) > 10000, "insufficient event capacity coverage")
    db = fork / "runs.sqlite"
    after = 0
    worst = 0
    while after < len(mixed["events"]):
        start = time.monotonic()
        page = event_page(db, after, 500)
        worst = max(worst, time.monotonic() - start)
        require(page == mixed["events"][after:after+500], "cursor replay differs")
        after += len(page)
    with sqlite3.connect(db) as connection:
        state_bytes = connection.execute(
            "SELECT length(CAST(state AS BLOB)) FROM offline_preheat_checkpoint"
        ).fetchone()[0]
        require(not connection.execute("SELECT count(*) FROM scenario_run_snapshots").fetchone()[0],
                "offline checkpoint escaped to online snapshots")
    print(json.dumps({
        "days": days, "resume_day": days - 1, "seconds_all_branches": round(time.monotonic() - started, 3),
        "max_child_rss_linux_kib": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
        "runner_rss_linux_kib": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
        "database_bytes": db.stat().st_size, "checkpoint_json_bytes": state_bytes,
        "events": after, "max_page_ms": round(worst * 1000, 3), "page_limit": 500,
        "measurement": "isolated W-A, two arrivals/day plus sensor_sample",
    }), flush=True)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    cli.add_argument("--days", type=int, choices=(7, 61), required=True)
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        check(args.binary.resolve(), Path(folder), args.days)


if __name__ == "__main__":
    main()
