# 跨仓验收依赖清单

AgentPod 是当前对接平台，目标环境使用[部署验收清单](DEPLOYMENT_TEST_CHECKLIST.md)。AgentDeck 专项对接和下列固定版本的跨仓用例保留为历史兼容证据。 [AgentDeck 历史需求](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/AGENTDECK_M1_REQUESTS.md)

| 文档位置 | 命令 | 当前依赖 |
| --- | --- | --- |
| [README](../../README.md#验证与签收) | `MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P0 --gate`，同样适用于文中 P1 到 P5 的命令 | Rust 与浏览器测试之外，读取旧宿主的固定提交，重跑实际 MCP 连接、调用与 DES 证据。 |
| [开发规范](https://github.com/Grant-Huang/MOM-MCP/blob/master/DEV_STANDARD.md#开发验收与交接) | `MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P8B --gate` | 复跑 P8B 与前序用例，沿用同一固定提交。 |
| [阶段与发布](README.md) · [发布与恢复](../RELEASE.md) | 各阶段带 `MOM_AGENTNEXUS` 的 `--gate` 命令及 `scripts/check-p15-release.sh` | 同一旧宿主检出，随阶段增加跨行业、会话、并发或恢复证据。 |

[验收执行器](https://github.com/Grant-Huang/MOM-MCP/blob/master/scripts/acceptance.mjs) 将 `MOM_AGENTNEXUS` 交给 [旧宿主检查脚本](https://github.com/Grant-Huang/MOM-MCP/blob/master/scripts/check-agentnexus.sh)。脚本从该 Git 检出导出提交 `e0a21d32e5597ab785cf717144590711584d519a` 到临时目录，再运行 `an-agents`、`an-des`、`an-des-mcp` 的测试。因此路径可以指向持有该提交的任意本地 Git 检出。

开发时可用 `npm run acceptance -- <阶段>` 执行 MOM-MCP 的本地 Rust 与浏览器用例。带 `--gate` 的旧命令还会读取固定提交并运行跨仓兼容用例。AgentPod 现场验收单独核对连接、工具发现、站点和运行绑定、公开字段及跨范围拒绝。 [历史派工 #262](https://github.com/Grant-Huang/MOM-MCP/issues/262)
