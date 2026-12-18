# 本地预热工作台验收

验收项 `MOCK-PREHEAT-WEB-01` 使用真实 W-A 场景、DES（离散事件仿真）与 Mock MES（模拟制造执行系统）。此入口供同一台机器上的受信操作者使用。当前工作台模式在 Linux 和 macOS 使用系统文件锁，依赖 Python 3、项目 Rust 工具链和浏览器验收所需的 Chromium。

## 启动

```sh
cargo build --locked --bin mom-mcp
target/debug/mom-mcp web --db target/workbench/acceptance.sqlite --port 4173
```

浏览器打开系统概览，再进入「仿真建模 → 仿真调试」。工作台默认使用 `<数据库路径>.preheat` 和仓库的 `scripts/run_workbench_preheat.py`，可通过两项预热参数覆盖。按部署身份限制预热目录访问。Mock 逐分钟预热受受信运行命令预算约束（`HOST_COMMAND_LIMIT` = 20,160，约 14 天；入口上限为 19,920 以留出开销）。更长 Mock 窗口需粗档或多段接续（见 #261 / #392）。Odoo / OpenMES 最长 7 天。Carbon 仍置灰。随机种子为 32 位无符号整数。W-A 场景、两班班表、库存与故障规则使用固定基线。「关于」打开 `/about`，旧验收和站点设置路径仍可使用。自动化旧验收使用 `--acceptance-only` 保留原介绍首页。

## 本机提交接口

`POST /api/preheat/jobs` 接收 JSON。 `id` 为 32 位小写十六进制，`minutes` 对 Mock 为 1 至 19,920（命令预算 20,160 减去开销），对已配置的 `odoo` / `openmes` 为 1 至 10,080（7 天；Carbon 写入待接入，上限同样预留 7 天），`seed` 为 32 位无符号整数。失败任务可在任务目录查看 `error.log`（worker stderr）。`GET /api/preheat/targets` 返回两个外部目标的配置状态。本机请求必须有 `x-mom-workbench: 1`。如果带 `Origin`，它必须等于当前 HTTP 地址（包括端口）。本机命令行可省略 `Origin`。提交返回任务 `id`，随后用 `GET /api/preheat/jobs/<id>` 查询进度。

```sh
mom_workbench_url=http://127.0.0.1:4173
mom_workbench_id=$(openssl rand -hex 16)
curl --fail-with-body -sS "$mom_workbench_url/api/preheat/jobs" \
  -H 'Content-Type: application/json' -H 'x-mom-workbench: 1' \
  -H "Origin: $mom_workbench_url" \
  --data "{\"id\":\"$mom_workbench_id\",\"minutes\":1,\"seed\":43,\"target\":\"mock\"}"
```

- 无效 `id` 返回 400 和 `INVALID_PLAN_ID`。非回环主机、跨源请求及缺少提交标记分别返回 403 和 `LOOPBACK_HOST_REQUIRED`、`ORIGIN_MISMATCH`、`WORKBENCH_HEADER_REQUIRED`。这些原因在 JSON 的 `error` 字段。
- 未启用写入目标或超限运行返回 422。冲突任务返回 409。相同编号和参数可重复提交并取回同一任务。
- 直接运行受信预热脚本时可指定尚未创建的多级目标目录。若目标已包含 `run` 子目录，脚本拒绝覆盖。

## 验收清单

| 核查项 | 通过条件 |
| --- | --- |
| 隔离与拒绝 | 每个任务独立运行库；并发新提交、不同参数重用原请求编号、缺提交头、外部 MES 与超限时长被拒绝。 |
| 实际运行状态 | 刷新后仍可查到任务。显示准备、已提交模拟分钟、恢复快照对账和终态。进行中的任务不可读为快照。 |
| 快照签收 | 校验快照时点及游标、原料账、首检、批次与序列号、合格入库趋势、恢复后的只读权限及异常结果。对账完成且进程成功退出后，运营分析才列出快照。 |
| 运营下钻 | 选择指定快照，从缺料、质量、设备或开工等待进入同范围业务记录，返回仍选中原快照；无记录时显示空结果。 |
| 指标依据 | 用 Odoo、OpenMES 回执替身验证正常及无产出、隔离实验拒绝首检失败和缺料、读回不符。浏览器区分外部未知与 Mock 核实的零。 |
| 跨页面界面 | 工作台、后台、关于和验收页共用导航。桌面使用键盘进入主区，折叠状态刷新后保留，窄屏可展开文字菜单。三款拉丁字符字体均从本机加载。 |
| 部署人员路径 | 以 `--settings-site SITE-A` 启动后，从仿真建模读取站点设置，再提交 Mock MES 预热。验证中心呈现对账结果，打开对应运行可回到已签收快照。 |
| 状态与恢复 | 未配置的写入目标不可选。失败说明快照不可用。运行历史读取失败时，清除故障后使用页面内重试恢复历史。 |
| 重启与兼容 | 重启后已验收快照仍可读取。旧验收 URL 保留。独立 `/MCP` 服务使用原接入命令、路由和令牌。 |
| 联合启动 | 默认首页为系统概览，「关于」可达。MCP 监听器能以部署 Host 和有效令牌访问两个路径，拒绝无令牌或错误令牌。预热路由只出现在本机工作台监听器。 |
| 发布隔离 | 单独 Web 返回未知。联合发布 A，预热并查看 B 后刷新 MCP 接入页，核对两份范围并重查 A。更换来源和卡片开关后重启，核对摘要与能力变化。 |

