# 三源分析只读接线与用工数据缺口

新增作业交期、质量、维护与库存接线见[三源增量验收](acceptance/NATIVE_ANALYSIS_READS.md)。下文保留较早的 OEE、盘点及 Carbon 余额验证证据。

本次在现有分析工具前增加 [只读来源读取器](references/mcp/analysis-live-snapshot.mjs)。受信启动方准备单站点、单来源、单条记录的绑定，使用经授权的员工身份或来源会话读取。读取器输出字段已筛选的 JSON 快照，现有分析 MCP 从快照取数。每次刷新重新读取来源并生成一份完整快照。来源故障、绑定不符或结果条数不符会使本次读取失败。部署端应选定授权范围，再提供绑定和凭据。测试环境的接通情况见下表。

| 来源 | 接入范围及证据 | 对分析的作用 |
| --- | --- | --- |
| **Odoo Community 19** | 实际 JSON-2 `stock.quant/search_read`。按数据库、公司、盘点库存行、物料、库位和单位精确查询。隔离库用库存管理员会话读取四条合成业务记录。账面 20 件时，实点 17 件、实点 0 件、未盘点分别得到差 −3、−20、未知。盘点后账面又移动的一条也留空差额。 | `read_inventory_cycle_count` 能区分真实差异、零实物、未盘点和已过时的盘点。优先复核差异最大的库位或物料。原生记录确认账面比较基准时保留基准，来源未给实际盘点时点时该字段为空。 |
| **OpenMES** | 固定源码的 Laravel HTTP `/api/v1/oee`，按受信绑定的产线与本地业务日读取一条日产线记录，再核对源记录编号和范围。隔离实例使用 Operator 身份，范围不符的记录被读取器拒绝。 | `read_equipment_efficiency` 从真实源读回计划 480 分钟、运行 420 分钟、标准节拍 60 秒、总产量 400、良品 390，重新计算 OEE 为 **81.25%**。可判断损失偏向可用率、性能还是质量，进一步归因仍需要停机和质量明细。原生接口在同租户有更广的产线读取范围，正式部署须由受信方限制绑定。 |
| **Carbon Community** | 通过 PostgREST 读 `itemLedger` 两条同公司、物料和库位的锚点，再通过 GET 调上游原生 `get_item_ledger_balance`。实际上游函数在 PostgreSQL 隔离夹具运行，PostgREST 通过测试会话验收跨公司锚点不可见。权限辅函数及无追踪库存表使用本地夹具。Carbon 完整 Supabase 部署及真实授权会话仍待验收。 | `read_inventory_window` 显示台账落点余额从 20 到 13，净变动 **−7**。能跟踪账面消耗或累积的规模。余额本身无法判断是领用、移库还是调整，也不足以计算库存可发量、覆盖天数和库龄，因此这些字段保留为空。 |

固定来源为 OpenMES `faccc52a543382922aa8b7d9d79b89e6a30b28d3`、Carbon `05bd067c0a72ca9f0983f6278d2a7c9bb48b716c` 和 Odoo `19.0-20261112`。Carbon 的 `from` 和 `until` 取锚点记录的 `createdAt`，属创建时间。两个余额来自独立的请求，无法证明使用同一个数据库事务快照。状态更正或迟提交可能改变读回，历史关账需独立凭证。[Carbon 原生余额函数](https://github.com/crbnos/carbon/blob/05bd067c0a72ca9f0983f6278d2a7c9bb48b716c/packages/database/supabase/migrations/20261002153931_item-ledger-running-balance.sql)

完整环境的双员工会话探针、用工指标定义及工作台接入职责见 [分析工作台设计](ANALYSIS_WORKBENCH_DESIGN.md)。

## 开发者复跑

每次准备一份绑定文件。下例为隔离环境示意，真实值由部署方提供。`reference`、`site`、`item`、`location`、`line` 是应用侧引用。`quantId`、`companyId`、`productId`、`locationId`、`uomId`、`lineId`、`recordId` 及台账锚点来自经授权的源记录。Carbon 还需要公开项目键，秘密凭据由启动环境注入，绑定文件只含标识。OpenMES 当前只支持固定偏移量的 24 小时当地业务日，两端都是相同偏移的午夜，且只验收一条全产线、无单工位和无班次的日记录。夏令时切换日需额外校验源时区后再支持。

```json
{"source":"odoo","origin":"https://odoo.example","site":"WA","reference":"COUNT-A","database":"db-a","quantId":1,"companyId":2,"productId":3,"locationId":4,"uomId":5,"item":"PART-A","location":"STORE-A"}
```

```json
{"source":"openmes","origin":"https://openmes.example","site":"WA","reference":"LINE-DAY","lineId":2,"recordId":1,"line":"LINE-A","from":"2026-05-15T00:00:00+08:00","until":"2026-05-16T00:00:00+08:00"}
```

```json
{"source":"carbon","origin":"https://carbon.example","site":"WA","reference":"LEDGER-A","companyId":"c1","locationId":"l1","itemId":"p1","item":"PART-A","location":"STORE-A","unit":"piece","openEntry":1,"closeEntry":3}
```

以已有的 `MOM_ANALYSIS_SOURCE_TOKEN` 和 Carbon 所需的 `MOM_ANALYSIS_CARBON_PROJECT_KEY` 启动。首次和每次刷新都先确认读取命令成功，才把生成的快照交给 MCP。示例在标准输入输出上提供原有工具，在返回里给出快照来源及观测时间。数量原型仅接受整数，非整数计量按待确定的业务精度处理。

```sh
node --test docs/references/mcp/analysis-live-snapshot.test.mjs
cargo test --locked --example analysis_snapshot
cargo build --locked --example analysis_snapshot
node docs/references/mcp/analysis-live-snapshot.mjs binding.json > source-snapshot.json && \
  target/debug/examples/analysis_snapshot source-snapshot.json
```

## 下一批用工证据

| 分析问题 | 已有候选数据 | 还需要的数据和可得结论 |
| --- | --- | --- |
| 人员空走 | OpenMES `EmployeeActivity` 有 `travel`、起止、产线和可选工单。Carbon 有员工班次和工时卡。Odoo 工序生产日志有操作者与时间，另有可选出勤模块。 | 按班组记录经业务确认的移动事件，至少有起点工位、终点工位、起止时间、运输任务引用、空载／载货状态和缺失标记。时间来自移动事件，距离需要实际路径或可信的工位距离表。仅有出勤或 `travel` 时，只能统计有记录的移动时间。 |
| 技能闲置 | Carbon 有人员技能 `resources_getEmployeeAbility`、工位资格 `production_getWorkCenterRequiredAbilities`、班次 `people_getEmployeeShifts` 及工时。OpenMES Worker 的技能关系由可选模块提供。Odoo 镜像包含可选 `hr_skills` 和 `hr_attendance`。 | 按班组把有效资质及生效期、工序技能需求、人员排班与实际工序分配对齐。出勤须扣除经核实的休息、培训和其他任务。能区分有资质但未安排适用任务、技能供给不足和数据缺失。必要时再比较调班、交叉培训和布局调整对等待的影响。 |

先做一条产线的班次和一类技能，以去标识的班组汇总验证覆盖范围。保留未归类活动，人员去向或技能没用上的原因需要任务和需求证据。此轮不采集人员移动、工资、联系方式或员工姓名，也未在正式环境发布人员工具。[OpenMES 活动类型](https://github.com/Mes-Open/OpenMes/blob/faccc52a543382922aa8b7d9d79b89e6a30b28d3/backend/app/Models/EmployeeActivity.php) · [Carbon 操作清单](references/mcp/carbon-operations.csv)
