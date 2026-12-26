#!/usr/bin/env python3
"""Check the database connector against two simulated customer databases.

verify  build a short run, export both databases, and compare every answer with the run
export  write both databases and bindings to an empty directory, for clients to try
server  the same comparison on PostgreSQL or SQL Server, with native column types, an account that
        may only read, and a server that freezes and restarts. Needs `test_databases.sh start` and
        a binary built with `--features odbc`

The run is read through its public World Protocol only. Order quantities, due dates, scrap and the
machine of each report are not in those reads; the exporter makes them up and keeps the answers.
Both databases hold the same facts in different shapes. Only the mapping files differ.
"""

import argparse
import json
import os
import re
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


PASSWORD = "Read-0nly-x"  # of generated data on a local throwaway server


class Server:
    """A throwaway database in one of the containers of `test_databases.sh`."""

    # SQLite's loose column types and what a customer would use, by column name.
    TIMES = re.compile(r"_TM$|_DT$")
    NUMBERS = re.compile(r"_QTY$|^quantity$")

    def __init__(self, dialect):
        self.dialect, self.postgresql = dialect, dialect == "postgresql"
        self.container = "mom-test-" + dialect.replace("_", "-")
        self.name = f"momc_{os.getpid()}"
        # What the reading account sees. On SQL Server, as we ask of customers: views, not tables.
        self.schema = "mes" if self.postgresql else "mom_read"

    def docker(self, *arguments):
        subprocess.run(["docker", *arguments, self.container], check=True, capture_output=True)

    def execute(self, sql, database=None):
        if self.postgresql:
            client = ["psql", "-q", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", database or "postgres"]
        else:
            # The folder of the client differs between releases of SQL Server.
            client = ["bash", "-c", '/opt/mssql-tools*/bin/sqlcmd "$@"', "sqlcmd", "-C", "-b", "-I", "-f", "65001", "-W",
                      "-s", "|", "-S", "localhost", "-U", "sa", "-P", "Local-Test-0nly", "-d", database or "master"]
        done = subprocess.run(["docker", "exec", "-i", self.container, *client], input=sql, capture_output=True, text=True)
        require(done.returncode == 0, (done.stdout[-600:], done.stderr[-600:]))
        return done.stdout

    def create(self):
        name = self.name
        if self.postgresql:
            self.execute(f"CREATE DATABASE {name};")
            self.execute(f"CREATE ROLE {name} LOGIN PASSWORD '{PASSWORD}';")
            self.execute(f"CREATE SCHEMA mes; GRANT USAGE ON SCHEMA mes TO {name};"
                         f"ALTER DEFAULT PRIVILEGES IN SCHEMA mes GRANT SELECT ON TABLES TO {name};", name)
            return ("Driver={PostgreSQL Unicode};Server=127.0.0.1;Port=15432;"
                    f"Database={name};Uid={name};Pwd={PASSWORD};")
        # A collation like that of a Chinese factory, unlike the one of the server.
        self.execute(f"CREATE DATABASE {name} COLLATE Chinese_PRC_CI_AS;\nGO\nALTER DATABASE {name} SET ALLOW_SNAPSHOT_ISOLATION ON;")
        self.execute("CREATE SCHEMA mes;\nGO\nCREATE TABLE mes.PRIVATE_NOTES(BODY nvarchar(60));\n"
                     "INSERT INTO mes.PRIVATE_NOTES VALUES (N'not-for-the-export');", name)
        reader = (ROOT / "scripts/sql_server_reader.sql").read_text()
        refused = False
        try:
            self.execute(reader, name)
        except Exception:
            refused = True
        require(refused, "the account script ran without a name and password")
        excess = self.execute(reader.replace("<登录名>", name).replace("<密码>", PASSWORD), name)
        require("mes" not in excess and "PRIVATE_NOTES" not in excess, ("the account may do too much", excess))
        return ("Driver={ODBC Driver 18 for SQL Server};Server=127.0.0.1,11433;TrustServerCertificate=yes;"
                f"Database={name};Uid={name};Pwd={PASSWORD};")

    def drop(self):
        if self.postgresql:
            self.execute(f"DROP DATABASE {self.name} WITH (FORCE);")
            self.execute(f"DROP ROLE {self.name};")
        else:
            self.execute(f"ALTER DATABASE {self.name} SET SINGLE_USER WITH ROLLBACK IMMEDIATE;\n"
                         f"DROP DATABASE {self.name};\nDROP LOGIN {self.name};")

    def column_type(self, name, declared):
        if self.TIMES.search(name):
            return "timestamp" if self.postgresql else "datetime"
        if self.NUMBERS.search(name):
            return "numeric(12,3)"
        if declared == "INTEGER":
            return "bigint"
        return "varchar(60)" if self.postgresql else "nvarchar(60)"

    def literal(self, value):
        if value is None:
            return "NULL"
        if isinstance(value, (int, float)):
            return str(value)
        text = "'" + value.replace("'", "''") + "'"
        return text if self.postgresql else "N" + text

    def copy(self, path):
        """Copies a simulated SQLite database into native tables."""
        script = []
        with sqlite3.connect(path) as db:
            for (table,) in db.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall():
                columns = db.execute(f"PRAGMA table_info({table})").fetchall()
                body = ", ".join(f'"{name}" {self.column_type(name, kind)}' for _, name, kind, *_ in columns)
                script.append(f'CREATE TABLE mes."{table}"({body});')
                if not self.postgresql:
                    names = ", ".join(f'"{name}"' for _, name, *_ in columns)
                    script.append(f'GO\nCREATE VIEW {self.schema}."{table}" AS SELECT {names} FROM mes."{table}";\nGO')
                rows = [f"({', '.join(map(self.literal, row))})" for row in db.execute(f"SELECT * FROM {table}")]
                for start in range(0, len(rows), 500):
                    script.append(f'INSERT INTO mes."{table}" VALUES\n' + ",\n".join(rows[start:start + 500]) + ";")
        self.execute("\n".join(script), self.name)


def confirm(binary, file, mapping, path):
    """Puts the printed structure digests into the mapping, as a person does after checking them."""
    save_json(path, mapping)
    checked = subprocess.run([str(binary), "database-check", "--binding", str(file)], capture_output=True, text=True)
    require(checked.stdout, checked.stderr)
    for kind, report in json.loads(checked.stdout)["entities"].items():
        require(report["account_may_write"] is False and report["columns"], (kind, report))
        mapping["entities"][kind]["confirmed_schema"] = report["schema"]
    save_json(path, mapping)


def on_server(binary, folder, truth, dialect):
    server = Server(dialect)
    os.environ["MOM_CUSTOMER_DB"] = server.create()
    try:
        result = {}
        for name in "ab":
            server.copy(folder / f"customer-{name}.sqlite")
            mapping = json.loads((FIXTURES / f"customer-{name}.json").read_text())
            for entity in mapping["entities"].values():
                entity["from"] = f"{server.schema}.{entity['from']}"
                for join in entity.get("joins", []):
                    join["table"] = f"{server.schema}.{join['table']}"
            path, file = folder / f"server-{name}.json", folder / f"binding-{name}.json"
            bound = binding(folder, name, path)
            bound["mes"]["database"] = {"driver": "odbc", "dialect": dialect, "connection_env": "MOM_CUSTOMER_DB"}
            save_json(file, bound)
            confirm(binary, file, mapping, path)
            result[name] = compare(binary, folder, name, truth)
        if not server.postgresql:
            result["structure_rows"] = structure(server)
        result["interruptions"] = interrupted(binary, folder / "binding-a.json", server)
        return result
    finally:
        server.drop()


def structure(server):
    """The export for customers lists tables, types and keys, and no business value."""
    # The same order number exists in two plants, so the key has both columns.
    server.execute("""ALTER TABLE mes.T_MO ALTER COLUMN PLANT_CD nvarchar(60) NOT NULL;
        ALTER TABLE mes.T_MO ALTER COLUMN MO_NO nvarchar(60) NOT NULL;
GO
        ALTER TABLE mes.T_MO ADD CONSTRAINT PK_MO PRIMARY KEY (PLANT_CD, MO_NO);
        ALTER TABLE mes.PRIVATE_NOTES ADD PLANT_CD nvarchar(60), MO_NO nvarchar(60),
            CONSTRAINT FK_MO FOREIGN KEY (PLANT_CD, MO_NO) REFERENCES mes.T_MO(PLANT_CD, MO_NO);
        EXEC sp_addextendedproperty 'MS_Description', N'工单状态', 'SCHEMA', 'mes', 'TABLE', 'T_MO', 'COLUMN', 'STS';""", server.name)
    text = server.execute((ROOT / "scripts/sql_server_structure.sql").read_text(), server.name)
    lines = [line.strip() for line in text.splitlines() if "|" in line]
    for expected in ("database|||0|snapshot_isolation|ON", "primary_key|mes|T_MO|2|MO_NO|PK_MO; unique",
                     "foreign_key|mes|PRIVATE_NOTES|2|MO_NO|mes.T_MO.MO_NO", "view|mom_read|T_MO|0|approximate_rows|NULL"):
        require(expected in lines, ("missing in the export", expected))
    require(any(line.startswith("description|mes|T_MO|") and line.endswith("|STS|工单状态") for line in lines), "no description")
    require(any(re.fullmatch(r"database\|\|\|0\|server_utc_offset\|[+-]\d\d:\d\d", line) for line in lines), "no time zone")
    require(any(line.startswith("column|mes|T_EQP_STS|") and "|BGN_TM|datetime; " in line for line in lines), "no column type")
    require("not-for-the-export" not in text and "VMC-01" not in text, "the export holds business values")
    return len(lines)


def interrupted(binary, file, server):
    """The same connection of the adapter goes on after the database froze, restarted and changed."""
    def output(source):
        began = time.perf_counter()
        reply = source.raw("mes.production.read_output")
        text = json.dumps(reply)
        require(not any(word in text for word in (PASSWORD, server.name, "T_RPT", "SQLSTATE", "127.0.0.1")), "details leaked")
        return reply.get("code", "ok"), time.perf_counter() - began

    def again(source):
        deadline = time.monotonic() + 60
        while (answer := output(source))[0] != "ok":
            require(time.monotonic() < deadline, ("no recovery", answer))
            time.sleep(1)

    with connected(binary, file) as source:
        require(output(source)[0] == "ok", "the database does not answer")
        server.docker("pause")
        try:
            code, frozen = output(source)
        finally:
            server.docker("unpause")
        require(code == "WORLD_UNAVAILABLE" and frozen < 15, ("a frozen database", code, frozen))
        again(source)
        server.docker("stop", "-t", "5")
        try:
            code, stopped = output(source)
        finally:
            server.docker("start")
        require(code == "WORLD_UNAVAILABLE" and stopped < 15, ("a stopped database", code, stopped))
        again(source)
        rename = ('ALTER TABLE mes."T_EQP_STS" RENAME COLUMN "STS_CD" TO "STATUS_CODE"' if server.postgresql
                  else "EXEC sp_rename 'mes.T_EQP_STS.STS_CD', 'STATUS_CODE', 'COLUMN'")
        server.execute(rename + ";", server.name)
        reply = source.raw("mes.equipment.read_state_intervals")
        require(reply.get("code") == "INVALID_SOURCE_RESPONSE", ("a structure change went unnoticed", reply))
        require(output(source)[0] == "ok", "an unrelated query was turned off")
        if not server.postgresql:
            # The customer can stop the reads at once, also on connections that are already open.
            server.execute(f"REVOKE SELECT ON SCHEMA::{server.schema} FROM {server.name};", server.name)
            require(output(source)[0] != "ok", "reads go on after the customer took the permission back")
            server.execute(f"GRANT SELECT ON SCHEMA::{server.schema} TO {server.name};", server.name)
    if not server.postgresql:
        # The certificate of the test server is not signed by anyone, so checking it must fail.
        strict = os.environ["MOM_CUSTOMER_DB"].replace("TrustServerCertificate=yes;", "")
        checked = subprocess.run([str(binary), "database-check", "--binding", str(file)], capture_output=True, text=True,
                                 env={**os.environ, "MOM_CUSTOMER_DB": strict})
        require(checked.returncode != 0 and "cannot be reached: SQLSTATE" in checked.stderr, ("an unknown certificate", checked))
        require(PASSWORD not in checked.stderr, "details leaked")
    server.execute(f'GRANT INSERT ON {server.schema}."T_RPT" TO {server.name};', server.name)
    refused = subprocess.run([str(binary), "world-adapter", "--binding", str(file)], stdin=subprocess.DEVNULL,
                             capture_output=True, text=True)
    require(refused.returncode != 0 and "only be able to read" in refused.stderr, ("an account that can write", refused.stderr))
    return {"frozen_seconds": round(frozen, 1), "stopped_seconds": round(stopped, 1)}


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
    parser.add_argument("command", choices=["verify", "export", "server"])
    parser.add_argument("--dialect", choices=["postgresql", "sql_server"], help="for server")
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
            if args.command == "server":
                require(args.dialect is not None, "--dialect is required")
                result |= on_server(binary, folder, truth, args.dialect)
            else:
                result |= {name: compare(binary, folder, name, truth) for name in "ab"}
                broken_sources(binary, folder)
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(error, file=sys.stderr)
        sys.exit(1)
