"""Seed the disposable Odoo sales-relation smoke database."""

from datetime import datetime, timedelta
import json


def create_reader(company, login):
    return env["res.users"].with_context(no_reset_password=True).create({
        "name": login,
        "login": login,
        "company_id": company.id,
        "company_ids": [(6, 0, [company.id])],
        "group_ids": [(6, 0, [
            env.ref("base.group_user").id,
            env.ref("mrp.group_mrp_user").id,
            env.ref("sales_team.group_sale_salesman").id,
        ])],
    })


def token_for(actor):
    return env["res.users.apikeys"].with_user(actor).sudo()._generate(
        "rpc", "Sales relation smoke", datetime.now() + timedelta(hours=1)
    )


def records(company, seller, include_unlinked=False):
    scoped = env(context=dict(env.context, allowed_company_ids=[company.id]))
    if not scoped["stock.warehouse"].search_count([("company_id", "=", company.id)]):
        scoped["stock.warehouse"].create({
            "company_id": company.id, "name": "Relation Warehouse", "code": "REL"
        })
    product = scoped["product.product"].create({
        "name": "Relation sample", "is_storable": True, "company_id": company.id
    })
    customer = scoped["res.partner"].create({
        "name": "Relation customer", "company_id": company.id
    })
    order = scoped["sale.order"].create({
        "partner_id": customer.id, "user_id": seller.id, "company_id": company.id
    })
    line = scoped["sale.order.line"].create({
        "order_id": order.id, "product_id": product.id,
        "product_uom_qty": 1, "price_unit": 10,
    })
    values = {"product_id": product.id, "product_qty": 1, "company_id": company.id}
    linked = scoped["mrp.production"].create({**values, "sale_line_id": line.id})
    if include_unlinked:
        unlinked = scoped["mrp.production"].create({**values, "origin": order.name})
        return [linked.id, line.id, order.id], [unlinked.id, line.id, order.id]
    return [linked.id, line.id, order.id]


first_company = env.company
second_company = env["res.company"].create({"name": "Relation Other Company"})
primary = create_reader(first_company, "relation-primary")
witness = create_reader(second_company, "relation-witness")
other_seller = create_reader(first_company, "relation-other-seller")
visible, unlinked = records(first_company, primary, include_unlinked=True)
hidden = records(second_company, witness)
nested_denied = records(first_company, other_seller)
fixture = {
    "database": env.cr.dbname,
    "token": token_for(primary),
    "witness_token": token_for(witness),
    "company": first_company.id,
    "other_company": second_company.id,
    "visible": visible,
    "hidden": hidden,
    "unlinked": unlinked,
    "nested_denied": nested_denied,
    "nested_owner_token": token_for(other_seller),
}
env.cr.commit()
print("M3_SAMPLE=" + json.dumps(fixture))
