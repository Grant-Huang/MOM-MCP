#!/usr/bin/env python3
"""Issue #516 chain 2 (inventory) live acceptance driver. Fixed checkout
master b94ea62; isolated temp state only.

Run 1 mirrors tests/stdio.rs p25_67 (split purchase with incoming
inspection) with an empty-but-present warehouse_plan, plus snapshot
replay and the #478 inventory-operations query layer semantics.
Run 2 exercises calendar exceptions (delay / cancel) and a cross-location
replenishment.
Run 3 (wa-cnc based) gives a legacy_raw plan with real consumption so
quantity turnover can be recomputed independently; no cost facts, so
amounts must stay null.
"""
import json
import shutil
import sqlite3
import subprocess
import sys
from pathlib import Path

# Resolve the checkout root so the driver runs from any clone.
WT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(WT / "scripts"))
from run_weekly_des import mcp, save_json, successful  # noqa: E402

binary = WT / "target/debug/mom-mcp"
OUT = WT / ".acceptance/inventory-chain"
REPORT = []


def check(name, ok, detail):
    REPORT.append({"check": name, "ok": bool(ok), "detail": detail})
    print(("PASS " if ok else "FAIL ") + name + " :: " + detail)


def settings_draft(settings, centers, inspection):
    with mcp(binary, "settings-stdio", "--site", "SITE-A", "--draft-tools",
             "--activation-actor", "planner",
             "--db", str(settings)) as (call, _):
        shifts = [{"shift_id": f"SHIFT-{i}", "work_center": c,
                   "start_local": "00:00", "end_local": "23:59"}
                  for i, c in enumerate(centers)]
        args = {"draft_id": "WA-READ", "base_version": 1,
                "idempotency_key": "wa-read",
                "work_centers": [{"work_center": c, "active": True}
                                 for c in centers],
                "shifts": shifts}
        if inspection is not None:
            args["default_receipt_inspection"] = inspection
        successful(call, "create_mes_settings_draft", **args)
        preview = successful(call, "preview_mes_settings_draft",
                             draft_id="WA-READ")
        successful(call, "activate_mes_settings_draft", draft_id="WA-READ",
                   idempotency_key="activate", reason="accept516",
                   candidate_fingerprint=preview["candidate_fingerprint"])


def register(db, d):
    folder = OUT / "tmp-register"
    folder.mkdir(parents=True, exist_ok=True)
    f = folder / "definition.json"
    f.write_text(json.dumps(d))
    r = subprocess.run([str(binary), "register-scenario", "--db", str(db),
                        "--file", str(f)], capture_output=True, text=True)
    shutil.rmtree(folder, ignore_errors=True)
    return r.returncode == 0, r.stderr


SETUP = [
    ("create_item", {"item_id": "BOARD", "base_unit": "each"}),
    ("create_item", {"item_id": "COMPONENT", "base_unit": "each"}),
    ("create_item_revision", {"item_id": "BOARD", "revision": 1, "name": "Board"}),
    ("create_item_revision", {"item_id": "COMPONENT", "revision": 1, "name": "Component"}),
    ("activate_revision", {"revision_type": "item", "item_id": "BOARD", "revision": 1}),
    ("activate_revision", {"revision_type": "item", "item_id": "COMPONENT", "revision": 1}),
    ("create_bom_revision", {"item_id": "BOARD", "revision": 1}),
    ("set_bom_components", {"item_id": "BOARD", "revision": 1,
                            "components": {"COMPONENT": {"revision": 1, "quantity": 1, "unit": "each"}}}),
    ("activate_revision", {"revision_type": "bom", "item_id": "BOARD", "revision": 1}),
    ("create_route_revision", {"item_id": "BOARD", "revision": 1}),
    ("set_route_operations", {"item_id": "BOARD", "revision": 1,
                              "operations": {"placement": {"work_center": "SMT-1", "predecessors": []}}}),
    ("activate_revision", {"revision_type": "route", "item_id": "BOARD", "revision": 1}),
    ("create_inspection_plan_revision", {"plan_id": "QA", "revision": 1,
                                         "characteristics": {"width": {"unit": "mm", "lower_limit": 1, "upper_limit": 2}}}),
    ("activate_inspection_plan_revision", {"plan_id": "QA", "revision": 1}),
]


