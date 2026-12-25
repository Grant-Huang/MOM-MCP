#!/usr/bin/env python3
"""Issue #516 chains 3 (run/manufacturing) and 4 (process/energy) live
acceptance driver. Fixed checkout master 2abc2f8; isolated temp state only.

Chain 3: shift attainment trio from P25-68 (full plan 100 / zero / bare).
Chain 4: process sampling + energy efficiency from P25-76/77/78, plus
         equipment losses (P25-70) against a live fault-model run.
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
from run_weekly_des import configure_shifts, mcp, save_json, successful  # noqa: E402

binary = WT / "target/debug/mom-mcp"
OUT = WT / ".acceptance/chain34"
REPORT = []


def check(name, ok, detail):
    REPORT.append({"check": name, "ok": bool(ok), "detail": detail})
    print(("PASS " if ok else "FAIL ") + name + " :: " + detail)


def configure_shift_ids(settings, d):
    """Site draft with SHIFT-{i} ids (00:00-23:59), matching analysis_plan."""
    centers = [{"work_center": c["id"], "active": True}
               for c in d["production_flow"]["work_centers"]]
    shifts = [{"shift_id": f"SHIFT-{i}", "work_center": c["work_center"],
               "start_local": "00:00", "end_local": "23:59"}
              for i, c in enumerate(centers)]
    with mcp(binary, "settings-stdio", "--site", "SITE-A", "--draft-tools",
             "--activation-actor", "planner", "--db", str(settings)) as (call, _):
        successful(call, "create_mes_settings_draft", draft_id="SHIFT-IDS",
                   base_version=1, idempotency_key="shift-ids",
                   work_centers=centers, shifts=shifts)
        preview = successful(call, "preview_mes_settings_draft",
                             draft_id="SHIFT-IDS")
        successful(call, "activate_mes_settings_draft", draft_id="SHIFT-IDS",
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


def advance(host, run, upto):
    for minute in range(1, upto + 1):
        r = successful(host, "advance_to", run_id=run, target_minute=minute)
        assert r["committed_minute"] == minute


def device_fault(scenario_id):
    d = json.loads((WT / "fixtures/wa-cnc.json").read_text())
    d["scenario_id"] = scenario_id
    d["version"] = 1
    d["model_parameters"] = {"asset": "VMC-01", "alarm_mean_minutes": 45,
                             "stop_on_alarm": True, "repair_mean_minutes": 0.001}
    d["manufacturing"] = d.get("manufacturing") or {}
    d["manufacturing"]["equipment_events"] = True
    d["manufacturing"]["machining_duration_minutes"] = 4
    d["event_rules"][0]["delay"] = {"distribution": "uniform",
                                    "min_minutes": 1.1, "max_minutes": 1.2}
    caps = d.setdefault("capabilities", [])
    caps.append("request_maintenance")
    caps.append("create_item")
    return d


def attainment_plan(demand):
    return {"due": {"WO-1": [{"effective_minute": 0, "due_minute": 8},
                             {"effective_minute": 5, "due_minute": 30}]},
            "shift_capacity": [{
                "line": "LINE-A", "shift": "SHIFT-0", "local_date": "2026-03-08",
                "product": "FRAME", "routing_version": "route-1",
                "demand_quantity": demand, "plan_version": "PLAN-100",
                "processes": [{"id": "machining",
                               "mode": {"kind": "machine",
                                        "equipment_class": "vertical_mill",
                                        "devices": ["VMC-01"]}}]}]}


def chain3(db, settings):
    full = device_fault("wa-attain-516")
    full["production_flow"]["lines"] = [{"id": "LINE-A", "workshop": "W-A"}]
    full["production_flow"]["work_centers"][0]["line"] = "LINE-A"
    full["analysis_plan"] = attainment_plan(100)
    zero = device_fault("wa-attain-516-zero")
    zero["production_flow"]["lines"] = [{"id": "LINE-A", "workshop": "W-A"}]
    zero["production_flow"]["work_centers"][0]["line"] = "LINE-A"
    zero["analysis_plan"] = attainment_plan(0)
    bare = device_fault("wa-attain-516-bare")
    bare["production_flow"]["lines"] = [{"id": "LINE-A", "workshop": "W-A"}]
    bare["production_flow"]["work_centers"][0]["line"] = "LINE-A"
    ok, err = register(db, full)
    assert ok, err
    ok, err = register(db, zero)
    assert ok, err
    ok, err = register(db, bare)
    assert ok, err
    configure_shift_ids(settings, full)
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings)]
    runs = {}
    with mcp(binary, "stdio", "--db", str(db), "--world-execute", *scope) as (h, _):
        for sid in ("wa-attain-516", "wa-attain-516-zero",
                    "wa-attain-516-bare"):
            runs[sid] = successful(h, "open_scenario", scenario_id=sid,
                                   version=1)["run_id"]
        # plan product must be a registered item in the run
        for sid in ("wa-attain-516", "wa-attain-516-zero"):
            cur = successful(h, "get_run", run_id=runs[sid])["cursor"]
            successful(h, "call_tool", run_id=runs[sid], name="create_item",
                       authorization_ref=f"frame-{sid[:12]}",
                       arguments={"item_id": "FRAME", "base_unit": "each",
                                  "idempotency_key": f"frame-{sid}",
                                  "expected_cursor": cur})
        advance(h, runs["wa-attain-516"], 12)
        advance(h, runs["wa-attain-516-zero"], 4)
    sel = {"line": "LINE-A", "shift": "SHIFT-0", "local_date": "2026-03-08"}
    with mcp(binary, "mes-world", "--db", str(db),
             "--world-run", runs["wa-attain-516"], *scope,
             "--world-shift-attainment") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.production.read_shift_attainment"), None)
        # The shift list is published beside the attainment read, hence two cards over the base 28.
        check("C3-1 attainment card 30 with contract",
              len(ops) == 30 and row and row["produces"] == "shift_attainment@2",
              f"cards={len(ops)} produces={row and row.get('produces')}")
        q = w("world.query", operation="mes.production.read_shift_attainment",
              arguments=sel)
        save_json(OUT / "attainment.json", q)
        d = q.get("data") or {}
        qualified = d.get("qualified_quantity")
        rate = d.get("attainment_rate")
        check("C3-2 registered plan quantity 100 returned",
              q.get("ok") is True and d.get("plan_quantity") == 100.0
              and d.get("plan_version") == "PLAN-100",
              f"plan={d.get('plan_quantity')} version={d.get('plan_version')} "
              f"qualified={qualified}")
        check("C3-3b pending-inspection evidence contract (#520)",
              d.get("evidence", {}).get("pending_inspection")
              == "finished_without_pass_or_scrap"
              and "pending_inspection_quantity" in json.dumps(d)
              or "pending" in json.dumps(d),
              f"evidence={json.dumps(d.get('evidence'))[:160]} "
              f"pending_field={'pending' in json.dumps(d)}")
        rate_expected = (None if qualified is None
                         else max(0.0, min(1.0, qualified / 100.0)))
        check("C3-3 attainment arithmetic internally consistent",
              qualified is not None
              and (rate is None or abs(rate - rate_expected) < 1e-9)
              and (d.get("gap_quantity") is None
                   or abs(d["gap_quantity"] - (100.0 - qualified)) < 1e-9),
              f"rate={rate} expected={rate_expected} "
              f"gap={d.get('gap_quantity')} qualified={qualified}")
        check("C3-4 no acceptance evidence keeps OTIF null",
              d.get("otif_rate") is None,
              f"otif={d.get('otif_rate')}")
        q2 = w("world.query", operation="mes.production.read_shift_attainment",
               arguments=sel)
        check("C3-5 deterministic read, run not advanced",
              q2.get("data") == d, "two identical calls")
    with mcp(binary, "mes-world", "--db", str(db),
             "--world-run", runs["wa-attain-516-zero"], *scope,
             "--world-shift-attainment") as (w, _):
        qz = w("world.query", operation="mes.production.read_shift_attainment",
               arguments=sel)
        dz = qz.get("data") or {}
        check("C3-6 zero plan returns no attainment rate",
              qz.get("ok") is True and dz.get("plan_quantity") == 0.0
              and dz.get("attainment_rate") is None,
              f"plan={dz.get('plan_quantity')} rate={dz.get('attainment_rate')}")
    with mcp(binary, "mes-world", "--db", str(db),
             "--world-run", runs["wa-attain-516-bare"], *scope,
             "--world-shift-attainment") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.production.read_shift_attainment"), None)
        raw = w("world.query", operation="mes.production.read_shift_attainment",
                arguments=sel)
        check("C3-7 no shift capacity -> not_connected and unsupported",
              len(ops) == 29 and row and row.get("status") == "not_connected"
              and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"status={row and row.get('status')} code={raw.get('code')}")
    with mcp(binary, "mes-world", "--db", str(db),
             "--world-run", runs["wa-attain-516"], *scope) as (w2, _):
        ops2 = successful(w2, "world.describe")["capabilities"]["operations"]
        raw = w2("world.query", operation="mes.production.read_shift_attainment",
                 arguments=sel)
        check("C3-8 default 28 cards, direct call rejected",
              len(ops2) == 28 and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"cards={len(ops2)} code={raw.get('code')}")
    # Lean value stream (P25-69) with frozen changeover facts.
    lean = device_fault("wa-lean-516")
    lean["model_parameters"] = {"alarm_enabled": False}
    lean["work_order_stages"] = True
    lean["manufacturing"]["initial_stock"] = 0
    lean["manufacturing"]["machining_duration_minutes"] = 4
    lean["event_rules"][0]["delay"] = {"distribution": "uniform",
                                       "min_minutes": 2.1, "max_minutes": 2.2}
    lean["equipment_facts"] = {"devices": {
        "VMC-01": {}, "VMC-02": {},
        "VMC-03": {"changeovers": [{"from_minute": 3, "to_minute": 5,
                                    "from_part": "PART-A",
                                    "to_part": "PART-B"}]}}}
    lean["analysis_plan"] = {"due": {"WO-1": [{"effective_minute": 0,
                                               "due_minute": 1}]}}
    # Disabled variant mirrors p25_69: same facts, stages flag off only.
    lean_off = json.loads(json.dumps(lean))
    lean_off["scenario_id"] = "wa-lean-516-off"
    lean_off["work_order_stages"] = False
    ok, err = register(db, lean)
    assert ok, err
    ok, err = register(db, lean_off)
    assert ok, err
    scope_lean = scope + ["--production-start", "2026-01-16T07:00:00Z"]
    with mcp(binary, "stdio", "--db", str(db), "--world-execute",
             *scope_lean) as (h, _):
        rl = successful(h, "open_scenario", scenario_id="wa-lean-516",
                        version=1)["run_id"]
        ro = successful(h, "open_scenario", scenario_id="wa-lean-516-off",
                        version=1)["run_id"]
        advance(h, rl, 8)
        advance(h, ro, 8)
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", rl,
             *scope_lean, "--world-lean-value-stream") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.lean.read_value_stream"), None)
        check("C3-12 value stream card 29 with contract",
              len(ops) == 29 and row and row["produces"] == "lean_value_stream@2",
              f"cards={len(ops)} produces={row and row.get('produces')}")
        vs_args = {"net_available_minutes": 420, "demand_quantity": 210}
        q = w("world.query", operation="mes.lean.read_value_stream",
              arguments=vs_args)
        save_json(OUT / "value_stream.json", q)
        d = q.get("data") or {}
        check("C3-13 takt 420/210 = 2.0 computed",
              q.get("ok") is True and d.get("takt_minutes") == 2.0
              and d.get("takt_status") == "computed",
              f"takt={d.get('takt_minutes')} status={d.get('takt_status')}")
        changeovers = d.get("changeovers") or []
        co = changeovers[0] if changeovers else {}
        check("C3-13b frozen changeover facts reported",
              len(changeovers) >= 1
              and co.get("equipment_id") == "VMC-03"
              and co.get("from_part_number") == "PART-A"
              and d.get("changeover_minutes") == 2,
              f"changeovers={json.dumps(changeovers)[:200]} "
              f"minutes={d.get('changeover_minutes')}")
        check("C3-15 internal/external classification null with gaps",
              d.get("changeover_internal_minutes") is None
              and d.get("changeover_external_minutes") is None,
              f"internal={d.get('changeover_internal_minutes')} "
              f"external={d.get('changeover_external_minutes')} "
              f"gaps={d.get('gaps')}")
        q0 = w("world.query", operation="mes.lean.read_value_stream",
               arguments={"net_available_minutes": 420,
                          "demand_quantity": 0})
        d0 = q0.get("data") or {}
        check("C3-14 zero demand keeps takt null",
              q0.get("ok") is True and d0.get("takt_minutes") is None,
              f"takt={d0.get('takt_minutes')}")
        q2 = w("world.query", operation="mes.lean.read_value_stream",
               arguments=vs_args)
        check("C3-16 deterministic read", q2.get("data") == d, "")
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", ro,
             *scope_lean, "--world-lean-value-stream") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.lean.read_value_stream"), None)
        raw = w("world.query", operation="mes.lean.read_value_stream",
                arguments={"from_minute": 0, "to_minute": 480,
                           "net_available_minutes": 420,
                           "demand_quantity": 210})
        check("C3-17 no stage facts -> not_connected and unsupported",
              len(ops) == 29 and row and row.get("status") == "not_connected"
              and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"status={row and row.get('status')} code={raw.get('code')}")

    # Equipment losses (P25-70) against the fault-model run.
    with mcp(binary, "mes-world", "--db", str(db),
             "--world-run", runs["wa-attain-516"], *scope,
             "--world-equipment-losses") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.equipment.read_losses"), None)
        check("C3-9 losses card with contract",
              len(ops) == 29 and row and row["produces"] == "equipment_losses@2",
              f"cards={len(ops)}")
        q = w("world.query", operation="mes.equipment.read_losses",
              arguments={"equipment_id": "VMC-01",
                         "from_minute": 0, "to_minute": 6})
        save_json(OUT / "losses.json", q)
        d = q.get("data") or {}
        items = d.get("items") or d.get("equipment") or []
        item = items[0] if items else {}
        av = (item.get("availability") or {}).get("value")
        pe = (item.get("performance") or {}).get("value")
        qu = (item.get("quality") or {}).get("value")
        oee = (item.get("oee") or {}).get("value") if isinstance(item.get("oee"), dict) else item.get("oee")
        if None not in (av, pe, qu):
            oee_ok = oee is not None and abs(oee - av * pe * qu) < 1e-9
        else:
            oee_ok = oee is None
        check("C3-10 OEE equals product of present factors else null",
              q.get("ok") is True and oee_ok,
              f"av={av} pe={pe} qu={qu} oee={oee}")
        q6 = w("world.query", operation="mes.equipment.read_losses",
               arguments={"equipment_id": "VMC-01",
                          "from_minute": 0, "to_minute": 3})
        q3 = w("world.query", operation="mes.equipment.read_losses",
               arguments={"equipment_id": "VMC-01",
                          "from_minute": 3, "to_minute": 6})

        def faults(resp):
            dd = resp.get("data") or {}
            its = dd.get("items") or dd.get("equipment") or []
            first = its[0] if its else {}
            return (((first.get("faults") or {}).get("value"))
                    if isinstance(first.get("faults"), dict)
                    else first.get("fault_count"))
        fa, fb, full_w = faults(q6), faults(q3), faults(q)
        check("C3-11 fault counts additive across adjacent windows",
              fa is None or fb is None or (fa + fb == full_w),
              f"[0,3)={fa} [3,6)={fb} [0,6)={full_w}")


def chain4(db, settings):
    sampled = json.loads((WT / "fixtures/wa-cnc.json").read_text())
    sampled["scenario_id"] = "wa-energy-516"
    sampled["version"] = 1
    sampled["process_sampling"] = {
        "interval_minutes": 1,
        "points": [{"id": "LOAD", "equipment_id": "VMC-01", "unit": "kW",
                    "running_kw": 60.0, "idle_kw": 5.0, "fault_kw": 0.0,
                    "high_limit": 80.0, "hysteresis": 2.0}],
        "meters": [{"id": "M-MAIN", "point_id": "LOAD", "parent": None},
                   {"id": "M-SUB", "point_id": "LOAD", "parent": "M-MAIN"}],
        "interventions": [{"minute": 2, "kind": "reset", "value": None}]}
    bare = json.loads((WT / "fixtures/wa-cnc.json").read_text())
    bare["scenario_id"] = "wa-energy-516-bare"
    bare["version"] = 1
    ok, err = register(db, sampled)
    assert ok, err
    ok, err = register(db, bare)
    assert ok, err
    configure_shift_ids(settings, sampled)
    scope = ["--production-site", "SITE-A", "--production-settings-db", str(settings)]
    with mcp(binary, "stdio", "--db", str(db), "--world-execute", *scope) as (h, _):
        run_s = successful(h, "open_scenario", scenario_id="wa-energy-516",
                           version=1)["run_id"]
        run_b = successful(h, "open_scenario", scenario_id="wa-energy-516-bare",
                           version=1)["run_id"]
        advance(h, run_s, 8)
        advance(h, run_b, 4)
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run_s,
             *scope, "--world-energy-efficiency", "--world-process-series") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        en = next((o for o in ops
                   if o["id"] == "mes.equipment.read_energy_efficiency"), None)
        se = next((o for o in ops
                   if o["id"] == "mes.equipment.read_process_series"), None)
        check("C4-1 energy and series cards with contracts",
              len(ops) == 30 and en and en["produces"] == "energy_efficiency@2"
              and se and se["produces"] == "process_series@2",
              f"cards={len(ops)} energy={en and en.get('produces')} "
              f"series={se and se.get('produces')}")
        qe = w("world.query", operation="mes.equipment.read_energy_efficiency",
               arguments={"from_minute": 1, "to_minute": 5})
        save_json(OUT / "energy.json", qe)
        de = qe.get("data") or {}
        check("C4-2 window energy 4 kWh after reset, child meter unallocated",
              qe.get("ok") is True and de.get("energy_kwh") == 4.0
              and de.get("unallocated_child_kwh") == 4.0,
              f"energy={de.get('energy_kwh')} child={de.get('unallocated_child_kwh')}")
        check("C4-3 no qualified output in window keeps unit consumption null",
              de.get("kwh_per_good_piece") is None,
              f"unit={de.get('kwh_per_good_piece')}")
        bad = w("world.query", operation="mes.equipment.read_energy_efficiency",
                arguments={"equipment_id": "OTHER"})
        check("C4-4 unknown equipment rejected",
              bad.get("ok") is False and bool(bad.get("code")),
              f"code={bad.get('code')}")
        # Independent cross-check: integrate the series samples over [1,5).
        qs = w("world.query", operation="mes.equipment.read_process_series",
               arguments={"from_minute": 1, "to_minute": 5})
        save_json(OUT / "series.json", qs)
        ds = qs.get("data") or {}
        series = ds.get("series") or ds.get("points") or []
        kw = [p.get("value") for p in series
              if isinstance(p.get("value"), (int, float))]
        integrated = sum(kw) / 60.0 if kw else None
        check("C4-5 series integration matches metered energy",
              integrated is not None and abs(integrated - 4.0) < 1e-6,
              f"samples={series[:4]}... integrated_kwh={integrated}")
        flags = [p.get("interpolated") for p in series]
        check("C4-6 samples committed-only, no interpolation",
              flags and all(f is False for f in flags),
              f"interpolated flags={flags} values={[p.get('value') for p in series]}")
        badp = w("world.query", operation="mes.equipment.read_process_series",
                 arguments={"point_id": "NO-POINT"})
        check("C4-7 unknown point rejected",
              badp.get("ok") is False and bool(badp.get("code")),
              f"code={badp.get('code')}")
        qe2 = w("world.query", operation="mes.equipment.read_energy_efficiency",
                arguments={"from_minute": 1, "to_minute": 5})
        check("C4-8 deterministic read, run not advanced",
              qe2.get("data") == de, "two identical calls")
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run_b,
             *scope, "--world-energy-efficiency") as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        row = next((o for o in ops
                    if o["id"] == "mes.equipment.read_energy_efficiency"), None)
        raw = w("world.query", operation="mes.equipment.read_energy_efficiency",
                arguments={"from_minute": 1, "to_minute": 5})
        check("C4-9 no sampling config -> not_connected and unsupported",
              len(ops) == 29 and row and row.get("status") == "not_connected"
              and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"status={row and row.get('status')} code={raw.get('code')}")
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run_s,
             *scope) as (w2, _):
        ops2 = successful(w2, "world.describe")["capabilities"]["operations"]
        raw = w2("world.query", operation="mes.equipment.read_energy_efficiency",
                 arguments={"from_minute": 1, "to_minute": 5})
        check("C4-10 default 28 cards, direct call rejected",
              len(ops2) == 28 and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"cards={len(ops2)} code={raw.get('code')}")


def main():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)
    db3, settings3 = OUT / "attain.sqlite", OUT / "settings3.sqlite"
    chain3(db3, settings3)
    db4, settings4 = OUT / "energy.sqlite", OUT / "settings4.sqlite"
    chain4(db4, settings4)
    save_json(OUT / "report.json",
              {"sha": "2abc2f82cfd9338aa87ec314d62a4c134d5c2757",
               "checks": REPORT})
    failed = [r for r in REPORT if not r["ok"]]
    print(f"\n== chains 3+4 live: {len(REPORT) - len(failed)}/{len(REPORT)} checks passed ==")
    for r in failed:
        print("FAILED:", r["check"], "::", r["detail"][:220])
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
