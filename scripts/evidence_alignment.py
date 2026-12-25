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

STATUSES = ("confirmed", "mismatch")
IMPORTED = ("record_id", "operation", "field", "metric", "definition", "status", "binding",
            "mapping_version", "confirmed_by", "confirmed_at")
# What the person saw next to the field. The rest of its definition is filled in from the live card.
SEEN = ("name", "type", "unit", "meaning")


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


def replace_json(path, value):
    """Replace the file in one step, so a running service never reads half of it."""
    partial = path.with_name(path.name + ".partial")
    partial.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(partial, path)


def write(path, records):
    replace_json(path, {"records": records})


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


def accept(card, records, row):
    """One exported row as a record, or None if it is already on file. Refuses what no longer holds."""
    require(isinstance(row, dict) and all(isinstance(row.get(name), str) for name in IMPORTED), "incomplete row")
    require(row["status"] in STATUSES, "unknown status")
    require(row["binding"] == card["binding"]["id"], "checked against another source binding")
    require(row["mapping_version"] == card["source"]["mapping_version"], "the mapping changed; check it again")
    seen = row.get("field_definition")
    now = field_definition(card, row["operation"], row["field"])
    require(isinstance(seen, dict) and all(seen.get(name) == now.get(name) for name in SEEN),
            "the field definition changed; check it again")
    added = record(card, records, argparse.Namespace(
        record=row["record_id"], by=row["confirmed_by"],
        **{name: row[name] for name in ("operation", "field", "metric", "definition", "status")}))
    # Keep when the person checked it, not when the file was imported.
    added["confirmed_at"] = datetime.fromisoformat(row["confirmed_at"].replace("Z", "+00:00")).isoformat(timespec="seconds")
    latest = max((old for old in records if old["record_id"] == added["record_id"]),
                 key=lambda old: old["version"], default=None)
    if latest and {**latest, "version": 0} == {**added, "version": 0}:
        return None
    require(latest is None or datetime.fromisoformat(latest["confirmed_at"]) <= datetime.fromisoformat(added["confirmed_at"]),
            "a newer check is already on file")
    return added


def import_file(card, records, exported):
    """Add the metric checks exported by AgentPod. A row that fails does not hold back the others."""
    require(isinstance(exported, dict) and exported.get("format") == "agentpod-metric-checks"
            and exported.get("version") == 1 and isinstance(exported.get("records"), list),
            "not a metric check export")
    records, result = list(records), {"added": [], "unchanged": [], "rejected": []}
    for row in exported["records"]:
        name = row.get("metric") if isinstance(row, dict) else None
        try:
            added = accept(card, records, row)
        except Exception as error:
            result["rejected"].append({"metric": name, "reason": str(error)})
            continue
        result["added" if added else "unchanged"].append(name)
        if added:
            records.append(added)
    return records, result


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
    add.add_argument("--status", choices=STATUSES, required=True)
    add.add_argument("--by", required=True, help="Who confirmed it; stays in the file")
    bring = commands.add_parser("import", help="Add the metric checks exported by AgentPod")
    bring.add_argument("--file", type=Path, required=True)
    args = cli.parse_args()

    path = settings(args.binding)
    card = describe(args.binary, args.binding, path)
    records = load(path)
    if args.command == "record":
        added = record(card, records, args)
        write(path, records + [added])
        print(json.dumps(added, ensure_ascii=False, indent=2))
        return
    if args.command == "import":
        kept, result = import_file(card, records, json.loads(args.file.read_text(encoding="utf-8")))
        if result["added"]:
            write(path, kept)
        print(json.dumps(result, ensure_ascii=False, indent=2))
        # Partial success still exits with an error, so nobody overlooks a rejected row.
        require(not result["rejected"], "some checks were rejected; see the reasons above")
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
