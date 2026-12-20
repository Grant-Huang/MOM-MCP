#!/usr/bin/env python3
"""Issue #516 chain 1 (quality) live acceptance driver.

Runs on a fixed checkout (master b94ea62). Isolated temp state only:
no publication, no binding change, no real system writes.

Stage A: generation (#487) - trusted scenario sampling_v1, snapshot resume,
         independent recomputation of the fixed reference numbers.
Stage B: query (#475/#476/#477) - mes-world with the three quality flags,
         default-card guard without flags, read-only scope, deterministic reads.
"""
import json
import shutil
import subprocess
import sys
from pathlib import Path

# Resolve the checkout root so the driver runs from any clone.
WT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(WT / "scripts"))
from run_weekly_des import configure_shifts, mcp, save_json, successful  # noqa: E402

binary = WT / "target/debug/mom-mcp"
OUT = WT / ".acceptance/quality-chain"
REPORT = []


def check(name, ok, detail):
    REPORT.append({"check": name, "ok": bool(ok), "detail": detail})
    print(("PASS " if ok else "FAIL ") + name + " :: " + detail)


def definition(scenario_id, calibrated):
    d = json.loads((WT / "fixtures/wa-cnc.json").read_text())
    d["scenario_id"] = scenario_id
    d["version"] = 1
    d["manufacturing"]["machining_duration_minutes"] = 1
    d["manufacturing"]["assembly_duration_minutes"] = 1
    d["manufacturing"]["automatic_inspection"]["duration_minutes"] = 2
    d["manufacturing"]["automatic_inspection"]["reject_every"] = 2
    facts = {"rework_minutes": 3, "scrap_every": 2,
             "failed_characteristics": ["DIAMETER"],
             "sampling_v1": {"seed": 42, "disturbed_start": False,
                             "calibrated": calibrated, "missing_trial": False}}
    d["manufacturing"]["automatic_inspection"]["quality_facts"] = facts
    d["manufacturing"]["initial_stock"] = 5000
    d["event_rules"][0]["delay"] = {"distribution": "uniform",
                                    "min_minutes": 1.1, "max_minutes": 1.2}
    return d


def register(db, d):
    folder = OUT / "tmp-register"
    folder.mkdir(parents=True, exist_ok=True)
    file = folder / "definition.json"
    file.write_text(json.dumps(d))
    r = subprocess.run([str(binary), "register-scenario", "--db", str(db),
                        "--file", str(file)], capture_output=True, text=True)
    shutil.rmtree(folder, ignore_errors=True)
    assert r.returncode == 0, r.stderr
    return d["scenario_id"]


def read_all_events(ctl, run):
    """read_events pages at limit<=100; walk cursors to the end."""
    events, after = [], 0
    while True:
        page = successful(ctl, "read_events", run_id=run, after=after, limit=100)
        batch = page["events"]
        if not batch:
            break
        events.extend(batch)
        after = batch[-1]["cursor"]
        if len(batch) < 100:
            break
    return events


def trusted_facts(db, settings, scenario_id):
    """Open a run, advance, snapshot, resume, inspect - returns facts."""
    scope = ["--production-site", "SITE-A",
             "--production-settings-db", str(settings)]

    def step_to(host, run, start, target):
        """advance_to commits exactly one minute per call (bounded DES)."""
        result = None
        for minute in range(start, target + 1):
            result = successful(host, "advance_to", run_id=run,
                                target_minute=minute)
        return result

    with mcp(binary, "stdio", "--db", str(db), "--world-execute",
             *scope) as (host, _):
        run = successful(host, "open_scenario", scenario_id=scenario_id,
                         version=1)["run_id"]
        a200 = step_to(host, run, 1, 200)
        assert a200["committed_minute"] == 200, a200
        saved = successful(host, "save_snapshot", run_id=run,
                           idempotency_key="accept516-snap",
                           expected_committed_minute=200,
                           expected_event_cursor=a200["event_cursor"],
                           expected_business_cursor=a200["business_cursor"])
        restored = successful(host, "open_from_snapshot",
                              snapshot_id=saved["snapshot_id"],
                              idempotency_key="accept516-restore")
        fork = restored["run_id"]
        a240 = step_to(host, run, 201, 240)
        f240 = step_to(host, fork, 201, 240)
    with mcp(binary, "stdio", "--db", str(db), "--scenario-tools",
             "--control-tools", *scope) as (ctl, _):
        insp_run = successful(ctl, "inspect_run", run_id=run)
        insp_fork = successful(ctl, "inspect_run", run_id=fork)
        ev_run = read_all_events(ctl, run)
        ev_fork = read_all_events(ctl, fork)
    return {
        "run": run, "fork": fork,
        "advance_240": a240, "fork_240": f240,
        "inspect_run": insp_run, "inspect_fork": insp_fork,
        "events_run": ev_run, "events_fork": ev_fork,
    }


