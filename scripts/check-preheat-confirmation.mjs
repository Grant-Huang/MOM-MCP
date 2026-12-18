import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

const root = await mkdtemp(join(tmpdir(),"mom-preheat-confirm-"));
const marker = join(root,"approved");
const calls = join(root,"writes");
const worker = join(root,"worker.py");
await writeFile(worker,`
import json, os, pathlib, sys
identity = pathlib.Path(os.environ["TEST_APPROVED_TARGET"]).read_text()
if sys.argv[1] == "--check-target":
    if identity == "reject":
        sys.exit(2)
    print(identity * 64)
    sys.exit(0)
target = sys.argv[sys.argv.index("--target")+1] if "--target" in sys.argv else "mock"
plan = {"id":pathlib.Path(sys.argv[1]).name, "target":target,"minutes":int(sys.argv[3]),"seed":int(sys.argv[4])}
with pathlib.Path(os.environ["TEST_WRITES"]).open("a") as output:
    output.write(json.dumps(plan)+"\\n")
if plan["seed"] == 1:
    sys.exit(1)
pathlib.Path(sys.argv[1],"evidence.json").write_text("{}")
`);
await writeFile(marker,"a");
const child = spawn(resolve("target/debug/mom-mcp"),["web","--port","0","--db",join(root,"workbench.sqlite"),
  "--preheat-dir",join(root,"jobs"),"--preheat-worker",worker], {
  stdio:["ignore","pipe","inherit"], env:{...process.env,
    MOM_ODOO_PREHEAT_CONTAINER:"mom-sw06-isolated-odoo-1",MOM_ODOO_PREHEAT_DATABASE:"sw06_isolated",
    TEST_APPROVED_TARGET:marker,TEST_WRITES:calls},
});
const exit = once(child,"exit");
const lines = createInterface({input:child.stdout});
let browser;
try {
  const [line] = await Promise.race([once(lines,"line"),exit.then(()=>assert.fail("Workbench failed to start"))]);
  const base = line.match(/http:\/\/127\.0\.0\.1:\d+/)[0];
  const post = (path,body) => fetch(base + "/api/preheat/" + path,{
    method:"POST",headers:{"content-type":"application/json","x-mom-workbench":"1"},body:JSON.stringify(body),
  });
  browser = await chromium.launch({executablePath:process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage();
  await page.goto(base + "/#des");
  const mock = page.getByRole("radio",{name:/内置模拟 MES/});
  const odoo = page.getByRole("radio",{name:/Odoo/});
  await odoo.waitFor();
  for (const viewport of [{width:390,height:844},{width:768,height:1024},{width:1366,height:768}]) {
    await page.setViewportSize(viewport);
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),viewport.width);
    // The page reads target, parameters, confirmation, submit: the section
    // headings and the submit button keep that vertical order (#430).
    const order = await page.evaluate(()=>["target-heading","params-heading","confirm-heading","submit-run"]
      .map(id => document.getElementById(id)?.getBoundingClientRect().top ?? Number.NaN));
    assert.ok(order.every((top, index) => index === 0 || top > order[index - 1]), order.join(","));
    const target = await mock.boundingBox();
    const button = await page.locator("#submit-run").boundingBox();
    assert.ok(target.y < button.y);
    assert.ok(await mock.isChecked());
  }
  assert.ok(await page.getByRole("radio",{name:/OpenMES/}).isDisabled());
  await odoo.check();
  await page.getByRole("spinbutton",{name:"天",exact:true}).fill("0");
  await page.getByRole("spinbutton",{name:"分钟",exact:true}).fill("2");
  const verify = page.getByRole("button",{name:"核对写入计划"});
  const submit = page.getByRole("button",{name:"开始预热 · Odoo"});
  await verify.click();
  await page.getByText(/已核验写入 Odoo.*核验隔离库 aaaaaaaaaaaa.*2 分钟/).waitFor();
  await page.getByRole("spinbutton",{name:"分钟",exact:true}).fill("3");
  assert.ok(await submit.isDisabled());
  await verify.click();
  await page.getByText(/已核验写入 Odoo.*3 分钟/).waitFor();
  await writeFile(marker,"b");
  await submit.click();
  await page.getByText("写入目标已改变，请重新选择并核对。").waitFor();
  assert.equal(await odoo.isChecked(),false);
  assert.equal(await mock.isChecked(),false);
  await assert.rejects(access(calls));
  await writeFile(marker,"reject");
  await odoo.check();
  await verify.click();
  await page.getByText(/无法核实当前隔离目标/).waitFor();
  await assert.rejects(access(calls));

  const withoutPreview = await post("jobs",{plan:{id:"c".repeat(32),target:"mock",minutes:1,seed:43},confirmation:0});
  assert.equal(withoutPreview.status,409);
  await assert.rejects(access(calls));
  const unsafe = await post("preview",{id:"a".repeat(32),target:"production",minutes:1,seed:43});
  assert.equal(unsafe.status,422);
  await assert.rejects(access(calls));
  await writeFile(marker,"b");
  await odoo.check();
  await page.getByRole("spinbutton",{name:"随机种子"}).fill("1");
  await verify.click();
  await page.getByText(/已核验写入 Odoo/).waitFor();
  await submit.click();
  await page.locator("#job-progress").getByText(/任务失败，快照不可用/).waitFor();
  await page.getByRole("spinbutton",{name:"随机种子"}).fill("43");
  await verify.click();
  await page.getByText(/已核验写入 Odoo/).waitFor();
  const confirmed = page.waitForRequest(req => req.method()==="POST" && req.url().endsWith("/jobs"));
  await submit.click();
  const payload = (await confirmed).postDataJSON();
  assert.deepEqual([payload.plan.target,payload.plan.minutes],["odoo",3]);
  let phase;
  for (let i=0;i<100;i++) {
    const response = await fetch(base + "/api/preheat/jobs/" + payload.plan.id);
    if (response.ok) phase = (await response.json()).phase;
    if (phase === "accepted") break;
    await delay(30);
  }
  assert.equal(phase,"accepted");
  const duplicate = await post("jobs",payload);
  assert.equal(duplicate.status,200);
  const written = (await readFile(calls,"utf8")).trim().split("\n").map(JSON.parse);
  assert.equal(written.length,2);
  assert.deepEqual(written[1],payload.plan);
  assert.equal((await post("jobs",{...payload,plan:{...payload.plan,target:"mock"}})).status,409);
  console.log("PASS: preheat confirmation, responsive target order, stale and unverified rejection, retry and idempotency");
} finally {
  await browser?.close();
  lines.close();
  child.kill();
  await exit;
  await rm(root,{recursive:true,force:true});
}
