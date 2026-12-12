"""Exercise Odoo native analysis fields in a rollback-only SW-06 fixture."""
import json
from uuid import uuid4

if env.cr.dbname not in {"sw06_bot4_fault_proof", "sw06_fixture"}:
    raise RuntimeError("Use the isolated SW-06 test database")

company = env.company
warehouse = env["stock.warehouse"].search([("company_id", "=", company.id)], limit=1)
assert warehouse and warehouse.lot_stock_id
actor = env["res.users"].with_context(no_reset_password=True).create({
    "name": "Manufacturing analytics fixture employee",
    "login": f"native-analysis-{uuid4()}",
    "company_id": company.id,
    "company_ids": [(6, 0, [company.id])],
    "group_ids": [(6, 0, [env.ref("stock.group_stock_manager").id, env.ref("mrp.group_mrp_manager").id])],
})
product = env["product.product"].create({"name": "Native analysis fixture part",
    "company_id": company.id, "is_storable": True})
location = warehouse.lot_stock_id
env["stock.quant"]._update_available_quantity(product, location, 20)
env["stock.quant"]._update_reserved_quantity(product, location, 6)
quant = env["stock.quant"].with_user(actor).search_read(
    [("company_id", "=", company.id), ("product_id", "=", product.id), ("location_id", "=", location.id)],
    ["id", "company_id", "product_id", "location_id", "product_uom_id", "quantity", "reserved_quantity"])
assert len(quant) == 1 and quant[0]["quantity"] == 20 and quant[0]["reserved_quantity"] == 6

manufacturing = env["mrp.production"].create({
    "product_id": product.id, "product_uom_id": product.uom_id.id, "product_qty": 10,
    "company_id": company.id, "date_deadline": "2026-05-15 12:00:00",
})
order = env["mrp.production"].with_user(actor).search_read(
    [("id", "=", manufacturing.id), ("company_id", "=", company.id)],
    ["id", "company_id", "state", "date_deadline", "date_finished"])
assert len(order) == 1 and str(order[0]["date_deadline"]) == "2026-05-15 12:00:00" and order[0]["state"] == "draft", order

workcenter = env["mrp.workcenter"].create({"name": "Native analysis station", "company_id": company.id})
loss = env["mrp.workcenter.productivity.loss"].search([("loss_type", "=", "productive")], limit=1)
assert loss
env["mrp.workcenter.productivity"].create([
    {"workcenter_id": workcenter.id, "company_id": company.id, "loss_id": loss.id, "user_id": actor.id,
     "date_start": start, "date_end": end}
    for start, end in [("2026-05-14 23:50:00", "2026-05-15 01:00:00"),
                       ("2026-05-15 00:45:00", "2026-05-15 01:30:00")]
])
timers = env["mrp.workcenter.productivity"].with_user(actor).search_read(
    [("workcenter_id", "=", workcenter.id), ("company_id", "=", company.id)],
    ["id", "workcenter_id", "company_id", "loss_type", "date_start", "date_end"], order="id")
assert len(timers) == 2
print("MOM_NATIVE_FIXTURE=" + json.dumps({"quant": quant, "production": order, "timers": timers}, default=str))
env.cr.rollback()
