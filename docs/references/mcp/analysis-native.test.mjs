import assert from "node:assert/strict";
import test from "node:test";
import { readAnalysisBundle, readAnalysisSnapshot, readItemEvidence, readKitEvidence, readOperationEvidence,
  readQualityTrace, readStockAudit } from "./analysis-live-snapshot.mjs";

const common = { origin: "http://127.0.0.1:18767", site: "WA", reference: "REF" };
const credentials = { token: "fixture", projectKey: "fixture-project" };
const response = body => new Response(JSON.stringify(body), { status: 200 });
const read = (binding, handle) => readAnalysisSnapshot({ ...common, ...binding }, credentials, handle);
const operations = (binding, handle) => readOperationEvidence({ ...common, ...binding }, credentials, handle);
const catalog = (binding, handle) => readItemEvidence({ ...common, ...binding }, credentials, handle);
const kit = (binding, handle) => readKitEvidence({ ...common, ...binding }, credentials, handle);
const audit = (binding, handle) => readStockAudit({ ...common, ...binding }, { ...credentials, erpToken: binding.erpToken }, handle);
const stockWindow = { from: "2026-05-10T00:00:00Z", until: "2026-05-12T00:00:00Z" };
const qualityTrace = (binding, handle) => readQualityTrace({ ...common, ...binding }, credentials, handle);

test("OpenMES lists and reads inspections only after verifying the work order, batch and lot", async () => {
  const b = { source: "openmes", mode: "inspections", tenantId: 1, lineId: 2, orderId: 3,
    workOrder: "WO-3", batchId: 4, lotNumber: "FINISHED" };
  const source = (order = 3, lot = "FINISHED") => url => {
    if (url.pathname.endsWith("/work-orders/3")) return response({ data: { id: 3, line_id: 2, tenant_id: 1,
      order_no: "WO-3", status: "DONE" } });
    if (url.pathname.endsWith("/batches/4")) return response({ data: { id: 4, work_order_id: order, lot_number: lot } });
    return response({ data: [{ id: 5, batch_id: 4, tenant_id: 1, all_passed: false, production_quantity: 7,
      checked_at: "2026-05-11T00:00:00Z", checked_by: "private worker" }] });
  };
  const result = await qualityTrace(b, source());
  assert.equal(result.inspections[0].lot, "FINISHED");
  assert.equal(result.inspections[0].result, "fail");
  assert.ok(!JSON.stringify(result).includes("private"));
  assert.deepEqual((await qualityTrace({ ...b, inspectionReference: result.inspections[0].reference }, source())).inspection,
    result.inspections[0]);
  await assert.rejects(qualityTrace(b, source(9)), /outside the bound work order/);
  await assert.rejects(qualityTrace(b, source(3, "OTHER")), /outside the bound work order/);
});

test("OpenMES verifies a two-level serial chain, refusing cycles, missing links and foreign orders", async () => {
  const b = { source: "openmes", mode: "trace", tenantId: 1, lineId: 2, warehouseId: 3, materialId: 4,
    lotId: 5, lotNumber: "RAW" };
  const detail = { id: 5, tenant_id: 1, warehouse_id: 3, material_id: 4, lot_number: "RAW", status: "released" };
  const direct = { id: 6, depth: 0, serial_no: "S-6", work_order: { id: 8, order_no: "WO-8" }, batch: { id: 10 },
    contained_in: [{ id: 7 }], bindings: [{ installed: true, match: "material_lot" }] };
  const parent = { id: 7, depth: 1, serial_no: "S-7", work_order: { id: 9, order_no: "WO-9" }, batch: { id: 11 },
    contained_in: [] };
  const source = ({ upper = parent, secondLine = 2, truncated = false, precision = "unit" } = {}) => url => {
    const path = url.pathname;
    if (path.endsWith("/material-lots/5")) return response({ data: detail });
    if (path.endsWith("/genealogy/forward")) return response({ data: { lot: detail, consumptions: [] } });
    if (path.endsWith("/where-used")) return response({ data: { lot: { ...detail, material: { id: 4 } },
      precision, truncated, direct_units: precision === "unit" ? [direct] : [], parent_units: upper ? [upper] : [],
      totals: { direct_units: precision === "unit" ? 1 : 0, parent_units: upper ? 1 : 0 },
      batch_level: { totals: { quantity_consumed: 0 } } } });
    const id = Number(path.split("/").at(-1));
    if (path.includes("/work-orders/")) return response({ data: { id, order_no: `WO-${id}`,
      line_id: id === 9 ? secondLine : 2, tenant_id: 1, status: "DONE" } });
    if (path.includes("/batches/")) return response({ data: { id, work_order_id: id - 2 } });
    return response({ data: { id, serial_no: `S-${id}`, work_order_id: id + 2, batch_id: id + 4, tenant_id: 1 } });
  };
  assert.deepEqual((await qualityTrace(b, source())).downstream_units.map(row => [row.serial, row.depth]), [["S-6", 0], ["S-7", 1]]);
  await assert.rejects(qualityTrace(b, source({ upper: { ...parent, contained_in: [{ id: 6 }] } })), /cycle/);
  await assert.rejects(qualityTrace(b, source({ upper: null })), /missing link/);
  await assert.rejects(qualityTrace(b, source({ secondLine: 3 })), /does not match/);
  await assert.rejects(qualityTrace(b, source({ truncated: true })), /Incomplete/);
  const empty = await qualityTrace(b, source({ upper: null, precision: "none" }));
  assert.equal(empty.trace_scope, "no_recorded_usage");
  assert.equal(empty.downstream_units, null);
});

test("Carbon reads only cases linked to both the authorized job and tracked lot", async () => {
  const b = { source: "carbon", mode: "inspections", companyId: "C", locationId: "L", orderId: "J",
    workOrder: "JOB-J", itemId: "I", lotId: "T", lotNumber: "LOT-T" };
  const exact = data => new Response(JSON.stringify(data), { headers: {
    "Content-Range": data.length ? `0-${data.length - 1}/${data.length}` : "*/0",
  } });
  const source = (opJob = "J", linked = true) => url => {
    switch (url.pathname) {
      case "/rest/v1/job": return response([{ id: "J", companyId: "C", locationId: "L", jobId: "JOB-J" }]);
      case "/rest/v1/trackedEntity": return response([{ id: "T", itemId: "I", companyId: "C", readableId: "LOT-T" }]);
      case "/rest/v1/nonConformanceJobOperation":
        return exact([{ id: "LK1", companyId: "C", jobId: "J", jobOperationId: "OP", nonConformanceId: "NC" }]);
      case "/rest/v1/nonConformanceTrackedEntity":
        return exact(linked ? [{ id: "LK2", companyId: "C", trackedEntityId: "T", nonConformanceId: "NC" }] : []);
      case "/rest/v1/jobOperation": return response([{ id: "OP", companyId: "C", jobId: opJob }]);
      case "/rest/v1/nonConformance": return response([{ id: "NC", companyId: "C", locationId: "L", itemId: "I",
        status: "Registered", openDate: "2026-05-10", closeDate: null, quantity: 2 }]);
      default: assert.fail(url.pathname);
    }
  };
  const result = await qualityTrace(b, source());
  assert.equal(result.inspections[0].kind, "nonconformance");
  assert.equal(result.inspections[0].affected_quantity, 2);
  assert.deepEqual((await qualityTrace(b, source("J", false))).inspections, []);
  await assert.rejects(qualityTrace(b, source("FOREIGN")), /does not match binding/);
});

