#!/usr/bin/env python3
"""Generate, register, advance, bind and verify the five-domain W-A template."""

import argparse
from datetime import datetime
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from run_weekly_des import ROOT, mcp, require, save_json, successful

BINARY = ROOT / "target/debug/mom-mcp"
TEMPLATE = ROOT / "fixtures/wa-five-domain.json"
SCENARIO = "wa-five-domain"
START = "2026-03-08T08:00:00Z"
SEED = 7
MINUTES = 36
ALL_DESKTOPS = {
    "equipment": True,
    "quality": True,
    "warehouse": True,
    "planning": True,
    "lean": True,
}
OPERATIONS = [
    ("mes.equipment.read_overview", {"from_minute": 0}, "groups"),
    ("mes.equipment.read_state_intervals", {"from_minute": 0}, "items"),
    ("mes.quality.read_overview", {"from_minute": 0}, "rework"),
    ("mes.quality.read_cohort", {"from_minute": 0}, "committed_minute"),
    ("mes.quality.read_disposition_queue", {}, "items"),
    ("mes.quality.read_observation", None, "items"),
    ("mes.quality.read_batch_impact", {}, "items"),
    ("mes.warehouse.read_overview", {}, "summary_by_unit"),
    ("mes.warehouse.read_stock_position", {}, "items"),
    ("mes.warehouse.read_inventory_window", {"from_minute": 0}, "items"),
    ("mes.warehouse.read_material_readiness", None, "items"),
    ("mes.warehouse.read_inventory_cycle_count", {}, "items"),
    ("mes.planning.read_overview", {}, "delivery"),
    ("mes.planning.read_orders", {"view": "work_in_process"}, "items"),
    ("mes.planning.read_changes", None, "items"),
    ("mes.production.read_trend", {"after_minute": 0}, "trend"),
    ("mes.lean.read_overview", {}, "waiting"),
    ("mes.lean.read_work_order_flow", None, "flow"),
]


def template():
    return json.loads(TEMPLATE.read_text())


def configure_site(binary, settings, definition):
    centers = [
        {"work_center": center["id"], "active": True}
        for center in definition["production_flow"]["work_centers"]
    ]
    shifts = [
        {
            "shift_id": f"SHIFT-{index}",
            "work_center": center["work_center"],
            "start_local": "00:00",
            "end_local": "23:59",
        }
        for index, center in enumerate(centers)
    ]
    with mcp(
        binary,
        "settings-stdio",
        "--site",
        "SITE-A",
        "--draft-tools",
        "--activation-actor",
        "planner",
        "--db",
        str(settings),
    ) as (call, _):
        successful(
            call,
            "create_mes_settings_draft",
            draft_id="FIVE-DOMAIN",
            base_version=1,
            idempotency_key="draft",
            work_centers=centers,
            shifts=shifts,
        )
        preview = successful(call, "preview_mes_settings_draft", draft_id="FIVE-DOMAIN")
        successful(
            call,
            "activate_mes_settings_draft",
            draft_id="FIVE-DOMAIN",
            idempotency_key="activate",
            reason="Five-domain template verification",
            candidate_fingerprint=preview["candidate_fingerprint"],
        )


def prepare(binary, output, definition):
    output.mkdir(parents=True, exist_ok=False)
    scenario = output / "scenario.json"
    save_json(scenario, definition)
    database = output / "runs.sqlite"
    settings = output / "settings.sqlite"
    subprocess.run(
        [str(binary), "register-scenario", "--db", str(database), "--file", str(scenario)],
        check=True,
    )
    configure_site(binary, settings, definition)
    return database, settings


