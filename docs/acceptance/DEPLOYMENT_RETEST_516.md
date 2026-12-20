# 部署验收复测证据摘要（#516）

部署 Agent 对 #516 五条业务链的独立复测证据与复跑入口。本文件为未发布的验收参考文档（按验收索引执行口径，以仓库链接核对存在），不在工作台文档白名单内。

## 版本与基线

| 轮次 | MOM-MCP master | AgentPod main | 说明 |
|---|---|---|---|
| 第一轮（质量链） | `b94ea62f1fb938f6d9e4f31b5495bd6ee4234589` | `9811a52fa84719f3e8d527a085a1a2a7eccd2deb` | #513 合并提交 |
| 第二轮（链 2–4） | `2abc2f82cfd9338aa87ec314d62a4c134d5c2757` | 同上 | #512/#517/#518/#519 合入后 |
| 第三轮（#472 补验 + #473 换型实跑） | `5ce431c52c05738cbfe54d08a1b50447951e99e0` | 同上 | #520 合入后；三链驱动全部回归通过 |

每轮均执行 `python3 -B scripts/check_world_adapter.py`（PASS）与 `python3 -B scripts/check_control_replay.py`（PASS，manual/pace/follow 三钟各 13 事件、10 工单、36 表一致）。隔离环境：本机全新工作树 + Mock MES 授权场景（wa-cnc / smt-lot-holds，SITE-A，America/Vancouver，窗口与水位见各 CSV 行 detail）。未发布、未改绑、未写真实系统。

## 单元与 stdio 门禁（退出码 0）

- `cargo test --locked --bin mom-mcp fixed_reference`（1）、`quality_yield`（5）、`quality_measurements`（6）、`quality_spc`（6）、`inventory_operations`（6）、`shift_attainment`（8）
- `cargo test --locked --test stdio`：`p25_63` `p25_65_manufacturing` `p25_66` `p25_67` `p25_68_shift_attainment`（2，含 #520 待检回归）`p25_69` `p25_70` `p25_71_quality_yield` `p25_72_quality_measurements` `p25_73_inventory_operations` `p25_74_lot_genealogy` `p25_76` `p25_77` `p25_78_energy_efficiency`

## 实跑驱动

从仓库根目录（先 `cargo build --locked`）：

```sh
python3 -B scripts/acceptance_chain_quality_516.py            # 链1：30 项
python3 -B scripts/acceptance_chain_inventory_516.py          # 链2：28 项
python3 -B scripts/acceptance_chain_manufacturing_energy_516.py  # 链3+4：29 项
```

驱动使用临时目录状态，断言全部以独立重算对照受信事实（不调用实现内公式）；产物写入 `.acceptance/<chain>/report.json` 与脱敏 JSON 证据。最近一轮在 master `5ce431c52c05`：链 1 30/30、链 2 28/28、链 3+4 29/29。

## 机器可读矩阵

- [链 1 质量](deployment-retest-516-chain1-quality.csv)（#487/#475/#476/#477）
- [链 2 库存](deployment-retest-516-chain2-inventory.csv)（#488/#478/#479）
- [链 3+4 制造与工艺能耗](deployment-retest-516-chain34-manufacturing-energy.csv)（#486/#472/#473/#474/#489/#480/#481）

列：chain、issue、check、layer、sha、status、detail。87 项检查全部 PASS。

## 关键独立核对结论

- 固定样本 100 件 / 500 机会 / 3 件 4 缺陷 → DPU 0.04、DPMO 8000、不合格率 3%（原始值独立重算）；60 条平衡交叉量具研究重复性方差 1.95 µm²（配对差平方和 117 / 分母 30）。
- RTY 0.72（单元层两工序路线）；实跑无可比线性路线时 rty null 且 gaps 声明，不盲乘。
- 控制图：全窗混合规格 `mixed_specifications` 拒算；冻结基线跨窗换版 `specification_changed`，中心线/UCL/LCL 与纯基线窗一致；certified 恒 false。
- 库存：部分到货缺料 2→1→0、补齐复产；1000 件全检 2 件不良 → 2000 PPM（自算）；扣减各一次（可用 = 入账 − 锁批 − 待检）；延迟/取消例外正确；盘点两遍法 book=counted=movements=40、差异 0。
- 制造：计划 100 登记、达成率=合格/计划、OTIF 缺签收为 null；#520 后待检口径 evidence=`finished_without_pass_or_scrap`。
- 精益：节拍 420/210=2.0 computed、零需求 null；冻结换型 VMC-03 PART-A→B 2 分钟入账，内外部分类 null 且 gaps 声明。
- 能耗：60 kW 窗口 4 kWh（复位后不为负）、子表未分摊单列；工艺时序逐分钟积分 ΣkW/60 与表计电量独立一致（4.0=4.0）。

## 观察项（非缺陷断言）

1. `mes.quality.read_lot_genealogy` 无目标批次的空查询分页游标在 60 页窗口内不终止；带目标批次行为正确（契约按目标批次定义分页）。建议契约化全局游标终止语义。
2. `quality_measurements` 量具研究再现性方差 0.524 为查询值；重复性 1.95 已独立重算，再现性留独立复核。

## 关联

证据评论：#487、#475、#476、#477、#488、#478、#479、#486、#472、#473、#474、#489、#480、#481 各原单独立成果评论；汇总见 #516 与 #491 回填。授权窗口与就绪表见 #516（2026-12-20 UTC）。
