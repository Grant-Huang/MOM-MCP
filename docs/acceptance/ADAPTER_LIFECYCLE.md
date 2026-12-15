# 三源工单首个状态转换

## 创建工单会签草案

对应差距清单第 09 项的第一笔操作 `create_work_order`。**Odoo 隔离首单的执行会签与复验已通过；#330 会签议题可关闭。** 已批准一种产品、一个取料范围和一张草稿制造单。放行和库存过账分别验收。 [#330 执行会签](https://github.com/Grant-Huang/MOM-MCP/issues/330#issuecomment-7717859586)

| 审查事项 | 三源候选与本次 Odoo 执行口径 |
| --- | --- |
| 谁可以创建 | 员工或受信代办必须拥有来源原生创建权限，同时持有 MOM-MCP 对该工厂、来源、操作和本次需求的批准。读回权限独立校验。绑定由部署方提供，调用者不可选数据库、租户、公司或其他站点。 |
| 写入哪些内容 | 使用批准的需求引用、产品、正数计划量、来源计量单位和适用的工艺或产线。交期有授权与来源口径时随单登记。通过原生查询确认产品、单位、地点和工艺关联；所有默认为源端已核实规则。 |
| 何时返回成功 | 原系统已提交，且用独立读权限读到唯一、同范围的工单。对账字段为可读工单号、产品、计划量、单位、地点或产线、来源初始状态。回执还需能反查获准需求；原生主键只留在受信记录里。 |
| 如何安全重试 | 受信命令键绑定来源实例、工厂、操作和需求引用，记录规范化请求指纹。重复的同键同内容返回原回执。键相同而内容不同则拒绝。源端需有唯一记录或原子写入回执的证据。回执丢失时先按绑定键读回，查到多个或权限不足则暂停并保留对账记录。 |

### 三源候选与差距

| 来源 | 现有证据 | 正式接入前的验收 |
| --- | --- | --- |
| Odoo | 首个隔离草稿单的权限、并发、丢回执和跨进程独立读回已验证。 | 生产部署与面向员工的写入口另行会签。 |
| OpenMES | ERP 导入需 `erp:orders:import`，新单为 `PENDING`。源端以工单号匹配，`external_system` 与 `external_ref` 的索引并非唯一，默认导入策略包含更新已有工单。 | 验证显式只创建策略、租户内唯一工单号、冲突与读回；以逐行结果识别部分失败。 |
| Carbon | 上游目录有原生 Job 创建操作，要求 `production:create`。 | 在隔离实例核对草稿状态、可读编号和重复键约束，确认有可唯一读回的需求关系，再验证重试。 |

### 验收记录

- Mock 的 `p8b_04_create_and_update_draft` 已在隔离库通过。覆盖同键重试返回原回执、换键重复工单被拒绝、创建后列表和详情匹配需求。该测试只证明 Mock 合同可执行。
### Odoo 隔离库首单实测

测试使用 Odoo Community 19.0 与 PostgreSQL 16.16 的固定摘要镜像。在单独初始化、仅通过私有 Unix 套接字连接的隔离库 `sw06_bot4_draft330_verified` 中运行。Odoo 数据库角色无超级用户、建库或建角色权限。

| 验收场景 | 实际观察 |
| --- | --- |
| 权限和范围拒绝 | 无效密钥、只读密钥请求创建、未批准需求、传入其他公司字段、超出批准数量均被拒绝。创建前工单数仍为 0。写入后修改原请求数量和受信批准的目的库位均被拒绝。创建凭据和无效凭据均无法走独立读回入口。 |
| 提交前回滚 | 从原生接口写入草稿及回执，在提交前回滚。工单数仍为 0，回执也为空。 |
| 并发和丢回执 | 两个独立进程以不同客户端键争用同一批准。PostgreSQL 记录唯一约束拒绝重复插入。胜出方提交后由测试丢弃回执，另一方重试读到先前提交的原单引用。第三个新进程使用原客户端键仍返回同一引用。 |
| 独立只读对账 | 使用另一把 Odoo 密钥在新进程读回 `APPROVED-330` 唯一对应的 `WH/MO/00002`，产品 `MOM-330 Training Pump Housing`，数量 `1 Units`，取料库位 `WH/Stock`，状态 `draft`。单号为本轮观察值，复测核对实际单号与回执的一致性。 |
| 写后库存 | 工单数从 0 到 1。账面库存、预留、非草稿移动及库存移动明细均无变化。Odoo 自动生成 1 条未执行的草稿库存移动。 |

复跑时先新建空的 Odoo Community 19 隔离库，安装 `mrp` 并关掉演示数据。库名以 `sw06_bot4_draft` 开头。准备一个只连接到该库的受信启动脚本。该脚本接收 `shell` 参数，用 Odoo 原生 shell 从标准输入执行 Python，并将进程环境传给 Odoo。使用无建库、建角色或超级用户权限的 PostgreSQL 角色。

