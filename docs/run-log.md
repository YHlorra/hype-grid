# HYPE Grid 复核记录

公开行情与原始实验记录于 2026-12-28，2026-12-29 用本地样本复跑。采集时间为北京时间，样本日按 UTC 划分。以下历史实验仅使用公开行情、市场信息和公开资料。

## 0.2.0 离线发布检查

2026-12-30 在 Windows x64 上使用 Rust 1.98.1、Python 3.12 和 Chromium 156 验证。运行 `python -B tools/check.py --reference --browser`，构建带 UI 的 release 后，再运行 `python -B tools/browser_test.py --release` 和 `python -B tools/package.py`。已有本机 Chromium 时可以将 `HYPE_GRID_TEST_CHROMIUM` 指向对应可执行文件。

- 158 项 Rust 测试、16 项离线签名桥测试和 11 项前端测试通过。三天样本与参考决策匹配 144/144，普通和压力场景模拟重启输出分别逐字节一致。
- 检查了旧格式检查点的活动订单、成交与冻结金额，重复交易所订单号和不匹配的成交键必须拒绝恢复。历史快照不能触发下单，事件突发只排队一次，断线时仍保留定时核账。未知回执在空挂单、余额未变、重启和查证退避耗尽时仍保留冻结，不能自动重发。
- 签名桥预热不读取授权和凭据。预热后撤销许可仍会阻止签名。账户变化不能绕开签名后复核、发送前检查或请求预算。
- 解压 Windows x64 程序包后，离线演示返回序号 144 和 15 条模拟成交。以上检查不使用真实资金，不代表实盘延迟或交易表现。

## 公开行情

17:14 首查、17:42 复查两网 `spotMeta`。按 HYPE、USDC 的代币索引顺序匹配交易对，两网均为 `isCanonical=false`、`szDecimals=2`。按[现货资产编号规则](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/asset-ids)，挂撤单用交易对索引加 10000。

| 网络 | HYPE / USDC 索引 | 行情名 | 挂撤单 `asset` |
|---|---|---|---:|
| 主网 | 150 / 0 | `@107` | 10107 |
| 测试网 | 1105 / 0 | `@1035` | 11035 |

17:16 向主网 `POST https://api.hyperliquid.xyz/info` 请求 `candleSnapshot`，`req` 中 `coin=@107`、`interval=30m`。设样本日 UTC 零点毫秒为 `D`，取 `startTime=D-684*1800000`、`endTime=D+86400000-1`。每段含 684 根预热线和当日 48 根闭合线。`t` 为开盘毫秒，`T` 为末毫秒，收盘边界取 `T+1`。

[样本清单](../examples/reference.json)记录每个样本日、UTC 起点、原始行情和基准输出的 SHA-256。工具按原始字节校验本地 `.research-cache/<日期>.json` 和 `oracle-<日期>.json`。