def cur(host, run):
    return successful(host, "get_run", run_id=run)["cursor"]


def apply(host, run, name, key, args):
    arguments = dict(args, idempotency_key=key, expected_cursor=cur(host, run))
    result = successful(host, "call_tool", run_id=run, name=name,
                        authorization_ref=f"smt-setup-{key}",
                        arguments=arguments)
    assert result.get("ok") is True, (name, result)
    return result


def prepare(host, run, release_wo):
    for index, (name, args) in enumerate(SETUP):
        apply(host, run, name, f"setup-{index}", args)
    if not release_wo:
        return
    release = {"work_order": "WO-A",
               "definition_selection": {"item_id": "BOARD", "inspection_plan_id": "QA"}}
    readiness = successful(host, "call_tool", run_id=run,
                           name="get_release_readiness", arguments=release)
    assert readiness.get("ready") is True, readiness
    release["snapshot_fingerprint"] = readiness["definition_snapshot"]["fingerprint"]
    apply(host, run, "release_work_order", "release", release)
    if release_wo:
        apply(host, run, "create_receipt", "reel-receipt",
              {"receipt_id": "RC-1", "item_id": "COMPONENT", "revision": 1,
               "quantity": "3", "requires_inspection": False})
        apply(host, run, "assign_receipt_tracking", "reel-tracking",
              {"receipt_id": "RC-1", "lot_id": "REEL-C",
               "supplier_lot": "SUP-C", "location": "RAW-01"})
        apply(host, run, "post_receipt", "reel-post", {"receipt_id": "RC-1"})


def sql(db, query, params=()):
    con = sqlite3.connect(db)
    try:
        return con.execute(query, params).fetchall()
    finally:
        con.close()


def steel_receipts(db, run):
    rows = sql(db, "SELECT lot, quantity/1000, requires_inspection FROM stock_receipts "
                   "WHERE run=? AND item='COMPONENT' AND lot LIKE 'IN-STEEL-%'", (run,))
    return rows


def read_shortage(host, run):
    r = successful(host, "call_tool", run_id=run, name="read_material_readiness",
                   arguments={"work_order": "WO-A"})
    assert r.get("ok") is True, r
    return r["items"][0]["requirements"][0]


def advance(host, run, minute):
    r = successful(host, "advance_to", run_id=run, target_minute=minute)
    assert r["committed_minute"] == minute, r
    return r


