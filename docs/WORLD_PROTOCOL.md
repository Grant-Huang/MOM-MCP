# 世界协议服务

`stdio --world-protocol --world-run <RUN>` 启动一个只服务单个运行的只读进程，向外部 Agent 平台暴露三个工具：

| 工具 | 作用 |
|---|---|
| `world.describe` | 返回协议版本、接入档位（`evented`）、对象类型（`work_order`）和快照一致性（`per_source`） |
| `world.observe` | 按对象类型读取快照；先读事件游标再读业务数据，因此事件最多重复、不会遗漏，调用端按事件标识去重 |
| `world.subscribe` | 按游标续读事件，空页也返回下一游标，游标对调用端不透明 |

## 边界

- 进程启动时绑定运行并校验其存在，运行不存在或缺少 `--world-run` 时拒绝启动。协议里没有运行编号参数。
- 只有三个只读工具，不提供网关工具、场景控制工具和写入工具。预留的写入工具名不可调用。
- 事件游标读取直接走内部分发，不受公开网关 `read_events` 的 `after ≤ 10000` 限制；无效或越界游标统一返回 `CURSOR_EXPIRED`。
- 底层读取失败统一报 `WORLD_UNAVAILABLE`，不透传内部细节，也不以缓存或空结果顶替。
- 与 `--scenario-tools`、`--world-read-only`、`--world-execute`、`--control-tools`、`--world-read-run` 互斥。

## 规范与一致性检查

线上格式、错误码、版本协商和一致性检查项 C01–C09 以 AgentPod 仓库的 `docs/WORLD_PROTOCOL.md` 为准。
一致性检查可在 AgentPod 中用 `npx tsx server/world/conformance-cli.ts -- <本程序> stdio --world-protocol --world-run <RUN>` 运行。

## 已知限制

- 目前只映射 `work_order` 一种对象类型，设备、库存、质量尚未接入。
- 尚未验证与生产站点绑定的运行（`--production-site`）组合使用的路径。