[查询接口](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint)只保留最近 5000 根，[历史归档](https://hyperliquid.gitbook.io/hyperliquid-docs/historical-data)不提供现货 K 线，窗口移出后无法保证重取。未确认原始响应的再分发许可。公开仓库不含这些响应、原稿、私有策略源码、原引擎输出或钱包材料。

## 协议与原稿的冲突

- 原稿同时要求 `GTC` 和只挂单。[下单接口](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint)只能选一个 `tif`，故取 `Alo`。模型的 0.001 格点还须满足[现货精度](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/tick-and-lot-size)。[交易所最低额](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/error-responses)为 10 USDC，10.50 是策略缓冲。
- [费率表](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees)只能用于估算。实际成本按[逐笔成交](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions)的 `feeToken` 和带符号的 `fee` 核算，净到账成本已含的买费不再扣一次。
- [成交查询](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint)的 `userFillsByTime` 专条写明每次最多 2000 笔、仅最近 10000 笔可查，时间查询总则另列 500 项或不同区块。两者优先级不明，[补查程序](../crates/exchange/src/venue/fills.rs)按 500 项拆窗。同毫秒仍截断或历史已滚出时，无法凭挂单消失推断余额已释放。
- [API 钱包](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets)按签名人管理 `nonce`，查账用实际交易地址。`expiresAfter` 限制请求受理时间，授权过期后在簿单仍可能成交。[官方 SDK 签名函数](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/4e436273ab1bec32ca9cd78918f203daaf4fc0a5/hyperliquid/utils/signing.py)只核过源码与 0.24.1 发布包，未实签。
- 18:33 同一连接约 14 秒内收到 2 帧 `l2Book`、25 帧 `bbo`，因此选用[最优报价订阅](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions)。18:51 [主网探针](../examples/feed_probe.rs)取得 829 根连续闭合线和 3 帧 `bbo`，未触发静默补查，也未验证断线恢复。

## 原 H 引擎与滚动基准

原引擎为 `hype-grid-h@1.0.0`，Python 3.13.7、Nautilus Trader 2.0.0rc12。私有源仓 HEAD 为 `0ec68d75e55e03e86f0db5398db74afef9c78945`，`live` 和 `core` 有未提交修改。复核以实际加载文件和两次生成均一致的基准数组为准。

| 原引擎模块 | SHA-256 |
|---|---|
| `hype_grid_h_live.py` | `3d584f3937f484709ee0bdf343c77adc2d7a9190438483956b9dff8d6dbb5d0e` |
| `hype_grid_h_core.py` | `71697194c5e9a339f133f27fdd8a3446d75f8c15a31b57a1c800728dc26de03b` |
| `hype_grid_h_public.py` | `6c7e06eed51f78fa1f2236debafe2d71ee5fc7f3fa2c0cbb7779e3e3764b32bd` |

[原在线入口复算](../tools/oracle.py)首次把 684 根预热线和当前线交给 `_evaluate`，之后每次取截至当前的 686 根，传入上一根经 JSON 往返的 `state`，重新预热指标。校验和取末 685 根。小时指标只合并整点收齐的两根半小时线。

连续递推与在线滚动的八档报价相同，但 11 月 14 日第 14 至 48 根的步距和状态校验和不同，因此用在线滚动结果作基准。原引擎同根恢复会丢失首次重建事件，[Rust 检查点](../crates/strategy/src/signal.rs)保留首次完整决策。

11 月 14 日第 8 根进入下跌保护，第 12 根转观察，第 14 根收复边界并重建，出现三段中唯一一次专款释放信号。原 Go 执行逻辑可能在急跌后重新开放专款。[熔断](../crates/strategy/src/crash.rs)与释放同时发生时，[账本](../crates/engine/src/ledger.rs)优先执行熔断，消耗释放事件并保留专款，恢复后不补放。

## 三段回放与静置对照

**2026-12-29 复跑（基于 `0e75b01`，含支撑买单关单修复）**。[逐字段对照](../examples/parity.rs)共 144/144 次决策与原滚动结果一致，含指标、八档报价和原版状态校验和。三天两档回放均通过第 24、48 根的检查点恢复，包括 11 月 14 日。第 24 根恢复后逐根比到第 48 根，样本终点只核对同根恢复。

[模拟回放](../examples/evaluate.rs)按日期和情景独立开账，起点均为 480 USDC 和 3 HYPE，含 120 USDC 专款和 1 HYPE 底仓。静置组合原样持有。两者按当日收盘价估值，表中差额为网格扣费后权益减静置权益，单位为 USDC。

| UTC 样本日 | HYPE 开收盘涨跌 | 静置期末权益 | 正常差额 | 压力差额 |
|---|---:|---:|---:|---:|
| 2026-10-09 | -0.0558% | 732.435 | +0.488620780 | +0.391061560 |
| 2026-10-29 | +10.1585% | 746.403 | -3.447847384 | -8.041162024 |
| 2026-11-14 | -10.2652% | 672.963 | -35.103029660 | -35.261259320 |

2026-12-28 基线（`560175d`，正常 / 压力，USDC）中，10 月 9 日与上表相同，10 月 29 日为 -1.033663444 / -6.119460616，11 月 14 日为 -34.736385832 / -34.890241664。引入分层卖价下限、按手续费调整买量后，后两日的差额发生变化。

[模拟器](../crates/engine/src/simulation.rs)只撮合每根 K 线开盘时已在簿的订单。正常档要求收盘价严格越过挂价，成交上限为当根成交量的 0.1%，费率 0.04%。压力档要求越过挂价的幅度大于 0.2%，上限降到 0.01%，费率升至 0.08%。两档均按挂价成交，买费扣 HYPE，卖费扣 USDC。

两档都只有横盘日胜过静置。半小时线无法还原盘中路径、排队、深度和撤单延迟。三个独立窗口不能证明连续运行 72 小时，也无法核实原稿试验 175、176 的实际成交、收益或回撤。

## 本地复查与测量范围

从仓库根目录运行。按[构建说明](../README.zh-CN.md)准备依赖和 Cargo 缓存。完整检查还需要上述六份本地 JSON、Python Playwright 和匹配的 Chromium。

```powershell
Get-FileHash -Algorithm SHA256 -Path .research-cache/2026-*.json,.research-cache/oracle-2026-*.json | Format-List Path,Hash
python -B tools/check.py --reference --browser
```

仅有三份原始行情时，可运行 `cargo run --offline --locked --no-default-features --example evaluate` 重算表格。重建基准还需要同级私有源仓和上述 Python 环境。`python -B -I tools/oracle.py` 校验重算结果，只有散列匹配且文件不存在时才写入。合成行情无法替代这组对照。

当日测量限于 Windows 11 x64 单机。启动计时从创建进程到解析首份模拟快照，不含浏览器，首次启动未稳定达到 500 ms 目标。合成急跌只计到本机待撤队列写入 SQLite，未计签名、发送或交易所确认。十倍盘口是短时合成负载，历史重开使用重复画面，均未测长期资源增长。

[当日完整资料与审计记录](https://github.com/YHlorra/hype-grid/tree/b73ee01d72a3eded4ad75ede991639321c471a9f/docs)保留原稿与 Go 参考文件的散列、协议原文出处、上游源码核对、资金故障和测量明细。运行与异常处置见[操作指南](operations.md)，只读接入见[接口说明](api.md)。
