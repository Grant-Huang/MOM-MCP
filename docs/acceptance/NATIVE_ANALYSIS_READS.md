# 三源运营分析只读增量验收

受信启动方选择一个软件来源、业务操作、站点及具体记录范围。启动文件可用单个绑定，也可用最多 32 个记录绑定的数组。数组成员必须同源、同组织、同站点，快照内同类型引用不能重复。多次读回各自独立提交，不能视为来源数据库的原子快照。读取器仍生成单站点分析快照，公开调用方只提交已授权的记录引用。每个业务域继续只启用一个来源。新增工具按快照实际包含的记录类别发现。既有工具及旧快照继续兼容。

| 分析 | Odoo Community 19 | OpenMES | Carbon Community |
| --- | --- | --- | --- |
| OEE（设备综合效率） | `read_equipment_efficiency` 读 `mrp.workcenter.productivity` 的生产／性能时段，按工作中心裁切、合并，给出已关闭生产计时器的观察秒数。窗口内存在未关闭计时器时留空。缺同口径计划、标准节拍、产量和良品时，OEE 留空。 | 保留已有 `/api/v1/oee` 日产线完整读数。 | 缺同设备、同窗口计划开机、实动、标准节拍及首次良品数据的对账，暂留空。 |
| 准交 | `read_production_due` 取 `mrp.production.date_deadline`，完工状态才取 `date_finished`。 | 同一工具读取工单 `due_date` 和完成状态的 `completed_at`。 | 同一工具读取 Job 的硬交期和 `completedDate`，业务日按固定偏移的次日零点排他判断。软交期、ASAP 和无交期留空。 |
| 质量 | 当前 Community 隔离库无已验证的质量模块。 | `read_quality_observation` 读单批检查、时间、是否通过、关联生产量。 | 同一工具读单张不合格单、状态和受影响数量。 |
| 维护 | `read_maintenance_observation` 可读安装维护模块的 `maintenance.request`，保留计划和关单日期。隔离库未启用该模块，此路径仅协议验证。 | `read_equipment_maintenance` 从授权工位完整停机页按配置的故障原因筛选，覆盖跨窗停机。 | `read_maintenance_observation` 读原生维护派工的计划、作业起止和关单，时间不当作设备停复机。 |
| 库存 | `read_stock_position` 读授权单库存行的账面、预留和未预留数量，保留单行粒度。保留既有盘点。 | `read_batch_impact` 读授权仓库批次剩余量和隔离状态，隔离批可发为零。放行批缺可靠占用记录时可发留空。 | 保留既有台账边界余额，净变动和历史覆盖仍分别看待。 |

准交工具的结果是单工单的制造完成状态。向 AgentPod 汇总时，应先明确合同交付和制造完工的区别，固定承诺来源与观察截止，计入到期未完工，按合同规则排除取消。单记录命中无法证明整个到期集合完整。抽检和不合格单可追溯到原始质量记录，按件的一次通过率仍需首检、返工和最终处置关联。预留之外的质量冻结和库位规则需要独立证据，库存覆盖还需要同窗口生产领用和完整对账。

## 证据和边界

- OpenMES 固定源码、实际 Laravel HTTP、合成独立 SQLite 数据和 Operator 令牌。读回一张迟完的工单、一条拒收抽检、一条从前一天延续的 30 分钟停机（窗内 20 分钟）及一批 12 件隔离库存，可发 0。反例使用同工单的越界产线绑定。
- Odoo 的受限账户通过隔离数据库 ORM（应用数据访问层）读取制造单、库存行和工作中心日志。合成记录在事务结束时回滚。将原生读回响应交给适配器验证映射。维护模块的传输路径使用协议夹具。
- Carbon 新增 Job、不合格单和维护派工按固定版本数据库表结构映射。新增字段的证据来自协议夹具，完整部署、普通员工跨公司验证和现场记录待签收。旧余额路径的 PostgreSQL 原生函数及 PostgREST 验证另有记录。 [既有三源接线](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/EXTERNAL_ANALYSIS_LIVE_READS.md)

