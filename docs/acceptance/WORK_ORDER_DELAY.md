# 工单迟交只读闭环验收

首版覆盖 OpenMES 的工单制造交期及源关联停工，AgentPod 和其他 MCP 客户端可通过本地标准输入输出接入候选服务。前端联调页用规则从员工问句提取一个工单号，经本地桥实际调用两个 MCP 工具。用户在界面选择样例或输入工单号，页面显示事实、时间、来源与证据状态。

绑定运行的 `--world-analysis-reads` 连接复用同一操作标识 `mes.work_order.find` / `mes.work_order.read_delay`（参数 `order_number` / `reference`），从运行库的计划交期与合格完工分钟计算迟交，与班次产能等分析查询同世界，避免 AgentPod 为同一 `mes` 域挂两个入口。该路径无 OpenMES 式工单停工史与产线别名时标明 `unavailable` / `missing`，不以设备计划停机或估算顶替。`read_delay` 与同类虚拟分钟读数（如 `read_plan`）回包顶层带 `time_base: "run_virtual_minute"`，供消费侧透传；快照入口仍按墙钟证据，不加该取值。 [绑定运行分析查询](../WORLD_PROTOCOL.md#绑定运行的分析查询) · [#382](https://github.com/Grant-Huang/MOM-MCP/issues/382) · [#386](https://github.com/Grant-Huang/MOM-MCP/issues/386)

## 业务接口

| 工具 | 输入 | 返回 |
| --- | --- | --- |
| `find_work_order` | `order_number`，完整显示编号，ASCII 大小写不敏感 | 可见工单的已授权引用、显示编号、产线、站点、来源、观测时间。可见区内重复编号返回 `AMBIGUOUS`。未知和越界均返回 `NOT_VISIBLE`。 |
| `read_work_order_delay` | 查找返回的 `reference` | 制造交期、实际完工、超期时间、各条停工类型和起止、与交期的时间关系、来源与观测时间。停工缺失或历史不可用分别标示。停工证据本身无法确定根因。 |

OpenMES 先读取受授权的 `GET /api/v1/work-orders/{id}`，核对工单 ID、产线和原生 `order_no`。然后读同一工单的 `/stops`，核对每条外键、唯一编号、分类和时间，超出完整历史上限 200 条时拒绝刷新。源身份和固定绑定由受信启动方提供。员工身份、账号、备注和停工自由文本不进入快照。两次源读取不具有同事务原子性，原型显示快照观测时间。网络或授权错误拒绝本次快照，禁止拿其他来源补齐。

晚几分钟按制造交期与实际完工计算，未完工以快照时刻判断。停工分钟是停工事件的经过时长，没有从超期时间中扣除或按原因分摊。记录为空时只能说明没有已记录的停工。制造完成时刻与客户签收口径分开。

## 权限与实测

OpenMES 固定于 `faccc52a543382922aa8b7d9d79b89e6a30b28d3`。两个 Operator 员工在同一隔离测试环境中各自只分配一条产线。原生 HTTP 正向回读自己的工单与停工，双向异线请求拒绝，匿名请求 401。受信侧单独生成两个快照。启动 `--work-order-assistant` 后发现两个员工只读业务工具和 v1.2 世界协议入口。普通与命名查询返回同一份证据。直接请求范围外工具、注入站点或产线、使用通配符均被拒绝。用外部引用直接读取和用完整编号查找，结果与查找不存在的工单一致。浏览器桥只绑定回环地址，固定使用启动方选择的一份快照，拒绝其他 Origin（网页来源）和附加范围参数。

| 工单 | 实测 |
| --- | --- |
| WO-123 | 制造交期 12:00 UTC，实际完工 12:30 UTC，超期 30 分钟。OpenMES 工单停工记录 11:25 至 12:10，缺料停工 45 分钟并跨过交期。根因仍待业务核实。 |
| WO-124 | 同样超期 30 分钟。原生停工列表为空，界面显示迟交原因未知。 |
| 越界工单 | 查找及直接读取均不可见。工单和停工的原生请求也受来源员工授权限制。 |

## 复跑

```sh
cargo build --locked --example analysis_snapshot
cargo test --locked --example analysis_snapshot
node --test docs/references/mcp/analysis-{live-snapshot,native}.test.mjs
python -B scripts/work_order_delay_demo.py fixtures/work-order-delay-demo.json
```

最后一条启动本机原型，地址为 `http://127.0.0.1:4174/`。仓库中的样本是 OpenMES 隔离验证的脱敏快照，可演示两条已授权工单。要验收源权限，先在固定版本 OpenMES 的隔离 SQLite 环境迁移数据库，运行 [两员工种子](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/openmes-delay-seed.php)，把临时会话回执存到仅当前运行者可读的文件。然后针对本地 HTTP 执行：

```sh
node docs/references/mcp/openmes-delay-check.mjs sessions.json target/work-order-delay
python -B scripts/check_work_order_delay.py target/work-order-delay
MOM_CHROMIUM=/usr/bin/chromium node scripts/check-work-order-delay.mjs \
  target/work-order-delay/employee-1.json test-results/work-order-delay \
  target/work-order-delay/mcp-readback.json
```

验收覆盖 F02（授权工具发现）、F08（同源业务证据）、F09（工单阻塞解释）与 F15（浏览器闭环）。此项是独立只读候选验证。正式公共工具登记前需完成宿主员工身份绑定、过期与撤权联调。 [功能地图](../feature-map.toml)
