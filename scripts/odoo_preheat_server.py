"""Trusted Odoo-side worker. Executed by the simulation instance's Odoo shell."""

from datetime import datetime, timedelta
import hashlib
import json
import os
import re

from odoo import api
from odoo.exceptions import UserError


def configuration(session, state):
    return {key: session[model].browse(state[key]) for key, model in {
        "raw": "product.product", "finished": "product.product", "center": "mrp.workcenter",
        "bom": "mrp.bom", "order": "mrp.production", "source": "stock.location",
        "staging": "stock.location", "destination": "stock.location", "reason": "mrp.workcenter.productivity.loss",
    }.items()}


def prepare(session, job):
    company = session.company
    warehouse = session["stock.warehouse"].search([("company_id", "=", company.id)], limit=1)
    tag = "PREHEAT-" + job
    locations = {}
    for key in ("source", "staging", "destination"):
        locations[key] = session["stock.location"].create({
            "name": tag + "-" + key, "usage": "internal", "company_id": company.id,
            "location_id": warehouse.view_location_id.id,
        }).id
    raw = session["product.product"].create({
        "name": "CNC 泵壳毛坯", "default_code": tag + "-BLANK",
        "is_storable": True, "company_id": company.id,
    })
    finished = session["product.product"].create({
        "name": "CNC 泵壳成品", "default_code": tag + "-PUMP",
        "is_storable": True, "tracking": "lot", "company_id": company.id,
    })
    center = session["mrp.workcenter"].create({"name": tag + " VMC-01", "company_id": company.id})
    bom = session["mrp.bom"].create({
        "product_tmpl_id": finished.product_tmpl_id.id, "product_qty": 1, "company_id": company.id,
        "bom_line_ids": [(0, 0, {"product_id": raw.id, "product_qty": 1})],
        "operation_ids": [(0, 0, {"name": "Machining", "workcenter_id": center.id, "time_cycle_manual": 135})],
    })
    quant = session["stock.quant"].with_context(inventory_mode=True).create({
        "product_id": raw.id, "location_id": locations["source"], "inventory_quantity": 10,
    })
    quant.action_apply_inventory()
    loss_type = session["mrp.workcenter.productivity.loss.type"].search(
        [("loss_type", "=", "availability")], limit=1)
    reason = session["mrp.workcenter.productivity.loss"].create({
        "name": tag + " DES 计划外停机", "loss_id": loss_type.id,
    })
    return dict(locations, raw=raw.id, finished=finished.id, center=center.id, bom=bom.id,
                order=0, reason=reason.id, loss=0, blocked_start=False, minute=0)


def transfer(session, records, quantity, name):
    move = session["stock.move"].create({
        "product_id": records["raw"].id,
        "product_uom_qty": quantity, "location_id": records["source"].id,
        "location_dest_id": records["staging"].id, "company_id": session.company.id,
        "origin": name,
    })
    move._action_confirm()
    move._action_assign()
    move.quantity = quantity
    move.picked = True
    move._action_done()


def minute_actions(session, message, state, records):
    order = records["order"]
    center = records["center"]
    for event in message["events"]:
        kind = event["kind"]
        if kind == "work_order_arrival":
            if order:
                raise RuntimeError("Second manufacturing order is outside this profile")
            order = session["mrp.production"].create({
                "origin": "DES " + message["job"], "product_id": records["finished"].id,
                "product_qty": 10, "company_id": session.company.id, "bom_id": records["bom"].id,
                "location_src_id": records["staging"].id, "location_dest_id": records["destination"].id,
                "date_start": datetime(2030, 1, 1, 14) + timedelta(minutes=message["minute"]),
            })
            order.action_confirm()
            state["order"] = order.id
        elif kind == "cnc_equipment_stopped":
            if state["loss"]:
                raise RuntimeError("Overlapping workstation stop")
            loss = session["mrp.workcenter.productivity"].create({
                "workcenter_id": center.id, "loss_id": records["reason"].id, "user_id": session.uid,
                "description": f"DES stop at minute {message['minute']}",
            })
            state["loss"] = loss.id
            if center.working_state != "blocked":
                raise RuntimeError("Work center did not enter its blocked state")
        elif kind == "cnc_repair_completed":
            loss = session["mrp.workcenter.productivity"].browse(state["loss"])
            if not loss:
                raise RuntimeError("Repair has no related equipment stop")
            center.unblock()
            loss.description += f"; recovered at minute {message['minute']}"
            if not loss.date_end or center.working_state == "blocked":
                raise RuntimeError("Work center did not recover")
            state["loss"] = 0
        elif kind == "machining_operations_completed":
            order.workorder_ids.button_finish()
        elif kind == "inspection_operations_completed":
            completion, = event["payload"]["completions"]
            if completion["result"] != "pass" or completion["quantity"] != 10:
                raise RuntimeError("Unsupported inspection outcome for the single-order profile")
            lot = session["stock.lot"].create({
                "name": message["job"] + "-" + completion["lot_id"], "product_id": records["finished"].id,
                "company_id": session.company.id,
            })
            order.write({"lot_producing_ids": [(6, 0, [lot.id])], "qty_producing": 10})
            order._set_qty_producing()
            order.move_raw_ids.picked = True
            order.with_context(skip_backorder=True, skip_consumption=True, skip_redirection=True).button_mark_done()
            if order.state != "done":
                raise RuntimeError("Manufacturing order did not finish")
    if message["consumed"]:
        if not order or message["consumed"] != 10:
            raise RuntimeError("Unexpected material consumption")
        transfer(session, records, message["consumed"], order.name)
        order.action_assign()
    if order and order.workorder_ids.state in ("ready", "pending"):
        if state["loss"] and not state["blocked_start"]:
            try:
                with session.cr.savepoint():
                    order.workorder_ids.button_start(raise_on_invalid_state=True)
            except UserError:
                state["blocked_start"] = True
            else:
                raise RuntimeError("Odoo allowed a start while equipment was blocked")
    if message["start"]:
        if state["loss"] or not order:
            raise RuntimeError("Cannot start an Odoo operation without available equipment and an order")
        order.workorder_ids.button_start(raise_on_invalid_state=True)


