#!/usr/bin/env python3
"""Register the non-SMT transit reversal fixture and replay the 6/4/6 sample.

Shared SMT inventory rejects receipt reversals. This check uses the CNC
fixture so a posted receipt can be reversed and confirmed transit restored.
"""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from run_weekly_des import mcp, successful  # noqa: E402

binary = ROOT / "target/debug/mom-mcp"
FIXTURE = ROOT / "fixtures/wa-cnc-transit-reversal.json"
SMT = ROOT / "fixtures/smt-lot-holds.json"
CENTERS = ["WA-VMC", "WA-HMC", "WA-TURN", "WA-5AX", "WA-ASM", "WA-QA"]


def register(db, definition):
    folder = Path(tempfile.mkdtemp(prefix="transit-reversal-"))
    source = folder / "definition.json"
    source.write_text(json.dumps(definition))
    result = subprocess.run(
        [
            str(binary),
            "register-scenario",
            "--db",
            str(db),
            "--file",
            str(source),
        ],
        capture_output=True,
        text=True,
    )
    return result.returncode == 0, result.stderr


def settings_draft(settings):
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
            draft_id="WA-READ",
            base_version=1,
            idempotency_key="wa-read",
            work_centers=[
                {"work_center": center, "active": True} for center in CENTERS
            ],
            shifts=[
                {
                    "shift_id": f"SHIFT-{index}",
                    "work_center": center,
                    "start_local": "00:00",
                    "end_local": "23:59",
                }
                for index, center in enumerate(CENTERS)
            ],
            default_receipt_inspection=False,
        )
        preview = successful(
            call, "preview_mes_settings_draft", draft_id="WA-READ"
        )
        successful(
            call,
            "activate_mes_settings_draft",
            draft_id="WA-READ",
            idempotency_key="activate",
            reason="transit reversal fixture",
            candidate_fingerprint=preview["candidate_fingerprint"],
        )


def raw_row(page):
    items = (page.get("data") or {}).get("items") or []
    return next(item for item in items if item.get("location") == "RAW-01")


def quantity(value):
    return float(value)


def expect_receipt(row, posted, restored):
    if row.get("ledger_complete") is True:
        expected = "0" if restored else posted
        if row.get("received") != expected:
            raise SystemExit(f"complete ledger receipt: {row}")
        return
    if row.get("received") is not None:
        raise SystemExit(f"incomplete ledger receipt must stay unknown: {row}")


