# HYPE/USDC 公开行情实测

2026-12-28 北京时间 18:50:58.251 至 18:51:06.395，[主网探针](../examples/feed_probe.rs)在同一次连接中收到 829 根连续闭合的 30 分钟 K 线和 3 帧双边盘口，退出码为 0。现货市场为 `@107`。最后一根 K 线的收盘边界为 18:30:00.000，`close_ms=1798453800000`，交易所字段 `T` 比它小 1 毫秒。发布 `Sync` 前采样的交易所时间上界为 18:51:05.931（`high_ms=1798455065931`），落在这次收盘后的同一个半小时区间内。

| 盘口时间（北京时间） | 交易所时间戳（毫秒） | 买一（USDC） | 卖一（USDC） |
|---|---:|---:|---:|
| 18:51:05.574 | 1798455065574 | 67.648 | 67.654 |
| 18:51:05.857 | 1798455065857 | 67.648 | 67.654 |
| 18:51:06.079 | 1798455066079 | 67.648 | 67.654 |

## 盘口来源与断流条件

18:31 的主网直读中，首帧 `l2Book` 比应用层 `pong` 早到 1 毫秒。[行情模块](../src/feed.rs)在握手期间只暂存最新一帧，等两项订阅确认和首个 `pong` 到齐后再检查时效。18:32 和 18:33 的两次探针均在第一帧后报 `l2Book timeout`。18:33:45 至 18:33:59 同一条连接的前 30 条消息包括 2 个订阅回执、1 个 `pong`、2 帧 `l2Book` 和 25 帧 `bbo`。因此选用 [bbo 订阅](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions)获取买一和卖一。这个样本只反映该时段的投递情况。

- 启动和断线时先发 `Offline`。每次建连都重新核对现货身份，按[协议](protocol.md)校时，从 [REST](https://api.hyperliquid.xyz/info) 拉取 `684 + 1 + 144` 根闭合线。握手成功且盘口与最新收盘边界一致后，先发 `Sync`，再发 `Book`。
- `bbo` 只在最佳价量变化时更新。首帧来自 WS。此后，盘口距 5 秒失效还剩 2 秒时，[Venue::book](../src/venue.rs) 通过 REST 补查 `l2Book`，同时继续接收 WS。最多保留一个在途请求，两次请求至少间隔 1 秒。新的有效 WS 盘口会取消尚未完成的补查。
- 两路报价按交易所时间合并。跨来源的旧帧和相同时间、相同买卖价的重复帧都不续期。同一时间报价冲突或 WS 本身时间倒退时断流。[心跳](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/timeouts-and-heartbeats)只确认连接有响应。盘口有效期扣除传输耗时，到期仍无合格新报价就断流。
- 队列满会结束当前连接，等队列有空位再发 `Offline`，消费端收到后须重新核账。重试间隔从 3 秒递增到 60 秒，遇到限流先等 60 秒。
- WS 的 `candle` 数据只做校验。新盘口时间和交易所时钟均越过收盘边界后，重新请求最近两根闭合线，核对前一根与本地记录完全一致。`Tick::Sync(bars, high_ms)` 的第二个参数取发布前 `Clock::bounds_ms()` 的上界。上下界必须同时落在最后一根闭合线的 `close_ms` 起算的半小时内，跨界时不发布。

## 复核与范围

在 `hype-grid` 目录运行。前两条命令使用本地依赖，最后一条访问公开主网，最多运行 40 秒。每次重跑取当时的最新窗口，价格和时间戳会变化。

```powershell
cargo test --locked --offline -j 2 --lib feed::
cargo build --locked --offline -j 2 --example feed_probe
.\target\debug\examples\feed_probe.exe
```

本地 10 项测试通过，覆盖订阅确认、早到盘口、双边报价、收盘边界、历史重叠、队列溢出、跨来源时序、并发等待、硬截止和同步时间上界。本轮主网短测只跑一次，三帧相距共 505 毫秒，未触发静默补查。REST 与 WS 交错由合成测试验证。未在线验证测试网、连续运行、跨收盘增量或断线后自动恢复。未查询账户、签名、下单或保存整批原始行情。

实测源码 SHA-256 可用 `Get-FileHash -Algorithm SHA256 -Path src/feed.rs,examples/feed_probe.rs` 核对。

| 文件 | SHA-256 |
|---|---|
| `src/feed.rs` | `DC994863A3AA27B9ADACEA869759D69265D90F1BFA432642C115521B03736BC4` |
| `examples/feed_probe.rs` | `0A51F3629C8F2F4A8FF3B9074393E27B0824691D59B96B9CBF895C308E402F8D` |