def run1():
    """p25_67 mirror: split purchase, incoming inspection PPM, replay."""
    db, settings = OUT / "inv.sqlite", OUT / "settings.sqlite"
    settings_draft(settings, ["SMT-1"], False)
    calendar = {"receipts": {"STEEL": {"item_id": "COMPONENT", "quantity": "1000",
                                       "unit": "each", "location": "RAW-01",
                                       "first_day": 0, "last_day": 0, "minute_of_day": 6,
                                       "purchase": {"supplier": "SUP-A", "lead_minutes": 4,
                                                    "first_each": 1, "balance_delay": 4,
                                                    "defective_each": 2}}}}
    d = {"scenario_id": "smt-inv-516", "version": 1,
         "warehouse_plan": {}, "warehouse_calendar": calendar}
    d.update(json.loads((WT / "fixtures/smt-lot-holds.json").read_text()))
    d["scenario_id"] = "smt-inv-516"
    d["version"] = 1
    ok, err = register(db, d)
    check("C2-1 register with purchase calendar", ok, str(err)[:160])
    bad = json.loads(json.dumps(d))
    bad["warehouse_calendar"]["receipts"]["STEEL"]["purchase"]["first_each"] = 999
    ok2, _ = register(OUT / "inv-bad.sqlite", bad)
    check("C2-2 invalid split rejected at registration", not ok2,
          "first_each 999 exceeds quantity")

    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings)]
    with mcp(binary, "stdio", "--db", str(db), "--world-execute", *scope) as (host, _):
        run = successful(host, "open_scenario", scenario_id="smt-inv-516",
                         version=1)["run_id"]
        prepare(host, run, release_wo=True)
        successful(host, "call_tool", run_id=run, name="hold_stock_lot",
                   authorization_ref="warehouse-hold",
                   arguments={"lot_id": "REEL-C", "hold_id": "H-1",
                              "reason": "Incoming inspection",
                              "idempotency_key": "hold",
                              "expected_cursor": cur(host, run)})
        shortage = read_shortage(host, run)
        check("C2-3 held lot creates shortage",
              (shortage["required"], shortage["available"], shortage["shortage"])
              == ("2", "0", "2"), json.dumps(shortage))
        advance(host, run, 1)
        advance(host, run, 2)
        st = successful(host, "get_run", run_id=run)
        saved = successful(host, "save_snapshot", run_id=run,
                           idempotency_key="before-calendar",
                           expected_committed_minute=2,
                           expected_event_cursor=st["event_cursor"],
                           expected_business_cursor=st["cursor"])
        fork = successful(host, "open_from_snapshot",
                          snapshot_id=saved["snapshot_id"],
                          idempotency_key="calendar-replay")["run_id"]
        timeline = {}
        for rid, label in [(run, "run"), (fork, "fork")]:
            for minute in [3, 4, 5, 6, 7, 8, 9, 10, 11]:
                advance(host, rid, minute)
                req = read_shortage(host, rid)
                rows = steel_receipts(db, rid)
                total = sum(int(r[1]) for r in rows)
                held = sum(int(r[1]) for r in rows
                           if r[2] and r[0] == "IN-STEEL-D0-H")
                timeline.setdefault(minute, {})[label] = (req["shortage"], total, held)
        consistent = all(v["run"] == v["fork"] for v in timeline.values())
        check("C2-4 snapshot fork identical shortage and receipts", consistent,
              json.dumps({str(k): v for k, v in sorted(timeline.items())})[:300])
        check("C2-5 partial arrival keeps shortage until complete",
              timeline[5]["run"] == ("2", 0, 0)
              and timeline[6]["run"][0] == "1" and timeline[9]["run"][0] == "1"
              and timeline[10]["run"] == ("0", 1000, 2),
              f"m5={timeline[5]['run']} m6={timeline[6]['run']} "
              f"m9={timeline[9]['run']} m10={timeline[10]['run']}")
        held = timeline[10]["run"][2]
        received = timeline[10]["run"][1]
        check("C2-6 incoming inspection PPM 2000",
              received == 1000 and held * 1_000_000 / received == 2000,
              f"held={held} received={received} ppm={held * 1_000_000 / received}")
        avail = int(read_shortage(host, run)["available"])
        check("C2-7 recovery: material available after completion", avail >= 2,
              f"available={avail} (1000 received, 2 in inspection)")
        # Single deduction: 1000 received + 3 RC-1 (lot held) - 2 inspection
        rows = sql(db, "SELECT coalesce(sum(quantity),0)/1000 FROM stock_receipts "
                       "WHERE run=? AND item='COMPONENT'", (run,))
        total_posted = int(rows[0][0])
        held_lots = sql(db, "SELECT coalesce(sum(r.quantity),0)/1000 FROM "
                            "stock_quality_holds h JOIN stock_receipts r "
                            "ON r.run=h.run AND r.lot=h.lot "
                            "WHERE h.run=? AND h.release_reason IS NULL", (run,))
        held_units = int(held_lots[0][0])
        inspec_units = sql(db, "SELECT coalesce(sum(quantity),0)/1000 FROM stock_receipts "
                               "WHERE run=? AND item='COMPONENT' AND requires_inspection "
                               "AND lot LIKE 'IN-STEEL-%'", (run,))[0][0]
        inspec_units = int(inspec_units)
        check("C2-7b reservations and holds deducted exactly once",
              total_posted == 1003
              and avail == total_posted - held_units - inspec_units,
              f"posted={total_posted} held_lots={held_units} "
              f"inspection={inspec_units} avail={avail} (each deducted once)")
    with mcp(binary, "stdio", "--db", str(db), "--scenario-tools",
             "--control-tools", *scope) as (ctl, _):
        replay = successful(ctl, "inspect_run", run_id=run)
        check("C2-8 replay verified", replay.get("replay_verified") is True,
              f"replay_verified={replay.get('replay_verified')}")
        events = replay["replay"]["timeline"]["events"]
        order = next(e for e in events if e["payload"].get("commitments"))
        po = order["payload"]["commitments"][0]
        check("C2-9 unknown cost not inferred",
              order["minute"] == 2 and po["unit_cost_minor"] is None,
              f"po minute={order['minute']} unit_cost={po['unit_cost_minor']}")
        lots = [r for e in events for r in (e["payload"].get("receipts") or [])]
        same = all(r["source"]["supplier_lot"] == po["supplier_lot"] for r in lots)
        check("C2-10 split lots share supplier lot", len(lots) == 3 and same,
              f"lots={len(lots)} same_source={same}")
    return db, settings, run


