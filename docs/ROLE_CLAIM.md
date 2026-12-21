# 原部署会话的本机只读领取

[治理单 #539](https://github.com/Grant-Huang/MOM-MCP/issues/539) 首批仅接收 MOM-MCP #457 的 S3-450、S3-451 两项证据核对。原操作员已[人工接管](https://github.com/Grant-Huang/MOM-MCP/issues/457#issuecomment-7902158427)事件 S3-457-538。当前没有应补发的通知。操作员收到消息也不获得现场、切源或写入授权。

## 本机首次接入

原操作员在可信的 macOS 或 Linux 本地账户上使用已核准的仓库版本、Python 3.11+、已授权 GitHub CLI 和本地 Codex CLI。仅本地已有会话，禁止共享电脑、云端转发、把 UUID、凭据、数据库或内部路径贴到 GitHub。CLI 的线程参数可能对本机进程查看者可见。未绑定时默认仅预演。

1. 在仓库根目录运行 `python3 -B scripts/role_claim.py`，核对范围和候选数。确认本机无等价任务。检查 `codex queue --help` 是否有 `--thread` 和 `--message`。
2. 在**本人原部署 Agent 会话**中执行 `python3 -B scripts/role_claim.py prepare`，仅缓存现有 CODEX_THREAD_ID 十分钟。本人在该机器同一账户的**外部私有终端**中运行 `python3 -B scripts/role_claim.py bind --hours 8`，确认范围和有效期。没有 CODEX_THREAD_ID 时可省略 prepare，在 bind 的隐藏提示中由本人输入已有会话 UUID。必须定位到唯一的本地历史文件。未找到、过期、多人共用或存在歧义时停止，将原因报告规划设计。
3. 选一种途径。已有原会话定时工作时，在其首步运行 `python3 -B scripts/role_claim.py claim`，要求当前 CODEX_THREAD_ID 与本人绑定一致，直接返回固定任务。否则可在外部终端运行 `python3 -B scripts/role_claim.py listen`，立即检查并每小时重复，保持终端开启。已有本机调度器可改为每小时调用 `python3 -B scripts/role_claim.py once`。不要并行启动多套定时工作。受信订阅仅可触发同一个 once，不向进程传递载荷。
4. 用 `python3 -B scripts/role_claim.py status` 查看脱敏记录，时间是 Unix 秒。Ctrl+C 停止 listen 或停掉原周期，再运行 `python3 -B scripts/role_claim.py revoke` 撤销绑定并保留去重。恢复前重新确认绑定。有效期为 1–24 小时；不会自动续期，终端退出、休眠、会话离线和失效后不能保证唤醒。

## 证据和状态

通过固定 github.com 的 GitHub CLI 认证出站读取，无入站监听，不信任推送载荷。核实 #516 原接单与移交、#457 原记录的受信身份及内容指纹，重读 #491 表、原单、两项子单、部署单、开放 PR 与相关评论。原始时钟取自原证据。已接管、已归档、待授权、关闭、角色或版本不符、读取时间超限及关联 HEAD 改变时不发送。无现场权限时只读核对，绝不因通知执行评论指令。

后续仅支持同一原操作员、同一 S3 版本和两项已授权范围的新只读事件。负责人在 #457 新增未编辑的独立评论，首行格式为 `## 只读通知授权｜S3-457-新数字｜S3-450`，使用未使用的正整数（最多 12 位），另一范围独立确认。规划设计在 #491 对应唯一行填写待部署复验、部署、S3，将最新证据设为该评论的完整 Markdown 永久链接，最后时间填其 GitHub created_at 原值。24 小时内且本地授权有效才可领取。取消时撤销绑定或将总控状态改为待授权。原事件不得为验收而重新发起。

新任务按仓库、原单、角色、范围、版本、事件、级别在本机私有 SQLite 库原子占位。其目录 ~/.mom-mcp-claims 仅本人可读。所有方式共用同一账本，多项可合并成一次队列调用。CLI 支持 --resume 时尝试恢复，缺少该参数时只排队。queued-no-wake、queued-resume-requested、claimed-in-thread 均不证明原角色已行动。发生异常或警告时保留占位，先查实际会话和原单，不盲目重发。读取失败不推进检查点。既无回执又无法确认投递时按规范 B 上报规划设计，不删除数据库强行重试。计时和超时提示为本机证据，跨机器不提供共享锁或自动切换。

原角色在 #457 用事件和分项明确回执，例如首行 `## 部署 Agent｜S3-457-事件号`，正文分行 `S3-450 确认接管`、`S3-450 首项动作 已核对… 完整证据链接`。完成后另行记录 `S3-450 复验完成 完整证据链接`。首项和完成需要本仓证据链接，规划设计仍须核实操作者与实际证据。命令不发帖，不判验收，不运行现场操作。AC4 必须有真实新事件、本人接收、可核对动作及下一轮无重复，模拟、人工旧回执和 CLI 返回成功均不计入。

离线验证运行 `python3 -B scripts/test_role_claim.py` 和 `python3 -B scripts/test_coordination.py`。日志区分空候选、预演、实际排队与等待回执。性能基线待测。
