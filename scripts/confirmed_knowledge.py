#!/usr/bin/env python3
"""Import, list and remove the business knowledge people confirmed in AgentPod.

The world-adapter publishes these items as one read-only query. Remove names, customer data and
one-off values before confirming an item: everyone who can query this connection can read it.
"""

import argparse
import json
import re
import sys
from datetime import datetime, timezone
from pathlib import Path

from evidence_alignment import replace_json
from run_weekly_des import require

KINDS = ("metric", "mapping", "rule", "experience")
LIMITS = {"title": 60, "content": 480, "scope": 80}
# Keep in step with MAX_ITEMS in src/knowledge.rs.
MAX_ITEMS = 200


def now():
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def moment(item):
    return datetime.fromisoformat(item["confirmed_at"])


def accept(items, row):
    """One exported row as an item, or None if it is already on file."""
    require(isinstance(row, dict), "incomplete row")
    require(re.fullmatch(r"[A-Za-z0-9_-]{1,64}", str(row.get("id"))), "invalid id")
    require(row.get("kind") in KINDS, "unknown kind")
    for name, limit in LIMITS.items():
        value = row.get(name)
        require(isinstance(value, str) and value.strip() and len(value) <= limit, f"{name} needs 1-{limit} characters")
    confirmed = datetime.fromisoformat(str(row.get("confirmedAt")).replace("Z", "+00:00"))
    require(confirmed.tzinfo, "confirmedAt needs an offset")
    item = {"id": row["id"], "kind": row["kind"], **{name: row[name] for name in LIMITS},
            "confirmed_at": confirmed.isoformat(timespec="seconds")}
    earlier = next((old for old in items if old["id"] == item["id"]), None)
    if earlier == item:
        return None
    require(earlier is None or moment(earlier) <= moment(item), "a newer confirmation is already on file")
    require(earlier or len(items) < MAX_ITEMS, f"the file already holds {MAX_ITEMS} items; remove some first")
    return item


def import_file(items, exported):
    """Add or update the exported items. A row that fails does not hold back the others."""
    require(isinstance(exported, dict) and exported.get("format") == "agentpod-knowledge"
            and exported.get("version") == 1 and isinstance(exported.get("items"), list),
            "not a knowledge export")
    items, result = list(items), {"added": [], "updated": [], "unchanged": [], "rejected": []}
    for row in exported["items"]:
        title = row.get("title") if isinstance(row, dict) else None
        try:
            item = accept(items, row)
        except Exception as error:
            result["rejected"].append({"title": title, "reason": str(error)})
            continue
        if item is None:
            result["unchanged"].append(title)
            continue
        kept = [old for old in items if old["id"] != item["id"]]
        result["added" if len(kept) == len(items) else "updated"].append(title)
        items = [*kept, item]
    return items, result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binding", type=Path, required=True)
    commands = cli.add_subparsers(dest="command", required=True)
    commands.add_parser("list", help="Show the published items")
    bring = commands.add_parser("import", help="Add the knowledge exported by AgentPod")
    bring.add_argument("--file", type=Path, required=True)
    drop = commands.add_parser("remove", help="Stop publishing one item")
    drop.add_argument("--id", required=True)
    args = cli.parse_args()

    # The world-adapter resolves this path from its start directory, so do the same here.
    mes = json.loads(args.binding.read_text(encoding="utf-8")).get("mes") or {}
    require(mes.get("knowledge"), 'add "knowledge": "<file>" to the mes binding first')
    path = Path(mes["knowledge"])
    items = json.loads(path.read_text(encoding="utf-8"))["items"] if path.exists() else []
    if args.command == "list":
        print(json.dumps(items, ensure_ascii=False, indent=2))
        return
    if args.command == "remove":
        kept = [item for item in items if item["id"] != args.id]
        require(len(kept) < len(items), "no such item")
        replace_json(path, {"updated_at": now(), "items": kept})
        return
    kept, result = import_file(items, json.loads(args.file.read_text(encoding="utf-8")))
    # The service refuses to start without the file, so write it even when nothing was added.
    if kept != items or not path.exists():
        replace_json(path, {"updated_at": now(), "items": kept})
    print(json.dumps(result, ensure_ascii=False, indent=2))
    # Partial success still exits with an error, so nobody overlooks a rejected row.
    require(not result["rejected"], "some items were rejected; see the reasons above")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
