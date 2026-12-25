#!/usr/bin/env python3
"""Publish a table the customer exported (CSV, UTF-8) next to the bound source.

  draft   print a description of the table for a person to complete
  import  clean the table, link its numbers to the source and store it
  list    show what is published
  remove  stop publishing a file

Only the columns named in the description are stored. Restart the service afterwards.
"""

import argparse
import csv
import json
import re
import sys
from datetime import datetime
from pathlib import Path

from evidence_alignment import replace_json
from run_weekly_des import ROOT, mcp, require, successful

# Keep these in step with src/customer_files.rs.
MAX_FILES, MAX_ROWS = 10, 5000
TYPES = ("string", "number", "datetime")
TOTAL = re.compile(r"(合计|小计|总计|共计|total|subtotal|grand total)[:：]?", re.IGNORECASE)
NUMBER = re.compile(r"[+-]?(\d+|\d{1,3}(,\d{3})+)(\.\d+)?")
# Object numbers of the bound source that a column can refer to: operation, list and field.
OBJECTS = {
    "equipment": ("mes.equipment.list", "equipment", "equipment_id"),
    "work_order": ("mes.planning.read_orders", "items", "work_order"),
}


def read_table(path):
    with path.open(encoding="utf-8-sig", newline="") as source:
        rows = [[cell.strip() for cell in row] for row in csv.reader(source)]
    rows = [(number, row) for number, row in enumerate(rows, 1) if any(row)]
    require(rows, "the table is empty")
    (_, header), body = rows[0], rows[1:]
    require(all(header) and len(set(header)) == len(header), "every column needs its own name in the first row")
    wide = [number for number, row in body if len(row) != len(header)]
    require(not wide, f"rows {wide[:5]} do not have {len(header)} columns")
    return header, body


def draft(path):
    header, body = read_table(path)
    columns = {}
    for index, name in enumerate(header):
        values = [row[index] for _, row in body if row[index] and not is_total(row)]
        kind = "number" if values and all(NUMBER.fullmatch(value) for value in values) else "string"
        columns[name] = {"name": "", "type": kind, "unit": "", "meaning": "", "object": "", "aliases": {}}
    return {"id": "", "label": "", "exported_at": "", "utc_offset": "", "columns": columns}


def is_total(row):
    first = next(cell for cell in row if cell)
    return bool(TOTAL.fullmatch(first))


def convert(value, column, offset):
    if value == "":
        return None
    if column["type"] == "number":
        # Units, percent signs and notes are not guessed away.
        require(NUMBER.fullmatch(value), "not a number")
        number = float(value.replace(",", ""))
        return int(number) if number.is_integer() and "." not in value else number
    if column["type"] == "datetime":
        moment = datetime.fromisoformat(value.replace("/", "-").replace("Z", "+00:00"))
        # A date alone would silently become midnight.
        require(":" in value, "needs a time of day; declare a plain date as string")
        if moment.tzinfo is None:
            require(offset, "has no time zone; set utc_offset")
            moment = datetime.fromisoformat(moment.isoformat() + offset)
        return moment.isoformat()
    return value


def check_description(description, header):
    require(isinstance(description, dict), "the description is not an object")
    require(re.fullmatch(r"[a-z0-9_]{1,40}", str(description.get("id"))), "id needs 1-40 lowercase letters, digits or _")
    label = description.get("label")
    require(isinstance(label, str) and 0 < len(label.strip()) <= 60, "label needs 1-60 characters")
    require(datetime.fromisoformat(str(description.get("exported_at")).replace("Z", "+00:00")).tzinfo,
            "exported_at needs an offset, such as 2026-12-25T08:00:00+08:00")
    offset = description.get("utc_offset") or ""
    require(re.fullmatch(r"([+-]\d{2}:\d{2})?", offset), "utc_offset looks like +08:00")
    columns = description.get("columns")
    require(isinstance(columns, dict) and columns, "describe at least one column")
    require(set(columns) <= set(header), f"not in the table: {sorted(set(columns) - set(header))}")
    names = [column.get("name") for column in columns.values()]
    require(len(set(names)) == len(names), "two columns share a name")
    for title, column in columns.items():
        require(re.fullmatch(r"[a-z][a-z0-9_]{0,39}", str(column.get("name"))), f"{title}: name needs lowercase letters, digits or _")
        require(column.get("type") in TYPES, f"{title}: type is one of {TYPES}")
        require(isinstance(column.get("meaning"), str) and 0 < len(column["meaning"].strip()) <= 200, f"{title}: meaning is missing")
        require(not column.get("object") or (column["object"] in OBJECTS and column["type"] == "string"),
                f"{title}: object is one of {sorted(OBJECTS)} and needs type string")
        require(column.get("object") or not column.get("aliases"), f"{title}: aliases need an object")
    return offset


