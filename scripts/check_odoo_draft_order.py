#!/usr/bin/env python3
"""Run #330 against a freshly initialized, private Odoo 19 manufacturing database."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess


BOOTSTRAP = """
from datetime import datetime, timedelta
from odoo import Command

database = os.environ["MOM_ODOO_DRAFT_DATABASE"]
require(bool(re.fullmatch(r"sw06_bot4_draft[0-9][a-z0-9_]*", database))
        and env.cr.dbname == database, "INVALID_ISOLATION")
env.cr.execute("SELECT rolsuper, rolcreatedb, rolcreaterole FROM pg_roles WHERE rolname = current_user")
require(env.cr.fetchone() == (False, False, False), "INVALID_DATABASE_ROLE")
config = env["ir.config_parameter"].sudo()
require(not config.get_param("mom.draft330.approval") and not config.get_param("mom_sw06.instance")
        and not env["mrp.production"].search_count([]), "DATABASE_ALREADY_IN_USE")
company = env.company
warehouse = env["stock.warehouse"].search([("company_id", "=", company.id)], limit=1)
product = env["product.product"].create({"name": "MOM-330 Training Pump Housing",
                                         "company_id": company.id, "is_storable": True})
demand = "APPROVED-330"
model = env["ir.model"]._get_id("mrp.production")
group = env["res.groups"].create({"name": "MOM-330 Readback"})
env["ir.model.access"].create({"name": "MOM-330 read", "model_id": model,
                              "group_id": group.id, "perm_read": True})
env["ir.rule"].create({"name": "MOM-330 read scope", "model_id": model,
                      "groups": [Command.link(group.id)],
                      "domain_force": repr([("company_id", "=", company.id),
                                            ("origin", "=", "MOM-330:" + demand)])})

def make_user(login, permission):
    return env["res.users"].with_context(no_reset_password=True).create({
        "name": login, "login": login, "company_id": company.id,
        "company_ids": [Command.set([company.id])],
        "group_ids": [Command.set([env.ref("base.group_user").id, permission.id])],
    })

writer = make_user("mom330-writer", env.ref("mrp.group_mrp_user"))
reader = make_user("mom330-reader", group)
assert env["mrp.production"].with_user(writer).has_access("create")
reader_orders = env["mrp.production"].with_user(reader)
assert reader_orders.has_access("read")
assert all(not reader_orders.has_access(operation) for operation in ("create", "write", "unlink"))
binding = {"writer": writer.id, "reader": reader.id, "company": company.id,
           "demand": demand, "quantity": 1, "product": product.id, "unit": product.uom_id.id,
           "source": warehouse.lot_stock_id.id, "destination": warehouse.lot_stock_id.id,
           "picking": warehouse.manu_type_id.id}
config.set_param("mom_sw06.instance", f"sw06:simulated:{database}")
config.set_param("mom.draft330.approval", encoded(binding))
keys = env["res.users.apikeys"]
expiry = datetime.now() + timedelta(hours=1)
tokens = {role: keys.with_user(user).sudo()._generate("rpc", "MOM-330 acceptance", expiry)
          for role, user in (("writer", writer), ("reader", reader))}
env.cr.commit()
print("MOM=" + encoded(tokens))
"""

AUDIT = """
binding = approval(env)
config = env["ir.config_parameter"].sudo()
order_refs = env["mrp.production"].search([]).ids
receipt = config.get_param(command_key(env.cr.dbname, binding))
quants = env["stock.quant"].search_read([], ["product_id", "location_id", "quantity",
                                             "reserved_quantity"], order="id")
inventory = {
    "quants": quants,
    "non_draft_moves": env["stock.move"].search_count([("state", "!=", "draft")]),
    "move_lines": env["stock.move.line"].search_count([]),
}
print("MOM=" + encoded({"orders": order_refs, "receipt": json.loads(receipt) if receipt else None,
                        "inventory": inventory,
                        "draft_moves": env["stock.move"].search_count([("state", "=", "draft")])}))
"""

ROLLBACK = """
# Start a real write and roll back at the point a pre-commit exception would abort it.
created = create_draft(env, json.loads(os.environ["MOM_ODOO_DRAFT_REQUEST"]),
                       os.environ["MOM_ODOO_DRAFT_TOKEN"])
