"""Check native MRP behavior in a disposable Odoo 19 database with mrp installed."""

import json
from datetime import datetime

from odoo.exceptions import UserError


if env.cr.dbname != "sw06_fixture":
    raise RuntimeError("Use the disposable sw06_fixture database")
company = env.company
product = env["product.product"].create({
    "name": "SW-06 CNC sample",
    "is_storable": True,
    "company_id": company.id,
})
center = env["mrp.workcenter"].create({"name": "SW-06 CNC", "company_id": company.id})
bom = env["mrp.bom"].create({
    "product_tmpl_id": product.product_tmpl_id.id,
    "product_qty": 1,
    "type": "normal",
    "company_id": company.id,
})
env["mrp.routing.workcenter"].create({
    "name": "Machining",
    "workcenter_id": center.id,
    "bom_id": bom.id,
    "time_cycle_manual": 15,
})
virtual_start = datetime(2030, 1, 1, 0, 5)
order = env["mrp.production"].create({
    "product_id": product.id,
    "product_qty": 1,
    "company_id": company.id,
    "bom_id": bom.id,
    "date_start": virtual_start,
    "create_date": virtual_start,
    "write_date": virtual_start,
})
plan_uses_given_time = order.date_start == virtual_start
create_uses_given_time = order.create_date == virtual_start
initial_write_uses_given_time = order.write_date == virtual_start
order.write({"origin": "SW-06 local fixture"})
ordinary_write_uses_given_time = order.write_date == virtual_start

order.action_confirm()
workorder, = order.workorder_ids
phase_before = workorder.state
assert phase_before == "ready", phase_before
loss_type = env["mrp.workcenter.productivity.loss.type"].search(
    [("loss_type", "=", "availability")], limit=1
)
loss_reason = env["mrp.workcenter.productivity.loss"].create({
    "name": "SW-06 equipment failure",
    "loss_id": loss_type.id,
})
stop = env["mrp.workcenter.productivity"].create({
    "workcenter_id": center.id,
    "loss_id": loss_reason.id,
    "description": "SW-06 synthetic failure",
    "user_id": env.user.id,
})
assert center.working_state == "blocked", center.working_state
try:
    workorder.button_start()
except UserError:
    blocked_start = True
else:
    blocked_start = False
assert blocked_start and workorder.state == phase_before
center.unblock()
assert stop.date_end
assert center.working_state == "normal", center.working_state
phase_after_clear = workorder.state
assert phase_after_clear == phase_before
workorder.button_start()
assert workorder.state == "progress", workorder.state
assert plan_uses_given_time
assert not (create_uses_given_time or initial_write_uses_given_time or ordinary_write_uses_given_time)
assert order.date_start != virtual_start

print("SW06=" + json.dumps({
    "plan_uses_given_time": plan_uses_given_time,
    "create_uses_given_time": create_uses_given_time,
    "initial_write_uses_given_time": initial_write_uses_given_time,
    "ordinary_write_uses_given_time": ordinary_write_uses_given_time,
    "blocked_start": blocked_start,
    "phase_before_stop": phase_before,
    "phase_after_clear": phase_after_clear,
    "explicit_start_phase": workorder.state,
    "explicit_start_preserves_given_time": order.date_start == virtual_start,
}, sort_keys=True))
env.cr.rollback()
