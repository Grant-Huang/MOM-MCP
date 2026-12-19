# 外部 MCP Client：五套分析桌面对接指南

面向要连接 MOM-MCP、用已发布的只读/受信工具搭外部分析桌面的 MCP client 团队。  
数据底座默认是 **Mock MES + DES** 模拟运行；真实三源（Odoo / OpenMES / Carbon）另见工单快照与适配器入口，本指南以「同一模拟 run 上的管理者桌面」为主。

相关设计：[精益](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/LEAN_ANALYSIS_DESKTOP_DESIGN.md) · [设备](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/EQUIPMENT_MANAGER_DESKTOP_DESIGN.md) · [质量](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/QUALITY_MANAGER_DESKTOP_DESIGN.md) · [仓库](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/WAREHOUSE_MANAGER_DESKTOP_DESIGN.md) · [计划](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/PLANNING_MANAGER_DESKTOP_DESIGN.md) · [世界协议](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/WORLD_PROTOCOL.md)

## 1. 你要搭什么

| 外部桌面 | 管理者问题（一句话） | 优先消费的 MCP 工具 |
| --- | --- | --- |
| 设备管理者 | 停机、OEE、维修与他机是否顶上 | `read_equipment_overview`、`read_equipment_state_intervals`、`read_events` |
| 质量管理者 | FPY vs 结案、待处置、返工占机、批次影响 | `read_quality_overview`、`read_quality_cohort`、`read_quality_disposition_queue`、`read_batch_impact`、`read_quality_observation` |
| 仓库管理者 | 可发、齐套、收发存、库龄、覆盖天数 | `read_warehouse_overview`、`read_stock_position`、`read_inventory_window`、`read_material_readiness`、`read_inventory_cycle_count` |
| 计划管理者 | 准交、超期、急单改期、不可开工 | `read_planning_overview`、`read_planning_orders`、`read_planning_changes` |
| 精益分析 | 等待结构、工单流动、准交；同 run 拼 OEE/可发/FPY | `read_lean_overview`、`read_work_order_flow`，并复用上四域工具 |

横切趋势（产量 / 在制 / 超期）：`read_production_trend`。

## 2. 连接方式怎么选

AgentPod 的外部分析桌面使用一个 `mes-world` 绑定运行连接。部署方通过各桌面启动开关授权读取，另用自己的受信执行连接创建和推进运行。