def advance(binary, database, settings, scenario_id, minutes):
    scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        str(settings),
        "--production-start",
        START,
    ]
    with mcp(binary, "stdio", "--db", str(database), "--world-execute", *scope) as (call, _):
        base = successful(call, "open_scenario", scenario_id=scenario_id, version=1)["run_id"]
        run = successful(
            call, "open_from_base", run_id=base, seed=SEED, idempotency_key="five-domain"
        )["run_id"]
        created = call(
            "call_tool",
            run_id=run,
            name="create_item",
            authorization_ref="five-domain-product",
            arguments={
                "item_id": "FRAME",
                "base_unit": "each",
                "expected_cursor": 0,
                "idempotency_key": "product",
            },
        )
        require(created.get("ok") is True, created)
        for minute in range(1, minutes + 1):
            receipt = successful(call, "advance_to", run_id=run, target_minute=minute)
            require(receipt["committed_minute"] == minute, receipt)
        status = successful(call, "get_run", run_id=run)
        snapshot = successful(
            call,
            "save_snapshot",
            run_id=run,
            idempotency_key="five-domain-snapshot",
            expected_committed_minute=minutes,
            expected_event_cursor=status["event_cursor"],
            expected_business_cursor=status["cursor"],
        )
        restored = successful(
            call,
            "open_from_snapshot",
            snapshot_id=snapshot["snapshot_id"],
            idempotency_key="five-domain-restore",
        )
        require(restored["run_id"] != run, restored)
        return run, restored["run_id"]


def write_binding(path, database, settings, run, desktops):
    save_json(
        path,
        {
            "mes": {
                "kind": "run",
                "instance": "five-domain",
                "db": str(database),
                "run": run,
                "site": "SITE-A",
                "settings": str(settings),
                "desktops": desktops,
            }
        },
    )


def query(call, operation, arguments):
    return call("world.query", operation=operation, arguments=arguments)


def enabled_ids(card):
    return {
        item["id"]
        for item in card["capabilities"]["operations"]
        if item.get("status") == "enabled"
    }


def read_matrix(binary, binding, expect_wip):
    with mcp(binary, "world-adapter", "--binding", str(binding)) as (call, _):
        card = successful(call, "world.describe")
        enabled = enabled_ids(card)
        missing = [operation for operation, _, _ in OPERATIONS if operation not in enabled]
        require(not missing, ("desktop operations missing", missing))
        wip = successful(
            call, "world.query", operation="mes.planning.read_orders", arguments={"view": "work_in_process"}
        )
        orders = wip["items"]
        if expect_wip:
            require(orders, "expected in-process work orders")
        order = orders[0]["work_order"] if orders else None
        evidence = {}
        for operation, arguments, field in OPERATIONS:
            args = dict(arguments or {})
            if arguments is None:
                require(order, ("order required", operation))
                args = {"work_order": order}
            response = query(call, operation, args)
            require(response.get("ok") is True, (operation, response))
            data = response["data"]
            require(field in data, (operation, field, data))
            require(response.get("time_base") == "rfc3339", (operation, response.get("time_base")))
            evidence[operation] = data
        quality = evidence["mes.quality.read_overview"]
        rework = quality["rework"]
        require(rework["coverage"] == "AUTOMATIC_FINAL_INSPECTION", rework)
        require(rework["attempts"] and rework["attempts"] > 0, rework)
        require(rework["quantity"] and rework["quantity"] > 0, rework)
        window = evidence["mes.warehouse.read_inventory_window"]["items"]
        require(window, "inventory window is empty")
        require(
            any(
                row["window"]["received"] not in (None, "0")
                or row["window"]["issued"] not in (None, "0")
                for row in window
            ),
            window,
        )
        require(all(row["window"]["book_variance"] == "0" for row in window), window)
        counts = evidence["mes.warehouse.read_inventory_cycle_count"]["items"]
        require(counts and counts[0]["count_id"] == "RAW-COUNT", counts)
        flow = evidence["mes.lean.read_work_order_flow"]["flow"]
        require(flow.get("segments"), "work-order flow is empty")
        require(flow.get("by_activity_minutes"), "work-order stage minutes are missing")
        capacity = successful(
            call,
            "world.query",
            operation="mes.production.read_shift_capacity_snapshot",
            arguments={"line": "LINE-A", "shift": "SHIFT-0", "local_date": "2026-03-08"},
        )
        require(capacity["product"]["unit"] == "each", capacity)
        overview = evidence["mes.planning.read_overview"]
        delivered = overview.get("delivery") or {}
        require(delivered, "planning overview has no delivery evidence")
        return {
            "rework": rework,
            "cycle_count": counts[0],
            "flow": flow,
            "capacity_unit": capacity["product"]["unit"],
            "wip": order,
        }


