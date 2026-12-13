# 跨仓验收依赖清单

AgentDeck 是当前对接宿主。下面的固定提交用于重跑旧版宿主行为和 DES（离散事件模拟）证据。对接需求和会签以双方各自仓库记录为准。 [MOM-MCP 需求](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/AGENTDECK_M1_REQUESTS.md) · [AgentDeck 对接表](https://github.com/Grant-Huang/AgentDeck/blob/main/tasks/MOM-MCP-line.md)

| 文档位置 | 命令 | 当前依赖 |
| --- | --- | --- |
| [README](../../README.md#验证与签收) | `MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P0 --gate`，同样适用于文中 P1 到 P5 的命令 | Rust 与浏览器测试之外，读取旧宿主的固定提交，重跑实际 MCP 连接、调用与 DES 证据。 |
| [开发规范](https://github.com/Grant-Huang/MOM-MCP/blob/master/DEV_STANDARD.md#开发验收与交接) | `MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P8B --gate` | 复跑 P8B 与前序用例，沿用同一固定提交。 |
| [阶段与发布](README.md) · [发布与恢复](../RELEASE.md) | 各阶段带 `MOM_AGENTNEXUS` 的 `--gate` 命令及 `scripts/check-p15-release.sh` | 同一旧宿主检出，随阶段增加跨行业、会话、并发或恢复证据。 |

[验收执行器](https://github.com/Grant-Huang/MOM-MCP/blob/master/scripts/acceptance.mjs) 将 `MOM_AGENTNEXUS` 交给 [旧宿主检查脚本](https://github.com/Grant-Huang/MOM-MCP/blob/master/scripts/check-agentnexus.sh)。脚本从该 Git 检出导出提交 `e0a21d32e5597ab785cf717144590711584d519a` 到临时目录，再运行 `an-agents`、`an-des`、`an-des-mcp` 的测试。因此路径可以指向持有该提交的任意本地 Git 检出。AgentDeck 当前的 Cargo 工作区只声明 `server`，把变量改指 AgentDeck 无法满足现有命令。

开发时可用 `npm run acceptance -- <阶段>` 执行 MOM-MCP 的本地 Rust 与浏览器用例。严格门槛还需要相应的跨仓证据。建议保留旧宿主快照作为历史回归输入，同时为 AgentDeck 建立单独的对接用例，验证只读发现、站点和运行绑定、公开字段及跨运行拒绝。两套证据都有后，再决定各阶段是否替换旧检查。命令与脚本调整待用户确认。MOM-MCP 按本仓规则复核验收影响，AgentDeck 对接方确认可用的宿主版本和调用证据。 [派工 #262](https://github.com/Grant-Huang/MOM-MCP/issues/262)
