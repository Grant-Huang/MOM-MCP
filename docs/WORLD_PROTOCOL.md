# 世界协议服务

`stdio --world-protocol --world-run <RUN>` 启动一个只服务单个运行的只读进程，向外部 Agent 平台暴露三个工具：

| 工具 | 作用 |
|---|---|
| `world.describe` | 返回协议版本、接入档位（`evented`）、对象类型（`work_order`）和快照一致性（`per_source`） |
| `world.observe` | 按对象类型读取快照；先读事件游标再读业务数据，因此事件最多重复、不会遗漏，调用端按事件标识去重 |
| `world.subscribe` | 按游标续读事件，空页也返回下一游标，游标对调用端不透明 |

## 边界

- 进程启动时绑定运行并校验其存在，运行不存在或缺少 `--world-run` 时拒绝启动。协议里没有运行编号参数。
- 只有三个只读工具，不提供网关工具、场景控制工具和写入工具。预留的写入工具名不可调用。
- 事件游标读取直接走内部分发，不受公开网关 `read_events` 的 `after ≤ 10000` 限制；无效或越界游标统一返回 `CURSOR_EXPIRED`。
- 底层读取失败统一报 `WORLD_UNAVAILABLE`，不透传内部细节，也不以缓存或空结果顶替。
- 与 `--scenario-tools`、`--world-read-only`、`--world-execute`、`--control-tools`、`--world-read-run` 互斥。

## 规范与一致性检查

线上格式、错误码、版本协商和一致性检查项 C01–C09 以 AgentPod 仓库的 `docs/WORLD_PROTOCOL.md` 为准。
一致性检查可在 AgentPod 中用 `npx tsx server/world/conformance-cli.ts -- <本程序> stdio --world-protocol --world-run <RUN>` 运行。

## 已知限制

- 目前只映射 `work_order` 一种对象类型，设备、库存、质量尚未接入。
- 尚未验证与生产站点绑定的运行（`--production-site`）组合使用的路径。


## v1.2 命名查询改造方案

AgentPod #49 将普通 MCP 工具作为底座，世界能力卡片作为可选扩展。MOM-MCP 负责把各来源的业务差异收敛为一致的操作。以下方案基于现有工单迟交读取，完成双方会签后实施。 [AgentPod#49 草案](https://github.com/Grant-Huang/AgentPod/pull/49)

| 操作标识 | 普通 MCP 工具 | 参数与证据 |
| --- | --- | --- |
| `mes.work_order.find` | `find_work_order` | 按完整 `order_number` 查找，返回本授权快照中的 `reference`。 |
| `mes.work_order.read_delay` | `read_work_order_delay` | 使用上一步返回的 `reference`，读取交期、实际完工、超期时长和停工证据。 |

在现有远程 `/MCP` 把 `world.describe` 和 `world.query` 接到同一份授权快照与业务读函数，保留普通工具的参数及回包。卡片声明 `protocol_version: 1`、`card_version: "1.2"`、`freshness.mode: "snapshot"` 和绑定范围。标准入口的 `data` 透传原只读业务结果，`as_of` 取该结果顶层已有的 `observed_at`。普通入口与标准入口用同一套参数校验和访问控制。首版范围限定为两项原型查询。

快照端点当前没有可供订阅的事件及游标；其卡片的事件类型和可观察对象列表按实际具备的能力声明。先与 AgentPod 确定仅查询世界如何通过既有一致性检查，包括哪些通用入口需要显式回 `UNSUPPORTED_CAPABILITY`。已有绑定模拟运行的标准输入输出入口继续按已发布契约提供对象观察和事件续读。

### 联调顺序

1. AgentPod 先兼容 `cardVersion: "1.2"` 和 `kind: "query"`，按草案隔离未知操作类型。当前校验同时对版本和未知操作类型有拒收规则。保留原有 v1.1 世界回归。
2. 双方确认 `AMBIGUOUS` 的业务映射。MOM-MCP 当前允许同一授权视图内发生同号歧义，原工具会要求消歧。仅将不存在或超出授权范围统一处理为 `NOT_VISIBLE`，该结果不计作缺口证据。
3. 卡片用 `from` 声明引用依赖。AgentPod 按会话、世界和授权上下文跟踪引用，切换或撤权后清除记录。MOM-MCP 以当前授权快照再次核验引用，并保持普通只读客户端的调用约定。
4. 用同一隔离快照验证 C15–C19、两种入口结果等价、快照时间一致、未知操作与非法参数拒绝、写工具不可见、越界与不存在等价。协议回包和大小边界确认后，再扩到库存、质量和设备等查询。 [现有远程验收](acceptance/REMOTE_MCP.md) · [工单迟交回读](acceptance/WORK_ORDER_DELAY.md)