| 入口 | 启动要点 | 适合 | 五桌面管理者汇总 |
| --- | --- | --- | --- |
| 五桌面统一读取 | `mom-mcp mes-world --db <运行库> --world-run <运行ID>` 加站点绑定与桌面开关 | AgentPod 在同一个 `mes` 世界发现并调用 18 项命名查询 | [操作与开关](WORLD_PROTOCOL.md#统一入口的制造运营桌面) |
| 受信执行 | `mom-mcp stdio --db <运行库> --world-execute --production-site <站点> --production-settings-db <设置库>`；质量另加 `--world-quality-analysis` | 部署方/联调方拉齐分析读数、推进与快照；管理者读回包带 World Protocol 信封 | **可用**（场景开关齐时） |
| 绑定只读 | `--world-read-only --world-read-run <RUN> …` | Agent 正式只读面 | 趋势与已会签事件字段；**管理者汇总工具默认不可发现** |
| 世界协议观察 | `--world-protocol --world-run <RUN> …` | 运维观察工单和续读事件 | 使用观察类工具 |
| HTTP 快照 | `https://<域名>/MCP` + Bearer；或本机 `analysis_snapshot` | 公网授权工单和本地快照工具 | 工单快照 |

原则：

1. **写与推进**只走受信通道；外部桌面默认只读调用。写与推进回包**不加**协议信封；信封仅包管理者只读 `read_*` / `read_events` / `read_production_trend`。
2. **公开发现、描述、错误**只用制造业务语义；不要依赖种子、夹具名、内部模型字段做 UI。
3. `null` / `gaps` 表示缺证据，**禁止客户端用推断填充分母**。
4. 时间窗一律半开或工具文档声明的边界；最长常见为 **7 日**；结束分钟不超过已提交分钟。
5. AgentPod 用 `world.describe` 发现已接入的命名查询，消费 `world.query` 回包的 `data` 和 `data.time_base`。本指南表格使用既有业务读工具名称，调用时按[统一入口操作表](WORLD_PROTOCOL.md#统一入口的制造运营桌面)选择对应操作 ID。五域读取和班次产能的卡片可带 `analysis_read@1` 说明，用来定位参数、输出和缺证据行为。一项操作不是完整分析，最终可用范围仍由 AgentPod 按授权判断。只读失败按 [只读接入与错误分类](WORLD_PROTOCOL.md#只读接入与错误分类) 处理。服务端不自动重试，拒绝和空集不记为成功。

## 3. 推荐联调拓扑（Mock）

```text
[部署方受信进程]  --world-execute
        ├─ open_scenario / open_from_base → run_id
        └─ advance_to → 提交虚拟分钟
[AgentPod]  mes-world --world-run <run_id> + 桌面开关
        ├─ world.describe → 查询操作与参数
        └─ world.query → 五桌面业务读数
```

构建：

```sh
cargo build --locked --bin mom-mcp
```

创建和推进运行的受信进程使用以下命令。AgentPod 使用[部署示例](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md#3-agentpod-接入统一-mes-世界入口)绑定同一运行和冻结站点。

```sh
target/debug/mom-mcp stdio \
  --db /path/to/runs.sqlite3 \
  --world-execute \
  --production-site SITE-A \
  --production-settings-db /path/to/site-settings.sqlite3 \
  --production-start 2026-01-16T07:00:00Z \
  --world-quality-analysis
```

场景侧建议（注册定义时开启，按桌面需要组合）：

| 开关 / 配置 | 作用 |
| --- | --- |
| `equipment_facts` | 八态、故障维修、换型、健康预警事实 |
| `work_order_stages: true` | 工单阶段事件；开启后才有精益流动/总览工具 |
| `warehouse_plan`（常配合 `warehouse_calendar`） | 仓库可发、齐套、收发存 |
| `analysis_plan` 和/或 `planning_interventions: true` | 交期、准交、急单改期 |
| 质量返工 / 首件相关 manufacturing 配置 | 质量双轨良率与返工汇总 |

行业基线场景可从 W-A（`wa-cnc`）派生注册。具体注册：

```sh
cargo run --locked -- register-scenario --db /path/to/runs.sqlite3 --file /path/to/definition.json
```

## 4. 发现与调用约定

1. `search_tools`：带 `run_id`，可用中文/英文关键词（如「精益」「设备」「quality」「warehouse」「planning」）。
2. `describe_tool`：确认输入 schema、错误码、前置条件。
3. 直接按工具名调用，或经 `call_tool`（执行通道写操作才需要 `authorization_ref`）。
4. 分页：提交首次响应里的游标 / `at_committed_minute` / `at_business_cursor`（以各工具**业务体**为准；有信封时在 `data` 内），**不要混窗**。
5. 未知运行、错站点、越界：统一按不可见 / `RUN_NOT_FOUND` 等稳定码处理，UI 勿据此猜测内部是否存在记录；失败信封顶层含 `code` / `message`。
6. 成功管理者读回包形如 `{ok:true, protocol_version:1, operation, as_of, data, truncated:false}`；`as_of` 为 RFC3339 字符串（不是整数分钟）；消费业务字段时读 `data`。

## 5. 按桌面的工具与拼装建议

### 5.1 设备

| 层级 | 建议 |
| --- | --- |
| L0 | `read_equipment_overview`：站点/产线/工位 groups 的 `efficiency.oee`、故障分钟、未恢复、保养积压、他机故障期间完工 |
| L1 | `read_equipment_state_intervals`：八态甘特与占比 |
| L3 | `read_events`：故障/维修/换型/健康预警（绑定只读仅会签字段） |

UI 注意：缺节拍或产量时 OEE 因子可为 `null`；`unobserved_minutes` 要单列。

### 5.2 质量

启用：`--world-quality-analysis` + 站点。

| 层级 | 建议 |
| --- | --- |
| L0 | `read_quality_overview`：`first_pass_yield`、结案良率、返工 `occupation_minutes` |
| L1 | `read_quality_cohort` 下钻工序/设备/班次；`read_quality_disposition_queue` 待处置 |
| L2 | `read_quality_observation`、`read_batch_impact` |

UI 注意：FPY 与结案分母不同；`REWORK_FACTS_UNAVAILABLE` 表示返工聚合缺口。

### 5.3 仓库

场景需 `warehouse_plan`。

| 层级 | 建议 |
| --- | --- |
| L0 | `read_warehouse_overview`：`summary_by_unit.available`、`blocked_orders`、日历过账计数 |
| L1 | `read_stock_position`、`read_inventory_window`、`read_material_readiness` |
| L2 | `read_inventory_cycle_count` |

UI 注意：可发/覆盖天数缺证据时为 `null`；负库存显式暴露。

### 5.4 计划

| 层级 | 建议 |
| --- | --- |
| L0 | `read_planning_overview`：到期、准交、超期、急单、积压分桶 |
| L1 | `read_planning_orders`（`due` / `overdue` / `urgent` / `start_blocked` / `backlog` / `work_in_process` / …） |
| L2 | `read_planning_changes`：急单、改期、受影响邻居顺位 |

准交口径：截止时已到期为分母（含未完工）；分子为交期内合格完工；无交期不进分母。

**模板壳与实例**：`order_arrival_template`（如 `WO-1`）在未下达、无阶段证据时**不会**出现在 `due` / `overdue` 与对应 bucket；列表与分桶只统计运行实例（`ARRIVAL-*` 等）。不要拿模板号去调 `read_work_order_flow`（会 `WORK_ORDER_NOT_FOUND`）。

推荐链路：`read_planning_orders`（`work_in_process` 或 `backlog` 分页）→ 取行内 `work_order` → `read_work_order_flow`。`backlog.work_in_process` 与 `view=work_in_process` 合计一致。

### 5.5 精益（横切拼装）

场景需 `work_order_stages: true`。

| 工具 | 用途 |
| --- | --- |
| `read_lean_overview` | 等待结构 + 准交瓦片；OEE/可发/覆盖/FPY 在域未拼装时为 `null` 且 `gaps` 标明原因 |
| `read_work_order_flow` | 单工单阶段分钟、未归类、区段列表；入参须为有释放/阶段证据的实例工单 |

外部桌面拼装四象限时：

1. 先调 `read_lean_overview`。
2. 直接使用已开放域的总览瓦片。若 `gaps.oee` 等有值，显示相应证据缺口。
3. 在制和超期旁注使用同一连接的 `read_production_trend`，需要已登记交期和已提交的逐分钟历史。
4. 瓶颈线索：等待结构中的等料/等设备/待检 + 设备 `states` 中的待料/堵塞 + 质量待处置队列长度。
5. 无阶段证据的时间进「未归类」，**不要**改写成某一等待类。
6. 单工单 flow 下钻标识来自计划 `work_in_process` / `backlog` 实例行，**不要**使用场景模板工单号。

## 6. 建议的外部桌面信息架构

与设计文档对齐，避免第一屏做成「仪表盘堆砌」：

| 桌面 | 第一屏（L0） | 下钻 |
| --- | --- | --- |
| 设备 | OEE、故障覆盖、未恢复、保养积压 | 单设备区间甘特与事件 |
| 质量 | FPY、结案、待处置、返工占机 | cohort、观察单、批次影响 |
| 仓库 | 可发、缺料工单数、覆盖告警 | 库位/批次/齐套/流水 |
| 计划 | 到期、准交、超期、急单未清 | 实例订单列表（含在制分页）、变更史、齐套 |
| 精益 | 等待结构、准交、（拼装后）OEE/可发/FPY，旁注 WIP | 单工单 flow（实例 ID）、三域原工具 |

默认分析窗：班次窗与 7 日窗；时区用运行冻结站点设置。

## 7. 当前已知边界（client 必须处理）

| 边界 | 表现 | Client 做法 |
| --- | --- | --- |
| 精益总览的跨域瓦片 | 域未开放或缺证据时，对应瓦片为空且 `gaps` 标明缺口 | 显示缺口 |
| 五桌面命名查询 | `world.describe` 按冻结场景前提和启动开关声明能力 | AgentPod 通过 `mes-world` 调用已开放操作 |
| 阶段事件 | 绑定只读默认不可见 | 流动读 `read_work_order_flow`；事件深潜用控制/`inspect_run` |
| 到达模板工单号 | `WO-1` 等定义壳无释放/阶段证据 | 用 `work_in_process`/`backlog` 里的 `ARRIVAL-*`；模板号会 `WORK_ORDER_NOT_FOUND` |
| 动线空走 / 技能闲置 | 首版不做假数 | 展示「证据覆盖不足」 |
| `read_demand_supply_balance` | 在 `analysis_snapshot` 原型存在；Mock 运行面尚未同名产品化 | 过量线索可暂用仓库可发 + 计划到期对照 |
| HTTP `/MCP` | 首版偏工单快照 | 不要假设等于五桌面 Mock 工具全集 |

## 8. 最小联调检查清单

1. `tools/list` 返回四个 `world.*` 工具。调用 `world.describe` 查看目标桌面操作和可用状态。
2. 打开 run → `advance_to` 若干分钟 → 各 overview 外层 `protocol_version: 1` 且 `data.ok: true`，`data.committed_minute` 一致。
3. 人为缺料：等料分钟或齐套缺口上升；未归类不吞掉等料。
4. 准交分母含到期未完工；无交期单不进分母。
5. `mes-world` 卡片列出 28 项操作，缺少前置配置或开关的桌面操作为 `not_connected`。直接查询这些操作返回 `UNSUPPORTED_CAPABILITY`。
6. 错 `run_id` / 错站点无数据泄露；失败回包含 `protocol_version` 与稳定 `code`。
7. AgentPod 只配置一条 `mes-world`，五个命名总览的 `data.committed_minute` 一致，且按本节各桌面的建议拼装业务卡片。

验收对照（仓库内）：[P25 设备/质量/仓库/计划/精益小节](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/acceptance/P25.md)。

## 9. 服务端拼装里程碑（P25-48/49）

Mock 侧已交付 / 正在合入：

1. **精益拼装**：`read_lean_overview` 在同 run 复用设备/质量/仓库 overview；域就绪则填 OEE / FPY / 可发 / 覆盖并清除对应 `gaps`，否则保留缺口码。
2. **WIP / 瓶颈**：总览返回 `wip`（在制、超期、不可开工）与 `bottleneck`（阶段等待分钟、设备待料/堵塞、开放工单阶段计数；质量开启时含待处置单数）。
3. **计划阶段归因**：`read_planning_orders` 在阶段事实开启时返回 `current_stage`；无业务阻塞码时用阶段证据粗归因。

Client 优先消费总览回包；仅在对应 `gaps.*` 非空时再调域工具补洞。

## 10. 术语速查

| 词 | 含义 |
| --- | --- |
| DES | 离散事件仿真；产出可重放事件与时间边界 |
| Mock MES | 模拟制造执行；投影台账与管理者只读聚合 |
| 受信执行 | 部署方私有的 `--world-execute` 通道 |
| 绑定只读 | 站点+单次运行锁定的 Agent 只读进程 |
| gaps | 显式缺口说明，不是零值 |
| 半开窗 | 常见为 `(from, to]` 或工具 schema 声明的边界 |

---

文档版本与 `master` 上五桌面 MVP（含精益 P25-47/48）对齐。接口变更以仓库 README、世界协议与阶段验收为准。