test("Odoo Community trace includes only posted raw material consumption into verified orders", async () => {
  const b = { ...stockWindow, source: "odoo", mode: "trace", database: "lab", companyId: 2, locationId: 3,
    productId: 4, lotId: 5, lotNumber: "LOT-5" };
  const company_id = [2, "Company"], location_id = [3, "Stock"], product_id = [4, "Material"];
  const source = (location = 3) => url => {
    const model = url.pathname.split("/")[3];
    if (model === "stock.lot") return response([{ id: 5, name: "LOT-5", company_id, product_id }]);
    if (model === "stock.move.line") return url.pathname.endsWith("search_count") ? response(1)
      : response([{ id: 6, company_id, location_id, product_id, lot_id: [5, "LOT-5"], date: "2026-05-11 03:00:00",
        state: "done", move_id: [7, "Movement"], quantity_product_uom: 4 }]);
    if (model === "stock.move") return response([{ id: 7, company_id, product_id, location_id, state: "done",
      raw_material_production_id: [8, "WO-8"] }]);
    return response([{ id: 8, company_id, location_src_id: [location, "Stock"], name: "WO-8" }]);
  };
  const result = await qualityTrace(b, source());
  assert.deepEqual(result.direct, [{ work_order: "WO-8", posted_consumption: 4 }]);
  assert.equal(result.downstream_units, null);
  await assert.rejects(qualityTrace(b, source(9)), /outside the bound location/);
  await assert.rejects(qualityTrace({ ...b, mode: "inspections", workOrder: "WO-8" },
    () => assert.fail("Unverified Odoo quality endpoint used")), /No verified/);
});

test("Carbon reads exact posted lot consumption and withholds an unverified downstream graph", async () => {
  const b = { ...stockWindow, source: "carbon", mode: "trace", companyId: "C", locationId: "L",
    itemId: "I", lotId: "T", lotNumber: "LOT-T" };
  const source = (jobLocation = "L") => url => {
    if (url.pathname.endsWith("trackedEntity")) return response([{ id: "T", companyId: "C", itemId: "I", readableId: "LOT-T" }]);
    if (url.pathname.endsWith("itemLedger")) {
      assert.equal(url.searchParams.get("entryType"), "eq.Consumption");
      return new Response(JSON.stringify([{ entryNumber: 10, companyId: "C", locationId: "L", itemId: "I",
        trackedEntityId: "T", entryType: "Consumption", documentType: "Job Consumption", documentId: "J",
        quantity: -3, createdAt: "2026-05-11T00:30:00Z" }]), { headers: { "Content-Range": "0-0/1" } });
    }
    return response([{ id: "J", companyId: "C", locationId: jobLocation, jobId: "JOB-1" }]);
  };
  const result = await qualityTrace(b, source());
  assert.deepEqual(result.direct, [{ work_order: "JOB-1", posted_consumption: 3 }]);
  assert.equal(result.downstream_units, null);
  await assert.rejects(qualityTrace(b, source("FOREIGN")), /does not match binding/);
});

test("Odoo inventory audit links lot balances to a warehouse bin and signs posted movement lines", async () => {
  const b = { ...stockWindow, source: "odoo", database: "lab", companyId: 2, warehouseId: 3, locationId: 4,
    itemId: 5, item: "PUMP", unit: "pcs" };
  const base = { company_id: [2, "Company"], product_id: [5, "Pump"], lot_id: [7, "LOT-7"] };
  const moves = [[10, 9, 4, 12], [11, 4, 9, 5], [12, 4, 4, 2]].map(([id, from, to, quantity]) => ({
    ...base, id, location_id: [from, "from"], location_dest_id: [to, "to"], quantity_product_uom: quantity,
    state: "done", date: "2026-05-11 00:00:00",
  }));
  const source = (parent = "2/4/", rows = moves) => (url, options) => {
    const model = url.pathname.split("/")[3];
    const input = JSON.parse(options.body);
    assert.equal(options.headers["X-Odoo-Database"], "lab");
    if (model === "stock.warehouse") return response([{ id: 3, company_id: [2, "Company"], name: "Warehouse 3",
      code: "WH-3", view_location_id: [2, "Root"] }]);
    if (model === "stock.location") return response([{ id: 4, company_id: [2, "Company"], complete_name: "Root/Bin",
      parent_path: parent, usage: "internal" }]);
    if (model === "product.product") return response([{ id: 5, company_id: [2, "Company"], default_code: "PUMP",
      uom_id: [6, "pcs"] }]);
    if (model === "stock.lot") return response([{ ...base, id: 7, name: "LOT-7" }]);
    if (model === "stock.quant") return url.pathname.endsWith("search_count") ? response(1)
      : response([{ ...base, id: 8, location_id: [4, "Bin"], quantity: 7, reserved_quantity: 2 }]);
    assert.equal(model, "stock.move.line");
    assert.ok(input.domain.some(filter => Array.isArray(filter) && filter[0] === "state" && filter[2] === "done"));
    return url.pathname.endsWith("search_count") ? response(3) : response(rows);
  };
  const result = await audit({ ...b, lotNumber: "LOT-7" }, source());
  assert.deepEqual(result.locations, ["Root/Bin"]);
  assert.deepEqual(result.lots, [{ number: "LOT-7", status: null, booked: 7, reserved: 2 }]);
  assert.deepEqual(result.movements.map(row => row.change), [12, -5, 0]);
  assert.equal(result.net_change, 7);
  assert.equal(result.balance_verified, null);
  await assert.rejects(audit(b, source("12/4/")), /outside the bound warehouse/);
  await assert.rejects(audit(b, source("2/4/", moves.slice(0, 2))), /Incomplete/);
  await assert.rejects(audit({ ...b, lotNumber: "FOREIGN" }, source()), /not uniquely visible/);
});

test("OpenMES inventory audit uses separate tenant ERP credentials and refuses foreign warehouse documents", async () => {
  const b = { ...stockWindow, source: "openmes", tenantId: 7, warehouseId: 3, warehouseCode: "WH-3",
    itemId: 5, item: "PUMP", unit: "pcs", erpToken: "erp-test" };
  const lots = [[1, 3, "HELD", "quarantine", 5], [2, 4, "FOREIGN", "released", 9]]
    .map(([id, warehouse_id, lot_number, status, quantity_available]) => ({
      id, warehouse_id, lot_number, status, quantity_available, tenant_id: 7, material_id: 5, unit_of_measure: "pcs",
    }));
  const page = data => response({ data, meta: { has_more: false, next_cursor: null, count: data.length } });
  const source = (tenant = 7, warehouse = "WH-3") => (url, options) => {
    const erp = url.pathname.includes("/erp/");
    assert.equal(options.headers.Authorization, erp ? "Bearer erp-test" : "Bearer fixture");
    if (url.pathname.endsWith("/materials/5")) return response({ data: { id: 5, tenant_id: 7, code: "PUMP",
      unit_of_measure: "pcs" } });
    if (url.pathname.endsWith("material-lots")) return response({ data: lots,
      meta: { current_page: 1, last_page: 1, total: 2 } });
    if (url.pathname.endsWith("/me")) return response({ data: { tenant: { id: tenant },
      scopes: ["erp:masterdata:read", "erp:stock:read"] } });
    if (url.pathname.endsWith("/warehouses")) return page([{ code: "WH-3", name: "Approved Warehouse" }]);
    return page([{ id: 1, warehouse_code: warehouse, status: "posted", direction: "in", type: "material_receipt",
      posted_at: "2026-05-11T00:00:00Z", lines: [{ material_code: "PUMP", lot_number: "HELD", quantity: 5,
        unit_of_measure: "pcs", notes: "private fields" }] }]);
  };
  const result = await audit(b, source());
  assert.equal(result.warehouse, "Approved Warehouse");
  assert.deepEqual(result.lots, [{ number: "HELD", status: "quarantine", lot_balance: 5 }]);
  assert.equal(result.net_change, 5);
  assert.equal(result.movement_scope, "posted_erp_warehouse_documents");
  assert.ok(!JSON.stringify(result).includes("private"));
  await assert.rejects(audit(b, source(999)), /credential/);
  await assert.rejects(audit(b, source(7, "FOREIGN")), /outside the bound warehouse/);
  await assert.rejects(audit({ ...b, lotNumber: "FOREIGN" }, source()), /not uniquely visible/);
});

