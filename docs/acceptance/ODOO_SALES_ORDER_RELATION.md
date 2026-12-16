# Odoo 销售订单与制造单的直接关系候选

依据[工单观测本体约定](../WORK_ORDER_ONTOLOGY.md)。本材料供联审，关系发布依赖短期三源签收。

**World Protocol 发布状态（#370）：** `odoo-world-stdio --world-domain erp` 当前只发布库存行 `read_stock_position` 与工单计划用料 `material_requirements`。`fulfills_sales_order` 仍不进入世界能力卡片：宿主公开关系的快照要求与短期三源签收尚未完成；适配器候选读取与 `ExternalObserve` 契约可继续用于联审，但不能作为 AgentPod ERP 世界入口的公开操作。

首个关系样本使用 Odoo Community 19.0 的 `sale_mrp`。制造单的 `sale_line_id` 指向原始销售订单行，该行的 `order_id` 指向销售订单。候选关系 `fulfills_sales_order` 从 `work_order` 指向 `sales_order`，内部保留销售订单行和读取路径作为证据。该关系表示制造需求归属，销售订单保有履约状态。订单显示号和制造单 `origin` 保留为业务文字。Odoo 还有通过 `reference_ids.sale_ids` 派生的关联，此切片只验证直接路径。 [制造单源码](https://github.com/odoo/odoo/blob/d36b9405fe5d2ede753c6d7eceb778ecef20f67b/addons/sale_mrp/models/mrp_production.py#L14) · [销售订单行源码](https://github.com/odoo/odoo/blob/d36b9405fe5d2ede753c6d7eceb778ecef20f67b/addons/sale/models/sale_order_line.py#L34)

三次按 ID 查询使用同一数据库、公司作用域和读取身份。每一跳核对响应记录及公司。两个端点保留各自对象类型及完整来源身份，工单号和销售订单号可在其他实例重复。当前只覆盖 Odoo 内部关系。跨系统关联需另有来自权威来源的匹配证据。

| 读取结果 | 离线契约断言 |
|---|---|
| 三跳各返回唯一且一致的范围内记录 | 生成带来源证据的有向关系 |
| 制造单的 `sale_line_id` 为空 | 记录直接关系缺失。即使 `origin` 与订单显示号相同，也只保留业务文字 |
| 任一记录不可见或不属于绑定公司 | 返回未解析，结果省略目标源 ID |
| 精确查询返回多条记录或返回不同 ID | 记录冲突并停止投影 |
| 关联载荷畸形或记录 ID 无法无损解析 | 记录无效源响应 |

运行 `node --test docs/references/mcp/odoo-sales-order-relation.test.mjs` 执行候选契约。用例使用三个精确查询的响应夹具。上线验收还需验证真实读身份、宿主公开关系、跨系统目标匹配，以及查询间的变化处理。

## Rust 读取候选

`HttpOrderReader::read_odoo_sales_relation` 接收宿主已授权的源工单 ID 和公司 ID，按固定字段依次读取三跳，并核对每跳的记录 ID 与公司。仅显式缺失的直接关系返回空结果，范围外或不可见返回 `NotVisible`，记录冲突返回 `UnexpectedRecord`，畸形响应返回 `InvalidResponse`。成功证据包含源内部标识，供受信侧使用。读取销售订单后，按销售订单行、制造单的顺序复读两条关联边。任一边变更或被清除即返回 `UnexpectedRecord`，复读时不可见仍返回 `NotVisible`。稳定关联最多发出五次 JSON-2 查询，无直接关系只需一次。请求各自独立，复读只能发现比较时可见的变更，无法排除中间改回或最后一次读取之后的变化。宿主公开关系的快照要求仍待评审。

可显式选择 `HttpOrderReader::read_odoo_sales_relation_atomic`，以一次 JSON-2 `web_read` 请求展开固定三层规格。读取器校验制造单 ID、每层公司和嵌套记录结构。HTTP 403 且 Odoo 错误名为 `odoo.exceptions.AccessError` 时返回 `NotVisible`，其他 403、端点 404 和上游故障归为 `SourceUnavailable`。调用者仍须预先授权工单及公司。单事务入口不进行跨版本探测或自动回退，生产接线需确认目标版本及模块。

运行 `cargo test --locked --test odoo_relation` 验证回环 HTTP 请求和提前停止行为。

真实来源复验使用 `MOM_ODOO_RELATION_ORIGIN` 指定测试来源，`MOM_ODOO_RELATION_FIXTURE` 指向仅当前用户可读的本地 JSON 文件。字段含测试数据库 `database`、两套临时凭据 `token` 和 `witness_token`、各自公司的 `company` 和 `other_company`，以及三组样本 `visible`、`hidden`、`unlinked`。每组依次填写制造单、销售订单行、销售订单的 ID。前两组分别属于两个公司，第三组属于第一个公司，制造单只保留订单文字。执行 `cargo test --locked --test odoo_relation reads_live_odoo_relations_with_two_company_identities -- --ignored --exact`。

## Odoo 本地 JSON-2 复核

从仓库根目录运行 `bash docs/references/mcp/odoo-adapter-lifecycle-smoke.sh --sales-relation`，可在本地 Docker 中创建临时双公司样本并执行现有 Rust 真实来源测试。脚本使用关闭演示数据的 `sale_mrp` 数据库，生成各公司的直接关联以及仅填写 `origin` 的制造单。样本和临时 API 凭据只写进调用者可读的临时目录。测试结束时清理样本、容器和网络。 [样本脚本](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/odoo-sales-relation-fixture.py)

使用 Odoo Community 19.0 镜像 `odoo@sha256:03a47921f9eef2c225ded1167fe7828465d2b3177883f30d173bb1c3c792949b` 和 PostgreSQL 16，安装 `sale_mrp`，关闭演示数据。用合成数据在两个公司各准备一条直接关联链，再在第一家公司准备一张仅填写 `origin` 的制造单。给第一家公司专属的读取身份授予制造用户及本人销售订单的访问权限。

以同一 Bearer 凭证和 `X-Odoo-Database`，依次向 `/json/2/<model>/search_read` 发送按 `id` 精确匹配的请求。三个模型均读取 `id` 和 `company_id`，制造单额外读取 `sale_line_id`，销售订单行额外读取 `order_id`。现场记录显示，本公司三跳均返回唯一匹配记录。仅填写 `origin` 的制造单返回 `sale_line_id: false`。相同身份按已知 ID 逐个查询另一公司的三条记录，均返回空数组。证据范围为本地 Odoo JSON-2 和合成业务数据。

同一镜像与 PostgreSQL 16 上，Rust 候选读取器已通过双公司复验。两个单公司身份各自读到预期的制造单、销售订单行和销售订单，交叉读取均返回 `NotVisible`。只填写 `origin` 的同公司制造单返回空关系。复验使用隔离数据库和临时凭据。Docker VFS 空间不足时，将相同镜像摘要的文件系统重打包为单层，保留 Odoo 入口、用户及运行环境。该结果验证实际来源的独立读取，宿主公开关系的快照要求仍待评审。 同一双公司用例已复跑单事务 Rust 入口，确认其关联、交叉不可见及空关系结果与原读取器一致。

加入两条关联边复读后，使用同一固定版本和双公司用例复验通过。关系改指及清除由回环夹具注入，均停止返回关系。实际来源复验覆盖稳定链路、交叉不可见与空关系。

## 候选宿主契约


候选销售单关系只使用已绑定的 Odoo 来源。工单绑定为 OpenMES 或 Carbon 社区 REST 时，返回来源不可用，所有已配置来源零调用，且跳过销售单授权。运行 `cargo test --locked --test external_observe sales_relation_never_reads_non_odoo_binding_or_alternate_source -- --exact` 复跑。

`ExternalObserve::observe_odoo_sales_relation` 接收现有工单选择。宿主按当前调用者授权该工单，并提供受信的租户、站点、来源实例和公司绑定。Adapter 只读取该来源的单事务关联。查到关系后，宿主在同一世界为销售单单独核对授权，并返回其不透明引用。销售单不可见或宿主未提供引用时返回 `NotVisible`。源端明确没有直接关系时返回空结果。成功载荷只有 `kind=fulfills_sales_order`、`work_order_ref` 和 `sales_order_ref`。

运行 `cargo test --locked --test external_observe publishes_only_host_authorized_odoo_relation_references`。回环用例验证工单拒绝时零来源调用、销售单拒绝及空引用、跨公司目标、无关联与成功输出。绑定来源返回 503 时为来源不可用，返回其他制造单记录时为响应无效。两种故障均验证目标授权零调用及备用站点零调用。宿主身份和引用签发、公开路由及错误包络仍需联审，签收按短期验收计划推进。

真实后端复验沿用双公司测试命令，可在样本文件附加 `nested_denied`，填入同公司可读制造单及另一位销售员独占的销售订单行、销售订单 ID。固定版本 Odoo Community 19 和 PostgreSQL 16 上，该用例使用真实 JSON-2 响应调用 `ExternalObserve`，宿主授权及引用签发由测试回调提供。成功结果只含关系类型和两个不透明引用。宿主拒绝销售单时返回 `NotVisible`。带 `nested_denied` 的样本先确认制造单可直读，再验证 Odoo 拒绝展开时仍返回 `NotVisible` 且从未调用目标授权回调。此用例已通过，正式宿主部署按现有短期台账验收。

`--sales-relation` 复验自动创建上述同公司样本，并以额外的临时销售单所有者凭据 `nested_owner_token` 确认完整关联存在。随后以原凭据读取同一制造单，确认直接读取成功、展开关联被拒、宿主的销售单授权回调调用数为零。