## 绑定与复跑

通用必填 `source`、`origin`、`site`、`reference`、`operation`。Odoo 另指定 `database`，Carbon 使用授权会话和项目公开键。既有绑定不设置 `operation`，继续走原有入口。

| 操作 | 来源和额外字段 |
| --- | --- |
| `production_due` | Odoo `orderId, companyId, workOrder`；OpenMES `orderId, lineId, workOrder`；Carbon `orderId, companyId, locationId, workOrder, fixedBusinessOffset` |
| `equipment_efficiency` | Odoo `workcenterId, companyId, equipment, from, until`，区间使用整秒 UTC。 |
| `equipment_maintenance` | OpenMES `lineId, workstationId, equipment, from, until, failureCodes`。只支持完整单页，超过 100 条拒绝生成快照。 |
| `quality_observation` | OpenMES `batchId, checkId, batch`；Carbon `caseId, companyId, locationId, itemId, item`。 |
| `maintenance_observation` | Odoo `requestId, companyId, equipmentId, equipment`；Carbon `dispatchId, companyId, workCenterId, workCenter`。 |
| `stock_position` | Odoo `quantId, companyId, productId, locationId, uomId, item, location`。 |
| `batch_impact` | Odoo `quantId, companyId, productId, locationId, uomId, lotId, item, location`；OpenMES `lotId, materialId, warehouseId, item, unit`。 |

Odoo 从已绑定的原生库存行核对成品批和库位。回包提供账面数量，质量可用性和下游关系缺少来源证据时保留空值。部署验收可用 24 小时泵壳预热生成的成品批，对照 10 件库存行，再带同一库存行编号和错误批次验证拒绝。

OpenMES 可在 `batch_impact` 通过 `genealogyLineId` 另绑定受授权的领用产线。读取原料批的直接领用工单时，对每张工单再次校验原生编号和产线。已确认没有领用时返回空数组，无产线绑定则保留空值。范围不符、关系缺项或来源返回超过 32 条时拒绝生成快照。首次验收用预热生成的泵壳毛坯批和同产线完工单，从 OpenMES 原生 HTTP 读回，经现有 `read_batch_impact` 返回关联工单。

```sh
node --test docs/references/mcp/analysis-{live-snapshot,native}.test.mjs
cargo test --locked --example analysis_snapshot
cargo build --locked --example analysis_snapshot
node docs/references/mcp/analysis-live-snapshot.mjs binding.json > source-snapshot.json
target/debug/examples/analysis_snapshot source-snapshot.json
```

OpenMES 原生验证使用独立 SQLite 测试库。在 OpenMES 的 `backend` 运行原生迁移，使用 [种子脚本](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/openmes-native-analysis-seed.php) 生成隔离数据库，并将含临时令牌的回执保存为受保护文件。启动本地 HTTP 后运行 [原生 HTTP 探针](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/openmes-native-analysis-check.mjs)。探针输出字段筛选后的快照，不发布令牌。Odoo 使用 [回滚夹具](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/odoo-native-analysis-fixture.py)，通过隔离 `odoo shell` 以该夹具的身份限制运行。

隔离证据准备好后，按以下命令对接现有分析进程，输出无凭据的 MCP 读数：

```sh
node docs/references/mcp/native-analysis-replay.mjs target/native-analysis/odoo-orm.log target/native-analysis
python -B scripts/check_native_analysis.py target/native-analysis
```

本轮十条只读验证中，Odoo 单库存行账面 20 件、预留 6 件、未预留 14 件，重叠工作中心计时合并为 5,400 秒。OpenMES 窗内故障覆盖 1,200 秒。Carbon 夹具的硬交期样例恰在次日零点完成，判为超期；不合格单影响 5 件；维修派工保留实际结束和行政关单两个不同时间。

## 工单计划用料

受信启动方为每一条需求配置 `operation: "material_requirements"`。可复用同源快照的现有 `read_material_readiness` 工具，员工仅提交获批记录引用。共用参数为 `workOrder`、`item`、`location` 和 `unit`。这里的数量是来源记录的计划需求，尚未扣除已领用量。仅接受现有分析契约支持的整数计量。三个来源均保留 `available: null`，缺料量与齐套结论保持未知。

