#!/usr/bin/env python3
"""Run and reconcile independently checkpointed W-A offline preheats."""

import argparse
import json
from pathlib import Path
import resource
import sqlite3
from contextlib import closing
import subprocess
import tempfile
import time

from run_weekly_des import (
    DAY,
    ROOT,
    SCENARIO,
    SEED,
    START,
    mcp,
    prepare_run,
    require,
    save_json,
    scenario,
    successful,
)

HOUR = 60


def event_page(database, after, limit=100):
    """Trusted local archive, exclusive absolute cursor. Never reads a live DES array."""
    require(0 <= after and 1 <= limit <= 1000, "invalid cursor or page size")
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        through = db.execute(
            "SELECT json_extract(state, '$.timeline.archived_cursor') FROM offline_preheat_checkpoint"
        ).fetchone()[0] or 0
        require(after <= through, "cursor beyond watermark")
        rows = db.execute(
            "SELECT events,receipt FROM offline_preheat_segments "
            "WHERE json_extract(receipt, '$.event_cursor') > ? ORDER BY start", (after,)
        )
        page = []
        for raw, receipt in rows:
            events = json.loads(raw)
            mark = json.loads(receipt)
            first = mark["event_cursor"] - mark["event_count"]
            require(first <= after + len(page) and len(events) == mark["event_count"], "archive gap")
            offset = after + len(page) - first
            page.extend(events[offset:offset + limit - len(page)])
            if len(page) == limit:
                break
        require(len(page) == min(limit, through - after) and
                all(event["cursor"] == pos for pos, event in enumerate(page, after + 1)),
                "archive cursor mismatch")
        return page


def advance_segment(binary, database, scope, old, new, end, fine_after, budget=10000, seed=SEED):
    """Only retry a rolled-back capacity stop. Never retry integrity/configuration errors."""
    while True:
        arguments = [str(binary), "offline-preheat", "--db", str(database),
                     "--scenario", SCENARIO, "--seed", str(seed), "--max-segment-events", str(budget),
                     "--end", str(end), "--fine-after", str(fine_after),
                     "--from", str(old), "--until", str(new), *scope]
        result = subprocess.run(arguments, text=True, capture_output=True)
        if result.returncode == 0:
            receipt = json.loads(result.stdout)
            require(receipt["committed_minute"] == new, receipt)
            if old == 0:
                require(result.stdout == subprocess.check_output(arguments, text=True),
                        "checkpoint retry changed receipt")
            return receipt
        if new - old == 1 or not any(code in result.stderr for code in
                                     ("SEGMENT_EVENT_BUDGET", "history_limit", "EVENT_HISTORY_LIMIT")):
            raise RuntimeError(result.stderr.strip())
        new = old + (new - old) // 2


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


def reconcile_inventory(ledger, events, points, definition=None):
    stock = (definition or scenario())["manufacturing"]["initial_stock"]
    movements = sorted((events[entry["event_cursor"] - 1]["minute"], entry["delta"])
                       for entry in ledger if entry["kind"] in ("receipt", "consumption"))
    movement = 0
    for point in points:
        while movement < len(movements) and movements[movement][0] <= point["minute"]:
            stock += movements[movement][1]
            movement += 1
        require(point["raw_stock"] == stock, f"raw stock differs from ledger at minute {point['minute']}")


