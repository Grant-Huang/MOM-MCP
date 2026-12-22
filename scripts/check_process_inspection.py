"""P25-76: isolated, one-variable machining exposure and first inspection."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from check_analysis_read_contract import BINARY, build_run, mcp, require, successful, template


def build_case(root, name, value, shift=30, equipment="VMC-01", minute=4):
    definition = template()
    inspection = definition["manufacturing"]["automatic_inspection"]
    inspection["reject_every"] = None
    inspection["quality_facts"]["sampling_v1"] = dict(
        seed=42, disturbed_start=False, calibrated=True, missing_trial=False
    )
    point = dict(id="LOAD", equipment_id=equipment, unit="kW", running_kw=60.0,
                 idle_kw=5.0, fault_kw=0.0, high_limit=80.0, hysteresis=2.0)
    if shift is not None:
        point["diameter_shift_um"] = shift
    definition["process_sampling"] = dict(
        interval_minutes=1, points=[point],
        interventions=[dict(minute=minute, kind="missing" if value is None else "spike", value=value)]
    )
    path = build_run(root, name, definition, 15)
    binding = json.loads(path.read_text())
    binding["mes"]["desktops"].update(process_series=True, quality_yield=True)
    path.write_text(json.dumps(binding))
    return path


def main():
    with TemporaryDirectory() as directory:
        for name, args, expected in [
            ("below", (79.9,), 0), ("threshold", (80,), 1), ("high", (95,), 1),
            ("missing", (None,), 0), ("legacy", (95, None), 0), ("small", (95, 1), 0),
            ("other_device", (95, 30, "VMC-02"), 0), ("later", (95, 30, "VMC-01", 5), 0),
        ]:
            path = build_case(Path(directory), name, *args)
            with mcp(BINARY, "world-adapter", "--binding", str(path)) as (call, _):
                def read(op):
                    return successful(call, "world.query", operation="mes." + op, arguments={})

                result = read("quality.read_yield")
                require(result["failed_inspections"] == expected, (name, result))
                series = read("equipment.read_process_series")
                if expected:
                    failed = [x for x in series["inspection_links"] if not x["passed"]]
                    require(len(failed) == 1 and failed[0]["machining_minute"] == 4
                            and failed[0]["raw_value"] == args[0], failed)
                require(result == read("quality.read_yield"), name)
                print(name, expected)


if __name__ == "__main__":
    main()
