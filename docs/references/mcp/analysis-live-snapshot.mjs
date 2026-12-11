// Trusted launcher helper. One explicit source binding per run; stdout is the
// same scoped snapshot accepted by the offline analysis MCP example.
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";

class ReadError extends Error {}
const guard = (ok, message) => { if (!ok) throw new ReadError(message); };
const id = value => Number.isSafeInteger(value) && value > 0;
const key = value => typeof value === "string" && /^[A-Za-z0-9_.-]{1,128}$/.test(value);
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

export async function readAnalysisSnapshot(binding, credentials, request = fetch) {
  guard(binding && key(binding.site) && key(binding.reference), "Invalid site or record reference");
  const origin = originUrl(binding.origin);
  const { token, projectKey } = credentials;
  guard(typeof token === "string" && /^[!-~]+$/.test(token), "Missing or invalid source credential");
  const headers = { Accept: "application/json", Authorization: `Bearer ${token}` };
  async function read(path, query, body) {
    const url = new URL(path, origin);
    url.search = new URLSearchParams(query);
    const response = await request(url, {
      method: body === undefined ? "GET" : "POST",
      headers: body === undefined ? headers : { ...headers, "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "error", signal: AbortSignal.timeout(10_000),
    });
    guard(response.status === 200, `Source returned HTTP ${response.status}`);
    return await response.json();
  }

  const snapshot = { source: binding.source, site: binding.site, material: {}, lots: {}, equipment: {} };
  const ref = binding.reference;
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

async function readCarbon(b, read, snapshot, ref) {
  guard([b.companyId, b.itemId, b.locationId, b.item, b.location, b.unit].every(key)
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
  snapshot.inventory = { [ref]: { item: b.item, location: b.location, unit: b.unit,
    from: opening.createdAt, until: closing.createdAt,
    opening_on_hand: await balance(b.openEntry), closing_on_hand: await balance(b.closeEntry),
    closing_issuable: null, movements: null, layers: null } };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    guard(process.argv.length === 3, "Usage: node analysis-live-snapshot.mjs BINDING.json");
    const binding = JSON.parse(await readFile(process.argv[2], "utf8"));
    const snapshot = await readAnalysisSnapshot(binding, {
      token: process.env.MOM_ANALYSIS_SOURCE_TOKEN, projectKey: process.env.MOM_ANALYSIS_CARBON_PROJECT_KEY,
    });
    console.log(JSON.stringify(snapshot));
  } catch (error) {
    console.error(error instanceof ReadError ? error.message : "Analysis source read failed");
    process.exitCode = 1;
  }
}
