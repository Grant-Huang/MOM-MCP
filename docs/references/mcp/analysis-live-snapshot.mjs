// Trusted launcher helper. One explicit source binding per run; stdout is the
// same scoped snapshot accepted by the offline analysis MCP example.
import { readFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { pathToFileURL } from "node:url";

class ReadError extends Error {}
const guard = (ok, message) => { if (!ok) throw new ReadError(message); };
const id = value => Number.isSafeInteger(value) && value > 0;
const key = value => typeof value === "string" && /^[A-Za-z0-9_.-]{1,128}$/.test(value);
const publicSourceText = value => typeof value === "string" && value !== "" &&
  value === value.trim() && [...value].length <= 128 && !/[\p{Cc}\p{Cs}]/u.test(value);
const displayOrderNumber = value => typeof value === "string" && /^[A-Za-z0-9][A-Za-z0-9._/-]{0,63}$/.test(value);
const offset = value => value.endsWith("Z") ? "+00:00" : value.slice(-6);
function time(value) {
  if (typeof value !== "string" || !/^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d{1,9})?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/.test(value)) return false;
  const day = value.slice(0, 10);
  const midnight = Date.parse(`${day}T00:00:00Z`);
  return Number.isFinite(midnight) && new Date(midnight).toISOString().slice(0, 10) === day
    && Number.isFinite(Date.parse(value));
}

function whole(value, scale = 1) {
  if (typeof value === "string") {
    const parts = value.length <= 40 && /^(-?)(\d+)(?:\.(\d+))?$/.exec(value);
    guard(parts, "Unsupported source quantity or precision");
    const [, sign, integral, fraction = ""] = parts;
    const divisor = 10n ** BigInt(fraction.length);
    const scaled = BigInt(sign + integral + fraction) * BigInt(scale);
    guard(scaled % divisor === 0n, "Unsupported source quantity or precision");
    value = Number(scaled / divisor);
    scale = 1;
  }
  guard(typeof value === "number" && Number.isSafeInteger(value * scale), "Unsupported source quantity or precision");
  return value * scale;
}

function positiveQuantity(value, scale = 1) {
  const result = value == null ? null : whole(value, scale);
  guard(result === null || result >= 0, "Negative production or count quantity");
  return result;
}

function record(rows) {
  guard(Array.isArray(rows) && rows.length === 1 && rows[0] && typeof rows[0] === "object", "Expected one authorized source record");
  return rows[0];
}

function originUrl(value) {
  guard(typeof value === "string" && URL.canParse(value), "Invalid source origin");
  const url = new URL(value);
  const loopback = ["127.0.0.1", "[::1]"].includes(url.hostname);
  guard((url.protocol === "https:" || (url.protocol === "http:" && loopback))
    && url.href === `${url.origin}/`, "Invalid source origin");
  return url;
}

function sourceReader(binding, credentials, request) {
  guard(binding && key(binding.site) && key(binding.reference), "Invalid site or record reference");
  const origin = originUrl(binding.origin);
  const { token, projectKey } = credentials;
  guard(typeof token === "string" && /^[!-~]+$/.test(token), "Missing or invalid source credential");
  const headers = { Accept: "application/json", Authorization: `Bearer ${token}` };
  async function read(path, query, body, exactCount = false) {
    const url = new URL(path, origin);
    url.search = new URLSearchParams(query);
    const response = await request(url, {
      method: body === undefined ? "GET" : "POST",
      headers: { ...headers, ...(body === undefined ? {} : { "Content-Type": "application/json" }),
        ...(exactCount ? { Prefer: "count=exact" } : {}) },
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "error", signal: AbortSignal.timeout(10_000),
    });
    guard(response.status === 200 || (exactCount && response.status === 206),
      `Source returned HTTP ${response.status}`);
    const data = await response.json();
    if (exactCount) {
      const range = Array.isArray(data) && (data.length ? `0-${data.length - 1}/${data.length}` : "*/0");
      guard(range && response.headers.get("content-range") === range, "Incomplete source record range");
    }
    return data;
  }
  return { headers, read, projectKey };
}

