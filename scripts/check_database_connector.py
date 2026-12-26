#!/usr/bin/env python3
"""Check the database connector against two simulated customer databases.

verify  build a short run, export both databases, and compare every answer with the run
export  write both databases and bindings to an empty directory, for clients to try

The run is read through its public World Protocol only. Order quantities, due dates, scrap and the
machine of each report are not in those reads; the exporter makes them up and keeps the answers.
Both databases hold the same facts in different shapes. Only the mapping files differ.
"""

import argparse
import json
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta
from pathlib import Path
from zoneinfo import ZoneInfo

import run_recent_week as recent
from run_weekly_des import ROOT, mcp, require, save_json

BINARY = ROOT / "target/debug/mom-mcp"
FIXTURES = ROOT / "fixtures/database-connector"
ZONE = ZoneInfo("America/Vancouver")
MINUTES = 480
UNKNOWN_STATUS = "On hold (QA)"
A_ORDER = {"planned": 10, "ready": 20, "dispatched": 30, "running": 40, "complete": 90}
B_ORDER = {"planned": "Planned", "ready": "Ready", "dispatched": "Dispatched", "running": "In progress", "complete": "Finished"}
A_STATE = {"running": 1, "idle": 2, "starved": 3, "blocked": 4, "fault": 5, "repair": 6, "changeover": 7, "planned_stop": 8}
B_STATE = {
    "running": "Running", "idle": "Idle", "starved": "Waiting for material", "blocked": "Blocked", "fault": "Down",
    "repair": "Under repair", "changeover": "Setup", "planned_stop": "Planned stop",
}


class Client:
    """Replies as published. The shared helper rewrites instants to run minutes."""

    def __init__(self, exchange):
        self.exchange = exchange

    def tool(self, name, **arguments):
        return self.exchange("tools/call", {"name": name, "arguments": arguments})["structuredContent"]

    def raw(self, operation, **arguments):
        return self.tool("world.query", operation=operation, arguments=arguments)

    def data(self, operation, **arguments):
        reply = self.raw(operation, **arguments)
        require(reply.get("ok") is True, (operation, arguments, reply))
        return reply["data"]

    def pages(self, operation, **arguments):
        items, cursor = [], {}
        while True:
            data = self.data(operation, **arguments, **cursor)
            items += data["items"]
            if data["next_cursor"] is None:
                return items
            cursor = {"cursor": data["next_cursor"]}


class connected:
    def __init__(self, binary, binding):
        self.session = mcp(binary, "world-adapter", "--binding", str(binding))

    def __enter__(self):
        return Client(self.session.__enter__()[1])

    def __exit__(self, *error):
        return self.session.__exit__(*error)


def moment(text):
    return datetime.fromisoformat(text)


def merged(intervals):
    """Known states by machine. Neighbours that differ only in their reason become one."""
    result = []
    for item in sorted(intervals, key=lambda item: (item["equipment_id"], moment(item["start_at"]))):
        if item.get("state") is None:
            continue
        row = [item["equipment_id"], item["state"], moment(item["start_at"]), item["end_at"] and moment(item["end_at"])]
        if result and result[-1][:2] == row[:2] and result[-1][3] == row[2]:
            result[-1][3] = row[3]
        else:
            result.append(row)
    return result