test("Carbon stock audit reconciles the location ledger but exposes only bound warehouse rows and lot names", async () => {
  const b = { source: "carbon", companyId: "C", locationId: "L", warehouseId: "W", itemId: "I", item: "PUMP",
    unit: "pcs", openEntry: 1, closeEntry: 3 };
  const scope = { companyId: "C", locationId: "L", itemId: "I" };
  const at = entry => `2026-05-1${entry}T00:00:00Z`;
  const entries = [[2, "BIN", "T", 7], [3, "FOREIGN", null, 11]].map(([entryNumber, storageUnitId, trackedEntityId, quantity]) => ({
    ...scope, entryNumber, storageUnitId, trackedEntityId, quantity, createdAt: at(entryNumber),
    itemLedgerType: "Purchase", documentType: "Purchase Receipt", trackedEntityStatus: null,
  }));
  const source = (closing = 23, warehouse = "W") => url => {
    switch (url.pathname) {
      case "/rest/v1/warehouse": return response([{ id: "W", locationId: "L", companyId: "C", name: "Warehouse" }]);
      case "/rest/v1/storageUnit": return new Response(JSON.stringify([
        { id: "BIN", companyId: "C", locationId: "L", warehouseId: warehouse, name: "Bin" },
      ]), { headers: { "Content-Range": "0-0/1" } });
      case "/rest/v1/item": return response([{ id: "I", companyId: "C", readableId: "PUMP", unitOfMeasureCode: "pcs" }]);
      case "/rest/v1/trackedEntity": return response([{ id: "T", itemId: "I", companyId: "C",
        readableId: "LOT-T", status: "Available" }]);
      case "/rest/v1/rpc/get_item_ledger_balance": return response(url.searchParams.get("entry_number") === "1" ? 5 : closing);
      default:
        if (!url.searchParams.has("and")) return response([1, 3].map(entryNumber => ({ ...scope, entryNumber, createdAt: at(entryNumber) })));
        assert.ok(url.searchParams.get("select").includes("itemLedgerType:entryType"));
        return new Response(JSON.stringify(entries), { headers: { "Content-Range": "0-1/2" } });
    }
  };
  const result = await audit(b, source());
  assert.deepEqual(result.locations, ["Bin"]);
  assert.deepEqual(result.lots, [{ number: "LOT-T", status: "Available", booked: null }]);
  assert.equal(result.movements.length, 1);
  assert.equal(result.net_change, 7);
  assert.equal(result.balance_verified, "location_window");
  await assert.rejects(audit(b, source(24)), /do not reconcile/);
  await assert.rejects(audit(b, source(23, "FOREIGN")), /outside the bound warehouse/);
});

test("Odoo whole-order plan aggregates duplicate moves but keeps scoped reservations separate from availability", async () => {
  const b = { source: "odoo", database: "lab", companyId: 2, locationId: 3, orderId: 4, workOrder: "MO-4",
    items: [{ id: 10, number: "BLANK" }] };
  const moves = [5, 6].map(id => ({ id, raw_material_production_id: [4, "MO-4"], company_id: [2, "C"],
    location_id: [3, "L"], product_id: [10, "Blank"], product_uom: [11, "pieces"], product_uom_qty: 3, state: "assigned" }));
  const source = (rows = moves, quantCount = 1) => url => {
    if (url.pathname.includes("mrp.production")) return response([{ id: 4, name: "MO-4", company_id: [2, "C"],
      location_src_id: [3, "L"], move_raw_ids: [5, 6] }]);
    if (url.pathname.includes("stock.move")) return response(rows);
    if (url.pathname.includes("product.product")) return response([{ id: 10, company_id: [2, "C"], default_code: "BLANK",
      uom_id: [11, "pieces"] }]);
    if (url.pathname.endsWith("search_count")) return response(quantCount);
    return response([{ id: 9, company_id: [2, "C"], location_id: [3, "L"], product_id: [10, "Blank"],
      product_uom_id: [11, "pieces"], quantity: 18, reserved_quantity: 6 }]);
  };
  const result = await kit(b, source());
  assert.equal(result.readiness, "unknown");
  assert.deepEqual(result.materials, [{ material: "BLANK", unit: "pieces", required: 6, available: null, shortage: null,
    stock: { booked: 18, reserved: 6, reservation_scope: "source_location", quality_frozen: null, released_lot_balance: null } }]);
  await assert.rejects(kit(b, source(moves.slice(0, 1))), /Incomplete Odoo kit movements/);
  await assert.rejects(kit(b, source(moves, 2)), /stock positions/);
  await assert.rejects(kit(b, source([moves[0], { ...moves[1], location_id: [19, "Other"] }])), /binding/);
});

test("OpenMES requires a full-order batch and reports held and released balances only for the bound warehouse", async () => {
  const b = { source: "openmes", tenantId: 9, warehouseId: 12, orderId: 7, workOrder: "WO-7", lineId: 2, batchId: 8,
    items: [{ id: 20, number: "PART" }] };
  const lots = [[1, 12, "released", 8], [2, 12, "quarantine", 5], [3, 13, "released", 80]]
    .map(([id, warehouse_id, status, quantity_available]) => ({ id, warehouse_id, status, quantity_available,
      tenant_id: 9, material_id: 20, unit_of_measure: "pcs" }));
  const source = (target = 7, lotRows = lots) => url => {
    if (url.pathname.endsWith("/work-orders/7")) return response({ data: { id: 7, order_no: "WO-7", line_id: 2,
      tenant_id: 9, status: "ACCEPTED", planned_qty: "7.00", batches: [{ id: 8 }],
      process_snapshot: { bom: [{ material_id: 20 }] } } });
    if (url.pathname.endsWith("/batches/8")) return response({ data: { id: 8, work_order_id: 7, status: "PENDING", target_qty: target } });
    if (url.pathname.endsWith("allocation-preview")) return response({ data: [
      { material_code: "PART", unit_of_measure: "pcs", material_exists: true, required_qty: 14, available_qty: 999 },
    ] });
    if (url.pathname.endsWith("/materials/20")) return response({ data: { id: 20, code: "PART", tenant_id: 9,
      unit_of_measure: "pcs", stock_quantity: 30, reserved_quantity: 4 } });
    return response({ data: lotRows, meta: { total: 3, current_page: 1, last_page: 1 } });
  };
  const [line] = (await kit(b, source())).materials;
  assert.equal(line.required, 14);
  assert.equal(line.available, null);
  assert.deepEqual(line.stock, { booked: 30, reserved: 4, reservation_scope: "tenant",
    lot_scope: "bound_warehouse", quality_frozen: 5, released_lot_balance: 8 });
  await assert.rejects(kit(b, source(6)), /full order/);
  await assert.rejects(kit(b, source(7, lots.slice(1))), /Incomplete/);
  await assert.rejects(kit(b, source(7, [{ ...lots[0], tenant_id: 44 }, ...lots.slice(1)])), /binding/);
});