def observe(session, state):
    records = configuration(session, state)
    quant = session["stock.quant"]
    order = records["order"]
    posted = order.move_finished_ids.filtered(lambda row: row.state == "done")
    losses = session["mrp.workcenter.productivity"].search([
        ("workcenter_id", "=", state["center"]), ("loss_id", "=", state["reason"]),
    ])
    closed = losses.filtered("date_end")
    open_loss = bool(losses - closed)
    if open_loss != (records["center"].working_state == "blocked"):
        raise RuntimeError("Odoo work center and its stop records disagree")
    return {
        "orders": len(order), "order_state": order.state or None,
        "raw": quant._get_available_quantity(records["raw"], records["source"]),
        "staged": sum(quant.search([("product_id", "=", state["raw"]),
                                   ("location_id", "=", state["staging"])]).mapped("quantity")),
        "finished": quant._get_available_quantity(records["finished"], records["destination"]),
        "posted_moves": len(posted), "lots": len(posted.lot_ids), "stop_open": open_loss,
        "stops": len(losses), "repairs": len(closed),
    }


def apply(session, message):
    job = message["job"]
    if not re.fullmatch(r"[0-9a-f]{32}", job):
        raise RuntimeError("Invalid preheat job")
    namespace = "mom.preheat." + job
    # One lock and one database transaction protect the source writes and their unique receipt.
    session.cr.execute("SELECT pg_advisory_xact_lock(hashtext(%s))", (namespace,))
    params = session["ir.config_parameter"].sudo()
    key = namespace + "." + str(message["minute"])
    digest = hashlib.sha256(json.dumps(message, sort_keys=True).encode()).hexdigest()
    previous = params.get_param(key)
    if previous:
        receipt = json.loads(previous)
        if receipt["digest"] != digest:
            raise RuntimeError("Conflicting replay for a committed minute")
        return receipt, True
    stored = params.get_param(namespace)
    if message["minute"] == 0:
        state = prepare(session, job)
    else:
        state = json.loads(stored)
        if message["minute"] != state["minute"] + 1:
            raise RuntimeError("Non-contiguous Odoo preheat minute")
        minute_actions(session, message, state, configuration(session, state))
    state["minute"] = message["minute"]
    params.set_param(namespace, json.dumps(state))
    observed = observe(session, state)
    if (observed["raw"], observed["finished"]) != (message["raw"], message["finished"]):
        raise RuntimeError(f"Warehouse movement mismatch at minute {state['minute']}")
    receipt = {"digest": digest, "minute": state["minute"], "observed": observed}
    params.set_param(key, json.dumps(receipt))
    return receipt, False


def serve(registry, uid, database, context):
    with registry.cursor() as cr:
        session = api.Environment(cr, uid, context)
        expected = "sw06:simulated:" + database
        if session.cr.dbname != database or session["ir.config_parameter"].sudo().get_param("mom_sw06.instance") != expected:
            raise RuntimeError("Odoo preheat requires the configured simulation database")
        cr.execute("SELECT rolsuper, rolcreatedb, rolcreaterole FROM pg_roles WHERE rolname = current_user")
        if cr.fetchone() != (False, False, False):
            raise RuntimeError("Odoo preheat database role must be restricted")
        identity = session["ir.config_parameter"].sudo().get_param("database.uuid")
        if not identity:
            raise RuntimeError("Odoo simulation identity unavailable")
    print("MOM=" + json.dumps({"ready": True, "identity": [database, identity]}), flush=True)
    for line in os.fdopen(3):
        request = json.loads(line)
        with registry.cursor() as cr:
            session = api.Environment(cr, uid, context)
            receipt, replayed = apply(session, request)
            cr.commit()
        print("MOM=" + json.dumps({"written": receipt["minute"]}), flush=True)
        # Read committed business records again on the final/retried latest minute.
        with registry.cursor() as cr:
            session = api.Environment(cr, uid, context)
            state = json.loads(session["ir.config_parameter"].sudo().get_param("mom.preheat." + request["job"]))
            if state["minute"] == request["minute"] and observe(session, state) != receipt["observed"]:
                raise RuntimeError("Odoo durable readback differs from the transaction receipt")
        print("MOM=" + json.dumps(dict(receipt, replayed=replayed)), flush=True)


serve(env.registry, env.uid, os.environ["MOM_PREHEAT_DB"], dict(env.context))