def recompute(first_events, lo, hi):
    """Independent recomputation over raw sample values in [lo, hi)."""
    rows = [e for e in first_events
            if lo <= e["minute"] < hi and "measurement" in e["payload"]]
    samples = [e["payload"]["measurement"] for e in rows]
    defects, opps, fails, units, failed_units = 0, 0, [], 0, 0
    for e in rows:
        m = e["payload"]["measurement"]
        q = e["payload"].get("quantity") or 1
        units += q
        bad = [k for k, v in m["values"].items()
               if not (m["lower"] <= v <= m["upper"])]
        opps += m["opportunities"]
        if bad:
            fails.append((m["sample_id"], bad))
            defects += len(bad)
            failed_units += q
    return {"samples": samples, "defects": defects, "opps": opps,
            "fails": fails, "units": units, "failed_units": failed_units,
            "lots": len(samples)}


def stage_a(db, settings):
    scen = definition("wa-quality-516", calibrated=True)
    save_json(OUT / "definition.json", scen)
    register(db, scen)
    configure_shifts(binary, settings, scen)
    facts = trusted_facts(db, settings, "wa-quality-516")
    save_json(OUT / "trusted_facts.json", facts)

    ev = facts["events_run"]
    evf = facts["events_fork"]
    check("A1 resume determinism",
          json.dumps(ev, sort_keys=True) == json.dumps(evf, sort_keys=True),
          f"run {len(ev)} events vs fork {len(evf)} events")

    insp = [e for e in ev if e["kind"] == "quality_inspection_completed"]
    first = [e for e in insp if e["payload"].get("stage") == "first"]
    reinsp = [e for e in insp if e["payload"].get("stage") == "reinspection"]
    n_meas = sum(1 for e in first if "measurement" in e["payload"])
    check("A2 first-inspection sample count >= 100", n_meas >= 100,
          f"first inspections with measurement: {n_meas}")

    ref = [e["payload"]["measurement"] for e in first
           if "measurement" in e["payload"]][:100]
    fails, defects, opps = [], 0, 0
    for m in ref:
        bad = [k for k, v in m["values"].items()
               if not (m["lower"] <= v <= m["upper"])]
        opps += m["opportunities"]
        if bad:
            fails.append((m["sample_id"], bad))
            defects += len(bad)
    dpu, dpmo, rate = defects / 100, defects * 1_000_000 / opps, len(fails) / 100
    check("A3 fixed reference 100/500/3/4",
          (opps, len(fails), defects) == (500, 3, 4),
          f"opportunities={opps} failing_items={len(fails)} defects={defects} "
          f"fails={fails}")
    check("A4 DPU/DPMO/defect-rate recomputed",
          abs(dpu - 0.04) < 1e-9 and abs(dpmo - 8000.0) < 1e-9
          and abs(rate - 0.03) < 1e-9,
          f"DPU={dpu} DPMO={dpmo} rate={rate}")

    revs = [m["spec_revision"] for m in ref]
    check("A5 spec revision flips at sample 80/81",
          revs[79] == 1 and revs[80] == 2 and len(set(revs[:80])) == 1,
          f"sample80 rev={revs[79]} sample81 rev={revs[80]}")

    re_opps = [e["payload"]["measurement"]["opportunities"] for e in reinsp
               if "measurement" in e["payload"]]
    check("A6 recheck opportunities all zero",
          all(o == 0 for o in re_opps) and len(re_opps) > 0,
          f"reinspections={len(re_opps)} opportunities={sorted(set(re_opps))}")

    study = next((e["payload"]["gauge_study"] for e in first
                  if "gauge_study" in e["payload"]), None)
    rows = study["records"] if study else []
    cells = {(r["part"], r["appraiser"], r["trial"]) for r in rows}
    pairs = {}
    for r in rows:
        pairs.setdefault((r["part"], r["appraiser"]),
                         [None, None])[r["trial"] - 1] = r["value"]
    ss = sum((v[0] - v[1]) ** 2 for v in pairs.values() if None not in v)
    rep_var = ss / (2 * len(pairs)) if pairs else None
    check("A7 gauge study 60 balanced records",
          study is not None and len(rows) == 60 and len(cells) == 60
          and len(pairs) == 30,
          f"records={len(rows)} unique_cells={len(cells)} pairs={len(pairs)}")
    check("A8 repeatability variance 1.95 um^2 recomputed",
          rep_var is not None and abs(rep_var - 1.95) < 1e-9,
          f"sum_sq_diff={ss} repeatability={rep_var}")

    rework_run = [e for e in ev if e["kind"] == "quality_rework_started"]
    rework_fork = [e for e in evf if e["kind"] == "quality_rework_started"]
    check("A9 rework across snapshot not double counted",
          len(rework_run) == len(rework_fork) and len(rework_run) > 0,
          f"run rework={len(rework_run)} fork rework={len(rework_fork)}")
    return facts, first, insp


