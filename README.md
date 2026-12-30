# MOM-MCP

参与开发、评审、测试或部署前，请先读适用于人和 Agent 的五项规则及验收方法。 [设计宪章](docs/DESIGN_CHARTER.md)

本轮制造分析与 DES 升级从[总控 #491](https://github.com/Grant-Huang/MOM-MCP/issues/491)开始。参见[设计现状与目标](docs/DESIGN.md)和[实施顺序与交接](docs/IMPLEMENTATION_PLAN.md)。每项完成后在原 Issue 新增成果评论，将链接回填总控。

在隔离的 W-A 定时制造版本中启用 [制造与履约证据](docs/DESIGN.md#制造与履约证据)，可核对工单到达、排队、加工、检验和签收的先后顺序。默认关闭。未启用履约模型时，合格数量只能证明生产达成，不能证明准时足量交付。

MOM-MCP 对外定位为制造运营适配器。它把 MES（制造执行系统）、ERP（企业资源计划）和经审核的第三方 MCP 来源映射为一致的业务能力，并保留来源、权限、时间窗和证据。客户可通过普通 MCP 工具接入。支持 v1.2 的客户端可读取默认提供的世界能力卡片，发现连接上已启用的工单业务能力。 [架构设计](docs/DESIGN.md#适配器与组件边界) · [三源分析覆盖](docs/acceptance/NATIVE_ANALYSIS_READS.md)

World 回包使用 `time_context` 区分运行的业务截止、真实采集及订阅进度。站点绑定运行冻结时区规则与班历，返回带偏移的站点时间和规则版本。班次产能分别返回实际排班区间和外沿，跨域查询可用同一时间线的提交令牌核对读取截面。 [时间契约与升级审计](docs/WORLD_PROTOCOL.md#world-时间契约)

DES（离散事件仿真）与模拟 MES 提供独立的模拟来源和验收数据，覆盖数控加工、表面贴装、按单装配、钣金和线束。看板与验收界面通过只读业务结果或已验收快照展示。 [制造能力边界](docs/MES_SCOPE.md) · [世界能力卡片 v1.2 改造方案](docs/WORLD_PROTOCOL.md#v12-命名查询改造方案)

## 启动工作台和 MCP
本机前端服务适配器运维、DES 调试和内部实验验收。正式员工工作台、AI 分析、工厂启用与员工授权由 AgentPod 提供。五类桌面设计用于本库参考和验收，详见[产品职责与部署边界](docs/DESIGN.md#产品职责与部署边界)。

在仓库根目录运行，先准备部署方核准的业务快照和权限为 `0600` 的集成令牌文件。

```sh
cargo build --locked --bin mom-mcp --example analysis_snapshot
python3 scripts/start_mom_mcp.py \
  --snapshot /srv/mom-mcp/approved-snapshot.json \
  --token-file /run/secrets/mom-mcp-integration \
  --mcp-host mom.example.com
```

- 世界接入通过联合启动核对 MES、ERP 的来源与诊断。部署方用 `--binding` 启动获批来源，可同时指定独立 ERP 绑定。 [核验并发布绑定](docs/WORLD_PROTOCOL.md#世界接入工作空间)
- 在「对照与运营分析」和「MCP 接入」展开「来源与证据」，核对预热任务、历史只读快照和联合发布。仅启动 Web 时发布绑定未知。预热、切换快照和刷新均不改变发布授权。已用本机 Chromium 验证发布 A 查看 B 和重新部署切换来源，公网代理需另行核验。
- 本机默认打开「系统概览」。沿左栏进入「世界接入」核对授权来源、能力及发布，进入「仿真建模」查看 W-A 工厂和带版本的场景模板，或到「模拟实验室」创建实验。场景模板页可选择五域 W-A 示例 `wa-five-domain` 版本 1。模型版本页可按设备、质量、仓库、计划和精益配置生成规则，校验后注册新场景版本。模拟实验室可选择五域模板或已注册版本，冻结前预检 18 项读取和返工子指标，运行结束后按匹配、无事件和缺事实逐项对账。世界接入的诊断页按操作说明未接入或返工未知的原因、责任方和建议动作。公开发现仍只声明来源不具备该能力。概览列出最近实验、预热任务与待处理问题。「系统管理」收纳高级验收，「帮助」提供项目说明。窄屏使用「展开导航」查看文字菜单。以 `--settings-site SITE-A` 启动后，仿真建模会提供获准站点的设置入口。 [导航与页面映射](docs/ANALYSIS_WORKBENCH_DESIGN.md#工作空间导航)
- 在「模拟实验室」先选内置模拟 MES 或获准隔离目标，再核对写入位置与影响。
- 在 HTTPS 反向代理上将 `/mcp` 和 `/MCP` 转发至 `127.0.0.1:4181`。获授权的公网客户端使用实际域名和独立集成令牌。工作台和预热控制留在本机。 [HTTPS 代理配置](docs/acceptance/REMOTE_MCP.md#启动与发布)
- 只启动本机工作台时，运行 `cargo run --locked -- web --db probe.sqlite3`。默认预热目录为 `probe.sqlite3.preheat`，脚本为 `scripts/run_workbench_preheat.py`；Mock MES 逐分钟预热受受信命令预算约束（约 14 天，入口上限留出开销）。更长窗口需粗档或多段接续。预热页按「选择写入目标 → 设置参数 → 核对并提交」组织，提交前经服务端核对目标与隔离身份，并核对时长、范围与写入影响；服务端对每次提交独立重校验目标、授权、时长与幂等键。 [预热依赖与验收](docs/acceptance/MOCK_PREHEAT_WORKBENCH.md)
- 快照中的指标标明实测、推导、预设或未知。Odoo 和 OpenMES 预热对账后，证据文件及工作台快照保留隔离环境、来源、W-A 和已对账虚拟分钟。运营分析和下钻均标为历史只读，完工读回无法证明的一次通过率或缺料工单数显示未知。
- W-A 离线预热支持设备逐分钟投影、事件预算分段与同计划校验续跑。旧库可只读，缺少校验值时须从原配置新建预热。 [长周期离线预热](docs/acceptance/WEEKLY_DES_ANALYSIS.md#长周期离线预热)
- 工作台可选已配置的本机 Odoo 或 OpenMES 隔离库。首期为一台机、一张工单，支持最多 7 天预热（Carbon 写入待接入）。核对时若目标已取消配置，页面刷新列表并要求重选。页面分别显示 DES 已提交、来源已写入及已对账分钟。外部预热回归会标明失败阶段和后端拒绝码。 [Odoo 复测](docs/acceptance/MOCK_PREHEAT_WORKBENCH.md#odoo-隔离库预热) · [OpenMES 复测](docs/acceptance/MOCK_PREHEAT_WORKBENCH.md#openmes-隔离库预热)
- 三源用料分析可按已授权引用读取单条工单计划用料。Odoo、OpenMES 已通过原生接口读回，Carbon 通过协议测试。 [工单用料验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#工单计划用料)
- Carbon 库存窗口可按受信配置汇总采购入库、生产领用和移库，并与期初、期末账面余额对账。 [库存流水验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#carbon-库存流水对账)
- 受信启动方可归集三家来源的白名单工单，供现有工单号查询与迟交分析。OpenMES 支持有限分页；Odoo 和 Carbon 提供交期，停工证据保持未知。 [差距交付清单](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/MOCK_MES_SOURCE_GAP.md#逐项交付清单)
- 左栏的[模拟实验室](docs/ANALYSIS_WORKBENCH_DESIGN.md#模拟实验室)供内部实验员运行 W-A 机加工基准组和库存干预组。创建时选择独立样例或显式启用的已发布站点设置版本，预览后冻结时间窗、种子和配置。对账通过后可对照、复现、归档和重新查看。正式员工通过 AgentPod 使用业务服务。实验操作独立于已授权的 MCP 发布。 [实验室验收](docs/acceptance/MOCK_PREHEAT_WORKBENCH.md#模拟实验室验收)
- 受信启动方可读取三家来源的授权工序清单，并用工序引用读回同一工单的明细。OpenMES 已通过隔离库读回。 [三源工序验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#三源工序列表与详情)
- 受信启动方可列出三家来源的获准产品和物料，按业务编号精确查询原生单位与启用状态。 [主数据验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#三源产品与物料主数据)
- 受信启动方可核对三家来源的整单计划用料。Odoo 可读指定取料库位账面与预留，OpenMES 可分别读租户库存与指定仓库的冻结、放行批号余额。 [整单用料验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#三源整单用料及库存证据)
- 受信启动方可核查指定仓库的批号和已过账变动。Odoo 读到单库位，OpenMES 读仓库批号与 ERP 单据，Carbon 从已对账地点台账筛出所属仓库的库位行。 [库存证据验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#三源仓库库位批号与库存流水)
- 受信启动方可核对 OpenMES 生产质检及序列追溯、Carbon 作业与批号共同关联的不合格单，以及 Odoo、Carbon 的已过账领用。 [质量与追溯验收](docs/acceptance/NATIVE_ANALYSIS_READS.md#质量检验与批次追溯)
- Odoo 隔离首单已通过 #330 会签与源端复验。受信验收脚本验证了一种产品、一个取料库位和一张草稿制造单的创建、拒绝、重试及独立读回。 [复测命令与结果](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/acceptance/ADAPTER_LIFECYCLE.md#odoo-隔离库首单实测)
- 数控模拟可在受信场景配置不同的到单批量。Mock MES 与三家来源的能力差距、已接入和复测入口见 [三源能力盘点](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/MOCK_MES_SOURCE_GAP.md)。
- 受信 CNC 场景可按设备重放八态切换、班次和计划停机边界，以及部件故障、健康预警与纠正维修。绑定站点和单次运行的只读通道，以及同一站点的公开世界续读，都可读会签的故障维修与预警字段。 [设备事实设计](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/EQUIPMENT_MANAGER_DESKTOP_DESIGN.md#des-设备事实) · [480 分钟验收](docs/acceptance/P25.md#八态切换与部件故障维修)
- 受信质量分析可从已提交的模拟生产运行读取一次通过率、结案良率、待处置工单及批次隔离影响。通过 `stdio --world-execute --world-quality-analysis` 与站点配置启用。 [质量汇总验收](docs/acceptance/P25.md#质量管理者汇总与处置)
- W-A 场景可启用受信急单插入、交期变更及排队顺位记录。计划读端按站点与运行绑定，相同提交可从控制端核对重放。 [计划验收](docs/acceptance/P25.md#急单与交期变更)
- 受信场景可配置多物料到货日历、指定日取消或延期与库位间定时补货，按虚拟分钟核对供料事实和重放。 [到货与补货验收](docs/acceptance/P25.md#到货日历与定时补货)
- 受信仓库总览按物料与库位核对在手、预留、隔离、可发、流水、库龄和覆盖天数。也可下钻缺料工单和盘点差。库存运营在开启后给出同类同单位的数量 ABC；缺少同币种可比成本时金额 ABC 保持未知。盘点在提交盘点分钟时按业务提交顺序冻结账面、实点、盘差和账面轧差；确认后的调拨、入库、领用和退料冲销只改当前库存并关联原凭证。账面轧差不随查询起点变化。到货与定时补货按 DES 提交分钟过账。 [仓库收发存验收](docs/acceptance/P25.md#仓库管理者看板)
- 页面字体随二进制提供，工作台在离线部署中也能使用同一套排版。 [界面设计](docs/ANALYSIS_WORKBENCH_DESIGN.md#本机-web-界面规范)

本地受信执行连接可读取设备总览和状态区间。启用设备事实的机床可按已提交的八态切换对账。 [设备管理者看板](docs/acceptance/P25.md#设备管理者看板)
- 配置分析计划或启用计划干预的受信运行可查看到期和准交、超期归因、急单影响、齐套缺口及进单与积压。已提交的急单和改期进入同一运行的准交汇总、交期史与影响下钻。 [计划管理者看板验收](docs/acceptance/P25.md#计划管理者看板)

绑定分析连接可读取按产线、班次和日期登记的产能事实快照，供 AgentPod 试算。 [登记与读取](docs/WORLD_PROTOCOL.md#班次产能快照)

离线生产归档可按获准的站点和运行绑定读取累计合格产出。跨小时档与分钟档的窗口保留各段采样颗粒度。卡片与工具 schema 对 `limit` 声明同一 1..1000 边界。 [归档读取](docs/WORLD_PROTOCOL.md#离线生产归档读取) · [数值边界 P25-53](docs/acceptance/P25.md#世界卡片与管理者读的-limit-数值边界)

受信执行下的设备/质量等管理者读不进入 `world.describe`；其 `limit` 在 `tools/list` 的 `inputSchema` 中声明 1..100，与目录校验同源，越界在调用前拒绝。

绑定运行的生产趋势在累计合格产出之外，可在冻结分析计划后同窗读取在制工单数与超期未完工数，缺交期在制以独立序列标缺口。 [趋势验收 P25-46](docs/acceptance/P25.md#有运行绑定的只读生产趋势)

新登记的 CNC 制造场景含班次产能计划时，默认启用 `work_order_stages`。`wa-shift-capacity` 系列的新运行生成可重放的加工及等待区间，既有登记继续按其冻结配置运行。精益桌面通过授权的绑定运行查询这些区间，原始阶段事件仅控制侧可见。班次产能回归核对同一运行中动态到达工单的精益阶段。 [班次产能验收 P25-36](docs/acceptance/P25.md#班次产能事实快照) · [精益阶段验收 P25-47](docs/acceptance/P25.md#精益工单阶段与换型堵塞事实) · [绑定运行验收 P25-56](docs/acceptance/P25.md#制造运营桌面的统一读取)

同一场景下，受信执行连接可读取 `read_work_order_flow` 与 `read_lean_overview`：等待结构来自阶段证据，准交复用计划交付口径；设备域就绪时拼装 OEE，缺仓库/质量域以缺口标明，并附 WIP/瓶颈旁注。计划列表可带当前阶段归因。到达模板壳（未下达的 `WO-1`）不进入到期/超期与分桶；`view=work_in_process` 分页给出可 flow 下钻的 `ARRIVAL-*` 实例。 [精益流动验收 P25-48/49](docs/acceptance/P25.md#精益流动准交与总览拼装) · [计划实例下钻 P25-51](docs/acceptance/P25.md#计划管理者看板)

绑定运行可另开 `--world-lean-value-stream`，只读查询窗口内加工、排队、返工、换型和未分类时间，以及需求节拍、增值比和瓶颈证据。缺阶段事实不报零，零需求不计算节拍。默认 28 项卡片保持不变。 [价值流验收 P25-69](docs/acceptance/P25.md#价值流时间与需求节拍)

绑定运行可另开 `--world-equipment-losses`，只读查询设备可用率、性能、质量、OEE、停机损失和未恢复故障。混合产品按各路线标准秒数乘完成数量加权。缺因子不报零，无预测模型不给出维护结论。 [设备损失验收 P25-70](docs/acceptance/P25.md#设备效率损失与故障恢复)

绑定运行可另开 `--world-quality-yield`，只读查询缺陷 Pareto、DPU、DPMO、良率漏斗、可比工序 RTY，以及按产品和班次的分层与未结处置账龄。缺产品或班次事实时写入缺口，不估算。缺机会数不计算 DPMO，也不转换西格玛等级。默认 28 项卡片保持不变。 [质量良率验收 P25-71](docs/acceptance/P25.md#缺陷分布与过程良率)

绑定运行可另开 `--world-inventory-operations`，只读查询库存周转、同类同单位数量 ABC、需求波动、呆滞和当前缺料。数量 ABC 按净消耗量在同类同单位内累计，版本为 `quantity_abc@2`。定档看计入本项前的累计占比，回包展示计入本项后的累计占比；单项占满本组消耗时列为 A。未配置类别时标明 `category_unmapped`，不把空分级当成没有消耗。场景登记 `stock_policy`（单价、补货提前期、服务水平）后，回包给出安全库存、再订货点、可用天数、金额 ABC 和金额周转；未登记或历史不足时保持为空并写明原因。预留不二次扣减。跨库调拨不计入消耗。已提交的采购承诺和延迟到货计入确认在途，并按工单交期逐桶扣减未覆盖需求；只有已过账且未冲销的入库才从在途扣除，过账被拒绝时数量仍留在途。确认在途按当前已知过账事实重算，查询窗口和当前事实版本分别返回。过账批号只匹配对应承诺批号及其 `-B`、`-H` 分批，并且物料和单位都相同。收货冲销样本使用 `fixtures/wa-cnc-transit-reversal.json`。共享 SMT 物料的注册校验禁止收货冲销，该样本不走 SMT 夹具。过账后库存在手增加 2，冲销后回到过账前；该原料池与批次台账重叠时，库存运营行的收货量保持未知。台账完整的行另给入库冲销量和净收货：净收货为窗口毛收货减窗口内入库冲销，台账不完整时保持 null；跨窗口冲销可使净收货为负，毛收货不为负。入库冲销计入调整，不改变收发存的收入口径。预留只在可发量中扣一次。没有承诺、延迟记录或交期时，在途数量和预计可用量保持未知。默认 28 项卡片保持不变。 [库存运营验收 P25-73](docs/acceptance/P25.md#库存周转与缺料预警)
绑定运行可另开 `--world-quality-measurements`，只读查询连续测量序列、按测量时点匹配的规格分段，以及平衡交叉 Gage R&R。缺单位不合并；缺试次、评价人或校准只保留原始记录和限制。默认 28 项卡片保持不变。 [连续测量验收 P25-72](docs/acceptance/P25.md#连续测量规格分段与量具研究)

场景可冻结 `process_sampling`。提交分钟在设备活动记录之后按功率曲线积分电量：运行用 `running_kw`，待机、等料、阻塞和换型用 `idle_kw`，故障、维修和计划停机用 `fault_kw`。未冻结设备事实时仍按运行功率。缺采不补成长时间超限，子表不计入站点合计。恒定 60 kW 运行 2 小时为 120 kWh。默认采样不改变工单和故障轨迹。需要演示 #490 时，在一个采样点显式配置 `"diameter_shift_um": 30` 并启用定时加工和 `sampling_v1`。同设备加工完工分钟的有效值达到上限时，初检直径增加 30 μm，按原规格判定。默认公开卡片不增加采样操作。 [工艺采样验收 P25-76](docs/acceptance/P25.md#工艺采样报警与能耗积分)

绑定运行可另开 `--world-process-series`，只读查询已提交工艺时序、缺采区间、短峰、报警和检验关联。同一设备换型按当时产品分段，规格按检验时点分段。下钻核对加工时点原值、告警和检验时间。缺采不插值，工单重叠时不强行归属。默认 28 项卡片保持不变。 [工艺时序验收 P25-77](docs/acceptance/P25.md#工艺时序报警与检验关联)

绑定运行可另开 `--world-energy-efficiency`，只读查询窗口电量、峰值负荷、父子表合计、单位良品消耗和成本边界。采样已记录活动时，回包分列运行、待机、停机和未分摊电量，四项合计等于窗口电量。父子表不重复累计。无合格产出或窗口与产出范围不一致时单耗为 null。缺价表时成本为 null。默认 28 项卡片保持不变。 [能耗验收 P25-78](docs/acceptance/P25.md#能耗峰值负荷与单位良品消耗)

绑定运行可另开 `--world-lot-genealogy`，只读查询批次上下游、受影响工单和来料不合格件。读取先定位目标批次，再按节点上限分页，并返回去重后的总边数；末页游标为 null。检验未完成或不是全检时，PPM 保持不可算。抽样或未检批次只报告收货批量，样本分母未知时不推全批。拆分再合批、返工回路和未冲销的工序退料按已提交事实成边。退料边编号使用 `return-` 前缀，并返回退料凭证、入账库位和发生分钟。退料后再移库不改写该库位。分页不重复，冲销后从有效谱系消失，跨站点绑定失败时不返回对端批次身份。缺少退料台账，或旧库只补建了空退料表时标明缺口，不报成零退料。预热快照保存并恢复退料记账标记。缺发运记录时不把批次标为已交付。默认 28 项卡片保持不变。 [批次谱系验收 P25-74](docs/acceptance/P25.md#批次谱系与来料绩效)
绑定运行可另开 `--world-quality-spc`，只读查询控制图、过程能力和改善前后同口径对比。规格限与控制限分列；样本不足、零方差、混合规格、跨窗规格变更、失稳或测量系统不可信时不发布合格认证。跨窗规格变更不改冻结控制限。窗口之前最近一次合格的量具研究仍可使用，末尾未满的子组不参与组内波动和控制图，两者都在回包中注明。属性图按检验批次给出 p、np、c、u 的逐点值。样本量变化时 p、u 按该点样本量计算控制限，np、c 不发布固定控制限。默认 28 项卡片保持不变。 [过程能力验收 P25-75](docs/acceptance/P25.md#控制图过程能力与同口径对比)

外部 MCP client 搭五套分析桌面的连接方式、工具矩阵与 `gaps` 处理见 [外部分析桌面 MCP 对接指南](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/EXTERNAL_ANALYSIS_DESKTOP_MCP_GUIDE.md)。`--world-execute` 下管理者只读回包带与 `world.query` 同形的 World Protocol 信封（`as_of` 为 RFC3339 字符串，不用整数分钟）。AgentPod 从 `world-adapter` 的运行绑定读取。 [信封约定](docs/WORLD_PROTOCOL.md#受信执行通道的管理者读回包) · [P25-52](docs/acceptance/P25.md#受信执行管理者读信封)

## 外部系统接入

**接入路径为 `/MCP`，小写 `/mcp` 也可使用。** 这是采用 Streamable HTTP 的只读 MCP（模型上下文协议）端点。本地验收已通过，外部 HTTPS 域名和部署目标尚未配置。

部署后，外部客户端使用实际的 `https://<部署域名>/MCP`，每次请求携带 `Authorization: Bearer <集成令牌>`。连接初始化后调用 `tools/list` 查看工具。首版从一份已授权的快照中提供两项读取：

1. 用 `find_work_order` 按完整工单号查找，例如 `WO-123`。
2. 用返回的 `reference` 调用 `read_work_order_delay`，查看制造交期、实际完工、超期时长、已记录停工及来源。停工是核查线索，根因需有独立证据。

快速验证连接和权限边界：

```sh
cargo build --locked --example analysis_snapshot
node scripts/check-remote-mcp.mjs
```

手动联调时，可在仓库根目录用脱敏 OpenMES 示例快照启动本机端点：

```sh
mom_mcp_token_file="$(mktemp)"
trap 'rm -f "$mom_mcp_token_file"' EXIT
openssl rand -hex 32 > "$mom_mcp_token_file"
target/debug/examples/analysis_snapshot fixtures/work-order-delay-demo.json \
  --http-listen 127.0.0.1:4181 --http-token-file "$mom_mcp_token_file"
```

将客户端的服务地址填为 `http://127.0.0.1:4181/MCP`，令牌从该临时文件取得。外部部署使用预先授权的业务快照、独立集成令牌和 HTTPS 反向代理。 [部署和验收说明](docs/acceptance/REMOTE_MCP.md) · [工单迟交原型与复跑](docs/acceptance/WORK_ORDER_DELAY.md) · **[完整部署指南（含令牌与排障）](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md)**

`analysis_snapshot` 在 HTTP 模式和使用 `--work-order-assistant` 的工单模式中默认提供 v1.2 能力卡片。用 `--no-world-card-v1-2` 可保留普通工单工具。读取 v1.2 卡片后，客户端可用 `world.query` 按工单号查找，再用返回的引用读取迟交证据。 [请求样例和错误码](docs/WORLD_PROTOCOL.md#v12-命名查询改造方案)

### AgentPod 接入方式

部署方通过 `target/debug/mom-mcp world-adapter --binding mes.json` 发布唯一的 `mes` 连接。可用 stdio 或加 HTTP 参数经 TLS 代理发布。AgentPod 先调用 `world.describe`，仅使用当前绑定开放的操作。[三种配置与可执行验收](docs/WORLD_PROTOCOL.md#接入模式)覆盖冻结运行、本机 Odoo 替身和授权快照，未验证生产 Odoo。运行绑定加 `"evidence": true` 后可一次取齐设备状态、计划工单和库存收发存，检查后按编号读取，并由 FDE 登记口径核对结果，或导入 AgentPod 导出的核对记录，默认关闭，见[证据包](docs/WORLD_PROTOCOL.md#证据包第一版)。加 `"knowledge"` 后可发布 FDE 确认过的口径、规则和经验，见[已确认的业务知识](docs/WORLD_PROTOCOL.md#已确认的业务知识)。加 `"customer_files"` 后可把客户导出的表格作为单独的查询发布，见[客户文件](docs/WORLD_PROTOCOL.md#客户文件)。

只能提供数据库访问的客户系统可编写映射后只读接入，支持 PostgreSQL 和 SQL Server，未接过真实客户库。接入客户的 SQL Server 时使用 [接入清单](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/SQL_SERVER_ONBOARDING.md)。用法见 [数据库来源](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/WORLD_PROTOCOL.md#数据库来源)，设计见 [通用数据库只读连接器设计](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DATABASE_CONNECTOR_DESIGN.md)。

MES 数据库绑定可选择接入[已批准工艺路线](docs/WORLD_PROTOCOL.md#已批准工艺路线)。查询 `mes.production.read_approved_route` 默认不发布，映射确认后为 prototype。运行 `python3 -B scripts/check_approved_route.py` 验证隔离仿真。真实 MES 的字段出处、只读授权和独立样本仍待验收。

以下是运行来源的独立运维命令，仅用于核对冻结运行及桌面授权。

```sh
cargo build --locked --bin mom-mcp
target/debug/mom-mcp mes-world --db /srv/mom-mcp/runs.sqlite3 \
  --world-run "$MOM_BOUND_RUN_ID" --production-site SITE-A \
  --production-settings-db /srv/mom-mcp/site-settings.sqlite3
```

远程接入时，在同一条服务命令上加 `--http-listen 127.0.0.1:4185 --http-token-file <私有令牌文件> --http-host <部署域名>`，再由可信 TLS 代理仅发布 `/mcp` 和 `/MCP`。 [运行入口发布与公网切换方案](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md#运行入口的-http-发布)

站点须与运行创建时冻结的设置一致，`MOM_BOUND_RUN_ID` 使用该运行库中的实际编号。本地可用 [P25-36](docs/acceptance/P25.md#班次产能事实快照) 在临时运行库验收班次产能。Odoo 接入见 [Odoo 工单与 ERP 只读入口](docs/WORLD_PROTOCOL.md#odoo-工单只读入口)。

AgentPod 使用 `world.describe` 查看已开放的读取操作，再用 `world.query` 查询工单迟交、计划、标准节拍、设备日历和已登记的班次产能。查询须同时提供字符串 `operation` 和对象 `arguments`，缺项或多传顶层字段时返回 `INVALID_ARGUMENT`。五个受信启动开关可在同一连接开放设备、质量、仓库、计划和精益的 18 项桌面读取。未开启或缺少场景登记的能力标为 `not_connected`。 [统一入口协议](docs/WORLD_PROTOCOL.md#单一制造执行世界) · [班次产能快照](docs/WORLD_PROTOCOL.md#班次产能快照) · [五桌面接入表](docs/WORLD_PROTOCOL.md#统一入口的制造运营桌面)

绑定运行的 v1.2 能力卡片用点号路径声明查询返回的嵌套字段。桌面可从卡片确认数组元素的业务字段、比率、单位和空值含义，例如 `groups.efficiency.oee`、`backlog.overdue_open`、`trend.series.points`。 [查询结果字段约定](docs/WORLD_PROTOCOL.md#查询结果字段)

班次产能和设备日历查询可显式要求报告已授权且完整提交的无活动窗口，便于部署时区分空窗和不可见范围。空窗报告仅依据可归属到该窗口的已提交活动。 [空窗查询约定](docs/WORLD_PROTOCOL.md#已授权窗口无生产活动)

管理员若要在设置页展示“可启用但未启用”的能力与缺哪些开关，可运行独立命令（不改 `describe`）：

```sh
target/debug/mom-mcp world-catalog --json
```

目录只含元数据，与启动开关同源。 [管理员可启用能力目录](docs/WORLD_PROTOCOL.md#管理员可启用能力目录)

## 部署环境待验收

部署 Agent 可复测已授权公网工单快照、本机预热接口，以及 AgentPod 在绑定运行上的工单查找与迟交、计划、标准节拍、设备日历、设备清单和班次产能。操作步骤与令牌管理见[完整部署指南](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md)；七天运行从输出的 `run-evidence.json` 读取顶层 `run_id` 进行绑定。 [部署环境验收清单](docs/acceptance/DEPLOYMENT_TEST_CHECKLIST.md) · [绑定运行启动与越界复测](docs/acceptance/DEPLOYMENT_TEST_CHECKLIST.md#agentpod-绑定运行的分析与设备清单验收)

AgentPod 另有会议纪要引文、智谱套餐模型、双世界桌面以及失败重试的部署验收项。 [AgentPod 补充验收](docs/acceptance/DEPLOYMENT_TEST_CHECKLIST.md#agentpod-会议纪要模型与桌面的补充验收)

## 文档导航

| 了解什么 | 文档 |
| --- | --- |
| 五类车间如何启动、验收与恢复 | [五行业发布与恢复](docs/RELEASE.md) |
| 模拟与外部适配的架构、目标和进度 | [架构设计](docs/DESIGN.md) · [双主轴路线与准出](docs/IMPLEMENTATION_PLAN.md#双主轴路线与准出) |
| 外部 MES 的原生证据和业务复跑 | [OpenMES 批次隔离与 Carbon 备料放行](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/EXTERNAL_OPERATING_SCENARIOS.md) |
| 运营工作台、数据口径与 AgentPod 接入分工 | [运营工作台设计](docs/ANALYSIS_WORKBENCH_DESIGN.md) · [W-A 分析字段](docs/ANALYSIS_WORKBENCH_DESIGN.md#w-a-分析字段263) |

## 启动验收台

使用仓库固定的 Rust 工具链，在仓库根目录运行：

```sh
cargo run --locked -- web --acceptance-only --db probe.sqlite3
```

打开终端输出的本地地址，从介绍页进入接入验收台。点击「加载 MCP 工具」，先调用 `get_probe`，再选择 `set_probe` 填写测试值和幂等键，最后重新查询状态。首次验收可使用新的数据库文件路径，独立于已有的验收记录。

## 当前对接与历史兼容

AgentPod 是当前对接平台。部署方按[接入方式](#agentpod-接入方式)配置唯一的 `world-adapter` 连接。工厂配置、员工授权与来源绑定的职责见[工作台接入分工](docs/ANALYSIS_WORKBENCH_DESIGN.md#agentpod-对接归属)。上线前按[部署验收清单](docs/acceptance/DEPLOYMENT_TEST_CHECKLIST.md)在目标 AgentPod 复跑。

AgentDeck 的 R1 到 R10 专项需求、旧接口和固定版本验收保留为历史兼容与追溯资料。带 `MOM_AGENTNEXUS` 的命令用于旧版回归。 [历史需求与会签](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/AGENTDECK_M1_REQUESTS.md) · [跨仓验收依赖](docs/acceptance/LEGACY_HOST_GATE.md)

## 复跑旧版宿主的接入探针

```sh
cargo build --locked
```

将 [旧版宿主的示例配置](config/agentnexus.p0.toml) 合入测试实例并替换绝对路径。旧版宿主会启动 stdio 服务。用 `mom_probe.get_probe` 查看值，再用 `{"value":42,"idempotency_key":"p0-write-1"}` 调用 `mom_probe.set_probe`。重复提交原请求可取得原结果，改用其他参数复用同一键会返回 `IDEMPOTENCY_CONFLICT`。

可预期的业务拒绝位于结构化回包的 `ok` 和 `code` 字段。超时后重建连接，使用同一数据库查询或按原键和参数重试。

## 验证与签收

W-A 设备清单通过独立的 `--world-equipment-list` 启用。使用 `wa-cnc@2` 读取明确配置的机型。 [设备清单验收](docs/acceptance/P25.md#w-a-设备清单269)

设备维护验收支持固定种子连续复跑两个七天样本，核对计划停机、振动故障、维修恢复、加工计时及库存和产出。运行 `python -B scripts/check_weekly_maintenance.py target/weekly-des/maintenance`。 [设备维护复跑](docs/acceptance/WEEKLY_DES_ANALYSIS.md#计划停机故障和维修的固定种子复跑)

下文的 `MOM_AGENTNEXUS` 命令用于旧宿主回归。依赖、替换条件和签收人见 [跨仓验收依赖清单](docs/acceptance/LEGACY_HOST_GATE.md)。

```sh
npm ci
npx playwright install chromium
npm run acceptance -- P0
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P0 --gate
```

本地命令通过 [feature map](docs/feature-map.toml) 选择 Rust stdio 和浏览器测试。严格门槛还会对固定的旧宿主版本运行实际连接、Agent 工具使用和 CNC 复跑验证。验证使用该仓库的临时源码副本。可以设置 `MOM_CHROMIUM` 使用已安装的 Chromium。浏览器报告保存在 `test-results/browser.json`。

深化场景的候选安装、验收和恢复见 [五行业发布候选](docs/RELEASE.md#p15-五行业发布候选)。

参见 [P0 验收](docs/acceptance/P0.md)、[架构设计](docs/DESIGN.md) 与 [测试及 Mock 替换计划](docs/TEST_AND_MOCK_PLAN.md)。

## P1 场景工具

从「系统管理」进入「场景验收台」，加载 CNC、SMT 或按单装配夹具。每次打开生成独立的 `run_id`；切换后可重新搜索并复查各自的物料状态。P2 的虚拟时间由服务端持有，按评测控制请求和模型规则推进。

隔离测试可使用 [P1 示例配置](config/agentnexus.p1.toml) 启用场景工具。正式宿主使用 `stdio --world-read-only` 和私有的 `stdio --world-execute`，调用参数见 [接入设计](docs/DESIGN.md#mcp-与运行实例)。可信调用端可用 `register-scenario` 注册定义：

```sh
cargo run --locked -- register-scenario --db scenarios.sqlite3 --file /path/to/my-scenario.json
```

五域制造模板位于 [fixtures/wa-five-domain.json](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/wa-five-domain.json)。生成、注册、推进、绑定和验证使用隔离目录，不改业务库，也不自动发布：

```sh
python3 -B scripts/run_five_domain_template.py generate --output /tmp/wa-five-domain.json
python3 -B scripts/run_five_domain_template.py register --database /tmp/five-domain.sqlite --settings /tmp/five-domain-settings.sqlite --output /tmp/wa-five-domain-registered.json
python3 -B scripts/run_five_domain_template.py advance --database /tmp/five-domain.sqlite --settings /tmp/five-domain-settings.sqlite
python3 -B scripts/run_five_domain_template.py bind --output /tmp/five-domain-binding.json --database /tmp/five-domain.sqlite --settings /tmp/five-domain-settings.sqlite --run RUN_ID
python3 -B scripts/run_five_domain_template.py prepare --output /srv/mom-mcp/five-domain
python3 -B scripts/run_five_domain_template.py verify
```

`prepare` 一次完成登记、推进和绑定，供部署方切换公网入口使用。它只接受新的持久目录，核对全部操作已接入，不启动也不发布服务。 [切换步骤](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/DEPLOYMENT_GUIDE.md#把公网入口切换到五域模板运行)

`register` 写入隔离场景库并配置站点班次。`advance` 创建产品、推进到第 36 分钟并保存快照。`bind` 写出五域桌面绑定。`verify` 在本机模拟运行上核对 18 项桌面读取、返工、盘点和班次产能。部署入口仍须单独验收。

要让工作桌面分析近期数据，用 `run_recent_week.py` 生成结束于当前整点的运行：

```sh
python3 -B scripts/run_recent_week.py prepare --output /srv/mom-mcp/recent-week --days 7
python3 -B scripts/run_recent_week.py extend --output /srv/mom-mcp/recent-week --minutes 60
python3 -B scripts/run_recent_week.py verify
```

`prepare` 在五域模板上增加故障与维修、换型、短停、检验缺陷、采购到货、盘点、班次计划和用电，并打开全部 39 项读取。引擎逐分钟提交，七天约需 20 到 50 分钟，视机器负载而定。设备故障后不会自行恢复，脚本以监督连接读取停机事件并派出维修。`extend` 可在来源和桌面保持运行时继续推进。原料盘点按与账面的差异登记，七次中四次相符、两次差一两件，第六天少一批 10 件供追查。班次计划登记标准节拍和匿名班组，班次产能快照可直接用于试算；人数和每人看机数是模拟设定值。`verify` 用固定起点短跑，核对故障、派工、维修、恢复生产、盘点差异、节拍与班组、微停、待机原因、缺陷现象和返工总览。场景另登记三种模拟缺陷现象（尺寸超差、毛刺、划伤）。脚本不启动也不发布服务，数据均为模拟。

`world.describe` 在这 18 项和班次产能上附带可选的 `analysis` 说明，契约为 `analysis_read@1`。说明包含业务问题、必需参数、输出路径、证据条件和分页终止，并标明单项读取不是完整分析。旧客户端可以忽略该字段。用 `python3 -B scripts/check_analysis_read_contract.py` 核对真实回包。脱敏样例见 [fixtures/analysis-read-samples.json](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/analysis-read-samples.json)。

部署方在 `mes-world` 上增加 `--world-shift-attainment` 后，可读取已登记班次的计划达成、小时进度、产能负荷和交付偏差，并用 `mes.production.list_shift_plans` 列出可读的产线、班次和日期。默认卡片仍为 28 项。整班计划不会被写成小时计划；只有调用方声明 `hourly_plan_assumption: "linear"` 时才按线性假设分摊。待检量包含已完工并进入终检、尚未通过或报废的数量。超期未完只数到已提交分钟仍未完工的工单，班次外已完工和已报废的不计入。缺少订单行和签收依据时不计算客户 OTIF。读取不推进运行。验收见 [P25-68](docs/acceptance/P25.md#班次达成与交付偏差)。

只读接入按发现、最小查询和既有错误码分类。服务端不自动重试。用 `python3 -B scripts/check_read_reliability.py` 复跑成功、空集、缺证据、拒绝、未授权、离线、超时和恢复。脱敏样例见 [fixtures/read-reliability-samples.json](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/read-reliability-samples.json)。

以 [CNC 夹具](https://github.com/Grant-Huang/MOM-MCP/blob/master/fixtures/cnc.json) 为起点，选用新的场景 ID 或版本。同名同版本一旦注册就保留原定义。在线 `advance_to` 与离线预热按同一分钟顺序投影仓库、到货、设备和工序事实；投影失败时该分钟整笔回滚。可选的 `event_rules` 使用分布参数描述相对延迟，P1 只校验和存储规则。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P1 --gate
```

## P2 仿真时钟与评测控制

普通 Agent 可调用 `read_events`，从 `after=0` 开始，使用返回的 `event_cursor` 读取下一页。读操作不会推进时钟。业务游标 `cursor` 仍用于 P1 业务写入，DES 使用独立的 `event_cursor`。

仅在本地评测时启用控制入口：

```sh
cargo run --locked -- web --acceptance-only --db p2-test.sqlite3 --control-tools
```

评测 stdio 进程可使用 `stdio --scenario-tools --control-tools`。控制方通过 `advance_run` 指定事件和时间预算，`intervene_run` 根据当前服务端时刻安排维修，并可通过 `inspect_run` 获取未来候选、诊断、重放记录及重新执行的校验结果。隔离评测中的 Agent 使用 `--scenario-tools`。

正式宿主的 `--world-execute` 默认仍用独立 DES（直接 `advance_to`）。需要定速演示或真实数据跟随时，受信通道可调用 `set_run_pace` / `set_run_follow`，再由 `tick_run_control` 在预算及当次安全截止内提交。暂停停止提交，进程重启或单调时钟回拨后须重新启用调度。`read_run_control_status` 供只读端查看目标与已提交进度。公开 World 读连接不暴露写控制。详见 [运行控制模式](docs/WORLD_PROTOCOL.md#运行控制模式定速与跟随) 与 [P25-59](docs/acceptance/P25.md#定速演示与真实跟随控制)。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P2 --gate
```

## P3 汽车零部件 CNC

在场景验收台选择 `cnc@2` 泵体生产夹具。先打开场景，再通过工具搜索进入制造操作。夹具含两张各 10 件的工单及一个原料批次。正常流程使用 WO-1，WO-2 可用于并发争料验证。

| 流程 | 工具 |
|---|---|
| 下达与准备 | `release_order`、`dispatch_operation` 和 `issue_material` |
| 工序执行 | `start_operation` 和 `report_operation`，依次执行 `machining` 与 `assembly` |
| 质量与关单 | 派工至 `inspection`，再调用 `inspect_units`、必要时调用 `disposition`，最后 `close_order` |
| 复查与纠正 | `mes_status`、`trace`、`reverse_report` |

每次写入带 `idempotency_key`，可选 `expected_cursor` 检查当前业务版本。原料在机加工报工事务中实际扣减。终检和处置是分开的模拟动作，每次关单前必须处理质量冻结。使用 `cnc-shortage@1` 验证到货，使用 `cnc-lot@1` 验证来料偏差。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P3 --gate
```

## P4 电子装联 SMT

在场景验收台选择 `smt@2`。两张工单共享同一料卷，另有对照料卷。所有写入带不同的 `idempotency_key`，重放须保留原参数和键。

| 流程 | 工具 |
|---|---|
| 生产 | `smt_release`、`smt_load`、`smt_place`、`smt_aoi`、`smt_split`、`smt_finish` |
| 查询 | `smt_status` 查看上料历史和余量，`smt_trace` 按料卷、拼板或单板查实际谱系 |
| 异常 | 通过 `read_events` 获取已交付的召回游标，再调用 `smt_isolate` |
| 处置 | `smt_rework` 更换料卷元件，`smt_retest` 合格后放行，或使用 `smt_scrap` 登记报废 |

启动评测控制后，可推进虚拟时间观察供应商召回和 AOI 扰动。两者按 SMT 模型的延迟分布生成。SMT 夹具为每板一个元件的最小模型，贴装和替换都会扣减相应料卷余量。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P4 --gate
```

## P5 工业设备按单装配

在场景验收台使用 `assembly@2` 走正常装配，或用 `assembly-shortage@1` 验证缺料和返修。两张工单具有不同交期与工位能力要求。写操作需提供 `idempotency_key`。

| 流程 | 工具 |
|---|---|
| 齐套及装配 | `assembly_kit`、`assembly_substitute`、`assembly_dispatch`、`assembly_build` |
| 终测资源 | `assembly_priority` 调整队列，`assembly_start_test` 占用唯一测试台 |
| 返修及交付 | 评测控制推进服务器时钟后，调用 `assembly_finish_test`。失败时返修并重新测试，合格后调用 `assembly_deliver` |
| 可追溯性 | `assembly_trace` 按工单、序列号或零件查询实装、更换资格、终测区间及交付反馈 |

`assembly_start_test` 只负责安排模拟完成事件，耗时由 DES 抽样。工具不会接受调用方提交的终测结果。夹具共用一座测试台，终测队列按优先级、交期与工单 ID 排序。

```sh
MOM_AGENTNEXUS=../multi-agent-conv-mvp npm run acceptance -- P5 --gate
```

下一轮见 [五行业 MES 工具链扩展计划](docs/MES_EXPANSION_PLAN.md) 和 [P8 验收](docs/acceptance/P8.md)。

质量桌面的 CNC 场景可启用首件失败和自动检验返工证据。P25-32 与 P25-33 验证首次检验、设备占用、复检入库或报废，以及快照重放；配置型首件门禁与绑定失败字段由 P10-02/03、P25-33、P25-35 覆盖。 [质量桌面设计](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/QUALITY_MANAGER_DESKTOP_DESIGN.md)

质量管理者总览可按工序、设备和班次核对返工占机分钟、件数、次数与复检结局。P25-42 使用同一运行的终检、处置和快照证据对账。 [返工汇总](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/QUALITY_MANAGER_DESKTOP_DESIGN.md#返工汇总)

### 桌面绑定交接复验

运行 `cargo build --locked` 后执行 `python3 -B scripts/check_desktop_handoff.py`。脚本新建两组临时仿真绑定，核对班次、返工、分页与切源恢复，退出时清理。仅输出脱敏统计。真实桌面及 HTTP 授权验收另见 #470。

## 每小时任务协调

原部署操作员可按[本机只读领取指南](https://github.com/Grant-Huang/MOM-MCP/blob/master/docs/ROLE_CLAIM.md)绑定唯一已有 Codex 会话，在本机接收 #457 两个 S3 范围的通知。先运行 `python3 -B scripts/role_claim.py` 预演。排队成功不等于实际唤醒或接管。总控内的已验收归档行不再触发责任冲突。

[四方协作规范 B](https://github.com/Grant-Huang/MOM-MCP/issues/491#issuecomment-7895593347) 的入口为 [总控 #491](https://github.com/Grant-Huang/MOM-MCP/issues/491) 八列状态表。将原单编号放在范围开头，同一行写明对应 PR 编号。按可独立验收范围分行。责任冲突、显式循环等待或版本不明时由规划设计核实。设计与实测标准见 [#538 主动协调 v1.1](https://github.com/Grant-Huang/MOM-MCP/pull/538#issuecomment-7898501458)。

[Hourly coordination B](https://github.com/Grant-Huang/MOM-MCP/blob/master/.github/workflows/hourly-coordination.yml) 在默认分支每小时 UTC 第 14 分钟计划触发，GitHub 排队可能延迟。先在只读作业分页核对开放单、所有开放 PR、最近 24 小时更新的合并记录和表内关联 PR，读取评审、普通评论和行内讨论。按 SHA 核实明确结论。请求修改满 1 小时提示开发接管，满 2 小时仍无回执时协调，满 4 小时仍未接管时请规划设计核实解锁条件。新提交满 1 小时、缺首次交接满 1 小时、缺技术验收满 2 小时以及临期窗口按各自判据处理。计时使用 UTC。开发应在对应 PR 回复，例如 `## 开发 Agent｜确认接管｜#538｜4959bc9` 或 `## 修改回复｜开发 Agent`，接管与逐项回复均注明当前 SHA。规划设计复核交接时可用 `## 规划设计 Agent｜确认接管｜#478` 并附原交接链接。开发移交中提及下一位执行人不会替代规划设计回执。协调提醒和机器人评论不算开发回执。

仅定时执行或明确关闭手动预览时，第二个作业才会对候选指纹重新取证，使用 `issues: write` 仅向本仓受信开放原单和 #491 追加协调评论。原单即总控时只发一次。写前复查，写后核实，由每个目标上的机器人事件标记跨运行去重。单侧失败或限流可重跑，仍有效时只补缺侧。不要删除机器人标记。无候选时不写入。流程不执行评论中的命令，不修改状态、评审、合并、关单、改绑或部署。

- 本地使用已获授权的 GitHub CLI 在仓库根目录运行 `python3 -B scripts/coordination.py`，只生成摘要。离线测试运行 `python3 -B scripts/test_coordination.py`。
- 合入后运行 `gh workflow run hourly-coordination.yml --ref master -f dry_run=true` 预览，显式设为 `false` 才走完整协调路径。核对 [运行记录](https://github.com/Grant-Huang/MOM-MCP/actions/workflows/hourly-coordination.yml) 的事件类型、SHA、摘要和实际评论。手动运行不替代定时验收。
- 停止时禁用该工作流并取消在途运行。恢复前先核实原单和总控已有标记。工作流失败时保留既有评论供下一轮复核。
- 局限包括无法唤醒离线 Agent、自由文本可能漏判、提交时间取创建与提交者时间的较晚者、状态表时间不足以证明实际停滞。无法可信映射、人工已处理但未结构化记录、隐含依赖与授权边界需规划设计复核。无明确证据不自动扩大权限或越过签收。

## Issue 交接检查

总控 #491。自 2026-12-19 18:18:44 UTC 起以完成方式关闭的 Issue 均需交接，包括合并 PR 联动关闭的 Issue。历史结案、PR 本身和取消（not_planned）不计入完成。总控还要求计划内 #467–490 全部完成。新增计划任务时同步维护 scripts/issue-handoff.mjs 的 tasks。

由仓库所有者、组织成员或协作者在原 Issue 发表独立评论。复制以下内容并填完，去掉代码围栏，使用实际编号、负责人及日期。以最后一条对应编号的交接为准。提交栏写提交短 SHA、PR 编号或证据链接，验收栏逐项列命令、预期、实际和“通过”证据。未测项不能报已验收。

~~~md
## 交接｜#编号｜已验收｜负责 Agent｜日期
- 交付成果与使用入口：
- 基线 → 提交 SHA / PR / 合并状态：
- 改动文件、接口版本、配置与兼容影响：
- 验收逐条：
- 环境与数据：
- 风险、未完成项、阻塞责任方与回退步骤：
- 下一位 Agent：
~~~

工作流合入默认分支后运行。关闭后自动写入或修复总控索引评论，缺交接或回填写入失败会重开并报告。撤回交接、修改回填和重开任务会触发复核。每 6 小时及手动运行可补查被跳过的事件。若 Actions 或 API 不可用，先按待验收处理，恢复后从默认分支手动运行 Issue handoff。检查只验证结构与关联，业务证据须人工复核。撤回工作流可停止自动处理，不删除历史评论。

本地验证用 node --test scripts/issue-handoff.test.mjs。模拟 API 覆盖两个仓库，测试不写真实 Issue。

### 自动终检抽样（隔离仿真）

在场景 manufacturing.automatic_inspection.quality_facts 中加入
`"sampling_v1":{"seed":42,"disturbed_start":false,"calibrated":true,"missing_trial":false}`。
长周期运行可加 `"recurring_causes":[{"characteristic":"width","first":4,"every":11,"shift_um":30}]`，让不良反复出现。到达工单的交期用 `analysis_plan.arrival_due_lead_minutes` 登记。到货默认只在首次事件入账 10 件；加 `manufacturing.raw_receipt_quantity` 后，每次到货事件都按该数量入账，适合连续多天的库存分析。
启用后以每批一件的五项实测代替 reject_every 周期判退，沿用返工与报废规则。受信 inspect_run 可核对 measurement 和首次终检的 gauge_study。省略本字段沿用原行为。见 [设计](docs/DESIGN.md) 与 P25-66。

### 采购分批模拟

在带 warehouse_plan 的隔离场景中，给 warehouse_calendar.receipts 的按件到货计划增加
`"purchase":{"supplier":"SUP-A","lead_minutes":4,"first_each":1,"balance_delay":4,"defective_each":2}`。
例如数量 1000、计划分钟 6 时，第 2 分钟记录采购承诺，第 6 分钟到 1 件，第 10 分钟另到 997 件及 2 件待检。模板参见 tests/stdio.rs 的 P25-67。未设置 purchase 时维持原日历行为。

受信命令 offline-preheat-history 按累计游标分页。仅完整封存且符合驻留预算的检查点可用 offline-preheat-continue 续跑，不自动发布。参见 docs/acceptance/WEEKLY_DES_ANALYSIS.md。

运行控制三种时钟的隔离对照见 `python3 -B scripts/check_control_replay.py`（先运行 `cargo build --locked`）。通过临时数据库比较第 360 分钟的快照业务表、水位和事件，详见 P25-59。

SPC 属性图分页（#477、#516）

固定同一运行、窗口、筛选与基准，按 attributes.next_attribute_offset 传入 attribute_offset 续读，直到返回 null。p、np、c、u 四组 points 每页同步返回最多 24 条，attributes.point_count 为总点数。中心线及控制限仍按完整基准计算。复测用 python3 -B scripts/acceptance_chain_quality_516.py 核对跨页中心线和总数。

线束单件模型可通过 [World 只读仿真路线](docs/WORLD_PROTOCOL.md#线束单件仿真路线)向 AgentPod 展示返工、复检和放行条件。仅用于演示。