| 来源 | 额外绑定与数量来源 | 验收 |
| --- | --- | --- |
| Odoo | `database, companyId, orderId, moveId, productId, locationId, uomId`。核对制造单与原料移动，读取原料移动计划数量 `product_uom_qty`。库位是原料移动的取料库位。 | 隔离 Odoo JSON-2 实读 10 件，同一移动换库位被拒。完工记录仍可回查原计划量。 |
| OpenMES | `orderId, lineId, batchId, materialCode`。核对工单、产线和子批次后查询分配预览，取唯一物料行的 `required_qty`。`location` 用受信产线名称标识该需求归属。 | 原生 HTTP 从同一批读到毛坯 7 件、密封圈 14 件，换产线拒绝。缺少物料、重复匹配和计量无法对齐时拒绝。 |
| Carbon | `companyId, locationId, orderId, materialId, itemId`。用授权地点的 Job 和 Job 物料行核对关系，读取行上的总预计量 `estimatedQuantity`。`location` 对应该 Job 的地点。 | 固定上游字段与协议样本通过，覆盖跨 Job 和不支持的精度。目标实例的真实权限和数据读回待验。 |

将 Odoo 和 OpenMES 实读记录作为快照启动分析进程，客户端均可发现并调用 `read_material_readiness`。两者返回原生计划量，未绑定的记录引用返回 `NOT_VISIBLE`，可发量和缺料量均为空。

```sh
node --test docs/references/mcp/analysis-native.test.mjs docs/references/mcp/analysis-live-snapshot.test.mjs
node docs/references/mcp/analysis-live-snapshot.mjs material-binding.json > material-snapshot.json
target/debug/examples/analysis_snapshot material-snapshot.json
```

## Carbon 库存流水对账

在原余额绑定中加入 `"includeMovements": true`。仍使用 `read_inventory_window` 与已授权记录引用。适配器核对物料基础单位，从同一公司、地点、物料读取开锚点之后至闭锚点（含闭锚点）的台账行。继续用原生余额函数计算两个落点的余额。

- 采购入库、生产领用、移入和移出各自汇总，其他记账动作按正负净额列示。拒收的追踪库存按 Carbon 的余额规则记零。
- 超过 200 行、响应截断、单位不符或明细合计与余额不一致时拒绝生成快照。快照只显示汇总结果。未开启时继续提供原余额模式。
- 未核实可发库存与入库层时，覆盖天数和库龄保持未知。协议夹具通过完整区间、跨库位、单位、截断和对账不一致用例。完整 Carbon 部署的复测受当前磁盘空间限制。

## OpenMES 授权工单归集

受信启动方使用 `operation: "work_order_roster"`，配置 `lineId`、`line` 和最多 20 个明确批准的 `orderIds`。原生工单端点按员工凭证与产线过滤，快照只保留白名单交集。启动方在读取每张工单的停工记录前再次核对工单号和产线。员工继续用现有工单号精确查询和迟交分析工具。

第 01 项验收使用原生单页。列表行超出范围、出现重复、分页截断或单工单身份已变时，拒绝生成快照。同产线但未获批准的工单不查询明细和停工记录。上游确认空列表时生成空快照。当前多页边界见下一节。

协议样本覆盖同产线两张获准工单和一张未获准工单。隔离 SQLite 库中，用 OpenMES 原生控制器和操作员身份读取 `WA-PUMP-MR-7` 及其停工记录，查询未授权产线返回空集。将读回快照交给真实 MCP 进程后，现有工具可发现，可按工单号查询并下钻，其他产线的工单不可见。此验证在进程内注入操作员会话，部署入口的令牌传输留待联调。

```sh
node --test docs/references/mcp/analysis-native.test.mjs docs/references/mcp/analysis-live-snapshot.test.mjs
node docs/references/mcp/analysis-live-snapshot.mjs roster-binding.json > roster-snapshot.json
target/debug/examples/analysis_snapshot --work-order-assistant --no-world-card-v1-2 roster-snapshot.json
```