def stage_b(db, settings, run, first_events):
    committed = 240
    scope = ["--production-site", "SITE-A",
             "--production-settings-db", str(settings)]
    flags = ["--world-quality-yield", "--world-quality-measurements",
             "--world-quality-spc"]

    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run,
             *scope, *flags) as (w, _):
        ops = successful(w, "world.describe")["capabilities"]["operations"]
        save_json(OUT / "describe_on.json", ops)
        ids = [o["id"] for o in ops]
        check("B1 cards 28+3 with flags", len(ops) == 31, f"cards={len(ops)}")
        contracts = {"mes.quality.read_yield": "quality_yield@1",
                     "mes.quality.read_measurements": "quality_measurements@1",
                     "mes.quality.read_spc": "quality_spc@1"}
        for op, contract in contracts.items():
            row = next((o for o in ops if o["id"] == op), None)
            check(f"B2 {op} enabled with contract",
                  row is not None and row.get("status") == "enabled"
                  and row.get("produces") == contract,
                  f"status={row and row.get('status')} "
                  f"produces={row and row.get('produces')}")

        # Yield over the whole committed window vs my recomputation.
        rc = recompute(first_events, 0, committed)
        inspected, defects, opps = rc["units"], rc["defects"], rc["opps"]
        exp_dpu = defects / inspected if inspected else None
        exp_dpmo = defects * 1e6 / opps if opps else None
        q1 = w("world.query", operation="mes.quality.read_yield",
                        arguments={"from_minute": 0, "to_minute": committed})
        q2 = w("world.query", operation="mes.quality.read_yield",
                        arguments={"from_minute": 0, "to_minute": committed})
        save_json(OUT / "read_yield.json", q1)
        d = q1["data"]
        env_keys = sorted(set(q1) | set(q2))
        env_diff = [k for k in env_keys
                    if json.dumps(q1.get(k), sort_keys=True)
                    != json.dumps(q2.get(k), sort_keys=True)]
        check("B3 yield deterministic read-only",
              q1["data"] == q2["data"]
              and d["committed_minute"] == committed
              and d["time_base"] == "run_virtual_minute",
              f"committed={d['committed_minute']} "
              f"time_base={d['time_base']} envelope_varying={env_diff}")
        check("B4 yield numbers match trusted recomputation",
              d["inspected_quantity"] == inspected
              and d["defect_count"] == defects
              and d["opportunities"] == opps
              and abs(d["dpu"] - exp_dpu) < 1e-9
              and abs(d["dpmo"] - exp_dpmo) < 1e-6,
              f"query(insp={d['inspected_quantity']},def={d['defect_count']},"
              f"opp={d['opportunities']},dpu={d['dpu']},dpmo={d['dpmo']}) vs "
              f"mine(insp={inspected},def={defects},opp={opps},"
              f"dpu={exp_dpu},dpmo={exp_dpmo})")
        f = d.get("funnel", {})
        check("B4b funnel rework/scrap accounting consistent",
              f.get("final_passed_quantity")
              == f.get("first_passed_quantity") + f.get("rework_quantity")
              - f.get("scrap_quantity"),
              f"funnel={json.dumps(f)}")
        pareto = d.get("pareto", [])
        ptotal = sum(p.get("defect_count", 0) for p in pareto)
        check("B5 pareto total equals defect instances",
              ptotal == defects and len(pareto) > 0,
              f"pareto={json.dumps(pareto)[:160]} total={ptotal}")
        rty = d.get("rty")
        check("B6 RTY reported or honestly null",
              rty is None or isinstance(rty, (int, float)),
              f"rty={json.dumps(rty)[:160]}")
        qe = w("world.query", operation="mes.quality.read_yield",
                        arguments={"from_minute": 0, "to_minute": 1})
        de = qe["data"]
        check("B7 empty window zero and null metrics",
              de["inspected_quantity"] == 0 and de["dpu"] is None
              and de["dpmo"] is None,
              f"inspected={de['inspected_quantity']} dpu={de['dpu']} "
              f"dpmo={de['dpmo']}")

        # Measurements: series, spec segments, unit conversion, MSA.
        qm = w("world.query",
                        operation="mes.quality.read_measurements",
                        arguments={"from_minute": 0, "to_minute": committed,
                                   "characteristic": "diameter", "limit": 50,
                                   "unit": "um"})
        save_json(OUT / "read_measurements.json", qm)
        dm = qm["data"]
        specs = dm.get("specs", [])
        has_rev1 = any(s.get("spec_revision") == 1 and s.get("upper") == 10020
                       for s in specs)
        has_rev2 = any(s.get("spec_revision") == 2 and s.get("upper") == 10018
                       for s in specs)
        check("B8 measurement specs segmented by revision at measurement time",
              has_rev1 and has_rev2,
              f"specs={json.dumps(specs)[:220]}")
        msa = dm.get("msa", {})
        comp = msa.get("components") or {}
        check("B9 MSA anova_crossed 60 records repeatability 1.95",
              msa.get("method") == "anova_crossed"
              and msa.get("record_count") == 60
              and abs(comp.get("repeatability_variance", -1) - 1.95) < 1e-9
              and comp.get("repeatability_denominator") == 30,
              f"method={msa.get('method')} records={msa.get('record_count')} "
              f"components={json.dumps(comp)[:200]}")
        qmc = w("world.query",
                         operation="mes.quality.read_measurements",
                         arguments={"from_minute": 0, "to_minute": committed,
                                    "characteristic": "diameter", "limit": 50,
                                    "unit": "mm"})
        dmc = qmc["data"]
        s0 = dmc["series"][0]
        conv_ok = abs(s0["value"] - s0["recorded_value"] / 1000.0) < 1e-9
        merged = dmc.get("merged", {})
        check("B10 um to mm fixed-factor conversion",
              conv_ok and merged.get("unit") == "mm",
              f"value={s0['value']} recorded={s0['recorded_value']} "
              f"merged={json.dumps(merged)[:120]}")
        bad_unit = w("world.query", operation="mes.quality.read_measurements",
                     arguments={"from_minute": 0, "to_minute": committed,
                                "characteristic": "diameter", "limit": 50,
                                "unit": "inch"})
        check("B11 non-convertible unit rejected",
              bad_unit.get("ok") is False and bool(bad_unit.get("code")),
              f"code={bad_unit.get('code')}")

        # SPC: chart, frozen baseline, cross-window and mixed spec refusal.
        qs = w("world.query", operation="mes.quality.read_spc",
                        arguments={"from_minute": 0, "to_minute": committed,
                                   "characteristic": "diameter"})
        save_json(OUT / "read_spc_full.json", qs)
        ds = qs["data"]
        attrs = ds["attributes"]
        offset = attrs["next_attribute_offset"]
        seen = len(attrs["p"]["points"])
        while offset is not None:
            assert offset == seen and seen < attrs["point_count"]
            page = w("world.query", operation="mes.quality.read_spc",
                     arguments={"from_minute": 0, "to_minute": committed,
                                "characteristic": "diameter",
                                "attribute_offset": offset})["data"]["attributes"]
            size = len(page["p"]["points"])
            assert size > 0
            for kind in ("p", "np", "c", "u"):
                assert len(page[kind]["points"]) == size
                assert page[kind]["center"] == attrs[kind]["center"]
            seen += size
            offset = page["next_attribute_offset"]
        check("B12a aligned attribute pages preserve full-window centers",
              seen == attrs["point_count"] and seen > 24, f"points={seen}")
        check("B12 SPC no certification, spec vs control limits separated",
              ds["capability"]["certified"] is False
              and ds["capability"].get(
                  "specification_limits_are_not_control_limits") is True
              and isinstance(ds.get("specification"), dict)
              and isinstance(ds.get("control_limits"), dict)
              and ds["capability"].get("status") == "mixed_specifications"
              and ds["capability"].get("cpk") is None,
              f"capability={json.dumps(ds['capability'])[:200]}")
        chart_full = ds.get("chart", {})

        # Minute of LOT-80 (last rev1) and LOT-81..82 (first rev2 samples).
        min_by_lot = {e["payload"]["measurement"]["sample_id"]: e["minute"]
                      for e in first_events if "measurement" in e["payload"]}
        last_rev1 = min_by_lot["LOT-80"]
        first_rev2 = min_by_lot["LOT-81"]
        base = (0, last_rev1 + 1)
        cross = (min_by_lot["LOT-82"], min_by_lot["LOT-85"] + 1)
        qs_frozen = w("world.query", operation="mes.quality.read_spc",
                               arguments={"from_minute": cross[0],
                                          "to_minute": cross[1],
                                          "baseline_from_minute": base[0],
                                          "baseline_to_minute": base[1],
                                          "characteristic": "diameter"})
        qs_frozen2 = w("world.query", operation="mes.quality.read_spc",
                                arguments={"from_minute": cross[0],
                                           "to_minute": cross[1],
                                           "baseline_from_minute": base[0],
                                           "baseline_to_minute": base[1],
                                           "characteristic": "diameter"})
        save_json(OUT / "read_spc_crosswindow.json", qs_frozen)
        df = qs_frozen["data"]
        ch = df.get("chart", {})
        status = df.get("capability", {}).get("status")
        strip = lambda r: json.dumps(
            {k: v for k, v in r.items()
             if k not in ("as_of", "time_context")}, sort_keys=True)
        frozen_identical = strip(qs_frozen) == strip(qs_frozen2)
        if not frozen_identical:
            dk = [k for k in set(qs_frozen) | set(qs_frozen2)
                  if json.dumps(qs_frozen.get(k), sort_keys=True)
                  != json.dumps(qs_frozen2.get(k), sort_keys=True)]
            print("DEBUG B13 differing keys:", dk)
            for k in dk:
                va, vb = qs_frozen.get(k), qs_frozen2.get(k)
                if isinstance(va, dict):
                    dd = [kk for kk in set(va) | set(vb)
                          if json.dumps(va.get(kk), sort_keys=True)
                          != json.dumps(vb.get(kk), sort_keys=True)]
                    for kk in dd:
                        print("  ", k, kk, str(va.get(kk))[:100], "VS",
                              str(vb.get(kk))[:100])
        check("B13 frozen baseline keeps control limits stable across calls",
              df.get("baseline_frozen") is True and frozen_identical,
              f"baseline_frozen={df.get('baseline_frozen')} status={status} "
              f"chart={json.dumps(ch)[:160]}")
        # Cross-window spec change must refuse capability indices and keep
        # limits equal to the baseline-only window's limits.
        qs_base_only = w("world.query",
                                  operation="mes.quality.read_spc",
                                  arguments={"from_minute": base[0],
                                             "to_minute": base[1],
                                             "baseline_from_minute": base[0],
                                             "baseline_to_minute": base[1],
                                             "characteristic": "diameter"})
        db_only = qs_base_only["data"]
        ch_base = db_only.get("chart", {})
        limits_frozen = (ch.get("center") == ch_base.get("center")
                         and ch.get("ucl") == ch_base.get("ucl")
                         and ch.get("lcl") == ch_base.get("lcl"))
        refused = (status in ("specification_changed", "mixed_specifications")
                   and db_only["capability"].get("cpk") is not None
                   and df["capability"].get("cpk") is None)
        check("B14 cross-window spec change refused, limits frozen",
              refused and limits_frozen,
              f"status={status} cpk_base={db_only['capability'].get('cpk')} "
              f"cpk_cross={df['capability'].get('cpk')} "
              f"limits_frozen={limits_frozen}")
        mixed = (min_by_lot["LOT-79"], min_by_lot["LOT-82"] + 1)
        qs_mixed = w("world.query", operation="mes.quality.read_spc",
                              arguments={"from_minute": mixed[0],
                                         "to_minute": mixed[1],
                                         "characteristic": "diameter"})
        dmx = qs_mixed["data"]
        check("B15 monitoring window mixing specs refused",
              dmx["capability"].get("status") == "mixed_specifications"
              and dmx["capability"].get("cpk") is None
              and dmx["capability"]["certified"] is False,
              f"status={dmx['capability'].get('status')} "
              f"cpk={dmx['capability'].get('cpk')}")

        det2 = w("world.query", operation="mes.quality.read_spc",
                          arguments={"from_minute": 0, "to_minute": committed,
                                     "characteristic": "diameter"})
        check("B16 same window identical result, run not advanced",
              det2["data"] == ds
              and det2["data"]["committed_minute"] == committed,
              f"committed={det2['data']['committed_minute']}")

    # Default-card guard without flags.
    with mcp(binary, "mes-world", "--db", str(db), "--world-run", run,
             *scope) as (w2, _):
        ops2 = successful(w2, "world.describe")["capabilities"]["operations"]
        raw = w2("world.query", operation="mes.quality.read_yield",
                 arguments={"from_minute": 0, "to_minute": committed})
        check("B17 default cards stay 28, direct call rejected",
              len(ops2) == 28 and raw.get("ok") is False
              and raw.get("code") == "UNSUPPORTED_CAPABILITY",
              f"cards={len(ops2)} code={raw.get('code')}")


