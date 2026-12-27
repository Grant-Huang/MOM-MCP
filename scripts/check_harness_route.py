"""Isolated serial harness v1 World read. No live MES or approval data."""
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from check_world_adapter import binary, connect, mcp, run_binding, successful

OP = "mes.production.read_simulated_route"
ARGS = {"route_id": "wire-harness", "revision": "1"}
TOOLS = {"world.observe", "world.subscribe", "world.query"}


def check(folder):
    config = folder / "mes.json"
    with connect(config, run_binding(folder), "run_virtual_minute", TOOLS) as call:
        assert not any(op["id"] == OP for op in successful(call, "world.describe")["capabilities"]["operations"])
        assert not call("world.query", operation=OP, arguments=ARGS)["ok"]

    db, settings = folder / "wire.sqlite", folder / "settings.sqlite"
    with mcp(binary, "stdio", "--db", str(db), "--world-execute", "--production-site", "SITE-A",
             "--production-settings-db", str(settings)) as (call, _):
        run = successful(call, "open_scenario", scenario_id="wire-harness", version=1)["run_id"]
    source = dict(kind="run", instance="wire-demo", db=str(db), run=run, site="SITE-A", settings=str(settings))
    with connect(config, source, "run_virtual_minute", TOOLS) as call:
        card = successful(call, "world.describe")["capabilities"]
        op, = [item for item in card["operations"] if item["id"] == OP]
        assert op["produces"] == "simulated_process_route@2" and op["maturity"] == "prototype"
        for args in [dict(ARGS, revision="2"), dict(ARGS, route_id="other"), dict(ARGS, run_id=run), {}]:
            reply = call("world.query", operation=OP, arguments=args)
            assert not reply["ok"] and "data" not in reply
        result = successful(call, "world.query", operation=OP, arguments=ARGS)
        assert result["status"] == "simulated" and "effective" not in result
        # Compare conditions too: several edges share the same endpoints.
        edges = [(e["from"], e["to"], e["kind"], e["label"]) for e in result["edges"]]
        assert len(edges) == len(set(edges)) and set(edges) == {
            ("cut", "crimp", "main", "合格端子"),
            ("crimp", "test", "main", "送检"),
            ("test", "release", "main", "合格且无质量冻结"),
            ("crimp", "hold", "optional", "抽样不合格"),
            ("test", "hold", "feedback", "导通不合格"),
            ("test", "hold", "optional", "合格后抽样不合格"),
            ("rework", "hold", "optional", "复检前抽样不合格"),
            ("release", "hold", "optional", "放行后抽样不合格"),
            ("hold", "rework", "main", "返工"),
            ("rework", "test", "feedback", "必须复检")}
    print("PASS simulated harness binding", config)


if __name__ == "__main__":
    if len(sys.argv) == 2:
        folder = Path(sys.argv[1]).resolve()
        folder.mkdir()
        check(folder)
    else:
        with TemporaryDirectory() as directory:
            check(Path(directory))