## 三源授权工单归集与分页

沿用 `work_order_roster`、产线或地点显示名 `line` 和最多 20 个获准工单 ID。OpenMES 以每页 20 条读取一条产线，最多 200 条。各页须与第一页面的总数一致且无重复，所有页面齐全后才核验获准单的身份与停工记录。该读法可识别计数变化和跨页重复，来源没有提供跨页事务快照。

| 来源 | 原生范围 | 交期和停工 |
| --- | --- | --- |
| OpenMES | `lineId` 加获准工单 ID | 现有时间戳与停工证据 |
| Odoo | `database, companyId, locationId` 加获准制造单 ID，库位映射至 `location_src_id` | 现有制造单交期；停工历史未知 |
| Carbon | `companyId, locationId, fixedBusinessOffset` 加获准 Job ID | 仅以原系统硬交期和受信业务时区计算截止；停工历史未知 |

OpenMES 原生控制器使用隔离库的内存副本和操作员会话验证 21 条记录跨两页，第一和最后一条获准工单均进入快照，其他产线返回空集；协议样本验证跨页重复拒绝。Odoo 通过错库位和未批准制造单拒绝用例。Carbon 通过空集合、跨公司和精确行数截断用例。Odoo、Carbon 样本快照通过真实 MCP 进程的工具发现、查号、交期下钻和未知停工状态验证。三源新增路径的部署读回仍待联调。员工仍使用既有的工单号查询与迟交证据工具，面向员工的列表字段、分页和权限待会签。

## 三源工序列表与详情

使用原受信凭据运行 `node docs/references/mcp/analysis-live-snapshot.mjs --operations BINDING.json`。基础绑定为 `source, origin, site, reference, orderId, workOrder`，再补来源范围。默认列出已核实范围内的工序，结果中的 `reference` 可作为同一绑定的 `operationReference` 读取详情。工序结果是受信启动方的独立输出。员工 MCP 接口与字段待会签。

| 来源 | 允许范围和数量校验 | 原生字段 |
| --- | --- | --- |
| Odoo | `database, companyId, locationId`，制造单取料库位和工单号。逐项匹配制造单返回的全部工序 ID。 | 制造工序的 `sequence`、`name`、`state`、`workcenter_id` 显示名 |
| OpenMES | `lineId, batchId`。复查批次归属工单及每个工序的所属批次，已分配工位须属于同一产线。 | 批工序的 `step_number`、`name`、`status`，以及原生工位名称 |
| Carbon | `companyId, locationId, routeId`。核对 Job、工艺路线和地点，读取只包含该路线的完整工序集合。工作中心须属于同一公司和地点。 | 工序的 `order`、工艺名称、`status` 和工作中心名称 |

单次最多 100 道工序。原始状态沿用来源表达，Carbon 的小数顺序保留。同序号可用于显示排序。来源未分配工位时返回空值。跨工单、跨批次、跨路线、跨工位范围或结果缺行时拒绝。

OpenMES 隔离库通过原生控制器及操作员会话读到 `WA-PUMP-6CF17EC6F02D` 的第 1 道工序“泵壳加工与检验”，状态 `DONE`，工位“数控加工中心 VMC-01”。同一引用详情读回一致；换批次或无效引用拒绝。Odoo 和 Carbon 已通过协议样本的完整性和越界测试。部署入口的令牌传输与 Odoo、Carbon 实例读回待复测。

## 三源产品与物料主数据

使用受信凭据运行 `node docs/references/mcp/analysis-live-snapshot.mjs --items BINDING.json`。基本绑定为 `source, origin, site, reference` 和最多 32 条获准 `items`。每条写明内部 `id` 与来源业务 `number`，OpenMES 须加 `kind`，取 `product_type` 或 `material`。增加 `itemNumber` 可按编号精确取单条。外部返回编号、名称、原生单位、来源类别和启用状态。来源允许未填单位时返回空值。

