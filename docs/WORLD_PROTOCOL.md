# 世界协议服务

工艺采样由场景冻结的 `process_sampling` 在提交分钟写入受信库。采样发生在该分钟的设备活动记录之后：运行功率取 `running_kw`，待机、等料、阻塞和换型取 `idle_kw`，故障、维修和计划停机取 `fault_kw`。未冻结设备事实时保持运行功率。默认公开卡片不增加采样操作，也不返回内部干预。受信 `inspect_run` 可核对电量、采样桶和报警开闭次数。采样不推进额外时钟，也不改写工单或故障轨迹。部署方另开 `--world-process-series` 且运行已冻结采样配置时，卡片增加 `mes.equipment.read_process_series`，契约为 `process_series@2`。该读取只返回已提交分钟的采样、缺采区间、窗口峰值、报警区间和检验关联。终检记在其他设备时，按该工单已提交的加工设备关联到采样点。换型事实给出产品分段，抽样测量给出规格分段。下钻同时给出检验时间、加工时点原值和当时告警。缺采不插值。工单重叠时不强行归属。缺换型或规格事实时对应分段为空并记入缺口。缺少采样配置时发现为 `not_connected`，直调为 `UNSUPPORTED_CAPABILITY`。查询不推进运行。部署方另开 `--world-energy-efficiency` 且运行已冻结采样配置时，卡片增加 `mes.equipment.read_energy_efficiency`，契约为 `energy_efficiency@2`。该读取按已提交表计累计计算窗口电量，峰值取有效样本。样本带有活动记录时，回包分列 `running_kwh`、`idle_kwh`、`stopped_kwh` 和 `unallocated_activity_kwh`，四项合计等于窗口电量；缺少活动记录时这些字段为 null，并保留 `activity_split_unavailable`。站点合计只计父表，子表列入未分摊。复位后窗口电量不为负；累计回退时电量为 null。无合格产出，或产出窗口与能耗窗口不一致时，单位消耗为 null。缺价表时成本为 null。缺表计时估算电量单列，不与实测合计。缺少采样配置时发现为 `not_connected`，直调为 `UNSUPPORTED_CAPABILITY`。查询不推进运行。

## 接入模式

部署方执行 `target/debug/mom-mcp world-adapter --binding mes.json`。下列每行分别是一份完整 JSON 文件，路径相对启动目录。每个文件只绑定一个业务域，拒绝重复、混配、缺项。instance 为部署方分配的公开别名（1–64 位英文、数字、下划线或连字符），更换授权对象须换别名。

```jsonl
{"mes":{"kind":"snapshot","instance":"release-A","path":"fixtures/work-order-delay-demo.json"}}
{"mes":{"kind":"odoo","instance":"plant-A","url":"http://127.0.0.1:8070","database":"isolated_odoo","company_id":7,"token_env":"MOM_ODOO_MES_TOKEN"}}
{"mes":{"kind":"run","instance":"line-A","db":"runs.sqlite","run":"RUN-ID","site":"SITE-A","settings":"settings.sqlite","desktops":{"quality":true}}}
```

