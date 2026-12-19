# MOM-MCP 架构设计

开工、评审和部署前阅读[设计宪章](DESIGN_CHARTER.md)。

## AgentPod 对接现状与目标设计

[总控 #491](https://github.com/Grant-Huang/MOM-MCP/issues/491) · [AgentPod 总控 #259](https://github.com/Grant-Huang/AgentPod/issues/259) · [交接与实施顺序](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/IMPLEMENTATION_PLAN.md)

### 当前基线与证据边界

本节是 master 提交 `91fb1aa` 的代码盘点。下表将已有代码、待合入工作和规划分开。实际授权范围以当前连接和直调回执为准。Issue 开放状态不能单独证明功能缺失，PR 提交也不能证明部署通过。

| 层次 | 已有实现与核对入口 | 下一步与验证边界 |
|---|---|---|
| 仿真时钟 | `crates/des/src/lib.rs` 维护 Timeline、规则、游标与事件归档。受信调度经 `src/run_control.rs` 和 `src/scenario.rs` 提交 | 已合入 #455 的定速和跟随路径。核对 #457 的实际部署证据。目标时间、已提交分钟和采集时间分开 |
| 工厂与投影 | `src/simulation.rs`、`src/scenario.rs`、`src/mes.rs` 及各域事实模块实现制造操作、状态和过账 | #459–#462 对应 PR #463–#466，盘点时在审。覆盖模板、模型配置、创建前检查和缺口诊断，不能计入当前基线 |
| 历史预热 | 工作台通过 `scripts/run_workbench_preheat.py` 和 `scripts/run_weekly_des.py` 推进并对账。离线分段路径为 `scripts/run_long_preheat.py` 与 `src/scenario/offline_preheat.rs` | 离线路径限定定时 CNC 配置，拒绝 equipment_facts。分段检查点与可继续运行的快照须分别验证，当前不能承诺任意模型无缝续跑 |
| 制造能力 | `src/mes_world.rs` 与 `src/mes_world/fields.rs` 定义运行卡片 28 项操作，其中基础 10 项包含班次产能，另有五域 18 项 | 设备 2、质量 5、仓库 5、计划及趋势 4、精益 2。18+1 是五域与班次产能的重点验收集。来源、登记、授权、样本覆盖仍会限制实际结果 |
| 消费端 | AgentPod main 盘点基线 `ebb9495` 已有桌面数据确认流程 | 资产中心、可复用组件草稿和自动布局见对方总控。员工授权、历史推荐、Skill、工作流、访谈与桌面均由 AgentPod 管理 |

### 目标架构与职责

1. **仿真建模**。冻结主数据、工艺路线、日历、量测规格、事件规则和版本。随机流按业务对象与用途隔离。新增观察项不得扰动原订单与故障序列。
2. **模拟实验室**。创建前核对依赖，按支持矩阵选择预热方式，先估算容量。用 DES 推进到提交时刻，相关事件、工单、质量与库存投影一致提交。对账后明确是否可续跑。预热、选中查看、对外发布是三个独立动作。
3. **世界接入**。实际部署按业务域绑定唯一权威来源。真实来源无需经过 DES。离线、缺授权、条件不足、合法空集、实测零分开处理。只读请求不推进模拟，不替换真实绑定。控制信息、内部种子和验收真值留在受信侧。
4. **业务读取**。复用现有操作 ID、参数、字段、范围和新鲜度语义。五域读取和班次产能在 v1.2 卡片上用可选的 `analysis_read@1` 记录业务问题、必需参数、输出路径、粒度、证据条件和分页终止。单项读取不是完整分析。扩展前验证旧消费者。严格解析时采用版本协商。发现与直调同授权。
5. **AgentPod**。组合资产和工具形成用户能理解的分析。报告固定当时证据，实时组件刷新时重新校验绑定和有效范围。来源变化清除旧值，禁止将新旧来源拼接。站点生产日与班次遵循来源冻结规则，用户无需选择时区。

### 事件生成与分析的交付对应表

以下是增量目标。能沿用当前事实的项目先交付读取，新增来源未具备时明确降级。每行按“生成事实、查询验证、桌面联调”分别签收。

| 生成任务 | 触发、业务事实与待续状态 | 分析任务及关键反例 |
|---|---|---|
| #486 生产与设备 | 订单、排程版本、换型、缺料等待、故障与修复，保留跨班队列 | #472–#474 验证计划偏差、精益流动和 OEE 损失。计划时间不重复扣减，缺签收不算 OTIF |
| #487 量测与质量 | 完工触发抽样，规格按时点匹配，区分缺陷、待检、处置、返工和独立量具研究 | #475–#477 验证 DPMO、MSA、SPC 与过程能力。无连续值不算 Cpk，量具重复试次不进入良率。原质量桌面的非目标需增量评审 |
| #488 供应与批次 | 采购承诺、分批到货、隔离、放行、拆并批和库存过账 | #478、#479 验证齐套、周转和影响范围。未到货不能领用，缺成本不算金额分类，断链处标记未知 |
| #489 工艺与能源 | 设备状态驱动采样、报警和计量积分。保存上次值、未闭合报警和积分余量 | #480、#481 验证工艺关联和能耗。保留短峰与缺采，父子表不重复累计，无产出不除零 |

### 预热与运行时的设计不变量

- 对同一冻结输入、随机种子和干预序列，比较连续推进到 T+N 与预热至 T、恢复、再推进 N。分别对账业务事件顺序、投影表、未决队列、累计游标和同窗口结果。新运行标识与采集墙钟单列。恢复不能丢失或重复提交 T 时刻事实。
- 预热样本应留下在制品、跨班故障、待检批次及在途采购。运行阶段通过到货、检验、修复和复产闭合。只读查询期间时钟不得前移。跨域比较同时检查时间窗口与一致性凭据。
- 当前 Timeline 有单步 100 个事件、10,080 分钟、同刻预算及 10,000 个驻留事件等限制。完整历史可超过驻留量，需核对分段归档、同刻预算、恢复游标和历史读取。采样稀疏化不得改变业务事件。不能只提高上限。
- 依次验证跨班小样本、7 天分段、60 天预热加 24 小时续跑。最后一项是拟验收目标。记录吞吐、峰值内存、库体积、快照大小和查询时延。资源不足时停在完整提交处，报告水位与续跑条件。

### 跨仓验收与回退

双方锁定候选提交、协议版本、授权范围和业务窗口。先交换成功、合法空集、缺证据、拒绝四类脱敏样例。#470 验证基础读取、换源失效与历史快照，#490 验证扩展事件到分析的链路，AgentPod #271 验证桌面最终体验。三项共享证据，不互等关单。

新增模板、读取契约和发布绑定分别回退。旧模板默认不启用新增规则。无法解释的检查点保留原件并拒绝恢复。恢复发布须由有权部署方显式操作并核对回执，不允许自动改绑。代码合入、隔离模拟通过、授权 HTTP 联调、真实第三方数据验收分别记录。

## 目标与边界

AgentPod 是当前对接平台，可通过只读连接查找工单、观察模拟运行及续读事件。获授权的模拟执行由受信入口处理。ISA-95 Level 3 的生产、库存、质量和维护用于校准场景范围。当前模拟交付通过 mock 业务事件表达 ERP 和设备侧。认证、财务、设备协议、APS 求解及人类操作工作台超出本项目的交付范围。项目介绍页描述能力、场景及调用示例。浏览器验收台属于开发和测试工具，通过业务 MCP 操作隔离的模拟实例。客户端产品入口由 AgentPod 提供。

### 适配器与组件边界

MOM-MCP 对外履行制造运营适配器职责。它维护经过授权的业务域与来源绑定、映射版本、可公开字段、数据新鲜度和错误口径。真实业务记录以外部 MES、ERP 或已审核的第三方 MCP 为准。普通 MCP 工具是通用接入底座，世界能力卡片是懂该扩展的宿主获取业务元数据的入口。 [外部适配设计](EXTERNAL_ADAPTER_DESIGN.md) · [AgentPod v1.2 草案](https://github.com/Grant-Huang/AgentPod/pull/49)
部署方用 `world-adapter --binding mes.json` 固定唯一 MES 来源。连接只持有一个只读处理器，发现和直调共用工具白名单，按来源保留运行分钟、每次观测时刻或授权快照时刻。独立来源命令用于运维核验。

| 组件 | 责任与依赖方向 |
| --- | --- |
| 来源连接与适配 | 对源系统执行受权读取，在适配层统一校验和转换一次。AgentPod 按本厂授权收窄对外能力。来源故障在同一绑定上报告。 |
| DES 与模拟 MES | 独立提供模拟数据、场景、权威仿真时钟和重放。通过业务契约或受权快照供应数据。模拟专用的预热、种子、时钟推进和干预留在受信入口。 |
| 运营看板与验收界面 | 消费只读 MCP 结果或版本化验收快照，展示口径、时间和来源。页面、图表和交互逻辑由呈现端维护。 |

真实适配的启动与读取可独立于 DES 和展示页面进行。DES 的仿真速度、模型参数及看板布局可各自调整，业务协议根据已会签的变化独立演进。不同部署可以显式选择模拟来源或真实来源，既有绑定的来源不可用时按协议报告故障。 [工作台设计](ANALYSIS_WORKBENCH_DESIGN.md)

### 产品职责与部署边界

| 角色 | 页面或入口 | 读取与写入 | 配置权威 | 部署边界 |
| --- | --- | --- | --- | --- |
| 适配器部署方 | MOM-MCP 世界接入、部署配置 | 查看绑定与回执。核准来源范围、选择来源、刷新快照和轮换凭据 | MOM-MCP 部署方保存配置，适配器在发现和调用时施加上限 | 受信部署环境，凭据留在服务端 |
| DES 调试人员 | MOM-MCP 仿真建模、站点设置、受信执行通道 | 调试运行、推进模拟时间、提交预热，按显式配置编辑模拟设置 | MOM-MCP 本地场景、站点设置和已冻结运行 | 工作台仅回环访问，受信工具需显式启用 |
| 内部实验验收人员 | MOM-MCP 模拟实验室、系统管理及五类桌面参考 | 查看验收快照和下钻，在隔离桥上执行测试操作 | MOM-MCP 验收运行与测试数据 | 本机隔离验收，原型角色仅切换浏览器样本 |
| 工厂管理员 | AgentPod 工厂管理及员工授权 | 注册已批准连接，启用操作，分配和撤销员工权限 | AgentPod 保存本厂启用、身份及授权，授权可收窄至适配器上限 | 正式客户端的管理面 |
| 员工 | AgentPod 员工桌面与 AI 分析 | 消费经批准的业务操作与数据，写入须由业务工具及来源授权 | AgentPod 按员工身份限制，MOM-MCP 和来源系统校验各自授权 | 正式员工产品，经批准的 MCP 连接访问 |

本机系统概览引导进入世界接入、仿真建模和模拟实验室。系统管理保留高级验收和探针，帮助提供操作说明。 [页面映射与验收](ANALYSIS_WORKBENCH_DESIGN.md#工作空间导航)

正式调用取来源权限、适配器绑定和 AgentPod 授权的交集。普通 MCP 客户端只能发现并调用绑定所列的业务工具。仿真控制和设置写入口留在受信通道。五类桌面的样本及已验证操作见[桌面核对与菜单走查](ANALYSIS_WORKBENCH_DESIGN.md#桌面核对与菜单走查)。AgentPod 的桌面设计态、运行态和身份范围参见其[桌面架构原则](https://github.com/Grant-Huang/AgentPod/blob/master/docs/DESKTOP_ARCHITECTURE_PRINCIPLES.md)。

### 双主轴与适用范围

1. **模拟制造运营测试。** 模拟部署使用 MOM-MCP 提供的 Mock MES。DES 按模型规则生成制造运营事件并持有 run 的权威时钟，Mock MES 将已交付事件投影为业务状态，通过 MCP 提供查询、动作和结果复查。
   本机实验编排拥有实验、任务分组、冻结输入与归档状态。工作进程通过受信控制入口推进并保存快照，Web 在对账后签收。站点管理拥有已发布设置，独立样例和站点版本由实验员显式选择。 [实验室生命周期](ANALYSIS_WORKBENCH_DESIGN.md#模拟实验室)
2. **异构系统通用连接与本体对齐。** 为 AgentPod 与其他 MCP 客户端接入外部 MES、ERP、CRM，定义可复用的能力发现、调用及业务语义映射边界。源系统保留其业务记录的权威性。共享语义应保留来源、业务对象关系和无法等价映射的差异。连接器归属、接口和共享语义契约见 [外部系统只读适配设计](EXTERNAL_ADAPTER_DESIGN.md)，新的共享契约按接口会签确定。

本次范围审查依据项目方明确的双主轴目标。当前 P8/P9 公共 MES 交付继续用模拟事件和回执表达外部系统。双线阶段与联合审查见 [实施计划](IMPLEMENTATION_PLAN.md#双主轴路线与准出)。

### 分析工作台与平台接入

分析工作台以运营问题组织已实现的模拟、分析快照及真实来源验收读数。当前原型用于验证信息呈现与下钻，生产工作台仍按上述交付边界执行。MOM-MCP 管理来源绑定、只读服务和业务口径，AgentPod 在自身管理入口注册世界协议或分析 MCP，并管理调用身份及工具授权。工作台展示能力和接入状态。 [工作台设计及原型](ANALYSIS_WORKBENCH_DESIGN.md)

### 模拟主线的交付边界

模拟主线维护公开 MCP 业务契约、场景与 run 隔离、共享时钟、业务状态和证据。模拟的外部回执属于该 run。接入端负责外部连接选择与异常处理，MOM-MCP 的公开业务工具只处理调用中指定的模拟 run。接入线可以复用业务术语、契约和验收样本。路由、外部认证、来源映射及外部写入由接入线独立签收。

### 两条主线的接口边界

在历史 AgentDeck 兼容方案中，AgentDeck 负责调用身份、站点与世界绑定、模式选择、公开能力声明和访问控制。既有接口字段 `tenant_id` 在单人部署中取固定值。绑定、能力、Observe／Execute 数据结构和公开错误统一以 [World Adapter](https://github.com/Grant-Huang/multi-agent-conv-mvp/blob/bb7c474c9b7e19144e5dacb913ce4dd3a1979804/docs/mom/WORLD_ADAPTER.md) 为准。外部 Adapter 执行已绑定来源的读取和语义投影。连接器处理各来源的传输、凭据和字段差异，业务事实可追溯到源系统。本体定义对象身份、关系、状态、单位和版本。各来源实际支持的查询、动作与核验能力分别声明。首期宿主路径为 Observe，独立 MCP 客户端的首期范围在接口联审时确认。

在该历史方案里，Mock MES 是模拟的源系统，其工单、库存、质量和谱系台账归属于指定 run。DES 持有该 run 的权威时间并产生业务事件。AgentDeck 的 MOM 负责案例、方案、审批和动作记录，产品通过 World Adapter 读写 Mock MES。两仓的职责、调用链与准出顺序见 [对齐设计](https://github.com/Grant-Huang/multi-agent-conv-mvp/blob/bb7c474c9b7e19144e5dacb913ce4dd3a1979804/docs/mom/MOM_MCP_ALIGNMENT.md)。种子、时钟控制、故障注入和评测证据保留在受信控制面。显式配置的外部来源失效时返回可诊断错误，模拟路径保持独立。

短期验收后评审两线共有的对象引用、来源、版本、能力和错误语义，记录兼容影响及待决差异。中期末段用工单读取作为首个对接切片，先复用已证实一致的语义，再按业务证据扩大范围。

### 设计缺口

| 缺口 | 待定设计与评审问题 |
|---|---|
| 运行模式与路由 | 明确 AgentDeck、MOM-MCP 和连接器的职责、连接选择与生命周期。没有指定外部系统与已指定但不可用是不同状态。后者应显式报告故障，避免悄然把真实业务请求路由到模拟系统。 |
| 外部连接契约 | 明确能力发现、接口版本、认证与权限、错误映射、分页和事件游标。首期从只读链路验证可复用性。写入启用前另行定义幂等、审计、部分成功及恢复。 |
| 本体与映射契约 | 明确工单等核心对象的源标识、对象关系、状态、单位、来源和版本。定义缺失、歧义、不支持及语义冲突的结构化反馈和映射演进策略。 |
| 共享契约与隔离 | 明确两种运行模式可共享的业务意图和响应语义、仅对仿真有效的控制入口，以及连接器诊断与评测数据的可见性。验证接口变更对既有 run、工具和重放的影响。 |
| 默认模拟路径的验收 | 现有接入、DES 和行业用例分别覆盖关键组件。补一条从未指定外部系统、DES 发出事件，到 AgentDeck 处置并复查的串联证据。 |

设计来源包括 Carbon 的搜索与业务命令、qcadoo 的显式状态及记录纠正、OpenMES 的工单快照、WebErpMesv2 的序列号追溯。旧版宿主的 `an-des` 已有标签随机流、CNC 推演和重放，`an-des-mcp` 已有 stdio 入口。当前 `Pattern::Script` 固定报警时刻，适合旧场景回归。新场景的时间通过规则和随机流生成。现有 DES 基线为 `Grant-Huang/multi-agent-conv-mvp@e0a21d3`。

- [Carbon MCP](https://github.com/crbnos/carbon/tree/2f5b652498539be79372635666f1ccc45f5cb601/packages/ee/src/mcp)
- [qcadoo MES](https://github.com/qcadoo/mes/tree/625afad7a8adaaa65b5b8b7bd7867af21aafc960/mes-plugins)
- [OpenMES 工单快照](https://github.com/Mes-Open/OpenMes/blob/faccc52a543382922aa8b7d9d79b89e6a30b28d3/backend/app/Services/WorkOrder/WorkOrderSnapshotService.php)
- [WebErpMesv2 追溯](https://github.com/SMEWebify/WebErpMesv2/blob/8fa6c05452ce5a5e3d0bf68ef1592446c1858a54/app/Http/Controllers/ProductionTraceController.php)
- [旧版宿主 DES 接口（设计参考）](https://github.com/Grant-Huang/multi-agent-conv-mvp/blob/e0a21d3/crates/des/src/lib.rs)

## 技术栈

MOM-MCP 运行端采用全 Rust。使用 Cargo workspace、固定工具链和 `Cargo.lock`，按需拆分 MCP 服务、制造业务与持久化、DES 内核和模型包。MCP 使用 Rust SDK `rmcp`，共享数据契约使用 Serde，业务数据持久化使用 SQLite。验收环境使用 Axum 提供静态页面与测试专用 HTTP 桥，浏览器通过该桥调用 Rust MCP。静态页面使用 HTML、CSS 和必要的浏览器脚本，Playwright 使用 Node.js 测试工具链，二者均不参与生产后端运行。

P0 的维护入口为 Rust 接入探针。迁移以既有 Python 探针的发现、结构化回包和写入行为为对照，并单独验证了重连恢复。DES 在同一 Rust 依赖图内复用，通过清晰的服务接口隔离内核和模型，保持将来独立发布的能力。共享时钟由 Rust DES 服务端持有，每个 run 保持单一权威时钟。P0 以 stdio 验证 AgentNexus 系列 接入，跨独立宿主的共享部署待有具体需求时设计。

## 调用关系

产品接入目标如下。现有直挂 MCP 的测试入口仍用于本仓验收。

```mermaid
flowchart TD
  A[AgentDeck] --> W[World Adapter]
  W -->|读取与已批准的执行| M[MOM-MCP · Mock MES]
  E[评测或场景开发客户端] -->|提供场景规则与运行控制| M
  M -->|注册场景并提交业务干预| D[DES 服务端]
  D --> C[每个 run 的权威虚拟时钟与事件队列]
  D --> P[服务端版本化模型包]
  D -->|按游标交付可见事件| M
  M --> B[工单、库存、质量以及谱系状态]
```

MOM-MCP 是 DES 的客户端，随项目交付的行业示例也用与外部客户端一致的场景 schema。DES 服务持有每个 run 的权威时钟。MOM-MCP 投影只保留 DES 确认的时间和游标用于一致性查询。一个 run 内所有 Agent、设备、工序和模型共享此时钟。不同 run 独立推进。控制调用可以等待下一事件，或声明最多处理多少事件、最多运行多长的虚拟时长。读取时钟、读取业务数据以及真实时间流逝均不推进仿真。

## MCP 与运行实例

| 工具 | 契约 |
|---|---|
| `list_scenarios` | 返回场景版本、简介、可用能力和参数 schema，省略评测标准答案和未来观测 |
| `open_scenario` | Agent 选择已发布的场景标识和版本，获得 `run_id`、版本和已提交游标。种子和仿真预算由评测控制端配置 |
| `get_run` / `close_run` | 查询运行状态并结束自己的实例。多个 Agent 可由宿主显式共享同一实例 |
| `read_events` | 按 run 和事件游标读取服务端已交付的业务事件。读取不推进共享时钟 |
| `search_tools` | 按 `run_id`、查询词、业务域及读写属性检索。使用同义词、对象字段和稳定的排序，返回工具名和摘要 |
| `describe_tool` | 返回输入输出 schema、前置条件、副作用、错误码和可见性 |
| `call_tool` | 传入 `run_id`、工具名和参数。写工具传幂等键，受并发影响的业务对象使用预期版本 |

跨工具切换通过传入目标 `run_id` 完成。工具列表、描述和调用共用注册表，执行时再次验证 run 与场景能力。

AgentPod 经 `world-adapter --binding mes.json` 注册部署方选择的单一 MES 连接。ERP 单独注册，接入流程见[世界协议](WORLD_PROTOCOL.md#接入模式)。

- 历史 AgentDeck 网关由其服务端启动。兼容读端使用 `stdio --world-read-only`，仅发现读取工具，直呼业务写工具或运行生命周期工具返回 `ACCESS_DENIED`。
- 服务端独占 `stdio --world-execute` 的进程和 stdio 通道，并持有相同 run 数据库。World Adapter 校验案例卡批准后，通过 `call_tool` 的顶层 `authorization_ref` 传入宿主签发的批准关联，业务参数内仍使用 `idempotency_key`。批准关联为 1–256 字节的非空文本，禁止首尾空白和控制字符。写入成功回执带原值。同一 run 和幂等键须沿用原批准关联，发生冲突时返回 `IDEMPOTENCY_CONFLICT`。回执查询与生产读取使用既有业务投影。
- 受信执行进程还提供 `advance_to`，请求为 `run_id` 和正整数 `target_minute`。打开运行后首个目标为 1，此后每次推进到下一分钟。推进事务保存已到期事件、业务投影和回执。成功返回 `committed_minute`、`event_cursor`、`business_cursor` 及 `run_id`。同一运行和目标分钟重送时返回原回执。跳步和未记录的旧分钟返回 `TARGET_MINUTE_CONFLICT`。分钟受运行上限阻断时整笔回滚。宿主调度和事件提交见 [World Adapter](https://github.com/Grant-Huang/multi-agent-conv-mvp/blob/master/docs/mom/WORLD_ADAPTER.md#465-每一分钟的提交单元与节拍)。
- 默认可继续由宿主直接 `advance_to`。按需可用 `set_run_pace` / `set_run_follow` 启用定速或真实跟随，用 `tick_run_control` 在命令预算内把目标落到既有 `advance_to`，并用 `read_run_control_status` 读取版本化状态。调度状态写入运行库；读取、墙钟与播放不提交事实。细则见 [运行控制模式](WORLD_PROTOCOL.md#运行控制模式定速与跟随)。
- 受信执行进程用 `save_snapshot` 保存当前预热状态。宿主发送 `run_id`、三个 `expected_*` 水位和 `idempotency_key`。来源在同一事务核对分钟、事件游标和业务游标，写入冻结定义与设置、DES 热状态、业务表及快照回执。回执返回 `snapshot_id`、原运行、三个水位和工厂指纹。相同请求重送优先返回原回执。同键不同水位返回 `IDEMPOTENCY_CONFLICT`，新请求水位不符返回 `SNAPSHOT_WATERMARK_CONFLICT`，由宿主映射为 `PRECONDITION_FAILED`。历史批准、业务写入回执及分钟推进回执继续归原运行。 [会签 #785](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/785)
- 受信宿主用 `open_from_snapshot`，发送 `snapshot_id` 与 `idempotency_key` 创建新运行。回复新 `run_id`、原 `snapshot_id`、冻结的三个水位和指纹。来源仅接受同一站点作用域中的快照，校验保存格式、当前登记定义及冻结指纹，再在一个事务恢复 DES、冻结设置、业务表及新运行回执。站点内同键重送返回首次新运行回执，同键换快照返回 `IDEMPOTENCY_CONFLICT`。新运行从冻结分钟的下一分钟继续，原快照可再用新键复用。旧批准、业务和分钟回执继续归原运行。回到预热快照由宿主调用同一入口。趋势仍由 SW-02 跟踪。 [#759](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/759)
- 回到基础数据用受信 `open_from_base`，发送原 `run_id`、`idempotency_key` 与可选 `seed`。来源沿用原场景版本与冻结设置，默认沿用原种子，创建从零分钟开始的独立运行。回执含新 `run_id`、`source_run_id`、零值的三个水位和场景指纹。同站点内用相同原运行和有效种子重送返回首次回执，改原运行或有效种子返回 `IDEMPOTENCY_CONFLICT`。旧运行和历史回执可继续审计。原运行须属于宿主当前站点。只读端无发现及直接调用权限。 [重置会签 #774](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/774)
- 受信 `read_production_trend` 以 `run_id`、独占下界 `after_minute` 和可选 `limit` 读取已提交分钟，默认与上限均为 1,000 点。回执包含 `committed_minute`、`next_after_minute`、`has_more` 和 `trend.series[]`。`good_output_cum` 按带成品批次的合格检验事件累计件数。自动检验与入库和该业务事件在同一事务提交。缺少自动检验或逐分钟运行记录的场景返回 `TREND_UNAVAILABLE`。快照恢复携带已提交历史，基础重置从空序列开始。有冻结分析计划时另见在制与超期序列。 [#759](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/759) · [#257](https://github.com/Grant-Huang/MOM-MCP/issues/257)
- 宿主在核验登录员工和世界访问权后，可用 `stdio --world-read-only --world-read-run <run_id> --production-site <site> --production-settings-db <path>` 启动单运行只读进程。启动时校验运行被冻结到指定站点；随后该进程只接受绑定运行的请求。未知或越界运行按不可见处理。省略 `--world-read-run` 时保持原只读入口行为，生产趋势仍不出现。该参数由宿主设置。
- 已绑定的只读进程可枚举和直接调用 `read_production_trend`，也可通过 `search_tools`、`describe_tool` 和 `call_tool` 使用同一工具。通过 `call_tool` 调用时，运行编号取外层，业务参数只传 `after_minute` 和可选 `limit`。序列含累计合格产出 `good_output_cum`。当运行冻结了 `analysis_plan` 时，同一分页再附带 `wip_order_count`、`overdue_open_order_count` 与 `missing_due_order_count`（缺交期在制，不当作超期零值）。点值为已提交分钟末快照；生命周期证据不足时对应点为 `null`。设备状态时间线仍由状态区间读取覆盖。世界时钟由只读 `get_run.clock` 提供，已提交的趋势分钟由 `committed_minute` 提供。调速比例由宿主调度，当前趋势工具不返回该值。 [权限会签](https://github.com/Grant-Huang/MOM-MCP/issues/251) · [#323 字段](https://github.com/Grant-Huang/MOM-MCP/issues/323) · [P25-25/46 验收](acceptance/P25.md#有运行绑定的只读生产趋势)
- 同种子的独立运行、指纹核对和只读连接的完整步骤见 [W-A 宿主启动说明](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/WA_HOST_STARTUP.md)。
- 进程分离由宿主管理。受信通道、运行库和隔离工具入口由宿主限制访问。正式 Agent 经 World Adapter 使用该世界。隔离测试以 `stdio --scenario-tools` 启动，按需加 `--control-tools` 使用评测数据及控制工具。 [写入边界任务](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/683)

MCP 初期验证 stdio 链路。场景注册、时间推进、评测取证使用独立于 Agent 工具面的控制入口。细粒度业务角色与审批的模拟是后续契约设计项。测试进程从隔离的控制接口读取答案和未来轨迹。可预期的业务拒绝使用结构化结果，包含稳定错误码、相关对象、是否可重试及可公开的阻塞原因。MCP 协议工具错误由 AgentNexus 系列 统一映射为宿主错误。

受信执行入口的 `open_scenario` 和 `get_run` 返回 `scenario_fingerprint`，格式为 `factory-v1:sha256:<小写十六进制>`。摘要覆盖不可变场景内容、模型及其版本、解析默认值后的模型参数和该 run 冻结的 MES 设置。场景标识、场景版本和标题保留在各自元数据内。运行种子、起始时间与运行或快照 ID 不参与计算。对象键按名字排序，数组保留顺序。新 run 在打开事务中保存指纹，旧 run 可按已固定的定义和设置重建指纹，无法重建时省略该字段。正式只读入口省略该字段。见 [指纹与快照会签](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/774)。

宿主在发布只读绑定前，从受信 `open_scenario` 或 `open_from_base` 回执读取指纹。检查已有运行时，调用受信 `get_run(run_id)`。宿主比对已配置的期望指纹，一致才记录「已对齐」并发布绑定。不同则停止发布，诊断中记录脱敏的期望和实际摘要。摘要能证明内容有差异，定位差异需核对配置证据。旧运行没有保存的指纹且无法重建时，受信回包省略字段，宿主记录「指纹缺失」。首个里程碑使用新运行，缺失应作为异常提示，留在发布绑定之前。宿主侧提示与发布行为见 AgentDeck 工单 03 的历史验收。 [会签 #255](https://github.com/Grant-Huang/MOM-MCP/issues/255) · [MOM-MCP 工厂指纹验收](acceptance/P25.md#工厂指纹)

## 场景输入、模型与随机时间

SW-02 的来源侧候选细设见 [模拟运行指纹、预热快照与重置设计](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/SIM_RUN_CHECKPOINT_DESIGN.md)。

- **场景定义**由客户端提交。包含 schema 版本、场景 ID 与版本、初始工厂数据、模型包及其参数、外生事件规则和场景能力。工艺时长、故障率、到达率和响应延迟以规则或分布参数描述。拒绝外部事件的绝对发生时刻、预排事件表和可执行代码。
- **生产流拓扑**由受信场景注册命令接收。可选的 `production_flow` 包含 `workshops`、`lines`、`work_centers`、`buffers`、`devices` 和 `links`。产线为同车间工位的可选分组。多个设备可挂在同一工位，缓冲区带正整数容量。方向连接用工位或缓冲区的标识做端点，支持同线串行、并线和线间串接。工位与缓冲区共用端点标识空间。注册时校验引用及重复项，打开运行时核对绑定站点的冻结设置是否包含图中的全部工位。图参与工厂指纹，正式只读视图省略该字段。路线编辑、发布及下达选择校验工位归属，工序顺序仍由路线前置关系定义。派工在现有写入事务提交前检查目标工位，图外工位返回 `WORK_CENTER_UNAVAILABLE`。 [SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **截断正态延时**使用 `truncated_normal`，参数为 `mean_minutes`、`standard_deviation_minutes` 和 `min_minutes`。三个参数为正且有限，沿用延时参数上限，最小值不得高于均值。下界取配置最小值和均值减三倍标准差的较大者，低于下界的样本重抽，然后向上取整到分钟。每次尝试从该事件的命名流取两个数，流的计数会随运行保存。64 次抽样尝试预算耗尽时返回 `DELAY_SAMPLE_LIMIT`，该推进不提交。既有指数和均匀延时使用原随机流规则。
- **工单到达**由 CNC 生产流场景选择启用。受信定义指定已有工单作为 `order_arrival_template`，并配置唯一的 `work_order_arrival` 事件规则。每个新提交的到达事件创建一张待下达工单，工单编号及需求引用以该运行的事件游标派生。启用时 `ARRIVAL-` 工单编号前缀留作自动分配。工单与事件、游标和推进回执在同一事务提交，正式读工具可直接查询工单。 [SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **逐台设备派工**沿用受信派工命令的工作中心输入。配置设备的 CNC 工位按设备编号选择首台空闲设备，写入同一事务的工序分配和派工台账。设备在工序已派工、运行或暂停时保持占用。报工冲销恢复原设备时，核对该设备未被其他工单占用。只有工位记录的早期运行和没有设备配置的工位按工位占用继续处理。派工保留缺料等门槛，缺料工单不取得设备。 [SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **到达工单自动开工**由支持标准发料的 CNC 场景设置 `manufacturing.auto_start_arrivals` 启用。每个受信提交分钟在到单、到料及设备事件投影之后，按优先级和到达序号处理待下达订单，检查批次质量、有效工位、班次和设备容量。下达、派工、发料、开工在同一事务写入，台账标记分钟及来源到达游标。已发料但未报工的数量占用原料，并与经批准的人工执行共用库存门槛。缺料订单保留待下达状态并在后续分钟重试。 [SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **加工工序报工与完工**由 CNC 场景设置 `manufacturing.machining_duration_minutes` 启用，首期对自动开工的加工工序使用固定工时。从开工后的第一个提交分钟开始计时。每分钟投影设备和物料状态后，处于运行状态、资源在班且未被设备和质量门禁阻塞的工序推进一分钟。到时补报剩余数量、扣料、结束工序并释放设备，然后为等待工单派工。一分钟内的完工共用一条 DES 事件，业务台账关联该事件游标，推进命令记录事件内容以便重放。[SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **加工至装配交接**由标准 CNC 场景配置 `manufacturing.assembly_duration_minutes`。自动加工的工单完成前置工序后，按优先级和到达序号等待冻结路线上的装配资源。每分钟先完成到期工序，再为待装配与待加工工单派工。装配按有效工时报工，不再扣减机加工原料，并按分钟汇总为 `assembly_operations_completed`。装配完工后检验就绪。含在制品移库或涂覆门禁的场景继续使用其已有业务流程。 [SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **自动检验与成品入库**通过标准 CNC 场景的 `manufacturing.automatic_inspection` 启用。装配完成的工单等待冻结路线上的检验设备，班次、设备和质量门禁允许时累计 `duration_minutes`。样例可用 `reject_every` 使第 N 次及其倍数次自动检验判为不合格，以验证质量阻塞。合格工单同一提交确认完工，按冻结的 `item_id`、`revision` 和 `location` 登记包含实际加工序列号的成品批次。不合格工单保留质量阻塞。分钟事件用 `inspection_operations_completed` 汇总结果和合格批次，库存流水与工单和事件游标可对账。 [SW-01](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/758)
- **运行配置**包含种子、相对运行时长、事件预算等允许的覆盖项。DES 确定本次运行的时间原点和所用参数，并记录规范化输入的摘要。业务日历或班次是规则的一部分。
- **DES 内核**拥有事件队列、虚拟时钟、标签随机流、稳定排序、取消重排和日志重放。模型提出候选事件及其延迟、风险或触发条件，由内核抽样并安排。使用整数虚拟时间，明确量化舍入及同刻顺序，以稳定序号消除歧义。拒绝过去事件，限制同刻循环和总步数。
- **服务端模型包**提供版本、参数 schema、初始化、事件处理、干预及可公开观测映射。第一版可用编译期链接、服务端启动时注册，运行时按 ID 和版本实例化。CNC 磨损、刀具、振动、尺寸及阈值均归 CNC 模型包。该包可以申请定期采样事件。跨行业模型通过同一接口加载。
- **干预与重放**在服务端当前时间接受动作，完成时间按条件重新安排。例如维修完成后磨损下降，原故障候选取消。事件日志记录场景、模型和引擎版本、种子、有效参数、控制命令、业务干预及其接收顺序。游标已覆盖的历史固定，同刻的新事件取得更大的序号。对照运行使用独立标签随机流，避免改变一种扰动就打乱所有随机源。

## 数据与一致性

主数据用小型、可读的行业夹具，包含物料版本、BOM、路线、设备、库存批次及检验规格。场景打开时校验引用、单位、数量、序列号和资源约束。工单下达后固化实际使用的工艺版本。初始数据与已处理事件共同决定查询结果。DES 生成订单到达、停机、质检读数和召回等事实，MES 动作形成新的业务事件。谱系记录投入批次、产出批次或序列号及工序执行之间的关系，时间线从同源事件投影。

工单、工序和质量冻结分别管理状态。示例工序流为待派工 → 就绪 → 执行 → 完工。前序未完工、设备不可用、物料隔离或数量不足时返回可解释的拒绝。报工事务写入实绩、消耗、产出、谱系和审计事件，失败时整体回滚。纠正通过关联原记录的冲销或补正完成。每个 run 的命令串行受理，幂等键按运行与调用范围存储。

首版建议用 SQLite 带事务地写业务状态、输入游标、幂等结果和待传的模型干预。跨进程时使用稳定事件 ID、连续游标与幂等干预 ID 重试。若业务动作需 DES 受理才生效，先返回待处理状态，收到确认后更新为已生效。读取投影返回已应用的游标。推进或成功动作须等到所承诺的状态可见，或明确返回待追平状态。服务崩溃后的恢复以已提交的运行记录和版本化重放为依据，重复事件不能再次扣料或创建工单。

## 公共 MES 扩展

场景能力由行业、履约策略和车间工艺共同配置。公开 MCP 使用共享的制造语义；公共库存、质量、投入产出和谱系覆盖跨车间流转，钣金排样、涂装参数等由工艺包承载。WMS/QMS 的制造相关动作按是否影响开工、物料可用、放行或追溯来裁决，外部系统通过可验证业务事件与回执表达。公开查询、工具描述、调用结果及错误须验证控制面隔离。 [公共设计](COMMON_MES_DESIGN.md) · [工具分层](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/MCP_LAYERING_REVIEW.md) · [参考附件](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/README.md)

## 扩展与发布

Rust 内核、服务与行业模型包使用独立依赖边界。后续 DES 能力在 MOM-MCP 的 `mom-des` 演进。旧版宿主的 `crates/des` 和 `an-des-mcp` 冻结为 M2 回归基线。先经 World Adapter 接入 `mom-des` 并完成同场景轨迹对比，再评审基线退役。 [D-53](https://github.com/Grant-Huang/multi-agent-conv-mvp/blob/bb7c474c9b7e19144e5dacb913ce4dd3a1979804/docs/decisions/2026-12-04-mom-mcp-alignment.md)

至少在 CNC 与 SMT 同用新接口、且模型注册无需更新内核后，评估拆仓或发布独立版本。拆仓时固定模型与运行协议的版本矩阵，并为既有记录保留重放途径。验收与实施依赖见 [实施计划](IMPLEMENTATION_PLAN.md)。


### P2 运行边界

MOM-MCP 在 SQLite 事务内保存每个 run 的 DES 队列、当前时钟、可见事件及控制命令。跨 stdio 进程访问同一数据库和 run ID 时，共用这份状态。控制入口使用显式启动开关，普通客户端只能读取已交付事件。公开事件游标 `event_cursor` 与 P1 工具的业务游标独立。

Cargo workspace 包含通用 `mom-des`、`mom-model-cnc` 和 `mom-model-fixture`。CNC 模型提供模拟磨损和观测值，模型注册表按 ID 与版本加载。旧 DES 入口及既有完整固定剧本继续在 AgentNexus 系列 上独立运行，由同一验收门槛复跑。

## 来源职责与作用域绑定

同一业务域同一时刻只有一个权威来源：部署方经受信启动配置绑定站点与运行，世界服务负责来源身份、业务语义与作用域校验，AgentPod 通过统一协议只读消费，不自行选择运行或数据源。据此：

- 事件游标绑定当前连接的运行与数据源，作用域不符一律按过期拒绝，服务端直接校验（不依赖宿主本地缓存）。
- 来源不具备的操作在能力卡片上以 `not_connected` 如实呈现；缺失、不可用与真实零值可区分，全局统计不得冒充筛选结果。
- 分页终止以续页字段缺省为准，体积截断单独标记；运行推进改变水位后需要重读。