test("Carbon aggregates the complete Job's planned material while refusing a foreign or truncated set", async () => {
  const b = { source: "carbon", companyId: "C", locationId: "L", orderId: "J", workOrder: "JOB-1",
    items: [{ id: "A", number: "BLANK" }, { id: "B", number: "SEAL" }] };
  const rows = [["R1", "A", 7], ["R2", "B", 14]].map(([id, itemId, estimatedQuantity]) =>
    ({ id, itemId, estimatedQuantity, unitOfMeasureCode: "pcs", companyId: "C", jobId: "J" }));
  const source = (result = rows, range = "0-1/2") => url => {
    if (url.pathname.endsWith("/job")) return response([{ id: "J", companyId: "C", locationId: "L", jobId: "JOB-1" }]);
    if (url.pathname.endsWith("/jobMaterial")) return new Response(JSON.stringify(result), { headers: { "Content-Range": range } });
    const id = url.searchParams.get("id").slice(3);
    return response([{ id, companyId: "C", readableId: id === "A" ? "BLANK" : "SEAL" }]);
  };
  const { materials } = await kit(b, source());
  assert.deepEqual(materials.map(row => [row.material, row.required, row.available, row.stock]),
    [["BLANK", 7, null, null], ["SEAL", 14, null, null]]);
  await assert.rejects(kit(b, source(rows.slice(0, 1), "0-0/2")), /Incomplete/);
  await assert.rejects(kit(b, source([rows[0], { ...rows[1], jobId: "OTHER" }])), /binding/);
});

test("Odoo item catalog binds company, variant ID and business code", async () => {
  const b = { source: "odoo", database: "lab", companyId: 2, items: [{ id: 3, number: "PUMP-3" }] };
  const row = { id: 3, company_id: [2, "Company"], default_code: "PUMP-3", name: "Pump",
    uom_id: [4, "Units"], type: "consu", active: false, standard_price: 88 };
  const reader = (result = row) => (url, options) => {
    assert.equal(url.pathname, "/json/2/product.product/search_read");
    assert.equal(options.headers["X-Odoo-Database"], "lab");
    const input = JSON.parse(options.body);
    assert.deepEqual(input.domain, [["company_id", "=", 2], ["id", "in", [3]]]);
    assert.deepEqual(input.context, { allowed_company_ids: [2], active_test: false });
    return response([result]);
  };
  const listed = await catalog(b, reader());
  assert.deepEqual(listed.items, [{ number: "PUMP-3", name: "Pump", unit: "Units", source_type: "consu", active: false }]);
  assert.deepEqual((await catalog({ ...b, itemNumber: "PUMP-3" }, reader())).item, listed.items[0]);
  await assert.rejects(catalog({ ...b, itemNumber: "PUMP-4" }, () => assert.fail("Unapproved lookup fetched")), /not visible/);
  await assert.rejects(catalog(b, reader({ ...row, default_code: "REUSED-ID" })), /outside/);
  await assert.rejects(catalog(b, reader({ ...row, company_id: false })), /outside/);
});

test("OpenMES separates native product and material records even when internal IDs coincide", async () => {
  const b = { source: "openmes", tenantId: 7, items: [{ id: 8, number: "PUMP", kind: "product_type" },
    { id: 8, number: "BLANK", kind: "material" }] };
  const called = [];
  const reader = (tenantId = 7) => url => {
    called.push(url.pathname);
    const product = url.pathname === "/api/v1/product-types/8";
    if (!product) assert.equal(url.pathname, "/api/v1/materials/8");
    return response({ data: { id: 8, code: product ? "PUMP" : "BLANK", name: product ? "Pump" : "Blank",
      is_active: true, tenant_id: tenantId, unit_of_measure: product ? "pcs" : "kg", supplier_name: "private" } });
  };
  const { items } = await catalog(b, reader());
  assert.deepEqual(items.map(row => [row.number, row.unit, row.source_type]), [
    ["BLANK", "kg", "material"], ["PUMP", "pcs", "product_type"],
  ]);
  assert.ok(!JSON.stringify(items).includes("private"));
  called.length = 0;
  assert.equal((await catalog({ ...b, itemNumber: "BLANK" }, reader())).item.number, "BLANK");
  assert.deepEqual(called, ["/api/v1/materials/8"]);
  await assert.rejects(catalog(b, reader(13)), /outside/);
  await assert.rejects(catalog({ ...b, items: [...b.items, { ...b.items[0], number: "ANOTHER" }] },
    () => assert.fail("Duplicate binding fetched")), /Duplicate/);
});

test("Carbon item catalog verifies exact coverage and preserves a missing native unit", async () => {
  const b = { source: "carbon", companyId: "C", items: [{ id: "item.1", number: "PUMP-1" }] };
  const row = { id: "item.1", companyId: "C", readableId: "PUMP-1", name: "Pump",
    unitOfMeasureCode: null, type: "Part", active: true };
  const reader = (item = row, range = "0-0/1") => (url, options) => {
    assert.equal(url.pathname, "/rest/v1/item");
    assert.equal(url.searchParams.get("companyId"), "eq.C");
    assert.equal(url.searchParams.get("id"), 'in.("item.1")');
    assert.equal(options.headers.apikey, credentials.projectKey);
    assert.equal(options.headers.Prefer, "count=exact");
    return new Response(JSON.stringify([item]), { headers: { "Content-Range": range } });
  };
  assert.equal((await catalog(b, reader())).items[0].unit, null);
  await assert.rejects(catalog(b, reader({ ...row, companyId: "FOREIGN" })), /outside/);
  await assert.rejects(catalog(b, reader(row, "0-0/2")), /Incomplete/);
  await assert.rejects(catalog(b, () => new Response("[]", { headers: { "Content-Range": "*/0" } })), /Incomplete/);
});

test("Odoo operations verify the parent and exact roster before projection and detail lookup", async () => {
  const b = { source: "odoo", database: "lab", companyId: 2, locationId: 3, orderId: 4, workOrder: "WA/MO/4" };
  const order = { id: 4, name: b.workOrder, company_id: [2, "Company"], location_src_id: [3, "Stock"],
    workorder_ids: [7, 8] };
  const base = { production_id: [4, b.workOrder], company_id: [2, "Company"], workcenter_id: [13, "Mill"],
    state: "ready" };
  const rows = [{ ...base, id: 7, sequence: 10, name: "Deburr" }, { ...base, id: 8, sequence: 5, name: "Machine" }];
  const reader = (result = rows, parent = order) => (url, options) => {
    assert.equal(options.headers["X-Odoo-Database"], "lab");
    if (url.pathname.includes("mrp.production")) return response([parent]);
    assert.deepEqual(JSON.parse(options.body).domain, [["production_id", "=", 4], ["company_id", "=", 2],
      ["id", "in", [7, 8]]]);
    return response(result);
  };
  const { operations: list } = await operations(b, reader());
  assert.deepEqual(list.map(row => [row.name, row.sequence, row.workstation]),
    [["Machine", 5, "Mill"], ["Deburr", 10, "Mill"]]);
  assert.deepEqual((await operations({ ...b, operationReference: list[0].reference }, reader())).operation, list[0]);
  await assert.rejects(operations({ ...b, operationReference: list[0].reference, reference: "OTHER" }, reader()),
    /not visible/);
  await assert.rejects(operations(b, reader(rows.slice(0, 1))), /Incomplete/);
  await assert.rejects(operations(b, reader([rows[0], { ...rows[1], production_id: [9, "Foreign"] }])), /binding/);
  await assert.rejects(operations(b, reader(rows, { ...order, location_src_id: [9, "Foreign"] })), /parent/);
});

