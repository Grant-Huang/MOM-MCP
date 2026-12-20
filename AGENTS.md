# MOM-MCP Agent 开工必读

所有开发、评审、测试和部署 Agent 先读 [设计宪章](docs/DESIGN_CHARTER.md)，再设计、验证或发布。根规则适用于所有目录与自动化任务。

<!-- charter-core:start -->
- C1 一级工作空间为世界接入、仿真建模、模拟实验室。系统概览引导任务，系统管理收纳高级验收工具。正式员工工作台和员工授权归 AgentPod。
- C2 部署方控制每个业务域的唯一权威来源。世界接入负责语义映射、能力与发布。发现与直调一致授权，离线显式失败，禁止自动转向模拟来源。
- C3 DES 持有虚拟时钟、模型、规则和确定性重放。Mock MES 投影业务状态。实验室使用冻结版本编排方案、运行、对照、复盘和归档。每条运行的提交时间只由 DES 推进；读取、墙钟、定速目标、跟随调度与播放不直接改事实。业务截止、事件发生和真实采集分别记录。站点日期与班次遵循可重放的冻结规则。
- C4 单独标识运行、查看快照与对外发布。查看和预热不得隐式发布。区分正式、隔离、模拟、历史和未核实。定速与跟随等控制须受信通道显式授权。写入前展示位置及影响，由后端独立校验。
- C5 前端按业务任务组织。后端决定身份范围、状态与证据。区分实测、推导、预设、未知和真实零。受信控制、种子、内部标识和凭据留在公开 MCP 边界内侧。
<!-- charter-core:end -->

PR 列出适用条款、受影响的工作空间和回归证据。边界变更先更新宪章并记录决定。

# MOM-MCP delivery

Use the feature map and the acceptance checklist for each delivery milestone. Run the milestone gate and earlier regressions before publishing the stage. Once the tests pass, commit the stage on its own branch, push it, and open a pull request with the scope, test command, results, and any external prerequisites. Use the preceding stage branch as the base while that stage is under review. Use master once the preceding stage has merged. Keep changes to master behind pull requests.

After every milestone, report overall progress, the current stage and its acceptance/PR status, and the remaining stages.

For every delivery, update `README.md` and the relevant design documents in the same change. Record the user-visible result, affected contracts or defaults, and what was verified.

Use mocks for MES simulation and isolated tests. Deploy external reads only through an authorized binding. Public MCP metadata, schemas, calls and errors use manufacturing business terminology only. Keep mock provenance, fixtures, random seeds, model details and evaluation data behind the trusted control boundary. Verify both public discovery and direct calls.

See [DEV_STANDARD.md](DEV_STANDARD.md) for the project development, verification, and review workflow.

For MES integration use world-adapter --binding with one deployment-owned mes entry. Verify discovery and direct calls with python3 -B scripts/check_world_adapter.py. Never substitute a local run for an unavailable source.

Use scripts/start_mom_mcp.py for paired publication. The workbench only reports its listener receipt. Never infer deployment authority from the selected experiment or snapshot.

Verify external preheat evidence with python3 -B scripts/check_preheat_evidence.py. Keep source readback, DES calculations, scenario assumptions and unknown metrics distinct.

Use the role and deployment matrix in docs/DESIGN.md for UI and authorization changes. Keep simulated role selection local to the static prototype.

Use the World Workspace for paired binding diagnostics. Run scripts/preview_world_binding.py before switching the authorized source and scripts/check-world-workspace.mjs before delivery. Probe results attest only to the local development bridge.

Use the shared context bar to distinguish run, viewed snapshot and publication. Keep publication claims tied to backend receipts.

For lab preheat preview the selected target before submitting. Use scripts/check-preheat-confirmation.mjs to verify isolation and confirmation behavior.
Use the loopback simulation laboratory at /lab for grouped W-A experiments. Run scripts/check-simulation-lab.mjs and scripts/check-preheat-receipt.py for changes to the lab lifecycle, frozen settings, or preheat receipts. Keep published site versions and the deployed MCP publication independent of experiment inputs and archive state.

Use the current workspace routes in docs/ANALYSIS_WORKBENCH_DESIGN.md for navigation changes. Run node scripts/check-workspaces.mjs for desktop and narrow-screen task journeys. Keep advanced acceptance in system management and verify that navigation does not write or change publication.

Use fixtures/wa-five-domain.json for the versioned five-domain W-A template. Run python3 -B scripts/run_five_domain_template.py verify before delivery. The command registers an isolated run and does not publish it.

Configure five-domain generation rules on the modeling versions page. Run node scripts/check-modeling-rules.mjs before delivery. Registering a scenario version does not change the MCP publication.

Preview five-domain readiness in the simulation laboratory before freezing an experiment. Run node scripts/check-lab-preflight.mjs before delivery. Preflight does not authorize desktops or advance a run. After an accepted run, reconcile the frozen preflight with actual evidence as matched, no events, or missing facts.

Use the world diagnostics page to separate missing scenario configuration, runs that have not generated facts, deployment authorization, offline sources, scope filters, empty windows and measured zero. Run node scripts/check-world-diagnosis.mjs before delivery. Public discovery still reports only source_lacks_capability. Diagnosis does not authorize, publish, advance a run or switch the source.

Desktop reads and the shift capacity snapshot publish an optional `analysis_read@1` descriptor on the v1.2 card. Run python3 -B scripts/check_analysis_read_contract.py before delivery. The descriptor does not authorize a read or turn one operation into a complete analysis.

Read-only verification classifies discovery and query outcomes with the existing error codes. Run python3 -B scripts/check_read_reliability.py before delivery. The server does not retry a read, and a verification read does not advance a run or change the binding.

Online minute advance and offline preheat share one projection order. Run cargo test --locked --test stdio p25_63_shared_minute_commit_keeps_replay_and_rolls_back -- --exact before delivery. A failed projection rolls the minute back with the clock and event cursor.

A completed offline checkpoint can be reopened with offline-preheat-continue. Run cargo test --locked --test stdio p25_84_offline_checkpoint_continues_without_losing_history -- --exact before delivery. Intermediate checkpoints are not online snapshots, and continuation does not publish.

## Issue 验收交接

完成每项任务后在原 Issue 新增成果评论，按总控 #491 的七字段模板逐项填写。标题用「## 交接｜#实际编号｜已验收｜负责人｜YYYY-MM-DD」。验收未通过先写阻塞记录，暂不以完成状态关单。关闭后确认 Issue handoff 已在总控回填永久链接，自动化不可用时手工回填并报告。详见 README 的 Issue 交接检查。
