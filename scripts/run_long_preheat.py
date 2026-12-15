#!/usr/bin/env python3
"""Run and reconcile independently checkpointed W-A offline preheats."""

import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

from run_weekly_des import DAY, ROOT, SCENARIO, SEED, START, prepare_run, require, save_json, scenario

HOUR = 60


def read_database(database):
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        segments = connection.execute(
            "SELECT start,end,events,points,receipt FROM offline_preheat_segments ORDER BY start"
        ).fetchall()
        state = json.loads(connection.execute("SELECT state FROM offline_preheat_checkpoint").fetchone()[0])
        run = state["run"]
        orders = connection.execute(
            "SELECT id,template,demand,serial FROM scenario_created_orders WHERE run=? ORDER BY id", (run,)
        ).fetchall()
        mes = json.loads(connection.execute("SELECT state FROM mes_runs WHERE run=?", (run,)).fetchone()[0])
        require(connection.execute("PRAGMA quick_check").fetchone()[0] == "ok", "offline database invalid")
    return segments, state, orders, mes


def copy_checkpoint(folder, destination):
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        staging = Path(temporary) / "checkpoint"
        staging.mkdir()
        for name in ("runs.sqlite", "settings.sqlite"):
            with sqlite3.connect((folder / name).as_uri() + "?mode=ro", uri=True) as source:
                with sqlite3.connect(staging / name) as target:
                    source.backup(target)
        staging.rename(destination)


def reconcile_inventory(ledger, events, points):
    stock = scenario()["manufacturing"]["initial_stock"]
    movements = sorted((events[entry["event_cursor"] - 1]["minute"], entry["delta"])
                       for entry in ledger if entry["kind"] in ("receipt", "consumption"))
    movement = 0
    for point in points:
        while movement < len(movements) and movements[movement][0] <= point["minute"]:
            stock += movements[movement][1]
            movement += 1
        require(point["raw_stock"] == stock, f"raw stock differs from ledger at minute {point['minute']}")


def run(binary, folder, end, fine_after, checkpoint, seam, *, fork=None):
    folder.mkdir(exist_ok=True)
    database = folder / "runs.sqlite"
    old = 0
    if database.exists():
        with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
            if connection.execute("SELECT 1 FROM sqlite_master WHERE name='offline_preheat_checkpoint'").fetchone():
                old, profile = connection.execute(
                    "SELECT json_extract(state, '$.timeline.clock'), json_extract(state, '$.profile') "
                    "FROM offline_preheat_checkpoint WHERE id=1"
                ).fetchone()
                require(json.loads(profile) == {"scenario": SCENARIO, "seed": SEED, "end": end,
                                                "fine_after": fine_after}, "resumed profile changed")
    if old:
        scope = ["--production-site", "SITE-A", "--production-settings-db", str(folder / "settings.sqlite"),
                 "--production-start", START]
    else:
        database, scope = prepare_run(binary, folder)
    if fork and not fork.exists():
        require(old <= seam, "cannot recover an earlier checkpoint from a later database")
        if old == seam:
            copy_checkpoint(folder, fork)
    elapsed = 0
    while old < end:
        new = min(old + checkpoint, end)
        if old < seam:
            new = min(new, seam)
        arguments = [str(binary), "offline-preheat", "--db", str(database),
                     "--scenario", SCENARIO, "--seed", str(SEED),
                     "--end", str(end), "--fine-after", str(fine_after),
                     "--from", str(old), "--until", str(new), *scope]
        started = time.monotonic()
        raw_receipt = subprocess.check_output(arguments, text=True)
        receipt = json.loads(raw_receipt)
        elapsed += time.monotonic() - started
        require(receipt["committed_minute"] == new, receipt)
        if old == 0:
            require(raw_receipt == subprocess.check_output(arguments, text=True), "checkpoint retry changed receipt")
        if fork and new == seam:
            copy_checkpoint(folder, fork)
        print(f"{folder.name}: minute {new}, cursor {receipt['event_cursor']}, {elapsed:.2f} seconds", flush=True)
        old = new

    segments, state, orders, mes = read_database(database)
    events = []
    points = []
    receipts = {}
    previous = 0
    for start, stop, raw_events, raw_points, raw_receipt in segments:
        require(start == previous, "checkpoint windows do not meet")
        events.extend(json.loads(raw_events))
        points.extend(json.loads(raw_points))
        receipt = json.loads(raw_receipt)
        require(receipt["event_cursor"] == len(events), "checkpoint lost events")
        receipts[stop] = receipt
        previous = stop
    require(previous == end, "incomplete run")
    require(all(event["cursor"] == cursor for cursor, event in enumerate(events, start=1)),
            "duplicate or missing event cursors")
    require(all(first["minute"] <= second["minute"] for first, second in zip(events, events[1:])),
            "event stream moved backwards")
    expected = list(range(HOUR, fine_after + 1, HOUR)) + list(range(fine_after + 1, end + 1))
    require([point["minute"] for point in points] == expected, "sampling windows do not meet")
    require(state["timeline"]["archived_cursor"] == len(events) and not state["timeline"]["events"],
            "latest checkpoint does not match the archive")
    reconcile_inventory(mes["ledger"], events, points)
    require(len(state["timeline"]["pending"]) == points[-1]["pending_events"],
            "final queued events do not match the checkpoint")
    return {
        "events": events, "points": points, "seam": receipts[seam]["boundary"],
        "seam_timeline_digest": receipts[seam]["timeline_digest"],
        "final": receipts[end]["boundary"], "timeline": state["timeline"], "mes": mes, "orders": orders,
        "summary": {"advance_seconds_this_invocation": round(elapsed, 2), "events": len(events), "points": len(points),
                    "checkpoints": len(segments), "database_bytes": database.stat().st_size,
                    "checkpoint_fingerprint": state["fingerprint"]},
    }