test("OpenMES operations verify batch and workstation scope, and do not expose staff fields", async () => {
  const b = { source: "openmes", lineId: 2, orderId: 4, workOrder: "WO-4", batchId: 6 };
  const parent = { id: 4, order_no: "WO-4", line_id: 2, status: "IN_PROGRESS" };
  const row = { id: 8, batch_id: 6, step_number: 1, name: "Assemble", status: "DONE", workstation_id: 5,
    started_by: { name: "private staff" } };
  const reader = (batchOrder = 4, stationLine = 2, step = row) => url => {
    if (url.pathname.endsWith("/work-orders/4")) return response({ data: parent });
    if (url.pathname.endsWith("/batches/6")) return response({ data: { id: 6, work_order_id: batchOrder, steps: [step] } });
    assert.equal(url.pathname, "/api/v1/workstations/5");
    return response({ data: { id: 5, line_id: stationLine, name: "Assembly 1", workers: ["private worker"] } });
  };
  const result = await operations(b, reader());
  assert.equal(result.operations[0].workstation, "Assembly 1");
  assert.ok(!JSON.stringify(result).includes("private"));
  assert.equal((await operations(b, reader(4, 2, { ...row, workstation_id: null }))).operations[0].workstation, null);
  await assert.rejects(operations(b, reader(9)), /batch/);
  await assert.rejects(operations(b, reader(4, 3)), /outside/);
  await assert.rejects(operations(b, reader(4, 2, { ...row, batch_id: 7 })), /binding/);
});

test("Carbon operations stay inside the authorized job route and require complete coverage", async () => {
  const b = { source: "carbon", companyId: "C", locationId: "L", orderId: "J", workOrder: "JOB-1", routeId: "R" };
  const row = { id: "O1", jobId: "J", companyId: "C", jobMakeMethodId: "R", order: 1.5,
    processId: "P", workCenterId: "WC", status: "Ready", description: "private notes" };
  const reader = (route = "R", location = "L", range = "0-0/1") => (url, options) => {
    assert.equal(options.headers.apikey, credentials.projectKey);
    switch (url.pathname) {
      case "/rest/v1/job": return response([{ id: "J", companyId: "C", locationId: "L", jobId: "JOB-1" }]);
      case "/rest/v1/jobMakeMethod": return response([{ id: "R", jobId: "J", companyId: "C" }]);
      case "/rest/v1/jobOperation":
        assert.equal(url.searchParams.get("jobMakeMethodId"), "eq.R");
        return new Response(JSON.stringify([{ ...row, jobMakeMethodId: route }]), { headers: { "Content-Range": range } });
      case "/rest/v1/process": return response([{ id: "P", companyId: "C", name: "Turn" }]);
      case "/rest/v1/workCenter": return response([{ id: "WC", companyId: "C", locationId: location, name: "Lathe" }]);
      default: assert.fail(url.pathname);
    }
  };
  const result = await operations(b, reader());
  const { name, sequence, workstation } = result.operations[0];
  assert.deepEqual([name, sequence, workstation], ["Turn", 1.5, "Lathe"]);
  assert.ok(!JSON.stringify(result).includes("private"));
  await assert.rejects(operations(b, reader("OTHER")), /binding/);
  await assert.rejects(operations(b, reader("R", "OTHER")), /binding/);
  await assert.rejects(operations(b, reader("R", "L", "0-0/2")), /Incomplete/);
});

test("native production deadlines preserve source meaning and only use actual terminal completion", async () => {
  const odoo = { source: "odoo", operation: "production_due", workOrder: "WO", companyId: 2,
    database: "test-db", orderId: 3 };
  const mo = { id: 3, company_id: [2, "test"], state: "confirmed", date_deadline: "2026-05-15 12:00:00",
    date_finished: "2026-05-15 10:00:00" };
  const snapshot = await read(odoo, (url, req) => {
    assert.equal(url.pathname, "/json/2/mrp.production/search_read");
    assert.deepEqual(JSON.parse(req.body).context.allowed_company_ids, [2]);
    return response([mo]);
  });
  assert.equal(snapshot.production_due.REF.deadline, "2026-05-15T12:00:00Z");
  assert.equal(snapshot.production_due.REF.completed_at, null);
  await assert.rejects(read(odoo, () => response([{ ...mo, state: "done", date_finished: false }])), /completion/);
  const openmes = { source: "openmes", operation: "production_due", workOrder: "WO", orderId: 2, lineId: 7 };
  const order = { id: 2, line_id: 7, status: "DONE", due_date: "2026-05-14T23:00:00Z",
    completed_at: "2026-05-15T01:00:00Z" };
  assert.equal((await read(openmes, url => {
    assert.equal(url.pathname, "/api/v1/work-orders/2");
    return response({ data: order });
  })).production_due.REF.completed_at, order.completed_at);
  await assert.rejects(read(openmes, () => response({ data: { ...order, line_id: 8 } })), /does not match/);
  const carbon = { source: "carbon", operation: "production_due", workOrder: "WO", orderId: "J1",
    companyId: "A", locationId: "L", fixedBusinessOffset: "+08:00" };
  const job = { id: "J1", companyId: "A", locationId: "L", status: "Completed", deadlineType: "Hard Deadline",
    dueDate: "2026-05-15", completedDate: "2026-05-15T16:00:00Z" };
  assert.equal((await read(carbon, (url, req) => {
    assert.equal(req.headers.apikey, credentials.projectKey);
    assert.equal(url.pathname, "/rest/v1/job");
    assert.equal(url.searchParams.get("locationId"), "eq.L");
    return response([job]);
  })).production_due.REF.deadline, "2026-05-16T00:00:00+08:00");
  assert.equal((await read(carbon, () => response([{ ...job, deadlineType: "Soft Deadline" }]))).production_due.REF.deadline, null);
  await assert.rejects(read(carbon, () => response([{ ...job, companyId: "OTHER" }])), /does not match/);
});

test("Odoo merges timer overlaps and leaves unreconciled OEE inputs empty", async () => {
  const request = { source: "odoo", operation: "equipment_efficiency", database: "test-db",
    workcenterId: 1, companyId: 2, equipment: "MILL", from: "2026-05-15T00:00:00Z", until: "2026-05-16T00:00:00Z" };
  const base = { company_id: [2, "company"], workcenter_id: [1, "center"], loss_type: "productive" };
  const records = [{ ...base, id: 1, date_start: "2026-05-14 23:50:00", date_end: "2026-05-15 01:00:00" },
    { ...base, id: 2, date_start: "2026-05-15 00:45:00", date_end: "2026-05-15 01:30:00" }];
  const result = (await read(request, url => {
    assert.equal(url.pathname, "/json/2/mrp.workcenter.productivity/search_read");
    return response(records);
  })).equipment.REF;
  assert.equal(result.scope, "work_center");
  assert.equal(result.running_seconds, 5400);
  assert.equal(result.planned_seconds, null);
  assert.equal(result.good_pieces, null);
  const unclosed = await read(request, () => response([records[0], { ...records[1], date_end: false }]));
  assert.equal(unclosed.equipment.REF.running_seconds, null);
  await assert.rejects(read(request, () => response([records[0], records[0]])), /does not match/);
});

