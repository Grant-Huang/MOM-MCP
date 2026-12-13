# 发布与恢复

文中的 `MOM_AGENTNEXUS` 命令使用旧宿主的固定提交作为回归输入。 [跨仓验收依赖清单](acceptance/LEGACY_HOST_GATE.md)

## P15 五行业发布候选

从 `MOM-MCP` 检出执行以下命令，将参数替换为拟验收的 Git 提交。AgentNexus 系列 检出用于读取仓库中固定的测试版本。脚本从候选提交归档构建发布二进制，并用同一文件运行 Rust 集成、浏览器和 AgentNexus 系列 测试。

```sh
npm ci
npx playwright install chromium
MOM_AGENTNEXUS=../multi-agent-conv-mvp bash scripts/check-p15-release.sh <candidate-commit>
```

| 行业 | 本轮深化入口 | 兼容性抽验入口 |
| --- | --- | --- |
| 机加工 | `cnc@49` | `cnc@2` |
| 电子装配 | `smt@9` | `smt@2` |
| 按单装配 | `assembly@33` | `assembly@2` |
| 钣金 | `sheet-metal@6` | `sheet-metal@1` |
| 线束 | `wire-harness@6` | `wire-harness@1` |

验收通过后，在 `test-results/p15-release-*` 保存候选二进制、累计日志、双会话轨迹、仿真与恢复证据、Git 标识和校验清单。压缩包同目录生成。可解压后执行 `sha256sum --check SHA256SUMS` 核对内容。验收脚本与测试取自执行验收的工作区，候选提交单独记录。

发布签收审核候选提交、校验清单、已通过的验收及剩余限制。版本或数据库需要回退时，恢复对应版本的二进制和验收前备份，再按固定场景版本复跑。发布标签和对外发布以维护者签收为准。 [P15 验收](acceptance/P15.md)

# P7 五行业基线

此基线包含汽车零部件 CNC、电子装联 SMT、工业设备按单装配、钣金和线束。业务操作走 MCP stdio，场景验收台通过 Axum 的本地 HTTP 桥调用同一 Rust 程序。

## 从干净检出安装

```sh
cargo build --release --locked
./target/release/mom-mcp web --acceptance-only --db ./acceptance.sqlite3
```

终端打印监听地址，默认绑定 `127.0.0.1:4173`。用页面查看场景和模拟状态。需要推进仿真或回放诊断时，在隔离的测试数据库上追加 `--control-tools`。常规验收台仅保留查询和行业操作。

AgentNexus 系列 使用 [stdio 配置示例](../config/agentnexus.p1.toml)。将命令改成发布二进制的绝对路径并指定数据库路径。若希望与本地验收台观察同一个 run，两端须使用同一份数据库和 `run_id`。Agent 配置保留 `--scenario-tools`，仅使用业务参数。需要指定随机种子、查看模型及回放诊断的评测进程单独启用控制工具。

## 五行业入口

| 行业 | 正常入口 | 异常验收 | 关键证据 |
|---|---|---|---|
| CNC | `cnc@2`，下达 → 派工 → 报工 → 终检 → 关单 | `cnc-shortage@1` 到货，`cnc-lot@1` 来料异常，`cnc@2` 维修与复检 | 工艺快照、消耗、序列号、质量阻塞与冲销 |
| SMT | `smt@2`，工单 → 上料 → 贴装 → AOI → 分板 → 放行 | 同场景按种子生成供应商召回和 AOI 扰动 | 料卷到跨工单板卡、返工换料、复检和报废 |
| 按单装配 | `assembly@2`，齐套 → 派工 → 实装 → 终测 → 交付 | `assembly-shortage@1` 替代件、测试台竞争、失败返修 | 实装 BOM、资格依据、终测区间及交付序列号 |
| 钣金 | `sheet-metal@1`，发料 → 套料 → 切割 → 成形 → 检验 → 余料回库 | 缺料改用合格余料，设备停机时改派 | 面积守恒、原板材批次、余料父链和执行设备 |
| 线束 | `wire-harness@1`，裁线 → 压接 → 导通 → 放行 | 抽检失败后隔离，换端子返工及复测 | 原端子、替代资格、工艺版本、序列号和测试记录 |

具体工具调用见 [README](../README.md) 和各阶段验收记录。

## 运行与恢复

- 数据库在进程间持久化。进程异常退出后以同一数据库重新连接，先调用 `get_run` 确认运行状态。可用同一幂等键及参数重放支持幂等的写入。P6 恢复测试覆盖测试台已占用且完成事件仍在队列的情况。
- `cursor` 是业务游标，`event_cursor` 是 DES 游标。读取事件时用上页的 `event_cursor` 继续翻页。相同页可按事件游标去重。
- 控制器一次最多推进 100 个事件、10,080 个模拟分钟。每个 run 保留最多 10,000 项事件及 10,000 条控制命令，同一时刻最多处理 16 项事件。达到预算后，返回停止原因。
- 使用结构化错误码区分权限隔离、无效预算、缺料、质量阻塞或终测未完成。检查浏览器响应、AgentNexus 系列 工具轨迹和数据库对应的 run。
- 恢复旧行为时固定已验证的二进制、场景版本和模型版本。跨版本数据库回滚须基于相应的数据库备份。重放输入应保留种子和原控制顺序。

## 签收

```sh
npm ci
npx playwright install chromium
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P7 --gate
```

严格门槛同时执行所有早期阶段。普通 CI 运行项目内 Rust 与浏览器用例。带固定 AgentNexus 系列 源码的门槛另产出相邻项目的连接与 DES 证据。查看 [P7 验收记录](acceptance/P7.md)。


## 工具数与覆盖

正式场景能力分别为 CNC 16、SMT 13、按单装配 11、钣金 7、线束 7。跨场景去重后为 52 个业务工具，另有 8 个 AgentNexus 系列 直挂 MCP 方法。探针与评测控制入口单列。端到端闭环及待补公共能力见 [MES 能力边界](MES_SCOPE.md)。

## DES 独立发布评估

`mom-des` workspace 包只依赖序列化库，行业模型包依赖它，DES 内核对行业包没有反向依赖。P7 新增两种模型注册并复跑五行业及既有 AgentNexus 系列 CNC 接口。本地 `cargo package -p mom-des --allow-dirty --offline` 已完成打包和解包构建。独立发布仍需确认 API 与持久化快照的版本策略、模型兼容矩阵、授权与发行维护方，另外需要实际独立消费者验证安装和升级路径。本阶段提供仓库内发布基线，独立 DES 包暂未对外发布。