def check_knowledge(binary, binding):
    """Confirmed knowledge is opt-in, and an import is readable without a restart."""
    operation = "mes.knowledge.read_confirmed"
    with mcp(binary, "world-adapter", "--binding", str(binding)) as (call, _):
        card = successful(call, "world.describe")["capabilities"]
        require(operation not in [op["id"] for op in card["operations"]], "knowledge must be opt-in")
        require(call("world.query", operation=operation, arguments={})["ok"] is False, "hidden operation answered")
    enabled = json.loads(binding.read_text())
    enabled["mes"]["knowledge"] = str(binding.with_name("knowledge.json"))
    path, exported = binding.with_name("with-knowledge.json"), binding.with_name("exported.json")
    save_json(path, enabled)
    script = [sys.executable, "-B", str(ROOT / "scripts/confirmed_knowledge.py"), "--binding", str(path)]

    def bring(*items):
        save_json(exported, {"format": "agentpod-knowledge", "version": 1, "items": list(items)})
        subprocess.run([*script, "import", "--file", str(exported)], check=True, stdout=subprocess.DEVNULL)

    bring()
    with mcp(binary, "world-adapter", "--binding", str(path)) as (call, _):
        card = successful(call, "world.describe")["capabilities"]
        require(operation in [op["id"] for op in card["operations"] if op["status"] == "enabled"], "not published")
        require(call("world.query", operation=operation, arguments={})["data"] == {"items": []}, "expected no items")
        bring({"id": "k-1", "kind": "metric", "title": "良品率", "content": "返工件不算良品", "scope": "全厂",
               "confirmedAt": "2026-12-25T08:00:00.000Z"})
        answered = call("world.query", operation=operation, arguments={})
        require([item["content"] for item in answered["data"]["items"]] == ["返工件不算良品"], answered)
        require(call("world.query", operation=operation, arguments={"x": 1})["code"] == "INVALID_ARGUMENT", "arguments")
        subprocess.run([*script, "remove", "--id", "k-1"], check=True)
        require(call("world.query", operation=operation, arguments={})["data"] == {"items": []}, "still published")


def check_customer_files(binary, binding):
    """A customer table is published beside the source, linked to its numbers and fit for a pack."""
    operation = "mes.customer_file.stops"
    enabled = json.loads(binding.read_text())
    enabled["mes"].update(customer_files=str(binding.with_name("customer-files.json")), evidence=True)
    path, table, about = (binding.with_name(name) for name in ("with-files.json", "stops.csv", "stops.json"))
    save_json(path, enabled)
    rows = [f"5AX-01,2026-03-08 00:{n % 60:02},{n}" for n in range(130)]
    table.write_text("\n".join(["设备,开始,分钟", "老五轴,2026-03-08 00:10,7", "X-9,2026-03-08 00:11,3", *rows, "合计,,99"]))
    save_json(about, {"id": "stops", "label": "停机记录", "exported_at": "2026-03-09T08:00:00-07:00", "utc_offset": "-08:00", "columns": {
        "设备": {"name": "equipment_id", "type": "string", "meaning": "设备编号", "object": "equipment", "aliases": {"老五轴": "5AX-02"}},
        "开始": {"name": "started_at", "type": "datetime", "meaning": "开始时间"},
        "分钟": {"name": "minutes", "type": "number", "unit": "分钟", "meaning": "停机时长"}}})
    script = [sys.executable, "-B", str(ROOT / "scripts/customer_files.py"), "--binding", str(path), "--binary", str(binary)]
    subprocess.run([*script, "import", "--file", str(table), "--description", str(about)], check=True, stdout=subprocess.DEVNULL)
    with mcp(binary, "world-adapter", "--binding", str(path)) as (call, _):
        card = successful(call, "world.describe")["capabilities"]
        require(operation in card["evidence"]["operations"], card["evidence"])
        pack = call("world.prepare_evidence", items=[{"key": "f", "operation": operation, "arguments": {}}])
        found = pack["items"][0]
        require(found["usable"] == "limited" and found["collections"] == [{"path": "items", "count": 132}], found)
        require(found["cleaning"] == [{"rule": "drop_total_rows", "path": "items", "removed": 1}], found)
        require(found["mapping"]["unmapped"] == [{"field": "items.equipment_id", "values": ["X-9"]}], found)
        require(found["checks"] == [{"code": "UNMAPPED_VALUES", "path": "items.equipment_id", "count": 1, "total": 132}], found)
        page = call("world.read_evidence", pack_id=pack["pack_id"], evidence_id=found["evidence_id"], path="items", limit=1)
        require(page["rows"] == [{"equipment_id": "5AX-02", "started_at": "2026-03-08T00:10:00-08:00", "minutes": 7}], page)
        summary = call("world.read_evidence", pack_id=pack["pack_id"], evidence_id=found["evidence_id"])["data"]
        require(summary["source_kind"] == "customer_file" and summary["exported_at"].startswith("2026-03-09"), summary)