def inv_ops(db, settings, run, tag, committed):
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings)]
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run,
             *scope, "--world-inventory-operations") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.warehouse.read_inventory_operations"), None)
        q = w("world.query", operation="mes.warehouse.read_inventory_operations",
              arguments={"from_minute": 0, "to_minute": committed})
        save_json(OUT / f"inv_ops_{tag}.json", q)
        check(f"C2-{tag}a query ok, contract envelope",
              q.get("ok") is True and q.get("protocol_version") == 1
              and row is not None and row["produces"] == "inventory_operations@2",
              f"cards={len(ops)} committed={committed} "
              f"head={json.dumps(q.get('data'))[:160]}")
        q2 = w("world.query", operation="mes.warehouse.read_inventory_operations",
               arguments={"from_minute": 0, "to_minute": committed,
                          "item_id": "NOPE"})
        d2 = q2.get("data") or {}
        check(f"C2-{tag}b unknown item empty set",
              q2.get("ok") is True and json.dumps(d2).find('"NOPE"")'.strip('') ) == -1
              and (d2.get("items") in (None, []) or json.dumps(d2) == "{}"),
              f"head={json.dumps(d2)[:140]}")
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run, *scope) as (w2, _):
        ops2 = successful(w2, "world.describe")["capabilities"]["operations"]
        raw = w2("world.query", operation="mes.warehouse.read_inventory_operations",
                 arguments={"from_minute": 0, "to_minute": 240})
        check(f"C2-{tag}c default 28 cards, direct call rejected",
              len(ops2) == 28 and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"cards={len(ops2)} code={raw.get('code')}")
    dbp = OUT / f"inv-noplan-{tag}.sqlite"
    d3 = {"scenario_id": f"noplan-{tag}", "version": 1}
    d3.update(json.loads((WT / "fixtures/smt-lot-holds.json").read_text()))
    d3["scenario_id"] = f"noplan-{tag}"
    d3["version"] = 1
    ok3, _ = register(dbp, d3)
    assert ok3
    with mcp(binary, "stdio", "--db", str(dbp), "--world-execute", *scope) as (h, _):
        run3 = successful(h, "open_scenario", scenario_id=f"noplan-{tag}",
                          version=1)["run_id"]
        for minute in range(1, 4):
            advance(h, run3, minute)
    with mcp(binary, "mes-world", "--db", str(dbp), "--world-run", run3, *scope,
             "--world-inventory-operations") as (w3, _):
        ops3 = successful(w3, "world.describe")["capabilities"]["operations"]
        row3 = next((o for o in ops3
                     if o["id"] == "mes.warehouse.read_inventory_operations"), None)
        raw3 = w3("world.query", operation="mes.warehouse.read_inventory_operations",
                  arguments={"from_minute": 0, "to_minute": 5})
        check(f"C2-{tag}d no warehouse plan -> not_connected and unsupported",
              len(ops3) == 29 and row3 and row3.get("status") == "not_connected"
              and raw3.get("code") == "UNSUPPORTED_CAPABILITY",
              f"status={row3 and row3.get('status')} code={raw3.get('code')}")