test("OpenMES can observe carry-in faults while refusing truncated workstation histories", async () => {
  const request = { source: "openmes", operation: "equipment_maintenance", lineId: 2, workstationId: 8,
    equipment: "MILL", failureCodes: ["failure"], from: "2026-05-15T00:00:00Z", until: "2026-05-16T00:00:00Z" };
  const stop = { id: 1, line_id: 2, workstation_id: 8, started_at: "2026-05-14T23:50:00Z",
    ended_at: "2026-05-15T00:20:00Z", reason: { code: "failure" } };
  const records = [stop, { ...stop, id: 2, reason: { code: "planned" } }];
  const page = (data, total = data.length) => ({ data, meta: { total } });
  const snapshot = await read(request, url => {
    assert.equal(url.searchParams.get("workstation_id"), "8");
    assert.equal(url.searchParams.has("date_from"), false);
    return response(page(records));
  });
  assert.equal(snapshot.maintenance.REF.failures.length, 1);
  await assert.rejects(read(request, () => response(page(records, 101))), /Incomplete/);
  await assert.rejects(read(request, () => response(page([{ ...stop, workstation_id: 9 }]))), /does not match/);
});

test("scoped observations redact extra fields and avoid treating batch checks as piece yield", async () => {
  const openmes = { source: "openmes", operation: "quality_observation", batchId: 1, checkId: 2, batch: "B" };
  const check = { id: 2, batch_id: 1, checked_at: "2026-05-15T12:00:00Z", production_quantity: 10,
    all_passed: false, checkedBy: "PRIVATE-FIELD" };
  const snapshot = await read(openmes, () => response({ data: [check] }));
  assert.equal(snapshot.quality_observations.REF.passed, false);
  assert.ok(!JSON.stringify(snapshot).includes("PRIVATE-FIELD"));
  await assert.rejects(read(openmes, () => response({ data: [{ ...check, batch_id: 3 }] })), /does not match/);
  const carbon = { source: "carbon", companyId: "C", locationId: "L", operation: "quality_observation",
    caseId: "case", itemId: "ITEM", item: "GEAR" };
  const ncr = { id: "case", companyId: "C", locationId: "L", itemId: "ITEM",
    openDate: "2026-05-15", closeDate: null, quantity: "5.0000", status: "Registered" };
  assert.equal((await read(carbon, url => {
    assert.equal(url.pathname, "/rest/v1/nonConformance");
    return response([ncr]);
  })).quality_observations.REF.affected_quantity, 5);
  await assert.rejects(read(carbon, () => response([{ ...ncr, quantity: "5.05" }])), /precision/);
});

test("inventory positions retain reservations and quarantine independently of coverage", async () => {
  const odoo = { source: "odoo", database: "db", operation: "stock_position", companyId: 1, productId: 2,
    locationId: 3, uomId: 4, quantId: 5, item: "GEAR", location: "RAW" };
  const quant = { id: 5, company_id: [1, "company"], product_id: [2, "item"], location_id: [3, "raw"],
    product_uom_id: [4, "Units"], quantity: 20, reserved_quantity: 6 };
  assert.equal((await read(odoo, () => response([quant]))).stock_positions.REF.reserved, 6);
  await assert.rejects(read(odoo, () => response([{ ...quant, reserved_quantity: null }])), /does not match/);
  const openmes = { source: "openmes", operation: "batch_impact", lotId: 5, materialId: 2, warehouseId: 3,
    item: "GEAR", unit: "pcs" };
  const lot = { id: 5, material_id: 2, warehouse_id: 3, unit_of_measure: "pcs", status: "quarantine", quantity_available: 12 };
  assert.equal((await read(openmes, () => response({ data: lot }))).lots.REF.issuable_quantity, 0);
  assert.equal((await read(openmes, () => response({ data: { ...lot, status: "released" } }))).lots.REF.issuable_quantity, null);
});

test("maintenance request and dispatch retain distinct timelines and reject out-of-scope resources", async () => {
  const odoo = { source: "odoo", database: "db", operation: "maintenance_observation", companyId: 1,
    equipmentId: 4, requestId: 5, equipment: "MILL" };
  const request = { id: 5, company_id: [1, "company"], equipment_id: [4, "mill"],
    maintenance_type: "preventive", schedule_date: "2026-05-15 11:00:00", close_date: false, archive: false };
  assert.equal((await read(odoo, () => response([request]))).maintenance_observations.REF.scheduled_at, "2026-05-15T11:00:00Z");
  const carbon = { source: "carbon", companyId: "C", operation: "maintenance_observation",
    dispatchId: "MD", workCenterId: "WC", workCenter: "MILL" };
  const dispatch = { id: "MD", companyId: "C", workCenterId: "WC", source: "Reactive", status: "Completed",
    plannedStartTime: null, actualStartTime: "2026-05-15T10:00:00Z",
    actualEndTime: "2026-05-15T10:30:00Z", completedAt: "2026-05-15T11:00:00Z" };
  assert.equal((await read(carbon, url => {
    assert.equal(url.pathname, "/rest/v1/maintenanceDispatch");
    return response([dispatch]);
  })).maintenance_observations.REF.ended_at, dispatch.actualEndTime);
  await assert.rejects(read(carbon, () => response([{ ...dispatch, workCenterId: "OTHER" }])), /does not match/);
});


test("bundles merge scoped records but reject mixed organizations and duplicate references", async () => {
  const base = { ...common, source: "carbon", operation: "quality_observation", companyId: "A",
    locationId: "L", itemId: "ITEM", item: "GEAR" };
  const fixture = url => response([{ id: url.searchParams.get("id").slice(3), companyId: "A",
    locationId: "L", itemId: "ITEM", openDate: "2026-05-15", closeDate: null, quantity: 1, status: "Registered" }]);
  const first = { ...base, caseId: "one", reference: "__proto__" };
  const second = { ...base, caseId: "two", reference: "SECOND" };
  const bundle = await readAnalysisBundle([first, second], credentials, fixture);
  assert.deepEqual(Object.keys(bundle.quality_observations), ["__proto__", "SECOND"]);
  await assert.rejects(readAnalysisBundle([first, { ...second, companyId: "B" }], credentials,
    () => assert.fail("mixed organizations reached the source")), /share one origin/);
  await assert.rejects(readAnalysisBundle([first, first], credentials, fixture), /Duplicate/);
});

test("delay evidence binds the displayed order and parent ID before reading stops", async () => {
  const binding = { source: "openmes", operation: "work_order_delay", orderId: 2, lineId: 7,
    workOrder: "WO-123", line: "LINE-A" };
  const order = { id: 2, line_id: 7, order_no: "WO-123", status: "DONE",
    due_date: "2026-05-15T12:00:00Z", completed_at: "2026-05-15T12:30:00Z" };
  const stop = { id: 1, work_order_id: 2, type: "MATERIAL_SHORTAGE", reason: "private note",
    stopped_at: "2026-05-15T11:25:00Z", resumed_at: "2026-05-15T12:10:00Z" };
  const responses = (parent, stops) => url =>
    response({ data: url.pathname.endsWith("/stops") ? stops : parent });
  const snapshot = await read(binding, responses(order, [stop]));
  assert.equal(snapshot.work_order_delays.REF.stops[0].category, "material_shortage");
  assert.ok(!JSON.stringify(snapshot).includes("private note"));
  let requests = 0;
  await assert.rejects(read(binding, url => {
    requests++;
    return responses({ ...order, order_no: "WO-777" }, [stop])(url);
  }), /displayed order number/);
  assert.equal(requests, 1);
  await assert.rejects(read(binding, responses(order, [{ ...stop, work_order_id: 8 }])), /does not match/);
  await assert.rejects(read(binding, responses(order, [{ ...stop, resumed_at: "2026-05-15T12:31:00Z" }])), /chronology/);
  const slash = await read({ ...binding, workOrder: "WO-123/A" }, responses({ ...order, order_no: "WO-123/A" }, []));
  assert.equal(slash.production_due.REF.work_order, "WO-123/A");
  await assert.rejects(read(binding, url => url.pathname.endsWith("/stops")
    ? response({ data: [], meta: { total: 1 } }) : response({ data: order })), /Incomplete/);
  const empty = await read(binding, responses(order, []));
  assert.deepEqual(empty.work_order_delays.REF.stops, []);
});

