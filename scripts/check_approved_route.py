"""Isolated SQLite simulation only. Does not verify a production MES."""
import json
import sqlite3
import subprocess
import tempfile
from contextlib import closing
from pathlib import Path

from check_database_connector import BINARY, FIXTURES, binding, connected, require, save_json

OP = "mes.production.read_approved_route"
ARGS = {"route_id": "R", "revision": "01"}
EXPECTED = {
    **ARGS, "status": "approved", "effective": True, "complete": True, "start": "test",
    "nodes": [{"id": "test", "title": "检验"}, {"id": "fix", "title": "返修"},
              {"id": "release", "title": "放行"}],
    "edges": [{"from": "test", "to": "fix", "kind": "optional", "label": "不合格"},
              {"from": "fix", "to": "test", "kind": "feedback", "label": "返修后复检"},
              {"from": "test", "to": "release", "kind": "main", "label": "检验通过"}],
}
DOCUMENT = dict(EXPECTED, truncated=False)


def denied(client, args=ARGS):
    result = client.raw(OP, **args)
    require(result.get("ok") is False and "data" not in result and "nodes" not in str(result), result)


def operations(client):
    return {op["id"]: op for op in client.tool("world.describe")["capabilities"]["operations"]}


def verify(folder):
    file, path = folder / "binding.json", folder / "mapping.json"
    database = folder / "customer-route.sqlite"
    save_json(file, binding(folder, "route", path))
    mapping = json.loads((FIXTURES / "customer-a.json").read_text())
    database.touch()
    save_json(path, mapping)
    with connected(BINARY, file) as client:
        require(OP not in operations(client), "unmapped route advertised")
        denied(client)
    mapping["entities"] = {"process_route": {
        "from": "routes", "key": "uid",
        "fields": {name: {"column": name} for name in ("route_id", "revision", "document")},
    }}
    with closing(sqlite3.connect(database)) as db, db:
        db.execute("CREATE TABLE routes(uid INTEGER PRIMARY KEY, PLANT_CD TEXT, "
                   "route_id TEXT COLLATE NOCASE, revision TEXT, document TEXT)")
        db.executemany("INSERT INTO routes VALUES(NULL, ?, 'R', '01', ?)",
                       [(site, json.dumps(DOCUMENT)) for site in ("P01", "P02")])
    save_json(path, mapping)
    with connected(BINARY, file) as client:
        require(operations(client)[OP]["status"] == "source_unavailable", "unconfirmed")
        denied(client)
    check = subprocess.run([BINARY, "database-check", "--binding", file], capture_output=True)
    report = json.loads(check.stdout)["entities"]["process_route"]
    require(report["account_may_write"] is False and report["schema"], report)
    mapping["entities"]["process_route"]["confirmed_schema"] = report["schema"]
    save_json(path, mapping)
    with connected(BINARY, file) as client:
        op = operations(client)[OP]
        require(op["status"] == "enabled" and op["maturity"] == "prototype"
                and op["produces"] == "approved_process_route@1"
                and {p["name"] for p in op["parameters"] if p["required"]} == set(ARGS), op)
        result = client.raw(OP, **ARGS)
        require(result["data"] == EXPECTED and result["truncated"] is False, result)
        for args in ({}, {"route_id": "R"}, dict(ARGS, revision="02"), dict(ARGS, route_id="r"),
                     dict(ARGS, revision=" "), dict(ARGS, site="P02")):
            denied(client, args)
        for malformed in ("{", json.dumps(EXPECTED)):
            with closing(sqlite3.connect(database)) as db, db:
                db.execute("UPDATE routes SET document=? WHERE PLANT_CD='P01'", (malformed,))
            denied(client)
        for change in ({"status": "draft"}, {"effective": False}, {"complete": False},
                       {"truncated": True}, {"revision": "02"}, {"route_id": "other"},
                       {"start": "missing"}, {"edges": EXPECTED["edges"][:2]},
                       {"nodes": EXPECTED["nodes"][:2]}, {"edges": EXPECTED["edges"] * 2},
                       {"edges": [dict(e, label="") for e in EXPECTED["edges"]]},
                       {"edges": [dict(e, kind="unknown") for e in EXPECTED["edges"]]},
                       {"nodes": EXPECTED["nodes"] * 2}, {"internal": "private"}):
            with closing(sqlite3.connect(database)) as db, db:
                db.execute("UPDATE routes SET document=? WHERE PLANT_CD='P01'",
                           (json.dumps(DOCUMENT | change),))
            denied(client)
        with closing(sqlite3.connect(database)) as db, db:
            db.execute("UPDATE routes SET PLANT_CD='P01', document=?", (json.dumps(DOCUMENT),))
        denied(client)
        with closing(sqlite3.connect(database)) as db, db:
            db.execute("UPDATE routes SET PLANT_CD='P02' WHERE uid=2")
        require(client.data(OP, **ARGS) == EXPECTED, "expected recovery before disconnect")
        database.rename(folder / "offline")
        denied(client)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        verify(Path(directory))
    print("PASS: simulated MES route discovery, scoped query, rejection and offline checks")
