#!/usr/bin/env python3
"""Check analysis_read@1 descriptors against live five-domain reads."""

import json
import shutil
import sys
import tempfile
from pathlib import Path

from run_five_domain_template import (
    ALL_DESKTOPS,
    MINUTES,
    OPERATIONS,
    advance,
    prepare,
    query,
    template,
    write_binding,
)
from run_weekly_des import ROOT, mcp, require, successful

BINARY = ROOT / "target/debug/mom-mcp"
CONTRACT = "analysis_read@1"
SHIFT = "mes.production.read_shift_capacity_snapshot"
QUALITY = "mes.quality.read_overview"
SAMPLE_PATH = ROOT / "fixtures/analysis-read-samples.json"
NONEMPTY = {
    "groups",
    "rework",
    "summary_by_unit",
    "delivery",
    "waiting",
    "flow",
    "trend",
}
SELECTION = {"line": "LINE-A", "shift": "SHIFT-0", "local_date": "2026-03-08"}


def card_operations(call):
    card = successful(call, "world.describe")
    return {item["id"]: item for item in card["capabilities"]["operations"]}


def lookup(data, path):
    current = data
    for part in path.split("."):
        if not isinstance(current, dict) or part not in current:
            return None, False
        current = current[part]
    return current, True


def check_descriptor(operation):
    analysis = operation.get("analysis")
    require(isinstance(analysis, dict), (operation["id"], "analysis missing"))
    require(analysis.get("contract") == CONTRACT, analysis)
    require(analysis.get("complete_analysis") is False, analysis)
    require(analysis.get("authorization") == "discovery_status", analysis)
    question = analysis.get("question")
    require(isinstance(question, str) and question, analysis)
    required = [
        parameter["name"]
        for parameter in operation.get("parameters", [])
        if parameter.get("required") is True
    ]
    require(
        analysis.get("required_parameters") == required,
        (operation["id"], analysis, required),
    )
    require(analysis.get("outputs") == "fields", analysis)
    require(operation.get("fields"), (operation["id"], "fields missing"))
    pagination = analysis.get("pagination")
    page_fields = {
        field["name"]
        for field in operation.get("fields", [])
        if field.get("name") in {"next_cursor", "next_offset"}
    }
    if page_fields:
        require(pagination in page_fields, (operation["id"], pagination))
    else:
        require(pagination is None, (operation["id"], pagination))
    evidence = analysis.get("evidence")
    require(
        evidence == "fields" or isinstance(evidence, list),
        (operation["id"], evidence),
    )
    text = json.dumps(analysis, ensure_ascii=False)
    forbidden = ("seed", "sqlite", "fixture", "template", "token", "password")
    for word in forbidden:
        require(
            word not in text.lower(),
            (operation["id"], word, text),
        )
    return analysis


def check_success(operation, data):
    analysis = operation["analysis"]
    for field in operation.get("fields", []):
        if field.get("nullable") or "." in field.get("name", ""):
            continue
        value, present = lookup(data, field["name"])
        require(present, (operation["id"], field["name"], data))
        if field.get("type") == "array":
            require(isinstance(value, list), (operation["id"], field, value))
        elif field.get("type") == "object":
            require(isinstance(value, dict), (operation["id"], field, value))
    page = analysis.get("pagination")
    if page:
        _, present = lookup(data, page)
        require(present, (operation["id"], page, data))


def redact(value):
    if isinstance(value, dict):
        hidden = {
            "run_id",
            "cursor",
            "event_cursor",
            "business_cursor",
            "shiftEventCursor",
        }
        return {
            key: redact(item)
            for key, item in value.items()
            if key not in hidden and not str(key).endswith("_cursor")
        }
    if isinstance(value, list):
        return [redact(item) for item in value[:3]]
    return value


def sample_call(call, operation, arguments):
    response = query(call, operation, arguments)
    data = redact(response.get("data")) if response.get("ok") else None
    return {
        "operation": operation,
        "arguments": arguments,
        "ok": response.get("ok"),
        "code": response.get("code"),
        "data": data,
    }


