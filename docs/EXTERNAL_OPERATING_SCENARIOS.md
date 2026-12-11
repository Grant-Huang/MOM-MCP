# OpenMES 批次隔离与 Carbon 备料放行

两条链路使用独立的合成业务数据。MOM-MCP 用离散事件模拟生成业务对照与预期差值。源系统用原生接口执行测试动作，再按同一工单、批次或库存记录读回。结果分别记录模拟证据和实际来源证据。首批不新增生产端 MCP 工具，不把源状态映射成统一状态。

## 业务设计

| 场景 | MOM-MCP 对照 | 来源侧对账 |
| --- | --- | --- |
| OpenMES 精准隔离 | 选择两个不同原料批次衍生的在制批次。冻结一批后，验证只有它的下游移交被拒，另一批能继续报工。实物库存保留。放行后复查原批次能继续。 | 两批同物料，各有 10 件，分属两个下游工单。冻结目标批次，读回其状态和账面余额，检查有效可领列表、领用拒绝和谱系。先对照批次成功领用 2 件，再放行目标批次并领用 2 件。两条谱系各指向原工单。 |
| Carbon 缺料与补料 | 两个初始库存均为零的 W-A 运行，订单到达与观察窗口一致。补料侧仅增加一次已提交到料。核对工单缺料、发料、合格入库和库存。 | 分开记录「无取料库位」「无库存」「已放行」「已拣料」。Carbon 的非追踪物料调拨计划在空库位也可能安排扣料。业务要求有货才能放行时，应在受信流程中实施库存检查。 |

各源记录保留源工单状态和业务编号。OpenMES `ACCEPTED` 与 Carbon `Ready` 不能凭名称映射成同一个操作。每条验证固定站点、运行、物料单位和观察窗口。生产布局、DES 虚拟分钟、快照和来源数据库序号分别保存，关联时保留来源和证据版本。

## 执行计划

1. **生成两条可重复的模拟基线。** OpenMES 方向复用 P9D-24 冻结及恢复，记录受影响和未受影响批次的对照结果。Carbon 方向增加 P25-28，在有补料与无补料的运行上验证同一订单及产量。输出保留可核对字段，不发布内部运行信息。
2. **在隔离源实例复核。** OpenMES 固定上游提交 `faccc52`，已用原生测试内核复核质量处置、领用和读回。Carbon 固定社区提交 `05bd067`，保留已有放行和拣料证据，增加空库存前置断言。本轮只运行 Carbon 原生调拨计划函数，扩展后的完整来源测试待隔离实例复跑。技术故障、访问拒绝和业务短缺分别留证。
3. **会签应用入口。** 若需要新增公开批次读取、库存读取或受信写工具，在相应工单记录站点／产线或公司绑定、可发布字段、业务前置条件、批次回执及重复提交规则。正式执行应同时校验调用方授权和外部员工身份的源权限。审计记录操作者标识、来源、业务记录、时间和回执，访问令牌留在凭据管理系统。新增写权限按 R3 会签，确认后才接入正式路径。
4. **串联小样本。** 将每条链路绑定到一个独立来源实例。在同一已对账虚拟分钟核对订单、批次和库存。Carbon 短缺时记录需求量和可用量，保持工单待放行。补料实际入账后重新读取库存，再执行受信放行。用来源端的库存预留或原子检查防止并发抢料，重试时按原工单与回执查是否已执行。先测失败和重试，再延长预热。两侧未对账时保留上一个核实结果，记录差异与恢复位置。

## 复跑与交付证据

在 MOM-MCP 根目录执行：

```sh
mkdir -p test-results
MOM_ACCEPTANCE_RESULTS="$PWD/test-results" cargo test --locked --test stdio p9d_24_actual_input_lot_hold_scope -- --exact
MOM_ACCEPTANCE_RESULTS="$PWD/test-results" cargo test --locked --test stdio p25_28_wa_replenishment_contrast -- --exact
```

生成 `test-results/p9d-24-batch-isolation.json` 和 `test-results/p25-28-replenishment-contrast.json`。补料对照中，两侧在第 6 分钟均缺料。第 20 分钟时，无补料侧产出 0 件，补料侧产出 10 件，到料、发料和合格入库各一笔。

### OpenMES 原生验证

在 OpenMES 提交 `faccc52a543382922aa8b7d9d79b89e6a30b28d3` 的独立检出中安装 `backend` 的 Composer 依赖。将 [测试文件](references/mcp/openmes-batch-isolation.php) 复制到其 `backend/tests/Feature/Api/MomBatchIsolationTest.php`。在 `backend` 下使用测试应用密钥运行 `php vendor/bin/phpunit tests/Feature/Api/MomBatchIsolationTest.php`。上游测试配置使用 SQLite 内存库。本轮测试通过 43 条断言，覆盖处置权限拒绝、原有批次数量保留、目标批次不可领、未隔离批次发料、本批重复放行及两笔工单谱系读回。接口在 Laravel 测试内核中执行。

### Carbon 原生计划与来源联调

用 Node.js 运行 `node --experimental-transform-types docs/references/mcp/carbon-stock-draw-check.mjs "$CARBON_ROOT/packages/database/src"`，其中 `CARBON_ROOT` 指向 Carbon 提交 `05bd067c0a72ca9f0983f6278d2a7c9bb48b716c` 的检出。本轮运行了该版本的原生 `chooseSourceBin` 和 `planStripedUntrackedDraw`，空库存和已有 2 件库存都得到领用 1 件的计划。这个结果说明计划函数不能充当缺料守卫。 [上游计划函数](https://github.com/crbnos/carbon/blob/05bd067c0a72ca9f0983f6278d2a7c9bb48b716c/packages/database/src/picked-consumption.ts#L161)

按 [Carbon 来源测试配置](acceptance/ADAPTER_LIFECYCLE.md#真实-carbon-状态守卫与读回) 复跑扩展后的用例。它明确检查有效取料库位在 `Ready` 前后均为空，补入 2 件后再过账 1 件，并对账仓库、工位和重复提交。测试通过隔离账簿预置补料。采购实际收货、正式放行前的短缺守卫，以及预留与放行间的并发对账需要后续验收。

[批次冻结与库存验收](acceptance/P9D.md) · [W-A 验收](acceptance/P25.md) · [三源生命周期证据](acceptance/ADAPTER_LIFECYCLE.md) · [三源能力矩阵](acceptance/ADAPTER_CAPABILITIES.md)