test("OpenMES batch descendants are exposed only after each work order verifies against the authorized line", async () => {
  const binding = {source:"openmes", operation:"batch_impact", lotId:5, materialId:2, warehouseId:3,
    item:"PUMP", unit:"pcs", genealogyLineId:7};
  const lot = {id:5, material_id:2, warehouse_id:3, unit_of_measure:"pcs", status:"consumed", quantity_available:0};
  const order = {id:8, order_no:"WA-PUMP", line_id:7, status:"DONE", due_date:null,
    completed_at:"2026-05-15T08:00:00Z"};
  function source(url, lineId, edges) {
    if (url.pathname === "/api/v1/material-lots/5") return response({data:lot});
    if (url.pathname.endsWith("/genealogy/forward")) return response({data:{lot, consumptions:edges}});
    assert.equal(url.pathname,"/api/v1/work-orders/8");
    return response({data:{...order,line_id:lineId}});
  }
  const edge = {material_lot_id:5, batch_step:{batch:{work_order_id:8, work_order:order}}};
  const observed = await read(binding, url => source(url, 7, [edge, edge]));
  assert.deepEqual(observed.lots.REF.affected_work_orders, ["WA-PUMP"]);
  const empty = await read(binding, url => source(url, 7, []));
  assert.deepEqual(empty.lots.REF.affected_work_orders, []);
  await assert.rejects(read(binding, url => source(url, 9, [edge])), /does not match binding/);
  await assert.rejects(read(binding, url => source(url, 7, [{...edge, material_lot_id:6}])), /genealogy edge/);
});

const rosterBinding = { source: "openmes", operation: "work_order_roster",
  lineId: 7, line: "LINE-A", orderIds: [2, 4] };
const rosterOrders = [2, 3, 4].map(id => ({ id, line_id: 7, order_no: `WO-${id}`, status: "ACCEPTED",
  due_date: "2026-05-15T12:00:00Z", description: "private note" }));
const rosterPage = (data, meta = {}) => ({ data, meta: {
  current_page: 1, per_page: 20, last_page: 1, total: data.length, ...meta,
} });

test("OpenMES roster uses scoped list and publishes only separately approved, rechecked orders", async () => {
  const paths = [];
  const request = (url, options) => {
    paths.push(url.pathname);
    assert.equal(options.method, "GET");
    if (url.pathname === "/api/v1/work-orders") {
      assert.deepEqual(Object.fromEntries(url.searchParams), { line_id: "7", page: "1", per_page: "20",
        fields: "summary", "include[]": "line" });
      return response(rosterPage(rosterOrders));
    }
    if (url.pathname.endsWith("/stops")) return response({ data: [] });
    return response({ data: rosterOrders.find(row => url.pathname.endsWith(`/${row.id}`)) });
  };
  const result = await read(rosterBinding, request);
  assert.deepEqual(paths, ["/api/v1/work-orders", "/api/v1/work-orders/2", "/api/v1/work-orders/2/stops",
    "/api/v1/work-orders/4", "/api/v1/work-orders/4/stops"]);
  const refs = Object.keys(result.production_due);
  assert.deepEqual(refs, Object.keys(result.work_order_delays));
  assert.ok(refs.every(ref => /^WO-[a-f0-9]{48}$/.test(ref)));
  assert.deepEqual(Object.values(result.production_due).map(order => order.work_order), ["WO-2", "WO-4"]);
  assert.ok(!JSON.stringify(result).includes("private note"));
  assert.deepEqual(Object.keys((await read(rosterBinding, request)).production_due), refs);
});

test("OpenMES roster rejects pagination, duplicate rows and mismatched lists before reading any details", async () => {
  const empty = await read(rosterBinding, () => response(rosterPage([])));
  assert.deepEqual(empty.work_order_delays, {});
  for (const invalid of [
    rosterPage(rosterOrders, { total: 21, last_page: 2 }),
    rosterPage(rosterOrders, { current_page: 2 }),
    rosterPage([rosterOrders[0], rosterOrders[0]]),
    rosterPage([{ ...rosterOrders[0], line_id: 8 }, rosterOrders[2]]),
  ]) {
    await assert.rejects(read(rosterBinding, url => {
      assert.equal(url.pathname, "/api/v1/work-orders");
      return response(invalid);
    }), /roster/);
  }
  await assert.rejects(read({ ...rosterBinding, orderIds: [2, 2] }, () => assert.fail("Invalid roster fetched")),
    /roster scope/);
  await assert.rejects(read(rosterBinding, url => {
    assert.ok(!url.pathname.endsWith("/stops"));
    if (url.pathname === "/api/v1/work-orders") return response(rosterPage([rosterOrders[0]]));
    return response({ data: { ...rosterOrders[0], order_no: "WO-MOVED" } });
  }), /displayed order number/);
});

test("OpenMES roster reads both complete pages before selecting approved rows", async () => {
  const orders = Array.from({ length: 21 }, (_, i) => ({ ...rosterOrders[0], id: i + 1, order_no: `WO-${i + 1}` }));
  const calls = [];
  const source = (url, duplicate = false) => {
    if (url.pathname === "/api/v1/work-orders") {
      const page = Number(url.searchParams.get("page"));
      calls.push(page);
      const data = page === 1 ? orders.slice(0, 20) : [orders[duplicate ? 0 : 20]];
      return response(rosterPage(data, { current_page: page, last_page: 2, total: 21 }));
    }
    calls.push(url.pathname);
    if (url.pathname.endsWith("/stops")) return response({ data: [] });
    return response({ data: orders.find(row => url.pathname.endsWith(`/${row.id}`)) });
  };
  const binding = { ...rosterBinding, orderIds: [1, 21] };
  const snapshot = await read(binding, url => source(url));
  assert.deepEqual(Object.values(snapshot.production_due).map(row => row.work_order), ["WO-1", "WO-21"]);
  assert.deepEqual(calls, [1, 2, "/api/v1/work-orders/1", "/api/v1/work-orders/1/stops",
    "/api/v1/work-orders/21", "/api/v1/work-orders/21/stops"]);
  calls.length = 0;
  await assert.rejects(read(binding, url => source(url, true)), /authorized line/);
  assert.deepEqual(calls, [1, 2]);
});

test("Odoo roster reads scoped manufacturing orders with unknown stop history", async () => {
  const binding = { source: "odoo", operation: "work_order_roster", database: "lab", line: "WA",
    companyId: 2, locationId: 4, orderIds: [8, 9] };
  const row = { id: 8, company_id: [2, "Company"], location_src_id: [4, "Stock"], name: "WA/MO/0008",
    state: "done", date_deadline: "2026-05-15 12:00:00", date_finished: "2026-05-15 13:00:00" };
  const result = await read(binding, (url, options) => {
    assert.equal(url.pathname, "/json/2/mrp.production/search_read");
    assert.equal(options.headers["X-Odoo-Database"], "lab");
    assert.deepEqual(JSON.parse(options.body).domain, [
      ["company_id", "=", 2], ["location_src_id", "=", 4], ["id", "in", [8, 9]],
    ]);
    return response([row]);
  });
  assert.equal(Object.values(result.production_due)[0].work_order, row.name);
  assert.deepEqual(Object.values(result.work_order_delays), [{ line: "WA", stops: null }]);
  await assert.rejects(read(binding, () => response([{ ...row, location_src_id: [5, "Other"] }])), /authorized scope/);
  await assert.rejects(read(binding, () => response([{ ...row, id: 99 }])), /authorized scope/);
});

