# MOM-MCP 部署指南（工作台 + 对外 MCP 端点）

> 本文面向部署 Agent 与宿主接口负责人，覆盖从构建到公网发布的完整链路：统一 `mes` 世界入口、本机工作台、Cloudflare 隧道发布、令牌管理与常见故障。部署验收逐项对照[部署环境验收清单](acceptance/DEPLOYMENT_TEST_CHECKLIST.md)。

## 拓扑总览

```
本机（部署机）
├─ 4173  工作台（运营看板 + 预热控制 + 文档导航）      ← 仅本机，不发布
├─ 4181  analysis_snapshot 演示/联调实例              ← 仅本机
├─ 4184  analysis_snapshot 公网源站（核准快照 + 令牌 + Host 白名单）
└─ mom-mcp world-adapter                                  ← AgentPod 的 mes 子进程，懒启动

公网
└─ https://mom-mcp.inkpath.cc  (443, Cloudflare 隧道)
   ├─ /mcp /MCP → 127.0.0.1:4184（逐请求 Bearer 校验）
   └─ 其余路径 → 404（工作台、预热控制、内部文档不发布）
```

AgentPod 的 `mes` 业务域使用一条由部署方绑定的 `world-adapter` 连接。 [接入表](../README.md#agentpod-接入方式)

## 1. 构建

```sh
cargo build --locked                                   # 主二进制 + 库
cargo build --locked --example analysis_snapshot       # 快照源站 / 兼容入口
```

工具链为仓库固定版本（`rust-toolchain.toml`）。

## 2. 本机工作台

```sh
cargo run --locked -- web --db probe.sqlite3     # 默认 http://127.0.0.1:4173/
```

- [联合启动](../README.md#启动工作台和-mcp)时，首页和 世界接入页展示该监听器的只读发布摘要。单独启动 Web 时显示未知。公网切换后另用授权客户端核对代理目标、来源、时间基准和工具，不能用本地查看项判断发布范围。
- 默认首页即运营工作台；`/about` 为关于页；已发布文档走 `/docs/<路径>`（白名单见 `src/web.rs`，由 CI 校验与索引一致）。
- 在模拟实验室先选择目标和时长，核对后端返回的写入范围，再开始预热。接口契约见[本机提交接口](acceptance/MOCK_PREHEAT_WORKBENCH.md#本机提交接口)。
- 预热分钟上限与引擎命令预算对齐：单运行逐分钟推进超过约 14 天会触发 `COMMAND_LIMIT`（[#392](https://github.com/Grant-Huang/MOM-MCP/issues/392)），60 天档需等粗档颗粒度（[#261](https://github.com/Grant-Huang/MOM-MCP/issues/261)）。

## 3. AgentPod 接入：统一 `mes` 世界入口

按[绑定示例](WORLD_PROTOCOL.md#接入模式)配置 mes.json，启动 `mom-mcp world-adapter --binding mes.json`。以下为运行来源的核对步骤。

- 能力卡片的 `domain.id` 为 `mes`。缺少前置登记的操作显示为 `not_connected`，直接调用返回 `UNSUPPORTED_CAPABILITY`。
- 运行查询以带偏移的 RFC 3339 时刻表示时间，绑定的 `time_basis.mode` 为 `run_virtual_minute`，标明仿真来源。本版本与使用旧分钟字段的 AgentPod 不兼容，两者须一起升级，已有桌面须重新生成。场景登记 `analysis_plan.shift_capacity` 后，通过 `mes.production.read_shift_capacity_snapshot` 读取 `shift_capacity_snapshot@2`。 [班次登记及查询契约](WORLD_PROTOCOL.md#班次产能快照)
- `local_date` 使用班次在冻结时区的当地开始日期，`planned_stops` 使用从运行锚点算起的绝对分钟。 [站点时间锚](WORLD_PROTOCOL.md#local_date-与站点时间锚的登记约定)

### 制造运营桌面

在运行绑定的 desktops 中按授权启用 equipment、quality、warehouse、planning、lean。先为运行冻结设备拓扑、质量证据、`warehouse_plan`、`analysis_plan.due` 和 `work_order_stages` 中需要的配置，然后由受信执行连接推进。

`wa-shift-capacity` 等含班次产能的 CNC 制造场景在新登记时默认启用阶段记录。已有运行缺少精益阶段时，登记一个新场景版本，开启并推进新运行，再由部署方将授权来源绑定到新运行并核对精益能力。原运行的历史仍使用当时的配置。其他场景的精益能力按其显式设置启用。

在 AgentPod 通过 `world.describe` 核对 28 项操作及各自状态。在同一 `mes` 连接用 `world.query` 分别读取五个桌面总览。计划列表使用 `work_in_process` 或 `backlog`，以回包中的实例工单号读取精益流动。 [开关与操作 ID](WORLD_PROTOCOL.md#统一入口的制造运营桌面) · [桌面拼装与核对](EXTERNAL_ANALYSIS_DESKTOP_MCP_GUIDE.md#5-按桌面的工具与拼装建议)

## 4. 公网发布（Cloudflare 隧道）

前置：域名托管在 Cloudflare；`cloudflared` 已安装并完成 `tunnel login`。

```sh
cloudflared tunnel create mom-mcp
cloudflared tunnel route dns mom-mcp mom-mcp.inkpath.cc
```

ingress 配置（合入既有隧道或独立 config）：

```yaml
- hostname: mom-mcp.inkpath.cc
  path: ^/(mcp|MCP)$            # 只放行 MCP 路径
  service: http://127.0.0.1:4184
- hostname: mom-mcp.inkpath.cc
  service: http_status:404      # 其余路径一律 404
```

- 源站（4184）必须以**部署方核准的快照**启动，带独立集成令牌与 Host 白名单：

```sh
target/release/examples/analysis_snapshot <核准快照.json> \
  --http-listen 127.0.0.1:4184 \
  --http-token-file <0600 令牌文件> \
  --http-host mom-mcp.inkpath.cc
```

- 常驻用 launchd（服务只监听回环；公网入口只有隧道一条路）。
- [代理配置与验收](acceptance/REMOTE_MCP.md) · 清单 D1 要求：代理只转发两个 MCP 路径，工作台/预热/文档在公网域名上为 403/404。

### 运行入口的 HTTP 发布

在部署方核准的 mes.json 中绑定运行、站点和桌面权限。用独立回环端口与令牌核对候选服务。

```sh
target/release/mom-mcp world-adapter --binding /srv/mom-mcp/mes.json \
  --http-listen 127.0.0.1:4185 --http-token-file /run/secrets/mom-mcp-run \
  --http-host mom-mcp.inkpath.cc
```

通过测试入口执行 AgentPod 的 `server/world/conformance-cli.ts --url <验收地址> --token-env MOM_MCP_TOKEN`，核对 v1.2 卡片、允许的桌面查询、班次产能与身份边界。代理仅允许 `/mcp` 和 `/MCP`，保留批准的 Host 和 Authorization，并避免在访问日志和请求转储中记录令牌。AgentPod 的 `mes` 域配置一个 URL，令牌通过 `tokenEnv` 读取。

#### 把公网入口切换到五域模板运行

适用于经项目负责人批准、对外发布模拟数据的部署。先准备，再切换；准备步骤不启动、不停止也不发布任何服务。

1. 用当前版本构建后，在持久目录准备运行。目录必须是新的，临时目录会被拒绝：

   ```sh
   python3 -B scripts/run_five_domain_template.py prepare --output <持久目录>/five-domain-<日期>
   ```

   命令登记模板、推进到第 36 分钟、写出 `mes.json`，并核对全部操作均为 `enabled`。失败时不会留下可发布的目录，只可能留下同名 `.partial`，确认内容后再清理。
2. 用回显的 `arguments` 在另一个回环端口启动候选，加上 `--http-listen`、现用的 `--http-token-file` 和 `--http-host`，运行上面的 AgentPod 一致性检查。
3. 备份现有启动项，把其中的程序参数整体换成第 2 步的参数并改回正式端口，重新加载。原来的 `--db`、`--world-run`、`--production-*` 参数不再使用。
4. 从公网地址复核：未带令牌为 401，卡片没有 `not_connected`，五个域的总览都能读取。
5. 任一步失败就还原启动项备份并重新加载。原运行库不受影响。

需要近期一周的数据时，第 1 步改用 `python3 -B scripts/run_recent_week.py prepare --output <持久目录>/recent-week-<日期>`，约 20 到 50 分钟，其余步骤相同。它额外打开价值流、设备损失、质量测量等可选读取，发布前由负责人确认这个范围。

切换后来源实例会变化，旧游标、引用和绑定旧运行的桌面需要重新读取。之后更新代码只需重新构建并重启，`mes.json` 与运行库保持不变。

#### 旧公网快照入口的下线方案

1. 由项目负责人确认对外数据口径和范围。切换后公网连接读取获批的模拟运行数据，现有授权快照所代表的上游工单、权限范围和墙钟证据可能不同。核对运行所属站点、可见工单、班次与五桌面授权，并在隔离入口通过 D1 和 D2。
2. 获批后只将原公网域名的两个 MCP 路径转发至运行入口。更新 AgentPod 的单条 `mes` 配置和环境令牌，重新发现卡片和查找工单并复跑 D1。保持原快照进程的回环配置，直至部署验收完成。
3. 若验收失败，恢复原代理目标与原连接配置，再以获授权身份验证快照工单。验收通过后由部署方停用旧公网快照服务并撤销其专用令牌。 [部署验收清单](acceptance/DEPLOYMENT_TEST_CHECKLIST.md)

## 5. 令牌管理

生成（必须 64 位十六进制）：

```sh
openssl rand -hex 32 > <令牌文件> && chmod 600 <令牌文件>
```

- **服务端**：`--http-token-file` 指向该文件，逐请求校验 Bearer。文件放密钥设施（如 `/run/secrets/`），勿入仓库、勿进 `ps` 参数。
- **客户端（对接方）**：部署方经安全通道交付**值**；对接方放进自己的集成令牌环境变量，由授权客户端在每次请求中发送。令牌文件路径不需要（也无法被）对接方访问。
- **轮换**：替换服务端令牌文件 → 重启源站 → 通知对接方更新环境并重连。旧令牌即时失效。

### 客户端环境变量的正确写法

令牌值使用纯可见 ASCII。发送请求时用 `Authorization: Bearer <令牌>`，环境变量仅保存令牌值。

```sh
export MOM_MCP_TOKEN=$(cat <令牌文件>)     # ✓ $( ) 会去掉尾随换行
```

常见错误：手工粘贴带尾随空格/换行、值里带 `Bearer ` 前缀、把环境变量名当成令牌值。

## 6. 排障速查

| 症状 | 层 | 根因 | 处置 |
| --- | --- | --- | --- |
| 连接超时 / 无响应 | 端口 | URL 带了内部端口（如 `:4181`），该端口不经 Cloudflare 发布 | 去掉端口，用 `https://<域名>/mcp`（443）|
| `502` | 隧道/源站瞬断 | 隧道重连瞬间或网络抖动 | 重试；复发时查 `launchctl print … ai.workforce.cloudflared` |
| `401` | 令牌值 | 用了另一实例的令牌，或值过期 | 核对目标源站对应的令牌文件 |
| `访问令牌格式不合法` | 客户端校验 | `tokenEnv` 的值含空格/换行/非可见 ASCII | 用 `export VAR=$(cat 文件)` 形式设置 |
| `NOT_VISIBLE` | 作用域 | 绑定站点/运行/登记不匹配，或窗口内无数据；**不代表技术故障** | 核对锚点、登记与日期（[锚点约定](WORLD_PROTOCOL.md#local_date-与站点时间锚的登记约定)）|
| `COMMAND_LIMIT` | 预算 | 单运行逐分钟推进超过约 14 天 | 用 ≤14 天窗口，或等粗档颗粒度（#261）|
| `访问令牌所需的环境变量未设置` | 配置 | `tokenEnv` 指向的环境变量不存在 | 在宿主进程环境里设置该变量 |

## 7. 验收

部署完成后按[部署环境验收清单](acceptance/DEPLOYMENT_TEST_CHECKLIST.md)逐项复跑并回传证据：D1 外网边界（正确令牌 200、缺失/错误 401、工作台不暴露）、D2 AgentPod 闭环、D3 双身份与撤权、D4 三源只读、D6 工作台与恢复；D5/D7 按清单标注阻塞条件。凭据留在部署方密钥设施，样本使用获授权或脱敏记录。
