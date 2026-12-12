// Replays captured Odoo ORM rows and source-shaped Carbon fixtures. No service writes.
import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { readAnalysisSnapshot } from "./analysis-live-snapshot.mjs";

const [odooLog, output] = process.argv.slice(2);
const capture = (await readFile(odooLog, "utf8")).split("\n").find(line => line.startsWith("MOM_NATIVE_FIXTURE="));
assert.ok(capture, "Odoo rollback fixture did not emit records");
const data = JSON.parse(capture.slice("MOM_NATIVE_FIXTURE=".length));
const [quant] = data.quant;
const [order] = data.production;
const [timer] = data.timers;
const credential = { token: "fixture", projectKey: "fixture-project" };
const common = { origin: "http://127.0.0.1:18767", database: "sw06_fixture", site: "WA" };
const response = value => new Response(JSON.stringify(value));

async function build(source, rows) {
  const snapshots = await Promise.all(rows.map(([operation, binding, records]) =>
    readAnalysisSnapshot({ ...common, source, operation, ...binding }, credential, () => response(records))));
  const merged = Object.assign({}, ...snapshots);
  for (const field of ["equipment", "lots", "material"]) {
    merged[field] = Object.assign({}, ...snapshots.map(snapshot => snapshot[field]));
  }
  await writeFile(join(output, `${source}-snapshot.json`), JSON.stringify(merged) + "\n");
}

await build("odoo", [
  ["stock_position", { reference: "STOCK", quantId: quant.id, companyId: quant.company_id[0],
    productId: quant.product_id[0], locationId: quant.location_id[0], uomId: quant.product_uom_id[0],
    item: "ITEM-A", location: "RAW" }, data.quant],
  ["production_due", { reference: "WO", companyId: order.company_id[0], orderId: order.id,
    workOrder: "WO-A" }, data.production],
  ["equipment_efficiency", { reference: "CELL", companyId: timer.company_id[0], workcenterId: timer.workcenter_id[0],
    equipment: "CENTER-A", from: "2026-05-15T00:00:00Z", until: "2026-05-16T00:00:00Z" }, data.timers],
]);

const companyId = "TEST-COMPANY";
const locationId = "TEST-SITE";
await build("carbon", [
  ["production_due", { reference: "WO", orderId: "J1", companyId, locationId, workOrder: "WO-A",
    fixedBusinessOffset: "+08:00" },
  [{ id: "J1", companyId, locationId, status: "Completed", deadlineType: "Hard Deadline",
    dueDate: "2026-05-15", completedDate: "2026-05-15T16:00:00Z" }]],
  ["quality_observation", { reference: "NCR", caseId: "QC1", companyId, locationId, itemId: "ITEM", item: "ITEM-A" },
    [{ id: "QC1", companyId, locationId, itemId: "ITEM", status: "Registered", openDate: "2026-05-15",
      closeDate: null, quantity: "5.0000" }]],
  ["maintenance_observation", { reference: "TASK", dispatchId: "T1", companyId, workCenterId: "W1", workCenter: "CENTER-A" },
    [{ id: "T1", companyId, workCenterId: "W1", source: "Reactive", status: "Completed", plannedStartTime: null,
      actualStartTime: "2026-05-15T03:00:00Z", actualEndTime: "2026-05-15T03:30:00Z", completedAt: "2026-05-15T04:00:00Z" }]],
]);