~~~sh
python3 -B scripts/check_odoo_draft_order.py \
  --database sw06_bot4_draft330 \
  --shell /path/to/odoo-isolated-launcher
~~~

每次复跑使用新库。验收脚本安装该轮唯一的合成产品、账号和批准绑定，凭据留在进程内。创建身份只用于这个私有隔离控制面。脚本结束时吊销本轮两把密钥，并验证再次调用均被拒绝。初始化失败时停止该隔离实例。通过条件是 9 项拒绝检查、回滚后零工单、并发只形成一条回执及一张草稿、独立读回一致和零库存变化。该验证通过 Odoo 原生 shell 执行，当前验收覆盖该隔离来源和受信启动路径。

## 现有状态转换证据

适用范围为单工单只读观测。来源及映射版本见[能力矩阵](ADAPTER_CAPABILITIES.md)。

| 来源 | 源状态转换 | 证据与业务约束 |
|---|---|---|
| Odoo Community 19.0 | `draft → confirmed` | 本地 JSON-2 读回已确认。制造确认涉及库存移动及物料准备。[运行记录及源码](../EXTERNAL_ADAPTER_DESIGN.md#首个状态转换的对照证据) |
| OpenMES | `PENDING → ACCEPTED` | 本地 Laravel 测试内核对同一工单执行接受并读回。该入口校验更新权限和 `PENDING` 前置状态。实际 HTTP 复验确认接受后源更新时间推进，另一产线工单时间保持原值。[双身份实测与复跑命令](../EXTERNAL_ADAPTER_DESIGN.md#openmes-本地接口验证) · [接受实现](https://github.com/Mes-Open/OpenMes/blob/faccc52a543382922aa8b7d9d79b89e6a30b28d3/backend/app/Http/Controllers/Api/V1/WorkOrderController.php#L136) |
| Carbon Community | `Draft / Planned → Ready` | 固定源码显示放行时先重新计算并尝试运行 MRP，随后按当前状态有条件地更新为 `Ready`。放行还有后续业务动作。本轮证据为源码，真实后端转换待复验。[放行实现](https://github.com/crbnos/carbon/blob/05bd067c0a72ca9f0983f6278d2a7c9bb48b716c/apps/erp/app/modules/production/production.server.ts#L316) |

当前映射逐项保留源值，`normalized_status` 为空，`mapping_issue=unmapped`。未来提议同一规范状态时，需要核对各来源的操作前置条件、库存或计划副作用、进入状态后的可执行操作及反例。运行 `cargo test --locked --test external_order preserves_source_specific_release_states` 验证实际 Rust 投影器。测试使用来源响应夹具。

## Odoo 同一制造单确认前后复验

从 MOM-MCP 根目录构建 `cargo build --locked --example external_order_smoke`，再运行 `bash docs/references/mcp/odoo-adapter-lifecycle-smoke.sh`。脚本只操作新建的 Odoo 和 PostgreSQL 测试容器，使用回环端口，并在退出时清理本次容器及临时凭据。默认使用能力矩阵所列固定 Odoo 镜像。若运行环境使用同摘要重打包的本地镜像，通过 `MOM_ODOO_TEST_IMAGE` 指定该镜像。

固定 Odoo Community 19 和 PostgreSQL 16 实测通过。同一公司身份先经 Rust Adapter 读到 `draft`，测试夹具在 Odoo 内执行 `action_confirm` 后，按同一制造单 ID 读回 `confirmed`。另一公司制造单仍为 `draft`，交换身份验证双方跨公司不可见。写动作由测试夹具执行，Adapter 只查询。此结果为来源直连证据。

## Carbon 放行规则与重读复验

在固定 Carbon 提交 `05bd067c0a72ca9f0983f6278d2a7c9bb48b716c` 上，从 `apps/erp` 运行 `node_modules/.bin/vitest run test/release-jobs.test.ts test/job-status-guard.test.ts`。两套共 28 项通过，验证放行顺序和状态守卫，使用测试依赖替身。

在 MOM-MCP 运行 `cargo test --locked --test external_http rereads_carbon_job_status_after_release`。同一个 Rust Reader 绑定相同公司和 Job ID，分别验证 REST 源从 `Draft` 或 `Planned` 变为 `Ready` 后的重读。记录身份、显示号和映射版本保持一致，规范状态为空。源状态转换由回环夹具驱动，真实部署上的完整放行工作流及前后读回仍按下表补验。

### 真实 Carbon 状态守卫与读回

固定 Carbon 提交与隔离社区后端上，`updateJobStatus` 使用真实认证会话和 PostgREST，按公司、Job ID 和前置状态更新一张新建的合成 Job。Rust Adapter 在更新前读到 `Draft`，更新后按同一 ID 读到 `Ready`。重复请求未命中前置状态，Adapter 再次读到 `Ready`，源更新时间与首次成功更新后的值相同。每次读回也核对另一公司已知 Job 不可见。测试替身记录到一次放行事件调用，实际事件投递待另验。

复跑时，先构建 MOM-MCP 的 `external_order_smoke`，把 [真实来源测试](../references/mcp/carbon-status-guard-live.test.ts) 复制到固定 Carbon 检出的 `apps/erp/test`，在 `apps/erp` 执行 `node_modules/.bin/vitest run test/carbon-status-guard-live.test.ts`。环境提供回环网关 `MOM_CARBON_REST_ORIGIN`、公开项目键 `MOM_CARBON_PROJECT_KEY`、具备测试公司 Job 更新权限的用户会话 `MOM_SAMPLE_TOKEN`、由另一身份确认存在的 `MOM_CARBON_OTHER_JOB_ID`，以及 Rust 示例的绝对路径 `MOM_CARBON_ADAPTER_SMOKE`。隔离服务凭据 `MOM_CARBON_TEST_SERVICE_KEY` 用于夹具设置、清理和 Carbon 内部服务调用。Rust 示例只接收用户会话和公开项目键。CLI 类型生成未启动成功，数据库、认证和 PostgREST 已独立运行并通过此测试。

### 真实 Carbon 最小放行流程

同一测试文件还运行上游 `releaseJobs`。测试额外需要指向隔离 PostgreSQL 的 `SUPABASE_DB_URL`。Carbon 默认的 Vitest 配置使用占位服务凭据，测试只在回环环境为该 worker 设置实际测试栈绑定。用例创建独立库位、Job 和内部工序，运行真实 PostgREST、PostgreSQL 和放行函数。检查该 Job 在成功列表中、返回已调度且无警告，放行日期已写入，Rust 按同一 ID 从 `Draft` 读回 `Ready`。再次放行按 `Ready` 跳过，跳过前后 Adapter 读到同一源更新时间。两个用例均在固定社区后端通过。

最小放行用例还在同一 Job 上验证两次拒绝和恢复。没有工序时拒绝；补上内部工序后，把生产数量改为零，再次拒绝。两次均保留 `Draft`，放行日期为空，事件替身调用数为零，并用 Rust Adapter 读回当前状态。恢复正数量后，原 Job 放行到 `Ready`。测试只修改合成 Job 及其独立库位，公司级备料设置维持原值。

严格备料复验使用合成 Job 的独立库位、启用的工作中心和启用的库位容器。测试在隔离公司临时开启 `requireBackflushStorageUnit`，并在结束时恢复原设置。物料缺少 `Pull From` 时，Carbon 拒绝放行。Rust 读回 `Draft`，放行日期为空，事件替身调用数为零。给同一物料指定有效库位后，无警告放行并读回 `Ready`，原有重复放行和跨公司不可见检查均通过。

自动拣料复验在同一隔离公司临时同时开启 `requireBackflushStorageUnit` 和 `autoPickingListOnRelease`。使用外购物料，缺少 `Pull From` 时无拣料行。补齐后产生一条草稿拣料行，匹配原 Job 的物料、工序、数量 1 和来源库位。重复放行后仍是同一行。测试通过后清理测试库位下的拣料单并恢复原公司设置。此结果验证草稿生成。

真实拣料过账复用同一草稿行。测试在独立地点的仓库库位预置 2 个非追踪物料单位，再调用 Carbon `postPicking` 过账 1 个单位。台账按该拣料行核对仓库 `−1`、工位 `+1` 两条腿，过账后两个库位各剩 1。拣料行状态为 `Picked`，生产物料转指工位库位。再次过账被拒，台账和余额保持一致。Rust Adapter 复读原 Job 仍为 `Ready`，跨公司工单保持不可见。该用例用隔离 PostgreSQL 预置库存，移动调用真实 Carbon 逻辑，测试后按公司、地点和物料精确清理合成台账。

MRP 计划结果、外协采购及实际事件投递需要各自有副作用断言的夹具。事件与遥测模块在本测试中使用替身。

## 后续验收缺口

| 缺口 | 补齐条件与证据 |
|---|---|
| 正式 Observe 接真实三源，当前 0/3 | 宿主批准身份、绑定、凭据和出站后，先在 Odoo 复验，再跑 OpenMES 与 Carbon Community。每站记录正式入口 401／200／404 和第二源身份对范围外记录的独立确认。 |
| 正式身份及故障契约 | 在正式服务层记录过期、撤权、跨世界或未绑定引用的拒绝和零来源调用。记录 502／503 的错误分类、脱敏以及其他来源和 Mock 的零回退。AgentNexus 系列 #266 已提供 502 夹具证据。 |
| Carbon 原生 MCP，授权实例 0/1 | 获得启用 MCP 权益的测试实例。确认工具调用、实际公司边界，并用受信侧记录辨明工具拒绝原因。社区版 REST 证据继续独立登记。 |
| 生命周期与能力扩展 | 真实 Carbon 状态守卫、最小放行和严格备料库位已读回。非追踪物料的草稿拣料和实际过账已验证。仍需验证追踪物料、外协放行、MRP 结果及事件副作用。状态等价、列表、订阅、写入和跨版本兼容随各自切片定义验收。 |