def run(binary, folder, end, fine_after, checkpoint, seam, *, fork=None, budget=10000, definition=None):
    require(1 <= checkpoint <= 7 * DAY and 1 <= budget <= 10000, "invalid segment budget")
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
        database, scope = prepare_run(binary, folder, definition=definition)
    if fork and not fork.exists():
        require(old <= seam, "cannot recover an earlier checkpoint from a later database")
        if old == seam:
            copy_checkpoint(folder, fork)
    if old == end:
        # Replaying the final receipt checks the seal even on a completed --resume.
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
            start = db.execute("SELECT start FROM offline_preheat_segments WHERE end=?", (end,)).fetchone()
        require(start is not None, "missing final segment")
        advance_segment(binary, database, scope, start[0], end, end, fine_after, budget)
    elapsed = 0
    while old < end:
        new = min(old + checkpoint, end)
        if old < seam:
            new = min(new, seam)
        started = time.monotonic()
        receipt = advance_segment(binary, database, scope, old, new, end, fine_after, budget)
        elapsed += time.monotonic() - started
        new = receipt["committed_minute"]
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
    reconcile_inventory(mes["ledger"], events, points, definition)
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
    parser.add_argument("--max-segment-events", type=int, default=10000)
    parser.add_argument("--resume", action="store_true", help="Continue from the last committed checkpoint")
    parser.add_argument("--compare-minute", action="store_true",
                        help="Compare a fully minute-sampled run with the mixed grain")
    parser.add_argument("--continue-hours", type=int, default=0,
                        help="After the mixed preheat, reopen it and advance this many hours")
    parser.add_argument("--baseline", action="store_true",
                        help="Compare the continued window with a continuous seeded run")
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=args.resume)
    binary = args.binary.resolve()
    if args.compare_minute:
        require(1 < args.days <= 90, "minute comparison needs 1 < days <= 90")
        end = args.days * DAY
        seam = end - DAY
        minute = run(binary, root / "minute", end, 0, DAY, seam)
        mixed = run(binary, root / "hourly-then-minute", end, seam, DAY, seam)
        for key in ("events", "final", "timeline", "mes", "orders"):
            require(minute[key] == mixed[key], f"minute and mixed profiles differ in {key}")
        require(minute["points"][-1]["minute"] == end and mixed["points"][-1]["minute"] == end,
                "comparison missed the final minute")
        require([event for event in minute["events"] if event["minute"] >= seam] ==
                [event for event in mixed["events"] if event["minute"] >= seam],
                "seam events differ")
        summary = {
            "days": args.days, "seed": SEED, "seam": seam,
            "minute": minute["summary"], "hourly_then_minute": mixed["summary"],
            "events": len(minute["events"]),
        }
        save_json(root / "minute-reconciliation.json", summary)
        print(json.dumps(summary, indent=2))
        return
    require(0 < args.fine_days < args.days <= 90, "require 0 < fine-days < days <= 90")
    end = args.days * DAY
    seam = end - args.fine_days * DAY
    fork = root / "restored-at-seam"
    coarse = run(binary, root / "hourly", end, end, 7 * DAY, seam, budget=args.max_segment_events)
    mixed = run(binary, root / "hourly-then-minute", end, seam, 5 * DAY, seam, fork=fork, budget=args.max_segment_events)
    restored = run(binary, fork, end, seam, 7 * DAY, seam, budget=args.max_segment_events)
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
    if args.continue_hours:
        require(args.continue_hours > 0, "continue-hours must be positive")
        summary["continuation"] = continue_preheat(
            binary, root / "hourly-then-minute", end, args.continue_hours, root, args.baseline, seam
        )
    save_json(report, summary)
    print(json.dumps(summary, indent=2))


def read_from(call, run, after):
    events = []
    while True:
        page = successful(call, "read_events", run_id=run, after=after, limit=100)
        events.extend(page["events"])
        if not page["has_more"]:
            return events
        after = page["event_cursor"]


def advance_with_repairs(call, run, start, end, stop_on_limit=False):
    after = successful(call, "get_run", run_id=run)["event_cursor"]
    for minute in range(start, end + 1):
        result = call("advance_to", run_id=run, target_minute=minute)
        if stop_on_limit and result.get("code") == "COMMAND_LIMIT":
            return successful(call, "get_run", run_id=run)["clock"], True
        require(result.get("ok") is True, ("advance_to", result))
        for event in read_from(call, run, after):
            if event["kind"] == "cnc_equipment_stopped" and minute < end:
                status = successful(call, "get_run", run_id=run)
                successful(
                    call, "call_tool", run_id=run, name="request_maintenance",
                    authorization_ref=f"repair-{event['cursor']}",
                    arguments={"asset": event["payload"]["asset"], "expected_cursor": status["cursor"],
                               "idempotency_key": f"repair-{event['cursor']}"},
                )
        # Maintenance can append events after the advance receipt.
        after = successful(call, "get_run", run_id=run)["event_cursor"]
        if minute == end or minute % DAY == 0:
            print(f"continued minute {minute}/{end}", flush=True)
    return end, False


