#!/usr/bin/env python3
"""Reconcile offline hourly and minute production history from two W-A runs."""

import argparse
import json
from pathlib import Path

from run_weekly_des import require


HOUR = 60


def project_history(points, events, *, end, split):
    require(0 < split < end and split % HOUR == 0,
            "split must be a completed hour inside the committed window")
    require(len(points) == end and all(point[0] == minute
                                       for minute, point in enumerate(points, start=1)),
            "expected one production point per committed minute")
    previous_minute = 0
    for cursor, event in enumerate(events, start=1):
        minute = event["minute"]
        require(event["cursor"] == cursor and previous_minute <= minute <= end,
                "event history contains a gap or an out-of-window minute")
        previous_minute = minute

    # The hourly endpoint at the split is also the baseline for the next minute.
    # Events at the split belong to the fine window and keep their original cursor.
    hourly = points[HOUR - 1:split:HOUR]
    fine = points[split:]
    before_split = [event for event in events if event["minute"] < split]
    from_split = events[len(before_split):]
    return {
        "hourly_points": hourly,
        "minute_points_after_split": fine,
        "events_before_split": before_split,
        "events_from_split": from_split,
    }


def load_history(folder):
    evidence = json.loads((folder / "run-evidence.json").read_text())
    snapshot = json.loads((folder / "snapshot.json").read_text())
    status = evidence["status"]
    watermarks = snapshot["watermarks"]
    events = snapshot["des"]["timeline"]["events"]
    require(status["scenario_fingerprint"] == snapshot["scenario_fingerprint"],
            "snapshot scenario differs from readback")
    require(status["clock"] == watermarks["committed_minute"], "snapshot minute differs from readback")
    require(status["event_cursor"] == watermarks["event_cursor"] == len(events),
            "snapshot does not contain all committed events")
    return status["run_id"], (snapshot["scenario_fingerprint"], watermarks["committed_minute"],
                              evidence["trend"], events)


def encoded_size(value):
    return len(json.dumps(value, separators=(",", ":")).encode("utf-8"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("first", type=Path, help="Directory with run-evidence.json and snapshot.json")
    parser.add_argument("second", type=Path, help="Independent run of the same scenario and seed")
    parser.add_argument("--split-minute", type=int, required=True)
    args = parser.parse_args()
    first_id, first = load_history(args.first)
    second_id, second = load_history(args.second)
    require(first_id != second_id, "use two independent runs")
    require(first == second, "independent runs differ in scenario, committed minutes, production points or events")
    _, end, points, events = first
    result = project_history(points, events, end=end, split=args.split_minute)
    print(json.dumps({
        "committed_minutes": end,
        "split_minute": args.split_minute,
        "split_cumulative_output": result["hourly_points"][-1][1],
        "hourly_points": len(result["hourly_points"]),
        "minute_points_after_split": len(result["minute_points_after_split"]),
        "event_count_before_split": len(result["events_before_split"]),
        "event_count_from_split": len(result["events_from_split"]),
        "event_count_at_split": sum(event["minute"] == args.split_minute for event in events),
        "source_point_json_bytes": encoded_size(points),
        "projected_point_json_bytes": encoded_size(result["hourly_points"] + result["minute_points_after_split"]),
    }, indent=2))


if __name__ == "__main__":
    main()