def main():
    if not binary.exists():
        raise SystemExit(f"missing binary: {binary}")

    smt = json.loads(SMT.read_text())
    smt["scenario_id"] = "smt-receipt-reversal-rejected"
    smt["receipt_reversals"] = True
    if "reverse_inventory_movement" not in smt["capabilities"]:
        smt["capabilities"].append("reverse_inventory_movement")
    with tempfile.TemporaryDirectory() as rejected_dir:
        ok, err = register(Path(rejected_dir) / "smt.sqlite", smt)
        if ok or "placement-only consumption" not in err:
            raise SystemExit(
                f"shared SMT receipt reversal was not rejected: {err}"
            )
    print("PASS shared SMT receipt reversal rejected")

    definition = json.loads(FIXTURE.read_text())
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        db = root / "run.sqlite"
        settings = root / "settings.sqlite"
        ok, err = register(db, definition)
        if not ok:
            raise SystemExit(f"fixture registration failed: {err}")
        settings_draft(settings)
        scope = [
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            str(settings),
        ]
        with mcp(
            binary, "stdio", "--db", str(db), "--world-execute", *scope
        ) as (host, _):
            run = successful(
                host,
                "open_scenario",
                scenario_id=definition["scenario_id"],
                version=1,
            )["run_id"]

            def cursor():
                return successful(host, "get_run", run_id=run)["cursor"]

            def apply(name, key, arguments):
                payload = dict(arguments)
                payload["idempotency_key"] = key
                payload["expected_cursor"] = cursor()
                return successful(
                    host,
                    "call_tool",
                    run_id=run,
                    name=name,
                    authorization_ref=key,
                    arguments=payload,
                )

            def stock():
                return successful(
                    host,
                    "call_tool",
                    run_id=run,
                    name="get_stock_balance",
                    arguments={
                        "item_id": "WA-RAW",
                        "revision": 1,
                        "location": "RAW-01",
                    },
                )["balance"]["on_hand"]

            apply(
                "create_item",
                "item",
                {"item_id": "WA-RAW", "base_unit": "each"},
            )
            apply(
                "create_item_revision",
                "rev",
                {"item_id": "WA-RAW", "revision": 1, "name": "Raw"},
            )
            apply(
                "activate_revision",
                "act",
                {"revision_type": "item", "item_id": "WA-RAW", "revision": 1},
            )
            for minute in range(1, 6):
                successful(
                    host, "advance_to", run_id=run, target_minute=minute
                )

            with mcp(
                binary,
                "mes-world",
                "--db",
                str(db),
                "--world-run",
                run,
                *scope,
                "--world-inventory-operations",
            ) as (reader, _):

                def read(to_minute):
                    page = reader(
                        "world.query",
                        operation="mes.warehouse.read_inventory_operations",
                        arguments={
                            "from_minute": 0,
                            "to_minute": to_minute,
                            "item_id": "WA-RAW",
                        },
                    )
                    if page.get("ok") is not True:
                        raise SystemExit(f"inventory read failed: {page}")
                    return page, raw_row(page)

                committed_page, committed = read(5)
                if committed.get("confirmed_in_transit") != "6":
                    raise SystemExit(f"minute 5 transit: {committed}")
                expect_receipt(committed, "0", True)
                before = stock()
                for minute in range(6, 9):
                    successful(
                        host, "advance_to", run_id=run, target_minute=minute
                    )
                posted_page, posted = read(8)
                if posted_page["data"].get("committed_minute") != 8:
                    raise SystemExit(f"minute 8 clock: {posted_page}")
                if posted.get("confirmed_in_transit") != "4":
                    raise SystemExit(f"minute 8 posted receipt: {posted}")
                expect_receipt(posted, "2", False)
                if quantity(stock()) != quantity(before) + 2:
                    raise SystemExit(
                        f"posted on hand did not increase by 2: {before}"
                    )
                successful(host, "advance_to", run_id=run, target_minute=9)
                _, still_posted = read(9)
                if still_posted.get("confirmed_in_transit") != "4":
                    raise SystemExit(
                        f"minute 9 before reversal: {still_posted}"
                    )
                movements = successful(
                    host,
                    "call_tool",
                    run_id=run,
                    name="list_inventory_movements",
                    arguments={
                        "movement_type": "receipt",
                        "item_id": "WA-RAW",
                    },
                )
                receipt = next(
                    row
                    for row in movements["movements"]
                    if row.get("quantity") == "2"
                )
                apply(
                    "reverse_inventory_movement",
                    "reverse-cal",
                    {
                        "movement_type": "receipt",
                        "movement_id": receipt["receipt_id"],
                        "reversal_id": "REV-CAL",
                        "reason": "incorrect receipt",
                    },
                )
                clock = successful(host, "get_run", run_id=run)
                page, restored = read(9)
                if page["data"].get("committed_minute") != clock["clock"]:
                    raise SystemExit(
                        f"read advanced or lagged the clock: {page}"
                    )
                if restored.get("confirmed_in_transit") != "6":
                    raise SystemExit(f"minute 9 reversal: {restored}")
                expect_receipt(restored, "0", True)
                if stock() != before:
                    raise SystemExit(f"on hand not restored: {before}")
                historical, earlier = read(8)
                if (
                    historical["data"].get("to_minute") != 8
                    or historical["data"].get("committed_minute") != 9
                    or earlier.get("confirmed_in_transit") != "6"
                ):
                    raise SystemExit(
                        "window end did not keep current transit: "
                        f"{historical}"
                    )
                if committed_page["data"].get("committed_minute") != 5:
                    raise SystemExit(f"minute 5 clock: {committed_page}")
    print("PASS non-SMT transit reversal fixture 6 -> 4 -> 6")


if __name__ == "__main__":
    main()
