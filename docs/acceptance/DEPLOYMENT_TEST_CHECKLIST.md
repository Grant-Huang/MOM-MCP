# 部署环境验收清单

AgentPod 是当前对接平台。以下项目交由部署 Agent 在获授权的目标环境复跑。旧 AgentDeck 用例保留为[历史兼容证据](LEGACY_HOST_GATE.md)。本地已验证回环连接、模拟预热和协议回归。部署签收使用实际发布地址、真实来源版本和受限身份，按下表逐项记录。

| 核查项 | 部署 Agent 的操作与通过条件 |
| --- | --- |
| **D1 外网 HTTPS 与代理边界** | 从 AgentPod 所在网络用实际域名访问 `/mcp` 和 `/MCP`，证书可校验。正确令牌可初始化、列工具和读工单，缺失或错误令牌返回 401。确认代理只转发这两个路径，公开域名上的工作台、预热控制和内部文档不可访问，响应为 403 或 404。 [代理配置与验收](REMOTE_MCP.md) |
| **D2 AgentPod 实际工单闭环** | 在目标 AgentPod 注册连接，从设置页核对来源标签、实例、版本与授权范围。用员工会话提问一张已知迟交工单，验证能力发现、按号查找、使用返回引用读回证据、显示其来源和观测时间，并和普通只读工具对照。用获批的替换实例或升级快照验证来源变化提示；切换来源或会话后，旧引用应被拒绝。 [世界协议](../WORLD_PROTOCOL.md) |
| **D3 员工授权、撤权与快照替换** | 准备两个范围不同的真实只读身份及各自的授权快照、令牌和样本。两人分别能读回本范围工单，已知范围外与不存在都返回不可见。按部署流程撤权后，验证旧凭据、旧快照和客户端缓存不再提供已撤回范围。记录实际撤权路径及生效时间。 [工单权限验收](WORK_ORDER_DELAY.md) |
| **D4 三家来源的正式只读接线** | 在获批的 Odoo、OpenMES、Carbon 实例分别以受限身份读回授权工单并核对来源版本、记录范围、字段值和时间口径；另取公司或产线外的已知样本验证拒绝。按各来源已经确认存在的功能复核库存、质量、停机或交期证据，逐家记录结果。 [三源读取](ADAPTER_READ.md) · [运营字段验收](NATIVE_ANALYSIS_READS.md) |
| **D5 Carbon 完整库存路径** | 用两家公司各自的员工会话在完整 Carbon 部署中核对台账锚点和余额，再验证跨公司锚点不可见、越权余额函数调用返回 403。社区版 REST 与原生 MCP 的证据分别记录；原生 MCP 在具备对应权益的实例上验收。 [Carbon 完整环境验收](../ANALYSIS_WORKBENCH_DESIGN.md#carbon-完整环境验收) |
| **D6 部署主机的工作台与恢复** | 在部署主机由受信操作者从本机工作台检查默认首页、关于页、已发布文档导航及预热任务。跑一轮本地 Mock MES，复核进度、对账、首页选快照、异常下钻及服务重启后的快照读取，记录实际运行耗时和数据目录权限。可用预热接口示例复测 400、403 及正常提交。 [工作台验收](MOCK_PREHEAT_WORKBENCH.md) |
| **D7 外部 MES 写入预热** | 现阶段三家目标在界面均置灰。只有目标系统具备已审批的隔离测试实例和写入驱动时，才执行主数据读回、逐分钟写入、重复请求、失败停机和读回对账。当前按阻塞记录，部署联调以只读检查为准。 [Odoo 隔离验证计划](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/acceptance/ODOO_SIMULATION_LOCAL.md) |

## #294 主线验收记录

合并提交 `549212cadc630ec6d973706ad33519464da4b2ac` 的主线持续集成（CI）三项均通过。包括 P25、文档路由、模拟制造执行系统（Mock MES）预热与工作台、适配器契约及追踪校验。分支推送曾在 P25 失败，主线运行通过。下列命令用于在实际部署环境签收。 [主线 CI](https://github.com/Grant-Huang/MOM-MCP/actions/runs/49154271351)

## 三条连接命令

将二进制和文件路径替换成部署机上的实际路径。两个运行 ID 必须来自对应的运行库。`SITE-A` 是示例站点，需替换成运行创建时冻结的站点。AgentPod 将下列命令作为本机子进程，通过标准输入输出完成握手。

### 1. 授权工单快照

```sh
/opt/mom-mcp/bin/analysis_snapshot /srv/mom-mcp/approved-snapshot.json \
  --world-card-v1-2
```

- 通过条件为 `world.describe` 回包的 `capabilities.card_version` 等于 `"1.2"`。用 `world.query` 执行 `mes.work_order.find` 按完整工单号查找，再将返回的 `data.reference` 交给 `mes.work_order.read_delay`。核对交期、实际完工状态、迟交时长、来源和观测时间 `as_of`。
- 拒绝条件为已知范围外工单和范围外的工单引用返回 `NOT_VISIBLE`。本地 D3 对照可使用两份明确标为合成的样本，分别核对串查及旧引用。实际部署使用获授权的快照和受限身份。 [双快照复测](REMOTE_MCP.md#本地双快照对照)

### 2. 已绑定站点的模拟运行

```sh
/opt/mom-mcp/bin/mom-mcp stdio --db /srv/mom-mcp/runs.sqlite3 \
  --world-protocol --world-run "$MOM_BOUND_RUN_ID" \
  --production-site SITE-A \
  --production-settings-db /srv/mom-mcp/site-settings.sqlite3
```

- 通过条件为握手成功，`world.describe` 返回 `capabilities.access_mode = "evented"`。通过 `world.observe` 的 `selection.id` 读取该运行中的指定工单，再用返回的 `cursor` 调用 `world.subscribe`。空事件页可通过，`next_cursor` 应与传入值一致。读取现有运行时可省略 `--production-start`。
- 拒绝条件为缺少两项生产参数、只提供其中一项、或指定另一有效站点时，进程退出且无法完成握手。部署者可通过受信启动日志区分缺生产参数和站点不匹配。 [站点绑定规则](../WORLD_PROTOCOL.md#模拟运行入口)

### 3. 未绑定站点的模拟运行

```sh
/opt/mom-mcp/bin/mom-mcp stdio --db /srv/mom-mcp/runs.sqlite3 \
  --world-protocol --world-run "$MOM_UNBOUND_RUN_ID"
```

- 通过条件为省略生产参数即可握手，并通过指定工单观察与事件续读检查。
- 拒绝条件为使用不存在的运行 ID 时无法启动，或将 `--world-card-v1-2` 传入 `mom-mcp stdio` 时出现未知参数错误。

回传每项的通过、失败、阻塞或未执行状态，并附 MOM-MCP 与 AgentPod 版本、上游版本、时间、经脱敏的请求及结果、必要的截图或日志和复跑条件。凭据留在部署方密钥设施，样本使用获授权或脱敏记录。任一部署项缺少前置条件时标为阻塞，保留本地验收结果供对照。