```sh
cargo build --locked --bin mom-mcp --example analysis_snapshot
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

查看新目录中的 `progress.json` 和 `evidence.json`，以及仅供受信方使用的运行数据库。手动 Worker 命令用来验证生成和对账，浏览器任务则由 Web 服务登记并签收。失败保留原始证据，重新提交会创建新任务和新运行库。Web 停止后工作进程通过父进程管道结束。重启时无终态回执的工作台任务标记为中断，可以使用新任务重新提交。已签收快照继续可用。发布与验收时保留经过审查的业务汇总，避免将完整运行库作为外部下载。

[工作台设计](../ANALYSIS_WORKBENCH_DESIGN.md#本地-mock-mes-预热闭环) · [七天 W-A 基线](WEEKLY_DES_ANALYSIS.md) · [远程 MCP 验收](REMOTE_MCP.md)


## 三个工作空间验收

验收项 `WORKSPACE-NAVIGATION-01` 在桌面和 390×844 窄屏检查系统概览的三条实际路径。进入世界接入核对来源和故障提示，进入仿真建模找到 W-A 工厂和场景模板，进入模拟实验室创建实验。用直接链接、刷新、回退和窄屏键盘菜单检查一致状态。再次进入系统概览核对最近对象及恢复入口。独立检查导航请求和发布回执，确认浏览过程不会创建实验、提交运行或改变发布。

```sh
cargo build --locked --bin mom-mcp
node scripts/check-workspaces.mjs
```

通过带错误 Host 的直接请求核对本机工作空间限制，通过无站点绑定的设置请求确认未授权操作被拒绝。外部发布域名和实际源端需要在部署环境独立核对。 [工作空间和路由](../ANALYSIS_WORKBENCH_DESIGN.md#工作空间导航)

## 模拟实验室验收

验收项 `SIMULATION-LAB-01` 通过真实浏览器和本机工作进程创建 W-A 基准组及库存干预组。进入左栏「模拟实验室」，选择工厂与设置版本，预览后冻结输入。运行两组后查看来源、时窗、差异与快照，复现基准组，再归档并重新打开实验。

```sh
cargo build --locked --bin mom-mcp --example analysis_snapshot
node scripts/check-simulation-lab.mjs
python3 -B scripts/check-preheat-receipt.py
node scripts/check-default-start.mjs
```

浏览器测试使用两个实际发布的站点版本，验证旧版本继续生效、样例隔离、跨站点与缺版本拒绝、中断续跑与复现摘要一致。联合启动验收核对实验归档前后仍读到原发布，公开工具列表不包含实验控制输入。回执测试使用模拟来源，覆盖提交后断线且重复请求只读回同一份回执。原生 Odoo 和 OpenMES 回执另按后续隔离实例步骤验证。

恢复和复现从实验室的任务记录操作。手动预热及原有工作台预热仍支持单次隔离运行，单次运行的快照展示在工作台验证中心。实验室、静态原型及待实现范围见[模拟实验室设计](../ANALYSIS_WORKBENCH_DESIGN.md#模拟实验室)。

## Odoo 隔离库预热

按 [隔离实例准备](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/acceptance/ODOO_SIMULATION_LOCAL.md) 准备固定 Odoo Community 19 和专用 PostgreSQL 数据库。使用本机 Unix Docker 上下文。启动前仅在受信进程的环境配置下列两个目标，每个任务在同一隔离库内创建独立的物料、库位、工作中心和业务引用。工作台不会从浏览器接收数据库地址或凭据。Odoo 执行进程另核对隔离库标记和受限数据库角色。

```sh
export MOM_ODOO_PREHEAT_CONTAINER=mom-sw06-demo-odoo-1
export MOM_ODOO_PREHEAT_DATABASE=sw06_demo
cargo build --locked --bin mom-mcp
target/debug/mom-mcp web --db target/workbench/acceptance.sqlite --port 4173
```

进入「DES 设置与预热」，选择 Odoo，输入至多 7 天。任务按分钟写入，显示 DES、Odoo 写入、Odoo 对账三个进度。完成后从首页打开该快照，核对来源和停机记录。进程中止或对账失败时，该任务不会发布快照。

| 验收项 | 通过条件 |
| --- | --- |
| 单机最小链 | 一张制造单，原料 10 件领入暂存，完工后原料和暂存各为 0，成品库存 10 件、一个入库移动和一个批次。 |
| 停机与恢复 | VMC-01 对应的 Odoo 工作中心进入阻塞；修复时关闭同一停机记录。每分钟核对停机、修复和是否仍阻塞。 |
| 回执丢失 | 在首次成品入库提交后、调用方记录回执前注入一次断开。新 Odoo 进程按原分钟重试，读回原回执，成品仍为 10 件、一个入库移动和一个批次。 |
| 24 小时样例 | 从页面提交 1,440 分钟样例。三个进度都达到 1,440，仅在结束后可以读取快照；从首页进入停机记录。超过 7 天、未配置目标和 Carbon 提交返回 422。 |

先复跑 240 分钟的断线用例，再运行 24 小时浏览器样例验收（上限已放宽至 7 天）。生产入口不接受断线注入参数。

```sh
run_dir="target/odoo-preheat-evidence/$(openssl rand -hex 16)"
mkdir -p "$run_dir"
python3 -B scripts/run_workbench_preheat.py "$run_dir" "$(pwd)/target/debug/mom-mcp" \
  240 43 --target odoo --test-drop-odoo-receipt