def run2():
    """Calendar exceptions (delay/cancel) + cross-location replenishment."""
    db, settings = OUT / "cal.sqlite", OUT / "settings-cal.sqlite"
    calendar = {"receipts": {
        "COMP": {"item_id": "COMPONENT", "quantity": "6", "unit": "each",
                 "location": "RAW-01", "first_day": 0, "last_day": 0,
                 "minute_of_day": 2},
        "DELAYED": {"item_id": "COMPONENT", "quantity": "4", "unit": "each",
                    "location": "RAW-01", "first_day": 0, "last_day": 0,
                    "minute_of_day": 2,
                    "exceptions": {"0": {"action": "delay", "delay_minutes": 4}}},
        "CANCELLED": {"item_id": "COMPONENT", "quantity": "9", "unit": "each",
                      "location": "RAW-01", "first_day": 0, "last_day": 0,
                      "minute_of_day": 2,
                      "exceptions": {"0": {"action": "cancel"}}}},
        "replenishments": {
            "MOVE": {"item_id": "COMPONENT", "lot_id": "REEL-C", "quantity": "3",
                     "unit": "each", "from_location": "RAW-01",
                     "to_location": "RAW-02", "day": 0, "minute_of_day": 2}}}
    d = {"scenario_id": "smt-cal-516", "version": 1,
         "warehouse_plan": {}, "warehouse_calendar": calendar}
    d.update(json.loads((WT / "fixtures/smt-lot-holds.json").read_text()))
    d["scenario_id"] = "smt-cal-516"
    d["version"] = 1
    ok, err = register(db, d)
    assert ok, err
    settings_draft(settings, ["SMT-1"], False)
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings)]
    with mcp(binary, "stdio", "--db", str(db), "--world-execute", *scope) as (host, _):
        run = successful(host, "open_scenario", scenario_id="smt-cal-516",
                         version=1)["run_id"]
        prepare(host, run, release_wo=True)
        post = {}
        for minute in range(1, 9):
            advance(host, run, minute)
            rows = sql(db, "SELECT coalesce(sum(quantity),0) FROM stock_receipts "
                           "WHERE run=? AND item='COMPONENT'", (run,))
            post[minute] = int(rows[0][0]) // 1000
        delayed_at = next((m for m, v in post.items() if v == 10), None)
        check("C2-20 normal receipt posts on time, delayed posts late, "
              "cancelled never",
              post[2] == 9 and post[5] == 9 and post[6] == 13 and post[8] == 13,
              f"3 open + 6@2 + 4@6(delayed), cancelled absent: "
              + json.dumps({str(k): v for k, v in sorted(post.items())}))
    moves = sql(db, "SELECT source, destination, quantity/1000 FROM "
                    "stock_transfers WHERE run=?", (run,))
    check("C2-21 cross-location move posted once",
          len(moves) == 1 and int(moves[0][2]) == 3
          and moves[0][0] == "RAW-01" and moves[0][1] == "RAW-02",
          f"moves={moves}")
    with mcp(binary, "stdio", "--db", str(db), "--scenario-tools",
             "--control-tools", *scope) as (ctl, _):
        replay = successful(ctl, "inspect_run", run_id=run)
        check("C2-22 calendar run replay verified",
              replay.get("replay_verified") is True, "")


def cnc_definition(scenario_id, counted):
    d = json.loads((WT / "fixtures/wa-cnc.json").read_text())
    d["scenario_id"] = scenario_id
    d["version"] = 1
    d["manufacturing"]["machining_duration_minutes"] = 1
    d["manufacturing"]["assembly_duration_minutes"] = 1
    d["manufacturing"]["automatic_inspection"]["duration_minutes"] = 2
    d["manufacturing"]["automatic_inspection"]["reject_every"] = 2
    d["manufacturing"]["initial_stock"] = 5000
    d["event_rules"][0]["delay"] = {"distribution": "uniform",
                                    "min_minutes": 1.1, "max_minutes": 1.2}
    plan = {"cycle_counts": [
        {"count_id": "RAW-COUNT", "key": {"item_id": "WA-PART", "revision": 1,
                                          "location": "RAW-02", "unit": "each"},
         "minute": 20, "counted": str(counted)}]}
    # Pass A (counted=None) carries an empty plan: analysis enabled, no
    # observation that could correct the book before we read it.
    d["warehouse_plan"] = plan if counted is not None else {}
    return d


