"""Read pending stock counts using the ORM in the disposable SW-06 Odoo fixture."""

from datetime import datetime, timezone
import json
from uuid import uuid4


if env.cr.dbname not in {"sw06_bot4_fault_proof", "sw06_fixture"}:
    raise RuntimeError("Use the disposable SW-06 fixture database")

company = env.company
warehouse = env["stock.warehouse"].search([("company_id", "=", company.id)], limit=1)
location = warehouse.lot_stock_id
assert location and location.company_id == company
actor = env["res.users"].with_context(no_reset_password=True).create({
    "name": "Cycle count fixture employee",
    "login": f"cycle-count-fixture-{uuid4()}",
    "company_id": company.id,
    "company_ids": [(6, 0, [company.id])],
    "group_ids": [(6, 0, [env.ref("stock.group_stock_manager").id])],
})

products = env["product.product"].create([
    {"name": ref, "is_storable": True, "company_id": company.id}
    for ref in ("OD-COUNT-A", "OD-COUNT-B", "OD-COUNT-C")
])
quants = env["stock.quant"]
for product in products:
    quants._update_available_quantity(product, location, 20)

authorized = quants.with_user(actor).with_context(allowed_company_ids=[company.id])
domain = [("product_id", "in", products.ids), ("location_id", "=", location.id),
          ("company_id", "=", company.id)]
rows = authorized.search(domain, order="product_id")
assert len(rows) == 3
by_product = {row.product_id.id: row for row in rows}
expectations = {products[0].id: 17, products[1].id: 0, products[2].id: None}
assert set(by_product) == set(expectations)
for product_id, quantity in expectations.items():
    # Stage the count only. Applying an adjustment is a separate workflow.
    if quantity is not None:
        by_product[product_id].with_context(inventory_mode=True).write({"inventory_quantity": quantity})

time = datetime.now(timezone.utc).isoformat()
pending = authorized.search_read(domain, ["product_id", "quantity", "inventory_quantity", "inventory_quantity_set"])
pending_by_product = {row["product_id"][0]: row for row in pending}
assert len(pending) == 3 and set(pending_by_product) == set(expectations)

counts = {}
for product in products:
    row = pending_by_product[product.id]
    counted = row["inventory_quantity"] if row["inventory_quantity_set"] else None
    assert row["quantity"] == 20 and counted == expectations[product.id]
    assert product.uom_id == env.ref("uom.product_uom_unit")
    counts[product.name] = {
        "item": product.name, "location": "STOCK-TEST", "unit": "piece",
        "book_as_of": time, "counted_at": time if counted is not None else None,
        "book_on_hand": int(row["quantity"]),
        "counted_on_hand": int(counted) if counted is not None else None,
        "movement_to_count": None,
    }

print("MOM_ANALYSIS_SNAPSHOT=" + json.dumps({
    "source": "odoo-test", "site": "STOCK-TEST", "observed_at": time,
    "material": {}, "lots": {}, "equipment": {}, "cycle_counts": counts,
}))
env.cr.rollback()
