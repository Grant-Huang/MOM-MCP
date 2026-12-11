# 三源运营分析接入盘点

已实现的来源读取、验证范围与人员动线／技能的缺口见 [三源分析只读接线与用工数据缺口](EXTERNAL_ANALYSIS_LIVE_READS.md)。

## 上一版方案的完成度

核对基线为 `master` 的 `8592e6d` 和草稿 PR #272 的 `ce52879`。

| 环节 | 实现和证据 | 完成条件 |
| --- | --- | --- |
| MOM-MCP 批次隔离和缺料补料对照 | 草稿具备两项回归及可重跑报告。补料组在第 7 分钟入账，合格产出 10 件，对照组为 0。 | 草稿待审。 |
| OpenMES 批次隔离 | 固定源码原生测试验证冻结、领用拒绝、另一批次正常领用及放行后的工单谱系。 | 批次状态、数量、谱系通过正式只读入口回读，验证身份、范围及字段。 |
| Carbon 真实收货、缺料后放行 | 已有隔离环境的库位规则、放行和拣料过账；原生计划函数证实零库存仍会生成调拨计划。 | 本次扩展的空库存试验尚缺完整实例复跑。补原生采购收货、实物可用量守卫、并发预留和重试对账。 |
| 正式三源串联 | 三源已各自核对单工单只读；正式入口真实来源签收为 0/3。 | 在经审批绑定的世界中，以员工身份读取范围内外记录并保留源回执。 |

