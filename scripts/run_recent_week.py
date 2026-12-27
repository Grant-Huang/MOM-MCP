#!/usr/bin/env python3
"""Generate a run that ends now, so desktops have recent data to analyse.

prepare  build N days of five-domain W-A data ending at the current hour (20 to 50 minutes for 7 days)
extend   move an existing run forward while the source and its desktops keep serving it
verify   short fixed-start run: a machine fails, maintenance is requested, and it returns to production

Machines never recover on their own. A supervisor connection reads the stop event and
requests maintenance, which is why this is a driver and not only a scenario file.
Everything stays local: nothing here starts, stops or publishes a source.
"""

import argparse
import json
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

from run_five_domain_template import is_temporary, query, template
from run_weekly_des import ROOT, mcp, require, save_json, successful

BINARY = ROOT / "target/debug/mom-mcp"
SCENARIO = "wa-recent-week"
SITE = "SITE-A"
SITE_ZONE = ZoneInfo("America/Vancouver")
SEED = 43
DAY = 1440
# Pieces each daily raw-material count finds against the book: mostly none or a few. Day six is
# short by one order's batch of ten, as if one issue had not been posted, so there is a
# difference worth tracing.
COUNT_VARIANCES = ["0", "-1", "0", "2", "0", "-10", "0"]
ITEMS = ["WA-RAW", "WA-PART", "WA-HOUSING", "WA-TOOL", "WA-BEARING", "WA-PACK"]
# Supplier deliveries post only against an active item revision.
PURCHASED = ["WA-TOOL", "WA-BEARING", "WA-PACK"]
SHIFTS = [("A", "06:00", "14:00"), ("B", "14:00", "22:00")]
# Every read group the binding can open; the shift list shares the shift_attainment switch.
READS = {
    name: True
    for name in (
        "equipment quality warehouse planning lean lean_value_stream shift_attainment "
        "equipment_losses quality_yield inventory_operations quality_measurements "
        "process_series lot_genealogy quality_spc energy_efficiency"
    ).split()
}


def normal(mean, deviation, minimum):
    return {
        "distribution": "truncated_normal",
        "mean_minutes": mean,
        "standard_deviation_minutes": deviation,
        "min_minutes": minimum,
    }


def daily(days, begin, end, **extra):
    return [{"from_minute": k * DAY + begin, "to_minute": k * DAY + end, **extra} for k in range(days)]


def purchase(item, quantity, every, minute, days, supplier, lead, first, delay, defective, cost):
    return {
        "item_id": item, "quantity": str(quantity), "unit": "each", "location": "RAW-02",
        "first_day": 0, "last_day": days - 1, "every_days": every, "minute_of_day": minute,
        "purchase": {
            "supplier": supplier, "lead_minutes": lead, "first_each": first,
            "balance_delay": delay, "defective_each": defective, "unit_cost_minor": cost,
        },
    }


def usage(item, quantity, every, minute, days, cost_center):
    return {
        "item_id": item, "quantity": str(quantity), "unit": "each", "location": "RAW-02", "cost_center": cost_center,
        "first_day": 0, "last_day": days - 1, "every_days": every, "minute_of_day": minute,
    }