def check_evidence(binary, binding):
    """Evidence packs must return exactly the rows the ordinary query returns."""
    enabled = json.loads(binding.read_text())
    enabled["mes"]["evidence"] = True
    enabled["mes"]["alignment"] = str(binding.with_name("alignment.json"))
    path = binding.with_name("evidence.json")
    save_json(path, enabled)
    # Packs carry what the query published, so this check names instants, not minutes.
    operation, arguments = "mes.equipment.read_state_intervals", {"from": START}
    script = [sys.executable, "-B", str(ROOT / "scripts/evidence_alignment.py"),
              "--binding", str(path), "--binary", str(binary)]
    listed = json.loads(subprocess.check_output([*script, "list"]))
    require(listed["records"] == [] and "items.state" in listed["fields"][operation], listed)
    with mcp(binary, "world-adapter", "--binding", str(path)) as (call, exchange):
        tools = {tool["name"]: tool for tool in exchange("tools/list", {})["tools"]}
        for name in ("world.prepare_evidence", "world.read_evidence"):
            require(tools[name]["annotations"]["readOnlyHint"] is True, tools[name])
        card = successful(call, "world.describe")["capabilities"]
        require(card["source"]["instance"], card["source"])
        others = {
            "mes.planning.read_orders": {"view": "all"},
            "mes.warehouse.read_inventory_window": {"from": START},
        }
        require(set(card["evidence"]["operations"]) == {operation, *others}, card["evidence"])

        items = [
            {"key": "stops", "operation": operation, "arguments": arguments},
            {"key": "orders", "operation": "mes.lean.read_overview", "arguments": {}},
        ]

        def published(operation, arguments):
            response = query(call, operation, arguments)
            require(response.get("ok") is True, (operation, response))
            return response["published"]

        before = published(operation, arguments)
        pack = call("world.prepare_evidence", items=items)
        require(pack["ok"] is True, pack)
        stops, orders = pack["items"]
        require(orders == {"key": "orders", "usable": "no", "code": "UNSUPPORTED_CAPABILITY"}, orders)
        require(stops["usable"] in ("yes", "limited"), stops)
        require(stops["time_base"] == "rfc3339" and "time_context" in stops, stops)
        again = call("world.prepare_evidence", items=items[:1])
        require(again["items"][0]["digest"] == stops["digest"], (stops, again))
        require(stops["alignment"] == [{"field": "items.state", "status": "unconfirmed"}], stops)

        # A confirmation counts for the next pack without restarting the service.
        subprocess.run([*script, "record", "--record", "stop-time", "--operation", operation,
                        "--field", "items.state", "--metric", "停机时长", "--definition", "只算故障和维修",
                        "--status", "confirmed", "--by", "FDE-7"], check=True, stdout=subprocess.DEVNULL)
        aligned = call("world.prepare_evidence", items=items[:1])["items"][0]["alignment"]
        require([row["status"] for row in aligned] == ["confirmed"], aligned)
        require("FDE-7" not in json.dumps(aligned), "the confirming person was exposed")

        for other, query_arguments in others.items():
            pack_of = call("world.prepare_evidence", items=[
                {"key": "x", "operation": other, "arguments": query_arguments}])
            found = pack_of["items"][0]
            require(found["usable"] in ("yes", "limited") and found["mapping"]["unmapped"] == [], found)
            page = call("world.read_evidence", pack_id=pack_of["pack_id"],
                        evidence_id=found["evidence_id"], path="items")
            plain = published(other, query_arguments)
            require(plain["next_offset"] is None and page["rows"] == plain["items"], (other, found))

        numbers = {"pack_id": pack["pack_id"], "evidence_id": stops["evidence_id"]}
        rows, offset = [], 0
        while offset is not None:
            page = call("world.read_evidence", **numbers, path="items", offset=offset, limit=3)
            require(page["ok"] is True and page["digest"] == stops["digest"], page)
            rows += page["rows"]
            offset = page["next_offset"]
        require(len(rows) == page["total"] == stops["collections"][0]["count"], stops)
        direct, cursor = list(before["items"]), before["next_cursor"]
        while cursor:
            more = published(operation, {**arguments, "cursor": cursor})
            direct, cursor = direct + more["items"], more["next_cursor"]
        require(rows == direct, "evidence rows differ from the ordinary query")
        summary = call("world.read_evidence", **numbers)
        require("items" not in summary["data"] and datetime.fromisoformat(summary["data"]["from"]) == datetime.fromisoformat(START), summary)
        after = published(operation, arguments)
        require(after["event_cursor"] == before["event_cursor"], "reading evidence moved the run")
        run = enabled["mes"]["run"]
        require(run not in json.dumps([pack, summary, rows]), "internal run number was exposed")

    # A new process holds nothing, and answers like it does for a number that never existed.
    with mcp(binary, "world-adapter", "--binding", str(path)) as (call, _):
        lost = call("world.read_evidence", **numbers)
        never = call("world.read_evidence", pack_id="none", evidence_id="E1")
        require(lost == never and lost["code"] == "EVIDENCE_EXPIRED", (lost, never))
    return {"rows": len(rows), "usable": stops["usable"], "checks": stops["checks"]}