def facts(binary, binding):
    """What the run says, plus the made-up columns."""
    with connected(binary, binding) as run:
        states = run.pages("mes.equipment.read_state_intervals", limit=100)
        overview = run.pages("mes.equipment.read_overview", limit=100)
        page = run.data("mes.equipment.read_overview", limit=1)
        start, end = moment(page["from"]), moment(page["snapshot_time"]) + timedelta(minutes=1)
        trend = run.data("mes.production.read_trend", after=page["from"], limit=1000)["trend"]["series"]
        orders = run.tool("world.observe", selection={"type": "work_order"}, limit=1000)["objects"]
    good, reports = 0, []
    for at, total in next(row["points"] for row in trend if row["key"] == "good_output_cum"):
        if total > good:
            index = len(reports)
            reports.append({
                "at": moment(at), "good": total - good, "scrap": 1 if index % 3 == 1 else 0,
                "equipment": overview[index % len(overview)]["equipment_id"],
            })
            good = total
    require(len(orders) > 2 and len(reports) > 3, ("the run is too short", len(orders), len(reports)))
    require({"running", "fault", "repair"} <= {row.get("state") for row in states}, "the run has no failure")
    return {
        "start": start, "end": end, "equipment": overview, "states": merged(states), "reports": reports,
        "orders": [
            {"number": row["ref"]["id"], "status": row["state"]["status"], "product": f"Part {index % 3}",
             "quantity": 10 + index, "due": end + timedelta(hours=index)}
            for index, row in enumerate(orders)
        ],
    }


def export_a(path, truth):
    """Abbreviated names, one table per subject, numeric codes, local times without an offset."""
    local = lambda at: at and at.astimezone(ZONE).strftime("%Y-%m-%d %H:%M:%S")
    with sqlite3.connect(path) as db:
        db.executescript("""
            CREATE TABLE T_MO(MO_NO TEXT, PLANT_CD TEXT, STS INTEGER, PROD_NM TEXT, PLAN_QTY REAL, DUE_DT TEXT, DEL_FLG TEXT);
            CREATE TABLE T_EQP(EQP_NO TEXT, PLANT_CD TEXT, EQP_NM TEXT, EQP_TYP TEXT, LINE_CD TEXT, WC_CD TEXT);
            CREATE TABLE T_EQP_STS(SEQ_NO INTEGER PRIMARY KEY, PLANT_CD TEXT, EQP_NO TEXT, STS_CD INTEGER, BGN_TM TEXT, END_TM TEXT);
            CREATE TABLE T_RPT(RPT_NO TEXT, PLANT_CD TEXT, RPT_TM TEXT, OK_QTY REAL, NG_QTY REAL, EQP_NO TEXT);
            CREATE TABLE T_SYNC(PLANT_CD TEXT, SYNC_TM TEXT);""")
        for row in truth["orders"]:
            order = [row["number"], "P01", A_ORDER[row["status"]], row["product"], row["quantity"], local(row["due"]), "N"]
            other = [row["number"], "P02", 90, "Other plant", 999, local(row["due"]), "N"]
            db.executemany("INSERT INTO T_MO VALUES(?,?,?,?,?,?,?)", [order, other])
        db.execute("INSERT INTO T_MO VALUES('DELETED-1','P01',10,'Gone',1,NULL,'Y')")
        for row in truth["equipment"]:
            fields = [row["equipment_type"], row["line_id"], row["work_center_id"]]
            for plant in ("P01", "P02"):
                db.execute("INSERT INTO T_EQP VALUES(?,?,?,?,?,?)", [row["equipment_id"], plant, f"设备 {row['equipment_id']}", *fields])
            db.execute("INSERT INTO T_EQP_STS(PLANT_CD,EQP_NO,STS_CD,BGN_TM) VALUES('P02',?,5,?)", [row["equipment_id"], local(truth["start"])])
        for equipment, state, start, end in truth["states"]:
            db.execute("INSERT INTO T_EQP_STS(PLANT_CD,EQP_NO,STS_CD,BGN_TM,END_TM) VALUES('P01',?,?,?,?)",
                       [equipment, A_STATE[state], local(start), local(end)])
        for index, row in enumerate(truth["reports"]):
            db.execute("INSERT INTO T_RPT VALUES(?,?,?,?,?,?)", [f"R{index:05}", "P01", local(row["at"]), row["good"], row["scrap"], row["equipment"]])
            db.execute("INSERT INTO T_RPT VALUES(?,?,?,?,?,?)", [f"X{index:05}", "P02", local(row["at"]), 1000, 1000, row["equipment"]])
        db.executemany("INSERT INTO T_SYNC VALUES(?,?)", [("P01", local(truth["end"])), ("P02", "2020-01-01 00:00:00")])