def stage_b_uncal(db2, settings2, run2):
    scope = ["--production-site", "SITE-A",
             "--production-settings-db", str(settings2)]
    with mcp(binary, "mes-world", "--db", str(db2), "--world-run", run2,
             *scope, "--world-quality-measurements") as (w, _):
        qm = w("world.query",
                        operation="mes.quality.read_measurements",
                        arguments={"from_minute": 0, "to_minute": 30,
                                   "characteristic": "diameter", "limit": 50,
                                   "unit": "um"})
        save_json(OUT / "read_measurements_uncal.json", qm)
        msa = qm["data"].get("msa", {})
        comp = msa.get("components")
        rec = msa.get("record_count")
        check("B18 uncalibrated study degraded to raw records",
              comp is None or comp.get("repeatability_variance") is None,
              f"eligible={msa.get('eligible')} records={rec} "
              f"components={json.dumps(comp)[:160]}")


def main():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)

    db = OUT / "quality.sqlite"
    settings = OUT / "settings.sqlite"
    facts, first, insp = stage_a(db, settings)
    stage_b(db, settings, facts["run"], first)

    # Degraded calibration run (small window, first inspection ~minute 6).
    db2 = OUT / "quality-uncal.sqlite"
    settings2 = OUT / "settings-uncal.sqlite"
    scen2 = definition("wa-quality-516-uncal", calibrated=False)
    register(db2, scen2)
    configure_shifts(binary, settings2, scen2)
    scope = ["--production-site", "SITE-A",
             "--production-settings-db", str(settings2)]
    with mcp(binary, "stdio", "--db", str(db2), "--world-execute",
             *scope) as (h, _):
        run2 = successful(h, "open_scenario",
                          scenario_id="wa-quality-516-uncal",
                          version=1)["run_id"]
        for minute in range(1, 31):
            successful(h, "advance_to", run_id=run2, target_minute=minute)
    stage_b_uncal(db2, settings2, run2)

    save_json(OUT / "report.json",
              {"sha": "b94ea62f1fb938f6d9e4f31b5495bd6ee4234589",
               "checks": REPORT})
    failed = [r for r in REPORT if not r["ok"]]
    print(f"\n== chain1 live: {len(REPORT) - len(failed)}/{len(REPORT)} "
          f"checks passed ==")
    for r in failed:
        print("FAILED:", r["check"], "::", r["detail"][:220])
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
