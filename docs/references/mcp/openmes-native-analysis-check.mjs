import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { readAnalysisBundle, readAnalysisSnapshot } from "./analysis-live-snapshot.mjs";

const [sessionFile, output, origin = "http://127.0.0.1:18767"] = process.argv.slice(2);
const { token, ...scope } = JSON.parse(await readFile(sessionFile, "utf8"));
const common = { ...scope, origin, source: "openmes", site: "OPENMES-FIXTURE" };
const cases = [
  { operation: "production_due", reference: "WO-A", workOrder: "WO-A" },
  { operation: "quality_observation", reference: "CHECK-A", batch: "BATCH-A" },
  { operation: "equipment_maintenance", reference: "FAULT-A", equipment: "MILL-A",
    from: "2026-05-15T00:00:00Z", until: "2026-05-16T00:00:00Z", failureCodes: ["SPINDLE-TEST"] },
  { operation: "batch_impact", reference: "LOT-A", item: "ITEM-A", unit: "pcs" },
];
const snapshot = await readAnalysisBundle(cases.map(entry => ({ ...common, ...entry })), { token });
assert.equal(Date.parse(snapshot.production_due["WO-A"].completed_at), Date.parse("2026-05-15T12:30:00Z"));
assert.equal(snapshot.quality_observations["CHECK-A"].passed, false);
assert.equal(snapshot.maintenance["FAULT-A"].failures.length, 1);
assert.equal(snapshot.lots["LOT-A"].issuable_quantity, 0);
await assert.rejects(readAnalysisSnapshot({ ...common, ...cases[0], lineId: scope.lineId + 1 }, { token }));
assert.ok(!JSON.stringify(snapshot).includes(token));
await writeFile(output, JSON.stringify(snapshot) + "\n");
