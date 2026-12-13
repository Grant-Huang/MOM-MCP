# 工单观测本体约定 v0.1

候选版本，保留旧版宿主 M3 联审草案。当前 AgentDeck 对接见 [AgentDeck 对接表](https://github.com/Grant-Huang/AgentDeck/blob/main/tasks/MOM-MCP-line.md)。覆盖可追溯的单工单读取，配合 [旧版 World Adapter Observe 契约](https://github.com/Grant-Huang/multi-agent-conv-mvp/blob/bb7c474c9b7e19144e5dacb913ce4dd3a1979804/docs/mom/WORLD_ADAPTER.md#41-observe) 使用。

v0.1 是首期工单观测切片。中期按来源证据增补对象、关系、状态解释和能力。每个新增定义记录业务含义、适用范围、来源映射版本、反例以及兼容策略。源证据不足时保留原值和映射诊断。Mock 的跨工艺验证可以提出候选概念，跨系统等价仍需各来源证据。 [扩展与联调节点](IMPLEMENTATION_PLAN.md#双主轴路线与准出)

## 对象与关系

| 概念 | 业务含义 |
|---|---|
| `work_order` | 一个计划或执行制造工作的生产对象。首期对齐 Odoo 制造单、OpenMES 工单与 Carbon Job。三者的执行、放行和结案规则由各来源保有。 |
| `operation` | 制造对象内的工序。与上级制造单保持类型化关系，首期详情读取不展开。 |
| `sales_order`、`customer_order` | 商业订单对象。只有来源提供可核验关联及其方向时才建立关系。订单号相同不足以证明关联。跨源关系留待后续切片。 |
| 来源与身份 | 业务身份由租户、站点、来源实例、源对象类型和源记录 ID 共同确定。Observe 对外使用世界内不透明引用。显示编号可重复。源记录 ID 以无损字符串存储，权限由绑定与运行时授权共同确定。 |

## 字段与状态

| 字段 | Odoo | OpenMES | Carbon |
|---|---|---|---|
| 源记录 ID | `id` | `data.id` | `id` |
| 显示号 | `name` | `data.order_no` | `jobId` |
| 源作用域 | 数据库与公司绑定 | 站点与产线绑定 | 来源实例与公司绑定 |
| 源状态 | `state` | `data.status` | `status` |
| 更新时间候选 | `write_date`，JSON-2 实测为不带偏移的 UTC | `data.updated_at` | 社区 REST 的 `jobs.updatedAt` 可空，原生 MCP 载荷待实测 |

- 每个观测携带来源引用、观测时点、源状态及映射版本。仅在来源提供可验证版本时返回对象版本。时间统一用 RFC 3339 UTC，来源时间不明确时省略该字段。
- 首轮 `draft`／`confirmed`、`PENDING`／`ACCEPTED`、`Draft`／`Ready` 保留各自源值。确认、接受、就绪对应的条件及副作用需要各自证据，当前 `normalized_status` 为空并给出 `unmapped`。Carbon 的状态样例来自迁移与夹具，待获授权实例读回。
- 规范状态发布须记录来源版本、进入条件、对后续操作的约束及反例。改变现有解释时升级映射版本。数量和单位需要源侧量纲及换算依据，首期单工单观测可省略。
- 不可见、未映射、响应无效和来源故障分别表示。普通调用方的不可见结果不暴露跨范围记录是否存在。来源故障不回退到模拟系统。

## 三系统最低验收

同一个生产 Observe 工单意图须在 Odoo JSON-2、OpenMES HTTP 和 Carbon 社区版 REST 上各执行一次成功读取，并验证来源追溯和源状态、来源内不可见、绑定或凭据失败，以及明确配置来源失败时零模拟调用。保留各来源版本、授权身份的范围和脱敏结果。接口夹具用于离线回归，运行时签收要求各自的实际接口和一次 AgentNexus 系列 串联调用。Carbon 原生 MCP 的授权实例兼容性单独登记。[短期验收台账](acceptance/ADAPTER_READ.md)

### Odoo 源更新时间

固定 Odoo Community 19 与 PostgreSQL 16 的隔离复验将同一合成制造单的 `write_date` 设为已知 UTC 值。在默认上下文、`America/Vancouver` 和 `Asia/Tokyo` 下，用同一身份按同一 ID 查询 JSON-2 `search_read`，三次均返回相同的无偏移时间字符串，并与数据库基准吻合。可用 [Odoo 生命周期脚本](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/references/mcp/odoo-adapter-lifecycle-smoke.sh) 复跑。Odoo 映射 v0.2 将固定格式 `YYYY-MM-DD HH:MM:SS` 转成 RFC 3339 UTC 并输出为 `source_updated_at`。缺失或不符合格式时省略该字段，仍使用 v0.2。Observe 的 `observed_at` 记录 Adapter 读取时刻。 同一脚本将确认前后两次 JSON-2 源时间交给 Rust Adapter 示例，断言 `source_updated_at` 为 UTC 且表示相同时刻。确认后源时间推进。交换公司身份后，另一张仍为草稿的工单也核对其自身源时间。 [Odoo ORM 时间存储约定](https://www.odoo.com/documentation/19.0/developer/reference/backend/orm.html#date-time-fields)

### 快照时间与事件续读

`source_updated_at` 是来源报告的工单更新时间，`observed_at` 是 Adapter 读取时点。来源时间可以缺失，也可以在两次不同快照间相同或回退。每次授权读取都返回本次取得的快照，保留来源时间和状态。候选 Adapter 输出只承载快照观测。事件续读需要独立的来源排序、续读水位、重复投递和过期恢复契约。

运行 `cargo test --locked --test external_observe rereads_snapshots_when_source_time_is_equal_or_older -- --exact`。回环用例针对同一引用连续读取三次，检查状态变化和来源时间相同或回退时的返回值、每次一次来源调用，以及候选输出中省略游标及水位。

### 工单状态缺失与未映射

候选查询输出中，来源未提供状态、返回空值或仅有空白字符时，源状态为空，诊断为 `missing`。来源返回有效文本且尚未建立统一状态映射时，保留文本，诊断为 `unmapped`。两种情况下统一状态均为空。数值等不合约定的状态类型会使整个响应无效。

运行 `cargo test --locked --test external_observe publishes_distinct_diagnostics_for_missing_and_unmapped_source_status -- --exact`，在 OpenMES 回环响应上核对五种情况及候选输出的字段。

### 离线契约回归

运行 `cargo test --locked --test external_order`。用例调用实际 Adapter 的投影器，覆盖三源字段、映射版本、同号及跨作用域身份、记录 ID 精确匹配、缺失或畸形状态及单对象响应形状。数值 ID 在 Rust 中按整数保存并与绑定中的字符串精确匹配。OpenMES HTTP 工单路径接受正的无符号 64 位整数，Odoo JSON-2 查询使用正的有符号 64 位整数。两者的绑定均使用无前导零的十进制字符串。OpenMES 带偏移量的源时间统一为 UTC，Odoo 使用已验证的 UTC 规则，Carbon 社区 REST 将 `jobs.updatedAt` 中带时区的有效时间转为 UTC（映射 `0.2`），空值或无效时间省略。Carbon 原生 MCP 沿用映射 `0.1`。

输入从宿主已解析的绑定及传输层已分类的响应开始。身份元组用于内部断言，产品 Observe 对外使用不透明引用。Carbon 投影用合成记录验证。来源权限、传输包络、故障隔离和宿主接线按[短期验收台账](acceptance/ADAPTER_READ.md)复跑。

## SW-04 发布范围与下一版设计

第 0 线已会签工单词汇 v0.1，保留现有字段、源状态和映射版本。发布后由宿主按提交固定引用。正式三源接线仍以各自的部署证据签收。词汇发布记录覆盖范围、固定提交和可执行样本，当前工单状态的 `unmapped` 继续作为真实含义未知的结果。事件与设备状态作为后续 v0.2 候选，独立记录来源映射版本。 [SW-04](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/760) · [会签](https://github.com/Grant-Huang/multi-agent-conv-mvp/issues/775)

### DES 事件

事件代表特定来源、run 和虚拟分钟发生过的一项事实。公开消费者按世界作用域内的事件 ID 去重，按来源提交位置续读。对象引用由已校验的工厂模型解析。来源只在授权范围内投影原始业务事实，事件顺序和公开字段由 World Adapter 维护。没有证据能解析对象或确认事实时，记录可见的原始类型与 `unmapped` 诊断，由宿主按引用和来源可见性规则处理。

| 候选概念 | 来源样例 | 含义与反例 |
| --- | --- | --- |
| `equipment_stopped` | Mock CNC `cnc_equipment_stopped`，含设备引用和原因 | 设备停机事实。振动警告、工位已占用和班次结束都不能单独解释为停机。 |
| `equipment_alarm` | Mock CNC `cnc_vibration`，含设备、严重程度及振动值 | 设备报警；保留单位 mm/s。只有停机事件或有权来源状态才能改变停机状态。 |
| `equipment_repair_started`、`equipment_repair_completed` | Mock CNC 的对应维修事件，含设备引用 | 维修开始与结束。批准维修或取得写回执无法单独证明维修开始。维修完成无法证明设备已开工。 |
| `quality_check_requested` | Mock CNC `cnc_quality_check`，含 `inspection=required` 与 `cpk` | 需要质量检查，过程能力指标为证据。只有检验对象、结果和量纲均有来源证据时，才映射成质检测量或合格判定。 |
| `material_received` | Mock CNC `receipt_arrival` 与同游标收货落账；装配到货与对应库存变更 | 批次收货事实，来源支持时附数量和单位。只有到货计时事件或预告，保留为未映射原始事件。 |
| `material_recall` | Mock SMT `supplier_recall`，含可解析的料卷引用 | 来源提出召回。冻结、撤销预留及影响范围由后续业务事实确认。 |

v0.2 的词汇按通用内核公开事件定义。现有 CNC 与 SMT 样本用于验证映射。内核准备以下新增与细分事实，字段及映射名随实现验收用例会签。

| 业务事实 | 需要的来源证据 |
| --- | --- |
| 设备进入空闲、待料、堵塞、换型、计划停机 | 设备引用、虚拟分钟、切换后的状态和与状态对应的原因 |
| 部件预警 | 设备、部件、健康指标值及单位。预警单独记录，不改变设备状态 |
| 部件故障与偶发故障 | 设备、故障原因。损耗故障引用部件，已知偶发故障部位时保留部件引用 |
| 预防维修和故障维修 | 设备、可核对的维修类型与开始或结束事实，保留受影响部件 |
| 缓冲区满或空 | 缓冲区引用和提交后的水位，含单位 |
| 工单到达与完工 | 工单引用、到达或完工事实。完工对应实际提交的业务状态 |

已有真实来源工单连接没有提供等价事件证据，需逐来源和版本补充。来源类型、对象映射或量纲解释改变时升级对应映射版本；历史回放继续按事件记录的版本解释。

### 设备状态

设备级状态由来源事件和有效时间限定。运行、空闲、待料、堵塞、故障、维修、换型和计划停机覆盖内核的八种状态。通用停机必须有可核对的原因才可区分故障与计划停机等状态。维修完成只解除维修条件，后继状态从新的设备事实确认。工位占用、工位不可派工和健康标志分别保留。健康指标和部件损伤进入趋势。缺少设备级证据时返回空规范状态和 `unmapped`，保留允许公开的源值。

### 标准样本与发布门槛

- 工单 v0.1 复用 `external_order` 和 `external_observe` 的实际投影及包络样本。样本包含来源及映射版本、作用域、原始记录、期望状态/诊断和记录错配反例。
- 扩展样本从实际 Mock 回放抽取。至少一组覆盖同刻振动警告与停机、维修开始和结束、待检提示与实际测量的区分。另一组覆盖无入账的到货计时、已入账的批次到货及召回未冻结。设备样本覆盖八种状态、预警不改状态、通用停机缺原因、预防维修与故障维修、工位占用缺设备证据。内核公开事件样本增加缓冲区满空和工单到达完工。每个映射版本保留完整标准样本，投影器须通过当前及兼容历史版本的样本。
- 在实施 PR 登记可执行用例后确认新映射版本。v0.1 范围已会签。第 0 线在实现阶段会签 v0.2 命名，第 3 线确认宿主绑定的版本与事件 DTO。已确认的版本由宿主按固定提交引用。范围不明的来源继续标注 `unmapped`。