客户系统只能提供数据库访问时，使用 `database` 绑定，见[数据库来源](#数据库来源)。

构建后执行 `python3 -B scripts/check_world_adapter.py`，脚本创建实际运行和临时 Odoo 替身并依次启动三份配置。外部读取无需 DES。运行的 desktops 可选 equipment、quality、warehouse、planning、lean，默认关闭。

AgentPod 每域只配置一条连接。用 `tools/list` 和 `world.describe` 读取 v1.2 卡片，核对 domain、source、binding.id、binding.access 和 binding.time_basis。仿真运行的 binding.time_basis.mode 为 run_virtual_minute，用来标明数据来自仿真；查询中的时刻仍是 RFC 3339 文本。运行提供观察、事件及查询。Odoo 按请求观测（per_request），只提供观察。快照使用 snapshot 和 as_of，仅提供命名查询。仅调用 operations 中 enabled 的操作，按 kind 选择 world.observe、world.subscribe 或 world.query。授权只能收窄。故障在原连接报告，禁止改道或拼接。ERP 使用独立绑定与令牌。

### 世界接入工作空间

从本机概览选择「接入外部系统」，或用一级导航「世界接入」。选择 MES 或 ERP，依次查看数据源、业务能力、字段映射、MCP 发布、连接诊断和核验记录。诊断页按桌面读取和返工子指标列出原因、最近核验时间、责任方和建议动作。没有 AgentPod 策略证据时，页面提示到 AgentPod 对照有效操作，不把客户端关闭写成事实。单独启动 Web 时，未配对的域显示未配置。独立部署和外部代理是否接通需另行核对。

1. 部署方准备核准配置。MES 使用上面任一配置。ERP 另备一份 Odoo 配置和独立只读账号，示例如下。
2. 运行候选预览，核查候选来源和新增、移除、仍保留的调用。保留操作也会使用新来源，管理员需复核影响范围。预览使用 stdio，没有公共监听器。
3. 确认范围后由部署方启动联合监听。页面只读取状态。源端拒绝、来源离线和缺映射分别显示。若发布目标在 TLS 代理后，仍需用获授权身份复测实际路由。

```json
{"erp":{"instance":"plant-a-erp","url":"http://127.0.0.1:8070","database":"isolated_odoo","company_id":7,"token_env":"MOM_ODOO_ERP_TOKEN"}}
```

```sh
python3 -B scripts/preview_world_binding.py candidate.json --current current.json
python3 -B scripts/start_mom_mcp.py --binding candidate.json --token-file /run/secrets/mom-mes \
  --erp-binding erp.json --erp-token-file /run/secrets/mom-erp --erp-port 4182
```

外部来源环境由部署方声明，默认隔离。生产环境须显式传入 `--environment production`。运行和快照分别显示模拟和历史。ERP 可省略。部署配对后，工作台后端从只读报告读取核验时间、公开别名、映射版本、工具与能力卡一致性及最近状态变化。快照核对已加载投影与发布发现。运行与 Odoo 另执行受限观察，丢弃业务明细。ERP 观察用于确认来源可读，各命名查询仍需用获准业务样本核验。报告只在本机 `GET /api/worlds` 提供，退出后临时记录随配对服务释放。探针仅用于系统管理下的开发验收。

验收执行 `MOM_CHROMIUM=/usr/bin/chromium node scripts/check-world-workspace.mjs`。真实运行、脱敏快照与 Odoo 替身覆盖发现、允许与拒绝调用、MES/ERP 并行独立绑定、源端授权拒绝及离线。生产 ERP、MES 和公网代理需在部署环境验收。

### 独立来源与运维入口

| 用途 | 服务入口 | 握手预期 |
| --- | --- | --- |
| 单独核验运行 | `mom-mcp mes-world --db <运行库> --world-run <运行ID>`，提供冻结站点及设置库。默认 stdio，加 HTTP 参数可经 TLS 代理远程使用。 | `mes` 域，卡片 v1.2，可观察、续读及执行已开放的命名查询。 |
| 公网授权工单快照 | `analysis_snapshot` HTTP 发布 `/mcp` 和 `/MCP`，客户端使用集成令牌。 | 卡片 v1.2，支持工单查找与迟交查询。 |
| 运维观察模拟运行、续读事件 | `mom-mcp stdio --db <运行库> --world-protocol --world-run <运行ID>`。 | 基础卡片，提供 `world.observe` 与 `world.subscribe`。绑定站点时可开启设备清单。 |
| 受信执行及管理者读取 | 部署方启动 `mom-mcp stdio --db <运行库> --world-execute` 并提供站点设置。 | 部署方推进或读取运行。管理者只读调用返回协议信封。 |
| 只读观察 Odoo 工单 | 部署方用标准输入输出启动 `mom-mcp odoo-world-stdio`，由部署方绑定 URL、数据库和公司。 | 协议版本 1，`read_only`、`work_order`，只列出描述和观测。 |
| 只读查询 Odoo ERP 库存与用料 | 同上入口加 `--world-domain erp`，并可选用 `--token-env` 指定只读令牌环境变量。 | 协议版本 1，卡片 v1.2，`domain.id=erp`，提供 `world.query` 命名查询。 |

`--world-card-v1-2` 由 `analysis_snapshot` 解析，传给 `mom-mcp stdio` 会在启动时被拒绝。省略模拟运行的两个协议开关时，普通 `stdio` 仅启动探针工具。`probe.sqlite3` 只有在确实包含目标场景运行时才可作为绑定数据库。

## 管理员可启用能力目录

部署方可用独立于 `world.describe` 的管理员目录查看启动方式和登记前提。

```sh
target/debug/mom-mcp world-catalog --json
```

输出为静态元数据：操作 ID 与名称、所需启动开关、前提（如绑定站点、登记 `analysis_plan.shift_capacity`）、互斥关系（归档读取与设备清单互斥，需单独连接）、成熟度，以及固定原因码 `not_enabled`。不含密钥、内部路径或业务数据。`mes-world` 基础分析操作通过 `accepted_by` 标明入口，其 `enable_flags` 为空。目录中的 stdio 开关名与 `mom-mcp stdio` 参数定义同源；`--world-card-v1-2` 仅由 `analysis_snapshot` 接受。AgentPod 只读该目录展示提示，不会据此自行开启能力。 [验收 P25-50](acceptance/P25.md#管理员可启用能力目录)

## Odoo 工单只读入口

部署方使用 Odoo 19 JSON-2 的只读凭据，将进程绑定到一个数据库和公司。URL 使用 HTTPS，本机隔离验收可使用回环地址上的 HTTP。凭据默认从进程环境的 `MOM_ODOO_TOKEN` 读取；可用 `--token-env <NAME>` 改用其他环境变量，便于 MES 与 ERP 两条连接使用不同只读账号。Odoo 账号仍须配置业务记录访问权限。`--company-id` 按进程绑定，两条连接可各自传入不同公司。

不加 `--world-domain` 时，`world.describe` 保持原有基础能力输出（无 `card_version` / `domain` / `operations`），已有部署不受影响。需要与 AgentPod 业务域卡片对齐时，工单入口加 `--world-domain mes`，ERP 入口加 `--world-domain erp`；卡片上的 `domain.id` 必须与 AgentPod 配置一致。

AgentPod 的 `.agentpod_worlds.json` 配置示例（MES 与 ERP 双身份）：

```json
{
  "worlds": [
    {
      "id": "odoo-mes",
      "label": "Odoo 制造工单",
      "type": "mcp-world",
      "domain": {"id": "mes"},
      "command": "/absolute/path/to/mom-mcp",
      "args": ["world-adapter", "--binding", "/srv/mom/mes.json"],
      "envFromHost": ["MOM_ODOO_MES_TOKEN"]
    },
    {
      "id": "odoo-erp",
      "label": "Odoo 库存与用料",
      "type": "mcp-world",
      "domain": {"id": "erp"},
      "command": "/absolute/path/to/mom-mcp",
      "args": ["odoo-world-stdio", "--url", "http://127.0.0.1:8070",
               "--database", "isolated_odoo", "--company-id", "1",
               "--world-domain", "erp", "--token-env", "MOM_ODOO_ERP_TOKEN"],
      "envFromHost": ["MOM_ODOO_ERP_TOKEN"]
    }
  ]
}
```

默认与 `mes` 连接使用 World Protocol v1 的 `read_only` 档位。公开工具为 `world.describe` 和 `world.observe`，对象类型为 `work_order`。仅按业务工单号定位单件，列表遵循请求上限。快照包含工单号、来源状态及 Odoo 返回的产品名称。查不到的工单返回空列表，拒绝或来源故障返回相应错误。连接没有事件游标，直接调用订阅返回 `UNSUPPORTED_CAPABILITY`。部署参数不能通过工具调用覆盖。

### Odoo ERP 命名查询

`--world-domain erp` 时，`world.describe` 返回卡片 v1.2，`domain.id=erp`，并额外公开 `world.query`。当前发布的命名查询：

| 操作 | Odoo 模型 | 参数 | 账号权限 | 可能为空的字段 |
| --- | --- | --- | --- | --- |
| `read_stock_position` | `stock.quant` | `quant_id` | 对绑定公司库存行的只读 `search_read` | 无；缺证据时整行不可见，不估算可发量 |
| `material_requirements` | `mrp.production` + `stock.move`（`raw_material_production_id`） | `work_order`、`move_id` | 对绑定公司制造单与原料移动的只读 `search_read` | `available` 固定为空：尚无同范围可发证据，不估算缺料 |

越权、跨公司或查无记录时，命名查询统一返回 `NOT_VISIBLE`，不泄露记录是否存在；来源返回越界公司记录时按 `INVALID_SOURCE_RESPONSE` 处理。成熟度均为 `prototype`，范围限制为进程绑定的 `company` 与 `database`。

`fulfills_sales_order` **尚未**通过本入口发布。适配器侧已有 `sale_mrp` 直接关系读取候选，但宿主公开关系仍依赖短期三源签收与快照要求评审，见 [销售订单关系验收](acceptance/ODOO_SALES_ORDER_RELATION.md)。

用 `cargo test --locked --test world_protocol odoo_world_discovery_and_bound_work_order_reads -- --exact` 核对默认发现、定向读取、公司边界及来源故障；用 `cargo test --locked --test world_protocol odoo_world_erp_domain_named_reads_and_visibility -- --exact` 核对 ERP 卡片、`token-env`、库存与用料命名查询及不可见边界。部署侧使用获授权的隔离库，通过 AgentPod 设置页运行连接测试，再验证桌面读取。 [部署清单](acceptance/DEPLOYMENT_TEST_CHECKLIST.md)

## 模拟运行入口

在 `mom-mcp stdio` 上使用 `--world-protocol --world-run`，进程启动时用指定的 SQLite 文件和运行 ID 绑定一个已创建的运行。调用方根据运行保存的站点信息选择参数。 [本机启动示例](../README.md#agentpod-接入方式)

| 运行状态 | 启动参数 | 绑定结果 |
| --- | --- | --- |
| 创建时未绑定站点 | `--db <运行库> --world-protocol --world-run <运行ID>` | 用运行库及运行 ID 绑定，可省略生产参数。 |
| 创建时绑定 `SITE-A` | 在上述参数后加 `--production-site SITE-A --production-settings-db <站点设置库>` | 站点必须与运行冻结的站点一致。缺少生产参数、只提供一项或指定其他站点时拒绝启动。 |

站点、当时的设置版本和仿真起始时间随运行冻结。观察现有运行时可省略 `--production-start`，读取沿用冻结值。CNC 和装配均适用这条绑定规则。绑定成功后提供以下工具：

| 工具 | 作用 |
|---|---|
| `world.describe` | 返回协议版本、接入档位（`evented`）、对象类型（`work_order`）和快照一致性（`per_source`） |
| `world.observe` | 按对象类型读取快照；先读事件游标再读业务数据，因此事件最多重复、不会遗漏，调用端按事件标识去重 |
| `world.subscribe` | 按游标续读事件，空页也返回下一游标，游标对调用端不透明。站点绑定运行续读部件故障、维修和换型事件，字段与绑定只读通道一致 |

## 边界

- 进程启动时绑定运行并校验其存在，运行不存在或缺少 `--world-run` 时拒绝启动。受信启动日志区分运行 ID 不存在、缺生产参数和冻结站点不匹配。协议里没有运行编号参数。
- 基础连接提供三个只读工具。获授权的命名查询扩展须显式启用。网关工具、场景控制工具和写入工具均不可调用。
- 事件游标读取直接走内部分发，不受公开网关 `read_events` 的 `after ≤ 10000` 限制；无效或越界游标统一返回 `CURSOR_EXPIRED`。
- 底层读取失败统一报 `WORLD_UNAVAILABLE`，不透传内部细节，也不以缓存或空结果顶替。
- 与 `--scenario-tools`、`--world-read-only`、`--world-execute`、`--control-tools`、`--world-read-run` 互斥。

### 单一制造执行世界

以下为运行来源独立命令 `mom-mcp mes-world`。部署方启动时提供 `--db <运行库> --world-run <运行ID> --production-site <站点> --production-settings-db <设置库>`。查询只读该运行，按冻结设置校验站点。多条可见同号工单按原约定拒绝歧义。

能力卡片列出 28 项操作。场景缺少前置登记或桌面开关未开启时，该操作标为 `not_connected`，原因是 `source_lacks_capability`。直接调用返回 `UNSUPPORTED_CAPABILITY`。公开发现不区分缺配置、未授权或尚未生成事实。本机世界接入诊断页读取受信接口 `GET /api/worlds/diagnosis`，按操作给出原因、核验时间、责任方和建议动作。质量卡片可用而返工证据缺失时，诊断定位到返工件数、次数和占用分钟。该接口不授权、不发布、不推进运行，也不切换来源。普通客户端看不到库路径、运行号、模型参数或凭据。

成功响应的 `time_base` 为 `rfc3339`，规则见[查询中的时刻](#查询中的时刻)。工单查找给出的 `reference` 只适用于该运行库中的绑定运行。跨运行引用返回 `INVALID_ARGUMENT`。 [启动示例](https://github.com/Grant-Huang/MOM-MCP/blob/master/README.md#agentpod-接入方式) · [P25-55 验收](acceptance/P25.md#单一制造执行世界)

#### 绑定运行的 Streamable HTTP

`mes-world` 加 `--http-listen 127.0.0.1:<端口> --http-token-file <文件>` 启动 HTTP，`--http-host <公网域名>` 可额外允许代理转发的 Host。端点只监听回环，只提供 `/mcp` 和 `/MCP`。服务逐请求校验专用 Bearer 令牌，文件须为私有权限并包含 64 个十六进制字符。缺失与错误令牌返回相同的 401。带 `Origin` 的请求返回 403，响应使用 `Cache-Control: no-store`。

HTTP 和 stdio 使用相同的运行绑定、v1.2 卡片、命名查询与 `rfc3339` 时间基。HTTP 是无状态传输，无 `Mcp-Session-Id`。同一绑定进程的不同已认证客户端可使用同一个查找引用。引用按数据库规范路径和运行编号确定，重启后只要仍绑定同一数据库路径及运行即可使用。引用格式无效或来自另一绑定时返回 `INVALID_ARGUMENT`。通过引用选中的记录不可见或运行已关闭时返回 `NOT_VISIBLE`。客户端可在当前连接重新查找再读取。

HTTP 请求体上限为 8192 字节，超限返回 413。班次产能的产线、班次、当地日期、空窗选项和设备日历的设备、日期、空窗选项均可按卡片参数在限额内传入。限额针对整个 JSON-RPC 请求体。 [公网部署](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md#运行入口的-http-发布)

### 统一入口的制造运营桌面

`mom-mcp mes-world` 的 28 项操作包括基础 10 项和以下 18 项桌面读取。部署方在绑定运行的启动命令上逐域开启，AgentPod 在同一个 `mes` 世界读取。未开启的域或缺少冻结场景前提的操作均声明 `not_connected` 和 `source_lacks_capability`。直接查询这些操作返回 `UNSUPPORTED_CAPABILITY`。

| 桌面 | 启动参数 | 冻结场景前提 | `world.query` 操作 ID |
| --- | --- | --- | --- |
| 设备 | `--world-equipment-analysis` | 绑定站点、制造运行与设备拓扑。八态详情使用可用的设备状态证据。 | `mes.equipment.read_overview`、`mes.equipment.read_state_intervals` |
| 质量 | `--world-quality-analysis` | 绑定站点与制造运行。返工、首件和检验依赖该运行启用的质量事实。 | `mes.quality.read_overview`、`mes.quality.read_cohort`、`mes.quality.read_disposition_queue`、`mes.quality.read_observation`、`mes.quality.read_batch_impact` |
| 仓库 | `--world-warehouse-analysis` | `warehouse_plan` | `mes.warehouse.read_overview`、`mes.warehouse.read_stock_position`、`mes.warehouse.read_inventory_window`、`mes.warehouse.read_material_readiness`、`mes.warehouse.read_inventory_cycle_count` |
| 计划 | `--world-planning-analysis` | 制造运行登记了 `analysis_plan.due` 或 `analysis_plan.arrival_due_lead_minutes`。趋势另需自动检验与已提交逐分钟历史。 | `mes.planning.read_overview`、`mes.planning.read_orders`、`mes.planning.read_changes`、`mes.production.read_trend` |
| 精益 | `--world-lean-analysis` | 制造运行启用 `work_order_stages` | `mes.lean.read_overview`、`mes.lean.read_work_order_flow` |
| 班次达成 | `--world-shift-attainment` | 绑定站点、制造运行，并登记 `analysis_plan.shift_capacity` 与计划产品 | `mes.production.read_shift_attainment` |

部署方另开 `--world-equipment-losses` 时，卡片增加 `mes.equipment.read_losses`，契约为 `equipment_losses@2`。该读取复用设备总览的可用率、性能和质量因子及分子分母。混合产品按各路线完成数量乘该路线标准秒数加权，回包列出 `standard_time_parts`。理想秒数为各部分之和。速度损失等于运行分钟减去理想分钟，不足零时记零。未分配残差等于可用率损失分钟减去已分类停机分钟和计划时间内的微停分钟。给出 `micro_stop_threshold_minutes` 时，微停按每一段连续待机判断：整段时长不超过阈值才计入，`minutes` 只取落在窗口内的部分，`starts` 只计起点落在窗口内的段。仍在待机的段长度未知，不计入。没有符合的段时为 0，窗口内状态记录不完整时为 null。缺少班历时微停照常给出，只有依赖计划时间的损失和残差为 null。`losses.by_cause` 把可用率损失按状态拆开，待机再按原因拆开，各项分钟加 `unrecorded_minutes` 等于 `availability_loss_minutes`；计划停机不计入。微停是按时长看的待机，不在这份拆分里重复列出。跨窗口停机按交集计时长，故障起数只计起点落在窗口内的事件。无微停阈值、维修工时或预测模型时对应结论保持不可用。默认 28 项卡片保持不变。

待机区间的 `reason.idle_reason` 有两个值：`no_dispatchable_order` 表示该设备的工位没有可派工单，`dispatched_not_started` 表示工单已派到该设备但未开工。工位上还有未派工单而设备空着时，来源没有记录原因，`reason` 为 null 且 `reason_missing` 为 true。场景在 `equipment_facts.idle_reasons` 设为 true 才记录原因，未设的场景事件和指纹不变，待机一律标为原因缺失。这扩展了 [#252](https://github.com/Grant-Huang/MOM-MCP/issues/252) 首批只含故障、待料和换型的原因范围。外部数据库映射没有原因列，其待机也标为缺失。

`measured` 汇总证据完整的设备：有计划日历、状态记录和标准工时，在监控但没有产出的设备按零产出计入。它给出合并后的三因子和 `oee`，并带 `equipment_count`、`total_equipment_count`、`planned_minutes_share`（计入设备占全部计划生产时间的比例）和 `excluded`（按 `no_state_history`、`no_standard_time`、`no_planned_calendar` 列出未计入台数）。三因子先分别合计分子和分母再相除，不对单台 OEE 取平均。展示时须同时写出覆盖台数，不得标为全站 OEE；设备总览的全站 `efficiency` 仍在任一设备缺依据时为 null。设备超过 100 台时 `measured` 为 null。

部署方另开 `--world-quality-yield` 时，卡片增加 `mes.quality.read_yield`，契约为 `quality_yield@2`。默认 28 项卡片和质量桌面五项读取保持不变。窗口参数为半开区间。DPU 为首次检验缺陷数除以受检件。DPMO 为百万乘缺陷数除以记录的适用机会总数。复检不增加首次分母。缺机会数时 DPMO 与西格玛等级为 null。RTY 只对同路线且各工单工序集合一致的首次通过率连乘；分流、跳步或工序集合不一致时保持 null。`pareto` 按不合格尺寸汇总，合计等于缺陷实例数，`defect_code` 是尺寸名。`phenomena` 另按缺陷现象（如划伤、毛刺）排行，带代码、名称和字典版本，并按产品、设备和班次分层。现象不改变检验结果，也不计入 DPU 和 DPMO；合格批次也可以记录外观现象。字典和模拟出现规则随场景登记在 `automatic_inspection.quality_facts.defect_phenomena`。窗口内有首次检验未按字典记录，或没有首次检验时，`phenomena` 为 null 并在 `gaps` 写入 `defect_phenomena`；空排行表示检查过且没有发现。产品取检验记录中的物料，或冻结的自动终检成品物料；班次按检验工位和冻结班历解释。缺对应事实时写入 `gaps`，分层不估算。未结处置账龄按已提交分钟减去首次不合格时点计算，已完成返工的检验不计入。查询不推进运行。

部署方另开 `--world-inventory-operations` 时，卡片增加 `mes.warehouse.read_inventory_operations`，契约为 `inventory_operations@2`。该读取需要冻结的 `warehouse_plan`，窗口与仓库收发存相同，对外为左闭右开 `[from, to)`。数量 ABC 按冻结计划中的类别、单位和窗口，对净消耗量降序累计；版本为 `quantity_abc@2`。定档使用计入本项前的累计占比：低于第一阈值为 A，达到第一阈值且低于第二阈值为 B，达到第二阈值为 C。回包展示计入本项后的累计占比。用未舍入值判断。累计恰达到阈值时，使累计达到该阈值的物料仍留在前一档，下一项进入下一档。同值按物料编号排序。缺类别、消耗未知或组内总量为零时不分级，也不把缺数当作零。未配置类别且消耗完整时，按单位返回 `category_unmapped`，并在 `gaps` 写入 `quantity_abc_category_unmapped`。净消耗为负的物料不计入分组，返回 `negative_net_consumption`。金额 ABC 与数量 ABC 分开返回。实物周转使用同单位消耗和时间内加权平均库存。未登记同币种单价时金额周转与金额 ABC 为 null。预留和质检占用只在可发量中扣除一次。零均值、间歇需求、缺日或历史不足时 XYZ 不分类。已提交的采购承诺和延迟到货计入确认在途，并与可发量和未覆盖需求按交期逐桶净算。确认在途只扣除已过账且未冲销的入库；日历到货事件若未写入库存台账，数量仍留在途。过账批号与采购承诺批号完全相同，或为该承诺批号加上 `-B`、`-H` 分批后缀，并且物料和单位都相同时，才从该承诺或延迟到货扣除；其他前缀相同的批号，或同一批号上另一物料、另一单位的入库，都不扣减。同物料同单位的手工补收仍扣减。确认在途按当前已知的已过账未冲销事实重算。收货冲销后，当前在途恢复为尚未入库的承诺数量。共享 SMT 物料注册时禁止 `receipt_reversals`；冲销样本使用非 SMT 的 CNC 夹具。该夹具激活批次后，原料池与批次台账描述同一库位，库存运营行的收货量保持未知，净收货以库存余额和入库凭证核对。台账完整的行另给 `receipt_reversals` 和 `net_received`：前者为窗口内入库冲销量，后者为窗口毛收货减该冲销量。台账不完整时两者与收货量一样为 null，不估算。跨窗口冲销可使 `net_received` 为负并写明含义；毛收货不为负。窗口只含冲销时 `received` 为 0，冲销计入 `adjustments`。`from` 与 `to` 是查询窗口，`snapshot_time` 是当前事实版本；把窗口终点设在较早分钟，不会返回该分钟当时冻结的在途快照。预留不二次扣减。确认在途和未来需求桶缺少证据时预计可用量为 null。缺少仓库计划时发现为 `not_connected`，直调为 `UNSUPPORTED_CAPABILITY`。默认 28 项卡片和仓库五项读取保持不变。查询不推进运行。

`warehouse_plan.stock_policy` 登记币种和逐物料的补货条件与单价，缺省时回包的 `stock_policy` 和 `amount_abc` 为 null。`replenishment` 含 `lead_minutes`、可选的 `lead_deviation_minutes` 和 `service_level_bp`（万分比，仅 9000、9500、9750、9800、9900、9990）。`unit_cost_minor` 为币种最小单位的单价，币种限两位小数的 CAD、CNY、EUR、GBP、USD。

- **安全库存** = z × √(提前期天数 × 日需求标准差² + 日均需求² × 提前期标准差²)。**再订货点** = 日均需求 × 提前期天数 + 安全库存。日需求取读取窗口内截至终点的最近若干整日净消耗，开头不足一天的部分不计入，标准差为样本标准差，按件计的物料向上取整。公式假设需求近似正态，服务水平指一个补货周期内不缺货的概率。
- **算不出时为 null 并给出原因**：不足 5 个整日为 `insufficient_history`，半数以上日期无需求为 `intermittent`，无需求为 `no_demand`，台账不完整为 `incomplete_ledger`，没有库存记录为 `no_stock_record`，按库位筛选时为 `not_scoped_to_location`。
- **策略按物料计算**。物料只有一行库位记录时，该行的 `safety_stock` 和 `reorder_point` 同步给值，否则为 `multiple_locations`。`below_reorder_point` 比较可发量加已记录的确认在途；没有在途记录时只比较可发量，`confirmed_in_transit` 保持 null。
- **金额 ABC** 按登记单价折算净消耗，同币种内跨类别、跨单位排序，边界规则与数量 ABC 相同。任一物料缺单价、消耗未知或净消耗为负时全部不分级。
部署方另开 `--world-quality-measurements` 时，卡片增加 `mes.quality.read_measurements`，契约为 `quality_measurements@2`。默认 28 项卡片和质量桌面五项读取保持不变。序列只使用已记录的连续读数，不从合格标志反推。规格按测量时点的版本分段。`um`、`mm` 和 `cm` 可按固定倍数转换；缺单位或单位不能转换时合并结果为 null。量具研究使用平衡交叉方差分析，方法名为 `anova_crossed`。缺试次、评价人或校准，或研究不平衡时，方差分量为 null，原始记录仍返回。量具重复试次不进入生产测量序列。查询不推进运行。

部署方另开 `--world-lot-genealogy` 时，卡片增加 `mes.quality.read_lot_genealogy`，契约为 `lot_genealogy@2`。该读取需要冻结的 `warehouse_plan`。它复用批次影响、物料拆分和工序谱系边，先按目标批次和深度收齐可见关系，再按节点上限分页；`after_edge_id` 取上一页的 `next_after_edge_id`。回包给出 `edge_count`，末页 `next_after_edge_id` 为 null，跨页不重复同一条边。截断页不把目标批次报成不可见。重复谱系边只计一次，并返回可见批次、供应商批、受影响工单、去重数量和来料检验口径。在制拆分、合回、已提交的返工进入和返回，以及未冲销的工序退料分别成边。退料边编号为 `return-` 加上退料移动编号，`movement_id` 仍是退料凭证。数量和单位来自退料台账。退料库位取退料入账时的领用库位：领用前最后一次整批调拨的目标库位，否则取批次入库库位。退料后再移库只改变当前库位，不改写这条退料边。发生分钟取覆盖退料提交游标的仓库提交分钟，游标本身不作为时间。库位或发生分钟缺少依据时保持 null，并写入对应缺口，不用采集时间、当前库位或默认库位替代。已冲销的退料不再出现。旧库缺少退料台账时写入 `material_return_records_unavailable`。启动时补建的空退料表不能证明历史零退料；该运行若没有退料记账标记，写入 `material_return_history_unverified`。预热快照保存该标记；恢复没有该标记的旧快照时，新运行按已记录退料处理。全检且处置完成后，来料 1000 件中 2 件不合格为 2000 PPM。检验未完成、非全检或单位不一致时 PPM 为 null。抽样或未检批次同时给出收货批量和未知的 `sample_denominator`，不把批量当作样本分母。缺发运记录时发运状态为 `unknown`，不标已交付或未受影响。跨站点绑定失败时不返回对端批次或供应商标识。缺少仓库计划时发现为 `not_connected`，直调为 `UNSUPPORTED_CAPABILITY`。默认 28 项卡片和质量五项读取保持不变。查询不推进运行。 每页节点预算 limit 为 2 到 100，最小预算须能容纳一条边的两个端点。
部署方另开 `--world-quality-spc` 时，卡片增加 `mes.quality.read_spc`，契约为 `quality_spc@2`。默认 28 项卡片保持不变。该读取复用连续测量和缺陷口径。子组大小为 1 或未登记子组时使用 I-MR；等大小子组 2 至 8 使用 X̄-R，9 至 10 使用 X̄-S。属性图按首次检验批次给出 p、np、c 和 u 的逐点值。样本量变化时，p 和 u 的控制限按该点样本量计算；np 和 c 要求样本量一致，否则控制限为 null 并记录 `variable_sample_size`。异常点按该点控制限判定。规格限与控制限分列。提供 `baseline_from` 与 `baseline_to` 后，监控窗口变化不重估基线。Cp 与 Cpk 使用组内标准差，Pp 与 Ppk 使用总体标准差。单侧规格只返回适用指数。样本不足、零方差、监控或基线混合规格、跨窗规格变更、失稳、子组不足或测量系统不可信时能力指数为 null 或状态为 limited，且 `certified` 为 false。跨窗规格变更不重估已冻结的控制限。改善前后窗口若规格、单位或特性不一致，对比标记口径变更，不宣称改善。查询不推进运行。 测量系统取窗口结束前最近一次合格的量具研究，不要求落在窗口内；`capability.measurement_study` 返回研究时刻、研究特性、是否在窗口内，以及其后不合格研究的时刻。没有合格研究时该值为 null，并报 `measurement_system_untrusted`。窗口末尾未满的子组不参与组内波动和控制图，`chart.excluded_tail_samples` 与 `baseline_excluded_tail_samples` 给出监控窗口和基准窗口剔除的件数；均值和总体波动仍使用全部样本。至少要有两个等大的完整子组才能判定末组未满，其他位置的不等组仍报 `variable_subgroup` 并拒算。`mes.quality.read_measurements` 的 `msa` 仍只列窗口内的研究。

精益工单流与等待汇总按已流逝时间计量。默认事件上界为提交分钟加一，以包含当分钟事件。开放阶段只累计至提交分钟，已结束工单的历时止于结束事件。例如第 2 分钟开始等料、第 25 分钟仍未结束时累计 23 分钟。

部署方另开 `--world-lean-value-stream` 时，卡片增加 `mes.lean.read_value_stream`，契约为 `lean_value_stream@2`。默认 28 项卡片和精益桌面两项读取保持不变。该读取需要冻结的 `work_order_stages`；缺少阶段事实时发现为 `not_connected`，直调为 `UNSUPPORTED_CAPABILITY`。窗口参数为半开区间。净可用分钟与需求都给出且需求大于 0 时，节拍为二者之比；零需求不计算。`steps` 按工单实际流经的先后列出各工作中心的加工、等待、返工分钟、单均分钟和窗口末在制工单数，只归集带工作中心的阶段事实；检验占用计入 `waiting_quality`，不另拆。已开工的工序在其工作中心停班时计为等待，不计加工或返工。场景登记 `manufacturing.handling` 后，工单完工到抵达下一工序之间单独记为 `handling` 阶段，不计加工也不计等待；`handling_minutes` 为窗口合计，`steps` 中的搬运归入接收工序，途中工单计入接收工序的在制。未登记时搬运各项均为 null，并写入 `handling_minutes` 缺口。场景登记 `manufacturing.product_mix` 后，`product_families` 按产品族对比同一窗口的工单数、加工、等待、返工和完工周期；`product_family` 参数只看一个产品族，未登记的值返回参数无效，换型按设备计，不随产品族筛选。窗口内有工单没有登记产品，或场景未登记产品时，保留 `product_family` 缺口。换型内外部来自场景在每次计划换型上登记的 `external_minutes`，即停机期间做、但不需要停机的准备分钟；其余为内部换型。只有实际起止与登记一致且整段落在窗口内的换型才拆分，窗口内有一次换型未登记、被故障打断或被窗口截断，两项都为 null 并写入 `changeover_internal_external`。换型事件只有零件对时，前后工单在能从同一工位加工事实对上时填入，否则保留缺口。流量不稳定时不把 Little 定律当预测。查询不推进运行。

新登记的 CNC 制造场景若含至少一份 `analysis_plan.shift_capacity`，默认冻结 `work_order_stages: true`，可显式设为 `false`。其他场景沿用显式配置。已登记的版本和已开的运行使用其原有冻结值。

查询沿用已授权的冻结站点和唯一运行，参数只接受卡片公布的业务字段。附带 `run_id` 或站点参数会被拒绝。成功回包在 `data` 中返回业务数据，信封的 `time_base` 为 `rfc3339`，分页沿用回包中的游标和水位。精益总览的设备、质量、库存、交期与在制汇总仅使用同一连接已授权的域，未获得的证据在 `gaps` 中标明。阶段下钻使用计划 `work_in_process` 或 `backlog` 返回的实例工单号。

受信推进、写入和快照操作使用部署方私有执行入口。 [部署指南](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md#3-agentpod-接入统一-mes-世界入口) · [P25-56 验收](acceptance/P25.md#制造运营桌面的统一读取)

### 查询结果字段

绑定运行的 `query` 操作在 v1.2 `fields[]` 中声明成功回包 `data` 内的业务字段。对象容器保留 `object` 类型，数组保留 `array` 类型。点号路径穿过数组时适用于元素，例如 `groups.efficiency` 是设备分组的效率对象，`groups.efficiency.oee` 是其中的比率。无需指定数组下标。以业务标识动态索引的对象会在含义中说明键和内容，例如质量的 `by_stage` 与班次产能的 `currentAllocation.processes`。

适用时，`snapshot_time` 位于字段清单开头，表示回包所依据的已提交时刻。时刻的单位标为 `RFC3339`，时长按自身单位标注。`nullable` 与 `null_means` 说明缺证据、未适用或没有续页时的表现。部分变体和可选配置会省略键。趋势的 `trend.series.points` 由 `[时刻, 整数值或 null]` 二元组组成。库存数量保留十进制字符串。

### 绑定运行的分析查询

部署方按[单一制造执行世界](#单一制造执行世界)启动 `mes-world`。设备清单和工单分析可在同一连接发现，班次产能需要场景登记。

通过 `world.describe` 的 v1.2 卡片发现下列操作，再通过 `world.query` 传 `operation` 和 `arguments`。顶层只接受这两个键，前者为字符串，后者为对象。缺键、类型错误或额外顶层键在 stdio 与 HTTP 上均返回 `INVALID_ARGUMENT`，同一客户端可继续查询。参数中的站点、运行或任意额外键均被拒绝，未知业务记录返回 `NOT_VISIBLE`。

| 操作 | 参数 |
| --- | --- |
| `mes.work_order.find` | `order_number`，完整工单号，ASCII 大小写不敏感。返回本绑定运行内的 `reference`。 |
| `mes.work_order.read_delay` | 上一步返回的 `reference`。读取交期、合格完工时刻、超期秒数；缺证据时在 `evidence.missing` 列出缺项，不估算。 |
| `mes.work_order.read_plan` | `work_order`，可选 `at` 用于读取当时有效的交期。优先级是当前已提交值。 |
| `mes.production.read_cycle_standard` | `equipment_class`、`operation`、`route_version`。 |
| `mes.equipment.read_calendar` | `equipment_id`、`local_date`（站点当地日期，YYYY-MM-DD）。 |

迟交证据来自同一绑定运行库：交期取 `analysis_plan.due` 或已提交的交期变更，完工取合格入库 / 终检通过分钟，超期由二者与提交水位计算后换算为秒。操作标识与参数名与快照入口一致，便于 AgentPod 在同一 `mes` 世界上同时使用班次产能与迟交读取，无需双源挂载。交期与合格完工在 `deadline`、`completed_at` 中给出带偏移的时刻。产线别名与工单停工史在运行库中无对等证据时，`line` 与 `stops` 为 `null`，`stop_evidence_status` 为 `unavailable`，并写入 `missing`。快照入口（`analysis_snapshot`）仍按墙钟证据计时，不加该取值。 [快照入口口径](acceptance/WORK_ORDER_DELAY.md) · [#382](https://github.com/Grant-Huang/MOM-MCP/issues/382) · [#386](https://github.com/Grant-Huang/MOM-MCP/issues/386)

省略 `from` 时，设备总览与设备状态区间取终点之前一天，能耗与工艺曲线取一天，设备损失与库存经营取七天；运行较短时从运行起点起。工作桌面不传窗口即可随业务水位滚动。

受信方可在不可变场景定义中配置 `analysis_plan`。其中 `due` 按工单号登记 `effective_minute` 与 `due_minute`，`arrival_due_lead_minutes` 按到达工单自身序号轮流取用，得到“到达分钟 + 提前期”的交期（已登记的 `due` 优先，交期每次由已提交的到达事件推出，不另存），只读取截至提交水位已生效的版本；`standards` 明确登记经批准的节拍及单位与来源；`planned_stops` 按设备登记 `from_minute` 与 `to_minute`，读取时返回日期窗口内的起止分钟。缺证据保留空值。 [字段和验收口径](ANALYSIS_WORKBENCH_DESIGN.md#w-a-分析字段263)

### 运行控制模式（定速与跟随）

默认仍是**独立 DES**：墙钟流逝不推进仿真；只有受信宿主经 `advance_to`（或评测 `advance_run`）提交虚拟分钟。同一运行的读者共享已提交时间，不同运行独立。

受信执行通道（`--world-execute`）可按需启用调度层，状态随运行持久化：

| 工具 | 作用 |
| --- | --- |
| `set_run_pace` | 启用/清除定速演示：记录单调计时分段 `(m₀, s₀, rate)`，暂停时目标停在基准 |
| `set_run_follow` | 启用/清除真实跟随：显式 UTC 锚、安全余量、必需来源水位；迟到可记 `correction`/`branch` 审计，不倒改原运行 |
| `tick_run_control` | 按单调计时（及跟随的主机 UTC）计算目标，并在 `max_minutes` 预算内逐分钟调用既有 `advance_to` |
| `read_run_control_status` | 版本化只读状态：连接健康、业务新鲜度、控制状态、目标相对已提交分钟、跟随滞后；可选审计 |

定速目标为 `m₀ + floor((s−s₀)×rate/60)`。暂停时停止提交已排队分钟。变速时按旧分段采样后连续换段。单调时钟回拨或控制进程重启后，调度进入 `restart_guard`，须通过受信通道重新启用；定速从已提交分钟重建分段。显示的 `target_minute` 保留历史高水位，每次推进受当次安全截止及预算限制。并发修改控制状态会使旧调度在下一分钟提交前失效。历史播放位置字段与实时控制目标分开。跟随安全截止为 `min(当前 UTC − 安全余量, 所有必需水位)`；未到起点、缺主机 UTC、缺水位或水位倒退时等待核对。回退的来源须恢复到已接受水位才能继续。公开 World Adapter / `mes-world` 只读连接不暴露上述写控制工具；只读端可读取状态，不能发控制命令。AgentPod 只展示目标与已提交进度，不得呈现未提交事实。 [P25-59](acceptance/P25.md#定速演示与真实跟随控制) · [#451](https://github.com/Grant-Huang/MOM-MCP/issues/451)

### World 时间契约

定速和跟随模式下，当前运行的读取可在 `time_context` 附带 `target_minute`，与 `committed_minute` 取自同一事务。目标仅表示调度进度。积压为两者之差且最低为零。业务截止、水位和一致性令牌只反映已提交事实。独立模式、旧分页截面或缺少证据时不推算目标。普通 World 连接不开放控制及审计。

发现卡的 `time_context_version: 1` 声明这一增量契约。旧 `as_of`（存在时）维持各操作的原口径，`time_context.legacy_as_of` 指明它在本次回包的含义。

| 操作 | 旧 `as_of` | 新回包时间 |
| --- | --- | --- |
| 运行观察 | 观察请求的墙钟时间 | `business_as_of` 为已提交虚拟分钟对应的带偏移站点时间，`captured_at` 为真实采集时间 |
| 事件订阅 | 无 | 同页报告读取时的已提交水位及 `coverage.after_position`、`through_position`，空页也可核对；运行事件以 `occurred_at` 给出提交时刻 |
| 班次产能 | 已提交站点时间（保留偏移） | 站点业务截止、采集时间和开班范围分别可核对 |
| 桌面命名查询及受信读取 | 业务体自带时间、冻结起点换算，或原回退时刻 | 运行水位来自读取事务，历史查询的请求截止与实际覆盖截止分别给出 |
| 其他运行查询 | 旧请求观测时间 | 同一读取事务的业务截止与真实采集时间 |
| 实时 Odoo | 按请求采集时间 | `kind: live_source`，采集时间是本次取数时间 |
| 已发布历史快照 | 产物中原始观测时间 | `kind: historical_snapshot`，`source_observed_at` 保留产物原观测时间，与本次读取时间分开 |
| 离线生产归档 | 固定归档页的业务截止 | `kind: run_archive`，保留归档提交分钟和本次窗口覆盖边界 |

运行的 `timeline_version` 是连接内不透明的时间线标识，用它与 `watermark` 一同判断是否为同一截面。`run_commit` 保留事件位置和业务位置；观察有并发提交时，`run_lower_bound` 只承诺采集前的下界。设备旧页使用 `event_checkpoint`，原页保留其事件位置，`latest_commit` 另列当前水位。订阅游标只标识交付进度。 `coverage.from`、`requested_to` 和 `covered_to` 为带偏移的时刻，空值表示没有这种边界。`coverage.endpoint_policy` 对有起止窗口的绑定运行查询一律为 `half_open_exclusive_end`，无起止窗口时为空。`coverage.consistency_token` 由时间线标识与同一读取事务的事件位置、业务位置和已提交分钟派生，是不透明字符串；事件游标、业务偏移与分钟窗口等不同类型游标，在缺少同一 token 时不得直接比较或拼成伪精确汇总。业务时间锚缺失时 `business_as_of` 为 `null`，命名查询不发布，见[查询中的时刻](#查询中的时刻)。实时来源和已发布快照没有本地运行分钟或完整运行水位。

#### 班次区间展开与排班分钟

班次产能把冻结班历按开班日展开为 UTC 区间集合，而不是只用“最早开始 / 最晚结束”的单一外沿。展开规则与在岗匹配一致：逐个已提交 UTC 分钟投影到站点民用时间。夏令时**重复小时**（秋回拨）若两段民用时刻都落在班次内，则两段都计入；例如纽约 `2026-11-01` 的 `01:15–01:45` 展开为两个 30 分钟 UTC 区间，`scheduledMinutes` 为 **60**，同时 `shift.start` / `shift.end` 仍报告外沿（该例跨度 90 分钟）以兼容旧客户端。`shift.intervals` 列出各 `{start,end}` RFC3339 区间。夏令时**缺失小时**（春拨快）跳过不存在的民用分钟，不虚构偏移；整段都落在缺口内时不生成区间。跨午夜夜班归属**开班日**（开始日期），自然日零点之后仍计开班日，不按日历日切开。

设备、质量、精益和仓库查询的默认 `to` 都是最后提交分钟的下一分钟，与 `[from, to)` 计数一致，可以直接加减对比。仓库账在内部按 `(from, to]` 记录，发布时换成同样的左闭右开窗口，包含的事实不变。

#### 查询中的时刻

`mes-world` 和 `world-adapter` 绑定的运行，在 `world.query` 的参数和 `data`、`time_context.coverage`、事件与能力卡片中，时刻一律写成带站点偏移的 RFC 3339 文本，例如 `2026-12-24T15:00:00-08:00`。仿真运行和实时来源由此使用相同的读取方式。仿真内部仍按虚拟分钟提交，换算依据运行冻结的起点和时区规则，读取不推进运行。

| 内容 | 规则 |
| --- | --- |
| 名称 | 窗口为 `from`、`to`；单个时点为 `at` 或以 `_at` 结尾；回包依据的提交时刻为 `snapshot_time`，续页用 `at_snapshot_time` 传回 |
| 参数 | 必须带时区偏移，任何偏移都可以。旧的分钟参数返回 `INVALID_ARGUMENT` |
| 不落在整分的参数 | 窗口界限向后取整，单个时点向前取整。`at_snapshot_time` 须原样传回 |
| 运行范围 | `from` 早于运行起点时从起点算起，回包的 `from` 写明实际起点。其他早于起点或晚于已提交范围的时刻被拒绝 |
| 时长 | 仍为数值，字段以 `_minutes` 结尾 |
| 仿真标识 | `binding.time_basis.mode` 为 `run_virtual_minute`，`time_context` 保留 `committed_minute` 等水位，供核对和重放。面向用户的界面须标明数据来自仿真 |
| 没有可用起点的运行 | 拒绝绑定，须重新生成。不补造日期 |

回包不含 `run_id`。含时刻的契约均为第 2 版，第 1 版已删除。 `stdio --world-protocol` 开发入口和受信执行工具不经过这层换算，仍使用虚拟分钟。[P25-93 验收](acceptance/P25.md#真实时刻)

站点绑定运行的 `anchor` 包含 UTC 起点、起点来源（显式配置、示例默认或旧运行未记录）、IANA 区域、规则版本、班历版本和带偏移起始投影。AgentPod 应使用来源返回的带偏移时刻解释业务日及班次。重新解析为宿主机本地时区只适用于面向阅读者的显示转换。

新运行持久化站点使用的 TZif 规则数据。默认冻结内置 2025b；经站点批准的新版通过 `--production-tzdb-dir` 和 `--production-tzdb-version` 一起配置。目录须含编译后的区域文件和同一发行版的 `tzdata.zi`，加载时核对版本。启动回执的 `time_anchor` 报告锚点及规则。旧档案没有嵌入规则时按历史锁定的 2025b 重放，并报告 `legacy_baseline` 和未知的锚点来源。规则无法读回时报告 `unavailable`，业务投影留空。

升级前可运行 `mom-mcp audit-run-time --db <运行库> --production-tzdb-dir <候选目录> --production-tzdb-version <版本>`。报告逐运行列出已提交分钟内旧、新偏移有差异的区间，可用 `--run` 限定。保留报告和原运行作为来源证据；重算时以新的起点配置和已批准规则启动新运行，用 `--production-derived-from <原运行>` 在同一数据库记录同站点的派生关系。审计结果和受信启动回执可核对这项关系，再由部署方决定是否换绑。既有运行及恢复副本继续使用原冻结配置。Vancouver 在 `2026-11-01T10:00:00Z` 的 2025b 投影为 `02:00 −08:00`，2026e 投影为 `03:00 −07:00`。

#### `local_date` 与站点时间锚的登记约定

`mes.equipment.read_calendar` 将运行分钟按冻结时间锚及站点时区换算为本地日期。班次产能登记的 `local_date` 是锚点工位班次在该时区的开始日期，跨午夜的班次也使用开始日期。日期没有推进水位限制。产能快照的设备和人员可用区间以外沿起点为分钟零点，两段排班之间的间隙保留；`shift.scheduledMinutes` 只合计实际排班区间。为了与运行里的停机和故障记录对账，应选择与这些记录对应的班次日期。已登记的未来班次可在开班前查询。

例如，运行第 0 分钟为 Vancouver 当地时间 2026-01-15 08:00 时，运行分钟 `[1506, 1518)` 落在当地 2026-01-16 09:06–09:18。日历查询使用设备 ID 和 `2026-01-16`，将 `analysis_plan.planned_stops` 中该设备的区间裁到当日本地日期。设备有登记但当天没有重叠区间时，`planned_stop_windows` 为 `[]`。该设备没有计划停机登记时为 `null`。如果查到 `[]`，先核对场景版本、登记区间和冻结时间锚。

**时间锚核对**：每个运行的锚来自启动时的 `--production-start`，同一部署里不同运行可以不同。部署侧可用运行回执的 `time_anchor` 或 World 回包的 `time_context.anchor.start_utc` 核对锚；订阅的采集时间和事件游标均不能推导锚。锚错配的识别特征：`approximate`（`local_date` UTC 零点与锚的分钟差）为负或超出运行水位时，扫描区间被钳为空，`shift_windows` 与 `planned_stop_windows` **同时**为 `[]`。例如锚为 `2030-01-01T06:00:00Z` 时查询 `2026-01-16`，`approximate` 约为 `-2082600`，两组窗口均为空数组。此时应改用锚点可达的日期：同锚下 A 班（当地 06:00–14:00）在 2030-01-02 对应运行分钟 `[1920, 2400)`，计划停机登记在该区间内（如 `[2000, 2018)`，当地 08:40–08:58）并将 `shift_capacity.local_date` 设为 `2030-01-02`。运行分钟是运行绝对分钟，换算当地时刻落在班外（本例 1500–1518 → 当地 23:00–23:18）时，无论 `local_date` 如何选择都不会与班次窗相交。

#### 班次产能快照的可见性条件

在启用分析查询的站点绑定连接上，通过 `world.describe` 发现 `mes.production.read_shift_capacity_snapshot`。查询要求运行存在且未关闭、具有冻结设置，连接站点与冻结站点一致，并在该场景版本的 `analysis_plan.shift_capacity` 中精确匹配 `line`、`shift`、`local_date`。锚点班次所属工位须在 `production_flow` 中映射到登记的产线。运行、站点、计划、登记或拓扑匹配条件缺失时，统一返回 `NOT_VISIBLE`。

最小数据为冻结站点和有效班次设置、场景拓扑、对应的产能登记及该运行内的产品计量单位。计划停机按设备登记，故障读取已提交事件。班次无法从冻结设置解析、设备工位缺少日历、人员可用窗超出实际班次时长，或登记产品缺少计量单位时返回 `WORLD_UNAVAILABLE`。未开工或没有生产实绩的运行也可返回快照，BOM 和物料批无需为此补建。 [班次产能登记示例](#班次产能快照)

#### 班次起点事件游标的下发条件

成功返回产能快照且班次起点不晚于当前已提交时刻时，字段位于 `data.shiftEventCursor`。它取**严格早于班次起点**的最后一个已提交事件的游标，没有这样的事件时，游标指向本运行的位置零。将它传给同一连接的 `world.subscribe`，即可续读班次起点及之后的已发布事件。尚未开班的成功快照省略该字段。推进运行只影响开班条件，无法替代快照本身的可见性条件。 [P25-36 验收](acceptance/P25.md)

事件游标绑定当前连接的运行与数据源：`world.observe` / `world.subscribe` 下发的游标带**来源实例别名**（单向哈希，同一绑定稳定、不同运行可区分，不暴露内部路径或原始运行编号），别名同时出现在能力卡片的 `source.instance`。`world.subscribe` 收到作用域不符或无法解析的游标时一律返回 `CURSOR_EXPIRED`——更换绑定运行后旧游标不会被静默沿用，客户端应重新 `world.observe` 获取新游标。卡片 `revision` 变化不代表换绑。 [#412](https://github.com/Grant-Huang/MOM-MCP/issues/412)

#### 分页与一致性

分页读取（如 `mes.planning.read_orders`、`mes.quality.read_overview`、`mes.warehouse.read_overview`）的终止信号是 **`data.next_offset` 缺省**；存在 `next_offset` 时以同一筛选与时间窗传入该偏移续读。顶层 `truncated` 只表示响应体积截断，**不是**分页终止信号。卡片为这些读取声明 `next_offset` 字段（integer，可空）；`read_calendar` 等游标型读取以 `next_cursor` 续读。固定已提交水位下分页无重无漏；运行推进改变水位后，结果基线随之变化，跨页一致性以同水位为前提，需要稳定基线时应重新读取。 [#414](https://github.com/Grant-Huang/MOM-MCP/issues/414)

#### 已授权窗口无生产活动

`mes.production.read_shift_capacity_snapshot` 和 `mes.equipment.read_calendar` 可在 `arguments` 中显式传入 `"report_empty_window": true`。只有查询通过原有的运行、站点、设备拓扑及适用的班次产能登记校验，且半开时间窗 `[开始, 结束)` 完整落在已提交运行历史内，才评估空窗。班次使用该次登记的起止时刻，设备日历使用冻结时区的当地整日。

窗口无可归属到该时间段的已提交活动证据时，返回 `ok: false` 和 `code: "NO_DATA_IN_WINDOW"`，响应不携带记录或标识。检查范围为同一绑定运行的整窗。该运行任一工位的业务事件、实际加工或生产台账可证明窗口有活动，跨窗口持续的故障也计入。预排停机、班表边界和设备状态投影本身不构成活动。窗外事件和无时间戳台账不参与判定。尚未完整提交的窗口或缺失事件历史时，继续返回原快照或日历。省略参数或传入 `false` 时始终沿用原查询行为。

越界与不存在的查询范围沿用 `NOT_VISIBLE`，单条工单查询保持统一的错误语义。未开放的操作及额外的站点、运行参数仍按原协议拒绝。 [P25-54 验收](acceptance/P25.md#已授权窗口无生产活动)

### 绑定运行的计划事件

当绑定运行的 W-A 版本启用 `planning_interventions` 时，`mes-world` 连接可在 `world.describe` 发现以下事件，并用 `world.subscribe` 从原游标续读。仅发布站点和运行绑定内已提交的业务事实。 [字段会签](https://github.com/Grant-Huang/MOM-MCP/issues/324)

| 事件 | `payload` |
| --- | --- |
| `urgent_work_order_inserted` | `work_order`、`priority`、`due_at`、`affected_work_orders` |
| `work_order_due_changed` | `work_order`、`priority`、`due_at`、`previous_due_at`、`effective_at` |
| `work_order_priority_changed` | `work_order`、`priority`、`due_at`、`affected_work_orders` |

受影响项含 `work_order`、`previous_rank`、`new_rank`，顺位从 1 起算。未知交期返回 `null`。历史 `mes.work_order.read_plan` 选择请求分钟之前或当分钟最新生效的交期，未到达的急单在更早时刻不可见。基础订阅和常规生产网关保持原来的事件范围。 [验收](acceptance/P25.md#急单与交期变更)

### 绑定运行的设备清单

在当前有站点绑定的 `mom-mcp stdio --world-protocol --world-run <运行ID>` 启动命令中加 `--world-equipment-list`。AgentPod 通过 v1.2 卡片发现 `mes.equipment.list`，使用 `world.query` 传 `{"operation":"mes.equipment.list","arguments":{}}`。站点与运行由受信启动方确定。

回包的 `data` 包含绑定运行编号 `run_id` 与按编号排序的 `equipment`。每项只返回 `equipment_id`、`equipment_type`、`work_center_id`。机型取冻结配置。W-A 的新运行可用 `wa-cnc@2` 获取 26 个资源及机型；旧版本缺机型时返回 `null`。分析查询和设备清单分别启用，均使用同一绑定。 [设备清单验收](acceptance/P25.md#w-a-设备清单269)

部署侧分别验证两个开关单独及同时启用、关闭时的工具发现、直接调用的字段白名单和越界拒绝。员工能否进入另一站点的连接由 AgentPod 的部署授权校验。 [部署联调命令与用例](acceptance/DEPLOYMENT_TEST_CHECKLIST.md#agentpod-绑定运行的分析与设备清单验收)

## 规范与一致性检查

线上格式、错误码、版本协商和一致性检查项 C01–C09 以 AgentPod 仓库的 `docs/WORLD_PROTOCOL.md` 为准。
AgentPod 可用 `server/world/conformance-cli.ts` 对带站点绑定参数的 `mes-world` 启动命令运行一致性检查。

## 已知限制

- 目前只映射 `work_order` 一种对象类型。按范围观察工单需要该场景版本提供工单列表工具。装配 v2（`assembly@2`）可用 `selection.id` 观察指定工单。


## v1.2 命名查询改造方案

AgentPod #49 将普通 MCP 工具作为底座，世界能力卡片作为可选扩展。MOM-MCP 负责把各来源的业务差异收敛为一致的操作。工单快照通过远程 HTTP 或 `--work-order-assistant` 连接时默认提供 v1.2 卡片，正式接入仍按双方会签流程推进。使用 `--no-world-card-v1-2` 时工单连接仅公开普通工具。以标准输入输出运行 `analysis_snapshot <授权快照.json>` 时，直接启动使用通用分析工具，加 `--world-card-v1-2` 可启用工单卡片和命名查询。 [AgentPod#49 草案](https://github.com/Grant-Huang/AgentPod/pull/49)

| 操作标识 | 普通 MCP 工具 | 参数与证据 |
| --- | --- | --- |
| `mes.work_order.find` | `find_work_order` | 按完整 `order_number` 查找，返回本授权快照中的 `reference`。 |
| `mes.work_order.read_delay` | `read_work_order_delay` | 使用上一步返回的 `reference`，读取交期、实际完工、超期时长和停工证据。 |

在启用卡片的连接上，`world.describe` 在 `capabilities` 中返回版本 1.2 的只读卡片。每项操作声明业务来源、字段、绑定范围、快照方式和原型成熟度。卡片修订号随卡片内容变化，快照时点由查询回包提供。普通入口保留原有回包，两种入口共用同一份授权快照与参数校验。

卡片用 `source.system` 标识来源系统，`source.label` 显示 OpenMES、Odoo 或 Carbon 等人读名称。受信启动方在来源绑定中可提供 `sourceInstance` 和 `sourceVersion`，读取器分别写入快照的 `source_instance` 和 `source_version`。实例别名应稳定且可公开，来源版本应随实际采集的上游版本一同核实。旧快照可继续使用，缺实例时省略，缺版本时显示 `unknown`。授权站点仍由操作范围声明。合并多条绑定时，这两项信息必须一致。

界面使用查找结果的 `work_order` 或迟交证据中的 `evidence.due.production.work_order` 显示工单号。`reference` 通过 `from` 在查询之间传递。跨系统编号的有效范围和对账规则会签前，卡片的 `identifiers` 保持为空。

调用 `world.query` 的两步参数示例：

```json
{"operation":"mes.work_order.find","arguments":{"order_number":"WO-123"}}
```

```json
{"operation":"mes.work_order.read_delay","arguments":{"reference":"ORDER-123"}}
```

成功回包含 `ok: true`、`protocol_version: 1`、`operation`、`data`、`as_of` 和 `truncated: false`。其中 `data` 透传普通入口的业务结果，`as_of` 取该结果的 `observed_at`。卡片和命名查询的序列化回包上限为 64 KiB，超限时返回 `WORLD_UNAVAILABLE`。

失败回包含 `ok: false`、`protocol_version: 1`、`code` 和 `message`。返回 `INVALID_ARGUMENT` 时可带 `field`，写明来源不接受的参数名，不带参数值。权限外及不存在的工单统一返回 `NOT_VISIBLE`，不能据此推定技术缺口。未知操作、非法参数和快照内存在多个同号工单时返回 `INVALID_ARGUMENT`。普通入口在同号歧义时仍返回 `AMBIGUOUS`，不返回任何候选引用。加 `--world-work-orders-disconnected` 可明确声明工单来源映射已暂停，卡片将两个操作标为 `not_connected`，不列出对应普通工具，命名查询返回 `UNSUPPORTED_CAPABILITY`。可见工单数为零的已连接快照仍可查询，结果为 `NOT_VISIBLE`。

### 受信执行通道的管理者读回包

`--world-execute` 与 `--world-protocol` 互斥，因此五桌面管理者工具不能挂在同一进程的 `world.query` 上，也不出现在该连接的 `world.describe` 卡片上。分页类 `limit`（如 `read_equipment_overview`、`read_quality_disposition_queue`、`read_quality_cohort`）在工具 `inputSchema` 中声明 `minimum=1`、`maximum=100`，与目录校验同源；越界在调用前被拒绝。受信执行下已发布的管理者只读工具（设备 / 质量 / 仓库 / 计划 / 精益的 `read_*`，以及 `read_production_trend`、`read_events`）在 `tools/call` 成功与失败时均包一层与上节 `world.query` 同形的信封：

- 成功：`data` 为普通入口业务体（仍含内层 `ok` 与业务字段）；`operation` 为工具名；信封 `as_of` **始终为 RFC3339 字符串**（禁止把整数 `committed_minute` 直接写入）：优先取业务体已有的字符串 `as_of` / `observed_at`；否则用运行冻结的 production-start 加上 `committed_minute` 换算（与归档世界 / 部署桥一致）；再否则为观测时刻。
- 失败：外层仅 `ok: false`、`protocol_version`、`code`、`message`，`INVALID_ARGUMENT` 时可另带 `field` 写明参数名；保留既有业务码（如 `RUN_NOT_FOUND`、`INVALID_ARGUMENT`），不泄露内部细节。
- 写工具、推进与场景网关回包不加信封；工具列表不新增 `world.*`，发现面不因信封而扩大。

旧客户端若直接读顶层业务字段，需改为读 `data` 或按 `protocol_version` unwrap。 [外部桌面指南](EXTERNAL_ANALYSIS_DESKTOP_MCP_GUIDE.md) · [验收 P25-52](acceptance/P25.md#受信执行管理者读信封)

这个快照的对象类型、事件类型与写动作列表均为空，`world.observe` 和 `world.subscribe` 返回 `UNSUPPORTED_CAPABILITY`。模拟世界的独立入口仍按现行契约提供对象观察和事件续读。 [快照启动与验收](acceptance/REMOTE_MCP.md)

### 联调顺序

1. AgentPod 已实现 `cardVersion: "1.2"` 的命名查询和未知操作隔离。用实际部署连接复跑 v1.1 与 v1.2，核对两种卡片的显示和来源变化提示。
2. 双方会签确认同号歧义映射、结果大小上限与仅查询世界的通用入口行为。
3. 卡片用 `from` 声明引用依赖。AgentPod 按会话、世界和授权上下文跟踪引用，切换或撤权后清除记录。MOM-MCP 以当前授权快照再次核验引用，并保持普通只读客户端的调用约定。
4. MOM-MCP 本地已用同一隔离快照验证上述接口及权限。公网部署使用获授权的 HTTP 客户端复跑 C15–C19。 [现有远程验收](acceptance/REMOTE_MCP.md) · [工单迟交回读](acceptance/WORK_ORDER_DELAY.md)

## 只读接入与错误分类

只读客户端按 `tools/list`、`world.describe` 和已授权的最小查询验证连接。默认只读元数据；样例查询只在授权范围和参数齐全时执行。连接、发现、工具执行和结构校验分开记录。服务端对一次只读请求只调用下游一次，不自动重试。确定性拒绝、空集、缺证据、未授权和未知故障都不由服务端重试。重试预算由 AgentPod 控制。

| 结果 | 公开表现 | 服务端重试 |
| --- | --- | --- |
| 成功 | `ok: true` | 否 |
| 空集 | 成功回包中的空列表，或班次窗口 `NO_DATA_IN_WINDOW` | 否 |
| 缺证据 | 成功回包中的 `null`，返工覆盖为 `REWORK_FACTS_UNAVAILABLE` | 否 |
| 非法参数 | `INVALID_ARGUMENT` | 否 |
| 未接入 | 发现为 `not_connected` / `source_lacks_capability`，直调为 `UNSUPPORTED_CAPABILITY` | 否 |
| 不可见 | `NOT_VISIBLE` | 否 |
| 错误令牌 | HTTP 401 | 否 |
| 来源拒绝 | `ACCESS_DENIED` | 否 |
| 来源离线或上游超时 | `WORLD_UNAVAILABLE` | 否 |
| 限流 | 本机服务不产生 HTTP 429。联调夹具把它记为限流，默认不自动重试 | 否 |
| 结构异常 | 缺少既有协议字段 | 否 |

验证读取不推进游标、不改绑定、不发布。来源 A 离线后，另一个绑定仍只读取自己的来源。公开回包不含库路径、运行号、令牌或上游原文。命令：`python3 -B scripts/check_read_reliability.py`。样例见 [fixtures/read-reliability-samples.json](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/read-reliability-samples.json)。

## 分析读取说明

绑定运行的 v1.2 卡片在五域 18 项读取、`mes.production.read_shift_capacity_snapshot` 以及开启后的 `mes.lean.read_value_stream` 上增加可选对象 `analysis`，契约名为 `analysis_read@1`。该对象复用同一操作的 `id`、`parameters` 和 `fields`。`outputs` 固定为 `fields`，表示输出路径、类型和单位以卡片字段为准。说明补充业务问题、统计粒度、必需参数、证据条件和分页终止。`evidence` 为 `fields` 时，缺证据语义以卡片字段的 `null_means` 为准。`pagination` 为分页字段名，该字段为 null 时已到末页；没有分页字段时 `pagination` 为 null。`complete_analysis` 固定为 false。`authorization` 固定为 `discovery_status`：只有发现状态为 `enabled` 时才能调用，说明本身不授予权限，也不能代替 AgentPod 的最终授权判断。

质量总览可用时，返工仍可能缺证据。`rework.coverage` 为 `REWORK_FACTS_UNAVAILABLE` 时，件数、次数和占用分钟为 null，不能当成 0。覆盖为 `AUTOMATIC_FINAL_INSPECTION` 且次数为 0 时，0 是实测值。未接入操作保持 `not_connected` 和 `source_lacks_capability`，直接调用仍返回 `UNSUPPORTED_CAPABILITY`。说明中不含模板、种子、库路径或凭据。

旧客户端可以忽略 `analysis`。需要严格解析新增字段时，按 `analysis.contract` 识别 `analysis_read@1`。对照样例见 [fixtures/analysis-read-samples.json](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/analysis-read-samples.json)。验收见 [P25-62](acceptance/P25.md#分析读取契约)。

以下八项读取另以 `produces` 声明产出契约，对接方可按契约匹配读取，不必记住操作编号。契约只标识既有回包的结构，不改变参数、字段和数值；回包结构有不兼容变化时升版本号。

| 操作 | `produces` |
| --- | --- |
| `mes.equipment.list` | `equipment_list@2` |
| `mes.equipment.read_overview` | `equipment_overview@2` |
| `mes.equipment.read_state_intervals` | `equipment_state_intervals@2` |
| `mes.lean.read_overview` | `lean_overview@2` |
| `mes.planning.read_orders` | `planning_orders@2` |
| `mes.planning.read_overview` | `planning_overview@2` |
| `mes.warehouse.read_inventory_cycle_count` | `inventory_cycle_count@2` |
| `mes.warehouse.read_inventory_window` | `inventory_window@2` |

开启 `--world-shift-attainment` 后，同一说明也附在 `mes.production.read_shift_attainment` 上。该项分页字段为 `next_offset`。开启 `--world-quality-yield` 后，同一说明也附在 `mes.quality.read_yield` 上。开启 `--world-quality-measurements` 后，同一说明也附在 `mes.quality.read_measurements` 上，分页字段为 `next_offset`。开启 `--world-lot-genealogy` 后，同一说明也附在 `mes.quality.read_lot_genealogy` 上，分页字段为 `next_after_edge_id`。
开启 `--world-shift-attainment` 后，同一说明也附在 `mes.production.read_shift_attainment` 上。该项分页字段为 `next_offset`。开启 `--world-quality-yield` 后，同一说明也附在 `mes.quality.read_yield` 上。开启 `--world-quality-measurements` 后，同一说明也附在 `mes.quality.read_measurements` 上，分页字段为 `next_offset`。开启 `--world-quality-spc` 后，同一说明也附在 `mes.quality.read_spc` 上。开启 `--world-process-series` 后，同一说明也附在 `mes.equipment.read_process_series` 上，分页字段为 `next_offset`。开启 `--world-energy-efficiency` 后，同一说明也附在 `mes.equipment.read_energy_efficiency` 上。场景登记了多个工艺采样点时，`mes.equipment.read_process_series` 的 `point_id` 在卡片上为必填，并以 `enum` 列出可选点位；只有一个采样点时可省略。

## 证据包（第一版）

把“一次取齐数据”和“写分析”分开的契约，名称为 `evidence_pack@1`。线上格式、检查短码、错误码和时限以 AgentPod 仓库的 [docs/EVIDENCE_PACK.md](https://github.com/Grant-Huang/AgentPod/blob/main/docs/EVIDENCE_PACK.md) 为准。本节写 MOM-MCP 的实现和边界。

**开启**：在 `kind` 为 `run` 的绑定里加 `"evidence": true`，默认关闭。开启后卡片声明 `evidence`，工具列表增加 `world.prepare_evidence` 和 `world.read_evidence`。未开启的绑定不增加工具，调用这两个名字按未知工具拒绝。

```json
{"mes":{"kind":"run","instance":"line-A","db":"runs.sqlite","run":"RUN-ID","site":"SITE-A","settings":"settings.sqlite","desktops":{"equipment":true},"evidence":true}}
```

**已支持的读取**

| 操作 | 视为覆盖缺口 | 视为缺值 | 空列表 | 需要核对口径的字段 |
| --- | --- | --- | --- | --- |
| `mes.equipment.read_state_intervals` | 带 `gap_reason` 的区间 | 缺少故障、待料或换型原因 | 不能证明没有停机 | `items.state` |
| `mes.planning.read_orders` | 无 | 缺交期、缺合格完工时间 | 台账完整，可以说“没有” | `items.outcome` |
| `mes.warehouse.read_inventory_window` | 期初或期末为空 | 无 | 不能证明没有库存 | `items.window.issued`、`items.window.closing` |

发布了[客户文件](#客户文件)时，每个文件的查询也能放进证据包。其他操作返回 `UNSUPPORTED_CAPABILITY`，仍用 `world.query` 读取。新增一项前，先核对它的分页、覆盖和缺值规则，再登记到 `src/evidence.rs` 的 `READERS`。设备状态区间保留原始起止时间，可能早于窗口起点，计算时长时要按窗口截断。

- **取数**：参数校验、授权和错误与直接调用 `world.query` 一致，来源指出参数名时失败项也带 `field`。服务端沿同一筛选条件读到末页，最多 50 页、每页 100 行，超出标 `TRUNCATED`。清单里带 `limit`、`cursor`、`offset` 等分页参数时返回 `INVALID_ARGUMENT`。
- **检查**：各页 `consistency_token` 不同，或来源拒绝续读时，标 `SNAPSHOT_CHANGED`，整条不可用。全部是覆盖缺口时也不可用。其余规则见上表。
- **映射**：`mapping.version` 取卡片的映射版本。状态或交期结果出现该版本不认识的取值时，保留原值，列入 `mapping.unmapped` 并标 `UNMAPPED_VALUES`，不猜测。
- **清洗**：只有[客户文件](#客户文件)在导入时清洗，去掉的行数写进 `cleaning`。其他来源没有合计行和重复行，`cleaning` 为空数组。
- **保存**：只放内存，不写库、不写日志，60 分钟后失效。同时最多 16 包，每包最多 4 MiB，超出返回 `EVIDENCE_LIMIT`，不提前清掉未到期的包。
- **每次读取都重查**：先核对卡片版本，再用原参数读一行，确认操作仍开放。被拒绝时删除该包。到期、重启、被拒绝与不存在都返回 `EVIDENCE_EXPIRED`。来源暂时不可用时返回 `WORLD_UNAVAILABLE`，保留该包。
- **边界**：读取不推进运行、不改绑定、不发布。证据包不含运行编号、种子、库路径和凭据，也不接收附件、网页或会话内容。

### 口径核对记录

客户说的“停机时长”是否等于来源里的某个字段，由 FDE 核对后登记。绑定里加 `"alignment": "alignment.json"` 指定记录文件，路径相对启动目录，需同时开启 `evidence`。

```sh
python3 -B scripts/evidence_alignment.py --binding mes.json list
python3 -B scripts/evidence_alignment.py --binding mes.json record --record stop-time \
  --operation mes.equipment.read_state_intervals --field items.state \
  --metric 停机时长 --definition "只算故障和维修，不含换型" --status confirmed --by FDE-7
python3 -B scripts/evidence_alignment.py --binding mes.json import --file agentpod-metric-checks.json
```

`import` 登记 AgentPod“指标口径核对”导出的文件，由维护者在本机执行，没有对应的协议工具：

- 逐条用现场卡片重新核对绑定别名、映射版本和字段的名称、类型、单位、含义，不符的拒绝并写明原因，其余照常登记。有拒绝时命令以失败退出。
- 沿用导出文件里的编号和核对时间。内容没变的不产生新版本，比已登记更早的核对不能覆盖较新的。
- 只接受证据包支持的操作。

- 每次登记都新增一个版本，旧版本保留，最新版本生效。下一个证据包就会用到，不必重启服务。
- 绑定别名、映射版本或字段说明变化后，记录自动变成 `stale`，需要重新核对。
- 没有记录，或文件无法读取时，按 `unconfirmed` 返回。文件在启动时有错则拒绝启动。
- 记录只写定义，不写业务数值和客户数据。`confirmed_by` 只留在文件里，不返回给客户端。文件没有加密，也没有登录校验，由部署方控制谁能修改。

`world-adapter` 发布的卡片都带 `source.instance`，用来区分数据来自哪个绑定。运行和自带来源实例的快照保留原值；Odoo 和没有填写来源实例的快照取 `binding.id`，这两类卡片的版本因此变化一次。

验收执行 `cargo test --lib evidence`、`python3 -B scripts/test_evidence_alignment.py` 和 `python3 -B scripts/run_five_domain_template.py verify`。最后一项用真实运行核对三项读取的行与普通查询相同、指纹可重复、登记口径后立即生效、运行没有推进、重启后失效。未验证 HTTP 部署和真实工厂数据。

## 已确认的业务知识

绑定里加 `"knowledge": "knowledge.json"` 后，卡片增加只读查询 `mes.knowledge.read_confirmed`，契约为 `confirmed_knowledge@1`，返回由人确认过的指标口径、名称对应、规则和处置经验。默认关闭，只支持 `run` 绑定，路径相对启动目录。

```sh
python3 -B scripts/confirmed_knowledge.py --binding mes.json import --file agentpod-knowledge.json
python3 -B scripts/confirmed_knowledge.py --binding mes.json list
python3 -B scripts/confirmed_knowledge.py --binding mes.json remove --id <编号>
```

- 导入的是 AgentPod“知识候选”里 FDE 确认后导出的文件，由维护者在本机执行。没有对应的协议工具，AgentPod 和模型都不能写入。
- 首次启动前先执行一次 `import`：配置了 `knowledge` 而文件不存在或格式不对时，服务拒绝启动。之后的导入和删除立即生效，不必重启。
- 同一编号再次导入时更新，内容没变不改动，较早的确认不能覆盖较新的。不合格的条目拒绝并写明原因，其余照常导入，命令以失败退出。在 AgentPod 撤回确认不会自动删除，需用 `remove`。
- 最多 200 条。返回主题、内容、适用范围和确认时间，不接受参数。运行中文件无法读取时返回 `WORLD_UNAVAILABLE`。
- 能查询这个连接的人都能读到，导入前要去掉人名、客户数据和一次性数值。脚本不检查这些内容，文件没有加密。
- 知识只是文字，不改变任何读数，也不影响口径核对状态。

验收执行 `cargo test --lib knowledge`、`python3 -B scripts/test_confirmed_knowledge.py` 和 `python3 -B scripts/run_five_domain_template.py verify`。

## 客户文件

客户手工导出的表格要和业务数据合并计算时，由维护者导入，作为单独的只读查询 `mes.customer_file.<id>` 发布。它与来源并列，不混入也不替代来源的任何读数。默认关闭，只支持 `run` 绑定：在绑定里加 `"customer_files": "customer-files.json"`，路径相对启动目录。

```sh
python3 -B scripts/customer_files.py draft --file stops.csv > stops.json   # 生成说明草稿，由人补全
python3 -B scripts/customer_files.py --binding mes.json import --file stops.csv --description stops.json
python3 -B scripts/customer_files.py --binding mes.json list
python3 -B scripts/customer_files.py --binding mes.json remove --id stops
```

说明文件写明编号、名称、客户的导出时间，以及每一列的含义：

```json
{"id":"stops","label":"停机记录","exported_at":"2026-12-25T08:00:00+08:00","utc_offset":"+08:00","columns":{
  "设备":{"name":"equipment_id","type":"string","meaning":"设备编号","object":"equipment","aliases":{"老五轴":"5AX-02"}},
  "开始":{"name":"started_at","type":"datetime","meaning":"停机开始时间"},
  "分钟":{"name":"minutes","type":"number","unit":"分钟","meaning":"停机时长"}}}
```

- **格式**：只接受 UTF-8 的 CSV，首行为列名。Excel 需先另存为“CSV UTF-8”。最多 10 个文件，每个最多 5000 行。
- **只留写明的列**：说明里没有的列不保存，命令输出会在 `left_out` 列出。导入前去掉人名、电话等不需要的列。
- **对应到系统编号**：`object` 可填 `equipment`（设备）或 `work_order`（工单），导入时用绑定来源的现有编号核对。`aliases` 把客户叫法对应到系统编号，写错的编号会拒绝导入。对不上的值原样保留，列入 `unmapped`，证据包标 `UNMAPPED_VALUES`，不猜测。来源的编号以后有变化，要重新导入才会再核对。
- **清洗**：第一个非空单元格恰为“合计”“小计”“总计”“共计”或 total、subtotal、grand total 的行会去掉，行数记为 `drop_total_rows`。空白单元格按没有填写处理。重复行不处理。
- **不猜数值**：数字列出现“42分钟”“约30”，或时间列缺时分、缺时区时，整个文件拒绝导入，并指出行号。
- **生效**：导入和删除后要重启服务。首次启动前先执行一次 `import`；文件不存在或格式不对时，服务拒绝启动。
- **时间**：`as_of` 是说明里填写的导出时间，由导入的人负责，程序无法核实。标签写明“客户文件”和导出时间，不称为实时。
- **边界**：没有对应的协议工具，AgentPod 和模型都不能写入。能查询这个连接的人都能读到全部行。文件在磁盘上没有加密，由部署方控制访问。服务不替客户文件和来源做合并计算，只保证编号可以对上。

验收执行 `cargo test --lib customer_files`、`python3 -B scripts/test_customer_files.py` 和 `python3 -B scripts/run_five_domain_template.py verify`。未验证真实客户表格。

## 数据库来源

客户系统只能提供数据库访问时，由维护者编写映射，MOM-MCP 直接只读该库。支持 PostgreSQL 和 SQL Server，SQLite 用于模拟验证。**没有接过真实客户库**。接入客户的 SQL Server 时按[接入清单](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/SQL_SERVER_ONBOARDING.md)执行。范围、口径和后续阶段见[设计](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DATABASE_CONNECTOR_DESIGN.md)。

```json
{"mes":{"kind":"database","instance":"customer-a","mapping":"customer-a.json","database":{"driver":"odbc","dialect":"postgresql","connection_env":"MOM_CUSTOMER_DB"}}}
{"mes":{"kind":"database","instance":"customer-b","mapping":"customer-b.json","database":{"driver":"odbc","dialect":"sql_server","connection_env":"MOM_CUSTOMER_DB"}}}
{"mes":{"kind":"database","instance":"simulated","mapping":"customer-a.json","database":{"driver":"sqlite","path":"customer-a.sqlite"}}}
```

ODBC 来源需要 `cargo build --features odbc`，构建机安装 `unixodbc-dev`，部署机安装 unixODBC 和对应驱动。环境变量 `MOM_CUSTOMER_DB` 保存完整连接串，不写入绑定文件：

```text
Driver={PostgreSQL Unicode};Server=db.example;Port=5432;Database=mes;Uid=reader;Pwd=…;SSLmode=verify-full;
Driver={ODBC Driver 18 for SQL Server};Server=db.example;Database=mes;Uid=reader;Pwd=…;ApplicationIntent=ReadOnly;
```

账号须只有所需表或视图的 `SELECT` 权限，能写入时程序拒绝启动。映射中的表名须带模式名，如 `dbo.T_MO`。带时区的列用 `"type":"instant"`，不带时区的列用 `local_datetime` 并声明 `zone`。

```bash
mom-mcp database-check --binding binding.json   # 核对映射，输出结构摘要、列类型、索引、写入权限、未登记的代码、缺口和耗时
mom-mcp world-adapter --binding binding.json
```

| 查询 | 契约 | 需要映射的实体 |
| --- | --- | --- |
| `world.observe` 的 `work_order` | 无 | `work_order` |
| `mes.equipment.list` | `equipment_list@2` | `equipment` |
| `mes.equipment.read_overview` | `equipment_overview@2` | `equipment`，可选 `equipment_state`、`output` |
| `mes.equipment.read_state_intervals` | `equipment_state_intervals@2` | `equipment`、`equipment_state` |
| `mes.production.read_output` | `production_output@1` | `output` |
| `mes.production.read_approved_route` | `approved_process_route@1` | `process_route`（可选，未映射时不列出） |

- **状态**：没有映射的查询为 `not_connected`。表结构与确认时不同的为 `source_unavailable`，直接调用返回 `INVALID_SOURCE_RESPONSE`。
- **时间**：绑定为 `per_request`，时间上下文为 `live_source`。窗口 `[from, to)` 默认取截面前 1 天，最长 7 天，终点不能晚于截面。
- **截面**：映射了 `cutoff` 时为客户库声明的完整截止时刻，并写入 `business_as_of`。没有时为采集时刻。续页沿用首页的截面。
- **缺口**：`data_gaps` 按原因列出未计入的记录。`read_output` 的 `complete` 为假时，数量不完整。
- **工单**：`status` 是标准状态，`source_status` 是来源原值。未登记的状态码使 `status` 为空，`status_issue` 为 `unmapped`。
- **模拟数据**：来源名称取自映射的 `source_label`。模拟库必须在这里写明，因为时间上下文无法区分。

验收登记为 `ADAPTER-DATABASE-01`，执行 `cargo test --locked -p mom-database-connector` 和 `python3 -B scripts/check_database_connector.py verify`：

- **操作**：从一条 480 分钟的运行导出两套表结构不同的仿客户库，以同一程序和两份映射绑定，读取工单、设备、状态区间、总览和窗口产量。另用一份手工写定答案的小样本覆盖夏令时、冲销、重复关联和同号异厂。再提交非法参数，修改清单和表结构，最后删除库文件。
- **通过条件**：工单状态、设备资料、状态区间、当前状态和合格数量与原运行一致。其他工厂的同号记录和已删除记录不出现。未登记的状态码保留原值。重复出现的钟点不推算，计入缺口。冲销按原记录时刻扣减。带引号的参数不改变查询。清单变化后拒绝续页。结构变化只停用受影响的查询。库文件丢失时返回 `WORLD_UNAVAILABLE`，不含路径和表名。超时的查询在库内终止，连接不能写入。

`ADAPTER-DATABASE-02` 在真实的 PostgreSQL 16 和 SQL Server 2017、2019、2022 上重复以上内容，需要 Docker 和两种 ODBC 驱动：

```bash
bash scripts/test_databases.sh start   # 默认 2022，用 SQL_SERVER_VERSION=2017 或 2019 切换
cargo test --locked -p mom-database-connector --features odbc --test real_databases
cargo build --locked --features odbc --bin mom-mcp
python3 -B scripts/check_database_connector.py server --dialect postgresql
python3 -B scripts/check_database_connector.py server --dialect sql_server
bash scripts/test_databases.sh stop
```

- **通过条件**：手算样本和两套仿客户库的结果与 SQLite 一致。只读账号的增、删、改和建表均被数据库拒绝，账号可写时拒绝启动。超时的查询在数据库内终止。被锁的表不会使读取一直等待。连接被切断、数据库冻结或重启后，同一进程无需重启即可恢复。登录账号改用其他语言、日期格式和时区时结果不变。SQL Server 的账号由 `sql_server_reader.sql` 建立，只能查询专用架构的视图。`sql_server_structure.sql` 列出表、字段、键和说明，不含业务数据。

以上都是模拟数据，真实客户库未验证。

## 班次达成与交付偏差

`mom-mcp mes-world --world-shift-attainment` 在已登记 `analysis_plan.shift_capacity` 且已登记计划产品时，启用 `mes.production.read_shift_attainment`，契约为 `shift_attainment@2`。同时启用 `mes.production.list_shift_plans`（契约 `shift_plans@2`），列出能被上一项读取的产线、班次和开始日期：最近开始的在前，未开始的在后，`limit` 为 1–100（默认 50），用 `next_offset` 续页。调用方据此给用户候选值，不必让用户记编号。默认卡片和只开五域桌面的连接仍为 28 项操作。绑定 JSON 的 `desktops.shift_attainment` 与该开关同义，缺省为关闭。

逐单 `outcome` 是工单在 `snapshot_time` 的状态，与计划读取用词一致：`on_time`、`completed_late`、`not_qualified`（已报废）、`cancelled`、`overdue_open`，以及已合格但未登记交期的 `missing_due` 和已完工但缺合格时间的 `completion_time_unknown`。未完工且未超期的为 `pending_inspection` 或 `open`。`delivery.overdue_open` 只数到该时点仍未完工的超期工单，`inserted_open_quantity` 只数仍未完工的插单。班次合格量、达成率、分时段产量和 `delivery.completed_late` 仍只数本班次窗口内合格的工单，因此逐单为 `completed_late` 的数量可能多于 `delivery.completed_late`。

查询参数为 `line`、`shift`、`local_date`，可选 `plan_as_of`、`limit`、`offset` 和 `hourly_plan_assumption`。计划量取冻结班次需求。合格量统计班次窗内已提交的合格完工。待检量为已完工且尚未通过或报废的数量，包含已进入终检、检验尚未给出通过或报废的工单。仍在加工或装配的数量不计入待检。达成率为合格量除以计划量；计划量为零时达成率为 null，合格量仍返回实测值。差额为计划量减合格量。

现有登记只有整班计划。小时桶默认 `planned_quantity` 为 null，`hourly_plan_basis` 为 `shift_total_only`。调用方传入 `"hourly_plan_assumption":"linear"` 时，按已排分钟线性分摊，并标明 `linear_assumption`。可用分钟取该班次已排分钟；需求标准分钟在已登记节拍或人工工时时给出。

`plan_as_of` 选择该时点有效的交期快照。改期后仍可用较早时点复算原计划。未完成逾期与已完工迟交分开计数。工单按冻结路线从后向前取首个已登记产线的工位，优先实际指派工位。共享终检或装配工位未登记产线时继续向前查找。仅本线工单进入汇总和分页，指定工单时再取交集。待检按装配完工分钟进入班次窗，含起点、不含终点，且不得晚于提交分钟。范围依据见 `scope.order_line_basis` 与 `scope.pending_window_basis`。未下达且无路线的计划占位不参与统计。缺少已下达工单的产线依据或待检完工分钟时返回 `WORLD_UNAVAILABLE`。客户 OTIF 需要订单行、承诺日期、足量交付和签收依据；当前证据不足时 `otif` 为 null，`otif_status` 为 `unavailable`。

未开启开关时，直接调用返回 `UNSUPPORTED_CAPABILITY`。开启后缺少班次计划或产品登记时，发现为 `not_connected` / `source_lacks_capability`，直调同样拒绝。找不到产线、班次和日期组合时返回 `NOT_VISIBLE`。查询不推进运行时钟或事件游标。桌面可用 `buckets` 画计划实绩曲线，用 `capacity.load_rate` 表示负荷，用 `orders` 下钻到工单；`clues` 只列出关联记录类型，不把线索写成根因。

验收见 [P25-68](acceptance/P25.md#班次达成与交付偏差)。

## 班次产能快照

在按站点和唯一运行绑定的 `mes-world` 连接上，有已登记班次产能计划时，`world.describe` 会启用 `mes.production.read_shift_capacity_snapshot` 并声明 `produces: "shift_capacity_snapshot@2"`。调用 `world.query`，在 `arguments` 中传入 `line`、`shift`（代表该产线班次的锚点工位班次 ID）及 `local_date`（锚点班次的本站开始日期）。跨午夜仍使用开始日期。协议回包的 `data` 包含快照，`as_of` 为运行的最新已提交时刻。绑定运行有产能计划但找不到请求的产线、班次和日期组合时，返回 `NOT_VISIBLE`。运行未登记任何班次计划时，卡片显示 `not_connected`。

部署方通过已有 `register-scenario` 入口登记或发布新的场景版本，在 `analysis_plan.shift_capacity` 写入每条产线和日期的班次计划。场景拓扑须把工位归入产线。用受信生产连接通过已有 `create_item` 登记计划引用的产品及 `base_unit`，如 `each`。设备节拍记录使用同一单位。场景在库存策略中登记了该产品的单位时，节拍单位不一致会拒绝登记并列出两边的单位；产品单位到运行中才登记的，快照不给 `cycleTime`，改在该工序的 `standardTimeGap` 写明 `unit_mismatch` 和两边的单位。旧运行继续使用各自的冻结设置与场景版本。

以下是 `analysis_plan.shift_capacity` 中一条登记记录的结构。数值及编号仅用于示例。

```json
{
  "line": "LINE-A",
  "shift": "SHIFT-A",
  "local_date": "2026-01-16",
  "product": "FRAME",
  "routing_version": "route-1",
  "demand_quantity": 115,
  "plan_version": "PLAN-1",
  "work_order": "WO-1",
  "processes": [
    {
      "id": "machining",
      "headcount": 2,
      "mode": {
        "kind": "machine",
        "equipment_class": "vertical_mill",
        "devices": ["VMC-01", "VMC-02"],
        "enabled_devices": 2,
        "parallel_devices": true,
        "devices_per_person": {"value": 2, "evidence": "ATTEND-1"}
      }
    },
    {
      "id": "assembly",
      "headcount": 1,
      "mode": {
        "kind": "labor",
        "labor_minutes_per_unit": 2,
        "standard_source_ref": "LABOR-1"
      }
    }
  ],
  "personnel_pools": [
    {"id": "CREW-A", "headcount": 3, "skills": ["machining", "assembly"],
     "available": [{"start": 0, "end": 480}]}
  ],
  "qualification_source": "SKILLS-1"
}
```

- 设备节拍匹配已有 `analysis_plan.standards` 的设备类、工序 ID、工艺版本和产品单位。按每循环产出换算单件节拍，保留标准来源。人工工时以人分钟每单位登记，须有来源。工单交期仍由 `analysis_plan.due` 管理，快照按当前提交分钟读取对应版本。
- 人数池只含班组编号、人数、资格工序和班内可用时段，合计最多 500 人。数字端点是距班次起点的实际分钟。缺班组、资格、节拍、人工工时或照看比时省略相应字段。大于 1 的照看比缺依据时保留已登记比值，由宿主标为无法核验。只有所有工序的实际分配人数和设备工序的启用设备数齐备，才返回 `currentAllocation`。
- 班次以冻结站点时区换算为带偏移时刻。班内设备可用段取其各自工位日历，计划停机取 `analysis_plan.planned_stops`。故障从本运行已提交事件配对，跨班次开始的故障亦纳入，未恢复故障截至已提交时刻。已到班次起点时，`shiftEventCursor` 可交给同一连接的 `world.subscribe` 从该班次起点续读。产品主数据或锚点班次不可用时，返回不可用快照。查询不改动台账或游标。
- 响应沿用 World Protocol 的 64 KiB 上限，超限返回明确错误。撤回访问时关闭绑定进程。新运行使用无产能登记的场景版本时，卡片将该操作标为 `not_connected`。 [P25-36 验收](acceptance/P25.md#班次产能事实快照)

## 离线生产归档读取

仅部署方可为一个获准的归档库、站点和运行开启独立的归档连接。连接直接以只读模式访问已提交的归档。配置中使用归档记录的运行 ID，站点依据归档冻结设置核验。

```sh
target/debug/mom-mcp stdio --db /path/to/approved-archive.sqlite \
  --world-protocol --world-run "$MOM_ARCHIVE_RUN" --world-archive-reads \
  --production-site SITE-A --production-settings-db /path/to/settings.sqlite
```

`world.describe` 公布 `mes.production.read_archive_trend`。经 `world.query` 调用，或直接调用同一连接的 `read_production_archive`。两种入口的读取参数及业务数据相同，`world.query` 将业务数据放在 `data` 中。

- `from_minute` 与 `to_minute` 必填，按含起点、不含终点的窗口读已提交虚拟分钟。没有默认时间窗。每页最多 1,000 点，可传入较小的 `limit`。
- `world.describe` 卡片上的 `limit` 写出 `min_value=1`、`max_value=1000`，与工具 `inputSchema` 的 `minimum`/`maximum` 及服务端校验共用同一常量；越界（含 0 与 1001）返回 `INVALID_ARGUMENT`。没有真实上下限的整数参数不写边界，整数格式本身的上限也不写。可不填的窗口终点 `to_minute`（或 `to`）在卡片上说明“不能晚于来源的当前时刻；要读到现在就不填”，操作自带说明时以自带的为准。
- 返回窗口实际范围及 `committed_minute`。`series.key` 为 `good_output_cum`，单位为件。每段包含 `granularity`、`from_minute`、`to_minute` 与 `points`（`[分钟, 累计件数]`）。颗粒度为 `hour` 或 `minute`。小时点保持原始采样，衔接整点属于小时段。
- 有下一页时用同一请求窗口传入 `next_cursor`。续页保持首读已提交分钟，归档继续写入不会改变这一轮结果。
- `world.observe` 只返回绑定归档的已提交分钟。归档连接不暴露原始事件、内部状态、订阅或写入。旧连接不会发现归档查询。 [权限会签 #336](https://github.com/Grant-Huang/MOM-MCP/issues/336) · [P25-37 验收](acceptance/P25.md#离线生产归档的绑定只读) · [数值边界 P25-53](acceptance/P25.md#世界卡片与管理者读的-limit-数值边界)

## 受信仓库运行查询

带冻结站点设置且配置了 `warehouse_plan` 的运行，在受信执行连接中提供 `read_warehouse_overview`、`read_stock_position`、`read_inventory_window`、`read_material_readiness` 和 `read_inventory_cycle_count`。工具支持 `search_tools`、`describe_tool`、直接调用及 `call_tool`。嵌套查询沿用外层 `run_id`。绑定只读连接沿用既有字段清单。

盘点在提交盘点分钟时按当时业务提交顺序冻结账面、实点、盘差和账面轧差。场景的 `cycle_counts` 每项登记 `counted`（固定实点）或 `variance`（与冻结账面的差异，可为负）之一；登记差异时实点等于账面加差异，最低为 0，账面不可得时实点为空。账面轧差按从第 0 分钟到盘点分钟的确认时点窗口冻结，之后查询改用其他 `from_minute` 也不改写该值。确认后的调拨、入库、领用和退料冲销另记在 `corrections`，并写明被冲销的原凭证；更正只描述当前库存变化，不再次改写已冻结盘点。提交顺序无法还原时，`order_status` 为 `insufficient_commit_order`，账面和盘差为空。没有生产设置的运行若用 `advance_run` 一次跨过多分钟，中间分钟的盘点同样标记为 `insufficient_commit_order`。查询不推进时钟或业务游标。

仓库余额和齐套以当前已提交业务水位为准。收发存按 `from_minute` 与 `to_minute` 裁切，最长七天。续页使用 `next_offset`，同时传入上一页返回的 `business_cursor` 和 `committed_minute`，分别作为 `at_business_cursor` 与 `at_committed_minute`。续页保持筛选条件和时间窗一致。站点、运行或水位不符时拒绝。数量以业务单位的十进制字符串表示，缺少相应证据时字段为空。 [仓库口径与查询说明](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/WAREHOUSE_MANAGER_DESKTOP_DESIGN.md#mock-mes-投影与查询)

## 质量返工汇总

站点执行连接启用 `--world-quality-analysis` 后，可通过 `read_quality_overview` 和 `read_quality_cohort` 读取自动终检返工汇总。对外契约为 `quality_overview@2` 和 `quality_cohort@2`。起始时间可省略，此时读到截止时刻为止的最近七天，运行不足七天则从头读起；回包写明实际起点。两者返回 `rework` 总计，并在工序、设备和班次明细中采用相同字段。占机分钟按查询窗裁切，件数和次数按返工开始归属，结局按复检完成归属。未启用返工证据的运行返回空值与覆盖缺口。工单观察通过 `read_quality_observation` 查询。 [字段与时间口径](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/QUALITY_MANAGER_DESKTOP_DESIGN.md#返工汇总)

## 受信计划运行查询

对具有冻结站点设置，并配置 `analysis_plan` 或启用 `planning_interventions` 的制造运行，受信执行连接提供 `read_planning_overview`、`read_planning_orders` 和 `read_planning_changes`。工具支持发现、描述、直调和 `call_tool`。计划列表续页保留原筛选，并提供上一页的业务游标和提交分钟作为 `at_business_cursor` 和 `at_committed_minute`。历史交期按 `at_minute` 查询冻结版本和已提交的干预。同分钟先应用冻结版本，再按事件提交顺序应用干预。启用计划干预时，历史项目以 `event_cursor` 标识业务事件，包含 `urgent_inserted`、`due_revision` 或 `priority_change`。影响明细按 `impact.affected_orders` 返回已确认变化的邻居及前后顺位。事件未记录的原优先级、工位或顺位为 `null`。绑定只读连接沿用已有字段范围。 [计划看板验收](acceptance/P25.md#计划管理者看板)

### 桌面分页与换源

mes.planning.read_orders 的 next_offset 只在同一绑定、过滤条件和冻结窗口内有效。续页回传首读 data.business_cursor 为 at_business_cursor、data.snapshot_time 为 at_snapshot_time。INVALID_CURSOR 时丢弃已拼接页面并重新发现。比较 time_context.timeline_version、coverage.consistency_token、business_as_of 和水位类型，任一缺失或不符均停止拼接。offset 本身不标识来源，换源必须清空分页缓存。订阅 cursor 绑定运行，不可当业务游标使用。历史证据仍属于原绑定。captured_at 记录每次采集，不能替代业务截止。live 表示可重读，run_virtual_minute 仍按模拟时间推进。

SPC 属性图分页（#477、#516）

固定同一运行、窗口、筛选与基准，按 attributes.next_attribute_offset 传入 attribute_offset 续读，直到返回 null。p、np、c、u 四组 points 每页同步返回最多 24 条，attributes.point_count 为总点数。中心线及控制限仍按完整基准计算。复测用 python3 -B scripts/acceptance_chain_quality_516.py 核对跨页中心线和总数。

### 线束单件仿真路线

仅在站点绑定的 `wire-harness` 版本 1 运行上，经只读 world-adapter 查询 `mes.production.read_simulated_route`。参数为 `{"route_id":"wire-harness","revision":"1"}`。对外契约沿用运行卡的时间版本转换，为 `simulated_process_route@2`，成熟度 prototype。场景版本与契约版本分别计数。

返回固定场景的工序图，含 `status=simulated`、入口、节点和带条件的有向边。complete 仅表示图示包含此模型的工序路径。压接后、检测合格后、返工待复检及放行后，抽样失败均可转入隔离。导通不合格进入隔离，更换端子后须重新检测。放行还须无质量冻结。该图不代表某个序列号的实测轨迹或正式批准文件，不提供审批、生效证明。其他场景、批量模型及外部来源不借用这张图。

运行 `python3 -B scripts/check_harness_route.py` 检查隔离运行的发现、参数拒绝及有向边。可追加一个尚不存在的目录路径保留测试绑定 mes.json，供 AgentPod 仿真联调。不要将此绑定部署为生产来源。

## 已批准工艺路线

#584 选定 MES 为唯一权威来源。以下为建议的只读视图接口，现场字段尚待工艺部门和管理员核对。在 `database` 绑定的映射 `entities` 下配置，沿用站点过滤和只读账号检查。示意名称如下。

```json
{"process_route":{"from":"mes.route_view","key":"row_id","fields":{
  "route_id":{"column":"route_id"},"revision":{"column":"revision"},
  "document":{"column":"route_json"}
}}}
```

同一站点的编号和版本必须唯一，均为文本。视图须在同一读截面给出一份完整 JSON 文本。工艺部门须逐项核对以下出处并在受控渠道留档。

| 数据 | MES 视图须提供的依据 |
| --- | --- |
| route_id、revision、start、nodes（id、title） | 发布版本的编号、版本、入口及全量工序 |
| edges（from、to、kind、label） | 同版有向关系、类型 main / feedback / optional 和条件原文，含返修复检回路 |
| status | 正式审批结果，只有 approved 可返回 |
| effective | 查询时按 MES 当前时间、有效期和绑定站点适用范围判定 |
| complete、truncated | 来源对同一版本全部工序、关系及条件的完整性与截断声明 |

不得以常量填补缺失证据。缺少出处或站点范围无法表达时不配置映射。按数据库接入流程核对并登记 confirmed_schema。database-check 对该实体仅检查结构与权限。ODBC 文本列上限为 4000 个 UTF-16 单元，超限须拒绝，禁止裁剪。

`world.query` 示例参数为 `{"operation":"mes.production.read_approved_route","arguments":{"route_id":"R","revision":"01"}}`。仅接受完全匹配、已批准、当前生效、完整且未截断的单条记录。成功时 document 中的 truncated=false 移至外层，其余字段原样进入 data。入口必须可达全部工序。拒绝重复节点、重复边、悬空关系和空条件。来源离线或拒绝时不返回部分路线，也不切到仿真。

运行 `python3 -B scripts/check_approved_route.py` 只验证 SQLite 仿真。部署前需取得受限只读授权，在授权窗口用工艺部门独立批准样本核对每条关系、复检和放行条件，复验拒绝用例、发现与直调权限及离线行为。通过前保持 prototype，AgentPod 正式入口只接受 verified。撤销映射并重启绑定即可停用。