def export_b(path, truth):
    """Full names, split tables, text codes, UTC seconds, reversals and no statement of completeness."""
    utc = lambda at: at and int(at.timestamp())
    with sqlite3.connect(path) as db:
        db.executescript("""
            CREATE TABLE manufacturing_orders(id INTEGER PRIMARY KEY, order_number TEXT, factory TEXT, status TEXT, due_at INTEGER);
            CREATE TABLE order_lines(order_id INTEGER, line_type TEXT, product TEXT, quantity TEXT);
            CREATE TABLE machines(id INTEGER PRIMARY KEY, code TEXT, factory TEXT, model TEXT, production_line TEXT, work_center TEXT);
            CREATE TABLE machine_status_history(id INTEGER PRIMARY KEY, machine_id INTEGER, status TEXT, started_at INTEGER, ended_at INTEGER);
            CREATE TABLE production_reports(id INTEGER PRIMARY KEY, machine_id INTEGER, reported_at INTEGER, quantity TEXT, result TEXT, reverses_report_id INTEGER);""")
        for index, row in enumerate(truth["orders"]):
            status = UNKNOWN_STATUS if index == 0 else B_ORDER[row["status"]]
            due = None if index == 1 else utc(row["due"])
            for factory in ("North", "South"):
                order = db.execute("INSERT INTO manufacturing_orders(order_number,factory,status,due_at) VALUES(?,?,?,?)", [row["number"], factory, status, due]).lastrowid
                db.executemany("INSERT INTO order_lines VALUES(?,?,?,?)", [(order, "MAIN", row["product"], str(row["quantity"])), (order, "PACKING", "Box", "1")])
        machines = {}
        for row in truth["equipment"]:
            for factory in ("South", "North"):
                machines[factory, row["equipment_id"]] = db.execute(
                    "INSERT INTO machines(code,factory,model,production_line,work_center) VALUES(?,?,?,?,?)",
                    [row["equipment_id"], factory, row["equipment_type"], row["line_id"], row["work_center_id"]]).lastrowid
            db.execute("INSERT INTO machine_status_history(machine_id,status,started_at) VALUES(?,'Down',?)", [machines["South", row["equipment_id"]], utc(truth["start"])])
        for equipment, state, start, end in truth["states"]:
            db.execute("INSERT INTO machine_status_history(machine_id,status,started_at,ended_at) VALUES(?,?,?,?)",
                       [machines["North", equipment], B_STATE[state], utc(start), utc(end)])

        def report(machine, at, quantity, result, reverses=None):
            return db.execute("INSERT INTO production_reports(machine_id,reported_at,quantity,result,reverses_report_id) VALUES(?,?,?,?,?)",
                              [machine, utc(at), str(quantity), result, reverses]).lastrowid

        for index, row in enumerate(truth["reports"]):
            machine = machines["North", row["equipment"]]
            report(machines["South", row["equipment"]], row["at"], 1000, "Good")
            if index % 3 == 0:  # entered twice, and the first entry was taken back the next day
                report(machine, row["at"] + timedelta(days=1), -row["good"] - 5, "Good", report(machine, row["at"], row["good"] + 5, "Good"))
            if index % 3 == 2:  # entered four too high and corrected
                report(machine, row["at"] + timedelta(hours=1), -4, "Good", report(machine, row["at"], row["good"] + 4, "Good"))
            else:
                report(machine, row["at"], row["good"], "Good")
            if row["scrap"]:
                report(machine, row["at"], row["scrap"], "Scrap")


def export(folder, truth):
    for name, write in (("a", export_a), ("b", export_b)):
        write(folder / f"customer-{name}.sqlite", truth)
        save_json(folder / f"binding-{name}.json", binding(folder, name, FIXTURES / f"customer-{name}.json"))


def binding(folder, name, mapping):
    return {"mes": {
        "kind": "database", "instance": f"customer-{name}", "mapping": str(mapping),
        "database": {"driver": "sqlite", "path": str(folder / f"customer-{name}.sqlite")},
    }}


