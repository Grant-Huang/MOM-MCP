"""Exercise both external receipt shapes with the real DES and no external service."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import tempfile
from unittest.mock import patch

from preheat_evidence import first_pass
import run_external_preheat as worker
from run_weekly_des import ROOT, save_json

binary = ROOT / "target/debug/mom-mcp"


def run(source, case, folder):
    @contextmanager
    def bridge(_, target):
        assert target == source
        stops = repairs = orders = 0

        def exchange(message, written):
            nonlocal stops, repairs, orders
            for event in message["events"]:
                kind = event["kind"]
                orders += kind == "work_order_arrival"
                stops += kind == "cnc_equipment_stopped"
                repairs += kind == "cnc_repair_completed"
                if case == "failed_inspection" and kind == "inspection_operations_completed":
                    assert event["payload"]["completions"][0]["result"] == "fail"
                    raise RuntimeError("Source cannot commit failed inspection")
            if case == "shortage" and message["consumed"]:
                raise RuntimeError("Source cannot issue the requested material")
            written()
            raw, finished = message["raw"], message["finished"]
            observed = dict(raw=raw, finished=finished, orders=orders, stops=stops,
                            repairs=repairs, stop_open=stops > repairs)
            if source == "odoo":
                observed.update(staged=10 - raw - finished, posted_moves=int(finished > 0), lots=int(finished > 0))
            else:
                observed.update(completed_batches=int(finished > 0))
            if case == "mismatch" and message["minute"]:
                observed["raw"] += 1
            return dict(minute=message["minute"], observed=observed, replayed=False)

        yield exchange

    original = worker.definition

    def fail_inspection():
        definition = original()
        definition["manufacturing"]["automatic_inspection"]["reject_every"] = 1
        return definition

    folder.mkdir()
    with patch.object(worker, "bridge", bridge), patch.object(
        worker, "definition", fail_inspection if case == "failed_inspection" else original
    ):
        try:
            worker.execute(folder, binary, 180 if case != "no_output" else 1, 43, save_json, source=source)
        except RuntimeError as error:
            expected = {"shortage": "cannot issue", "failed_inspection": "cannot commit", "mismatch": "readback differs"}
            assert case in expected and expected[case] in str(error), error
            assert not (folder / "evidence.json").exists()
            assert not (folder / f"{source}-evidence.json").exists()
            return
    assert case in {"normal", "no_output"}, case
    evidence = json.loads((folder / "evidence.json").read_text())
    source_evidence = json.loads((folder / f"{source}-evidence.json").read_text())
    assert evidence["context"] == source_evidence["context"] == {
        "source": {"odoo": "Odoo", "openmes": "OpenMES"}[source],
        "environment": "isolated", "site": "W-A", "historical": True,
        "clock": {"kind": "virtual_minute", "minute": 180 if case == "normal" else 1},
    }
    totals, metrics, details = (evidence[key] for key in ("totals", "metrics", "details"))
    assert set(totals) == set(metrics)
    assert totals["good"] == (10 if case == "normal" else 0)
    assert metrics["good"]["kind"] == "measured"
    assert metrics["stockReceived"]["kind"] == "preset"
    assert metrics["stopMinutes"]["kind"] == "derived"
    for key in ("failed", "firstPass", "shortages"):
        assert totals[key] is None and metrics[key]["kind"] == "unknown" and metrics[key]["reason"]
    assert details["quality"] is None and details["stock"] is None
    return evidence


if __name__ == "__main__":
    cli = argparse.ArgumentParser()
    cli.add_argument("--browser-fixtures", type=Path)
    args = cli.parse_args()
    assert [first_pass(0, 0), first_pass(0, 10), first_pass(5, 10), first_pass(10, 0)] == [None, 0, 33.33, 100]
    with tempfile.TemporaryDirectory() as directory:
        cases = ["normal", "no_output", "failed_inspection", "shortage", "mismatch"]
        for source_index, source in enumerate(("odoo", "openmes")):
            for index, case in enumerate(cases):
                evidence = run(source, case, Path(directory) / f"{source_index * len(cases) + index:032x}")
                if args.browser_fixtures and case == "normal":
                    job = format(0x417 + source_index, "032x")
                    folder = args.browser_fixtures / job
                    folder.mkdir(parents=True)
                    save_json(folder / "plan.json", dict(id=job, minutes=180, seed=43, target=source))
                    save_json(folder / "evidence.json", evidence)
                    save_json(folder / "result.json", "accepted")
    print("PASS: Odoo and OpenMES receipt stubs and first-pass calculations")