[上一版设计](EXTERNAL_OPERATING_SCENARIOS.md) · [草稿 PR #272](https://github.com/Grant-Huang/MOM-MCP/pull/272) · [正式验收台账](acceptance/ADAPTER_READ.md)

## 已接入与缺口

| 来源 | MOM-MCP 当前入口 | 可用于分析、尚未作为正式 MCP 接入的读取 |
| --- | --- | --- |
| **Carbon** | 社区 REST 读取单 Job。原生 MCP 固定调用 `production_getJob`，协议夹具通过，授权实例仍待验。 | `production_getJobOperations` 取工序，`production_getJobMaterialsWithQuantityOnHand` 取需料及库存线索，`inventory_getPickingListAvailability` 取每行仓库库存，`inventory_getItemLedgerActivity` 取移动台账。后续加入采购收货、质检结果、资源及工位。原生仓库在库数与扣除预留及冻结后的可发量要单独核对。 |
| **OpenMES** | 受权 HTTP 读取单工单。 | `/material-lots/{id}`、`/where-used` 和双向谱系，`/inspections` 查检验，工单 `/step-outputs`、`/scrap-entries` 查实绩和报废，`/downtimes` 与 `/oee` 查停机和设备效率。后两项同租户读取可跨员工已分配产线，接入前需要以可信产线绑定限制访问并核对回包。批次谱系也须独立验证范围。 |
| **Odoo Community 19** | JSON-2 读取单制造单；另有受权销售单关系候选。 | `mrp.production` 的交期、计划和预留状态，`mrp.workorder` 的工序、工作中心和耗时，`mrp.workcenter.productivity` 的停机区间及原因，`stock.move`、`stock.quant`、`stock.lot` 的移动、库存与批次，`maintenance.request` 的故障和维护记录。固定 Community 镜像源码已核实交期和耗时字段。使用 `duration_expected` 前须核对工序批量与单位，确认能否换算为单件标准。未在本轮确认 Quality 模块或原生 Odoo MCP 已部署。 |

Carbon 参考目录固定于 `2f5b652`，有 4 个原生 MCP 入口和 1,823 个可发现业务操作。其中读取 801 项，生产 93、库存 78、质量 50、资源 44。MOM-MCP 的原生适配器目前只引用一个固定的读操作。这个静态目录用于排序，部署版权益及源身份还决定哪些操作能实际调用。OpenMES 的 431 条 API 路由声明包含基础设施和写入，按业务意图挑选接入。 [固定目录](references/mcp/README.md) · [Carbon 业务操作](references/mcp/carbon-operations.csv) · [OpenMES API 索引](references/mcp/openmes-routes.csv)

本轮用固定 OpenMES 源码给合成的两条产线各生成一条 OEE（设备综合效率）和停机记录。只分配到一条产线的员工令牌，仍能通过原生 `/oee` 与 `/downtimes` 按另一条产线筛出记录。匿名请求被拒。这说明接口身份验证与产线范围是两种不同的检查。复跑时把 [源码验证用例](references/mcp/openmes-analysis-scope.php) 放入上游 `backend/tests/Feature/Api/MomAnalysisScopeTest.php`，在上游 `backend` 跑 `php vendor/bin/phpunit tests/Feature/Api/MomAnalysisScopeTest.php`。

在隔离 Odoo 库通过 ORM（应用的数据访问层）执行 `fields_get`，确认制造单、工序、生产日志、库存移动、库存量和批次六个模型及表中候选字段，实例未启用 `maintenance.request`。`stock.quant.available_quantity` 的源码口径为库存数量减预留数量，发料前还需校验实际库位、批次状态和质量冻结。字段探测未覆盖员工权限或生产记录抽取。

## 本轮实现的只读分析 MCP 原型

原型由本地启动者提供一份已授权、已脱敏的单站点快照。工具只接收记录引用，以同一份快照返回来源、站点和观测时间。读取指定记录时，找不到和不可见使用同一结果。样本是合成训练数据，三个真实来源的提取和部署接线需各自验收。原型和现有服务器使用各自的启动入口，正式工具目录和权限配置保持原样。

候选验收参照 F02 的工具发现、F08 的库存与质量读数、F11 的谱系可核对性。正式工具进入公共功能地图前须完成各来源字段与权限会签。 [现有功能图](feature-map.toml)

| 工具 | 数据 | 验收 |
| --- | --- | --- |
| `read_material_readiness` | 一笔工单物料需求、库位、单位、需求量、可发量和缺口 | `NEED-101` 需求 120、可发 80、缺 40。`NEED-102` 可发 0，缺 30。`NEED-104` 缺可发量证据，缺口为 `null`。 |
| `read_batch_impact` | 批次状态、账面数量、可发量和已核对的受影响工单 | `LOT-A` 账面 120、可发 0，关联两张工单。已核实无影响用空列表，缺谱系用 `null`。 |
| `read_equipment_efficiency` | 标明产线或设备范围、时窗、计划生产秒数、运行秒数、理想单件节拍、总产量和合格量 | `MILL-01-DAY` 完整数据计算 OEE 63.33%。缺标准节拍或没有可计算的分母时，对应结果为 `null`。比例使用 0 到 1。 |

```sh
cargo test --locked --example analysis_snapshot
cargo build --locked --example analysis_snapshot
target/debug/examples/analysis_snapshot fixtures/analysis-snapshot.json
```

最后一条通过标准输入输出与 MCP 客户端通信。按 [样本快照](../fixtures/analysis-snapshot.json) 中的引用调用工具，可复跑未知记录及传入其他站点参数的反例。原型目前使用整数数量，实际来源中重量、长度等小数计量须定义精度与单位后接入。以账面库存、项目与仓库范围、已预留数量和冻结记录共同计算可发量。只在完整且同口径的设备窗口里计算 OEE。跨班次需要将时段裁切到班次窗口，避免重叠停机重复扣减。

OpenMES 测试还会以 `MOM_ANALYSIS_SNAPSHOT=` 输出指定测试产线经过字段筛选的原生 OEE 读回。将等号后的 JSON 作为启动参数所指的文件，调用 `read_equipment_efficiency` 查询 `LINE-DAY`，结果为 81.25%。这项验证使用原生读取过程和合成生产记录，范围限定在指定测试产线。

### 精益、制造运营、运维和库存

| 新工具 | 业务读数 | 验收样例 |
| --- | --- | --- |
| `read_work_order_flow` | 订单下达至完成的经过时间，缺料、等设备、待检、换型、加工、移交与返工的时间，按工作中心分组。已完工才给准时结论，未关闭工单仍能读当前超期。缺日志的区间作为未分类时间。 | `WO-101` 流转 6 小时，其中记录到等待 100 分钟、返工 30 分钟，超期 30 分钟。报废 4 件另列，20 分钟无分类记录。 |
| `read_equipment_maintenance` | 指定设备时窗内新故障、班前延续的故障、未恢复及已恢复故障；重叠停机按区间合并，按原因汇总保留原记录。平均恢复时间按已恢复故障，从停机至恢复；每次新故障对应的运行时长需有同窗有效运行数据。 | `MILL-01-SHIFT` 3 起故障、1 起未恢复，实际覆盖停机 70 分钟，已恢复样本的平均恢复时间 25 分钟。OpenMES 原生夹具 `EQUIPMENT-DAY` 读取指定工位 1 起 30 分钟故障，排除来源中另外登记的计划停机。工位运行时长和由此推导的故障间隔留空。 |
| `read_inventory_window` | 单物料和库位的期初、收货、生产领用、库位转移、其他调整、期末及账面收发差额。用期末可发量和历史生产耗用估算覆盖天数。按剩余到货批次计算库龄，保留未知库龄和负库存。 | `STEEL-A-WH-1-WEEK` 期末 150 件，可发 96 件，收发对账差额 0，历史覆盖约 7.47 天。库龄至少 90 天的有 20 件，未知库龄 15 件。`INSERT-B-WH-2-WEEK` 差 1 件，覆盖天数留空。 |

工作流明细代表单张工单的主时间线，重叠工序须由来源先拆为互斥时间段或明确主路径。分类取自已记录事件，未分类时间不归为等待。故障停机覆盖按时窗裁切，原因分组可能重叠，汇总时应使用合并后的停机时长。历史库存覆盖是估算，账面收发差额、负库存、未知可发量或无生产耗用时不返回该值。账面数量按滞留天数提示关注范围，库存是否过量还需需求和补货策略证据。

| 来源 | 优先验证读取 | 接入前核对 |
| --- | --- | --- |
| Carbon | `production_getJobOperationBatchEvents`、`production_getMaintenanceDowntimeForResources`、`production_getMaintenanceDispatchEvents`、`inventory_getItemLedgerActivity` 和 `inventory_getItemLedgerBalance`。 | 核对公司与场地、工序开始与完成、停机或派工时刻是否代表故障和实际恢复、库存游标及领用与移库的区别。接通前保留只读候选。 |
| OpenMES | 工单 `/stops`、`/step-outputs`、`/scrap-entries`，以及 `/downtimes`、`/material-lots`。 | 工位故障原因码单独映射。只读适配同时核查产线及工位；起始日筛选可能漏掉前一班未恢复的记录。批次到货时间和跨库移转保留原始来源；对账后才做库龄。 |
| Odoo | `mrp.workorder`、`mrp.workcenter.productivity`、`stock.move`、`stock.quant`、`stock.lot`。 | 工作中心生产损失记录与维修单不同；此前隔离库未安装维护模块。库存按公司、库位、商品、批次及单位读回，库龄需要剩余到货层及收货原始时间。 |

这一阶段覆盖等待、换型、移交、返工、报废以及库存滞留的观察。先用一张工单、一台设备和一个库位复跑，分别确认工单交期、实际停复机及开闭余额，再扩大到跨班次、跨工位和多库位。

### 从读数到改善判断

| 新读取 | 样本读数 | 对分析的作用 |
| --- | --- | --- |
| `read_demand_supply_balance` 供需平衡 | `GEAR-A-DAY` 到期承诺需求 120 件，期初和其他合格到货合计 50 件，当期新增合格供给 100 件。新增供给超过剩余到期需求 30 件。`GEAR-B-DAY` 仍缺 30 件。 | 给精益分析提供核查过量生产的线索，也能找出相反的供给缺口。可优先核对这 30 件是否来自批量限制、安全库存或提前备货策略。 |
| `read_quality_cohort` 一次通过率与返工 | `GEAR-A-MILL` 单工序同批 100 件，98 件已知首次结果，一次通过率 89.80%。97 件已结案，结案良率 96.91%，经历返工 9 件，最终报废 3 件。 | 同时查看两种良率，可发现最终良率较高但依靠返工维持的工序。首次结果覆盖率帮助判断能否比较两班或两道工序。 |
| `read_preventive_backlog` 预防保养积压 | `MILL-01-PM` 截至 15:00 有两项过期未完成，分别积压 27 小时与 2 小时，另有一项刚到期。 | 把尚未发生故障的保养执行风险和已有停机分开观察。同一设备可对照停机记录，优先核实延期任务是否涉及同一部件。 |
| `read_inventory_cycle_count` 实物盘点差异 | `STEEL-A-COUNT` 原账 150 件，盘点前已知净发出 6 件，盘点时应有 144 件，实点 139 件，差 5 件。 | 区分真实盘点差异与盘点前已入账的正常移动，为查漏记、错库位或损耗提供起点。上一阶段的账面收发差额和本次实物差额可以同时查看。 |

供需比较使用相同物料、单位、履约范围和时间窗。到期需求包含期初尚未清掉的逾期承诺，供给只计可用于该范围的库存、到货和已释放合格产出，并按先用既有供给抵减到期需求计算超出量。它给出窗口内数量平衡，不检查供给是否赶上具体订单承诺时刻。需求或可用供给缺失时不给出差值。

一次通过率只使用已知首次结果，最终良率只使用工序已结案结果。若历史只保留最终处置，它仍可计入最终良率，首检保持未知。进入同一工序的单件只归入一个结果，返工件数只统计有返工记录的件，返工次数另从明细取。保养积压以查询截点为准，截点后的已知完成可出现在原始任务记录中，但在截点指标里仍算未完成。盘点同一时点时直接比较，时点不同时要求完整净移动；实际盘点时间未知时，盘点时账面余额和差额均留空。人员空走和技能闲置仍需要工位移动和技能数据。

**Odoo 原生盘点验证。** 隔离测试库用库存管理员身份录入待确认的盘点数量，读回原账 20 件及三种情况，分别盘得 17 件、盘清为 0 件、尚未登记盘点。MCP 分别报告差额 −3、−20 和未知。暂存期间账面数量均保持 20，测试事务结束后回滚。原生夹具中的时点为同一事务的读回时刻，两个时点之间没有库存移动。正式接入须核实实际盘点时戳、并发移动、库位和员工权限。 [可复跑的 Odoo 夹具](references/mcp/odoo-analysis-cycle-count.py)

Carbon 后续优先核对 `sales_getOpenSalesOrderLinesForItem`、`production_getJobsBySalesOrderLine`、`quality_getInspectionTrackedEntities` 和 `production_getMaintenanceSchedule`。历史首检得能按单件和复检串起来，销售承诺得能排除取消和已清需求。OpenMES 可从报废及检验命名接口开始核对关联编号，再用工位运行时段和实际保养记录验证设备业务范围。 [Carbon 操作清单](references/mcp/carbon-operations.csv) · [OpenMES 路由清单](references/mcp/openmes-routes.csv)

## 正式接入顺序

1. **物料与批次。** Carbon 优先做一张 Job 的需要量、可发量和实际入账；OpenMES 读一个批次及已授权工单影响；Odoo 用已绑定制造单对账预留、移动及批号。每条用两个源身份验证越界读取、分页完整性和刷新后的差值。Carbon 对接生产写入前先完成真实采购收货和并发预留实验。
2. **生产与设备。** OpenMES 从确定范围的单线或单设备时段读取停机和实绩，Odoo 从单工作中心读工序及生产日志，Carbon 从工序、实绩和资源集合确认可用输入。采集班表、标准节拍、合格／报废数量与停机原因，先验证来源有无这些数据，再决定指标覆盖。
3. **正式发布。** 第一批只读字段和源记录范围走已有会签，复用员工身份与站点／运行绑定。模拟只读结果仍以 #251 已会签的累计合格入库为准。设备、维修、工单、交期与工艺标准按 #252、#257、#263、#269、#270 的具体范围处理。 [已会签的生产趋势](https://github.com/Grant-Huang/MOM-MCP/issues/251) · [故障与维修字段](https://github.com/Grant-Huang/MOM-MCP/issues/270)
