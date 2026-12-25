"""Executable examples for the three mutually exclusive MES deployments."""
import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

from run_weekly_des import ROOT, configure_shifts, mcp, save_json, scenario, successful

binary = ROOT / "target/debug/mom-mcp"


class Orders(BaseHTTPRequestHandler):
    status = 200

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.send_response(self.status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'[{"id":17,"name":"EXT-1","company_id":[7,"Company"],'
                         b'"product_id":[24,"Bracket"],"state":"confirmed"}]')


@contextmanager
def connect(config, source, clock, names):
    save_json(config, {"mes": source})
    with mcp(binary, "world-adapter", "--binding", str(config)) as (call, exchange):
        tools = {t["name"] for t in exchange("tools/list", {})["tools"]}
        assert tools == {"world.describe", *names}, tools
        card = successful(call, "world.describe")["capabilities"]
        assert card["domain"]["id"] == "mes" and card["binding"]["access"] == "read_only"
        assert card["binding"]["id"] == source["instance"]
        # Every card names its origin. Sources without a name of their own use the binding's.
        assert card["source"]["instance"]
        if source["kind"] != "run":
            assert card["source"]["instance"] == source["instance"]
        # Evidence packs are opt-in: existing bindings must not gain tools or a declaration.
        assert "evidence" not in card
        assert card["binding"]["time_basis"]["mode"] == clock
        assert {"world." + op["kind"] for op in card["operations"]
                if op["status"] == "enabled"} == names
        for tool in {"advance_to", "find_work_order", "world.query", "world.subscribe", "world.observe"} - names:
            assert exchange("tools/call", {"name": tool, "arguments": {}}, accept_error=True)["code"] == -32602
        yield call


def check(folder):
    config = folder / "binding.json"
    snapshot = dict(kind="snapshot", instance="release-A", path=str(ROOT / "fixtures/work-order-delay-demo.json"))
    encoded = json.dumps(snapshot)
    for invalid in [
        "{}",
        '{"mes":%s,"mes":%s}' % (encoded, encoded),
        json.dumps({"mes": dict(snapshot, db="other")}),
        json.dumps({"mes": dict(snapshot, path=str(folder / "missing"))}),
    ]:
        config.write_text(invalid)
        assert subprocess.run([binary, "world-adapter", "--binding", config],
                              stdin=subprocess.DEVNULL, timeout=5).returncode != 0
    with connect(config, snapshot, "snapshot", {"world.query"}) as call:
        query = dict(operation="mes.work_order.find", arguments={"order_number": "WO-123"})
        assert successful(call, "world.query", **query)["work_order"] == "WO-123"
        assert not call("world.query", **query, site="outside")["ok"]
        assert not call("world.query", operation="mes.work_order.read_plan",
                        arguments={"work_order": "WO-123"})["ok"]
        assert not call("world.query", operation="mes.work_order.find",
                        arguments={"order_number": "EXT-1"})["ok"]

    with HTTPServer(("127.0.0.1", 0), Orders) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        os.environ["MOM_TEST_ODOO"] = "local-test"
        external = dict(kind="odoo", instance="plant-A", url=f"http://127.0.0.1:{server.server_port}",
                        database="orders", company_id=7, token_env="MOM_TEST_ODOO")
        with connect(config, external, "per_request", {"world.observe"}) as call:
            args = dict(selection={"type": "work_order"}, limit=1)
            assert "EXT-1" in json.dumps(successful(call, "world.observe", **args)["objects"])
            Orders.status = 403
            assert call("world.observe", **args)["code"] == "ACCESS_DENIED"
            server.shutdown()
            server.server_close()
            assert call("world.observe", **args)["code"] == "WORLD_UNAVAILABLE"

    source = run_binding(folder)
    with connect(config, source, "run_virtual_minute", {"world.observe", "world.subscribe", "world.query"}) as call:
        successful(call, "world.observe", selection={"type": "work_order"}, limit=1)


def run_binding(folder):
    db, settings = folder / "runs.sqlite", folder / "settings.sqlite"
    definition = scenario()
    save_json(folder / "scenario.json", definition)
    subprocess.run([binary, "register-scenario", "--db", db, "--file", folder / "scenario.json"], check=True)
    configure_shifts(binary, settings, definition)
    with mcp(binary, "stdio", "--db", str(db), "--world-execute", "--production-site", "SITE-A",
             "--production-settings-db", str(settings)) as (call, _):
        run = successful(call, "open_scenario", scenario_id=definition["scenario_id"], version=1)["run_id"]
    return dict(kind="run", instance="line-A", db=str(db), run=run, site="SITE-A", settings=str(settings))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--run-binding", type=Path, help="Generate a runnable isolated fixture in this folder")
    args = cli.parse_args()
    if args.run_binding:
        args.run_binding.mkdir(parents=True, exist_ok=True)
        save_json(args.run_binding / "mes.json", {"mes": run_binding(args.run_binding.resolve())})
    else:
        with tempfile.TemporaryDirectory() as directory:
            check(Path(directory))
        print("PASS: run, external and snapshot isolation")