| 来源 | 原生读取与校验 |
| --- | --- |
| Odoo | 按 `database, companyId` 读取批准的 `product.product` 变体，核对 `default_code`，单位取 `uom_id` 显示名。共享公司记录暂不纳入此绑定。 |
| OpenMES | 按 `tenantId`、来源分类及批准 ID 读产品类型或物料，核对 `code`，单位取 `unit_of_measure`。 |
| Carbon | 按 `companyId` 和批准 ID 读取 `item`，核对精确行数与 `readableId`，单位取 `unitOfMeasureCode`。 |

单条查询只读该编号的获准记录，未批准编号在访问来源之前拒绝。清单缺行、编号变化、跨公司或跨租户时拒绝发布结果。未返回库存、单价、供应商和操作人员等扩展数据。

OpenMES 隔离库通过原生控制器及操作员会话读回 `MR-PUMP-7`（泵壳成品）、`MR-BLANK-7`（毛坯）、`MR-SEAL-7`（密封圈），原生单位均为 `pcs`。密封圈详情与清单一致，跨租户和未批准编号拒绝。Odoo、Carbon 通过协议样本，真实实例读回和部署入口令牌传输待复测。员工侧工具和字段待会签。

## 三源整单用料及库存证据

受信启动方运行 `node docs/references/mcp/analysis-live-snapshot.mjs --kit BINDING.json`。共用 `source, origin, site, reference, orderId, workOrder, items`，`items` 逐项指定已批准的原生 `id` 与物料 `number`。需求按相同物料和相同单位汇总，采用原计划量。取消的 Odoo 原料移动不计入需求。受信结果为独立输出，员工侧单条只读工具沿用既有契约。

| 来源 | 需求完整性 | 库存证据 |
| --- | --- | --- |
| Odoo | `database, companyId, locationId`；逐条核对制造单的原料移动与取料库位 | 同库位、同单位的量及预留量；质量冻结未知 |
| OpenMES | `tenantId, lineId, batchId, warehouseId`；只接受一个目标量等于工单计划量的批，预览与原 BOM（物料清单）一一核对 | 账面、预留为租户口径；冻结、放行为指定仓库的批号余额。该仓库没有匹配的批号证据时，两项保持未知 |
| Carbon | `companyId, locationId`；核对整张 Job 的全部用料行及其实际物料编号 | 本阶段未连接项目、库位、质量冻结和本单占用相互对齐的库存证据 |

当前支持整数数量并拒绝截断、越界和单位不一致。账面减预留、放行余额、原计划量各自有独立含义。缺少本单已领用和已预留数量的对齐，以及同一批号集合的冻结与可发证据时，`available` 与 `shortage` 为空，整单 `readiness` 为 `unknown`。

用 OpenMES 隔离库的内存副本和原生控制器读回工单 `WA-PUMP-MR-7` 的毛坯 7 件、密封圈 14 件。内存样本的毛坯租户账面为 12 件、预留 3 件，指定仓库中冻结批号余额 5 件、放行批号余额 4 件。换批次拒绝，密封圈无仓库批号证据时冻结及放行保持未知。Odoo 与 Carbon 通过接口样本测试，原生实例与部署入口复测待完成。

## 三源仓库库位批号与库存流水

受信启动方运行 `node docs/references/mcp/analysis-live-snapshot.mjs --stock-audit BINDING.json`。基础绑定为 `source, origin, site, reference, itemId, item, unit, warehouseId`。设置 `lotNumber` 可按编号核查当前仓库与物料范围内的单个批号。流水仍采用原绑定的物料及时窗范围。程序拒绝范围不明、重号、单位不符和截断结果。

