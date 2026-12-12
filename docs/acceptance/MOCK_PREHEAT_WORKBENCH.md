# 本地 Mock MES 预热工作台验收

验收项 `MOCK-PREHEAT-WEB-01` 使用真实 W-A 场景、DES（离散事件仿真）与 Mock MES（模拟制造执行系统）。此入口供同一台机器上的受信操作者使用。当前工作台模式在 Linux 和 macOS 使用系统文件锁，依赖 Python 3、项目 Rust 工具链和浏览器验收所需的 Chromium。

## 启动

```sh
cargo build --locked --bin mom-mcp
target/debug/mom-mcp web --db target/workbench/acceptance.sqlite --port 4173 \
  --preheat-dir target/workbench/preheat \
  --preheat-worker scripts/run_workbench_preheat.py
```

先创建 `target/workbench`，并按部署身份限制预热目录访问。浏览器打开 `http://127.0.0.1:4173/`。每轮选择 1 分钟至 7 天及随机种子。W-A 场景、两班班表、库存与故障规则使用固定基线。三个外部 MES 选项置灰，服务端也只接受 Mock MES。工作台启用时旧项目介绍移到 `/about`，旧验收和站点设置路径仍可使用。省略两项预热参数时，`/` 继续显示项目介绍。

## 验收清单

| 核查项 | 通过条件 |
| --- | --- |
| 隔离与拒绝 | 每个任务独立运行库；并发新提交、不同参数重用原请求编号、缺提交头、外部 MES 与超限时长被拒绝。 |
| 实际运行状态 | 刷新后仍可查到任务。显示准备、已提交模拟分钟、恢复快照对账和终态。进行中的任务不可读为快照。 |
| 快照签收 | 校验快照时点及游标、原料账、首检、批次与序列号、合格入库趋势、恢复后的只读权限及异常结果。对账完成且进程成功退出后，首页才列出快照。 |
| 运营下钻 | 选择指定快照，从缺料、质量、设备或开工等待进入同范围业务记录，返回仍选中原快照；无记录时显示空结果。 |
| 重启与兼容 | 重启后已验收快照仍可读取。旧验收 URL 保留。独立 `/MCP` 服务使用原接入命令、路由和令牌。 |

```sh
node scripts/check-workbench-preheat.mjs
cargo build --locked --example analysis_snapshot
node scripts/check-remote-mcp.mjs
node scripts/check-remote-mcp.mjs target/debug/examples/analysis_snapshot fixtures/work-order-delay-demo.json --world-card-v1-2
```

可另外对相同 Worker 执行七天完整验收：

```sh
mkdir -p target/workbench/seven-day
python3 -B scripts/run_workbench_preheat.py target/workbench/seven-day \
  "$(pwd)/target/debug/mom-mcp" 10080 43
```

查看新目录中的 `progress.json` 和 `evidence.json`，以及仅供受信方使用的运行数据库。手动 Worker 命令用来验证生成和对账，浏览器任务则由 Web 服务登记并签收。失败保留原始证据，重新提交会创建新任务和新运行库。Web 停止后工作进程通过父进程管道结束。重启时无终态回执的旧任务标记为中断，可以重新提交，已签收快照继续可用。发布与验收时保留经过审查的业务汇总，避免将完整运行库作为外部下载。

[工作台设计](../ANALYSIS_WORKBENCH_DESIGN.md#本地-mock-mes-预热闭环) · [七天 W-A 基线](WEEKLY_DES_ANALYSIS.md) · [远程 MCP 验收](REMOTE_MCP.md)
