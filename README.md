# MOM-MCP

MOM-MCP 对外定位为制造运营适配器。它把 MES（制造执行系统）、ERP（企业资源计划）和经审核的第三方 MCP 来源映射为一致的业务能力，并保留来源、权限、时间窗和证据。客户可通过普通 MCP 工具接入。支持 v1.2 的客户端可读取默认提供的世界能力卡片，发现连接上已启用的工单业务能力。 [架构设计](docs/DESIGN.md#适配器与组件边界) · [三源分析覆盖](docs/acceptance/NATIVE_ANALYSIS_READS.md)

DES（离散事件仿真）与模拟 MES 提供独立的模拟来源和验收数据，覆盖数控加工、表面贴装、按单装配、钣金和线束。看板与验收界面通过只读业务结果或已验收快照展示。 [制造能力边界](docs/MES_SCOPE.md) · [世界能力卡片 v1.2 改造方案](docs/WORLD_PROTOCOL.md#v12-命名查询改造方案)

## 启动工作台和 MCP

在仓库根目录运行，先准备部署方核准的业务快照和权限为 `0600` 的集成令牌文件。

```sh
cargo build --locked --bin mom-mcp --example analysis_snapshot
python3 scripts/start_mom_mcp.py \
  --snapshot /srv/mom-mcp/approved-snapshot.json \
  --token-file /run/secrets/mom-mcp-integration \
  --mcp-host mom.example.com
```

- 工作台默认在 `http://127.0.0.1:4173/`，左栏「关于」打开 `/about`。预热目录和执行脚本自动配置，可用 `--preheat-dir` 和 `--preheat-worker` 覆盖。
- 在 HTTPS 反向代理上将 `/mcp` 和 `/MCP` 转发至 `127.0.0.1:4181`。将示例域名替换为实际域名，然后在 AgentPod 填写 `https://<部署域名>/mcp` 和集成令牌。工作台和预热控制留在本机。 [HTTPS 代理配置](docs/acceptance/REMOTE_MCP.md#启动与发布)
- 只启动本机工作台时，运行 `cargo run --locked -- web --db probe.sqlite3`。默认预热目录为 `probe.sqlite3.preheat`，脚本为 `scripts/run_workbench_preheat.py`。 [预热依赖与验收](docs/acceptance/MOCK_PREHEAT_WORKBENCH.md)

## 外部系统接入

**接入路径为 `/MCP`，小写 `/mcp` 也可使用。** 这是采用 Streamable HTTP 的只读 MCP（模型上下文协议）端点。本地验收已通过，外部 HTTPS 域名和部署目标尚未配置。

部署后，外部客户端使用实际的 `https://<部署域名>/MCP`，每次请求携带 `Authorization: Bearer <集成令牌>`。连接初始化后调用 `tools/list` 查看工具。首版从一份已授权的快照中提供两项读取：

1. 用 `find_work_order` 按完整工单号查找，例如 `WO-123`。
2. 用返回的 `reference` 调用 `read_work_order_delay`，查看制造交期、实际完工、超期时长、已记录停工及来源。停工是核查线索，根因需有独立证据。

快速验证连接和权限边界：

```sh
cargo build --locked --example analysis_snapshot
node scripts/check-remote-mcp.mjs
```

手动联调时，可在仓库根目录用脱敏 OpenMES 示例快照启动本机端点：

```sh
mom_mcp_token_file="$(mktemp)"
trap 'rm -f "$mom_mcp_token_file"' EXIT
openssl rand -hex 32 > "$mom_mcp_token_file"
target/debug/examples/analysis_snapshot fixtures/work-order-delay-demo.json \
  --http-listen 127.0.0.1:4181 --http-token-file "$mom_mcp_token_file"
```

将客户端的服务地址填为 `http://127.0.0.1:4181/MCP`，令牌从该临时文件取得。外部部署使用预先授权的业务快照、独立集成令牌和 HTTPS 反向代理。 [部署和验收说明](docs/acceptance/REMOTE_MCP.md) · [工单迟交原型与复跑](docs/acceptance/WORK_ORDER_DELAY.md)

远程 `/MCP`、`/mcp` 和 `--work-order-assistant` 工单连接默认开启 v1.2 能力卡片。联合启动和独立快照服务都支持加 `--no-world-card-v1-2`，此时工单连接只发布普通工具。标准输入输出的通用分析连接提供原有分析工具，如需切换为工单卡片通道，显式加 `--world-card-v1-2`。客户端调用 `world.describe` 读取能力，再用 `world.query` 依次执行 `mes.work_order.find` 和 `mes.work_order.read_delay`。两次查询都返回业务快照的观测时点。候选已在 MOM-MCP 侧验证，AgentPod 实际接入仍待联调。 [请求样例和错误码](docs/WORLD_PROTOCOL.md#v12-命名查询改造方案)

## 部署环境待验收

以下项目交由部署 Agent 在获授权的目标环境复跑。本地已验证回环连接、模拟预热和协议回归。部署签收使用实际发布地址、真实来源版本和受限身份，按下表逐项记录。

| 核查项 | 部署 Agent 的操作与通过条件 |
| --- | --- |
| **D1 外网 HTTPS 与代理边界** | 从 AgentPod 所在网络用实际域名访问 `/mcp` 和 `/MCP`，证书可校验。正确令牌可初始化、列工具和读工单，缺失或错误令牌返回 401。确认代理只转发这两个路径，公开域名上的工作台、预热控制和内部文档不可访问，响应为 403 或 404。 [代理配置与验收](docs/acceptance/REMOTE_MCP.md) |
| **D2 AgentPod 实际工单闭环** | 在目标 AgentPod 注册连接，从设置页核对来源标签、实例、版本与授权范围。用员工会话提问一张已知迟交工单，验证能力发现、按号查找、使用返回引用读回证据、显示其来源和观测时间，并和普通只读工具对照。用获批的替换实例或升级快照验证来源变化提示；切换来源或会话后，旧引用应被拒绝。 [世界协议](docs/WORLD_PROTOCOL.md) |
| **D3 员工授权、撤权与快照替换** | 准备两个范围不同的真实只读身份及各自的授权快照、令牌和样本。两人分别能读回本范围工单，已知范围外与不存在都返回不可见。按部署流程撤权后，验证旧凭据、旧快照和客户端缓存不再提供已撤回范围。记录实际撤权路径及生效时间。 [工单权限验收](docs/acceptance/WORK_ORDER_DELAY.md) |
| **D4 三家来源的正式只读接线** | 在获批的 Odoo、OpenMES、Carbon 实例分别以受限身份读回授权工单并核对来源版本、记录范围、字段值和时间口径；另取公司或产线外的已知样本验证拒绝。按各来源已经确认存在的功能复核库存、质量、停机或交期证据，逐家记录结果。 [三源读取](docs/acceptance/ADAPTER_READ.md) · [运营字段验收](docs/acceptance/NATIVE_ANALYSIS_READS.md) |
| **D5 Carbon 完整库存路径** | 用两家公司各自的员工会话在完整 Carbon 部署中核对台账锚点和余额，再验证跨公司锚点不可见、越权余额函数调用返回 403。社区版 REST 与原生 MCP 的证据分别记录；原生 MCP 在具备对应权益的实例上验收。 [Carbon 完整环境验收](docs/ANALYSIS_WORKBENCH_DESIGN.md#carbon-完整环境验收) |
| **D6 部署主机的工作台与恢复** | 在部署主机由受信操作者从本机工作台检查默认首页、关于页、已发布文档导航及预热任务。跑一轮本地 Mock MES，复核进度、对账、首页选快照、异常下钻及服务重启后的快照读取，记录实际运行耗时和数据目录权限。 [工作台验收](docs/acceptance/MOCK_PREHEAT_WORKBENCH.md) |
| **D7 外部 MES 写入预热** | 现阶段三家目标在界面均置灰。只有目标系统具备已审批的隔离测试实例和写入驱动时，才执行主数据读回、逐分钟写入、重复请求、失败停机和读回对账。当前按阻塞记录，部署联调以只读检查为准。 [Odoo 隔离验证计划](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/acceptance/ODOO_SIMULATION_LOCAL.md) |

回传每项的通过、失败、阻塞或未执行状态，并附 MOM-MCP 与 AgentPod 版本、上游版本、时间、经脱敏的请求及结果、必要的截图或日志和复跑条件。凭据留在部署方密钥设施，样本使用获授权或脱敏记录。任一部署项缺少前置条件时标为阻塞，保留本地验收结果供对照。

## 文档导航

| 了解什么 | 文档 |
| --- | --- |
| 五类车间如何启动、验收与恢复 | [五行业发布与恢复](docs/RELEASE.md) |
| 模拟与外部适配的架构、目标和进度 | [架构设计](docs/DESIGN.md) · [双主轴路线与准出](docs/IMPLEMENTATION_PLAN.md#双主轴路线与准出) |
| 外部 MES 的原生证据和业务复跑 | [OpenMES 批次隔离与 Carbon 备料放行](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/EXTERNAL_OPERATING_SCENARIOS.md) |
| 运营工作台、数据口径与 AgentPod 接入分工 | [运营工作台设计](docs/ANALYSIS_WORKBENCH_DESIGN.md) |

## 启动验收台

使用仓库固定的 Rust 工具链，在仓库根目录运行：

```sh
cargo run --locked -- web --acceptance-only --db probe.sqlite3
```

打开终端输出的本地地址，从介绍页进入接入验收台。点击「加载 MCP 工具」，先调用 `get_probe`，再选择 `set_probe` 填写测试值和幂等键，最后重新查询状态。首次验收可使用新的数据库文件路径，独立于已有的验收记录。

## 对接 AgentDeck

AgentDeck（制造运营桌面）的专项需求按 R1 到 R10 和双方会签单跟踪。AgentPod 的工厂配置与员工权限接入，见[工作台接入分工](docs/ANALYSIS_WORKBENCH_DESIGN.md#agentpod-对接归属)。 [MOM-MCP 需求](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/AGENTDECK_M1_REQUESTS.md) · [AgentDeck 对接表](https://github.com/Grant-Huang/AgentDeck/blob/main/tasks/MOM-MCP-line.md)

## 复跑旧版宿主的接入探针

```sh
cargo build --locked
```

将 [旧版宿主的示例配置](config/agentnexus.p0.toml) 合入测试实例并替换绝对路径。旧版宿主会启动 stdio 服务。用 `mom_probe.get_probe` 查看值，再用 `{"value":42,"idempotency_key":"p0-write-1"}` 调用 `mom_probe.set_probe`。重复提交原请求可取得原结果，改用其他参数复用同一键会返回 `IDEMPOTENCY_CONFLICT`。

可预期的业务拒绝位于结构化回包的 `ok` 和 `code` 字段。超时后重建连接，使用同一数据库查询或按原键和参数重试。

## 验证与签收

下文的 `MOM_AGENTNEXUS` 命令用于旧宿主回归。依赖、替换条件和签收人见 [跨仓验收依赖清单](docs/acceptance/LEGACY_HOST_GATE.md)。

```sh
npm ci
npx playwright install chromium
npm run acceptance -- P0
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P0 --gate
```

本地命令通过 [feature map](docs/feature-map.toml) 选择 Rust stdio 和浏览器测试。严格门槛还会对固定的旧宿主版本运行实际连接、Agent 工具使用和 CNC 复跑验证。验证使用该仓库的临时源码副本。可以设置 `MOM_CHROMIUM` 使用已安装的 Chromium。浏览器报告保存在 `test-results/browser.json`。

深化场景的候选安装、验收和恢复见 [五行业发布候选](docs/RELEASE.md#p15-五行业发布候选)。

参见 [P0 验收](docs/acceptance/P0.md)、[架构设计](docs/DESIGN.md) 与 [测试及 Mock 替换计划](docs/TEST_AND_MOCK_PLAN.md)。

## P1 场景工具

从首页进入「场景验收台」，加载 CNC、SMT 或按单装配夹具。每次打开生成独立的 `run_id`；切换后可重新搜索并复查各自的物料状态。P2 的虚拟时间由服务端持有，按评测控制请求和模型规则推进。

隔离测试可使用 [P1 示例配置](config/agentnexus.p1.toml) 启用场景工具。正式宿主使用 `stdio --world-read-only` 和私有的 `stdio --world-execute`，调用参数见 [接入设计](docs/DESIGN.md#mcp-与运行实例)。可信调用端可用 `register-scenario` 注册定义：

```sh
cargo run --locked -- register-scenario --db scenarios.sqlite3 --file /path/to/my-scenario.json
```

以 [CNC 夹具](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/cnc.json) 为起点，选用新的场景 ID 或版本。同名同版本一旦注册就保留原定义。可选的 `event_rules` 使用分布参数描述相对延迟，P1 只校验和存储规则。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P1 --gate
```

## P2 仿真时钟与评测控制

普通 Agent 可调用 `read_events`，从 `after=0` 开始，使用返回的 `event_cursor` 读取下一页。读操作不会推进时钟。业务游标 `cursor` 仍用于 P1 业务写入，DES 使用独立的 `event_cursor`。

仅在本地评测时启用控制入口：

```sh
cargo run --locked -- web --acceptance-only --db p2-test.sqlite3 --control-tools
```

评测 stdio 进程可使用 `stdio --scenario-tools --control-tools`。控制方通过 `advance_run` 指定事件和时间预算，`intervene_run` 根据当前服务端时刻安排维修，并可通过 `inspect_run` 获取未来候选、诊断、重放记录及重新执行的校验结果。隔离评测中的 Agent 使用 `--scenario-tools`。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P2 --gate
```

## P3 汽车零部件 CNC

在场景验收台选择 `cnc@2` 泵体生产夹具。先打开场景，再通过工具搜索进入制造操作。夹具含两张各 10 件的工单及一个原料批次。正常流程使用 WO-1，WO-2 可用于并发争料验证。

| 流程 | 工具 |
|---|---|
| 下达与准备 | `release_order`、`dispatch_operation` 和 `issue_material` |
| 工序执行 | `start_operation` 和 `report_operation`，依次执行 `machining` 与 `assembly` |
| 质量与关单 | 派工至 `inspection`，再调用 `inspect_units`、必要时调用 `disposition`，最后 `close_order` |
| 复查与纠正 | `mes_status`、`trace`、`reverse_report` |

每次写入带 `idempotency_key`，可选 `expected_cursor` 检查当前业务版本。原料在机加工报工事务中实际扣减。终检和处置是分开的模拟动作，每次关单前必须处理质量冻结。使用 `cnc-shortage@1` 验证到货，使用 `cnc-lot@1` 验证来料偏差。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P3 --gate
```

## P4 电子装联 SMT

在场景验收台选择 `smt@2`。两张工单共享同一料卷，另有对照料卷。所有写入带不同的 `idempotency_key`，重放须保留原参数和键。

| 流程 | 工具 |
|---|---|
| 生产 | `smt_release`、`smt_load`、`smt_place`、`smt_aoi`、`smt_split`、`smt_finish` |
| 查询 | `smt_status` 查看上料历史和余量，`smt_trace` 按料卷、拼板或单板查实际谱系 |
| 异常 | 通过 `read_events` 获取已交付的召回游标，再调用 `smt_isolate` |
| 处置 | `smt_rework` 更换料卷元件，`smt_retest` 合格后放行，或使用 `smt_scrap` 登记报废 |

启动评测控制后，可推进虚拟时间观察供应商召回和 AOI 扰动。两者按 SMT 模型的延迟分布生成。SMT 夹具为每板一个元件的最小模型，贴装和替换都会扣减相应料卷余量。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P4 --gate
```

## P5 工业设备按单装配

在场景验收台使用 `assembly@2` 走正常装配，或用 `assembly-shortage@1` 验证缺料和返修。两张工单具有不同交期与工位能力要求。写操作需提供 `idempotency_key`。

| 流程 | 工具 |
|---|---|
| 齐套及装配 | `assembly_kit`、`assembly_substitute`、`assembly_dispatch`、`assembly_build` |
| 终测资源 | `assembly_priority` 调整队列，`assembly_start_test` 占用唯一测试台 |
| 返修及交付 | 评测控制推进服务器时钟后，调用 `assembly_finish_test`。失败时返修并重新测试，合格后调用 `assembly_deliver` |
| 可追溯性 | `assembly_trace` 按工单、序列号或零件查询实装、更换资格、终测区间及交付反馈 |

`assembly_start_test` 只负责安排模拟完成事件，耗时由 DES 抽样。工具不会接受调用方提交的终测结果。夹具共用一座测试台，终测队列按优先级、交期与工单 ID 排序。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P5 --gate
```

下一轮见 [五行业 MES 工具链扩展计划](docs/MES_EXPANSION_PLAN.md) 和 [P8 验收](docs/acceptance/P8.md)。