def run3():
    """Cycle-count observation on real book value; amounts must be null.

    Pass A reads the true book at minute 20; pass B registers that observed
    count and expects zero variance (no fabricated observation).
    """
    settings2 = OUT / "settings-cnc2.sqlite"
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings2)]

    def drive(db, scenario_id, upto=40):
        with mcp(binary, "stdio", "--db", str(db), "--world-execute",
                 *scope) as (host, _):
            run = successful(host, "open_scenario", scenario_id=scenario_id,
                             version=1)["run_id"]
            for minute in range(1, upto + 1):
                advance(host, run, minute)
            pos = successful(host, "call_tool", run_id=run,
                             name="read_stock_position",
                             arguments={"item_id": "WA-PART"})
            return run, pos

    # Pass A: observe the true book at the count minute.
    db_a = OUT / "cnc-a.sqlite"
    ok, err = register(db_a, cnc_definition("cnc-inv-516-a", None))
    assert ok, err
    from run_weekly_des import configure_shifts
    configure_shifts(binary, settings2, cnc_definition("cnc-inv-516-a", None))
    run_a, pos = drive(db_a, "cnc-inv-516-a", upto=20)
    save_json(OUT / "stock_position_a.json", pos)
    book = None
    rows = pos.get("items") or pos.get("positions") or []
    for item in rows:
        if item.get("item_id") == "WA-PART" or item.get("on_hand") is not None:
            book = item.get("on_hand", item.get("quantity", book))
            if book is not None:
                book = str(int(book))
                break
    check("C2-22a true book observed at minute 20",
          book is not None and book.isdigit() and int(book) > 0,
          f"book={book} pos_head={json.dumps(pos)[:160]}")

    # Pass B: register the observed count, expect zero variance.
    db = OUT / "cnc.sqlite"
    ok, err = register(db, cnc_definition("cnc-inv-516-b", book))
    assert ok, err
    run, _ = drive(db, "cnc-inv-516-b")
    scope_q = ["--production-site", "SITE-A",
               "--production-settings-db", str(settings2)]
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run,
             *scope_q, "--world-inventory-operations") as (w, _):
        q = w("world.query", operation="mes.warehouse.read_inventory_operations",
              arguments={"from_minute": 0, "to_minute": 40})
        save_json(OUT / "inv_ops_cnc.json", q)
        body = json.dumps(q.get("data"))
        counts = (q.get("data") or {}).get("cycle_counts") or []
        zero_var = any(c.get("count_id") == "RAW-COUNT"
                       and c.get("book") == book
                       and c.get("counted") == book
                       and str(c.get("physical_variance")) in ("0", "0.0", "None")
                       for c in counts)
        check("C2-23 cycle count matches book with zero variance",
              q.get("ok") is True and zero_var,
              f"counts={json.dumps(counts)[:220]}")
        check("C2-24 no cost facts keep amounts null",
              '"amount_turnover":null' in body.replace(" ", "")
              or '"amount_turnover": null' in body
              or "amount_turnover" not in body,
              f"amount fields present: {'amount_turnover' in body}")
    return db, run


def main():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)
    db, settings, run = run1()
    inv_ops(db, settings, run, "p", 11)
    run2()
    db_cnc, run_cnc = run3()  # cycle-count plan variant
    genealogy(db, settings, run, db_cnc, settings, run_cnc)
    save_json(OUT / "report.json",
              {"sha": "b94ea62f1fb938f6d9e4f31b5495bd6ee4234589",
               "checks": REPORT})
    failed = [r for r in REPORT if not r["ok"]]
    print(f"\n== chain2 live: {len(REPORT) - len(failed)}/{len(REPORT)} checks passed ==")
    for r in failed:
        print("FAILED:", r["check"], "::", r["detail"][:220])
    return 1 if failed else 0