def definition(start, days):
    """The five-domain fixture with a week of losses, defects, receipts, counts and shift plans."""
    d = template()
    d.update(scenario_id=SCENARIO, title="W-A · 近期五域运营", model_parameters={"alarm_enabled": False})
    mills = [x for x in d["production_flow"]["devices"] if x["work_center"] == "WA-VMC"]
    for mill in mills:
        mill["equipment_type"] = "vertical_mill"
    mills = [mill["id"] for mill in mills]

    plant = d["manufacturing"]
    plant.update(
        initial_stock=3400, raw_receipt_quantity=200,
        machining_duration_minutes=135, assembly_duration_minutes=9,
        # Lots move by cart: far to assembly, next door to inspection.
        handling={"to_assembly_minutes": 12, "to_inspection_minutes": 4},
        # Two families on one route: about a third of the orders are housings with a longer assembly.
        product_mix={
            "products": {
                "WA-PART": {"family": "SHAFT"},
                "WA-HOUSING": {"family": "HOUSING", "assembly_duration_minutes": 24},
            },
            "sequence": ["WA-PART", "WA-PART", "WA-HOUSING"],
        },
    )
    plant["automatic_inspection"].update(
        duration_minutes=6, reject_every=9,
        quality_facts={
            "rework_minutes": 25, "scrap_every": 4,
            "sampling_v1": {
                "seed": 42, "disturbed_start": False, "calibrated": True, "missing_trial": False,
                "recurring_causes": [
                    {"characteristic": "width", "first": 4, "every": 11, "shift_um": 30},
                    {"characteristic": "diameter", "first": 9, "every": 17, "shift_um": -30},
                    {"characteristic": "depth", "first": 15, "every": 37, "shift_um": 30},
                ],
            },
            # A simulated dictionary. A scratch is cosmetic and does not depend on any dimension.
            "defect_phenomena": {
                "version": "SIM-1",
                "codes": {"OUT_OF_TOLERANCE": "尺寸超差", "BURR": "毛刺", "SCRATCH": "划伤"},
                "observed": [
                    {"code": "OUT_OF_TOLERANCE", "characteristic": "diameter"},
                    {"code": "OUT_OF_TOLERANCE", "characteristic": "depth"},
                    {"code": "BURR", "characteristic": "width"},
                    {"code": "SCRATCH", "first": 3, "every": 13},
                ],
            },
        },
    )
    plant["flow_evidence"] = {
        "version": 1, "promise_lead_minutes": 420,
        "fulfillment": {"dispatch_minutes": 30, "transit_minutes": 240},
        "losses": {
            "VMC-03": daily(days, 300, 318, kind="short_stop"),
            "VMC-05": daily(days, 500, 560, kind="speed_loss"),
        },
    }
    d["event_rules"] = [
        {"event": "work_order_arrival", "delay": normal(35, 7, 16)},
        {"event": "receipt_arrival", "delay": normal(720, 90, 480)},
    ]

    devices = {
        mill: {
            "component": {
                "id": f"SPINDLE-{i + 1:02d}", "wear_life_minutes": 2600 + i * 350,
                "random_failure_delay": normal(3000 + i * 500, 700, 300),
                "repair_delay": normal(55, 15, 15),
            }
        }
        for i, mill in enumerate(mills)
    }
    devices["VMC-02"]["changeovers"] = daily(
        days, 240, 285, from_part="WA-PART", to_part="WA-HOUSING",
        external_minutes=15,  # fetching tools and fixtures: done during the stop, but could be done before it
    )
    d["equipment_facts"] = {"devices": devices, "idle_reasons": True}

    first_date = start.astimezone(SITE_ZONE).date()
    # Staffing is a simulated setting, not a real roster: one anonymous team per shift, two machines each.
    machining = {
        "kind": "machine", "equipment_class": "vertical_mill", "devices": mills,
        "devices_per_person": {"value": 2, "evidence": "SIM-ATTEND-1"},
    }
    team = [{"id": "TEAM-VMC", "headcount": len(mills) // 2, "available": [{"start": 0, "end": 480}]}]
    d["analysis_plan"] = {
        "arrival_due_lead_minutes": [200, 300, 480, 720],
        "standards": [{
            "equipment_class": "vertical_mill", "operation": "machining", "route_version": "route-1",
            "standard_cycle_seconds": 7200, "cycle_quantity": 10, "quantity_unit": "each",
            "standard_source_ref": "VMC-STD-1",
        }],
        "planned_stops": {mill: daily(days, 720, 750) for mill in mills[:4]},
        "preventive_tasks": {
            mill: [{"task_id": f"PM-{mill}", "due_minute": DAY * (i + 1)}] for i, mill in enumerate(mills[:5])
        },
        # One extra date: a run that does not start at local midnight touches days + 1 dates.
        "shift_capacity": [
            {
                "line": "LINE-A", "shift": f"WA-VMC-{name}", "local_date": str(first_date + timedelta(days=k)),
                "product": "WA-PART", "routing_version": "route-1", "demand_quantity": 95,
                "plan_version": "PLAN-1", "processes": [{"id": "machining", "mode": machining}],
                "personnel_pools": team,
            }
            for k in range(days + 1) for name, _, _ in SHIFTS
        ],
    }

    raw = {"item_id": "WA-RAW", "revision": 1, "location": "RAW-01", "unit": "each"}
    d["warehouse_plan"] = {
        "legacy_raw": raw,
        "cycle_counts": [
            {"count_id": f"RAW-COUNT-{k + 1}", "key": raw, "minute": (k + 1) * DAY - 60, "variance": variance}
            for k, variance in enumerate(COUNT_VARIANCES[:days])
        ],
        "item_categories": dict(zip(ITEMS, ["raw", "finished", "finished", "tooling", "component", "packaging"])),
        "quantity_abc": {"a_through": 0.7, "b_through": 0.9},
        # Simulated terms: two days to replenish, give or take half a day, at a 95% cycle service level.
        "stock_policy": {
            "currency": "CNY",
            "items": {
                "WA-RAW": {
                    "unit": "each", "unit_cost_minor": 3600,
                    "replenishment": {
                        "lead_minutes": 2 * DAY, "lead_deviation_minutes": DAY // 2, "service_level_bp": 9500,
                    },
                },
                "WA-PART": {"unit": "each", "unit_cost_minor": 9800},
                "WA-HOUSING": {"unit": "each", "unit_cost_minor": 12600},
                **{
                    item: {
                        "unit": "each", "unit_cost_minor": cost,
                        "replenishment": {"lead_minutes": DAY, "lead_deviation_minutes": 240, "service_level_bp": 9500},
                    }
                    for item, cost in (("WA-TOOL", 4500), ("WA-BEARING", 820), ("WA-PACK", 150))
                },
            },
        },
    }
    packaging = {
        "item_id": "WA-PACK", "quantity": "500", "unit": "each", "location": "RAW-02",
        "first_day": 0, "last_day": days - 1, "every_days": 1, "minute_of_day": 600,
    }
    if days > 4:  # one late and one cancelled delivery, so supply risk has something to show
        packaging["exceptions"] = {"2": {"action": "delay", "delay_minutes": 700}, "4": {"action": "cancel"}}
    d["warehouse_calendar"] = {
        "receipts": {
            "TOOL": purchase("WA-TOOL", 120, 2, 480, days, "SUP-A", 240, 80, 360, 6, 4500),
            "BEARING": purchase("WA-BEARING", 300, 1, 540, days, "SUP-B", 300, 200, 480, 9, 820),
            "PACK": packaging,
        },
        "replenishments": {},
        # Indirect material has no work order: a steady daily draw plus a periodic extra one.
        "consumptions": {
            "TOOL-DAILY": usage("WA-TOOL", 40, 1, 1000, days, "MACHINING"),
            "TOOL-EXTRA": usage("WA-TOOL", 20, 3, 1010, days, "MACHINING"),
            "BEARING-DAILY": usage("WA-BEARING", 220, 1, 1020, days, "ASSEMBLY"),
            "BEARING-EXTRA": usage("WA-BEARING", 60, 2, 1030, days, "ASSEMBLY"),
            "PACK-DAILY": usage("WA-PACK", 360, 1, 1040, days, "SHIPPING"),
            "PACK-EXTRA": usage("WA-PACK", 80, 2, 1050, days, "SHIPPING"),
        },
    }

    points = [
        {
            "id": f"LOAD-{mill}", "equipment_id": mill, "unit": "kW", "running_kw": 18.0 + i,
            "idle_kw": 3.0, "fault_kw": 0.5, "high_limit": 40.0, "hysteresis": 2.0,
        }
        for i, mill in enumerate(mills[:4])
    ]
    d["process_sampling"] = {
        "interval_minutes": 5, "points": points,
        "meters": [{"id": f"M-{p['equipment_id']}", "point_id": p["id"], "parent": None} for p in points],
        "interventions": [
            {"minute": 700, "kind": "missing", "value": None}, {"minute": 1000, "kind": "spike", "value": 52.0},
        ],
    }
    d["capabilities"] += ["request_maintenance", "create_item_revision", "activate_revision"]
    return d


def configure_shifts(binary, settings, d):
    centers = [center["id"] for center in d["production_flow"]["work_centers"]]
    with mcp(
        binary, "settings-stdio", "--site", SITE, "--draft-tools",
        "--activation-actor", "planner", "--db", str(settings),
    ) as (call, _):
        successful(
            call, "create_mes_settings_draft", draft_id="RECENT", base_version=1, idempotency_key="draft",
            work_centers=[{"work_center": center, "active": True} for center in centers],
            # Sound deliveries are usable on arrival; the calendar still holds nonconforming pieces.
            default_receipt_inspection=False,
            shifts=[
                {"shift_id": f"{center}-{name}", "work_center": center, "start_local": begin, "end_local": end}
                for center in centers for name, begin, end in SHIFTS
            ],
        )
        preview = successful(call, "preview_mes_settings_draft", draft_id="RECENT")
        successful(
            call, "activate_mes_settings_draft", draft_id="RECENT", idempotency_key="activate",
            reason="Recent operations sample", candidate_fingerprint=preview["candidate_fingerprint"],
        )


@contextmanager
def connections(binary, folder, start):
    """The executing connection hides disturbance events by design, so a supervisor reads them."""
    scope = [
        "--production-site", SITE, "--production-settings-db", str(folder / "settings.sqlite"),
        "--production-start", start,
    ]
    database = str(folder / "runs.sqlite")
    with mcp(binary, "stdio", "--db", database, "--world-execute", *scope) as (execute, _), mcp(
        binary, "stdio", "--db", database, "--scenario-tools", "--control-tools", *scope
    ) as (supervise, _):
        yield execute, supervise


def drive(execute, supervise, run, first, last, after, progress=True):
    """Commit each minute; request maintenance for every machine that stopped in it."""
    began, repairs = time.monotonic(), 0
    for minute in range(first, last + 1):
        receipt = successful(execute, "advance_to", run_id=run, target_minute=minute)
        require(receipt["committed_minute"] == minute, receipt)
        while after < receipt["event_cursor"]:
            events = successful(supervise, "read_events", run_id=run, after=after, limit=100)["events"]
            if not events:
                break
            after = events[-1]["cursor"]
            for event in events:
                if event["kind"] != "cnc_equipment_stopped":
                    continue
                successful(
                    execute, "call_tool", run_id=run, name="request_maintenance",
                    authorization_ref=f"repair-{event['cursor']}",
                    arguments={
                        "asset": event["payload"]["asset"],
                        "expected_cursor": successful(execute, "get_run", run_id=run)["cursor"],
                        "idempotency_key": f"repair-{event['cursor']}",
                    },
                )
                repairs += 1
        if progress and minute % 360 == 0:
            print(f"minute {minute}/{last} · {time.monotonic() - began:.0f}s · repairs {repairs}", file=sys.stderr, flush=True)
    return repairs


def write_binding(folder, target, run):
    save_json(folder / "mes.json", {"mes": {
        "kind": "run", "instance": "recent-week", "db": str(target / "runs.sqlite"), "run": run,
        "site": SITE, "settings": str(target / "settings.sqlite"), "desktops": READS,
    }})


def build(binary, folder, d, start, minutes, progress=True):
    folder.mkdir(parents=True)
    save_json(folder / "scenario.json", d)
    subprocess.run(
        [str(binary), "register-scenario", "--db", str(folder / "runs.sqlite"), "--file", str(folder / "scenario.json")],
        check=True, stdout=subprocess.DEVNULL,
    )
    configure_shifts(binary, folder / "settings.sqlite", d)
    with connections(binary, folder, start) as (execute, supervise):
        base = successful(execute, "open_scenario", scenario_id=SCENARIO, version=1)["run_id"]
        run = successful(execute, "open_from_base", run_id=base, seed=SEED, idempotency_key="recent")["run_id"]

        def write(tool, key, **arguments):
            cursor = successful(execute, "get_run", run_id=run)["cursor"]
            successful(
                execute, "call_tool", run_id=run, name=tool, authorization_ref=key,
                arguments={**arguments, "idempotency_key": key, "expected_cursor": cursor},
            )

        for item in ITEMS:
            write("create_item", f"item-{item}", item_id=item, base_unit="each")
        for item in PURCHASED:
            write("create_item_revision", f"draft-{item}", item_id=item, revision=1, name=item)
            write("activate_revision", f"activate-{item}", revision_type="item", item_id=item, revision=1)
        repairs = drive(execute, supervise, run, 1, minutes, 0, progress)
    save_json(folder / "run.json", {"run": run, "start": start})
    return run, repairs


def check_reads(binary, folder):
    with mcp(binary, "world-adapter", "--binding", str(folder / "mes.json")) as (call, _):
        operations = successful(call, "world.describe")["capabilities"]["operations"]
        # 卡片说可以不带参数的读取，就必须真的能不带参数读到，否则客户端按卡片调用会被拒
        refused = [
            item["id"] for item in operations
            if item["kind"] == "query" and item.get("status") == "enabled"
            and not any(p.get("required") for p in item.get("parameters") or [])
            and call("world.query", operation=item["id"], arguments={}).get("code") == "INVALID_ARGUMENT"
        ]
    closed = [item["id"] for item in operations if item.get("status") != "enabled"]
    require(not closed, ("operations not connected", closed))
    require(not refused, ("card omits a required parameter", refused))
    return len(operations)


def prepare(binary, output, days):
    """Build in a sibling directory and rename at the end: a half-built run never looks ready."""
    require(1 <= days <= 7, "--days must be 1 to 7")
    require(not output.exists(), ("output already exists; choose a new directory", str(output)))
    staging = output.with_name(output.name + ".partial")
    require(not staging.exists(), ("earlier attempt left files; inspect and remove them", str(staging)))
    start = datetime.now(timezone.utc).replace(minute=0, second=0, microsecond=0) - timedelta(days=days)
    iso = start.strftime("%Y-%m-%dT%H:%M:%SZ")
    run, repairs = build(binary, staging, definition(start, days), iso, days * DAY)
    write_binding(staging, staging, run)
    enabled = check_reads(binary, staging)
    write_binding(staging, output, run)
    staging.rename(output)
    return {
        "ok": True, "run_id": run, "start": iso, "committed_minute": days * DAY, "repairs": repairs,
        "enabled_operations": enabled, "arguments": ["world-adapter", "--binding", str(output / "mes.json")],
        "published": False,
    }


def extend(binary, output, minutes):
    require(minutes > 0, "--minutes must be positive")
    saved = json.loads((output / "run.json").read_text())
    with connections(binary, output, saved["start"]) as (execute, supervise):
        status = successful(execute, "get_run", run_id=saved["run"])
        first, last = status["clock"] + 1, status["clock"] + minutes
        repairs = drive(execute, supervise, saved["run"], first, last, status["event_cursor"])
    return {"ok": True, "run_id": saved["run"], "committed_minute": last, "repairs": repairs}


def sample():
    """Fixed start at the opening of the day shift, with an early failure on one machine."""
    start = datetime(2026, 3, 9, 13, tzinfo=timezone.utc)  # 06:00 in Vancouver
    d = definition(start, 1)
    d["equipment_facts"]["devices"]["VMC-01"]["component"].update(
        random_failure_delay=normal(40, 5, 30), repair_delay=normal(20, 2, 15)
    )
    d["warehouse_calendar"]["receipts"]["PACK"]["minute_of_day"] = 60
    d["warehouse_calendar"]["consumptions"]["PACK-DAILY"]["minute_of_day"] = 120
    d["warehouse_calendar"]["consumptions"]["TOOL-DAILY"]["minute_of_day"] = 120  # nothing has arrived yet
    d["warehouse_plan"]["cycle_counts"][0].update(minute=200, variance="-3")
    return d, start.strftime("%Y-%m-%dT%H:%M:%SZ")


def check_unit_mismatch(binary):
    """A cycle counted in another unit than the product is refused, or named when only the run can tell."""
    d, start = sample()
    d["analysis_plan"]["standards"][0]["quantity_unit"] = "件"
    with tempfile.TemporaryDirectory(prefix="mom-unit-") as folder:
        folder = Path(folder)
        save_json(folder / "scenario.json", d)
        refused = subprocess.run(
            [str(binary), "register-scenario", "--db", str(folder / "refused.sqlite"), "--file", str(folder / "scenario.json")],
            capture_output=True, text=True,
        )
        message = refused.stdout + refused.stderr
        require(refused.returncode != 0 and all(word in message for word in ("件", "each", "WA-PART")), message)
        # Without a declared unit the product only gets one when the run creates it.
        del d["warehouse_plan"]["stock_policy"]["items"]["WA-PART"]
        run, _ = build(binary, folder / "run", d, start, 2, progress=False)
        write_binding(folder / "run", folder / "run", run)
        with mcp(binary, "world-adapter", "--binding", str(folder / "run" / "mes.json")) as (call, _):
            plan = d["analysis_plan"]["shift_capacity"][0]
            process = query(
                call, "mes.production.read_shift_capacity_snapshot",
                {name: plan[name] for name in ("line", "shift", "local_date")},
            )["data"]["processes"][0]
        gap = {"reason": "unit_mismatch", "standardUnit": "件", "productUnit": "each"}
        require("cycleTime" not in process and process["standardTimeGap"] == gap, process)


def check_defect_phenomena(binary):
    """One day shift: phenomena stand next to the failed dimensions, with names, and split without loss."""
    d, start = sample()
    with tempfile.TemporaryDirectory(prefix="mom-defects-") as folder:
        folder = Path(folder) / "run"
        run, _ = build(binary, folder, d, start, 480, progress=False)
        write_binding(folder, folder, run)
        with mcp(binary, "world-adapter", "--binding", str(folder / "mes.json")) as (call, _):
            defects = query(call, "mes.quality.read_yield", {})["data"]
    phenomena = defects["phenomena"]
    sizes = {row["defect_code"]: row["defect_count"] for row in defects["pareto"]}
    found = {row["phenomenon_code"]: row["defect_count"] for row in phenomena["pareto"]}
    # The third lot is scratched but passes. The fourth fails on width and shows burrs.
    require(found == {"SCRATCH": 1, "BURR": 1} and sizes == {"width": 1}, (found, sizes))
    require(defects["defect_count"] == 1 and defects["failed_inspections"] == 1, defects)
    require(all(row["phenomenon_name"] for row in phenomena["pareto"]), phenomena)
    for layer in phenomena["layers"].values():
        require(sum(row["defect_count"] for part in layer for row in part["pareto"]) == 2, layer)


def verify(binary):
    check_unit_mismatch(binary)
    check_defect_phenomena(binary)
    d, start = sample()
    with tempfile.TemporaryDirectory(prefix="mom-recent-") as folder:
        folder = Path(folder) / "run"
        run, repairs = build(binary, folder, d, start, 240, progress=False)
        require(repairs >= 1, ("no machine stopped", repairs))
        write_binding(folder, folder, run)
        enabled = check_reads(binary, folder)

        with mcp(binary, "world-adapter", "--binding", str(folder / "mes.json")) as (call, _):
            stock = query(call, "mes.warehouse.read_inventory_operations", {"item_id": "WA-PACK"})
            tools = query(call, "mes.warehouse.read_inventory_operations", {"item_id": "WA-TOOL"})
            stream = query(call, "mes.lean.read_value_stream", {})["data"]
            counts = query(call, "mes.warehouse.read_inventory_cycle_count", {})["data"]["items"]
            plan = next(
                row for row in query(call, "mes.production.list_shift_plans", {})["data"]["items"]
                if row["status"] == "in_progress"
            )
            shift = query(
                call, "mes.production.read_shift_capacity_snapshot",
                {name: plan[name] for name in ("line", "shift", "local_date")},
            )["data"]
            losses = query(call, "mes.equipment.read_losses", {"micro_stop_threshold_minutes": 5})["data"]
            idle, causes, cursor = {}, set(), None
            while True:
                page = query(
                    call, "mes.equipment.read_state_intervals", {"limit": 100, **({"cursor": cursor} if cursor else {})},
                )["data"]
                for row in page["items"]:
                    if row.get("state") != "idle":
                        continue
                    cause = (row["reason"] or {}).get("idle_reason")
                    require(row["reason_missing"] == (cause is None), row)
                    causes.add(cause)
                    # A new reason starts a new interval, not a new stop.
                    spans = idle.setdefault(row["equipment_id"], [])
                    if spans and spans[-1][1] == row["start_minute"]:
                        spans[-1][1] = row["end_minute"]
                    else:
                        spans.append([row["start_minute"], row["end_minute"]])
                cursor = page["next_cursor"]
                if not cursor:
                    break
            rework = query(call, "mes.quality.read_overview", {})["data"]
            defects = query(call, "mes.quality.read_yield", {})["data"]
        # 7,200 seconds for a lot of ten, five people on ten machines.
        require(shift["processes"][0]["cycleTime"] == {"value": 720.0, "unit": "sec/unit"}, shift["processes"])
        require(shift["personnel"]["pools"][0]["headcount"] == 5, shift["personnel"])
        for row in losses["items"]:
            if row["availability"]["operating_minutes"] is not None:
                short = [b - a for a, b in idle.get(row["equipment_id"], []) if b is not None and b - a <= 5]
                stops = row["losses"]["micro_stop"]
                require((stops["starts"], stops["minutes"]) == (len(short), sum(short)), (row["equipment_id"], stops, short))
                split = row["losses"]["by_cause"]
                total = sum(cause["minutes"] for cause in split["items"]) + split["unrecorded_minutes"]
                require(total == row["availability_loss_minutes"], (row["equipment_id"], split))
        require("no_dispatchable_order" in causes, causes)
        # Nothing has reached final inspection yet, which is not the same as no defects.
        require(defects["phenomena"] is None and "defect_phenomena" in defects["gaps"], defects)
        # Without a start the read goes back to the first minute.
        require(rework["from_minute"] == 0 and rework["to_minute"] == 241, rework)
        require(len(counts) == 1 and counts[0]["order_status"] == "frozen", counts)
        book, counted = int(counts[0]["book"]), int(counts[0]["counted"])
        require(book > 3 and counted == book - 3 and counts[0]["physical_variance"] == "-3", counts)
        # Every order in the sample carries a product. Four hours may still pass without a housing.
        families = stream["product_families"]
        require(len(families) == 2 and "product_family" not in stream["gaps"], stream["gaps"])
        require(sum(row["order_count"] for row in families) == len(stream["orders"]) > 0, families)
        require(stream["handling_minutes"] and "handling_minutes" not in stream["gaps"], ("no handling", stream))
        rows = stock["data"]["items"]
        delivered = [(row["received"], row["consumption"], row["available"], row["book_reconciled"]) for row in rows]
        require(delivered == [("500", "360", "140", True)], ("delivery or scheduled draw is not on the books", stock))
        # The tool draw came before any delivery: it must leave no movement, not a negative balance.
        require(not any(row["consumption"] not in (None, "0") for row in tools["data"]["items"]), tools)
        refused = [(row["item_id"], row["count"], row["quantity"]) for row in tools["data"]["unfilled_usage"]]
        require(refused == [("WA-TOOL", 1, "40")], ("refused draw is not disclosed", tools))
        require(stock["data"]["unfilled_usage"] == [], ("another item's refusal leaked into this read", stock))

        def states():
            with mcp(binary, "world-adapter", "--binding", str(folder / "mes.json")) as (call, _):
                answer = query(call, "mes.equipment.read_state_intervals", {"equipment_id": "VMC-01"})
                require(answer.get("ok") is True, answer)
                return answer["data"]

        page = states()
        seen = [item.get("state") for item in page["items"]]
        repaired = seen.index("repair") if "repair" in seen else len(seen)
        require("running" in seen[repaired:], ("machine did not return to production", seen))
        extended = extend(binary, folder, 5)
        require(extended["committed_minute"] == 245 and states()["committed_minute"] == 245, extended)
    return {"ok": True, "repairs": repairs, "enabled_operations": enabled, "delivered": delivered, "states": seen}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["prepare", "extend", "verify"])
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--days", type=int, default=7)
    parser.add_argument("--minutes", type=int, default=60)
    args = parser.parse_args()
    binary = args.binary.resolve()
    if args.command == "verify":
        result = verify(binary)
    else:
        require(args.output is not None, "--output is required")
        output = args.output.expanduser().resolve()
        if args.command == "prepare":
            require(not is_temporary(output), ("choose a persistent directory", str(output)))
            result = prepare(binary, output, args.days)
        else:
            result = extend(binary, output, args.minutes)
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
