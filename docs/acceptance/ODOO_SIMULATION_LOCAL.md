# 隔离 Odoo 模拟来源本机部署与取证

旧仓 #800 是这份本地验收的原始派工，保留供追溯。

供第 6 线按 [#800](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/800) 执行。实例放在用户的 Mac，使用 Docker Desktop 的本地 Unix socket，仍按派工单的依赖开工。整体设计见 [SW-06 方案](../ODOO_SIMULATION_SOURCE_DESIGN.md)。

## 本机准备

从 MOM-MCP 仓库根目录执行。要求 Docker Compose v2、Bash、curl 和 OpenSSL。每个运行选一个独立名称和一个空闲的本机端口。脚本为该运行创建独立的 Compose 项目、数据库和卷。Odoo 与 PostgreSQL 镜像均由摘要固定，PostgreSQL 16 不发布宿主端口。

在仓库以外生成四个本机文件。保持文件权限为 `0600` 或 `0400`，每个文件使用不同随机值。再次以同一运行启动时沿用原凭据和端口。初始化账号用于本机运维，AgentDeck 的正式模拟读取身份及授权绑定由后续宿主接线提供。

```bash
umask 077
secret_dir="$HOME/.local/share/mom-sw06/line6-demo"
mkdir -p "$secret_dir"
for name in postgres odoo-db odoo-admin odoo-master; do
    if [ ! -e "$secret_dir/$name" ]; then
        (set -o noclobber; openssl rand -hex 32 > "$secret_dir/$name") || exit 1
    fi
done
bash scripts/odoo-simulation-local.sh line6-demo 8069 "$secret_dir"
```

脚本在发布 HTTP 端口前安装 `mrp` 并设置 Odoo 管理员凭据。Odoo 进程使用专用非超级数据库角色，端口仅为 `127.0.0.1`。脚本只启动或接续实例。验收结束可用 `docker stop` 停止对应项目的容器；磁盘数据保留。删除数据库或卷须另有获批方案（O-03）。

接续时，脚本通过运行中的 Odoo 容器核对数据库标记和数据库角色。如果上一次初始化被中断，先用 `docker ps -a --filter name=mom-sw06-line6-demo-initialize` 和 `docker logs mom-sw06-line6-demo-initialize` 检查该一次性容器。初始化仍在进行时等它退出。确认容器已退出且残留时，仅用 `docker rm mom-sw06-line6-demo-initialize` 清理该容器，再用原参数重试。

## 验收记录

| 项 | 操作和通过条件 | 记录 |
| --- | --- | --- |
| 本机端口和镜像 | 按 Compose 项目标签查到一个 PostgreSQL 和一个 Odoo。用 `docker port <odoo-container> 8069` 核对仅 `127.0.0.1:<port>`；查 PostgreSQL 没有发布端口 | 实际绑定、两个镜像摘要、部署脚本提交 |
| 实例身份和按运行建库 | 核对 `mom_sw06.instance` 等于 `sw06:simulated:<数据库名>`。为第二个运行用另一端口及另一套凭据重复部署；数据库、卷和标记各自独立。宿主绑定须声明模拟 | 脱敏的项目名、数据库标记、宿主提交与模式 |
| 主数据读回 | 按冻结场景灌入设备、工艺、班次、BOM、物料、编号规则。读回重建规范投影并与同版期望比较 | 场景 ID 与版本、来源映射版本、差异计数和受影响引用 |
| 三方指纹 | 比对 DES 冻结指纹、Odoo 回读证明、宿主绑定记录。加入一个不一致或缺失的样本，必须停止在开始之前 | 三方值、回读完成标记、拒绝结果与分钟 |
| 越范围拒绝 | 试运行 A 的授权绑定，读取或批准写入运行 B 的对象。请求被拒，两次来源均无额外写入。另核对 Odoo 失效时宿主明确报告，无模拟回退 | 授权失败、来源调用及写入计数、未变水位 |
| 1,440 分钟预热 | 使用固定场景、种子和同一预热段，记录按工单每分钟汇总报工的完整 DES 提交、Odoo 写入及读回对账。预热期间没有事项投递 | 实际提交 1,440 个分钟、总耗时、逐分钟耗时样本、p95、失败数、重试数和末尾两侧水位 |

身份标记可以在本机用管理员侧的只读 SQL 核对。例如示例运行的项目容器可用下列命令定位。此方法适合引导验收，不能替代宿主真实绑定的只读验收。

```bash
project=mom-sw06-line6-demo
postgres=$(docker ps -q --filter "label=com.docker.compose.project=$project" \
    --filter label=com.docker.compose.service=postgres)
docker exec "$postgres" psql -U postgres -d sw06_line6_demo -Atc \
    "SELECT value FROM ir_config_parameter WHERE key = 'mom_sw06.instance';"
```

用单调时钟计时。总时间从开始调度首分钟到确认第 1,440 分钟，包含写入、读回和发生的重试。记录每分钟首次发起到其成功对账的时长，升序取第 `ceil(0.95 × N)` 个值作为 p95。未完成的预热记录为失败或部分证据，保留已提交分钟数。附 CPU 架构、Docker 版本、资源限额及场景版本。将实测结果报给第 0 线，Odoo 阈值由后续决定。

部署脚本交付容器和隔离数据库。主数据灌入、三方指纹、宿主权限及预热需要对应来源和宿主实现。缺一项则在验收记录标明待复验，正式接线后沿用本清单。证据只记录脱敏状态和摘要，禁止附凭据、内部配置内容或数据库导出。