def continue_preheat(binary, folder, end, hours, root, baseline, fine_after):
    database = folder / "runs.sqlite"
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(folder / "settings.sqlite"),
             "--production-start", START]
    started = time.monotonic()
    receipt = json.loads(subprocess.check_output(
        [str(binary), "offline-preheat-continue", "--db", str(database),
         "--scenario", SCENARIO, "--seed", str(SEED), *scope],
        text=True,
    ))
    require(receipt["committed_minute"] == end and receipt["continued"] is True, receipt)
    target = end + hours * 60
    run_id = receipt["run_id"]
    with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
        status = successful(call, "get_run", run_id=run_id)
        require(status["clock"] == end and status["event_cursor"] == receipt["event_cursor"], status)
        query_started = time.monotonic()
        page = successful(call, "read_events", run_id=run_id, after=0, limit=20)
        query_seconds = time.monotonic() - query_started
        require(page["events"], page)
        advance_with_repairs(call, run_id, end + 1, target)
        final = successful(call, "get_run", run_id=run_id)
        require(final["clock"] == target, final)
        events = read_from(call, run_id, 0)
        snapshot = successful(
            call, "save_snapshot", run_id=run_id, idempotency_key="continue-snapshot",
            expected_committed_minute=target, expected_event_cursor=final["event_cursor"],
            expected_business_cursor=final["cursor"],
        )
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        snapshot_bytes = connection.execute(
            "SELECT length(payload) FROM scenario_run_snapshots WHERE id=?",
            (snapshot["snapshot_id"],),
        ).fetchone()[0]
    result = {
        "hours": hours,
        "committed_minute": final["clock"],
        "event_cursor": final["event_cursor"],
        "business_cursor": final["cursor"],
        "events": final["event_cursor"],
        "advance_seconds": round(time.monotonic() - started, 2),
        "query_seconds": round(query_seconds, 4),
        "database_bytes": database.stat().st_size,
        "snapshot_bytes": snapshot_bytes,
        "peak_rss_kb": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
        "event_stream": [(event["minute"], event["kind"], event["payload"]) for event in events],
    }
    if baseline:
        uninterrupted = root / "uninterrupted-baseline"
        uninterrupted.mkdir(exist_ok=True)
        continuous = run(binary, uninterrupted, target, fine_after, 5 * DAY, target - DAY)
        with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
            continued_orders = connection.execute(
                "SELECT id,template,demand,serial FROM scenario_created_orders WHERE run=? ORDER BY id",
                (run_id,),
            ).fetchall()
            continued_mes = json.loads(
                connection.execute("SELECT state FROM mes_runs WHERE run=?", (run_id,)).fetchone()[0]
            )
        require(
            [(event["minute"], event["kind"], event["payload"]) for event in continuous["events"]]
            == result["event_stream"],
            "continued events differ from the uninterrupted baseline",
        )
        require(continuous["orders"] == continued_orders, "continued orders differ from the baseline")
        require(continuous["mes"] == continued_mes, "continued business state differs from the baseline")
        require(continuous["events"][-1]["cursor"] == final["event_cursor"], continuous["final"])
        result["baseline_events"] = len(continuous["events"])
        result["baseline_matched"] = True
        result["baseline_seconds"] = continuous["summary"]["advance_seconds_this_invocation"]

        online = root / "online-prefix"
        online.mkdir(exist_ok=True)
        base_db, base_scope = prepare_run(binary, online)
        with mcp(binary, "stdio", "--db", str(base_db), "--world-execute", *base_scope) as (call, _):
            opened = successful(call, "open_scenario", scenario_id=SCENARIO, version=1)["run_id"]
            online_run = successful(
                call, "open_from_base", run_id=opened, seed=SEED, idempotency_key="baseline-seed"
            )["run_id"]
            online_clock, limited = advance_with_repairs(call, online_run, 1, target, stop_on_limit=True)
            online_events = read_from(call, online_run, 0)
        prefix = [event for event in result["event_stream"] if event[0] <= online_clock]
        require(
            [(event["minute"], event["kind"], event["payload"]) for event in online_events] == prefix,
            "continued prefix differs from the online baseline",
        )
        require(limited or online_clock == target, (online_clock, target))
        result["online_prefix_minute"] = online_clock
        result["online_command_limit"] = limited
        result["online_prefix_matched"] = True
    result.pop("event_stream")
    return result


if __name__ == "__main__":
    main()