def clean(description, header, body, known):
    """The stored form of one table. `known` maps an object type to its numbers in the source."""
    offset = check_description(description, header)
    require(len(body) <= MAX_ROWS, f"the table has more than {MAX_ROWS} rows")
    kept = [(number, row) for number, row in body if not is_total(row)]
    cleaning = []
    if len(kept) < len(body):
        cleaning.append({"rule": "drop_total_rows", "path": "items", "removed": len(body) - len(kept)})
    columns = [(header.index(title), title, column) for title, column in description["columns"].items()]
    rows, problems, unmapped = [], [], {}
    for number, row in kept:
        record = {}
        for index, title, column in columns:
            try:
                value = convert(row[index], column, offset)
            except Exception as error:
                problems.append(f"row {number}, {title}: {error}")
                continue
            if column.get("object") and value is not None:
                value = (column.get("aliases") or {}).get(value, value)
                if value not in known[column["object"]]:
                    unmapped.setdefault(f"items.{column['name']}", set()).add(value)
            record[column["name"]] = value
        rows.append(record)
    require(not problems, f"{len(problems)} cells cannot be read: " + "; ".join(problems[:5]))
    for _, title, column in columns:
        wrong = [target for target in (column.get("aliases") or {}).values() if target not in known[column["object"]]]
        require(not wrong, f"{title}: aliases point to numbers the source does not have: {wrong[:5]}")
    return {
        "id": description["id"], "label": description["label"].strip(),
        "exported_at": description["exported_at"],
        "fields": [{"name": column["name"], "type": column["type"], "unit": column.get("unit") or None,
                    "meaning": column["meaning"].strip()} for _, _, column in columns],
        "rows": rows, "cleaning": cleaning,
        "unmapped": [{"field": field, "values": sorted(values)} for field, values in sorted(unmapped.items())],
    }


def source_numbers(binary, binding, objects):
    """Every number of these object types in the bound source, read through its own queries."""
    known = {}
    if not objects:
        return known
    with mcp(binary, "world-adapter", "--binding", str(binding)) as (call, _):
        for name in objects:
            operation, collection, field = OBJECTS[name]
            arguments, known[name] = {}, set()
            while True:
                data = successful(call, "world.query", operation=operation, arguments=arguments)
                known[name] |= {row[field] for row in data[collection]}
                if data.get("next_offset") is None:
                    break
                arguments = {"offset": data["next_offset"], "at_business_cursor": data["business_cursor"],
                             "at_committed_minute": data["committed_minute"]}
    return known


def main():
    cli = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    cli.add_argument("--binding", type=Path)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/mom-mcp")
    commands = cli.add_subparsers(dest="command", required=True)
    commands.add_parser("draft").add_argument("--file", type=Path, required=True)
    bring = commands.add_parser("import")
    bring.add_argument("--file", type=Path, required=True)
    bring.add_argument("--description", type=Path, required=True)
    commands.add_parser("list")
    commands.add_parser("remove").add_argument("--id", required=True)
    args = cli.parse_args()
    if args.command == "draft":
        print(json.dumps(draft(args.file), ensure_ascii=False, indent=2))
        return

    require(args.binding, "--binding is required")
    # The world-adapter resolves this path from its start directory, so do the same here.
    mes = json.loads(args.binding.read_text(encoding="utf-8")).get("mes") or {}
    require(mes.get("customer_files"), 'add "customer_files": "<file>" to the mes binding first')
    path = Path(mes["customer_files"])
    files = json.loads(path.read_text(encoding="utf-8"))["files"] if path.exists() else []
    if args.command == "list":
        print(json.dumps([{**{name: found[name] for name in ("id", "label", "exported_at", "cleaning", "unmapped")},
                           "rows": len(found["rows"])} for found in files], ensure_ascii=False, indent=2))
        return
    if args.command == "remove":
        kept = [found for found in files if found["id"] != args.id]
        require(len(kept) < len(files), "no such file")
        replace_json(path, {"files": kept})
        return
    description = json.loads(args.description.read_text(encoding="utf-8"))
    header, body = read_table(args.file)
    check_description(description, header)
    if not path.exists():
        # The service refuses to start without the file it was told to use.
        replace_json(path, {"files": []})
    objects = {column["object"] for column in description["columns"].values() if column.get("object")}
    found = clean(description, header, body, source_numbers(args.binary, args.binding, objects))
    kept = [old for old in files if old["id"] != found["id"]]
    require(len(kept) < MAX_FILES, f"{MAX_FILES} files are already published; remove one first")
    replace_json(path, {"files": [*kept, found]})
    print(json.dumps({"id": found["id"], "rows": len(found["rows"]), "cleaning": found["cleaning"],
                      "unmapped": found["unmapped"], "left_out": [title for title in header if title not in description["columns"]],
                      "next": "restart the service to publish it"}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