export async function readQualityTrace(b, credentials, request = fetch) {
  const { headers, read, projectKey } = sourceReader(b, credentials, request);
  guard(["inspections", "trace"].includes(b.mode) && ["odoo", "openmes", "carbon"].includes(b.source),
    "Invalid quality trace mode or source");
  if (b.source === "carbon") {
    guard(typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon quality credential");
    headers.apikey = projectKey;
  }
  const context = { source: b.source, site: b.site };
  if (b.mode === "inspections") {
    guard(displayOrderNumber(b.workOrder) && (b.inspectionReference === undefined || /^QC-[a-f0-9]{48}$/.test(b.inspectionReference)),
      "Invalid inspection scope");
    const rows = b.source === "openmes" ? await readOpenMesInspections(b, read)
      : b.source === "carbon" ? await readCarbonJobCases(b, read) : null;
    guard(rows !== null, "No verified Odoo Community inspection source for this binding");
    const inspections = rows.map(({ id, ...row }) => {
      const binding = JSON.stringify([b.origin, b.source, b.site, b.reference, b.companyId, b.locationId,
        b.tenantId, b.lineId, b.orderId, b.batchId, b.lotId, id]);
      const reference = `QC-${createHash("sha256").update(binding).digest("hex").slice(0, 48)}`;
      return { reference, ...row };
    });
    if (b.inspectionReference === undefined) return { ...context, work_order: b.workOrder, inspections };
    const inspection = inspections.find(row => row.reference === b.inspectionReference);
    guard(inspection, "Inspection is not visible for the bound work order");
    return { ...context, work_order: b.workOrder, inspection };
  }
  guard(publicSourceText(b.lotNumber), "Invalid trace lot number");
  const result = b.source === "openmes" ? await readOpenMesTrace(b, read)
    : b.source === "odoo" ? await readOdooTrace(b, headers, read) : await readCarbonTrace(b, read);
  return { ...context, lot: b.lotNumber, ...result };
}

async function readOpenMesInspections(b, read) {
  guard([b.tenantId, b.batchId].every(id) && publicSourceText(b.lotNumber), "Invalid OpenMES production inspection scope");
  const order = await readOpenMesOrder(b, read, true);
  guard(order.tenant_id === b.tenantId, "OpenMES inspection tenant does not match binding");
  const batch = (await read(`/api/v1/batches/${b.batchId}`))?.data;
  guard(batch?.id === b.batchId && batch.work_order_id === b.orderId && batch.lot_number === b.lotNumber,
    "OpenMES inspection batch is outside the bound work order or lot");
  const rows = (await read(`/api/v1/batches/${b.batchId}/quality-checks`))?.data;
  guard(Array.isArray(rows) && rows.length <= 100 && new Set(rows.map(row => row?.id)).size === rows.length,
    "Incomplete OpenMES production inspections");
  return rows.map(row => {
    guard(id(row?.id) && row.batch_id === b.batchId && row.tenant_id === b.tenantId && time(row.checked_at)
      && Date.parse(row.checked_at) <= Date.now() && typeof row.all_passed === "boolean",
    "OpenMES inspection is outside the bound batch or has invalid fields");
    return { id: row.id, kind: "production_check", lot: b.lotNumber, checked_at: row.checked_at,
      result: row.all_passed ? "pass" : "fail", production_quantity: positiveQuantity(row.production_quantity) };
  });
}

async function readOpenMesTrace(b, read) {
  guard([b.tenantId, b.lineId, b.warehouseId, b.materialId, b.lotId].every(id), "Invalid OpenMES lot trace scope");
  const lot = (await read(`/api/v1/material-lots/${b.lotId}`))?.data;
  guard(lot?.id === b.lotId && lot.tenant_id === b.tenantId && lot.warehouse_id === b.warehouseId
    && lot.material_id === b.materialId && lot.lot_number === b.lotNumber, "OpenMES trace lot does not match binding");
  const direct = (await readOpenMesLotOrders({ ...b, genealogyLineId: b.lineId }, lot.status, read))
    .map(work_order => ({ work_order }));
  const trace = (await read(`/api/v1/material-lots/${b.lotId}/where-used`, {
    max_depth: "8", limit: "32", include_removed: "0",
  }))?.data;
  guard(trace?.lot?.id === b.lotId && trace.lot.lot_number === b.lotNumber && trace.lot.material?.id === b.materialId
    && trace.truncated === false && ["unit", "batch", "none"].includes(trace.precision)
    && Array.isArray(trace.direct_units) && Array.isArray(trace.parent_units)
    && trace.direct_units.length === trace.totals?.direct_units && trace.parent_units.length === trace.totals?.parent_units
    && trace.direct_units.length + trace.parent_units.length <= 32, "Incomplete OpenMES serial containment trace");
  if (trace.precision !== "unit") {
    guard(trace.direct_units.length === 0 && trace.parent_units.length === 0,
      "Unexpected units in OpenMES batch fallback");
    return { direct, trace_scope: direct.length ? "direct_batch_consumption"
      : trace.precision === "none" && trace.batch_level?.totals?.quantity_consumed === 0
        ? "no_recorded_usage" : "unverified_usage", downstream_units: null };
  }
  const nodes = new Map();
  for (const row of [...trace.direct_units, ...trace.parent_units]) {
    guard(id(row?.id) && !nodes.has(row.id) && Number.isSafeInteger(row.depth) && row.depth >= 0 && row.depth <= 8
      && publicSourceText(row.serial_no ?? row.psn) && id(row.work_order?.id) && displayOrderNumber(row.work_order.order_no)
      && id(row.batch?.id) && Array.isArray(row.contained_in) && row.contained_in.length <= 32,
    "Incomplete OpenMES serial unit context");
    nodes.set(row.id, row);
  }
  guard(trace.direct_units.length > 0 && trace.direct_units.every(row => row.depth === 0
    && Array.isArray(row.bindings) && row.bindings.some(binding => binding?.installed === true && binding.match === "material_lot"))
    && trace.parent_units.every(row => row.depth > 0), "OpenMES lot has no verified direct serial binding");
  const active = new Set();
  const visited = new Set();
  function visit(id) {
    guard(nodes.has(id) && !active.has(id), "OpenMES serial containment has a cycle or missing link");
    if (visited.has(id)) return;
    active.add(id);
    for (const edge of nodes.get(id).contained_in) visit(edge?.id);
    active.delete(id);
    visited.add(id);
  }
  for (const row of trace.direct_units) visit(row.id);
  guard(visited.size === nodes.size, "OpenMES serial containment includes an unreachable unit");
  const frontier = trace.direct_units.map(row => [row.id, 0]);
  const checked = new Set();
  for (let index = 0; index < frontier.length; index++) {
    const [id, depth] = frontier[index];
    if (checked.has(id)) continue;
    checked.add(id);
    const row = nodes.get(id);
    guard(row.depth === depth, "OpenMES serial containment depth does not match its links");
    for (const edge of row.contained_in) frontier.push([edge.id, depth + 1]);
  }
  const orders = new Map();
  const batches = new Map();
  const downstream_units = [];
  for (const row of nodes.values()) {
    const orderId = row.work_order.id;
    const batchId = row.batch.id;
    if (!orders.has(orderId)) {
      const order = await readOpenMesOrder({ ...b, orderId, workOrder: row.work_order.order_no }, read, true);
      guard(order.tenant_id === b.tenantId, "OpenMES serial work order is outside the bound tenant");
      orders.set(orderId, order.order_no);
    }
    guard(orders.get(orderId) === row.work_order.order_no, "OpenMES serial work order number changed");
    if (!batches.has(batchId)) {
      const batch = (await read(`/api/v1/batches/${batchId}`))?.data;
      guard(batch?.id === batchId, "OpenMES serial batch is unavailable");
      batches.set(batchId, batch.work_order_id);
    }
    guard(batches.get(batchId) === orderId, "OpenMES serial batch does not match its work order");
    const unit = (await read(`/api/v1/serial-units/${row.id}`))?.data;
    guard(unit?.id === row.id && unit.tenant_id === b.tenantId && unit.work_order_id === orderId && unit.batch_id === batchId
      && (unit.serial_no ?? unit.psn) === (row.serial_no ?? row.psn), "OpenMES serial identity is outside the bound order");
    downstream_units.push({ serial: unit.serial_no ?? unit.psn, work_order: orders.get(orderId), depth: row.depth });
  }
  return { direct, trace_scope: "verified_serial_containment", downstream_units };
}

async function readScopedCarbonQualityRows(read, path, scope, fields) {
  const rows = await read(path, {
    select: [...Object.keys(scope), ...fields].join(","),
    ...Object.fromEntries(Object.entries(scope).map(([name, value]) => [name, `eq.${value}`])), limit: "101",
  }, undefined, true);
  guard(rows.length <= 100 && new Set(rows.map(row => row?.id)).size === rows.length
    && rows.every(row => key(row?.id) && Object.entries(scope).every(([name, value]) => row[name] === value)),
  "Incomplete or out-of-scope Carbon quality records");
  return rows;
}

async function readCarbonJobCases(b, read) {
  guard([b.companyId, b.locationId, b.orderId, b.itemId, b.lotId].every(key) && publicSourceText(b.lotNumber),
    "Invalid Carbon quality case scope");
  const job = await readCarbonRow(read, "/rest/v1/job",
    { id: b.orderId, companyId: b.companyId, locationId: b.locationId }, ["jobId"]);
  guard(job.jobId === b.workOrder, "Carbon job number does not match inspection scope");
  await verifyCarbonTraceLot(b, read);
  const productionLinks = await readScopedCarbonQualityRows(read, "/rest/v1/nonConformanceJobOperation",
    { jobId: b.orderId, companyId: b.companyId }, ["id", "nonConformanceId", "jobOperationId"]);
  const lotLinks = await readScopedCarbonQualityRows(read, "/rest/v1/nonConformanceTrackedEntity",
    { trackedEntityId: b.lotId, companyId: b.companyId }, ["id", "nonConformanceId"]);
  guard([...productionLinks, ...lotLinks].every(row => key(row.nonConformanceId))
    && productionLinks.every(row => key(row.jobOperationId)), "Invalid Carbon case links");
  const lotCases = new Set(lotLinks.map(row => row.nonConformanceId));
  const matches = productionLinks.filter(row => lotCases.has(row.nonConformanceId));
  const cases = [];
  for (const operationId of new Set(matches.map(row => row.jobOperationId))) {
    await readCarbonRow(read, "/rest/v1/jobOperation",
      { id: operationId, jobId: b.orderId, companyId: b.companyId }, []);
  }
  for (const caseId of new Set(matches.map(row => row.nonConformanceId))) {
    const quality = await readCarbonQuality({ ...b, caseId, item: b.itemId }, read);
    cases.push({ id: caseId, kind: quality.kind, lot: b.lotNumber, opened_on: quality.opened_on,
      closed_on: quality.closed_on, status: quality.status, affected_quantity: quality.affected_quantity });
  }
  return cases;
}

async function verifyCarbonTraceLot(b, read) {
  const lot = await readCarbonRow(read, "/rest/v1/trackedEntity",
    { id: b.lotId, companyId: b.companyId, itemId: b.itemId }, ["readableId"]);
  guard(lot.readableId === b.lotNumber, "Carbon tracked lot number does not match binding");
}

async function readCarbonTrace(b, read) {
  guard([b.companyId, b.locationId, b.itemId, b.lotId].every(key), "Invalid Carbon trace stock scope");
  stockWindow(b);
  await verifyCarbonTraceLot(b, read);
  const scope = { companyId: b.companyId, locationId: b.locationId, itemId: b.itemId, trackedEntityId: b.lotId,
    entryType: "Consumption", documentType: "Job Consumption" };
  const rows = await read("/rest/v1/itemLedger", {
    select: [...Object.keys(scope), "entryNumber", "documentId", "quantity", "createdAt"].join(","),
    ...Object.fromEntries(Object.entries(scope).map(([name, value]) => [name, `eq.${value}`])),
    and: `(createdAt.gte.${b.from},createdAt.lt.${b.until})`, limit: "101",
  }, undefined, true);
  guard(rows.length <= 100 && new Set(rows.map(row => row?.entryNumber)).size === rows.length
    && rows.every(row => row && id(row.entryNumber) && key(row.documentId) && time(row.createdAt)
      && Date.parse(row.createdAt) >= Date.parse(b.from) && Date.parse(row.createdAt) < Date.parse(b.until)
      && Object.entries(scope).every(([name, value]) => row[name] === value)), "Carbon lot consumption is outside the bound scope");
  const totals = new Map();
  for (const row of rows) {
    const quantity = whole(row.quantity);
    if (quantity < 0) totals.set(row.documentId, whole((totals.get(row.documentId) ?? 0) - quantity));
  }
  const direct = [];
  for (const [jobId, quantity] of totals) {
    const job = await readCarbonRow(read, "/rest/v1/job",
      { id: jobId, companyId: b.companyId, locationId: b.locationId }, ["jobId"]);
    guard(displayOrderNumber(job.jobId), "Carbon consuming job has no readable number");
    direct.push({ work_order: job.jobId, posted_consumption: quantity });
  }
  return { direct, trace_scope: "posted_job_consumption", downstream_units: null };
}

async function readOdooTrace(b, headers, read) {
  guard(key(b.database) && [b.companyId, b.locationId, b.productId, b.lotId].every(id)
    && [b.from, b.until].every(value => typeof value === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/.test(value)),
  "Invalid Odoo trace location or lot scope");
  stockWindow(b);
  headers["X-Odoo-Database"] = b.database;
  const context = { allowed_company_ids: [b.companyId] };
  const company = ["company_id", "=", b.companyId];
  const lookup = (model, id, fields) => read(`/json/2/${model}/search_read`, {}, {
    domain: [["id", "=", id], company], fields: ["id", "company_id", ...fields], context, limit: 2,
  }).then(record);
  const lot = await lookup("stock.lot", b.lotId, ["product_id", "name"]);
  guard(lot.id === b.lotId && lot.company_id?.[0] === b.companyId && lot.product_id?.[0] === b.productId
    && lot.name === b.lotNumber, "Odoo trace lot is outside the bound company or product");
  const format = instant => instant.slice(0, 19).replace("T", " ");
  const candidates = await scopedOdooStockRows(read, "stock.move.line",
    [company, ["product_id", "=", b.productId], ["lot_id", "=", b.lotId], ["location_id", "=", b.locationId],
      ["state", "=", "done"], ["date", ">=", format(b.from)], ["date", "<", format(b.until)]],
    ["id", "company_id", "product_id", "lot_id", "location_id", "state", "date", "move_id", "quantity_product_uom"], context);
  const totals = new Map();
  for (const row of candidates) {
    const at = odooTime(row.date);
    guard(row.company_id?.[0] === b.companyId && row.product_id?.[0] === b.productId && row.lot_id?.[0] === b.lotId
      && row.location_id?.[0] === b.locationId && row.state === "done" && at && Date.parse(at) >= Date.parse(b.from)
      && Date.parse(at) < Date.parse(b.until) && id(row.move_id?.[0]) && row.quantity_product_uom != null,
    "Odoo lot movement is outside the bound location or window");
    totals.set(row.move_id[0], whole((totals.get(row.move_id[0]) ?? 0) + positiveQuantity(row.quantity_product_uom)));
  }
  const orders = new Map();
  for (const [moveId, quantity] of totals) {
    const move = await lookup("stock.move", moveId, ["raw_material_production_id", "product_id", "location_id", "state"]);
    guard(move.id === moveId && move.company_id?.[0] === b.companyId && move.product_id?.[0] === b.productId
      && move.location_id?.[0] === b.locationId && move.state === "done", "Odoo lot movement does not match binding");
    if (move.raw_material_production_id === false || quantity === 0) continue;
    const orderId = move.raw_material_production_id?.[0];
    guard(id(orderId), "Odoo consuming manufacturing order is missing");
    orders.set(orderId, whole((orders.get(orderId) ?? 0) + quantity));
  }
  const direct = [];
  for (const [orderId, quantity] of orders) {
    const order = await lookup("mrp.production", orderId, ["name", "location_src_id"]);
    guard(order.id === orderId && order.company_id?.[0] === b.companyId && order.location_src_id?.[0] === b.locationId
      && displayOrderNumber(order.name), "Odoo consuming order is outside the bound location");
    direct.push({ work_order: order.name, posted_consumption: quantity });
  }
  return { direct, trace_scope: "posted_manufacturing_consumption", downstream_units: null };
}

export async function readStockAudit(b, credentials, request = fetch) {
  const { headers, read, projectKey } = sourceReader(b, credentials, request);
  guard(publicSourceText(b.item) && publicSourceText(b.unit)
    && (b.lotNumber === undefined || publicSourceText(b.lotNumber)), "Invalid inventory audit binding");
  let audit;
  if (b.source === "odoo") audit = await readOdooStockAudit(b, headers, read);
  else if (b.source === "openmes") audit = await readOpenMesStockAudit(b, read, credentials.erpToken, request);
  else if (b.source === "carbon") {
    guard(typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon audit credential");
    headers.apikey = projectKey;
    audit = await readCarbonStockAudit(b, read);
  } else throw new ReadError("Unsupported inventory audit source");
  if (b.lotNumber !== undefined) {
    const matches = audit.lots.filter(lot => lot.number === b.lotNumber);
    guard(matches.length === 1, "Lot is not uniquely visible in the authorized warehouse and item");
    audit.lots = matches;
  }
  return { source: b.source, site: b.site, item: b.item, unit: b.unit, ...audit };
}

function stockWindow(b) {
  guard(time(b.from) && time(b.until) && Date.parse(b.from) < Date.parse(b.until)
    && Date.parse(b.until) <= Date.now(), "Invalid inventory audit window");
}

async function scopedOdooStockRows(read, model, domain, fields, context) {
  const count = await read(`/json/2/${model}/search_count`, {}, { domain, context });
  guard(Number.isSafeInteger(count) && count >= 0 && count <= 100, "Inventory audit range exceeds 100 records");
  const rows = await read(`/json/2/${model}/search_read`, {}, { domain, fields, context, order: "id asc", limit: 101 });
  guard(Array.isArray(rows) && rows.length === count
    && rows.every(row => id(row?.id)) && new Set(rows.map(row => row.id)).size === rows.length,
  "Incomplete or duplicate Odoo inventory audit records");
  return rows;
}

async function readOdooStockAudit(b, headers, read) {
  stockWindow(b);
  guard([b.companyId, b.warehouseId, b.locationId, b.itemId].every(id) && key(b.database)
    && [b.from, b.until].every(value => /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/.test(value)),
  "Invalid Odoo stock audit scope");
  headers["X-Odoo-Database"] = b.database;
  const context = { allowed_company_ids: [b.companyId], active_test: false };
  const company = ["company_id", "=", b.companyId];
  const lookup = async (model, recordId, fields) => {
    const row = record(await read(`/json/2/${model}/search_read`, {}, {
      domain: [["id", "=", recordId], company], fields: ["id", "company_id", ...fields], context, limit: 2,
    }));
    guard(row.id === recordId && row.company_id?.[0] === b.companyId, "Odoo inventory record is outside the bound company");
    return row;
  };
  const warehouse = await lookup("stock.warehouse", b.warehouseId, ["name", "code", "view_location_id"]);
  const location = await lookup("stock.location", b.locationId, ["complete_name", "parent_path", "usage"]);
  guard(id(warehouse.view_location_id?.[0]) && location.usage === "internal"
    && typeof location.parent_path === "string" && location.parent_path.split("/").includes(String(warehouse.view_location_id[0]))
    && publicSourceText(location.complete_name) && publicSourceText(warehouse.name) && publicSourceText(warehouse.code),
  "Odoo stock location is outside the bound warehouse");
  const product = await lookup("product.product", b.itemId, ["default_code", "uom_id"]);
  guard(product.default_code === b.item && id(product.uom_id?.[0]) && product.uom_id[1] === b.unit,
    "Odoo inventory item or unit does not match binding");
  const material = [company, ["product_id", "=", b.itemId]];
  const quants = await scopedOdooStockRows(read, "stock.quant", [...material, ["location_id", "=", b.locationId]],
    ["id", "company_id", "product_id", "location_id", "lot_id", "quantity", "reserved_quantity"], context);
  const format = instant => instant.slice(0, 19).replace("T", " ");
  const moves = await scopedOdooStockRows(read, "stock.move.line", [...material, ["state", "=", "done"],
    ["date", ">=", format(b.from)], ["date", "<", format(b.until)], "|",
    ["location_id", "=", b.locationId], ["location_dest_id", "=", b.locationId]],
  ["id", "company_id", "product_id", "location_id", "location_dest_id", "lot_id", "date", "state", "quantity_product_uom"], context);
  const balances = new Map();
  const lotIds = new Set();
  const lotId = row => {
    if (row.lot_id === false) return null;
    guard(id(row.lot_id?.[0]), "Invalid Odoo stock lot relation");
    lotIds.add(row.lot_id[0]);
    return row.lot_id[0];
  };
  const matchesItem = row => row.company_id?.[0] === b.companyId && row.product_id?.[0] === b.itemId;
  for (const row of quants) {
    guard(matchesItem(row) && row.location_id?.[0] === b.locationId && row.reserved_quantity != null,
      "Odoo stock balance is outside the bound location");
    const id = lotId(row);
    const balance = balances.get(id) ?? { booked: 0, reserved: 0 };
    balance.booked = whole(balance.booked + whole(row.quantity));
    balance.reserved = whole(balance.reserved + positiveQuantity(row.reserved_quantity));
    balances.set(id, balance);
  }
  const movements = moves.map(row => {
    const at = odooTime(row.date);
    const source = row.location_id?.[0];
    const destination = row.location_dest_id?.[0];
    guard(matchesItem(row) && id(source) && id(destination) && (source === b.locationId || destination === b.locationId)
      && row.state === "done" && at && Date.parse(at) >= Date.parse(b.from) && Date.parse(at) < Date.parse(b.until)
      && row.quantity_product_uom != null, "Odoo movement is outside the bound location or window");
    const quantity = positiveQuantity(row.quantity_product_uom);
    return { at, lotId: lotId(row), quantity, change: quantity * (Number(destination === b.locationId)
      - Number(source === b.locationId)) };
  });
  const names = new Map();
  for (const id of lotIds) {
    const lot = await lookup("stock.lot", id, ["name", "product_id"]);
    guard(lot.product_id?.[0] === b.itemId && publicSourceText(lot.name), "Odoo lot is outside the bound item");
    names.set(id, lot.name);
  }
  return { warehouse: warehouse.name, locations: [location.complete_name],
    lots: [...names].map(([id, number]) => ({ number, status: null, booked: balances.get(id)?.booked ?? 0,
      reserved: balances.get(id)?.reserved ?? 0 })),
    movements: movements.map(({ lotId, ...row }) => ({ ...row, lot: names.get(lotId) ?? null })),
    net_change: movements.reduce((total, row) => whole(total + row.change), 0),
    movement_scope: "posted_exact_location", balance_verified: null };
}

async function readOpenMesStockAudit(b, read, erpToken, request) {
  guard([b.tenantId, b.warehouseId, b.itemId].every(id), "Invalid OpenMES inventory scope");
  const material = (await read(`/api/v1/materials/${b.itemId}`))?.data;
  guard(material?.id === b.itemId && material.tenant_id === b.tenantId && material.code === b.item
    && material.unit_of_measure === b.unit, "OpenMES inventory material is outside the bound tenant or item");
  const page = await read("/api/v1/material-lots", { material_id: b.itemId, page: 1, per_page: 100 });
  guard(Array.isArray(page?.data) && page.meta?.current_page === 1 && page.meta?.last_page === 1
    && page.meta?.total === page.data.length && page.data.length <= 100, "Incomplete OpenMES inventory lots");
  const seen = new Set();
  const lots = [];
  for (const row of page.data) {
    guard(id(row?.id) && !seen.has(row.id) && row.material_id === b.itemId && row.tenant_id === b.tenantId,
      "OpenMES inventory lot is outside the bound tenant or item");
    seen.add(row.id);
    if (row.warehouse_id !== b.warehouseId) continue;
    guard(row.unit_of_measure === b.unit && publicSourceText(row.lot_number) && row.quantity_available != null
      && ["received", "quarantine", "released", "consumed", "expired", "rejected"].includes(row.status),
    "Invalid OpenMES warehouse lot fields");
    lots.push({ number: row.lot_number, status: row.status, lot_balance: positiveQuantity(row.quantity_available) });
  }
  const result = { warehouse: null, locations: null, lots, lot_warehouse_id: b.warehouseId,
    movements: null, net_change: null, movement_warehouse_code: null, movement_scope: null, balance_verified: null };
  // ERP documents use a different credential and a warehouse code rather than the lot API's numeric ID.
  if (b.warehouseCode === undefined) return result;
  stockWindow(b);
  guard(publicSourceText(b.warehouseCode), "Invalid OpenMES ERP warehouse code");
  const { read: erp } = sourceReader(b, { token: erpToken }, request);
  const identity = (await erp("/api/v1/erp/me"))?.data;
  guard(identity?.tenant?.id === b.tenantId && Array.isArray(identity.scopes)
    && ["erp:masterdata:read", "erp:stock:read"].every(scope => identity.scopes.includes(scope)),
  "OpenMES ERP credential does not match the bound tenant or read scopes");
  const complete = async (path, query = {}) => {
    const page = await erp(path, { ...query, limit: 100 });
    guard(Array.isArray(page?.data) && page.data.length <= 100 && page.meta?.count === page.data.length
      && page.meta?.has_more === false && page.meta?.next_cursor === null, "Incomplete OpenMES ERP audit page");
    return page.data;
  };
  const warehouses = await complete("/api/v1/erp/warehouses");
  const warehouse = record(warehouses.filter(row => row?.code === b.warehouseCode));
  guard(publicSourceText(warehouse.name), "Invalid OpenMES ERP warehouse");
  const documents = await complete("/api/v1/erp/stock-documents",
    { warehouse: b.warehouseCode, status: "posted", since: b.from });
  const documentIds = new Set();
  const movements = [];
  for (const doc of documents) {
    guard(id(doc?.id) && !documentIds.has(doc.id) && doc.warehouse_code === b.warehouseCode && doc.status === "posted"
      && ["in", "out"].includes(doc.direction) && publicSourceText(doc.type) && time(doc.posted_at)
      && Array.isArray(doc.lines) && doc.lines.length <= 100, "OpenMES ERP document is outside the bound warehouse");
    documentIds.add(doc.id);
    if (Date.parse(doc.posted_at) < Date.parse(b.from) || Date.parse(doc.posted_at) >= Date.parse(b.until)) continue;
    for (const line of doc.lines.filter(line => line?.material_code === b.item)) {
      guard(line.unit_of_measure === b.unit && line.quantity != null
        && (line.lot_number === null || publicSourceText(line.lot_number)), "Invalid OpenMES ERP stock line");
      const quantity = positiveQuantity(line.quantity);
      movements.push({ at: doc.posted_at, type: doc.type, lot: line.lot_number, quantity,
        change: doc.direction === "in" ? quantity : -quantity });
    }
    guard(movements.length <= 200, "OpenMES ERP stock movement range exceeds 200 records");
  }
  return { ...result, warehouse: warehouse.name, movements, movement_warehouse_code: b.warehouseCode,
    net_change: movements.reduce((total, row) => whole(total + row.change), 0),
    movement_scope: "posted_erp_warehouse_documents" };
}

async function readCarbonStockAudit(b, read) {
  guard([b.companyId, b.locationId, b.warehouseId, b.itemId].every(key), "Invalid Carbon inventory scope");
  const scope = { companyId: b.companyId, locationId: b.locationId };
  const warehouse = await readCarbonRow(read, "/rest/v1/warehouse", { ...scope, id: b.warehouseId }, ["name"]);
  const units = await read("/rest/v1/storageUnit", {
    select: "id,name,companyId,locationId,warehouseId", companyId: `eq.${b.companyId}`,
    locationId: `eq.${b.locationId}`, warehouseId: `eq.${b.warehouseId}`, limit: "101",
  }, undefined, true);
  guard(publicSourceText(warehouse.name) && units.length <= 100 && new Set(units.map(row => row?.id)).size === units.length
    && units.every(row => key(row?.id) && publicSourceText(row.name) && row.companyId === b.companyId
      && row.locationId === b.locationId && row.warehouseId === b.warehouseId), "Carbon storage unit is outside the bound warehouse");
  const item = await readCarbonRow(read, "/rest/v1/item", { companyId: b.companyId, id: b.itemId },
    ["readableId", "unitOfMeasureCode"]);
  guard(item.readableId === b.item && item.unitOfMeasureCode === b.unit, "Carbon inventory item or unit does not match binding");
  // The upstream balance RPC is location-wide. Check it before projecting only this warehouse's bins.
  const snapshot = {};
  const verified = await readCarbon({ ...b, location: b.locationId, includeMovements: true }, read, snapshot, b.reference, true);
  const locations = new Map(units.map(row => [row.id, row.name]));
  const inWarehouse = verified.filter(row => locations.has(row.storageUnitId));
  const lots = new Map();
  for (const lotId of new Set(inWarehouse.map(row => row.trackedEntityId))) {
    if (lotId === null) continue;
    const lot = await readCarbonRow(read, "/rest/v1/trackedEntity",
      { id: lotId, itemId: b.itemId, companyId: b.companyId }, ["readableId", "status"]);
    guard(publicSourceText(lot.readableId) && publicSourceText(lot.status), "Invalid Carbon tracked lot evidence");
    lots.set(lotId, { number: lot.readableId, status: lot.status, booked: null });
  }
  const movements = inWarehouse.map(row => ({ at: row.createdAt, type: row.itemLedgerType,
    location: locations.get(row.storageUnitId), lot: lots.get(row.trackedEntityId)?.number ?? null,
    quantity: Math.abs(whole(row.quantity)), change: row.trackedEntityStatus === "Rejected" ? 0 : whole(row.quantity) }));
  return { warehouse: warehouse.name, locations: [...locations.values()], lots: [...lots.values()], movements,
    net_change: movements.reduce((total, row) => whole(total + row.change), 0),
    movement_scope: "posted_warehouse_storage_units", balance_verified: "location_window" };
}

export async function readAnalysisSnapshot(binding, credentials, request = fetch) {
  const { headers, read, projectKey } = sourceReader(binding, credentials, request);
  const snapshot = { source: binding.source, site: binding.site, material: {}, lots: {}, equipment: {} };
  // Provenance comes from the authorized source binding, never from URLs or credentials.
  for (const [key, field] of [["sourceInstance", "source_instance"], ["sourceVersion", "source_version"]]) {
    if (binding[key] === undefined) continue;
    guard(publicSourceText(binding[key]), "Invalid public source instance or version");
    snapshot[field] = binding[key];
  }
  const ref = binding.reference;
  if (binding.operation !== undefined) {
    await readNative(binding, headers, read, snapshot, ref, projectKey);
    snapshot.observed_at = new Date().toISOString();
    return snapshot;
  }
  // Explicit properties avoid treating a supplied reference as a path or container selector.
  if (binding.source === "odoo") {
    await readOdoo(binding, headers, read, snapshot, ref);
  } else if (binding.source === "openmes") {
    await readOpenMes(binding, read, snapshot, ref);
  } else if (binding.source === "carbon") {
    guard(typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Missing or invalid project key");
    headers.apikey = projectKey;
    await readCarbon(binding, read, snapshot, ref);
  } else {
    throw new ReadError("Unsupported analysis source");
  }
  snapshot.observed_at = new Date().toISOString();
  return snapshot;
}

export async function readAnalysisBundle(bindings, credentials, request = fetch) {
  guard(Array.isArray(bindings) && bindings.length >= 1 && bindings.length <= 32
    && bindings.every(binding => binding && typeof binding === "object"),
  "Expected between one and 32 scoped bindings");
  const first = bindings[0];
  // Different origins or organizations require distinct launcher credentials and snapshots.
  guard(bindings.every(binding => ["source", "site", "origin", "sourceInstance", "sourceVersion"]
    .every(key => first[key] === binding[key])
    && (first.source !== "odoo" || first.database === binding.database && first.companyId === binding.companyId)
    && (first.source !== "carbon" || first.companyId === binding.companyId)),
  "Source bindings must share one origin, organization and site with consistent source metadata");
  const merged = { source: first.source, site: first.site };
  for (const binding of bindings) {
    const { source, site, source_instance, source_version, observed_at, ...sections } =
      await readAnalysisSnapshot(binding, credentials, request);
    if (source_instance !== undefined) merged.source_instance = source_instance;
    if (source_version !== undefined) merged.source_version = source_version;
    merged.observed_at = observed_at;
    for (const [section, records] of Object.entries(sections)) {
      const target = merged[section] ??= {};
      for (const [ref, record] of Object.entries(records)) {
        guard(!Object.hasOwn(target, ref), "Duplicate business record reference in snapshot");
        // A valid business reference can be "__proto__"; do not invoke the object setter.
        Object.defineProperty(target, ref, { value: record, enumerable: true });
      }
    }
  }
  return merged;
}

function odooTime(value) {
  if (value === false || value === null) return null;
  const normalized = typeof value === "string" ? value.replace(" ", "T") + "Z" : "";
  guard(time(normalized), "Invalid Odoo UTC time");
  return normalized;
}

function nullableTime(value) {
  guard(value === null || time(value), "Invalid source timestamp");
  return value;
}

function calendarDate(value) {
  guard(typeof value === "string" && /^\d{4}-\d{2}-\d{2}$/.test(value)
    && time(`${value}T00:00:00Z`), "Invalid source calendar date");
  return value;
}

function carbonDeadline(day, utcOffset) {
  if (day === null) return null;
  calendarDate(day);
  const next = new Date(Date.parse(`${day}T00:00:00Z`) + 86400000).toISOString().slice(0, 10);
  const result = `${next}T00:00:00${utcOffset}`;
  guard(time(result), "Invalid Carbon business-day cutoff");
  return result;
}

async function readNative(b, headers, read, snapshot, ref, projectKey) {
  if (b.operation === "work_order_roster") {
    Object.assign(snapshot, await readWorkOrderRoster(b, headers, read, ref, projectKey));
    return;
  }
  const supported = {
    odoo: ["production_due", "stock_position", "equipment_efficiency", "maintenance_observation", "batch_impact", "material_requirements"],
    openmes: ["production_due", "equipment_maintenance", "quality_observation", "batch_impact", "work_order_delay", "material_requirements"],
    carbon: ["production_due", "quality_observation", "maintenance_observation", "material_requirements"],
  };
  guard(Object.hasOwn(supported, b.source) && supported[b.source].includes(b.operation), "Unsupported source operation");
  if (b.operation === "material_requirements") {
    snapshot.material = { [ref]: await readMaterialRequirement(b, headers, read, projectKey) };
    return;
  }
  if (b.source === "odoo") {
    guard(key(b.database), "Invalid Odoo database");
    headers["X-Odoo-Database"] = b.database;
    if (b.operation === "stock_position") {
      snapshot.stock_positions = { [ref]: await readOdooPosition(b, read) };
    } else if (b.operation === "batch_impact") {
      guard(id(b.lotId), "Invalid Odoo lot binding");
      const stock = await readOdooPosition(b, read, b.lotId);
      const quantity = positiveQuantity(stock.on_hand);
      // A quantity in one bound stock location establishes neither quality release nor genealogy.
      snapshot.lots = { [ref]: { material: stock.item, status: quantity > 0 ? "in_stock" : "empty",
        booked_quantity: quantity, unit: stock.unit, issuable_quantity: null, affected_work_orders: null } };
    } else if (b.operation === "equipment_efficiency") {
      snapshot.equipment = { [ref]: await readOdooRuntime(b, read) };
    } else if (b.operation === "maintenance_observation") {
      snapshot.maintenance_observations = { [ref]: await readOdooMaintenance(b, read) };
    } else {
      snapshot.production_due = { [ref]: await readOdooDue(b, read) };
    }
  } else if (b.source === "openmes") {
    if (b.operation === "equipment_maintenance") {
      snapshot.maintenance = { [ref]: await readOpenMesFailures(b, read) };
    } else if (b.operation === "quality_observation") {
      snapshot.quality_observations = { [ref]: await readOpenMesQuality(b, read) };
    } else if (b.operation === "batch_impact") {
      snapshot.lots = { [ref]: await readOpenMesBatch(b, read) };
    } else if (b.operation === "work_order_delay") {
      const { due, detail } = await readOpenMesDelay(b, read);
      snapshot.production_due = { [ref]: due };
      snapshot.work_order_delays = { [ref]: detail };
    } else {
      snapshot.production_due = { [ref]: await readOpenMesDue(b, read) };
    }
  } else {
    guard(typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Missing or invalid project key");
    headers.apikey = projectKey;
    if (b.operation === "production_due") {
      snapshot.production_due = { [ref]: await readCarbonDue(b, read) };
    } else if (b.operation === "maintenance_observation") {
      snapshot.maintenance_observations = { [ref]: await readCarbonMaintenance(b, read) };
    } else {
      snapshot.quality_observations = { [ref]: await readCarbonQuality(b, read) };
    }
  }
}

async function readMaterialRequirement(b, headers, read, projectKey) {
  guard(displayOrderNumber(b.workOrder) && key(b.item) && key(b.location)
    && publicSourceText(b.unit), "Invalid material requirement binding");
  const readers = { odoo: readOdooMaterialRequirement, openmes: readOpenMesMaterialRequirement,
    carbon: readCarbonMaterialRequirement };
  const required = positiveQuantity(await readers[b.source](b, read, headers, projectKey));
  guard(required !== null, "Source did not provide a planned quantity");
  // Native demand lines do not prove what is free to issue after holds and reservations.
  return { work_order: b.workOrder, material: b.item, location: b.location, unit: b.unit,
    required, available: null };
}

async function readOdooMaterialRequirement(b, read, headers) {
  guard(key(b.database) && [b.companyId, b.orderId, b.moveId, b.productId, b.locationId, b.uomId].every(id),
    "Invalid Odoo material requirement scope");
  headers["X-Odoo-Database"] = b.database;
  const context = { allowed_company_ids: [b.companyId] };
  const order = record(await read("/json/2/mrp.production/search_read", {}, {
    domain: [["id", "=", b.orderId], ["company_id", "=", b.companyId]],
    fields: ["id", "name", "company_id"], context, limit: 2,
  }));
  guard(order.id === b.orderId && order.name === b.workOrder && order.company_id?.[0] === b.companyId,
    "Odoo manufacturing order does not match binding");
  const scope = { id: b.moveId, company_id: b.companyId, raw_material_production_id: b.orderId,
    product_id: b.productId, location_id: b.locationId, product_uom: b.uomId };
  const move = record(await read("/json/2/stock.move/search_read", {}, {
    domain: Object.entries(scope).map(([name, value]) => [name, "=", value]),
    fields: [...Object.keys(scope), "state", "product_uom_qty"], context, limit: 2,
  }));
  guard(Object.entries(scope).every(([name, value]) => (name === "id" ? move.id : move[name]?.[0]) === value)
    && move.product_uom[1] === b.unit
    && ["draft", "waiting", "confirmed", "partially_available", "assigned", "done"].includes(move.state),
  "Odoo raw material move does not match binding");
  return move.product_uom_qty;
}

async function readOpenMesMaterialRequirement(b, read) {
  guard([b.orderId, b.lineId, b.batchId].every(id) && key(b.materialCode), "Invalid OpenMES material requirement scope");
  await readOpenMesOrder(b, read, true);
  const batch = (await read(`/api/v1/batches/${b.batchId}`))?.data;
  guard(batch?.id === b.batchId && batch.work_order_id === b.orderId, "OpenMES batch does not match binding");
  const preview = (await read(`/api/v1/batches/${b.batchId}/allocation-preview`))?.data;
  guard(Array.isArray(preview) && preview.length <= 100, "Incomplete OpenMES material preview");
  const material = record(preview.filter(row => row?.material_code === b.materialCode));
  guard(material.material_exists === true && material.unit_of_measure === b.unit,
    "OpenMES material does not match binding");
  return material.required_qty;
}

async function readCarbonMaterialRequirement(b, read, headers, projectKey) {
  guard([b.orderId, b.companyId, b.locationId, b.materialId, b.itemId].every(key)
    && typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon material requirement scope");
  headers.apikey = projectKey;
  const job = await readCarbonRow(read, "/rest/v1/job",
    { id: b.orderId, companyId: b.companyId, locationId: b.locationId }, ["jobId"]);
  guard(job.jobId === b.workOrder, "Carbon job number does not match binding");
  const line = await readCarbonRow(read, "/rest/v1/jobMaterial",
    { id: b.materialId, companyId: b.companyId, jobId: b.orderId, itemId: b.itemId },
    ["unitOfMeasureCode", "estimatedQuantity"]);
  guard(line.unitOfMeasureCode === b.unit, "Carbon material unit does not match binding");
  return line.estimatedQuantity;
}

// A scoped planning snapshot. Inventory positions and quality balances are independent evidence until
// the source proves they refer to the same stock and excludes this order's existing allocations correctly.
export async function readKitEvidence(b, credentials, request = fetch) {
  const { headers, read, projectKey } = sourceReader(b, credentials, request);
  const readers = { odoo: readOdooKit, openmes: readOpenMesKit, carbon: readCarbonKit };
  guard(Object.hasOwn(readers, b.source) && displayOrderNumber(b.workOrder)
    && Array.isArray(b.items) && b.items.length >= 1 && b.items.length <= 32
    && b.items.every(entry => entry && publicSourceText(entry.number) && (b.source === "carbon" ? key(entry.id) : id(entry.id))),
  "Invalid kit material binding");
  const items = new Map(b.items.map(item => [item.id, item.number]));
  guard(items.size === b.items.length && new Set(items.values()).size === items.size, "Duplicate kit material binding");
  const { lines, inventory } = await readers[b.source](b, items, headers, read, projectKey);
  const demand = new Map();
  for (const line of lines) {
    const material = items.get(line.itemId);
    guard(material && publicSourceText(line.unit) && line.required != null, "Kit material or unit does not match binding");
    const group = JSON.stringify([material, line.unit]);
    const previous = demand.get(group)?.required ?? 0;
    demand.set(group, { material, unit: line.unit, required: whole(previous + positiveQuantity(line.required)),
      available: null, shortage: null, stock: inventory.get(line.itemId)?.unit === line.unit
        ? inventory.get(line.itemId).stock : null });
  }
  return { source: b.source, site: b.site, work_order: b.workOrder, quantity_basis: "planned",
    readiness: "unknown", materials: [...demand.values()].sort((a, z) => a.material.localeCompare(z.material)
      || a.unit.localeCompare(z.unit)) };
}

async function readOdooKit(b, items, headers, read) {
  guard(key(b.database) && [b.companyId, b.locationId, b.orderId].every(id), "Invalid Odoo kit scope");
  headers["X-Odoo-Database"] = b.database;
  const context = { allowed_company_ids: [b.companyId] };
  const parent = record(await read("/json/2/mrp.production/search_read", {}, {
    domain: [["id", "=", b.orderId], ["company_id", "=", b.companyId], ["location_src_id", "=", b.locationId]],
    fields: ["id", "name", "company_id", "location_src_id", "move_raw_ids"], context, limit: 2,
  }));
  guard(parent.id === b.orderId && parent.name === b.workOrder && parent.company_id?.[0] === b.companyId
    && parent.location_src_id?.[0] === b.locationId && Array.isArray(parent.move_raw_ids)
    && parent.move_raw_ids.length <= 100 && parent.move_raw_ids.every(id), "Odoo kit order does not match binding");
  const expected = new Set(parent.move_raw_ids);
  guard(expected.size === parent.move_raw_ids.length, "Duplicate Odoo kit movement");
  const moves = expected.size ? await read("/json/2/stock.move/search_read", {}, {
    domain: [["id", "in", [...expected]], ["raw_material_production_id", "=", b.orderId],
      ["company_id", "=", b.companyId], ["location_id", "=", b.locationId]],
    fields: ["id", "raw_material_production_id", "company_id", "location_id", "product_id", "product_uom",
      "product_uom_qty", "state"], context, limit: 101,
  }) : [];
  guard(Array.isArray(moves) && moves.length === expected.size, "Incomplete Odoo kit movements");
  const lines = [];
  for (const row of moves) {
    guard(expected.delete(row?.id) && row.raw_material_production_id?.[0] === b.orderId
      && row.company_id?.[0] === b.companyId && row.location_id?.[0] === b.locationId
      && ["draft", "waiting", "confirmed", "partially_available", "assigned", "done", "cancel"].includes(row.state),
    "Odoo kit movement does not match binding");
    if (row.state !== "cancel") lines.push({ itemId: row.product_id?.[0], unit: row.product_uom?.[1],
      unitId: row.product_uom?.[0], required: row.product_uom_qty });
  }
  const inventory = new Map();
  for (const itemId of new Set(lines.map(line => line.itemId))) {
    guard(items.has(itemId), "Odoo kit contains an unapproved material");
    const product = record(await read("/json/2/product.product/search_read", {}, {
      domain: [["id", "=", itemId], ["company_id", "=", b.companyId]],
      fields: ["id", "company_id", "default_code", "uom_id"], context, limit: 2,
    }));
    guard(product.id === itemId && product.company_id?.[0] === b.companyId && product.default_code === items.get(itemId)
      && id(product.uom_id?.[0]), "Odoo kit product does not match binding");
    // Do not compare or combine move quantities and balances in different unit systems.
    guard(lines.filter(line => line.itemId === itemId)
      .every(line => line.unitId === product.uom_id[0] && line.unit === product.uom_id[1]), "Odoo kit units differ");
    const domain = [["product_id", "=", itemId], ["company_id", "=", b.companyId], ["location_id", "=", b.locationId]];
    const count = await read("/json/2/stock.quant/search_count", {}, { domain, context });
    const rows = await read("/json/2/stock.quant/search_read", {}, {
      domain, context, fields: ["id", "product_id", "company_id", "location_id", "product_uom_id", "quantity",
        "reserved_quantity"], limit: 101,
    });
    guard(Number.isSafeInteger(count) && Array.isArray(rows) && rows.length === count && count <= 100,
      "Incomplete Odoo kit stock positions");
    const seen = new Set();
    let booked = 0;
    let reserved = 0;
    for (const row of rows) {
      guard(id(row?.id) && !seen.has(row.id) && row.product_id?.[0] === itemId && row.company_id?.[0] === b.companyId
        && row.location_id?.[0] === b.locationId && row.product_uom_id?.[0] === product.uom_id[0]
        && row.reserved_quantity != null, "Odoo kit stock position does not match binding");
      seen.add(row.id);
      booked = whole(booked + whole(row.quantity));
      reserved = whole(reserved + positiveQuantity(row.reserved_quantity));
    }
    inventory.set(itemId, { unit: product.uom_id[1], stock: { booked, reserved,
      reservation_scope: "source_location", quality_frozen: null, released_lot_balance: null } });
  }
  return { lines, inventory };
}

async function readOpenMesKit(b, items, _headers, read) {
  guard([b.tenantId, b.batchId, b.warehouseId].every(id), "Invalid OpenMES kit scope");
  const order = await readOpenMesOrder(b, read, true);
  const planned = positiveQuantity(order.planned_qty);
  guard(order.tenant_id === b.tenantId && planned > 0 && Array.isArray(order.batches)
    && order.batches.length === 1 && order.batches[0]?.id === b.batchId, "OpenMES kit requires one full-order batch");
  const batch = (await read(`/api/v1/batches/${b.batchId}`))?.data;
  guard(batch?.id === b.batchId && batch.work_order_id === b.orderId && ["PENDING", "IN_PROGRESS", "DONE"].includes(batch.status)
    && positiveQuantity(batch.target_qty) === planned, "OpenMES kit batch does not cover the full order");
  const bom = order.process_snapshot?.bom;
  const preview = (await read(`/api/v1/batches/${b.batchId}/allocation-preview`))?.data;
  guard(Array.isArray(bom) && Array.isArray(preview) && preview.length === bom.length && preview.length <= 100,
    "Incomplete OpenMES kit preview");
  const byNumber = new Map([...items].map(([itemId, number]) => [number, itemId]));
  const lines = preview.map((row, index) => {
    const itemId = byNumber.get(row?.material_code);
    guard(itemId && row.material_exists === true && (bom[index]?.material_id === itemId
      || (bom[index]?.material_id == null && bom[index]?.material_code === row.material_code)),
    "OpenMES kit material does not match the order BOM");
    return { itemId, unit: row.unit_of_measure, required: row.required_qty };
  });
  const inventory = new Map();
  for (const itemId of new Set(lines.map(line => line.itemId))) {
    const item = (await read(`/api/v1/materials/${itemId}`))?.data;
    guard(item?.id === itemId && item.tenant_id === b.tenantId && item.code === items.get(itemId)
      && lines.filter(line => line.itemId === itemId).every(line => line.unit === item.unit_of_measure)
      && item.reserved_quantity != null, "OpenMES kit material balance does not match binding");
    const lotPage = await read("/api/v1/material-lots", { material_id: itemId, per_page: 100, page: 1 });
    guard(Array.isArray(lotPage?.data) && lotPage.meta?.total === lotPage.data.length
      && lotPage.meta?.last_page === 1 && lotPage.meta?.current_page === 1 && lotPage.data.length <= 100,
    "Incomplete OpenMES kit lot balances");
    const seen = new Set();
    let qualityFrozen = 0;
    let released = 0;
    let scoped = false;
    for (const lot of lotPage.data) {
      guard(id(lot?.id) && !seen.has(lot.id) && lot.material_id === itemId && lot.tenant_id === b.tenantId,
        "OpenMES kit lot does not match binding");
      seen.add(lot.id);
      if (lot.warehouse_id !== b.warehouseId) continue;
      scoped = true;
      guard(lot.unit_of_measure === item.unit_of_measure && lot.quantity_available != null
        && ["received", "quarantine", "released", "consumed", "expired", "rejected"].includes(lot.status),
      "OpenMES kit lot unit or quality state does not match binding");
      const quantity = positiveQuantity(lot.quantity_available);
      if (lot.status === "quarantine") qualityFrozen = whole(qualityFrozen + quantity);
      if (lot.status === "released") released = whole(released + quantity);
    }
    inventory.set(itemId, { unit: item.unit_of_measure, stock: { booked: whole(item.stock_quantity),
      reserved: positiveQuantity(item.reserved_quantity), reservation_scope: "tenant", lot_scope: "bound_warehouse",
      quality_frozen: scoped ? qualityFrozen : null, released_lot_balance: scoped ? released : null } });
  }
  return { lines, inventory };
}

async function readCarbonKit(b, items, headers, read, projectKey) {
  guard([b.companyId, b.locationId, b.orderId].every(key)
    && typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon kit scope");
  headers.apikey = projectKey;
  const job = await readCarbonRow(read, "/rest/v1/job",
    { id: b.orderId, companyId: b.companyId, locationId: b.locationId }, ["jobId"]);
  guard(job.jobId === b.workOrder, "Carbon job number does not match kit binding");
  const rows = await read("/rest/v1/jobMaterial", {
    select: "id,companyId,jobId,itemId,unitOfMeasureCode,estimatedQuantity",
    companyId: `eq.${b.companyId}`, jobId: `eq.${b.orderId}`, limit: "101",
  }, undefined, true);
  guard(rows.length <= 100, "Incomplete Carbon kit materials");
  const seen = new Set();
  for (const row of rows) {
    guard(key(row?.id) && !seen.has(row.id) && row.jobId === b.orderId && row.companyId === b.companyId
      && items.has(row.itemId), "Carbon kit material does not match binding");
    seen.add(row.id);
  }
  for (const itemId of new Set(rows.map(row => row.itemId))) {
    const item = await readCarbonRow(read, "/rest/v1/item", { id: itemId, companyId: b.companyId }, ["readableId"]);
    guard(item.readableId === items.get(itemId), "Carbon kit item number does not match binding");
  }
  return { lines: rows.map(row => ({ itemId: row.itemId, unit: row.unitOfMeasureCode, required: row.estimatedQuantity })),
    inventory: new Map() };
}

function nativeDue(workOrder, basis, status, done, cancelled, deadline, finish) {
  guard((key(workOrder) || displayOrderNumber(workOrder)) && typeof status === "string" && status, "Invalid production order response");
  guard(status !== done || (finish !== null && Date.parse(finish) <= Date.now()),
    "Completed order has no valid completion time");
  return { work_order: workOrder, basis, deadline, completed_at: status === done ? finish : null,
    cancelled: cancelled.includes(status) };
}

async function readOdooDue(b, read) {
  guard([b.orderId, b.companyId].every(id) && key(b.workOrder), "Invalid Odoo production binding");
  const row = record(await read("/json/2/mrp.production/search_read", {}, {
    domain: [["id", "=", b.orderId], ["company_id", "=", b.companyId]],
    fields: ["id", "company_id", "state", "date_deadline", "date_finished"],
    context: { allowed_company_ids: [b.companyId] }, limit: 2,
  }));
  guard(row.id === b.orderId && row.company_id?.[0] === b.companyId,
  "Odoo production response does not match binding");
  return odooDue(b.workOrder, row);
}

function odooDue(order, row) {
  guard(["draft", "confirmed", "progress", "to_close", "done", "cancel"].includes(row.state),
    "Invalid Odoo manufacturing order status");
  return nativeDue(order, "manufacturing_deadline", row.state, "done", ["cancel"],
    odooTime(row.date_deadline), row.state === "done" ? odooTime(row.date_finished) : null);
}

async function readOdooPosition(b, read, lotId) {
  guard(key(b.item) && key(b.location)
    && [b.quantId, b.companyId, b.productId, b.locationId, b.uomId].every(id), "Invalid Odoo stock binding");
  const scope = { id: b.quantId, company_id: b.companyId, product_id: b.productId,
    location_id: b.locationId, product_uom_id: b.uomId };
  if (lotId !== undefined) scope.lot_id = lotId;
  const row = record(await read("/json/2/stock.quant/search_read", {}, {
    domain: Object.entries(scope).map(([name, value]) => [name, "=", value]),
    fields: [...Object.keys(scope), "quantity", "reserved_quantity"],
    context: { allowed_company_ids: [b.companyId] }, limit: 2,
  }));
  guard(Object.entries(scope).every(([name, value]) => (name === "id" ? row.id : row[name]?.[0]) === value)
    && typeof row.product_uom_id[1] === "string" && row.product_uom_id[1].trim()
    && row.reserved_quantity != null, "Odoo stock response does not match binding");
  return { item: b.item, location: b.location, unit: row.product_uom_id[1],
    on_hand: whole(row.quantity), reserved: positiveQuantity(row.reserved_quantity) };
}

async function readOdooRuntime(b, read) {
  const utc = value => time(value) && /^\d{4}-\d{2}-\d{2}T\d\d:\d\d:\d\dZ$/.test(value);
  guard([b.workcenterId, b.companyId].every(id) && key(b.equipment) && utc(b.from) && utc(b.until)
    && Date.parse(b.from) < Date.parse(b.until) && Date.parse(b.until) <= Date.now(),
    "Invalid Odoo work-center window binding");
  const format = value => value.slice(0, 19).replace("T", " ");
  const categories = ["productive", "performance"];
  const rows = await read("/json/2/mrp.workcenter.productivity/search_read", {}, {
    domain: [["workcenter_id", "=", b.workcenterId], ["company_id", "=", b.companyId],
      ["loss_type", "in", categories], ["date_start", "<", format(b.until)],
      "|", ["date_end", "=", false], ["date_end", ">", format(b.from)]],
    fields: ["id", "workcenter_id", "company_id", "loss_type", "date_start", "date_end"],
    context: { allowed_company_ids: [b.companyId] }, limit: 501,
  });
  guard(Array.isArray(rows) && rows.length <= 500, "Incomplete Odoo productivity history");
  const seen = new Set();
  const from = Date.parse(b.from);
  const until = Date.parse(b.until);
  let hasOpenTimer = false;
  const intervals = rows.flatMap(row => {
    guard(id(row?.id) && !seen.has(row.id) && row.workcenter_id?.[0] === b.workcenterId
      && row.company_id?.[0] === b.companyId && categories.includes(row.loss_type),
    "Odoo productivity response does not match binding");
    seen.add(row.id);
    const start = odooTime(row.date_start);
    const end = odooTime(row.date_end);
    guard(start && (end === null || Date.parse(start) <= Date.parse(end) && Date.parse(end) <= Date.now())
      && Date.parse(start) < until && (end === null || Date.parse(end) > from), "Invalid Odoo productivity interval");
    hasOpenTimer ||= end === null;
    return end === null ? [] : [[Math.max(Date.parse(start), from), Math.min(Date.parse(end), until)]];
  }).sort((a, b) => a[0] - b[0]);
  let endpoint = from;
  let seconds = 0;
  for (const [start, end] of intervals) {
    seconds += Math.max(0, end - Math.max(start, endpoint)) / 1000;
    endpoint = Math.max(endpoint, end);
  }
  // Use observed production timers only. OEE needs a separately reconciled plan and output cohort.
  return { resource: b.equipment, scope: "work_center", from: b.from, until: b.until,
    planned_seconds: null, running_seconds: intervals.length && !hasOpenTimer ? seconds : null, ideal_seconds_per_piece: null,
    total_pieces: null, good_pieces: null };
}

async function readOdooMaintenance(b, read) {
  guard([b.requestId, b.companyId, b.equipmentId].every(id) && key(b.equipment), "Invalid Odoo maintenance binding");
  const scope = { id: b.requestId, company_id: b.companyId, equipment_id: b.equipmentId };
  const row = record(await read("/json/2/maintenance.request/search_read", {}, {
    domain: Object.entries(scope).map(([name, value]) => [name, "=", value]),
    fields: [...Object.keys(scope), "maintenance_type", "schedule_date", "close_date", "archive"],
    context: { allowed_company_ids: [b.companyId], active_test: false }, limit: 2,
  }));
  guard(Object.entries(scope).every(([name, value]) => (name === "id" ? row.id : row[name]?.[0]) === value)
    && ["preventive", "corrective"].includes(row.maintenance_type) && typeof row.archive === "boolean",
    "Odoo maintenance response does not match binding");
  return { kind: "request", equipment: b.equipment, maintenance_type: row.maintenance_type,
    scheduled_at: odooTime(row.schedule_date), closed_on: row.close_date === false ? null : calendarDate(row.close_date),
    archived: row.archive };
}

async function readOpenMesOrder(b, read, verifyDisplayedNumber) {
  guard([b.orderId, b.lineId].every(id) && (verifyDisplayedNumber ? displayOrderNumber(b.workOrder) : key(b.workOrder)),
    "Invalid OpenMES production binding");
  const row = (await read(`/api/v1/work-orders/${b.orderId}`))?.data;
  guard(row?.id === b.orderId && row.line_id === b.lineId
    && ["PENDING", "ACCEPTED", "IN_PROGRESS", "BLOCKED", "PAUSED", "CHANGE_HOLD",
      "DONE", "REJECTED", "CANCELLED"].includes(row.status), "OpenMES production response does not match binding");
  guard(!verifyDisplayedNumber || row.order_no === b.workOrder, "OpenMES displayed order number does not match binding");
  return row;
}

// This is a trusted launcher projection. Keep the employee MCP contract unchanged until sign-off.
export async function readOperationEvidence(b, credentials, request = fetch) {
  const { headers, read, projectKey } = sourceReader(b, credentials, request);
  guard(displayOrderNumber(b.workOrder) && (b.operationReference === undefined
    || /^OP-[a-f0-9]{48}$/.test(b.operationReference)), "Invalid work-order operation binding");
  const readers = { odoo: readOdooOperations, openmes: readOpenMesOperations, carbon: readCarbonOperations };
  guard(Object.hasOwn(readers, b.source), "Unsupported operation source");
  const rows = await readers[b.source](b, headers, read, projectKey);
  const operations = rows.map(({ id, sequence, name, status, station }) => {
    const scope = [b.source, b.origin, b.site, b.reference, b.database, b.companyId,
      b.locationId, b.lineId, b.orderId, b.batchId, b.routeId, id];
    const digest = createHash("sha256").update(JSON.stringify(scope)).digest("hex").slice(0, 48);
    guard(Number.isFinite(sequence) && publicSourceText(name)
      && (station === null || publicSourceText(station)), "Invalid operation sequence or display fields");
    return { reference: `OP-${digest}`, sequence, name, status, workstation: station };
  }).sort((a, z) => a.sequence - z.sequence || a.reference.localeCompare(z.reference));
  const context = { source: b.source, site: b.site, work_order: b.workOrder };
  if (b.operationReference === undefined) return { ...context, operations };
  const operation = operations.find(row => row.reference === b.operationReference);
  guard(operation, "Operation is not visible for this work order");
  return { ...context, operation };
}

const operationLimit = 100;

// Catalog approval is by both source ID and business number. An ID reused with a different code needs a new binding.
export async function readItemEvidence(b, credentials, request = fetch) {
  const { headers, read, projectKey } = sourceReader(b, credentials, request);
  const readers = { odoo: readOdooItems, openmes: readOpenMesItems, carbon: readCarbonItems };
  guard(Object.hasOwn(readers, b.source) && Array.isArray(b.items) && b.items.length >= 1 && b.items.length <= 32
    && b.items.every(entry => entry && publicSourceText(entry.number)
      && (b.source === "carbon" ? key(entry.id) : id(entry.id))
      && (b.source !== "openmes" || ["product_type", "material"].includes(entry.kind)))
    && (b.itemNumber === undefined || publicSourceText(b.itemNumber)), "Invalid item catalog binding");
  const approved = new Map(b.items.map(entry => [entry.number, entry]));
  const identities = new Set(b.items.map(entry => JSON.stringify([b.source === "openmes" ? entry.kind : null, entry.id])));
  guard(approved.size === b.items.length && identities.size === b.items.length, "Duplicate item catalog binding");
  const selected = b.itemNumber === undefined ? b.items : [approved.get(b.itemNumber)];
  guard(selected.every(Boolean), "Item is not visible in this catalog");
  const rows = await readers[b.source](b, selected, headers, read, projectKey);
  const context = { source: b.source, site: b.site };
  for (const row of rows) {
    guard(publicSourceText(row.name) && publicSourceText(row.source_type)
      && (row.unit === null || publicSourceText(row.unit)) && typeof row.active === "boolean",
    "Invalid item master data fields");
  }
  return b.itemNumber === undefined
    ? { ...context, items: rows.sort((a, z) => a.number.localeCompare(z.number)) }
    : { ...context, item: rows[0] };
}

async function readOdooItems(b, selected, headers, read) {
  guard(id(b.companyId) && key(b.database), "Invalid Odoo catalog company");
  headers["X-Odoo-Database"] = b.database;
  const rows = await read("/json/2/product.product/search_read", {}, {
    domain: [["company_id", "=", b.companyId], ["id", "in", selected.map(entry => entry.id)]],
    fields: ["id", "company_id", "default_code", "name", "uom_id", "type", "active"],
    context: { allowed_company_ids: [b.companyId], active_test: false }, limit: selected.length + 1,
  });
  const expected = new Map(selected.map(entry => [entry.id, entry.number]));
  guard(Array.isArray(rows) && rows.length === expected.size, "Incomplete Odoo item catalog");
  return rows.map(row => {
    const number = expected.get(row?.id);
    guard(number !== undefined && expected.delete(row.id) && row.default_code === number
      && row.company_id?.[0] === b.companyId && id(row.uom_id?.[0]) && publicSourceText(row.uom_id[1]),
    "Odoo item is outside the approved catalog");
    return { number, name: row.name, unit: row.uom_id[1], source_type: row.type, active: row.active };
  });
}

async function readOpenMesItems(b, selected, _headers, read) {
  guard(id(b.tenantId), "Invalid OpenMES catalog tenant");
  const rows = [];
  for (const entry of selected) {
    const collection = entry.kind === "product_type" ? "product-types" : "materials";
    const row = (await read(`/api/v1/${collection}/${entry.id}`))?.data;
    guard(row?.id === entry.id && row.tenant_id === b.tenantId && row.code === entry.number,
      "OpenMES item is outside the approved catalog");
    rows.push({ number: entry.number, name: row.name, unit: row.unit_of_measure,
      source_type: entry.kind, active: row.is_active });
  }
  return rows;
}

async function readCarbonItems(b, selected, headers, read, projectKey) {
  guard(key(b.companyId) && typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon catalog company");
  headers.apikey = projectKey;
  const rows = await read("/rest/v1/item", {
    select: "id,companyId,readableId,name,unitOfMeasureCode,type,active",
    companyId: `eq.${b.companyId}`, id: `in.(${selected.map(entry => `"${entry.id}"`).join(",")})`,
    limit: String(selected.length + 1),
  }, undefined, true);
  const expected = new Map(selected.map(entry => [entry.id, entry.number]));
  guard(rows.length === expected.size, "Incomplete Carbon item catalog");
  return rows.map(row => {
    const number = expected.get(row?.id);
    guard(number !== undefined && expected.delete(row.id) && row.readableId === number
      && row.companyId === b.companyId, "Carbon item is outside the approved catalog");
    return { number, name: row.name, unit: row.unitOfMeasureCode, source_type: row.type, active: row.active };
  });
}

async function readOdooOperations(b, headers, read) {
  guard([b.companyId, b.locationId, b.orderId].every(id) && key(b.database), "Invalid Odoo operation scope");
  headers["X-Odoo-Database"] = b.database;
  const context = { allowed_company_ids: [b.companyId] };
  const parent = record(await read("/json/2/mrp.production/search_read", {}, {
    domain: [["id", "=", b.orderId], ["company_id", "=", b.companyId], ["location_src_id", "=", b.locationId]],
    fields: ["id", "company_id", "location_src_id", "name", "workorder_ids"], context, limit: 2,
  }));
  guard(parent.id === b.orderId && parent.company_id?.[0] === b.companyId
    && parent.location_src_id?.[0] === b.locationId && parent.name === b.workOrder
    && Array.isArray(parent.workorder_ids) && parent.workorder_ids.length <= operationLimit
    && parent.workorder_ids.every(id), "Odoo operation parent does not match binding");
  const expected = new Set(parent.workorder_ids);
  guard(expected.size === parent.workorder_ids.length, "Duplicate Odoo work-order operation");
  if (!expected.size) return [];
  const rows = await read("/json/2/mrp.workorder/search_read", {}, {
    domain: [["production_id", "=", b.orderId], ["company_id", "=", b.companyId], ["id", "in", [...expected]]],
    fields: ["id", "production_id", "company_id", "sequence", "name", "state", "workcenter_id"],
    context, limit: operationLimit + 1,
  });
  guard(Array.isArray(rows) && rows.length === expected.size, "Incomplete Odoo operation roster");
  return rows.map(row => {
    guard(expected.delete(row?.id) && row.production_id?.[0] === b.orderId && row.company_id?.[0] === b.companyId
      && Number.isSafeInteger(row.sequence) && ["blocked", "ready", "progress", "done", "cancel"].includes(row.state)
      && id(row.workcenter_id?.[0]), "Odoo operation does not match binding");
    return { id: row.id, sequence: row.sequence, name: row.name, status: row.state, station: row.workcenter_id[1] };
  });
}

async function readOpenMesOperations(b, _headers, read) {
  guard(id(b.batchId), "Invalid OpenMES operation batch");
  await readOpenMesOrder(b, read, true);
  const batch = (await read(`/api/v1/batches/${b.batchId}`))?.data;
  guard(batch?.id === b.batchId && batch.work_order_id === b.orderId
    && Array.isArray(batch.steps) && batch.steps.length <= operationLimit, "OpenMES operation batch does not match binding");
  const seen = new Set();
  for (const row of batch.steps) {
    guard(id(row?.id) && !seen.has(row.id) && row.batch_id === b.batchId && id(row.step_number)
      && ["PENDING", "READY", "IN_PROGRESS", "DONE", "SKIPPED"].includes(row.status)
      && (row.workstation_id === null || id(row.workstation_id)), "OpenMES operation does not match binding");
    seen.add(row.id);
  }
  const stations = new Map();
  for (const stationId of new Set(batch.steps.map(row => row.workstation_id))) {
    if (stationId === null) continue;
    const station = (await read(`/api/v1/workstations/${stationId}`))?.data;
    guard(station?.id === stationId && station.line_id === b.lineId, "OpenMES workstation is outside the bound line");
    stations.set(stationId, station.name);
  }
  return batch.steps.map(row => ({ id: row.id, sequence: row.step_number, name: row.name, status: row.status,
    station: row.workstation_id === null ? null : stations.get(row.workstation_id) }));
}

async function readCarbonOperations(b, headers, read, projectKey) {
  guard([b.companyId, b.locationId, b.orderId, b.routeId].every(key)
    && typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon operation scope");
  headers.apikey = projectKey;
  const job = await readCarbonRow(read, "/rest/v1/job",
    { id: b.orderId, companyId: b.companyId, locationId: b.locationId }, ["jobId"]);
  guard(job.jobId === b.workOrder, "Carbon job number does not match operation binding");
  await readCarbonRow(read, "/rest/v1/jobMakeMethod",
    { id: b.routeId, jobId: b.orderId, companyId: b.companyId }, []);
  const rows = await read("/rest/v1/jobOperation", {
    select: "id,jobId,companyId,jobMakeMethodId,order,processId,workCenterId,status",
    jobId: `eq.${b.orderId}`, companyId: `eq.${b.companyId}`, jobMakeMethodId: `eq.${b.routeId}`,
    limit: String(operationLimit + 1),
  }, undefined, true);
  guard(rows.length <= operationLimit, "Incomplete Carbon operation roster");
  const seen = new Set();
  for (const row of rows) {
    guard(key(row?.id) && !seen.has(row.id) && row.jobId === b.orderId && row.companyId === b.companyId
      && row.jobMakeMethodId === b.routeId && key(row.processId)
      && ["Canceled", "Done", "In Progress", "Paused", "Ready", "Todo", "Waiting"].includes(row.status)
      && (row.workCenterId === null || key(row.workCenterId)), "Carbon operation does not match binding");
    seen.add(row.id);
  }
  const names = new Map();
  const stations = new Map();
  for (const processId of new Set(rows.map(row => row.processId))) {
    const process = await readCarbonRow(read, "/rest/v1/process", { id: processId, companyId: b.companyId }, ["name"]);
    names.set(processId, process.name);
  }
  for (const stationId of new Set(rows.map(row => row.workCenterId))) {
    if (stationId === null) continue;
    const station = await readCarbonRow(read, "/rest/v1/workCenter",
      { id: stationId, companyId: b.companyId, locationId: b.locationId }, ["name"]);
    stations.set(stationId, station.name);
  }
  return rows.map(row => ({ id: row.id, sequence: row.order, name: names.get(row.processId), status: row.status,
    station: row.workCenterId === null ? null : stations.get(row.workCenterId) }));
}

async function readOpenMesDue(b, read, verifyDisplayedNumber = false) {
  const row = await readOpenMesOrder(b, read, verifyDisplayedNumber);
  return nativeDue(b.workOrder, "work_order_due_timestamp", row.status, "DONE", ["CANCELLED", "REJECTED"],
    nullableTime(row.due_date), row.status === "DONE" ? nullableTime(row.completed_at) : null);
}

async function readWorkOrderRoster(b, headers, read, reference, projectKey) {
  guard(["odoo", "openmes", "carbon"].includes(b.source) && displayOrderNumber(b.line)
    && Array.isArray(b.orderIds) && b.orderIds.length >= 1 && b.orderIds.length <= 20
    && b.orderIds.every(b.source === "carbon" ? key : id) && new Set(b.orderIds).size === b.orderIds.length,
  "Invalid work-order roster scope");
  const approved = new Set(b.orderIds);
  const rows = b.source === "openmes" ? await readOpenMesRoster(b, read)
    : await readScopedRoster(b, headers, read, projectKey);
  const production_due = {};
  const work_order_delays = {};
  for (const row of rows.filter(row => approved.has(row.id))) {
    const { due, detail } = b.source === "openmes"
      // Recheck identity after paging and before reading stop history.
      ? await readOpenMesDelay({ ...b, orderId: row.id, workOrder: row.order_no }, read)
      : { due: b.source === "odoo" ? odooDue(row.name, row) : carbonDue(row.jobId, row, b.fixedBusinessOffset),
        detail: { line: b.line, stops: null } };
    const scope = b.source === "openmes" ? b.lineId : [b.source, b.database, b.companyId, b.locationId];
    const scopedKey = JSON.stringify([b.origin, b.site, scope, reference, row.id]);
    const orderRef = `WO-${createHash("sha256").update(scopedKey).digest("hex").slice(0, 48)}`;
    production_due[orderRef] = due;
    work_order_delays[orderRef] = detail;
  }
  return { production_due, work_order_delays };
}

async function readOpenMesRoster(b, read) {
  guard(id(b.lineId), "Invalid OpenMES roster line");
  const pageSize = 20;
  const rows = [];
  const seen = new Set();
  let total;
  let pages = 1;
  for (let page = 1; page <= pages; page++) {
    const response = await read("/api/v1/work-orders", {
      line_id: String(b.lineId), page: String(page), per_page: String(pageSize), fields: "summary", "include[]": "line",
    });
    const meta = response?.meta;
    if (page === 1) {
      total = meta?.total;
      guard(Number.isSafeInteger(total) && total >= 0 && total <= 200, "Incomplete OpenMES work-order roster");
      pages = Math.max(1, Math.ceil(total / pageSize));
    }
    guard(Array.isArray(response?.data) && meta?.current_page === page && meta?.per_page === pageSize
      && meta?.total === total && meta?.last_page === pages
      && response.data.length === Math.min(pageSize, total - (page - 1) * pageSize),
    "Incomplete OpenMES work-order roster");
    for (const row of response.data) {
      guard(id(row?.id) && !seen.has(row.id) && row.line_id === b.lineId && displayOrderNumber(row.order_no),
        "OpenMES roster order does not match authorized line");
      seen.add(row.id);
      rows.push(row);
    }
  }
  return rows;
}

async function readScopedRoster(b, headers, read, projectKey) {
  const odoo = b.source === "odoo";
  let rows;
  if (odoo) {
    guard([b.companyId, b.locationId].every(id) && key(b.database), "Invalid Odoo roster scope");
    headers["X-Odoo-Database"] = b.database;
    rows = await read("/json/2/mrp.production/search_read", {}, {
      domain: [["company_id", "=", b.companyId], ["location_src_id", "=", b.locationId], ["id", "in", b.orderIds]],
      fields: ["id", "company_id", "location_src_id", "name", "state", "date_deadline", "date_finished"],
      context: { allowed_company_ids: [b.companyId] }, limit: 21,
    });
  } else {
    guard([b.companyId, b.locationId].every(key) && validCarbonOffset(b.fixedBusinessOffset)
      && typeof projectKey === "string" && /^[!-~]+$/.test(projectKey), "Invalid Carbon roster scope");
    headers.apikey = projectKey;
    rows = await read("/rest/v1/job", {
      select: "id,companyId,locationId,jobId,status,dueDate,deadlineType,completedDate",
      companyId: `eq.${b.companyId}`, locationId: `eq.${b.locationId}`,
      id: `in.(${b.orderIds.map(orderId => `"${orderId}"`).join(",")})`, limit: "21",
    }, undefined, true);
  }
  const approved = new Set(b.orderIds);
  const seen = new Set();
  guard(Array.isArray(rows) && rows.length <= approved.size, "Incomplete source work-order roster");
  for (const row of rows) {
    guard(approved.has(row?.id) && !seen.has(row.id) && (odoo
      ? row.company_id?.[0] === b.companyId && row.location_src_id?.[0] === b.locationId && displayOrderNumber(row.name)
      : row.companyId === b.companyId && row.locationId === b.locationId && displayOrderNumber(row.jobId)),
    "Work-order roster does not match authorized scope");
    seen.add(row.id);
  }
  return rows;
}

async function readOpenMesDelay(b, read) {
  guard(key(b.line), "Invalid OpenMES line reference");
  // Verify the authorized parent record before requesting its stop history.
  const due = await readOpenMesDue(b, read, true);
  const page = await read(`/api/v1/work-orders/${b.orderId}/stops`);
  guard(Array.isArray(page?.data) && page.data.length <= 200
    && (page.meta === undefined || page.meta?.total === page.data.length), "Incomplete OpenMES work-order stops");
  const categories = new Set(["OPERATIONAL", "MATERIAL_SHORTAGE", "MACHINE_FAILURE", "QUALITY_HOLD",
    "ENGINEERING_CHANGE", "OTHER"]);
  const seen = new Set();
  const through = due.completed_at === null ? Date.now() : Date.parse(due.completed_at);
  const stops = page.data.map(row => {
    guard(id(row?.id) && !seen.has(row.id) && row.work_order_id === b.orderId && categories.has(row.type),
      "OpenMES stop response does not match binding");
    seen.add(row.id);
    const start = row.stopped_at;
    const end = nullableTime(row.resumed_at);
    guard(time(start) && Date.parse(start) <= through
      && (end === null ? due.completed_at === null : Date.parse(start) <= Date.parse(end)
        && Date.parse(end) <= through), "Invalid OpenMES stop chronology");
    // Staff names, notes and free-text reasons can contain personal or unverified data.
    return { evidence_ref: `STOP-${row.id}`, category: row.type.toLowerCase(), stopped_at: start, resumed_at: end };
  });
  return { due, detail: { line: b.line, stops } };
}

async function readOpenMesFailures(b, read) {
  guard([b.lineId, b.workstationId].every(id) && key(b.equipment) && time(b.from) && time(b.until)
    && Date.parse(b.from) < Date.parse(b.until) && Date.parse(b.until) <= Date.now()
    && Array.isArray(b.failureCodes) && b.failureCodes.length > 0 && b.failureCodes.every(key),
  "Invalid OpenMES maintenance binding");
  // No starting-date filter: a qualifying stop can start before this window.
  const page = await read("/api/v1/downtimes", { line_id: b.lineId, workstation_id: b.workstationId,
    page: "1", per_page: "100", lean: "1" });
  guard(Array.isArray(page?.data) && page.data.length <= 100 && page.meta?.total === page.data.length,
    "Incomplete OpenMES workstation downtime");
  const seen = new Set();
  const failures = [];
  for (const row of page.data) {
    guard(id(row?.id) && !seen.has(row.id) && row.line_id === b.lineId
      && row.workstation_id === b.workstationId && key(row.reason?.code)
      && time(row.started_at) && Date.parse(row.started_at) <= Date.now()
      && (row.ended_at === null || (time(row.ended_at)
        && Date.parse(row.ended_at) >= Date.parse(row.started_at)
        && Date.parse(row.ended_at) <= Date.now())), "OpenMES downtime response does not match binding");
    seen.add(row.id);
    if (b.failureCodes.includes(row.reason.code) && Date.parse(row.started_at) < Date.parse(b.until)
      && (row.ended_at === null || Date.parse(row.ended_at) > Date.parse(b.from))) {
      failures.push({ failure_ref: `STOP-${row.id}`, reason: row.reason.code,
        stopped_at: row.started_at, restored_at: row.ended_at });
    }
  }
  return { equipment: b.equipment, from: b.from, until: b.until, operating_seconds: null, failures };
}

async function readOpenMesQuality(b, read) {
  guard([b.batchId, b.checkId].every(id) && key(b.batch), "Invalid OpenMES quality binding");
  const rows = (await read(`/api/v1/batches/${b.batchId}/quality-checks`))?.data;
  guard(Array.isArray(rows) && rows.every(row => row?.batch_id === b.batchId), "OpenMES quality response does not match batch");
  const row = record(rows.filter(row => row.id === b.checkId));
  guard(time(row.checked_at) && Date.parse(row.checked_at) <= Date.now()
    && typeof row.all_passed === "boolean", "Invalid OpenMES quality observation");
  return { kind: "batch_check", batch: b.batch, checked_at: row.checked_at,
    passed: row.all_passed, production_quantity: positiveQuantity(row.production_quantity) };
}

async function readOpenMesBatch(b, read) {
  guard([b.lotId, b.materialId, b.warehouseId].every(id) && key(b.item) && key(b.unit),
    "Invalid OpenMES batch binding");
  const row = (await read(`/api/v1/material-lots/${b.lotId}`))?.data;
  guard(row?.id === b.lotId && row.material_id === b.materialId && row.warehouse_id === b.warehouseId
    && row.unit_of_measure === b.unit && row.quantity_available != null
    && ["received", "quarantine", "released", "consumed", "expired", "rejected"].includes(row.status),
    "OpenMES batch response does not match binding");
  const balance = positiveQuantity(row.quantity_available);
  const affected = b.genealogyLineId === undefined ? null : await readOpenMesLotOrders(b, row.status, read);
  // Source release makes the lot eligible; there is no independently verified order allocation balance.
  return { material: b.item, status: row.status, unit: b.unit, booked_quantity: balance,
    issuable_quantity: row.status === "released" ? null : 0, affected_work_orders: affected };
}

async function readOpenMesLotOrders(b, lotStatus, read) {
  guard(id(b.genealogyLineId), "Invalid OpenMES genealogy line binding");
  const result = (await read(`/api/v1/material-lots/${b.lotId}/genealogy/forward`))?.data;
  guard(result?.lot?.id === b.lotId && result.lot.material_id === b.materialId && result.lot.status === lotStatus
    && Array.isArray(result.consumptions) && result.consumptions.length <= 32,
  "Incomplete or mismatched OpenMES batch genealogy");
  const claims = new Map();
  for (const edge of result.consumptions) {
    const batch = edge?.batch_step?.batch;
    const order = batch?.work_order;
    guard(edge?.material_lot_id === b.lotId && id(order?.id) && order.id === batch.work_order_id
      && displayOrderNumber(order.order_no)
      && (!claims.has(order.id) || claims.get(order.id) === order.order_no),
    "Invalid OpenMES batch genealogy edge");
    claims.set(order.id, order.order_no);
  }
  const orders = [];
  for (const [orderId, workOrder] of claims) {
    // The lot endpoint does not bind the linked work order to this employee's line.
    const order = await readOpenMesOrder({ orderId, lineId: b.genealogyLineId, workOrder }, read, true);
    guard(b.tenantId === undefined || order.tenant_id === b.tenantId, "OpenMES lot order is outside the bound tenant");
    orders.push(workOrder);
  }
  return orders.sort();
}

async function readCarbonRow(read, path, scope, fields) {
  const row = record(await read(path, {
    select: [...Object.keys(scope), ...fields].join(","),
    ...Object.fromEntries(Object.entries(scope).map(([name, value]) => [name, `eq.${value}`])), limit: "2",
  }));
  guard(Object.entries(scope).every(([name, value]) => row[name] === value), "Carbon response does not match binding");
  return row;
}

async function readCarbonDue(b, read) {
  guard([b.orderId, b.companyId, b.locationId, b.workOrder].every(key)
    && validCarbonOffset(b.fixedBusinessOffset), "Invalid Carbon production binding");
  const row = await readCarbonRow(read, "/rest/v1/job",
    { id: b.orderId, companyId: b.companyId, locationId: b.locationId },
    ["status", "dueDate", "deadlineType", "completedDate"]);
  return carbonDue(b.workOrder, row, b.fixedBusinessOffset);
}

function validCarbonOffset(value) {
  return typeof value === "string" && /^[+-](?:0\d|1[0-4]):[0-5]\d$/.test(value);
}

function carbonDue(order, row, fixedBusinessOffset) {
  guard(["Draft", "Ready", "In Progress", "Paused", "Completed", "Cancelled"].includes(row.status)
    && ["No Deadline", "ASAP", "Soft Deadline", "Hard Deadline"].includes(row.deadlineType),
  "Invalid Carbon job status or deadline type");
  return nativeDue(order, "job_due_calendar_day", row.status, "Completed", ["Cancelled"],
    row.deadlineType === "Hard Deadline" ? carbonDeadline(row.dueDate, fixedBusinessOffset) : null,
    row.status === "Completed" ? nullableTime(row.completedDate) : null);
}

async function readCarbonQuality(b, read) {
  guard([b.caseId, b.companyId, b.locationId, b.itemId, b.item].every(key), "Invalid Carbon quality binding");
  const row = await readCarbonRow(read, "/rest/v1/nonConformance",
    { id: b.caseId, companyId: b.companyId, locationId: b.locationId, itemId: b.itemId },
    ["openDate", "closeDate", "status", "quantity"]);
  guard(typeof row.status === "string" && /^[A-Za-z ]{1,45}$/.test(row.status)
    && row.quantity != null, "Invalid Carbon nonconformance");
  return { kind: "nonconformance", item: b.item, opened_on: calendarDate(row.openDate),
    closed_on: row.closeDate === null ? null : calendarDate(row.closeDate), status: row.status,
    affected_quantity: positiveQuantity(row.quantity) };
}

async function readCarbonMaintenance(b, read) {
  guard([b.dispatchId, b.companyId, b.workCenterId, b.workCenter].every(key), "Invalid Carbon maintenance binding");
  const row = await readCarbonRow(read, "/rest/v1/maintenanceDispatch",
    { id: b.dispatchId, companyId: b.companyId, workCenterId: b.workCenterId },
    ["source", "status", "plannedStartTime", "actualStartTime", "actualEndTime", "completedAt"]);
  guard([row.source, row.status].every(value => typeof value === "string" && /^[A-Za-z ]{1,45}$/.test(value)),
    "Invalid Carbon maintenance classification");
  return { kind: "dispatch", work_center: b.workCenter, source: row.source, status: row.status,
    planned_start_at: nullableTime(row.plannedStartTime), started_at: nullableTime(row.actualStartTime),
    ended_at: nullableTime(row.actualEndTime), completed_at: nullableTime(row.completedAt) };
}

async function readOdoo(b, headers, read, snapshot, ref) {
  guard(key(b.database) && key(b.item) && key(b.location)
    && [b.quantId, b.companyId, b.productId, b.locationId, b.uomId].every(id), "Invalid Odoo count binding");
  headers["X-Odoo-Database"] = b.database;
  const scope = { id: b.quantId, company_id: b.companyId, product_id: b.productId,
    location_id: b.locationId, product_uom_id: b.uomId };
  const row = record(await read("/json/2/stock.quant/search_read", {}, {
    domain: Object.entries(scope).map(([name, value]) => [name, "=", value]),
    fields: [...Object.keys(scope), "quantity", "inventory_quantity", "inventory_quantity_set",
      "inventory_diff_quantity", "is_outdated"],
    context: { allowed_company_ids: [b.companyId] }, limit: 2,
  }));
  guard(Object.entries(scope).every(([name, value]) => (name === "id" ? row.id : row[name]?.[0]) === value)
    && typeof row.inventory_quantity_set === "boolean" && typeof row.is_outdated === "boolean"
    && typeof row.product_uom_id[1] === "string" && row.product_uom_id[1].trim(), "Odoo count response does not match binding");
  const book = whole(row.quantity);
  const counted = row.inventory_quantity_set ? positiveQuantity(row.inventory_quantity) : null;
  // Odoo retains a native count difference even though it exposes no actual count time.
  // Only use the pairing while the source still reports the pending count as current.
  let recordedBook = null;
  if (counted !== null && !row.is_outdated) {
    guard(BigInt(counted) - BigInt(whole(row.inventory_diff_quantity)) === BigInt(book), "Odoo count basis is inconsistent");
    recordedBook = book;
  }
  snapshot.cycle_counts = { [ref]: { item: b.item, location: b.location, unit: row.product_uom_id[1],
    book_as_of: new Date().toISOString(), counted_at: null, book_on_hand: book,
    counted_on_hand: counted, movement_to_count: null, recorded_book_at_count: recordedBook } };
}

async function readOpenMes(b, read, snapshot, ref) {
  const day = typeof b.from === "string" ? b.from.slice(0, 10) : "";
  const midnight = Date.parse(`${day}T00:00:00Z`);
  const exactMidnight = value => /^T00:00:00(?:\.0{1,9})?(?:Z|[+-]\d\d:\d\d)$/.test(value.slice(10));
  guard(id(b.lineId) && id(b.recordId) && key(b.line) && time(b.from) && time(b.until)
    && exactMidnight(b.from) && exactMidnight(b.until) && offset(b.from) === offset(b.until)
    && Date.parse(b.until) - Date.parse(b.from) === 86400000
    && b.until.slice(0, 10) === new Date(midnight + 86400000).toISOString().slice(0, 10)
    && Date.parse(b.from) < Date.parse(b.until) && Date.parse(b.until) <= Date.now(), "Invalid OpenMES production day binding");
  const page = await read("/api/v1/oee", {
    line_id: b.lineId, date_from: day, date_to: day, page: "1", per_page: "2", lean: "1",
  });
  const row = record(page?.data);
  guard(page.meta?.total === 1 && row.id === b.recordId && row.line_id === b.lineId
    && row.workstation_id === null && row.shift_id === null
    && row.record_date?.slice(0, 10) === day, "OpenMES production record does not match binding");
  snapshot.equipment = { [ref]: { resource: b.line, scope: "line", from: b.from, until: b.until,
    planned_seconds: positiveQuantity(row.planned_minutes, 60), running_seconds: positiveQuantity(row.operating_minutes, 60),
    ideal_seconds_per_piece: positiveQuantity(row.ideal_cycle_minutes, 60),
    total_pieces: positiveQuantity(row.total_produced), good_pieces: positiveQuantity(row.good_produced) } };
}

async function readCarbon(b, read, snapshot, ref, includeRows = false) {
  guard([b.companyId, b.itemId, b.locationId, b.location].every(key)
    && [b.item, b.unit].every(includeRows ? publicSourceText : key)
    && (b.includeMovements === undefined || typeof b.includeMovements === "boolean")
    && id(b.openEntry) && id(b.closeEntry) && b.closeEntry > b.openEntry && b.closeEntry <= 2147483647,
  "Invalid Carbon ledger binding");
  const scope = { companyId: b.companyId, locationId: b.locationId, itemId: b.itemId };
  const data = await read("/rest/v1/itemLedger", { select: "entryNumber,companyId,locationId,itemId,createdAt",
    ...Object.fromEntries(Object.entries(scope).map(([name, value]) => [name, `eq.${value}`])),
    entryNumber: `in.(${b.openEntry},${b.closeEntry})`, order: "entryNumber.asc", limit: "3" });
  guard(Array.isArray(data) && data.length === 2, "Carbon ledger anchors are not visible");
  const [opening, closing] = data;
  guard(opening?.entryNumber === b.openEntry && closing?.entryNumber === b.closeEntry
    && data.every(row => Object.entries(scope).every(([name, value]) => row[name] === value) && time(row.createdAt))
    && Date.parse(opening.createdAt) < Date.parse(closing.createdAt) && Date.parse(closing.createdAt) <= Date.now(),
  "Carbon ledger anchors do not match binding");
  const balance = async entry => whole(await read("/rest/v1/rpc/get_item_ledger_balance", {
    company_id: b.companyId, location_id: b.locationId, item_id: b.itemId, entry_number: entry,
  }));
  const openingOnHand = await balance(b.openEntry);
  const closingOnHand = await balance(b.closeEntry);
  const verified = b.includeMovements
    ? await readCarbonMovements(b, read, scope, opening, closing, openingOnHand, closingOnHand, includeRows)
    : null;
  snapshot.inventory = { [ref]: { item: b.item, location: b.location, unit: b.unit,
    from: opening.createdAt, until: closing.createdAt,
    opening_on_hand: openingOnHand, closing_on_hand: closingOnHand,
    closing_issuable: null, movements: verified?.totals ?? null, layers: null } };
  return verified?.rows;
}

async function readCarbonMovements(b, read, scope, opening, closing, openingOnHand, closingOnHand, includeRows) {
  const item = await readCarbonRow(read, "/rest/v1/item", { id: b.itemId, companyId: b.companyId }, ["unitOfMeasureCode"]);
  guard(item.unitOfMeasureCode === b.unit, "Carbon inventory unit does not match binding");
  const rows = await read("/rest/v1/itemLedger", {
    select: "entryNumber,companyId,locationId,itemId,createdAt,itemLedgerType:entryType,documentType,quantity,trackedEntityStatus"
      + (includeRows ? ",storageUnitId,trackedEntityId" : ""),
    ...Object.fromEntries(Object.entries(scope).map(([name, value]) => [name, `eq.${value}`])),
    and: `(entryNumber.gt.${b.openEntry},entryNumber.lte.${b.closeEntry})`, order: "entryNumber.asc", limit: "201",
  }, undefined, true);
  guard(rows.length <= 200 && rows.at(-1)?.entryNumber === b.closeEntry
    && rows.at(-1)?.createdAt === closing.createdAt, "Incomplete Carbon ledger interval");
  const totals = { receipts: 0n, production_issues: 0n, transfers_in: 0n, transfers_out: 0n, other_net: 0n };
  let previousEntry = b.openEntry;
  for (const row of rows) {
    guard(Object.entries(scope).every(([name, value]) => row?.[name] === value)
      && id(row.entryNumber) && row.entryNumber > previousEntry && row.entryNumber <= b.closeEntry
      && time(row.createdAt) && Date.parse(row.createdAt) >= Date.parse(opening.createdAt)
      && Date.parse(row.createdAt) <= Date.parse(closing.createdAt)
      && publicSourceText(row.itemLedgerType)
      && (row.documentType === null || publicSourceText(row.documentType))
      && (row.trackedEntityStatus === null || publicSourceText(row.trackedEntityStatus))
      && (!includeRows || [row.storageUnitId, row.trackedEntityId].every(value => value === null || key(value))),
    "Carbon ledger movement does not match binding");
    previousEntry = row.entryNumber;
    // Match Carbon's balance function: rejected tracked stock contributes zero to on-hand.
    const posted = BigInt(whole(row.quantity));
    const quantity = row.trackedEntityStatus === "Rejected" ? 0n : posted;
    if (row.itemLedgerType === "Purchase" && row.documentType === "Purchase Receipt" && quantity > 0n) {
      totals.receipts += quantity;
    } else if (["Consumption", "Assembly Consumption"].includes(row.itemLedgerType) && quantity < 0n) {
      totals.production_issues -= quantity;
    } else if (row.itemLedgerType === "Transfer") {
      if (quantity > 0n) totals.transfers_in += quantity;
      else totals.transfers_out -= quantity;
    } else {
      totals.other_net += quantity;
    }
  }
  const change = totals.receipts - totals.production_issues + totals.transfers_in - totals.transfers_out + totals.other_net;
  guard(BigInt(openingOnHand) + change === BigInt(closingOnHand), "Carbon ledger movements do not reconcile with balances");
  return { totals: Object.fromEntries(Object.entries(totals).map(([name, quantity]) => [name, whole(quantity.toString())])),
    rows: includeRows ? rows : undefined };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const operations = process.argv[2] === "--operations";
    const items = process.argv[2] === "--items";
    const kit = process.argv[2] === "--kit";
    const audit = process.argv[2] === "--stock-audit";
    const qualityTrace = process.argv[2] === "--quality-trace";
    guard(process.argv.length === (operations || items || kit || audit || qualityTrace ? 4 : 3),
      "Usage: node analysis-live-snapshot.mjs [--operations|--items|--kit|--stock-audit|--quality-trace] BINDING.json");
    const binding = JSON.parse(await readFile(process.argv.at(-1), "utf8"));
    const credentials = {
      token: process.env.MOM_ANALYSIS_SOURCE_TOKEN, projectKey: process.env.MOM_ANALYSIS_CARBON_PROJECT_KEY,
      erpToken: process.env.MOM_ANALYSIS_OPENMES_ERP_TOKEN,
    };
    const snapshot = operations ? await readOperationEvidence(binding, credentials)
      : items ? await readItemEvidence(binding, credentials)
      : kit ? await readKitEvidence(binding, credentials)
      : audit ? await readStockAudit(binding, credentials)
      : qualityTrace ? await readQualityTrace(binding, credentials) : Array.isArray(binding)
      ? await readAnalysisBundle(binding, credentials)
      : await readAnalysisSnapshot(binding, credentials);
    console.log(JSON.stringify(snapshot));
  } catch (error) {
    console.error(error instanceof ReadError ? error.message : "Analysis source read failed");
    process.exitCode = 1;
  }
}
