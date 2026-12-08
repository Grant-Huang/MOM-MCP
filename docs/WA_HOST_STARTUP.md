# 宿主怎样启动两次可对照的 W-A 运行

W-A 是精密零件加工车间，默认场景为 `wa-cnc@1`，包含 24 台机床。宿主可用现有受信接口创建指定种子的运行，再分别开启只读连接。AgentDeck 自行编排它的一键启动命令。 [需求 #254](https://github.com/Grant-Huang/MOM-MCP/issues/254)

## 准备站点

选定同一生产站点和该站点的设置数据库。已发布的站点设置需要覆盖 `WA-VMC`、`WA-HMC`、`WA-TURN`、`WA-5AX`、`WA-ASM`、`WA-QA` 六个工作中心。各中心可用时段按冻结的班次设置执行。拓扑与设置对不上时，打开请求返回 `SCENARIO_CONFIGURATION_INVALID`。运行数据库用来连接同站点的受信执行和只读进程。 [W-A 场景](../fixtures/wa-cnc.json)

## 受信通道创建和推进

以下命令由宿主作为子进程启动，宿主保留 stdio（标准输入和输出）通道。示例变量由宿主提供实际路径或站点标识。

```sh
"$mom_binary" stdio --world-execute --db "$run_db" \
  --production-site "$site" --production-settings-db "$settings_db"
```

1. 调用 `open_scenario`，传必填参数 `{"scenario_id":"wa-cnc","version":1}`。成功后保存基础运行的 `run_id` 和 `scenario_fingerprint`（场景配置摘要）。此接口使用默认种子。
2. 调用 `open_from_base`，传基础运行的 `run_id` 和必填 `idempotency_key`（相同请求的重试标识），再传目标 `seed`（可选的非负整数，用来重现随机事件，省略时沿用基础运行的种子）。同一目标种子用两个不同的键请求两次，会得到两个独立的 `run_id`，都从第 0 分钟开始，沿用同一场景和冻结的站点设置。同一个键重送相同请求时返回第一次的运行。回执含 `source_run_id`、场景指纹和已提交分钟、事件位置及业务位置。
3. 分别对两个新运行调用 `advance_to`，传该运行的 `run_id` 和 `target_minute`（下一绝对虚拟分钟）。逐分推进至相同的已提交分钟。第 0 分钟起运行即能读取时钟，推进后的业务读数以成功回执为准。

种子由宿主持有，参数只通过受信通道传递，公开只读返回不包含种子。 [受信接口](DESIGN.md#mcp-与运行实例)

## 核对指纹后发布只读连接

按 [#255 的会签](https://github.com/Grant-Huang/MOM-MCP/issues/255#issuecomment-7529815567)，宿主在发布绑定前，从受信的 `open_scenario`、`open_from_base` 回执或 `get_run` 获得实际指纹，再同预期指纹比较。一致才记录已对齐并发布。不一致时停止发布，记录脱敏的预期和实际摘要。回包中缺少指纹时记录「指纹缺失」，首个里程碑使用的新运行缺失时按异常处理。两份摘要能说明配置是否一致，具体字段差异需要另有来源配置可供比对。

每个已授权的新运行各起一个子进程，使用同一个运行数据库和站点设置数据库，并将 `run_id` 绑定到该连接。

```sh
"$mom_binary" stdio --world-read-only --world-read-run "$run_id" \
  --db "$run_db" --production-site "$site" --production-settings-db "$settings_db"
```

在这条连接上调用 `get_run`，传绑定的 `run_id`，读取 `clock`（虚拟分钟）和 `scenario_id`、`version`（场景标识和版本）。也可调用 `read_production_trend`，传相同的 `run_id`、必填 `after_minute`（从该分钟之后读取）、可选 `limit`，读取 `committed_minute` 和累计合格入库件数。查询别的运行返回 `RUN_NOT_FOUND`。公开回包省略指纹、种子、夹具与评测数据。调速比例由宿主调度，这两个只读工具没有调速比例字段。

## 验收证据

P25-26 通过两个真实只读连接核对同种子运行的时钟和累计合格产出，并双向验证跨运行拒绝。P25-08 另有指纹随有效配置变化、旧运行和只读字段隔离的来源侧证据。AgentDeck 工单 03 负责验收宿主的一键启动、指纹不一致时的中止、缺失时的提示与脱敏日志。 [MOM-MCP 验收](acceptance/P25.md#两个同种子的-w-a-运行与只读连接) · [AgentDeck 工单 03](https://github.com/Grant-Huang/AgentDeck/blob/main/tasks/03-world-clock.md)
