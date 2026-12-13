# 本地 Mock MES 预热工作台验收

验收项 `MOCK-PREHEAT-WEB-01` 使用真实 W-A 场景、DES（离散事件仿真）与 Mock MES（模拟制造执行系统）。此入口供同一台机器上的受信操作者使用。当前工作台模式在 Linux 和 macOS 使用系统文件锁，依赖 Python 3、项目 Rust 工具链和浏览器验收所需的 Chromium。

## 启动

```sh
cargo build --locked --bin mom-mcp
target/debug/mom-mcp web --db target/workbench/acceptance.sqlite --port 4173
```

浏览器打开 `http://127.0.0.1:4173/`。工作台默认使用 `<数据库路径>.preheat` 和仓库的 `scripts/run_workbench_preheat.py`，可通过两项预热参数覆盖。按部署身份限制预热目录访问。每轮选择 1 分钟至 7 天及随机种子。W-A 场景、两班班表、库存与故障规则使用固定基线。三个外部 MES 选项置灰，服务端也只接受 Mock MES。「关于」打开 `/about`，旧验收和站点设置路径仍可使用。自动化旧验收使用 `--acceptance-only` 保留原介绍首页。

## 本机提交接口

`POST /api/preheat/jobs` 接收 JSON。 `id` 为 32 位小写十六进制，`minutes` 范围为 1 至 10080，`seed` 为 32 位无符号整数，`target` 为 `mock`。本机请求必须有 `x-mom-workbench: 1`。如果带 `Origin`，它必须等于当前 HTTP 地址（包括端口）。本机命令行可省略 `Origin`。提交返回任务 `id`，随后用 `GET /api/preheat/jobs/<id>` 查询进度。

```sh
mom_workbench_url=http://127.0.0.1:4173
mom_workbench_id=$(openssl rand -hex 16)
curl --fail-with-body -sS "$mom_workbench_url/api/preheat/jobs" \
  -H 'Content-Type: application/json' -H 'x-mom-workbench: 1' \
  -H "Origin: $mom_workbench_url" \
  --data "{\"id\":\"$mom_workbench_id\",\"minutes\":1,\"seed\":43,\"target\":\"mock\"}"
```

- 无效 `id` 返回 400 和 `INVALID_PLAN_ID`。非回环主机、跨源请求及缺少提交标记分别返回 403 和 `LOOPBACK_HOST_REQUIRED`、`ORIGIN_MISMATCH`、`WORKBENCH_HEADER_REQUIRED`。这些原因在 JSON 的 `error` 字段。
- 外部写入目标或超限运行返回 422。冲突任务返回 409。相同编号和参数可重复提交并取回同一任务。
- 直接运行受信预热脚本时可指定尚未创建的多级目标目录。若目标已包含 `run` 子目录，脚本拒绝覆盖。

## 验收清单

| 核查项 | 通过条件 |
| --- | --- |
| 隔离与拒绝 | 每个任务独立运行库；并发新提交、不同参数重用原请求编号、缺提交头、外部 MES 与超限时长被拒绝。 |
| 实际运行状态 | 刷新后仍可查到任务。显示准备、已提交模拟分钟、恢复快照对账和终态。进行中的任务不可读为快照。 |
| 快照签收 | 校验快照时点及游标、原料账、首检、批次与序列号、合格入库趋势、恢复后的只读权限及异常结果。对账完成且进程成功退出后，首页才列出快照。 |
| 运营下钻 | 选择指定快照，从缺料、质量、设备或开工等待进入同范围业务记录，返回仍选中原快照；无记录时显示空结果。 |
| 跨页面界面 | 工作台、后台、关于和验收页共用导航。桌面使用键盘进入主区，折叠状态刷新后保留，窄屏可通过图标切换。三款拉丁字符字体均从本机加载。 |
| 部署人员路径 | 以 `--settings-site SITE-A` 启动后，从后台读取站点设置，再提交 Mock MES 预热。验证中心呈现对账结果，打开对应运行可回到已签收快照。 |
| 状态与恢复 | 未接入的三家外部来源均不可选。失败说明快照不可用。运行历史读取失败时，清除故障后使用页面内重试恢复历史。 |
| 重启与兼容 | 重启后已验收快照仍可读取。旧验收 URL 保留。独立 `/MCP` 服务使用原接入命令、路由和令牌。 |
| 联合启动 | 默认首页为运营工作台，「关于」可达。MCP 监听器能以部署 Host 和有效令牌访问两个路径，拒绝无令牌或错误令牌。预热路由只出现在本机工作台监听器。 |

```sh
node scripts/check-default-start.mjs
node scripts/check-workbench-preheat.mjs
cargo build --locked --example analysis_snapshot
node scripts/check-remote-mcp.mjs
node scripts/check-remote-mcp.mjs target/debug/examples/analysis_snapshot fixtures/work-order-delay-demo.json --no-world-card-v1-2
```

可另外对相同 Worker 执行七天完整验收：

```sh
mkdir -p target/workbench/seven-day
python3 -B scripts/run_workbench_preheat.py target/workbench/seven-day \
  "$(pwd)/target/debug/mom-mcp" 10080 43
```

查看新目录中的 `progress.json` 和 `evidence.json`，以及仅供受信方使用的运行数据库。手动 Worker 命令用来验证生成和对账，浏览器任务则由 Web 服务登记并签收。失败保留原始证据，重新提交会创建新任务和新运行库。Web 停止后工作进程通过父进程管道结束。重启时无终态回执的旧任务标记为中断，可以重新提交，已签收快照继续可用。发布与验收时保留经过审查的业务汇总，避免将完整运行库作为外部下载。

[工作台设计](../ANALYSIS_WORKBENCH_DESIGN.md#本地-mock-mes-预热闭环) · [七天 W-A 基线](WEEKLY_DES_ANALYSIS.md) · [远程 MCP 验收](REMOTE_MCP.md)