def expect_disconnected(binary, binding, operations):
    with mcp(binary, "world-adapter", "--binding", str(binding)) as (call, _):
        card = successful(call, "world.describe")
        by_id = {item["id"]: item for item in card["capabilities"]["operations"]}
        for operation in operations:
            item = by_id[operation]
            require(item["status"] == "not_connected", item)
            require(item.get("reason") == "source_lacks_capability", item)
            response = query(call, operation, {})
            require(response.get("ok") is False, (operation, response))
            require(response.get("code") == "UNSUPPORTED_CAPABILITY", response)


def prepare_publication(binary, output, minutes=MINUTES):
    """Build and check a complete run for publication. Does not start, stop or publish anything.

    The work happens in a sibling directory and is renamed at the end, so an
    interrupted attempt never leaves a directory that looks ready to publish.
    """
    require(not output.exists(), ("output already exists; choose a new directory", str(output)))
    staging = output.with_name(output.name + ".partial")
    require(not staging.exists(), ("earlier attempt left files; inspect and remove them", str(staging)))
    database, settings = prepare(binary, staging, template())
    run, _ = advance(binary, database, settings, SCENARIO, minutes)
    # Check with the staged paths first, then write the binding with the final ones.
    binding = staging / "mes.json"
    write_binding(binding, database, settings, run, ALL_DESKTOPS)
    read_matrix(binary, binding, expect_wip=True)
    staging.rename(output)
    binding = output / "mes.json"
    write_binding(binding, output / database.name, output / settings.name, run, ALL_DESKTOPS)
    with mcp(binary, "world-adapter", "--binding", str(binding)) as (call, _):
        operations = successful(call, "world.describe")["capabilities"]["operations"]
    closed = [item["id"] for item in operations if item.get("status") != "enabled"]
    require(not closed, ("operations not connected", closed))
    return {
        "ok": True,
        "run_id": run,
        "committed_minute": minutes,
        "enabled_operations": len(operations),
        "binding": str(binding),
        "arguments": ["world-adapter", "--binding", str(binding)],
        "published": False,
    }


