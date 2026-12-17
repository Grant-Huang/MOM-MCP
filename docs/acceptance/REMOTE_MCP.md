# 外部系统 MCP 接入候选

README 的[外部系统接入](../../README.md#外部系统接入)提供本地快速验证和客户端配置。本候选已通过本地协议和权限验收，外部 HTTPS 域名和部署目标尚未配置。

联合启动使用 `scripts/start_mom_mcp.py`。仅在授权监听器成功绑定后启动工作台。本机 `/api/preheat/publication` 提供只读摘要，MCP 端口不提供此路由。预热与快照选择不能更改已加载的工单投影。重新部署或切换代理后需用授权请求核实公网读数。

对外路径为 `/MCP`，小写 `/mcp` 同样可用。后端使用标准 Streamable HTTP，逐请求校验 Bearer 集成令牌。默认开放普通工单工具及 v1.2 能力卡片和命名查询，数据来自部署方指定的一份已授权快照。端点使用无会话的 HTTP 请求响应模式。独立服务与联合启动均可加 `--no-world-card-v1-2`，仅发布 `find_work_order` 和 `read_work_order_delay`。 [命名查询请求与回包](../WORLD_PROTOCOL.md#v12-命名查询改造方案)

默认启动读取快照中的 `work_order_delays` 工单投影。没有可见工单时可提供空对象。缺少该字段的通用分析快照会在启动时被拒绝。来源映射明确暂停时可使用 `--world-work-orders-disconnected`。

这一版为服务到服务接入使用单独令牌，每个对接范围独立运行服务。员工身份映射、动态权限和 OAuth 登录仍由后续宿主联调。更换范围或收回访问时，由部署方替换令牌和授权快照，重启服务。快照标明观测时间，查询不实时读源。

## 启动与发布

```sh
cargo build --locked --release --example analysis_snapshot
target/release/examples/analysis_snapshot /srv/mom-mcp/approved-snapshot.json \
  --http-listen 127.0.0.1:4181 \
  --http-token-file /run/secrets/mom-mcp-integration \
  --http-host mom.example.com
```

Linux 上令牌文件仅可由所属用户访问，可设为 `0600`。用 `openssl rand -hex 32` 生成专用值，经部署方的安全通道交付对接方。客户端每次请求使用 `Authorization: Bearer <集成令牌>`。应用只监听回环地址，由同机 TLS 反向代理发布 HTTPS。代理保留原始 Host 和 Authorization，关闭请求头日志中的认证字段，只转发两个 MCP 路径。以下为 Caddy 示例，其中域名需要替换为部署方实际域名。

```caddyfile
mom.example.com {
    @mcp path /MCP /mcp
    reverse_proxy @mcp 127.0.0.1:4181
    respond 404
}
```

外部客户端将实际 `https://实际域名/MCP` 配置为 MCP 地址，携带部署方发放的凭据，初始化后调用 `tools/list`。随后可用 `find_work_order` 查询工单号，再用返回的引用调用 `read_work_order_delay`。浏览器网页请求不在此机器端点的授权范围。

## 验收

生成授权快照时，可在受信来源绑定中提供可公开的实例别名 `sourceInstance` 和已核实的上游版本 `sourceVersion`。实例别名用于区分同一系统的多个部署，应使用稳定的名称。绑定缺失时继续兼容旧快照。 [字段约定](../WORLD_PROTOCOL.md#v12-命名查询改造方案)

```sh
node --test docs/references/mcp/analysis-live-snapshot.test.mjs docs/references/mcp/analysis-native.test.mjs
cargo build --locked --example analysis_snapshot
node scripts/check-remote-mcp.mjs
node scripts/check-remote-mcp.mjs target/debug/examples/analysis_snapshot fixtures/work-order-delay-demo.json --no-world-card-v1-2
node scripts/check-remote-mcp.mjs target/debug/examples/analysis_snapshot fixtures/work-order-delay-demo.json --world-work-orders-disconnected
cargo test --locked --example analysis_snapshot --test world_protocol
```

本地验收使用脱敏测试快照与短期生成的随机令牌。检查大写及小写路由、初始化和工具发现、证据读回、越权引用、禁止写操作、错误令牌及浏览器 Origin（请求来源）拒绝。另验证指定代理 Host 可以访问、非法 Host 被拒绝、非回环监听和公开令牌文件无法启动。正式发布须在目标 HTTPS 地址上由独立外部客户端重复连接、调用和拒绝检查。 [功能地图](../feature-map.toml) · [工单只读闭环](WORK_ORDER_DELAY.md)

验收项 `ADAPTER-WQ-01` 对照 v1.2 草案 C15–C19，检查卡片结构、未知及挂起操作、参数校验、快照时间、工具白名单和双入口结果等价。Rust 测试补验明确已存在但被授权范围排除的工单、歧义、回包大小上限以及既有模拟世界协议。生产 HTTPS 和员工身份动态撤权使用获授权客户端验收。


## 本地双快照对照

`fixtures/work-order-delay-demo.json` 对应 WA 的 `WO-123` / `WO-124`，`fixtures/work-order-delay-demo-b.json` 对应 WB 的 `WO-223`。两份均为合成样本。分别用独立的 `analysis_snapshot <文件> --world-card-v1-2` 连接。核对各自的站点及工单。用对方的工单号或上一次连接返回的工单引用查询，应得到 `NOT_VISIBLE`。部署 D3 使用真实的受限身份、授权快照和撤权流程。

工单快照可从这两个样本的结构开始准备。保留来源、站点、观测时间、空集合 `material`、`lots`、`equipment`，以及按同一内部引用建立的 `production_due` 与 `work_order_delays`。仅保留授权范围内的记录。每条迟交记录的引用需要对应一笔交期记录。`analysis-snapshot.json` 用于通用分析，它未提供工单迟交投影。
