import assert from "node:assert/strict";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [sourceDir] = process.argv.slice(2);
assert(sourceDir, "Pass Carbon's pinned packages/database/src directory");
const { chooseSourceBin, planStripedUntrackedDraw } = await import(
  pathToFileURL(resolve(sourceDir, "picked-consumption.ts")).href
);

const warehouse = "fixture-warehouse-bin";
function plan(bins) {
  const quantity = 1;
  const preferredStorageUnitId = chooseSourceBin({ bins, preferredStorageUnitId: warehouse, quantity });
  return planStripedUntrackedDraw({ bins, stripes: [null], preferredStorageUnitId, quantity });
}

// The native planner proposes a draw even when there is no physical stock.
const emptyDraw = plan([]);
const stockedDraw = plan([{ storageUnitId: warehouse, nettable: true, quantity: 2 }]);
const expected = [{ storageUnitId: warehouse, projectId: null, quantity: 1 }];
assert.deepEqual(emptyDraw, expected);
assert.deepEqual(stockedDraw, expected);
console.log(JSON.stringify({ scope: "native-planner", emptyDraw, stockedDraw }));