def read_window(result, start, end, fine_after):
    window = {"hour": [], "minute": []}
    for point in result["points"]:
        minute = point["minute"]
        if start <= minute < end:
            window["hour" if minute <= fine_after else "minute"].append(point)
    return {"start": start, "end_exclusive": end, "series": window,
            "events": [event for event in result["events"] if start <= event["minute"] < end]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    parser.add_argument("--days", type=int, default=90)
    parser.add_argument("--fine-days", type=int, default=7)
    parser.add_argument("--resume", action="store_true", help="Continue from the last committed checkpoint")
    args = parser.parse_args()
    require(0 < args.fine_days < args.days <= 90, "require 0 < fine-days < days <= 90")
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=args.resume)
    end = args.days * DAY
    seam = end - args.fine_days * DAY
    binary = args.binary.resolve()
    fork = root / "restored-at-seam"
    coarse = run(binary, root / "hourly", end, end, 7 * DAY, seam)
    mixed = run(binary, root / "hourly-then-minute", end, seam, 5 * DAY, seam, fork=fork)
    restored = run(binary, fork, end, seam, 7 * DAY, seam)
    for key in ("events", "seam", "seam_timeline_digest", "final", "timeline", "mes", "orders"):
        require(coarse[key] == mixed[key], f"profiles differ in {key}")
    require(coarse["points"] == [point for point in mixed["points"] if point["minute"] % HOUR == 0],
            "hourly witnesses differ")
    require(coarse["summary"]["checkpoint_fingerprint"] != mixed["summary"]["checkpoint_fingerprint"],
            "profiles share a fingerprint")
    require(restored["seam_timeline_digest"] == mixed["seam_timeline_digest"], "restore changed seam state")
    window = read_window(mixed, seam - HOUR, end + 1, seam)
    require(window == read_window(restored, seam - HOUR, end + 1, seam), "restored window differs")
    summary = {
        "days": args.days, "coarse_days_before_seam": args.days - args.fine_days,
        "fine_days_after_seam": args.fine_days, "seed": SEED,
        "seam": mixed["seam"], "first_minute_after_seam": mixed["points"][seam // HOUR],
        "final": mixed["final"], "hourly": coarse["summary"], "hourly_then_minute": mixed["summary"],
        "restored_window": {"hourly_points": len(window["series"]["hour"]),
                            "minute_points": len(window["series"]["minute"]), "events": len(window["events"])},
    }
    report = root / "reconciliation.json"
    if args.resume and report.exists():
        # Revalidation of a completed profile preserves its original benchmark.
        previous = json.loads(report.read_text())
        for mode in ("hourly", "hourly_then_minute"):
            if (summary[mode]["advance_seconds_this_invocation"] == 0 and
                    summary[mode]["checkpoint_fingerprint"] == previous[mode]["checkpoint_fingerprint"]):
                summary[mode] = previous[mode]
    save_json(report, summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