test("Carbon roster validates exact range, location and readable job number", async () => {
  const binding = { source: "carbon", operation: "work_order_roster", line: "WA", companyId: "C",
    locationId: "L", orderIds: ["job.1"], fixedBusinessOffset: "+08:00" };
  const row = { id: "job.1", companyId: "C", locationId: "L", jobId: "JOB-001",
    status: "Ready", dueDate: "2026-05-15", deadlineType: "Hard Deadline", completedDate: null };
  const result = await read(binding, (url, options) => {
    assert.equal(url.pathname, "/rest/v1/job");
    assert.deepEqual([url.searchParams.get("companyId"), url.searchParams.get("locationId"), url.searchParams.get("id")],
      ["eq.C", "eq.L", 'in.("job.1")']);
    assert.equal(options.headers.apikey, credentials.projectKey);
    assert.equal(options.headers.Prefer, "count=exact");
    return new Response(JSON.stringify([row]), { headers: { "Content-Range": "0-0/1" } });
  });
  const [due] = Object.values(result.production_due);
  assert.equal(due.work_order, "JOB-001");
  assert.equal(due.deadline, "2026-05-16T00:00:00+08:00");
  assert.deepEqual(Object.values(result.work_order_delays), [{ line: "WA", stops: null }]);
  const empty = await read(binding, () => new Response("[]", { headers: { "Content-Range": "*/0" } }));
  assert.deepEqual(empty.work_order_delays, {});
  await assert.rejects(read(binding, () => new Response(JSON.stringify([row]),
    { status: 206, headers: { "Content-Range": "0-0/2" } })), /Incomplete source record range/);
  await assert.rejects(read(binding, () => new Response(JSON.stringify([{ ...row, companyId: "foreign" }]),
    { headers: { "Content-Range": "0-0/1" } })), /authorized scope/);
});

test("Odoo batch observations verify the bound lot and retain unknown issue and genealogy status", async () => {
  const binding = {source:"odoo", operation:"batch_impact", database:"test",
    quantId:2, companyId:3, productId:4, locationId:5, uomId:6, lotId:7, item:"PUMP", location:"FG"};
  const quant = {id:2, company_id:[3,"Company"], product_id:[4,"Pump"], location_id:[5,"FG"],
    product_uom_id:[6,"Units"], lot_id:[7,"Lot"], quantity:10, reserved_quantity:0};
  const result = await read(binding, (url, request) => {
    assert.equal(url.pathname, "/json/2/stock.quant/search_read");
    assert.ok(JSON.parse(request.body).domain.some(([key,, value]) => key === "lot_id" && value === 7));
    return response([quant]);
  });
  assert.deepEqual(result.lots.REF, {material:"PUMP", status:"in_stock", booked_quantity:10,
    unit:"Units", issuable_quantity:null, affected_work_orders:null});
  await assert.rejects(read(binding, () => response([{...quant, lot_id:[8,"Other lot"]}])), /does not match binding/);
});

test("Odoo planned raw demand checks the manufacturing order before trusting the scoped stock move", async () => {
  const binding = {source:"odoo", database:"demo", operation:"material_requirements", workOrder:"WH/MO/00006",
    companyId:1, orderId:6, moveId:9, productId:3, locationId:4, uomId:5,
    item:"BLANK", location:"STAGING", unit:"Units"};
  const order = {id:6, company_id:[1,"Company"], name:"WH/MO/00006"};
  const move = {id:9, company_id:[1,"Company"], raw_material_production_id:[6,order.name],
    product_id:[3,"Blank"], location_id:[4,"Staging"], product_uom:[5,"Units"], state:"done",
    product_uom_qty:10, quantity:8};
  const fetchSource = (url, options, raw = move) => {
    assert.equal(options.headers["X-Odoo-Database"],"demo");
    if (url.pathname === "/json/2/mrp.production/search_read") return response([order]);
    assert.equal(url.pathname,"/json/2/stock.move/search_read");
    assert.deepEqual(JSON.parse(options.body).context,{allowed_company_ids:[1]});
    return response([raw]);
  };
  assert.deepEqual((await read(binding,fetchSource)).material.REF,{
    work_order:order.name,material:"BLANK",location:"STAGING",unit:"Units",required:10,available:null,
  });
  await assert.rejects(read(binding,(url, options) => fetchSource(url, options, {...move,location_id:[7,"Other"]})), /does not match/);
  await assert.rejects(read(binding,(url, options) => fetchSource(url, options, {...move,product_uom_qty:null})), /planned quantity/);
});

test("OpenMES material demand checks authorized order, child batch and a unique material line", async () => {
  const binding = {source:"openmes", operation:"material_requirements", orderId:8, lineId:7, batchId:9,
    workOrder:"WA-PUMP", materialCode:"WA-BLANK", item:"BLANK", location:"LINE-WA", unit:"pcs"};
  const order = {id:8, line_id:7, status:"ACCEPTED", order_no:"WA-PUMP"};
  const batch = {id:9, work_order_id:8};
  const line = {material_code:"WA-BLANK", material_exists:true, unit_of_measure:"pcs",
    required_qty:"7.0000", available_qty:50, sufficient:true};
  function source(url, batchRow = batch, lines = [line]) {
    if (url.pathname === "/api/v1/work-orders/8") return response({data:order});
    if (url.pathname === "/api/v1/batches/9") return response({data:batchRow});
    assert.equal(url.pathname,"/api/v1/batches/9/allocation-preview");
    return response({data:lines});
  }
  const {material} = await read(binding, url => source(url));
  assert.equal(material.REF.required,7);
  assert.equal(material.REF.available,null);
  await assert.rejects(read(binding,url => {
    assert.notEqual(url.pathname,"/api/v1/batches/9/allocation-preview");
    return source(url,{id:9,work_order_id:10});
  }), /does not match binding/);
  await assert.rejects(read(binding,url => source(url,batch,[line,line])), /one authorized source record/);
});

test("Carbon job material reads total estimated demand with company, job and site checks", async () => {
  const binding = {source:"carbon", operation:"material_requirements", companyId:"C", locationId:"SITE",
    orderId:"JOB", workOrder:"JOB-1", materialId:"LINE", itemId:"PART", item:"BLANK", location:"SITE", unit:"EA"};
  function source(url, req, change = {}) {
    assert.equal(req.headers.apikey,"fixture-project");
    assert.equal(url.searchParams.get("companyId"),"eq.C");
    if (url.pathname === "/rest/v1/job") {
      assert.equal(url.searchParams.get("locationId"),"eq.SITE");
      return response([{id:"JOB", companyId:"C", locationId:"SITE", jobId:"JOB-1"}]);
    }
    assert.equal(url.pathname,"/rest/v1/jobMaterial");
    assert.equal(url.searchParams.get("jobId"),"eq.JOB");
    return response([{id:"LINE", companyId:"C", jobId:"JOB", itemId:"PART",
      unitOfMeasureCode:"EA", estimatedQuantity:"12.0000", ...change}]);
  }
  const {material} = await read(binding,(url, req) => source(url, req));
  assert.equal(material.REF.required,12);
  assert.equal(material.REF.available,null);
  await assert.rejects(read(binding,(url,req) => source(url,req,{jobId:"OTHER"})), /does not match binding/);
  await assert.rejects(read(binding,(url,req) => source(url,req,{estimatedQuantity:"12.5"})), /precision/);
});