def compare(binary, folder, name, truth):
    window = {"from": truth["start"].isoformat(), "to": truth["end"].isoformat()}
    checked = subprocess.run([str(binary), "database-check", "--binding", str(folder / f"binding-{name}.json")], capture_output=True, text=True)
    require(checked.returncode == 0, checked.stdout + checked.stderr)
    unmapped = json.loads(checked.stdout)["entities"]["work_order"]["rows"]["unmapped_codes"]
    require(unmapped == ({} if name == "a" else {UNKNOWN_STATUS: 1}), unmapped)
    timings = []
    with connected(binary, folder / f"binding-{name}.json") as source:
        def timed(*arguments, **more):
            began = time.perf_counter()
            result = source.data(*arguments, **more)
            timings.append((time.perf_counter() - began) * 1000)
            return result

        card = source.tool("world.describe")["capabilities"]
        require(all(row["status"] == "enabled" for row in card["operations"]), card["operations"])
        require("模拟" in card["source"]["label"] and card["binding"]["time_basis"] == {"mode": "per_request"}, card["source"])

        orders = {row["ref"]["id"]: row["state"] for row in source.tool("world.observe", selection={"type": "work_order"}, limit=1000)["objects"]}
        require(orders.keys() == {row["number"] for row in truth["orders"]}, ("orders differ", list(orders)))
        for index, row in enumerate(truth["orders"]):
            state = orders[row["number"]]
            strange, undated = name == "b" and index == 0, name == "b" and index == 1
            require(state["status"] == (None if strange else row["status"]), (row, state))
            require(state["status_issue"] == ("unmapped" if strange else None), state)
            require(state["planned_quantity"] == row["quantity"] and state["product_name"] == row["product"], (row, state))
            require((state["due_at"] and moment(state["due_at"])) == (None if undated else row["due"]), (row, state))

        listed = timed("mes.equipment.list")["equipment"]
        require([row["equipment_id"] for row in listed] == sorted(row["equipment_id"] for row in truth["equipment"]), listed)
        intervals = source.pages("mes.equipment.read_state_intervals", **window, limit=7)
        require(merged(intervals) == truth["states"], "state intervals differ from the run")
        timed("mes.equipment.read_state_intervals", **window)
        overview = {row["equipment_id"]: row for row in source.pages("mes.equipment.read_overview", **window, limit=5)}
        timed("mes.equipment.read_overview", **window)
        made = {}
        for row in truth["reports"]:
            made[row["equipment"]] = made.get(row["equipment"], 0) + row["good"] + row["scrap"]
        for row in truth["equipment"]:
            mine = overview[row["equipment_id"]]
            for key in ("current_state", "line_id", "work_center_id", "equipment_type"):
                require(mine[key] == row[key], (key, row[key], mine[key]))
            require(mine["output"]["completed_quantity"] == made.get(row["equipment_id"], 0), mine["output"])

        middle = truth["reports"][len(truth["reports"]) // 2]["at"]
        for start, end in ((truth["start"], truth["end"]), (truth["start"], middle), (middle, truth["end"])):
            output = timed("mes.production.read_output", **{"from": start.isoformat(), "to": end.isoformat()})
            inside = [row for row in truth["reports"] if start <= row["at"] < end]
            for kind in ("good", "scrap"):
                wanted = sum(row[kind] for row in inside)
                require(output[f"{kind}_quantity"] == wanted, (kind, wanted, output))
                require(sum(row[f"{kind}_quantity"] for row in output["buckets"]) == wanted, output["buckets"])
            require(output["complete"] and output["data_gaps"] == [], output["data_gaps"])

        refusals(source, window)
    return {"mapping_lines": len((FIXTURES / f"customer-{name}.json").read_text().splitlines()), "median_ms": round(statistics.median(timings), 1)}


def refusals(source, window):
    def code(operation, **arguments):
        return source.raw(operation, **arguments).get("code")

    overview, output = "mes.equipment.read_overview", "mes.production.read_output"
    require(code("run_sql", sql="SELECT 1") == "INVALID_ARGUMENT", "raw SQL was accepted")
    require(source.data(overview, equipment_id="x' OR '1'='1")["items"] == [], "a quote changed the query")
    require(code("mes.equipment.read_state_intervals", equipment_id="x' OR '1'='1") == "INVALID_ARGUMENT", "unknown machine")
    for wrong in (
        {"from": "2026-03-09T06:00:00"}, {"from": window["to"], "to": window["from"]}, {"to": "2999-01-01T00:00:00Z"},
        {"from": "2026-01-01T00:00:00Z", "to": window["to"]}, {"site": "P02"}, {"bucket_minutes": 0},
    ):
        require(code(output, **wrong) == "INVALID_ARGUMENT", wrong)
    first = source.data(overview, **window, limit=1)
    cursor = json.loads(first["next_cursor"])
    require(code(overview, cursor=json.dumps({**cursor, "snapshot": 32503680000000})) == "INVALID_ARGUMENT", "future snapshot")
    require(code(overview, cursor=json.dumps({**cursor, "digest": "0"})) == "INVALID_CURSOR", "changed list continued")


def broken_sources(binary, folder):
    """A changed structure turns off what uses it. A lost file is reported without details."""
    path = folder / "customer-a.sqlite"
    file = folder / "binding-a.json"
    with connected(binary, file) as source:
        page = source.data("mes.equipment.read_overview", limit=1)
        with sqlite3.connect(path) as db:
            db.execute("UPDATE T_EQP SET LINE_CD='MOVED' WHERE PLANT_CD='P01'")
        reply = source.raw("mes.equipment.read_overview", limit=1, cursor=page["next_cursor"])
        require(reply.get("code") == "INVALID_CURSOR", ("pages of two different lists were joined", reply))
        with sqlite3.connect(path) as db:
            db.execute("ALTER TABLE T_EQP_STS RENAME COLUMN STS_CD TO STATUS_CODE")
        reply = source.raw("mes.equipment.read_state_intervals")
        require(reply.get("code") == "INVALID_SOURCE_RESPONSE", ("a structure change went unnoticed", reply))
    with connected(binary, file) as source:
        card = source.tool("world.describe")["capabilities"]
        off = {row["id"] for row in card["operations"] if row["status"] == "source_unavailable"}
        require(off == {"mes.equipment.list", "mes.equipment.read_overview", "mes.equipment.read_state_intervals"}, off)
        require(source.raw("mes.production.read_output").get("ok") is True, "an unrelated query was turned off")
        path.unlink()
        for _ in range(5):
            reply = source.raw("mes.production.read_output")
            require(reply.get("code") == "WORLD_UNAVAILABLE", reply)
            require(not any(word in json.dumps(reply) for word in (str(folder), "sqlite", "T_RPT")), ("details leaked", reply))


def build(binary, folder):
    definition, start = recent.sample()
    run, _ = recent.build(binary, folder, definition, start, MINUTES, progress=False)
    recent.write_binding(folder, folder, run)
    return folder / "mes.json"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["verify", "export"])
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--output", type=Path, help="empty directory for export")
    parser.add_argument("--run", type=Path, help="binding of an existing run, instead of building one")
    args = parser.parse_args()
    binary = args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix="mom-database-") as folder:
        folder = Path(folder)
        truth = facts(binary, args.run or build(binary, folder / "run"))
        if args.command == "export":
            require(args.output is not None, "--output is required")
            output = args.output.resolve()
            output.mkdir(parents=True, exist_ok=True)
            require(not any(output.iterdir()), ("the directory is not empty", str(output)))
            export(output, truth)
            result = {"ok": True, "bindings": [str(output / f"binding-{name}.json") for name in "ab"]}
        else:
            export(folder, truth)
            result = {"ok": True, "orders": len(truth["orders"]), "states": len(truth["states"]), "reports": len(truth["reports"])}
            result |= {name: compare(binary, folder, name, truth) for name in "ab"}
            broken_sources(binary, folder)
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