assert not created["replayed"]
env.cr.rollback()
print('MOM={"rolled_back":true}')
"""

DRIFT = """
# Rebind the same demand to another destination and restore it after verifying the replay conflict.
binding = approval(env)
warehouse = env["stock.warehouse"].search([("company_id", "=", binding["company"])], limit=1)
alternate = warehouse.wh_output_stock_loc_id
assert alternate and binding["source"] != alternate.id
binding["destination"] = binding["source"] if binding["destination"] == alternate.id else alternate.id
env["ir.config_parameter"].sudo().set_param("mom.draft330.approval", encoded(binding))
env.cr.commit()
print('MOM={"changed":true}')
"""

REVOKE = """
binding = approval(env)
keys = env["res.users.apikeys"].sudo().search([
    ("user_id", "in", [binding["writer"], binding["reader"]]),
    ("name", "=", "MOM-330 acceptance"),
])
keys._remove()
env.cr.commit()
print('MOM={"revoked":true}')
"""


def main():
    if not __debug__:
        raise SystemExit("Run the acceptance harness with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--database", required=True)
    parser.add_argument("--shell", required=True, help="Executable that accepts the argument 'shell' and reads Odoo code on stdin")
    args = parser.parse_args()
    gate = Path(__file__).with_name("odoo_draft_order_gate.py").read_text()

    def source(action, mode="create", token="", request=None, drop=False):
        # Keep API keys in child-process memory only. Do not print their output on a failure.
        options = dict(os.environ, MOM_ODOO_DRAFT_DATABASE=args.database, MOM_ODOO_DRAFT_MODE=mode,
                       MOM_ODOO_DRAFT_TOKEN=token, MOM_ODOO_DRAFT_REQUEST=json.dumps(request or {}),
                       MOM_ODOO_DRAFT_DROP="1" if drop else "0")
        options.pop("PYTHONOPTIMIZE", None)
        program = ("odoo_shell_env = env\ndel env\n" + gate
                   + '\nenv = odoo_shell_env\nrequire(__debug__, "ASSERTIONS_REQUIRED")\n' + action)
        result = subprocess.run([args.shell, "shell"], env=options, input=program, text=True,
                                capture_output=True, timeout=180)
        evidence = [line.removeprefix("MOM=") for line in result.stdout.splitlines() if line.startswith("MOM=")]
        if drop and result.returncode == 75 and evidence == ["COMMITTED"]:
            return {"lost": True}
        if result.returncode or len(evidence) != 1:
            details = result.stderr.replace(token, "<redacted>") if token else result.stderr
            raise RuntimeError(f"Odoo shell {mode} failed, exit={result.returncode}\n{details[-3000:]}")
        return json.loads(evidence[0])

    try:
        tokens = source(BOOTSTRAP)
    except Exception:
        # The launcher may have failed after committing the fixture. Dispose of that private database.
        raise RuntimeError("Odoo fixture startup failed. Stop this dedicated instance before reuse.") from None
    try:
        report = verify(source, tokens)
    finally:
        try:
            revoked = source(REVOKE)
            assert revoked == {"revoked": True}, revoked
        except Exception:
            raise RuntimeError("Could not confirm key revocation. Stop this dedicated instance immediately.") from None
    for mode, token in (("create", tokens["writer"]), ("read", tokens["reader"])):
        rejected = source("main(env.registry)", mode, token)
        assert rejected == {"ok": False, "code": "PERMISSION_DENIED"}, rejected
    report["revoked_keys_rejected"] = 2
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))


def verify(source, tokens):
    request = {"demand": "APPROVED-330", "quantity": 1, "request_key": "original"}
    baseline = source(AUDIT)
    assert baseline["orders"] == [] and baseline["receipt"] is None

    def call(role, values=request, mode="create", drop=False):
        return source("main(env.registry)", mode, tokens.get(role, "0" * 40), values, drop)

    def denied(result, code):
        assert result == {"ok": False, "code": code}, result

    denied(call("unknown"), "PERMISSION_DENIED")
    denied(call("reader"), "PERMISSION_DENIED")
    denied(call("writer", {**request, "demand": "OTHER-DEMAND"}), "OUTSIDE_APPROVAL")
    denied(call("writer", {**request, "company": 99999}), "OUTSIDE_APPROVAL")
    denied(call("writer", {**request, "quantity": 2}), "OUTSIDE_APPROVAL")
    assert source(AUDIT) == baseline
    rolled_back = source(ROLLBACK, token=tokens["writer"], request=request)
    assert rolled_back == {"rolled_back": True}
    assert source(AUDIT) == baseline

    # Start two independent Odoo interpreters. Either may win and lose its response.
    with ThreadPoolExecutor(max_workers=2) as pool:
        calls = [pool.submit(call, "writer", {**request, "request_key": key}, "create", True)
                 for key in ("parallel-a", "parallel-b")]
        results = [future.result() for future in calls]
    assert results.count({"lost": True}) == 1, results
    replay, = [item for item in results if not item.get("lost")]
    assert replay["committed"] and replay["replayed"], results

    # Every attempt below is a fresh process and database connection.
    assert call("writer") == replay
    denied(call("writer", {**request, "quantity": 2}), "REQUEST_CONFLICT")
    changed = source(DRIFT)
    assert changed == {"changed": True}
    try:
        denied(call("writer"), "REQUEST_CONFLICT")
    finally:
        restored = source(DRIFT)
        assert restored == {"changed": True}
    denied(call("writer", mode="read"), "PERMISSION_DENIED")
    denied(call("unknown", mode="read"), "PERMISSION_DENIED")
    readback = call("reader", mode="read")
    assert readback["ok"] and readback["order"]["id"] == replay["id"]
    final = source(AUDIT)
    assert final["orders"] == [replay["id"]] and final["receipt"]["id"] == replay["id"]
    assert final["inventory"] == baseline["inventory"]
    return {"native_acl_create_denied": True, "rejection_checks": 9,
            "rollback_created_orders": 0, "concurrent_replays": 1, "lost_responses": 1,
            "independent_readback": readback["order"], "order_count_before": 0,
            "order_count_after": len(final["orders"]), "inventory_delta": 0,
            "draft_stock_moves": final["draft_moves"]}


if __name__ == "__main__":
    main()
