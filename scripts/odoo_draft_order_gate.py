"""Trusted Odoo shell gate for the single approved draft order in #330."""

import hashlib
import json
import os
import re
import sys

from odoo import api
from odoo.exceptions import AccessError
from psycopg2 import errors


class Rejected(Exception):
    pass


def require(condition, code):
    if not condition:
        raise Rejected(code)


def encoded(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def approval(session):
    config = session["ir.config_parameter"].sudo()
    database = session.cr.dbname
    require(database == os.environ["MOM_ODOO_DRAFT_DATABASE"]
            and config.get_param("mom_sw06.instance") == f"sw06:simulated:{database}", "INVALID_ISOLATION")
    session.cr.execute("SELECT rolsuper, rolcreatedb, rolcreaterole FROM pg_roles WHERE rolname = current_user")
    require(session.cr.fetchone() == (False, False, False), "INVALID_DATABASE_ROLE")
    raw = config.get_param("mom.draft330.approval")
    require(raw, "APPROVAL_MISSING")
    data = json.loads(raw)
    require(data["writer"] != data["reader"] and data["quantity"] == 1
            and re.fullmatch(r"[A-Z0-9-]{1,48}", data["demand"]), "INVALID_APPROVAL")
    return data


def authenticate(session, api_key, expected, company):
    uid = session["res.users.apikeys"].sudo()._check_credentials(scope="rpc", key=api_key)
    require(uid and uid == expected and uid != 1, "PERMISSION_DENIED")
    scoped = api.Environment(session.cr, uid, {"allowed_company_ids": [company]})
    require(scoped.company.id == company, "PERMISSION_DENIED")
    return scoped


def command_key(database, binding):
    scope = [database, binding["company"], "create_draft", binding["demand"]]
    return "mom.draft330.receipt." + hashlib.sha256(encoded(scope).encode()).hexdigest()


def origin(binding):
    return "MOM-330:" + binding["demand"]


def read_draft(orders, binding):
    rows = orders.search_read(
        [("origin", "=", origin(binding)), ("company_id", "=", binding["company"])],
        ["name", "origin", "state", "company_id", "product_id", "product_qty", "product_uom_id",
         "location_src_id", "location_dest_id", "picking_type_id"],
        limit=2,
    )
    require(len(rows) == 1, "READBACK_NOT_UNIQUE")
    row = rows[0]
    relations = {
        "company_id": "company", "product_id": "product", "product_uom_id": "unit",
        "location_src_id": "source", "location_dest_id": "destination", "picking_type_id": "picking",
    }
    require(all(row[field] and row[field][0] == binding[key] for field, key in relations.items())
            and row["state"] == "draft" and row["origin"] == origin(binding)
            and row["product_qty"] == binding["quantity"], "READBACK_MISMATCH")
    return {"id": row["id"], "work_order": row["name"], "state": row["state"], "demand": binding["demand"],
            "product": row["product_id"][1], "quantity": row["product_qty"], "unit": row["product_uom_id"][1],
            "source": row["location_src_id"][1]}


def create_draft(session, request, api_key):
    binding = approval(session)
    actor = authenticate(session, api_key, binding["writer"], binding["company"])
    orders = actor["mrp.production"]
    orders.check_access("create")
    require(isinstance(request, dict) and set(request) == {"demand", "quantity", "request_key"}
            and request["demand"] == binding["demand"]
            and isinstance(request["request_key"], str)
            and re.fullmatch(r"[\w-]{1,80}", request["request_key"]), "OUTSIDE_APPROVAL")
    require(type(request["quantity"]) is int, "OUTSIDE_APPROVAL")
    key = command_key(session.cr.dbname, binding)
    # A change to the trusted approval must not replay a draft for the previous binding.
    digest = hashlib.sha256(encoded([key, binding, request["quantity"]]).encode()).hexdigest()
    config = session["ir.config_parameter"].sudo()
    receipt = config.search([("key", "=", key)], limit=1)
    if receipt:
        saved = json.loads(receipt.value)
        require(saved["digest"] == digest, "REQUEST_CONFLICT")
        return {"replayed": True, "id": saved["id"]}
    require(request["quantity"] == binding["quantity"], "OUTSIDE_APPROVAL")
    # The unique ir.config_parameter key is reserved before creating the order. Both roll back together.
    receipt = config.create({"key": key, "value": encoded({"digest": digest})})
    require(not orders.search_count([("origin", "=", origin(binding)), ("company_id", "=", binding["company"])]),
            "EXISTING_ORDER_WITHOUT_RECEIPT")
    product = actor["product.product"].browse(binding["product"])
    source = actor["stock.location"].browse(binding["source"])
    destination = actor["stock.location"].browse(binding["destination"])
    picking = actor["stock.picking.type"].browse(binding["picking"])
    require(product.company_id.id == binding["company"] and product.uom_id.id == binding["unit"]
            and source.company_id.id == destination.company_id.id == picking.company_id.id == binding["company"]
            and source.usage == destination.usage == "internal" and picking.code == "mrp_operation",
            "BINDING_MISMATCH")
    order = orders.create({"origin": origin(binding), "company_id": binding["company"],
                           "product_id": binding["product"], "product_uom_id": binding["unit"],
                           "product_qty": binding["quantity"], "location_src_id": binding["source"],
                           "location_dest_id": binding["destination"], "picking_type_id": binding["picking"]})
    require(order.state == "draft", "STATE_MISMATCH")
    receipt.write({"value": encoded({"digest": digest, "id": order.id})})
    return {"replayed": False, "id": order.id}


def execute(registry, request, mode, api_key):
    for attempt in range(4):
        try:
            with registry.cursor() as cr:
                session = api.Environment(cr, 1, {})
                if mode == "create":
                    result = create_draft(session, request, api_key)
                    cr.commit()
                else:
                    binding = approval(session)
                    reader = authenticate(session, api_key, binding["reader"], binding["company"])
                    order = read_draft(reader["mrp.production"], binding)
                    receipt = session["ir.config_parameter"].sudo().get_param(command_key(cr.dbname, binding))
                    require(receipt and json.loads(receipt)["id"] == order["id"], "READBACK_MISMATCH")
                    result = {"order": order}
                if mode == "create":
                    # This is a trusted transaction receipt. Only the independent read can reconcile it.
                    return {"committed": True, **result}
                return {"ok": True, **result}
        except errors.UniqueViolation as error:
            # The losing transaction starts a new snapshot before it can replay the committed receipt.
            if error.diag.constraint_name != "ir_config_parameter_key_uniq" or attempt == 3:
                raise
        except errors.SerializationFailure:
            if attempt == 3:
                raise
    raise RuntimeError("Draft transaction was not resolved")


def main(registry):
    mode = os.environ["MOM_ODOO_DRAFT_MODE"]
    require(mode in {"create", "read"}, "INVALID_MODE")
    request = json.loads(os.environ["MOM_ODOO_DRAFT_REQUEST"])
    try:
        result = execute(registry, request, mode, os.environ["MOM_ODOO_DRAFT_TOKEN"])
    except (Rejected, AccessError) as error:
        result = {"ok": False, "code": str(error) if isinstance(error, Rejected) else "PERMISSION_DENIED"}
    # The acceptance harness can discard the response after seeing that the native transaction committed.
    if result.get("committed") and not result["replayed"] and os.getenv("MOM_ODOO_DRAFT_DROP") == "1":
        print("MOM=COMMITTED", flush=True)
        sys.exit(75)
    print("MOM=" + encoded(result), flush=True)


if "env" in globals():
    main(env.registry)