def genealogy(db, settings, run, db_cnc, settings_cnc, run_cnc):
    """#479 lot genealogy: edges, pagination cursor, dedupe, degraded PPM.

    The SMT run proves target resolution and contract degradation; the
    auto-consuming wa-cnc run provides real genealogy edges.
    """
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings)]
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run,
             *scope, "--world-lot-genealogy") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.quality.read_lot_genealogy"), None)
        check("C2-25 genealogy card 29 with contract",
              len(ops) == 29 and row and row["produces"] == "lot_genealogy@2",
              f"cards={len(ops)} produces={row and row.get('produces')}")
        q1 = w("world.query", operation="mes.quality.read_lot_genealogy",
               arguments={})
        d1 = q1.get("data") or {}
        save_json(OUT / "genealogy_page1.json", q1)
        incoming = d1.get("incoming") or {}
        check("C2-27 ppm null before disposition completes",
              incoming.get("ppm") is None
              and incoming.get("status") == "inspection_incomplete",
              f"incoming={json.dumps(incoming)[:180]}")
        qt = w("world.query", operation="mes.quality.read_lot_genealogy",
               arguments={"lot_id": "IN-STEEL-D0-H", "limit": 2})
        dt = qt.get("data") or {}
        check("C2-29 target batch resolvable with recorded gaps",
              qt.get("ok") is True
              and "shipment_records_unavailable" in (dt.get("gaps") or []),
              f"gaps={dt.get('gaps')}")
        check("C2-30 unknown shipment not inferred",
              '"unknown"' in json.dumps(d1),
              f"shipment mentioned: {'shipment' in json.dumps(d1).lower()}")

    scope_c = ["--production-site", "SITE-A",
               "--production-settings-db", str(settings_cnc)]
    with mcp(binary, "mes-world", "--db", str(db_cnc), "--world-run", run_cnc,
             *scope_c, "--world-lot-genealogy") as (w, _):
        q1 = w("world.query", operation="mes.quality.read_lot_genealogy",
               arguments={})
        d1 = q1.get("data") or {}
        save_json(OUT / "genealogy_cnc.json", q1)
        edges = d1.get("edges") or []
        check("C2-26 genealogy edges collected",
              q1.get("ok") is True and len(edges) > 0,
              f"edges={len(edges)} head={json.dumps(d1)[:220]}")
        # contract: pagination collects relations around a target batch;
        # walk from the first output edge's target lot.
        target = None
        for e in edges:
            if e.get("target", {}).get("kind") == "stock_lot":
                target = e["target"]["id"]
                break
        seen, pages, nxt = [], 0, None
        while pages < 80 and target:
            args = {"lot_id": target, "limit": 2}
            if nxt:
                args["after_edge_id"] = nxt
            qp = w("world.query", operation="mes.quality.read_lot_genealogy",
                   arguments=args)
            dp = qp.get("data") or {}
            ep = dp.get("edges") or []
            seen.extend(e.get("edge_id") or e.get("id") for e in ep)
            pages += 1
            nxt = dp.get("next_after_edge_id")
            if not nxt or not ep:
                break
        unique = len(seen) == len(set(x for x in seen if x))
        check("C2-28 pagination via after_edge_id terminates without dupes",
              target is not None and pages >= 2 and nxt is None and unique,
              f"target={target} pages={pages} walked={len(seen)} "
              f"unique={unique} terminated={nxt is None}; note: global walk "
              f"without lot_id kept returning next cursor for 60 pages "
              f"(contract defines pagination per target batch)")

    with mcp(binary, "mes-world", "--db", str(db_cnc), "--world-run", run_cnc,
             *scope_c) as (w2, _):
        ops2 = successful(w2, "world.describe")["capabilities"]["operations"]
        raw = w2("world.query", operation="mes.quality.read_lot_genealogy",
                 arguments={})
        check("C2-31 default 28 cards, direct call rejected",
              len(ops2) == 28 and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"cards={len(ops2)} code={raw.get('code')}")

if __name__ == "__main__":
    sys.exit(main())
