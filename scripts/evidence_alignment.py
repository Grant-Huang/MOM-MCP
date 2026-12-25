#!/usr/bin/env python3
"""List and record what a person confirmed about the fields behind the customer's metrics.

A record says whether a field means what the customer calls the metric. It holds definitions
only. Do not put business values, people or customer data into --metric or --definition.
"""

import argparse
import json
import os
import re
import sys
from datetime import datetime, timezone
from pathlib import Path

from run_weekly_des import ROOT, mcp, require


def load(path):
    return json.loads(path.read_text())["records"] if path.exists() else []


def settings(binding):
    """The world-adapter resolves this path from its start directory, so do the same here."""
    mes = json.loads(binding.read_text()).get("mes") or {}
    require(mes.get("evidence") is True, "the binding does not enable evidence packs")
    require(mes.get("alignment"), 'add "alignment": "<file>" to the mes binding first')
    return Path(mes["alignment"])


def describe(binary, binding, path):
    # The service refuses to start without the file it was told to use.
    if not path.exists():
        write(path, [])
    with mcp(binary, "world-adapter", "--binding", str(binding)) as (call, _):
        return call("world.describe")["capabilities"]


def write(path, records):
    """Replace the file in one step, so a running service never reads half of it."""
    partial = path.with_name(path.name + ".partial")
    partial.write_text(json.dumps({"records": records}, ensure_ascii=False, indent=2) + "\n")
    os.replace(partial, path)


def field_definition(card, operation, field):
    entry = next((op for op in card["operations"] if op["id"] == operation), None)
    require(entry and operation in card["evidence"]["operations"], ("not an evidence operation", operation))
    found = next((row for row in entry["fields"] if row["name"] == field), None)
    require(found, ("unknown field", field, sorted(row["name"] for row in entry["fields"])))
    return found


def record(card, records, args):
    require(re.fullmatch(r"[A-Za-z0-9_-]{1,64}", args.record), "--record needs 1-64 letters, digits, _ or -")
    for value in (args.metric, args.definition, args.by):
        require(value.strip() and len(value) <= 500, "texts need 1-500 characters")
    earlier = [row for row in records if row["record_id"] == args.record]
    require(all((row["operation"], row["field"]) == (args.operation, args.field) for row in earlier),
            "this record belongs to another field; choose a new --record")
    return {
        "record_id": args.record,
        "version": max((row["version"] for row in earlier), default=0) + 1,
        "operation": args.operation,
        "field": args.field,
        "metric": args.metric,
        "definition": args.definition,
        "status": args.status,
        "binding": card["binding"]["id"],
        "mapping_version": card["source"]["mapping_version"],
        "field_definition": field_definition(card, args.operation, args.field),
        "confirmed_by": args.by,
        "confirmed_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
    }


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binding", type=Path, required=True)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    commands = cli.add_subparsers(dest="command", required=True)
    commands.add_parser("list", help="Show the records and the fields that can be confirmed")
    add = commands.add_parser("record", help="Add a record, or a new version of one")
    add.add_argument("--record", required=True, help="Stable short name, such as stop-time")
    add.add_argument("--operation", required=True)
    add.add_argument("--field", required=True)
    add.add_argument("--metric", required=True, help="The customer's name for the metric")
    add.add_argument("--definition", required=True, help="How the customer defines it")
    add.add_argument("--status", choices=["confirmed", "mismatch"], required=True)
    add.add_argument("--by", required=True, help="Who confirmed it; stays in the file")
    args = cli.parse_args()

    path = settings(args.binding)
    card = describe(args.binary, args.binding, path)
    records = load(path)
    if args.command == "record":
        added = record(card, records, args)
        write(path, records + [added])
        print(json.dumps(added, ensure_ascii=False, indent=2))
        return
    fields = {op["id"]: [row["name"] for row in op["fields"]] for op in card["operations"]
              if op["id"] in card["evidence"]["operations"]}
    print(json.dumps({"records": records, "fields": fields}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
