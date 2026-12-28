# HYPE/USDC 现货协议核验

2026-12-28，北京时间。**Rust 手写 REST 和 WebSocket 适配，公开盘口用 `bbo`，账户核对走 REST。** 公开观测覆盖两网现货元数据、主网交易所状态、K 线和[主网盘口短测](feed.md)。未查真实账户、签名、下单或发布。账户可用量、逐笔成交完整性与失联恢复仍待真实环境验证。全自动执行边界见[任务声明](automation.md)。

## 市场、报价与费用

17:42:19 至 17:42:23，分别向[主网](https://api.hyperliquid.xyz/info)和[测试网](https://api.hyperliquid-testnet.xyz/info)发送 `spotMeta`。按 `tokens[].index` 建表，按 `universe[].tokens` 的基础币、报价币顺序匹配，各有一项。两项的 `isCanonical` 都是 `false`，要求它为真会漏掉目标市场。

| 网络 | HYPE、USDC 代币索引 | 行情名 | 交易对索引 | 挂撤单 `asset` | HYPE `szDecimals` |
|---|---|---|---:|---:|---:|
| 主网 | `150, 0` | `@107` | 107 | 10107 | 2 |
| 测试网 | `1105, 0` | `@1035` | 1035 | 11035 | 2 |

[资产规则](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/asset-ids)及[官方 Python SDK](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/8d8e554faf30b53be91deb69679aba4ee8cdf626/hyperliquid/info.py#L42-L55)均按 `10000 + 交易对索引` 计算。启动和切网时重查，核对授权中的网络和代币身份。匹配不唯一、精度变化或身份冲突时停发。

- **只挂单。** [下单接口](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint)只选 `t.limit.tif = Alo`。报价会立即成交时不能吃单，文档称取消，[错误表](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/error-responses)给出 `BadAloPx`，历史状态为 `badAloPxRejected`。收到明确拒单才释放对应占用，等新盘口重算，不回退到 `Gtc` 或 `Ioc`。
- **精度。** [现货价格](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/tick-and-lot-size)非整数最多 5 位有效数字且小数位不超过 `8 - szDecimals`，整数例外。当前数量步长 0.01 HYPE，价格最多 6 位小数。按策略 0.001 与交易所合法价的交集取整，例如 81.2346 买取 81.234、卖取 81.235，123.456 买取 123.45、卖取 123.46。数量向下，复验价界、价差、重复档和名义额。`MinTradeSpotNtl` 下限为 10 USDC，10.50 是策略缓冲。报文用十进制字符串去尾零。
- **报价预留。** [现货费表](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees)零档基础挂单费 0.040%、吃单费 0.070%。14 天加权量含双倍现货量，按 UTC 日末评档，子账户共享主账户等级。做市返佣表列出 −0.001%、−0.002%、−0.003%，逐笔支付。获准查账后用 `userFees.userSpotAddRate` 和 `userSpotCrossRate`，按官方示例区分正费、推荐折扣和负费，不重复套质押折扣，不预支返佣。[报价资产规则](https://hyperliquid.gitbook.io/hyperliquid-docs/hypercore/aligned-quote-assets)区分 AQAv1 和 AQAv2，后者没有费率优惠。本次未核定账户实际费率。
- **实际入账。** [成交字段](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions)以 `feeToken` 指定币种，从该币余额变动中减去带符号的 `fee`，负费即增加余额。`builderFee` 已包含在内，禁止再扣。[Builder 规则](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/builder-codes)排除现货买侧，项目不附加 builder。买费扣 HYPE、卖费扣 USDC 仅作模拟假设。若买入 0.13 HYPE 并以币扣 0.04%，净得 0.129948，可挂 0.12，按 81.88 卖仅 9.8256 USDC，需留账合并。`crossed=true` 出现在归属 `Alo` 成交或费用币种无法解释时，保留事实并停新增核查。

## 账户与授权

[查询接口](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint)的 `userAbstraction` 区分 `disabled`、`default`、`dexAbstraction`、`unifiedAccount`、`portfolioMargin`。[账户适配器](../src/venue/account.rs)只接受 `disabled`，其余值均无法通过核账。程序不切换账户模式。核账时并行读取 `userFees`、`frontendOpenOrders` 和 `spotClearinghouseState`，另查 `userRateLimit`。

| 文档事实 | 建议边界 |
|---|---|
| [标准模式](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/account-abstraction-modes)将现货与合约余额分开。[现货状态](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/spot)返回 `token, total, hold, entryNtl` | 首选独占、确认处于标准模式的账户。按代币索引核对，以 `total - hold` 作候选可用量，与策略剩余额取小，只再扣尚未反映的在途占用。该算式须用挂单、部分成交、撤单前后快照验证。`entryNtl` 不能证明批次归属 |
| 统一账户共用同币种现货和合约保证金。统一账户和组合保证金都以 `spotClearinghouseState` 为余额与冻结来源，每日各账户限 50000 次用户动作 | 不叠加各合约 DEX 的余额。未验证跨市场保证金占用和可动用上限前只读。`default`、旧模式和未知值也不凭名称放行 |
| [组合保证金](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/portfolio-margin)可在现货下单余额不足时自动抵押借款 | 首版阻止该模式交易。独立核对底仓、专款、手工单和未知订单，不能把可借额度当现金 |

[API 钱包](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets)代表主账户或子账户签名。查询用实际交易地址，子账户动作绑定 `vaultAddress`。项目的[可选签名桥](signer.md)仅支持独立代理代表主账户，不支持子账户、金库或多签。代理授权本身不能证明交易对和预算受到限制。执行端另行核验网络、账户、签名人、市场、动作、预算和期限。信号端和网页不持密钥，只读接口不透传交易请求。日志不得保存账户原文、签名和可重放载荷。

`approveAgent` 支持名称后附 `valid_until {timestamp}`，自定义到期最长 180 天。实际有效期取代理权限与本机授权较早者。代理被替换、到期或授权账户资金耗尽后，历史 nonce 可能被清理，代理地址不复用。失权前仅在授权范围内清理归属单，失权后停签、只读查证并告警。断网和失权都不能证明旧单已撤。

## 订单、撤单与断线补账

下列接口规则包括交易所提供的多种动作。[项目发送端](../src/venue/exchange.rs)每次仅接受一笔 `Alo` 挂单或按 `oid` 撤一单，不发送批量动作、`cancelByCloid` 或 `scheduleCancel`。

1. **先登记。** 每笔意图生成非零 `cloid`（`0x` 加 32 位十六进制），与资金占用、网络、账户和市场同事务落盘。回执关联 `oid`。协议未承诺重复提交同一 `cloid` 只成交一次。分清整批预检失败和逐笔 `statuses`，数量不符或响应不明时保留占用。
2. **再查证。** [orderStatus](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint#query-order-status-by-oid-or-cloid)用 `user` 和 `oid`，后者可填 `u64` 或 `cloid`。外层 `status=order` 才读 `order.status`、`statusTimestamp` 和 `order.order`。`open` 也可能已部分成交。`filled`、各类已撤或拒绝需对齐实际成交再结算。`unknownOid`、撤单 `MissingOrder`、挂单消失、超时及未知枚举都不足以判定未成交，禁止盲重发或释放资金。`historicalOrders` 只有最近 2000 单。
3. **只撤归属单。** `cancel` 用资产号和 `oid`，`cancelByCloid` 用资产号和 `cloid`。须与本地登记及交易所证据一致。`f=true` 才有内存池撤单优先级，不能用于触发单，假值须省略。[同批排序](https://hyperliquid.gitbook.io/hyperliquid-docs/hypercore/order-book)不保证撤成。撤单在途仍记成交，终态核实后只释放余量。[自成交保护](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/self-trade-prevention)可取消同地址原挂单且不产生成交，须排查手工单冲突。`scheduleCancel` 撤全部挂单，至少提前 5 秒，省略时间取消计划，每日最多触发 10 次，UTC 零点重置。共享账户禁用，独占也须专项授权。
4. **REST 核账。** [执行器](../src/live/audit.rs)按 `cloid` 查活跃订单。已有成交锚点或订单有累计成交时，补查 `userFillsByTime`，显式传 `aggregateByTime=false`，再核对余额、挂单和额度。首次成交前根据各单累计成交量核验零成交。挂单缺 `cloid` 时须与查单结果逐项对应。引擎没有订阅账户 `orderUpdates` 或 `userFills`。
5. **识别缺段。** `userFills` 最多最近 2000 笔。`userFillsByTime` 起止毫秒均含，每次最多 2000 笔，仅可见最近 10000 笔。官方总则另写时间查询最多 500 项或不同区块，未明确与专条的优先关系。[成交适配器](../src/venue/fills.rs)按账户以 `(time,coin,tid,oid)` 去重，达到 500 项就拆窗复核。目标市场同键的价量、方向或费用冲突即中止。单毫秒仍满、去重达 10000 笔、缺锚点或补查无记录均视作证据不足。订单、成交或余额无法核平时停止新增。

## 时钟、连接与配额

- **时间实测。** 17:42:23.991 主网 `exchangeStatus` 返回 `time=1798450943991`、`specialStatuses=null`，本机请求前后为 `1798450942700` 和 `1798450944100` 毫秒。一次往返 1400 毫秒，无法证明精确偏差或交易可用性。建议多次取低延迟样本估算时差与不确定度，单调时钟计超时，UTC 毫秒记事件。时钟回拨、误差可能跨过收盘或授权边界时停新增。`candle` 的 `T` 是结束毫秒，等可信时间超过 `T` 并复核闭合线，迟到只补历史。
- **请求编号。** 协议按签名人保留最高 100 个 nonce，新值须未用且大于集合最小值，并落在区块时间 `T` 的开区间 `(T−2天,T+1天)`。同代理跨子账户共用。按签名人单写，发送前持久化 `max(当前毫秒,上次值+1)`，重启不复用。`expiresAfter` 是可选动作截止毫秒，因过期取消消耗 5 倍地址额度，不能让在簿单自动过期。[网页延迟保护的 15 秒](https://hyperliquid.gitbook.io/hyperliquid-docs/support/faq/trade-outcome-looks-incorrect/what-does-action-already-expired-mean)不能推作 API 默认值。
- **连接。** 主网 `wss://api.hyperliquid.xyz/ws`，测试网 `wss://api.hyperliquid-testnet.xyz/ws`。服务端 60 秒未向连接发消息会断开，用[应用层 ping/pong](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/timeouts-and-heartbeats)保活。[公开 WS](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket) 订阅 `bbo` 与 `candle`。`bbo` 仅最佳价量变化时更新，心跳不能替代行情。WS K 线只作校验，闭合线由 REST 核实，使用 `T + 1` 作为收盘边界。失联后退避重订，重新同步行情并核账，条件满足才恢复。
- **[限流](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/rate-limits-and-user-limits)。** 每 IP 每分钟 REST 权重 1200，交易批次 `1+floor(n/40)`，`orderStatus`、`spotClearinghouseState`、`exchangeStatus`、`l2Book` 各 2，普通查询多为 20。成交每 20 项、K 线每 60 项另计。WS 最多 10 连接、每分钟新建 30、1000 订阅、10 个用户，每分钟共发 2000 条、同时在途 100 条 post。地址动作初始 10000 次，每累计成交 1 USDC 增 1 次，批量按 n 次，限流后每 10 秒 1 次，撤单累计上限 `min(L+100000,2L)`，L 为普通上限。用 `userRateLimit` 核对余量，先留撤单和查证配额，拥堵时不重复撤已确认单。

## 上游历史核对与签名边界

[运行依赖](../Cargo.toml)使用 `reqwest`、`tokio-tungstenite` 和 `rust_decimal`。Rust 自行校验协议字段、保留未知状态并限制行情队列。实盘由[签名桥](../signer/bridge.py)调用官方 `hyperliquid-python-sdk==0.24.1` 的 `sign_l1_action`，桥本身不提交订单。下表保留社区 SDK 的源码核对结果，`hypersdk` 不在引擎依赖中。

[官方列表](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api)将 Infinite Field 的 `hypersdk` 列为社区实现。核对 [crates.io 发布包](https://crates.io/crates/hypersdk/0.5.0) 0.5.0（2026-12-22），包内 `.cargo_vcs_info.json` 指向 `c2770b8305b74e0109db184a8f34e0cb3d6df172`。与[前次调研](run-log.md)的 `820b56a…` 快照分开。以下链接均固定到发布提交。

| 已核源码 | 引入时必须处理 |
|---|---|
| [市场映射](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/markets.rs#L99-L132)、[方向取整](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/mod.rs#L863-L881)、[订单结构](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/types/mod.rs#L2641-L2685) | `SpotMarket.index` 已加 10000。`round_by_side` 传保守方向，另外校验策略格点。`Decimal` 规范化去尾零，`TimeInForce::Alo` 可用，全零 `cloid` 会省略 |
| [挂单](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/http.rs#L1100-L1113)、[两种撤单](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/http.rs#L1195-L1228)、[回执](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/http.rs#L3359-L3389) | 调用方给 nonce、目标账户、到期时间。返回状态向量仍须逐项核验。传输错误和服务端错误都可进入 `ActionError`，不能一概判拒单。按[签名说明](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/signing)另核网络、字段顺序、数字文本和公开向量 |
| [余额与费率](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/http.rs#L619-L657)、[模式](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/types/api.rs#L1201-L1208)、[查单与成交](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/http.rs#L492-L535) | `user_balances` 只取 `balances`。`default` 映为统一账户，`dexAbstraction` 无匹配，另保留原文。`unknownOid` 转 `None`，仍属未知。成交便捷方法省略聚合参数，[WS 订阅](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/types/mod.rs#L510-L522)也只传用户。需验证默认行为或显式封装原始请求 |
| [重连重订](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/ws.rs#L686-L710)、[帧解析](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/ws.rs#L195-L205)、[事件队列](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/src/hypercore/ws.rs#L471-L481) | 解析失败会记录原帧并跳过，内部两个通道无界。账户流须能发现丢帧、脱敏、限内存和触发补账。仅给下游加有界队列无法限制上游积压 |

[`hypersdk` 清单](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/Cargo.toml#L229-L260)默认 `http`、`ws`，涉及 reqwest、Tokio、yawc、Alloy 和 rust_decimal。该版本使用 Rust 2024，最低 1.94.1，核对时 `rustc`、`cargo` 均为 1.98.1。该次只查源码，未构建或测量该 SDK。分发包含该 SDK 的二进制时须按 [MPL-2.0 第 3 节](https://github.com/infinitefield/hypersdk/blob/c2770b8305b74e0109db184a8f34e0cb3d6df172/LICENSE#L69-L81)保留声明、提供受覆盖源码及修改的获取方式，另查传递依赖许可。当前项目依赖见[许可清单](licenses.md)。

## K 线分发与复查

[历史数据说明](https://hyperliquid.gitbook.io/hyperliquid-docs/historical-data)明确可自行通过 API 记录其他历史数据，归档桶不提供 K 线或现货资产数据。[行情接口](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint)仅保留最近 5000 根。[网页使用条款](https://app.hyperliquid.xyz/terms)前言及第 1.1、3.1.1 条针对网页界面及知识产权，直取页面只有应用外壳，条文来自该网址的搜索索引全文。上述资料未找到允许将原始 `candleSnapshot` 打包、镜像或商用转发的明确授权，也无法推出一律禁止。**发布前须另核可覆盖具体用途的许可或书面授权。** 现阶段只准备采集方法、校验值和自造测试数据。历史窗口滚动后，无法保证重取同一批行情。

从 `hype-grid` 复查。官方 Markdown 在 `.research-cache/` 和其 `protocol/` 子目录，首行含原址。补充缓存用 `Invoke-WebRequest` 获取，条款索引为 `protocol/terms-index.txt`，按节换行为 `terms-sections.txt`。下列命令只读缓存。重新观测时对表内两个 `/info` 地址 POST `{"type":"spotMeta"}`，主网另查 `{"type":"exchangeStatus"}`，请保留观测时间。原行情样本与哈希见[复核记录](run-log.md)。

```powershell
$ErrorActionPreference = 'Stop'
$p = '.research-cache/protocol'
Get-FileHash -Algorithm SHA256 -Path "$p/*-spotMeta.json","$p/mainnet-exchangeStatus.json","$p/hypersdk-0.5.0.crate","$p/terms-index.txt"
python -B -c "import json,pathlib
p=pathlib.Path('.research-cache/protocol')
for net in ('mainnet','testnet'):
 m=json.loads((p/(net+'-spotMeta.json')).read_bytes()); t={x['index']:x for x in m['tokens']}
 r,=[x for x in m['universe'] if [t[i]['name'] for i in x['tokens']]==['HYPE','USDC']]
 print(net,r['tokens'],r['name'],r['index']+10000,t[r['tokens'][0]]['szDecimals'],r['isCanonical'])"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
```

[发布压缩包](https://static.crates.io/crates/hypersdk/hypersdk-0.5.0.crate)的 SHA-256 与[注册表](https://crates.io/api/v1/crates/hypersdk)一致，为 `6fd0983178eba819d3f0807731dbdb536bfd5e424b485a4fb6fe55ccb37fe2c6`。本地提取的 29 个文件均与包内字节一致，以上源码链接涉及的 8 个文件与固定提交的 `raw.githubusercontent.com` 内容逐一比对相同，其中 `Cargo.toml` 对应包内 `Cargo.toml.orig`。17:42 的核对仅覆盖公开 REST 与上游源码。18:35 的[主网公开行情探针](feed.md)另收到 829 根连续闭合线和 3 帧 `bbo`，仍未验证账户回执、签名兼容性或真实撮合。