def is_temporary(path):
    """Published data must outlive a reboot, so system temporary directories are refused."""
    roots = {Path(p).resolve() for p in (tempfile.gettempdir(), "/tmp", "/var/tmp", "/var/folders")}
    return any(root == path or root in path.parents for root in roots)


def verify(binary, keep):
    root = Path(keep) if keep else Path(tempfile.mkdtemp(prefix="mom-five-domain-"))
    if keep:
        if root.exists():
            shutil.rmtree(root)
        root.mkdir(parents=True)
    try:
        definition = template()
        positive = root / "positive"
        database, settings = prepare(binary, positive, definition)
        run, restored = advance(binary, database, settings, definition["scenario_id"], MINUTES)
        binding = positive / "binding.json"
        write_binding(binding, database, settings, run, ALL_DESKTOPS)
        evidence = read_matrix(binary, binding, expect_wip=True)
        prepared_evidence = check_evidence(binary, binding)
        check_knowledge(binary, binding)
        check_customer_files(binary, binding)
        restored_binding = positive / "restored.json"
        write_binding(restored_binding, database, settings, restored, ALL_DESKTOPS)
        restored_evidence = read_matrix(binary, restored_binding, expect_wip=True)
        with mcp(
            binary,
            "stdio",
            "--db",
            str(database),
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            str(settings),
            "--production-start",
            START,
        ) as (call, _):
            orders = call("call_tool", run_id=run, name="list_work_orders", arguments={})
            require(
                any(row["status"] == "complete" for row in orders.get("orders", [])),
                orders,
            )
        require(evidence["rework"] == restored_evidence["rework"], (evidence, restored_evidence))
        require(
            evidence["cycle_count"] == restored_evidence["cycle_count"],
            (evidence["cycle_count"], restored_evidence["cycle_count"]),
        )

        lean_off = json.loads(json.dumps(definition))
        lean_off["scenario_id"] = "wa-five-domain-no-stages"
        lean_off["work_order_stages"] = False
        lean_dir = root / "no-stages"
        lean_db, lean_settings = prepare(binary, lean_dir, lean_off)
        lean_run, _ = advance(binary, lean_db, lean_settings, lean_off["scenario_id"], MINUTES)
        lean_binding = lean_dir / "binding.json"
        write_binding(lean_binding, lean_db, lean_settings, lean_run, ALL_DESKTOPS)
        expect_disconnected(
            binary,
            lean_binding,
            ["mes.lean.read_overview", "mes.lean.read_work_order_flow"],
        )

        warehouse_off = json.loads(json.dumps(definition))
        warehouse_off["scenario_id"] = "wa-five-domain-no-warehouse"
        warehouse_off.pop("warehouse_plan")
        warehouse_dir = root / "no-warehouse"
        warehouse_db, warehouse_settings = prepare(binary, warehouse_dir, warehouse_off)
        warehouse_run, _ = advance(
            binary, warehouse_db, warehouse_settings, warehouse_off["scenario_id"], MINUTES
        )
        warehouse_binding = warehouse_dir / "binding.json"
        write_binding(
            warehouse_binding, warehouse_db, warehouse_settings, warehouse_run, ALL_DESKTOPS
        )
        expect_disconnected(
            binary,
            warehouse_binding,
            [
                "mes.warehouse.read_overview",
                "mes.warehouse.read_stock_position",
                "mes.warehouse.read_inventory_window",
                "mes.warehouse.read_material_readiness",
                "mes.warehouse.read_inventory_cycle_count",
            ],
        )

        rework_off = json.loads(json.dumps(definition))
        rework_off["scenario_id"] = "wa-five-domain-no-rework"
        rework_off["manufacturing"]["automatic_inspection"].pop("quality_facts")
        rework_dir = root / "no-rework"
        rework_db, rework_settings = prepare(binary, rework_dir, rework_off)
        rework_run, _ = advance(
            binary, rework_db, rework_settings, rework_off["scenario_id"], MINUTES
        )
        rework_binding = rework_dir / "binding.json"
        write_binding(rework_binding, rework_db, rework_settings, rework_run, ALL_DESKTOPS)
        with mcp(binary, "world-adapter", "--binding", str(rework_binding)) as (call, _):
            quality = successful(
                call,
                "world.query",
                operation="mes.quality.read_overview",
                arguments={"from_minute": 0},
            )
            rework = quality["rework"]
            require(rework["coverage"] == "REWORK_FACTS_UNAVAILABLE", rework)
            require(rework["quantity"] is None and rework["attempts"] is None, rework)
            require(rework["occupation_minutes"] is None, rework)

        auth_binding = positive / "no-lean-auth.json"
        desktops = dict(ALL_DESKTOPS)
        desktops["lean"] = False
        write_binding(auth_binding, database, settings, run, desktops)
        expect_disconnected(
            binary,
            auth_binding,
            ["mes.lean.read_overview", "mes.lean.read_work_order_flow"],
        )

        published = root / "publication"
        prepared = prepare_publication(binary, published)
        require(prepared["enabled_operations"] >= len(OPERATIONS), prepared)
        require(not (root / "publication.partial").exists(), "staging directory was left behind")
        before = (published / "mes.json").read_bytes()
        try:
            prepare_publication(binary, published)
        except Exception as error:
            require("already exists" in str(error), error)
        else:
            raise RuntimeError("an existing publication directory was overwritten")
        require((published / "mes.json").read_bytes() == before, "existing binding changed")
        require(is_temporary(Path("/tmp/x").resolve()), "temporary directory accepted")
        print(
            json.dumps(
                {
                    "ok": True,
                    "minutes": MINUTES,
                    "rework_attempts": evidence["rework"]["attempts"],
                    "wip": evidence["wip"],
                    "evidence_pack": prepared_evidence,
                    "local_simulation": True,
                    "deployment_verified": False,
                },
                ensure_ascii=False,
            )
        )
    finally:
        if not keep:
            shutil.rmtree(root, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["generate", "register", "advance", "bind", "prepare", "verify"])
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--database", type=Path)
    parser.add_argument("--settings", type=Path)
    parser.add_argument("--run")
    parser.add_argument("--minutes", type=int, default=MINUTES)
    args = parser.parse_args()
    binary = args.binary.resolve()
    if args.command == "generate":
        require(args.output is not None, "--output is required")
        args.output.write_text(TEMPLATE.read_text())
        print(args.output)
        return
    if args.command == "register":
        require(
            args.database is not None and args.settings is not None and args.output is not None,
            "--database, --settings and --output",
        )
        definition = template()
        save_json(args.output, definition)
        subprocess.run(
            [str(binary), "register-scenario", "--db", str(args.database), "--file", str(args.output)],
            check=True,
        )
        configure_site(binary, args.settings, definition)
        print(args.database)
        return
    if args.command == "advance":
        require(args.database and args.settings, "--database and --settings")
        if not args.settings.exists():
            configure_site(binary, args.settings, template())
        run, restored = advance(
            binary, args.database, args.settings, SCENARIO, args.minutes
        )
        print(json.dumps({"run_id": run, "restored_run_id": restored}))
        return
    if args.command == "bind":
        require(args.output and args.database and args.settings and args.run, "bind needs paths and --run")
        write_binding(args.output, args.database.resolve(), args.settings.resolve(), args.run, ALL_DESKTOPS)
        print(args.output)
        return
    if args.command == "prepare":
        require(args.output is not None, "--output is required")
        output = args.output.expanduser().resolve()
        require(not is_temporary(output), ("choose a persistent directory", str(output)))
        print(json.dumps(prepare_publication(binary, output, args.minutes), ensure_ascii=False))
        return
    verify(binary, args.output)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
