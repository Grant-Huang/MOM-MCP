#!/usr/bin/env python3
"""Verify MCP discovery and direct calls for the three source evidence snapshots."""
from pathlib import Path
import sys

from run_weekly_des import ROOT, mcp, require, save_json

EXPECTED = {
    "odoo": {
        ("read_stock_position", "STOCK"): (("unreserved_on_hand",), "14"),
        ("read_production_due", "WO"): (("outcome",), "overdue_open"),
        ("read_equipment_efficiency", "CELL"): (("window", "running_seconds"), 5400),
    },
    "openmes": {
        ("read_production_due", "WO-A"): (("outcome",), "completed_late"),
        ("read_quality_observation", "CHECK-A"): (("observation", "passed"), False),
        ("read_equipment_maintenance", "FAULT-A"): (("metrics", "observed_failure_downtime_seconds"), 1200),
        ("read_batch_impact", "LOT-A"): (("batch", "issuable_quantity"), 0),
    },
    "carbon": {
        ("read_production_due", "WO"): (("outcome",), "completed_late"),
        ("read_quality_observation", "NCR"): (("observation", "affected_quantity"), 5),
        ("read_maintenance_observation", "TASK"): (("observation", "ended_at"), "2026-05-15T03:30:00Z"),
    },
}


def main(directory):
    result = {}
    for source, readings in EXPECTED.items():
        result[source] = {}
        path = (directory / f"{source}-snapshot.json").resolve()
        with mcp(ROOT / "target/debug/examples/analysis_snapshot", str(path)) as (call, exchange):
            discovered = {tool["name"]: tool for tool in exchange("tools/list", {})["tools"]}
            for (tool, reference), (parts, expected) in readings.items():
                require(discovered[tool]["annotations"]["readOnlyHint"] is True, tool)
                result[source][tool] = evidence = call(tool, reference=reference)["evidence"]
                value = evidence
                for field in parts:
                    value = value[field]
                require(value == expected, (source, tool, value, expected))
                require(call(tool, reference="OUT-OF-SCOPE")["code"] == "NOT_VISIBLE", (source, tool))
            error = exchange("tools/call", {"name": "advance_to", "arguments": {}}, accept_error=True)
            require(error.get("code") == -32602, source)
    require(result["odoo"]["read_equipment_efficiency"]["ratios"]["oee"] is None, "unsupported OEE")
    save_json(directory / "mcp-readback.json", result)
    print("PASS: ten scoped reads across the three source snapshots")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
