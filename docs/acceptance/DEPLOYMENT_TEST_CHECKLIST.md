# 部署环境验收清单

AgentPod 是当前对接平台。以下项目交由部署 Agent 在获授权的目标环境复跑。旧 AgentDeck 用例保留为[历史兼容证据](LEGACY_HOST_GATE.md)。本地已验证回环连接、模拟预热和协议回归。部署签收使用实际发布地址、真实来源版本和受限身份，按下表逐项记录。

| 核查项 | 部署 Agent 的操作与通过条件 |
| --- | --- |
| **D1 外网 HTTPS 与代理边界** | 从获授权的外部网络用实际域名访问 `/mcp` 和 `/MCP`，证书可校验。正确令牌可初始化、列工具和读工单，缺失或错误令牌返回 401。确认代理只转发这两个路径，公开域名上的工作台、预热控制和内部文档不可访问，响应为 403 或 404。 [代理配置与验收](REMOTE_MCP.md) |
| **D2 AgentPod 实际工单闭环** | 在目标 AgentPod 注册一条 `mes-world` 连接，核对来源、站点和运行范围。用员工会话查询已知工单的迟交证据，检查能力发现、按号查找、引用读回和运行时间基。另绑定第二条获授权的运行，验证旧引用被拒绝。 [世界协议](../WORLD_PROTOCOL.md) |
| **D3 员工授权、撤权与快照替换** | 准备两个范围不同的真实只读身份及各自的授权快照、令牌和样本。两人分别能读回本范围工单，已知范围外与不存在都返回不可见。按部署流程撤权后，验证旧凭据、旧快照和客户端缓存不再提供已撤回范围。记录实际撤权路径及生效时间。 [工单权限验收](WORK_ORDER_DELAY.md) |
| **D4 三家来源的正式只读接线** | 在获批的 Odoo、OpenMES、Carbon 实例分别以受限身份读回授权工单并核对来源版本、记录范围、字段值和时间口径；另取公司或产线外的已知样本验证拒绝。按各来源已经确认存在的功能复核库存、质量、停机或交期证据，逐家记录结果。 [三源读取](ADAPTER_READ.md) · [运营字段验收](NATIVE_ANALYSIS_READS.md) |
| **D5 Carbon 完整库存路径** | 用两家公司各自的员工会话在完整 Carbon 部署中核对台账锚点和余额，再验证跨公司锚点不可见、越权余额函数调用返回 403。社区版 REST 与原生 MCP 的证据分别记录；原生 MCP 在具备对应权益的实例上验收。 [Carbon 完整环境验收](../ANALYSIS_WORKBENCH_DESIGN.md#carbon-完整环境验收) |
| **D6 部署主机的工作台与恢复** | 在部署主机由受信操作者从本机工作台检查默认首页、关于页、已发布文档导航及预热任务。跑一轮本地 Mock MES，复核进度、对账、首页选快照、异常下钻及服务重启后的快照读取，记录实际运行耗时和数据目录权限。可用预热接口示例复测 400、403 及正常提交。 [工作台验收](MOCK_PREHEAT_WORKBENCH.md) |
| **D7 外部 MES 写入预热** | 用获批的本机 Odoo 隔离库复测单机、单制造单的逐分钟写入、停机恢复、断线重试和 24 小时对账。用登记过的 OpenMES 隔离库复测相同时间边界，并核对原生领用、生产批完工和停机记录。Carbon 写入待接入。 [Odoo 启动与验收](MOCK_PREHEAT_WORKBENCH.md#odoo-隔离库预热) · [OpenMES 启动与验收](MOCK_PREHEAT_WORKBENCH.md#openmes-隔离库预热) |
| **D8 AgentPod 绑定运行的只读查询** | 用受限会话验证工单分析、设备清单和班次产能，复查跨运行及跨站点拒绝。 [启动命令与验收用例](#agentpod-绑定运行的分析与设备清单验收) |
| **D9 AgentPod 会议纪要、模型与桌面** | 在目标环境验证会议抽取与引文、智谱套餐调用、双世界桌面的生成与绑定，以及受控重试的用量记录。 [部署用例](#agentpod-会议纪要模型与桌面的补充验收) |

## #294 主线验收记录

合并提交 `549212cadc630ec6d973706ad33519464da4b2ac` 的主线持续集成（CI）三项均通过。包括 P25、文档路由、模拟制造执行系统（Mock MES）预热与工作台、适配器契约及追踪校验。分支推送曾在 P25 失败，主线运行通过。下列命令用于在实际部署环境签收。 [主线 CI](https://github.com/Grant-Huang/MOM-MCP/actions/runs/49154271351)

## AgentPod 绑定运行的分析与设备清单验收

将 `MOM_BOUND_RUN_ID` 和 `SITE-A` 替换为实际运行及其冻结站点。在 AgentPod 配置本机子进程，首项为可执行文件，其余逐项填入参数。准备有已批准的交期、标准节拍、设备停机及班次产能的运行样本，再准备同站点另一运行、其他站点运行和无站点绑定运行。

```sh
/opt/mom-mcp/bin/mom-mcp mes-world --db /srv/mom-mcp/runs.sqlite3 \
  --world-run "$MOM_BOUND_RUN_ID" --production-site SITE-A \
  --production-settings-db /srv/mom-mcp/site-settings.sqlite3
```

### 通过条件

`tools/list` 提供 `world.describe`、`world.observe`、`world.subscribe` 和 `world.query`。`world.describe` 声明卡片版本 `1.2` 和 28 项操作。用 `world.query` 传 `operation` 和 `arguments`，将下表的示例值换成获授权样本。

| `operation` | `arguments` 示例 | 回包 `data` 核对项 |
| --- | --- | --- |
| `mes.work_order.find` | `{"order_number":"WO-1"}` | `reference`、`work_order`、`site`、`source`、`committed_minute`；`line` 在绑定运行无产线别名时为 `null`。未知工单 `NOT_VISIBLE`。 |
| `mes.work_order.read_delay` | `{"reference":"<find 返回>"}` | `time_base` 为 `run_virtual_minute`；`evidence.due.production.deadline_minute` / `completed_minute`、`outcome`、`late_seconds`；墙钟字段为 `null`。停工史不可用时 `stop_evidence_status=unavailable`、`stops=null`，`missing` 列出缺项。 |
| `mes.work_order.read_plan` | `{"work_order":"WO-1","at_minute":0}` | 仅 `work_order`、`planned_quantity`、`quantity_unit`、`priority`、`due_minute`、`time_base`（固定 `run_virtual_minute`）。用变更前后两个有效分钟核对交期，`priority` 使用当前值。核对分钟 `0` 与缺交期 `null`。 |
| `mes.production.read_cycle_standard` | `{"equipment_class":"vertical_mill","operation":"machining","route_version":"A"}` | 对照已批准的节拍秒数、单位、数量及来源。找不到匹配登记时四个证据字段为 `null`。 |
| `mes.equipment.read_calendar` | `{"equipment_id":"VMC-01","local_date":"2026-03-08"}` | 对照当地时区、班次窗及计划停机窗。已确认无停机用 `[]`，缺少停机登记用 `null`。 |
| `mes.equipment.list` | `{}` | 核对绑定运行及按编号列出的设备、机型和工位。 |
| `mes.production.read_shift_capacity_snapshot` | `{"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"}` | 核对卡片状态 `enabled` 及 `produces: "shift_capacity_snapshot@1"`。对照班次、产品、工序、已提交时刻和 `data.time_base: "run_virtual_minute"`。 |

由受信操作者对照查询前后的运行提交水位，确认没有推进或写入。公开发现和回包只呈现获批的业务资料。

### 越界拒绝用例

| 尝试 | 预期结果 |
| --- | --- |
| 在未登记任何班次产能的运行上调用班次产能查询 | 卡片显示 `not_connected`，直调返回 `UNSUPPORTED_CAPABILITY`。有登记但请求组合未匹配时返回 `NOT_VISIBLE`。 |
| 在查询参数中夹带 `run_id` 或 `site` | 返回 `INVALID_ARGUMENT`，回包无目标运行资料。即使夹带当前绑定值也应拒绝。 |
| 查询授权运行内不可见的工单号或设备号 | 工单计划或设备计划日历返回 `NOT_VISIBLE`。用当前提交水位之后的 `at_minute` 查询工单计划，返回 `INVALID_ARGUMENT`。 |
| 启动参数中的站点与运行不符、运行不存在、缺生产绑定参数，或启用扩展时选用无站点绑定运行 | 进程退出，AgentPod 无法完成握手。保留受信启动日志供区分原因。 |
| 在 AgentPod 用受限员工身份访问未授权的另一站点连接 | 按部署的员工授权规则应不可发现或被拒绝，且无目标数据回包。若目标环境缺少双身份或第二站点，将此项记为阻塞。 |

### AgentPod 会议纪要、模型与桌面的补充验收

使用已包含本节所列修订的 AgentPod 部署，记录实际提交或发布版本。桌面用例复用 D8 的受限员工会话和站点绑定，从两个已获授权的世界读取数据。使用不同业务域，例如绑定站点的模拟运行 `mes` 和批准的只读 `erp`。先用各自的能力卡片和直接查询确定可见样本、参数名与预期回包，再生成桌面。会议转写使用脱敏或合成样本。表中的受控故障在隔离验收环境用可控端点复现，真实模型及业务读回另行记录。

| 用例 | 操作 | 通过条件 |
| --- | --- | --- |
| **D9.1 长转写抽取与引文** | 用一份带说话人、时间戳和可核对引文的转写，使正文按预算至少切成 3 片。轻量档选 DeepSeek Flash，确认请求明确关闭思考。用包含长发言的样本复核实际片长。 [会议管线](https://github.com/Grant-Huang/AgentPod/issues/87) | 3500 输出 Token 预算下，关思考时含重叠的原文片段不超过 1900 字符。思考开启或能力未知时，另测 800 字符上限。真实关思考用例的 3 个目标片段均成功抽取。抽检原文引文，匹配率至少 95%，以核对通过数除以抽检数；不匹配的陈述不得标成已核对证据。轨迹显示轻量档抽取、强推理档归并与渲染。 |
| **D9.2 抽取耗尽与单片容错** | 在隔离环境让一个片段首次返回空正文且 `finish_reason=length`。使用支持关闭思考、初次实际开启思考的轻量模型配置。分别复现重试成功和重试后仍失败两种情况。 [抽取重试](https://github.com/Grant-Huang/AgentPod/issues/87) | 同一轻量模型仅关思考重试一次。步骤明细能看到片段编号、结束原因、输出 Token，及供应商提供时的思考 Token；两次已返回的用量合计。两次均失败时列出失败片段，其余成功片段仍生成纪要。轨迹中无强推理模型接管抽取。 |
| **D9.3 智谱套餐与 MiniMax 预设** | 在模型网关新选智谱，检查两档的默认地址和预设，再从实际部署使用获准的 Coding Plan 套餐 Key 发一条短请求。另切换 MiniMax，核对两档首项。 [模型目录](https://github.com/Grant-Huang/AgentPod/issues/92) | 智谱两档默认地址为 `https://open.bigmodel.cn/api/coding/paas/v4`，轻量预设只有 `glm-5.3-flash`，强推理预设为 `glm-5.4`。以实际采用的两档分别验证非空回包及服务商侧的套餐用量记录。MiniMax 轻量首项为 `MiniMax-M3`，强推理首项为 `MiniMax-M4`，后者保留 `MiniMax-M3.1-Flash` 为备选。记录余额、套餐资格或网络阻塞，预设显示与真实调用分开判定。 |
| **D9.4 桌面空规格、双世界参数与读回** | 用部署环境的两档模型和两个世界完成设计对话、生成预览、预览调用、固化及运行态调用。准备一张模拟运行的可见工单和一条已授权的 ERP 库存行。隔离复跑时让首个设计模型返回空规格，并让生成的 Manifest 带一个卡片未声明的参数，例如卡片声明 `order_number` 时返回 `work_order_no`。 [双世界实测问题](https://github.com/Grant-Huang/AgentPod/issues/93) | 空规格用另一个已配置端点重试一次。仍为空时保留此前规格并提示切换模型。生成的 Manifest 参数与可见卡片一致，别名得到规整或不匹配项被移除并在预览告警。核对页面实际发参，正确参数在预览和固化后都能读回授权样本，未声明参数仍被卡片拒绝。用超出绑定运行的工单号查询时，桌面如实显示不可见。记录两世界的来源和数据口径，禁止用示例值补缺。 |
| **D9.5 页面截断与用量** | 分别跑一遍纯本地配置和本地加云端的配置，核对设计对话与页面生成所用档位。隔离复跑给页面生成首次返回 `finish_reason=length`，随后返回可解析页面。再复跑两次均截断的情况。 [桌面管线策略](https://github.com/Grant-Huang/AgentPod/issues/94) | 页面生成预算为 16384 输出 Token，截断后在同一端点以最低可用思考强度重试一次。成功时拿到可预览的完整页面；仍截断时明确报错并无候选可固化。两次已返回的用量均计入，规格校验、参数规整、固化和桌面业务调用阶段无额外模型请求。 |

## 回传记录

回传每项的通过、失败、阻塞或未执行状态，并附 MOM-MCP 与 AgentPod 版本、上游版本、时间、经脱敏的请求及结果、必要的截图或日志和复跑条件。D8 同时记录启用的开关、运行所属站点、场景版本以及允许与拒绝的实际回包。凭据留在部署方密钥设施，样本使用获授权或脱敏记录。任一部署项缺少前置条件时标为阻塞，保留本地验收结果供对照。

D9 另附实际端点和模型档位、片数与片长、引文匹配分子和分母、按次的结束原因与 Token，以及至少一个成功和一个拒绝的桌面调用记录。真实部署结果与受控故障结果分别注明环境。只回传脱敏轨迹和用量，不记录密钥或完整原文。

## 绑定运行的远程 MCP 验收

以与 stdio 相同的运行、站点及桌面开关启动 HTTP 候选入口。对比两条测试连接的 v1.2 能力卡片和班次产能回包。用独立的已认证客户端交叉复用同运行的工单引用，并用跨运行参数验证拒绝。

使用 AgentPod `server/world/conformance-cli.ts --url <验收地址> --token-env MOM_MCP_TOKEN` 检查 C01–C19。复跑 D1 的两个公开路径、缺失及错误令牌、未授权 Host 及带 `Origin` 请求。记录不含令牌的结果，验证卡片与 stdio 一致，响应为 `no-store`，超出 8192 字节请求体得到 413。公网源站切换须核对数据范围并获得负责人确认。 [发布与回退步骤](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md#运行入口的-http-发布)

## 制造运营桌面的 AgentPod 验收

1. 在获授权的部署环境绑定一条满足五域前提的模拟运行。逐域启用 [五桌面启动开关](../WORLD_PROTOCOL.md#统一入口的制造运营桌面)，核对唯一的 `mes` 连接始终发布 28 项操作。未开启的操作应为 `not_connected`，直接调用应返回 `UNSUPPORTED_CAPABILITY`。
2. 提交运行分钟后，从同一 AgentPod 连接分别读取设备、质量、仓库、计划和精益总览，按[桌面对接指南](../EXTERNAL_ANALYSIS_DESKTOP_MCP_GUIDE.md#5-按桌面的工具与拼装建议)核对面板，记录来源时间基与提交水位。只开放精益时，确认缺少授权的跨域瓦片为空并标出缺口。
3. 从计划的在制或积压行选取实例工单并打开精益阶段下钻。模板号应返回 `WORK_ORDER_NOT_FOUND`。记录部署版本、每域脱敏结果、至少一次拒绝回包和桌面截图。用同一连接读取已登记班次产能。 [P25-56 本地对照](P25.md#制造运营桌面的统一读取)
