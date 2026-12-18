"""Compare two deployment bindings without opening an MCP listener."""

import argparse
import json
from pathlib import Path

from run_weekly_des import ROOT, mcp
from world_diagnostics import TOOL_BY_KIND, identifier


def inspect(binary, path):
    with mcp(binary, "world-adapter", "--binding", str(path)) as (call, exchange):
        card = call("world.describe")["capabilities"]
        names = {tool["name"] for tool in exchange("tools/list", {})["tools"]}
        operations = {
            op["id"]: TOOL_BY_KIND[op["kind"]] for op in card["operations"]
            if op["status"] == "enabled" and op["kind"] in TOOL_BY_KIND
            and TOOL_BY_KIND[op["kind"]] in names and identifier(op["id"])
        }
        health = "snapshot_validated"
        if "world.observe" in operations.values():
            observed = call("world.observe", selection={"type": "work_order"}, limit=1)
            health = "ready" if observed["ok"] else observed["code"]
        return card["domain"]["id"], card["binding"]["id"], operations, health


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("candidate", type=Path)
    cli.add_argument("--current", type=Path)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    args = cli.parse_args()
    domain, binding, candidate, health = inspect(args.binary, args.candidate)
    current_id = None
    current = {}
    if args.current:
        current_domain, current_id, current, _ = inspect(args.binary, args.current)
        if current_domain != domain:
            cli.error("Compare bindings in the same business domain")
    print(json.dumps({
        "domain": domain, "candidate": binding, "current": current_id, "candidate_health": health,
        "added": {key: candidate[key] for key in sorted(candidate.keys() - current.keys())},
        "removed": {key: current[key] for key in sorted(current.keys() - candidate.keys())},
        "retained_calls_using_candidate_source": {key: candidate[key] for key in sorted(candidate.keys() & current.keys())},
    }, indent=2))


if __name__ == "__main__":
    main()
