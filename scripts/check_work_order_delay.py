#!/usr/bin/env python3
"""Test discovery, lookup, evidence and identity separation over standard I/O."""
import argparse
from pathlib import Path

from run_weekly_des import ROOT, mcp, require, save_json


def check(binary, own, outside, known, missing_stop=False):
    with mcp(binary, str(own), "--work-order-assistant") as (call, exchange):
        tools = exchange("tools/list", {})["tools"]
        require({tool["name"] for tool in tools} == {
            "find_work_order", "read_work_order_delay",
            "world.describe", "world.observe", "world.query", "world.subscribe",
        }, tools)
        require(all(tool["annotations"]["readOnlyHint"] is True for tool in tools), tools)
        found = call("find_work_order", order_number=known.lower())
        require(found["work_order"] == known and found["source"] == "openmes", found)
        read = call("read_work_order_delay", reference=found["reference"])
        card = call("world.describe")["capabilities"]
        require(card["card_version"] == "1.2", card)
        query = call("world.query", operation="mes.work_order.read_delay",
                     arguments={"reference": found["reference"]})
        require(query["data"] == read, query)
        evidence = read["evidence"]
        require(evidence["due"]["outcome"] == "completed_late" and evidence["late_seconds"] == 1800, read)
        require(evidence["root_cause"] == "not_established" and len(evidence["stops"]) == 1, read)
        stop = evidence["stops"][0]
        require(stop["category"] == "material_shortage" and stop["observed_seconds"] == 2700
                and stop["deadline_relation"] == "spans_deadline", stop)
        require(call("find_work_order", order_number=outside) ==
                call("find_work_order", order_number="WO-UNKNOWN"), "lookup revealed an out-of-scope order")
        require(call("read_work_order_delay", reference=f"ORDER-{outside[3:]}") ==
                call("read_work_order_delay", reference="ORDER-UNKNOWN"), "direct read revealed an out-of-scope order")
        for tool, arguments in [
            ("find_work_order", {"order_number": "WO-12*"}),
            ("find_work_order", {"order_number": known, "site": "OUTSIDE"}),
            ("read_work_order_delay", {"reference": found["reference"], "line": "OUTSIDE"}),
            ("read_production_due", {"reference": found["reference"]}),
            ("advance_to", {}),
        ]:
            error = exchange("tools/call", {"name": tool, "arguments": arguments}, accept_error=True)
            require(error.get("code") == -32602, (tool, error))
        report = {"lookup": found, "delay": read}
        if missing_stop:
            second = call("find_work_order", order_number="WO-124")
            no_stop = call("read_work_order_delay", reference=second["reference"])["evidence"]
            require(no_stop["late_seconds"] == 1800 and no_stop["stops"] == []
                    and no_stop["root_cause"] == "not_established"
                    and no_stop["stop_evidence_status"] == "no_stops_recorded", no_stop)
            report["no_recorded_stop"] = no_stop
        return report


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    args = cli.parse_args()
    binary = ROOT / "target/debug/examples/analysis_snapshot"
    folder = args.directory.resolve()
    evidence = check(binary, folder / "employee-1.json", "WO-999", "WO-123", missing_stop=True)
    check(binary, folder / "employee-2.json", "WO-123", "WO-999")
    evidence["authorization"] = {
        "two_source_employees_isolated": True, "unknown_and_forbidden_equivalent": True,
        "scope_overrides_rejected": True, "write_tool_unavailable": True,
    }
    save_json(folder / "mcp-readback.json", evidence)
    print("PASS: delay evidence, no-stop uncertainty, discovery, direct-call scope, and two-way isolation.")


if __name__ == "__main__":
    main()
