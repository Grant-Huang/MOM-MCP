# 按 Mock MES 核对三源能力

## 核查尺度

以实际模型上下文协议（MCP）的 `open_scenario` 和绑定运行上的 `search_tools` 为准。五个兼容版本有 CNC 16、SMT 13、按单装配 11、钣金 7、线束 7，去重 52。五个深化版本有 CNC 96、SMT 53、按单装配 84、钣金 6、线束 9，去重 **133**，包括制造运营 64、物料库存 38、质量 31。排除打开运行、读取事件和推进时间等连接及控制操作。

| 车间 | 兼容版本 | 深化版本 |
| --- | --- | --- |
| 数控加工 | `cnc@2` | `cnc@49` |
| 表面贴装 | `smt@2` | `smt@9` |
| 按单装配 | `assembly@2` | `assembly@33` |
| 钣金 | `sheet-metal@1` | `sheet-metal@6` |
| 线束 | `wire-harness@1` | `wire-harness@6` |

“可接”表示源端有明确的模型、接口或已演示业务动作，且 MOM-MCP 尚缺同用途入口。计数是首批 22 个有直接证据的公共业务意图，按来源分别计数。“已有部分”有只读摘要或直接关系，排除在缺口计数之外。“待核”也排除在计数之外。隔离预热驱动执行过的写操作仍需要独立的调用权限和审批会签，尚未作为员工的 MCP 写工具发布。133 个能力中包含专用工艺和本地运行控制衍生语义，三源总缺口不能通过相减得出。

首批已识别的未接能力至少为 **Odoo 19 项、OpenMES 16 项、Carbon 20 项**。三者均已能通过适配器读取授权单工单和状态。Odoo 已有单库存行及生产计时，OpenMES 已有停机、批次、质量检查和工单迟交证据，Carbon 已有授权工单、台账边界余额以及部分质量和维护快照。证据强度按原生环境、独立后端或协议样本分别记录。

| Mock 业务工具 | 对齐时要核对的业务语义 | Odoo | OpenMES | Carbon |
| --- | --- | --- | --- | --- |
| `list_work_orders` | 制造单、生产单、Job 的授权列表 | 可接 | 可接 | 可接 |
| `list_operations` | 制造单工序、生产批工序、Job Operations | 可接 | 可接 | 可接 |
| `get_operation` | 单工序和工位明细 | 可接 | 可接 | 可接 |
| `list_items` | 产品及物料主数据列表 | 可接 | 可接 | 可接 |
| `get_item` | 物料号、单位、产品属性 | 可接 | 可接 | 可接 |
| `get_material_requirements` | 工单用料、批次分配预览、Job Materials | 可接 | 可接 | 可接 |
| `list_lots` | 按物料和权限范围列出批号 | 可接 | 可接 | 可接 |
| `get_lot` | 批号、状态及数量 | 可接 | 已有部分 | 可接 |
| `list_stock_locations` | 仓库及库位；OpenMES 仓库清单与库位粒度待对齐 | 可接 | 待核 | 可接 |
| `list_inventory_movements` | 库存移动与 Carbon 台账；先核对移动类型和窗口覆盖 | 可接 | 待核 | 可接 |
| `list_inspections` | 检验单、批次或原生质量记录列表 | 待核 | 可接 | 可接 |
| `get_inspection` | 检验单或检验任务详情；OpenMES 已接单批检查摘要 | 待核 | 已有部分 | 可接 |
| `create_work_order` | 制造单创建、ERP 导入、Job 创建 | 可接 | 可接 | 可接 |
| `release_work_order` | 确认、接受与放行的源端规则分别验证 | 可接 | 可接 | 可接 |
| `cancel_work_order` | 目标状态及其预留回收 | 可接 | 可接 | 待核 |
| `start_operation` | 开工前置条件、工位、工序和操作员 | 可接 | 可接 | 可接 |
| `complete_operation` | 逐工序报工或完工 | 可接 | 可接 | 可接 |
| `complete_work_order` | 生产单完工及该来源过账规则 | 可接 | 可接 | 待核 |
| `issue_material_to_operation` | 绑定工单及工序的领料、消耗或拣料 | 可接 | 可接 | 可接 |
| `request_maintenance` | 故障票、维修任务或派工请求 | 待核 | 可接 | 可接 |
| `trace_lot_forward` | 上游批号去向；OpenMES 已接直接领用，跨层召回仍待验 | 可接 | 已有部分 | 可接 |
| `create_stock_transfer` | 仓库和库位之间的移转 | 可接 | 待核 | 可接 |

来源依据为 [Odoo 原生模型及三源可用字段](EXTERNAL_ANALYSIS_COVERAGE.md)、[OpenMES 固定版本路由](references/mcp/openmes-routes.csv)、[Carbon 原生操作目录](references/mcp/carbon-operations.csv)、[三源增量读验收](acceptance/NATIVE_ANALYSIS_READS.md) 和 [来源侧生产、领料验证](acceptance/ADAPTER_LIFECYCLE.md)。

## 数据生成与接入顺序

| 业务阶段 | DES 已有 / 新增 | 下一段需对账的数据 |
| --- | --- | --- |
| 需求、工单与排程 | 已有进单、工单状态、派工及指定交期。新增固定种子下的异量小批量，数量贯穿计划、领用、报工、成品批和累计产出 | 多产品需求组合、急单插入、改期及真实受影响顺序 |
| 物料、库存和在制 | 已有原料批、领用、过账、合格品批、缺料；OpenMES 本轮补原料仓及授权工单去向 | 多物料 BOM（物料清单）、多个库位、预留、退料、隔离和到货，核对占用和可发量 |
| 设备、工艺和班次 | 已有机台、班次、运行、停机和恢复，并可走原生写入 | 逐台状态区间、计划停机、换型、刀具磨损与工艺版本生效时间 |
| 质量和追溯 | 已有首检、拒收和按件批次；独立对照可生成返工 | 抽检与逐件检验分开，量测值、规格、量具、复检、返工和报废都可追溯 |
| 人员、环境与空间 | 已有班次及少量任务样本 | 人员技能资质、实际派工、交接、空载/载货移动、环境测点和采样覆盖 |

首批先补单站点的工单与工序、物料批次和台账，再补质量与设备，然后接受信写入及写后对账。来源状态、数量单位、时窗和范围各自确认。同一工厂的同一业务域由一个授权来源提供。钣金套料余料、SMT 接料、线束压接资质等专用能力保留独立验证，分辨标准模块、可选模块和二次开发。

### 本轮验收入口

- OpenMES `batch_impact` 可选绑定产线，由来源返回直接领用链，并逐一读回核对关联工单身份和产线。没有这个绑定时继续返回未知，可证实无领用时返回空列表。跨产线、外批次、截断或不一致记录拒绝。跨层召回留待验收。
- 受信 CNC 场景可设置 `manufacturing.arrival_lot_sizes`，单次配置可选 1–10 件，按已提交的进单游标选取，恢复运行使用相同数量。旧场景缺省仍为 10 件。首批外部预热的单工单样本继续使用 10 件。
- `python3 -B scripts/check-des-arrival-lots.py` 验收 4、7、10 件同时出现，按只读绑定回看工单计划，与领用、成品批及趋势对账。
- `node --test docs/references/mcp/analysis-native.test.mjs docs/references/mcp/analysis-live-snapshot.test.mjs` 复测来源权限及谱系。