def build_run(root, name, definition, minutes):
    directory = root / name
    database, settings = prepare(BINARY, directory, definition)
    run, _ = advance(
        BINARY, database, settings, definition["scenario_id"], minutes
    )
    binding = directory / "binding.json"
    write_binding(binding, database, settings, run, ALL_DESKTOPS)
    return binding


def site_scope(settings):
    return [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        str(settings),
        "--production-start",
        "2026-03-08T08:00:00Z",
    ]


def open_run(host, scenario_id, key):
    base = successful(
        host, "open_scenario", scenario_id=scenario_id, version=1
    )["run_id"]
    return successful(
        host, "open_from_base", run_id=base, seed=7, idempotency_key=key
    )["run_id"]


def register_product(host, run):
    successful(
        host,
        "call_tool",
        run_id=run,
        name="create_item",
        authorization_ref="product",
        arguments={
            "item_id": "FRAME",
            "base_unit": "each",
            "expected_cursor": 0,
            "idempotency_key": "product",
        },
    )


def quality_read(call):
    return successful(
        call, "world.query", operation=QUALITY, arguments={"from_minute": 0}
    )


def main():
    write_samples = "--write-samples" in sys.argv
    root = Path(tempfile.mkdtemp(prefix="mom-analysis-contract-"))
    try:
        definition = template()
        positive = build_run(root, "positive", definition, MINUTES)
        adapter = ("world-adapter", "--binding", str(positive))
        with mcp(BINARY, *adapter) as (call, _):
            operations = card_operations(call)
            expected = [operation for operation, _, _ in OPERATIONS] + [SHIFT]
            for operation_id in expected:
                operation = operations[operation_id]
                require(operation["status"] == "enabled", operation)
                check_descriptor(operation)
            wip = successful(
                call,
                "world.query",
                operation="mes.planning.read_orders",
                arguments={"view": "work_in_process"},
            )
            require(wip["items"], wip)
            order = wip["items"][0]["work_order"]
            for operation_id, arguments, field in OPERATIONS:
                args = dict(arguments or {})
                if arguments is None:
                    args = {"work_order": order}
                data = successful(
                    call,
                    "world.query",
                    operation=operation_id,
                    arguments=args,
                )
                require(
                    field in data and data[field] is not None,
                    (operation_id, field, data),
                )
                if field in NONEMPTY:
                    require(
                        data[field] not in ([], {}),
                        (operation_id, field, data),
                    )
                check_success(operations[operation_id], data)
            capacity = successful(
                call, "world.query", operation=SHIFT, arguments=SELECTION
            )
            check_success(operations[SHIFT], capacity)
            quality = quality_read(call)
            coverage = quality["rework"]["coverage"]
            require(coverage == "AUTOMATIC_FINAL_INSPECTION", quality)
            require(quality["rework"]["attempts"] > 0, quality)
            wrong = dict(SELECTION, local_date="2026-03-09")
            rejected_capacity = query(call, SHIFT, wrong)
            require(rejected_capacity.get("ok") is False, rejected_capacity)
            samples = {
                "contract": CONTRACT,
                "card_version": "1.2",
                "local_simulation": True,
                "deployment_verified": False,
                "note": "单项读取不能单独构成完整分析。授权以发现状态为准。",
                "shift_capacity": {
                    "analysis": operations[SHIFT]["analysis"],
                    "success": sample_call(call, SHIFT, SELECTION),
                    "missing_evidence": None,
                    "empty": None,
                    "rejected": {
                        "operation": SHIFT,
                        "arguments": wrong,
                        "ok": False,
                        "code": rejected_capacity.get("code"),
                    },
                },
                "quality_overview": {
                    "analysis": operations[QUALITY]["analysis"],
                    "success": sample_call(call, QUALITY, {"from_minute": 0}),
                    "empty": None,
                },
            }

        fresh_dir = root / "fresh"
        fresh_db, fresh_settings = prepare(BINARY, fresh_dir, definition)
        scope = site_scope(fresh_settings)
        stdio = ("stdio", "--db", str(fresh_db), "--world-execute", *scope)
        with mcp(BINARY, *stdio) as (host, _):
            fresh_run = open_run(host, definition["scenario_id"], "fresh")
        fresh_binding = fresh_dir / "binding.json"
        write_binding(
            fresh_binding, fresh_db, fresh_settings, fresh_run, ALL_DESKTOPS
        )
        fresh_adapter = ("world-adapter", "--binding", str(fresh_binding))
        with mcp(BINARY, *fresh_adapter) as (call, _):
            incomplete = query(call, SHIFT, SELECTION)
            require(incomplete.get("code") == "WORLD_UNAVAILABLE", incomplete)
            samples["shift_capacity"]["missing_evidence"] = {
                "operation": SHIFT,
                "ok": False,
                "code": incomplete.get("code"),
            }
        with mcp(BINARY, *stdio) as (host, _):
            register_product(host, fresh_run)
            successful(host, "advance_to", run_id=fresh_run, target_minute=1)
        with mcp(BINARY, *fresh_adapter) as (call, _):
            empty_quality = quality_read(call)
            require(empty_quality["items"] == [], empty_quality)
            samples["quality_overview"]["empty"] = {
                "operation": QUALITY,
                "arguments": {"from_minute": 0},
                "ok": True,
                "items": [],
                "rework_attempts": empty_quality["rework"]["attempts"],
                "coverage": empty_quality["rework"]["coverage"],
            }

        quiet = json.loads(json.dumps(definition))
        quiet["scenario_id"] = "wa-five-domain-quiet"
        quiet["event_rules"] = [
            {
                "event": "work_order_arrival",
                "repeat": False,
                "delay": {
                    "distribution": "uniform",
                    "min_minutes": 2000.1,
                    "max_minutes": 2000.2,
                },
            }
        ]
        quiet_dir = root / "quiet"
        quiet_db, quiet_settings = prepare(BINARY, quiet_dir, quiet)
        quiet_scope = site_scope(quiet_settings)
        quiet_stdio = (
            "stdio",
            "--db",
            str(quiet_db),
            "--world-execute",
            *quiet_scope,
        )
        with mcp(BINARY, *quiet_stdio) as (host, _):
            quiet_run = open_run(host, quiet["scenario_id"], "quiet")
            register_product(host, quiet_run)
            for minute in range(1, 1380):
                successful(
                    host, "advance_to", run_id=quiet_run, target_minute=minute
                )
        quiet_binding = quiet_dir / "binding.json"
        write_binding(
            quiet_binding, quiet_db, quiet_settings, quiet_run, ALL_DESKTOPS
        )
        quiet_adapter = ("world-adapter", "--binding", str(quiet_binding))
        with mcp(BINARY, *quiet_adapter) as (call, _):
            empty_args = dict(SELECTION, report_empty_window=True)
            empty_capacity = query(call, SHIFT, empty_args)
            require(
                empty_capacity.get("code") == "NO_DATA_IN_WINDOW",
                empty_capacity,
            )
            samples["shift_capacity"]["empty"] = {
                "operation": SHIFT,
                "arguments": empty_args,
                "ok": False,
                "code": empty_capacity.get("code"),
            }

        missing = json.loads(json.dumps(definition))
        missing["scenario_id"] = "wa-five-domain-no-rework"
        missing["manufacturing"]["automatic_inspection"].pop("quality_facts")
        missing_binding = build_run(root, "no-rework", missing, MINUTES)
        missing_adapter = ("world-adapter", "--binding", str(missing_binding))
        with mcp(BINARY, *missing_adapter) as (call, _):
            operations = card_operations(call)
            require(operations[QUALITY]["status"] == "enabled", operations)
            check_descriptor(operations[QUALITY])
            quality = quality_read(call)
            rework = quality["rework"]
            require(rework["coverage"] == "REWORK_FACTS_UNAVAILABLE", rework)
            require(
                rework["quantity"] is None and rework["attempts"] is None,
                rework,
            )
            samples["quality_overview"]["missing_evidence"] = {
                "operation": QUALITY,
                "ok": True,
                "rework": redact(rework),
            }

        zero = json.loads(json.dumps(definition))
        zero["scenario_id"] = "wa-five-domain-zero-rework"
        zero["manufacturing"]["automatic_inspection"].pop("reject_every")
        zero_binding = build_run(root, "zero-rework", zero, MINUTES)
        zero_adapter = ("world-adapter", "--binding", str(zero_binding))
        with mcp(BINARY, *zero_adapter) as (call, _):
            quality = quality_read(call)
            rework = quality["rework"]
            require(
                rework["coverage"] == "AUTOMATIC_FINAL_INSPECTION", quality
            )
            require(rework["attempts"] == 0, quality)
            require(rework["quantity"] == 0, quality)
            samples["quality_overview"]["measured_zero"] = {
                "operation": QUALITY,
                "ok": True,
                "rework": redact(rework),
            }

        positive_binding = json.loads(positive.read_text())
        mes = positive_binding["mes"]
        lean_off = dict(ALL_DESKTOPS)
        lean_off["lean"] = False
        denied = root / "no-lean.json"
        write_binding(
            denied,
            Path(mes["db"]),
            Path(mes["settings"]),
            mes["run"],
            lean_off,
        )
        denied_adapter = ("world-adapter", "--binding", str(denied))
        with mcp(BINARY, *denied_adapter) as (call, _):
            operations = card_operations(call)
            lean = operations["mes.lean.read_overview"]
            require(lean["status"] == "not_connected", lean)
            require(lean.get("reason") == "source_lacks_capability", lean)
            check_descriptor(lean)
            response = query(call, "mes.lean.read_overview", {})
            require(response.get("code") == "UNSUPPORTED_CAPABILITY", response)

        quality_off = dict(ALL_DESKTOPS)
        quality_off["quality"] = False
        denied_quality = root / "no-quality.json"
        write_binding(
            denied_quality,
            Path(mes["db"]),
            Path(mes["settings"]),
            mes["run"],
            quality_off,
        )
        quality_adapter = ("world-adapter", "--binding", str(denied_quality))
        with mcp(BINARY, *quality_adapter) as (call, _):
            operations = card_operations(call)
            overview = operations[QUALITY]
            require(overview["status"] == "not_connected", overview)
            response = query(call, QUALITY, {"from_minute": 0})
            require(response.get("code") == "UNSUPPORTED_CAPABILITY", response)
            samples["quality_overview"]["rejected"] = {
                "operation": QUALITY,
                "status": overview["status"],
                "reason": overview["reason"],
                "direct_call": response.get("code"),
            }

        if write_samples:
            text = json.dumps(samples, ensure_ascii=False, indent=2) + "\n"
            SAMPLE_PATH.write_text(text)
        elif SAMPLE_PATH.exists():
            saved = json.loads(SAMPLE_PATH.read_text())
            require(saved["contract"] == CONTRACT, saved)
            missing_qty = saved["quality_overview"]["missing_evidence"]
            require(missing_qty["rework"]["quantity"] is None, saved)
            zero_saved = saved["quality_overview"]["measured_zero"]["rework"]
            require(zero_saved["attempts"] == 0, saved)
            require(saved["shift_capacity"]["rejected"]["ok"] is False, saved)
            empty_code = saved["shift_capacity"]["empty"]["code"]
            require(empty_code == "NO_DATA_IN_WINDOW", saved)
            missing_code = saved["shift_capacity"]["missing_evidence"]["code"]
            require(missing_code == "WORLD_UNAVAILABLE", saved)
            require(saved["quality_overview"]["empty"]["items"] == [], saved)
        print(json.dumps(
            {"ok": True, "operations": 19, "contract": CONTRACT},
            ensure_ascii=False,
        ))
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