MOM_CHROMIUM=/usr/bin/chromium node scripts/check-external-preheat.mjs odoo
```

最小场景仅支持一台加工机、虚拟装配与检验工位、一张合格完工单。Odoo 源端保留虚拟分钟回执和原生审计时间。它使用已配置隔离库内的新数据完成每次运行；工作台进程中断后可用新任务复跑。本轮恢复验收覆盖 Odoo 侧提交后回执丢失及重新连接。


## OpenMES 隔离库预热

使用固定 OpenMES 后端及已安装依赖的原生应用，默认验收基线为 `faccc52`。在新建 SQLite 测试库运行 Laravel 迁移和权限种子，再登记成预热专用库。登记前必须没有业务工单和产线。工作台启动进程应与 OpenMES 使用同一个 SQLite 文件和测试环境变量，PHP 可通过 `MOM_OPENMES_PREHEAT_PHP` 指定已安装的 CLI（命令行解释器）。

```sh
export MOM_OPENMES_PREHEAT_BACKEND=/absolute/path/to/OpenMes/backend
export APP_ENV=testing DB_CONNECTION=sqlite
export DB_DATABASE="$(pwd)/target/openmes-preheat/application.sqlite"
mkdir -p "$(dirname "$DB_DATABASE")"
touch "$DB_DATABASE"
export APP_KEY="base64:$(openssl rand -base64 32)"
php "$MOM_OPENMES_PREHEAT_BACKEND/artisan" migrate --force --no-interaction
php "$MOM_OPENMES_PREHEAT_BACKEND/artisan" db:seed --class=RolesAndPermissionsSeeder --force
php scripts/openmes_preheat_server.php --register-empty-simulation
cargo build --locked --bin mom-mcp
target/debug/mom-mcp web --db target/workbench/openmes.sqlite --port 4173
```

每个任务创建独立租户和运行记录，产品为“CNC 泵壳成品”，原料为“CNC 泵壳毛坯”。原生批次服务记录开工和完工，原料领用写入批次追溯，设备停机服务记录停机及恢复。完工数量由生产批读回。OpenMES 的完工生产批保留 10 件，Odoo 的成品库存过账由其自身流程验收。两者使用同一运行规模和故障计划。

选 OpenMES 后先复跑 240 分钟断线用例，再验证工作台 1,440 分钟样例和首页停机明细（上限已放宽至 7 天）。

```sh
run_dir="target/openmes-preheat-evidence/$(openssl rand -hex 16)"
mkdir -p "$run_dir"
python3 -B scripts/run_workbench_preheat.py "$run_dir" "$(pwd)/target/debug/mom-mcp" \
  240 43 --target openmes --test-drop-source-receipt
MOM_CHROMIUM=/usr/bin/chromium node scripts/check-external-preheat.mjs openmes
```

验收通过时，240 分钟包含 5 次停机恢复和一次已提交回执重试。24 小时样例对账读回一张完工工单、1 个生产批、10 件产出、0 件原料及 31 次对应的停机与恢复。采用原生 OpenMES 工单与停机页面截图取证。Carbon 的工作台写入和原生页面验收仍需完整隔离实例；时长上限与 Odoo/OpenMES 同为 7 天。
