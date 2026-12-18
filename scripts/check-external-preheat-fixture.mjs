// Test the deployment runner without needing the external applications or their credentials.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const execute = promisify(execFile);
const check = fileURLToPath(new URL("./check-external-preheat.mjs", import.meta.url));
const scratch = await mkdtemp(join(tmpdir(),"mom-external-check-"));
const worker = join(scratch,"worker.py");
await writeFile(worker,`
import json, os, pathlib, sys, time

if sys.argv[1] == "--check-target":
    if os.environ.get("MOM_FIXTURE_REJECT") == "1":
        sys.exit(1)
    print("a"*64)
    sys.exit(0)

job = pathlib.Path(sys.argv[1])
target = sys.argv[sys.argv.index("--target") + 1]
assert sys.argv[3] == "1440"
assert sys.argv[sys.argv.index("--approved-target") + 1] == "a"*64

def publish(name, value):
    temporary = job / (name + ".tmp")
    temporary.write_text(json.dumps(value))
    temporary.replace(job / name)

publish("progress.json", dict(phase="advancing", minute=180, written_minute=180, audited_minute=180))
time.sleep(1)
publish("progress.json", dict(phase="reconciling", minute=1440, written_minute=1440, audited_minute=1440))
context = dict(environment="isolated", source={"odoo":"Odoo","openmes":"OpenMES"}[target],
               site="W-A", historical=True, clock=dict(kind="virtual_minute", minute=1440))
publish(target+"-evidence.json", {"context":context, target:dict(orders=1, finished=10, raw=0, posted_moves=1,
                                                                lots=1, completed_batches=1, stops=31, repairs=31)})
# Exercise the HTTP fallback for older accepted snapshot files.
publish("evidence.json", dict(snapshot="fixture", source={"odoo":"Odoo","openmes":"OpenMES"}[target],
                             site="W-A", until="2030-01-02", totals=dict(stopMinutes=60),
                             metrics=dict(stopMinutes=dict(kind="derived")),
                             details=dict(equipment=[dict(ref="fixture-stop", asset="fixture-machine", minute=1, end=61)]),
                             **{"from":"2030-01-01"}))
`);
const env = {...process.env, MOM_EXTERNAL_PREHEAT_TEST_WORKER:worker,
  MOM_ODOO_PREHEAT_CONTAINER:"mom-sw06-fixture-odoo-1", MOM_ODOO_PREHEAT_DATABASE:"sw06_fixture",
  MOM_OPENMES_PREHEAT_BACKEND:scratch, DB_DATABASE:join(scratch,"fixture.sqlite")};
const runner = (source,path,extra={}) => execute(process.execPath, [check, source, path],
  {cwd:scratch,env:{...env,...extra},timeout:60_000});
try {
  for (const source of ["odoo","openmes"]) {
    const {stdout} = await runner(source,join(scratch,source));
    assert.equal(JSON.parse(stdout).mode,"fixture");
  }
  const rejected = join(scratch,"rejected");
  await assert.rejects(runner("openmes",rejected,{MOM_FIXTURE_REJECT:"1"}), error => {
    assert.match(error.stderr,/failed while verifying the configured isolation target/);
    assert.match(error.stderr,/HTTP 422 ISOLATION_UNVERIFIED/);
    return true;
  });
  const [workbench] = await readdir(rejected);
  assert.deepEqual((await readdir(join(rejected,workbench,"jobs"))).sort(),[".workbench.lock","experiments"]);
  console.log("PASS: Odoo and OpenMES browser checks with fixtures, distinct context labels and explicit preflight rejection");
} catch (error) {
  if (error.stderr) process.stderr.write(error.stderr);
  throw error;
} finally {
  await rm(scratch,{recursive:true,force:true});
}