| 来源 | 授权范围与批号 | 流水与对账 |
| --- | --- | --- |
| Odoo | `database, companyId, locationId`；验证实际内部库位处于批准仓库下。列出当前库存或窗口中出现的批号，账面与预留为指定库位当前值。 | 指定 UTC 窗口 `from <= date < until`。按已完结移动行进入或离开指定库位得出有符号净变动。同库位内部记录净额为零。当前库存与历史窗口两个端点未作对账，批号质量状态未知。 |
| OpenMES | `tenantId` 与仓库 ID 限定操作员的批号，保留冻结等原生状态。提供获准 `warehouseCode` 时，目录和单据使用 `MOM_ANALYSIS_OPENMES_ERP_TOKEN`，同一租户且同时具备 `erp:masterdata:read` 和 `erp:stock:read`。缺仓库编码时只读批号。仓内库位暂不可用。 | `from <= posted_at < until` 中已过账的 ERP 单据。结果分别保留批号仓库 ID 与单据仓库编码；两者的对应关系由受信绑定维护。单据净额可校验，完整库存台账与库位余额待接。 |
| Carbon | `companyId, locationId, warehouseId`；列出同一地点仓库内的库位，批号来自该仓库内有记录的台账行。 | 按 `openEntry < entryNumber <= closeEntry` 验证地点级期初加变动等于期末。结果只输出批准仓库所属库位的流水及子集净额；当前批号和仓库余额未知。 |

Odoo 单类最多 100 行，OpenMES 原生批号和 ERP 单据各限一页，Carbon 台账窗口最多 200 行。需要更长窗口时由启动方缩小单次读取范围。原生分页截断时拒绝生成结果。

OpenMES 用隔离库内存副本、操作员会话与临时只读 ERP 凭证，原生读回 W-A 机加工原料仓、冻结批号余额 5 件及一张领料出库 10 件的已过账单据。跨仓编号拒绝。Odoo 样本验证 12 件进、5 件出与同库位零净额；Carbon 样本校验地点余额、隐藏其他仓库流水并拒绝差额。Odoo、Carbon 原生实例读回和部署入口复测待完成。员工侧库存工具待会签。

## 质量检验与批次追溯

受信启动方运行 `node docs/references/mcp/analysis-live-snapshot.mjs --quality-trace BINDING.json`。`mode` 取 `inspections` 或 `trace`。质检清单可用原绑定和单条 `inspectionReference` 读详情。员工 MCP 契约沿用现状。

| 来源 | 检验与处置范围 | 批号追溯范围 |
| --- | --- | --- |
| OpenMES | 用操作员查 `tenantId, lineId, orderId, workOrder, batchId, lotNumber`。先验证原工单和批次，再读生产检查结果。生产数量保留为检查对应批量。 | `tenantId, lineId, warehouseId, materialId, lotId, lotNumber` 限定起点。直接领用单独列出。有明确活动批号绑定时，可追溯到包含该组件的上层序列号。 |
| Odoo Community | 尚无已证实可接的通用质检接口。 | `database, companyId, locationId, productId, lotId, lotNumber, from, until`。从已完结原料移动核对领用量，并回查同取料库位的制造单。 |
| Carbon | `companyId, locationId, orderId, workOrder, itemId, lotId, lotNumber`。不合格记录须同时关联 Job 的工序与批号，核对地点和物料。 | `companyId, locationId, itemId, lotId, lotNumber, from, until`。从有批号的正式 Job 领用过账核对直接消耗及原作业。 |

OpenMES 序列路径最多 32 个单元、8 层。拒绝跨产线或租户、截断、断链、循环和无原生批号关联的模糊序列。只有批级证据时，上层序列保持未知；完整可见响应明确没有记录时标为“无已记录使用”。Odoo、Carbon 仅确认绑定时窗内的直接领用，上层去向保持未知。Carbon 原生台账类型列为 `entryType`，复用的库存汇总以查询别名兼容既有结果。

OpenMES 隔离库内存副本使用原生控制器和操作员会话，读回 `LOT-SEMI-7` 的一条不合格生产检验；从原料批号读回直接领用工单，并验证半成品 `SERIAL-SEMI-101` 到另一工单成品 `SERIAL-FINAL-102` 的一层包含关系。错批号或仓库拒绝。协议样本覆盖序列环、断链、跨线、空链和截断，也覆盖 Odoo、Carbon 的跨地点拒绝及 Carbon 不合格单双重关联。Odoo、Carbon 尚待原生部署读回。
