# 模块与状态归属

从[贡献指南](../CONTRIBUTING.md)运行单模块检查。下表第一列可直接传给 `--module`。依赖方向由 [tools/modules.py](../tools/modules.py) 和 Cargo 元数据共同校验。

| 模块 | 负责 | 边界 |
|---|---|---|
| [strategy](../crates/strategy/src/lib.rs) | 闭合 K 线、H 信号、V3 区间与重建 | 不接触账户、网络或存储 |
| [engine](../crates/engine/src/lib.rs) | 账本、资产占用、授权、报价、模拟和核账规则 | 只消费类型化证据，报价意图不能改余额 |
| [store](../crates/store/src/lib.rs) | SQLite 事务、序号、锁、检查点 | 只读端通过 `SnapshotReader` 访问已提交快照 |
| [exchange](../crates/exchange/src/lib.rs) | 行情、账户查询、传输、请求预算 | WebSocket 事件只唤醒核账 |
| [signer](../crates/signer/src/lib.rs) / [bridge](../signer/bridge.py) | Rust 控制子进程，Python 独立核验签名授权 | 通过标准流交换有限请求，每批逐项验证 |
| [live](../crates/live/src/lib.rs) | 唯一实盘写入者，编排取证、提交、恢复与退避 | 撤单回执和成交核清后再用余额 |
| [view](../crates/view/src/lib.rs) | 脱敏快照、历史投影和归档引用 | 不持有数据库和服务 |
| [api](../crates/api/src/lib.rs) | HTTP、SSE、监控认证和 K 线缓存 | 展示行情不参与交易决策 |
| [app](../src/main.rs) | CLI、模式选择与[兼容导出](../src/lib.rs) | 子包不反向依赖根包 |
| [web](../web/src/main.tsx) | [请求与取消](../web/src/feed.ts)、[回看状态](../web/src/useTerminal.ts)、[设计变量](../web/src/tokens.ts) | 组件读取模型，不能直接交易 |

## 修改策略时

指标和几何规则放入 [strategy](../crates/strategy/src/range.rs)，资金和报价放入 [engine](../crates/engine/src/carry.rs)。执行器处理策略请求与持久化。新增策略名可沿用协议中的字符串，客户端必须能显示未知名称。独立运行和寄宿模式共用同一个执行器。

保留旧调用方的[导入与枚举](../tests/legacy_api.rs)、[单笔结算](../tests/stable_api.rs)和[历史快照](../tests/snapshot_compat.rs)。批量恢复交给 `BatchSession`，不能只处理第一条。旧 Flexible 读取器可用 [兼容导入](../tests/flexible_client.rs)。[设计取舍与回归用例](build-in-public.md)列出应保留的故障边界。
