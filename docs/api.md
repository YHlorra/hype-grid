# 接入 HYPE Grid

## hosted

宿主直接启动一个子进程，以本机 JSON 和 SSE 驱动自己的界面。多页面共用同一实例。寄宿模式下 `/`、`/embed` 和静态资源返回 404。可先在仓库根目录跑一次[离线父进程示例](../examples/workbench/hosted.py)，无需 Node 或钱包。

```sh
cargo build --locked
python examples/workbench/hosted.py target/debug/hype-grid
```

Windows 在可执行文件名后加 `.exe`。示例在临时目录读取事件、快照和历史，打印 `simulation #` 后关闭子进程。

| 子进程参数 | 预期 `mode` | 数据来源 |
|---|---|---|
| `hosted demo --data DIR` | `simulation` | 合成行情 |
| `hosted replay FILE --data DIR` | `simulation` | 本地闭合 K 线 |
| `hosted paper --data DIR` | `paper` | 公开行情，模拟订单 |
| `hosted live restart CONFIG` | `live` | 已有续跑许可，会真实交易 |

父进程保持子进程的 stdin 管道写端打开，分开消费 stdout 与 stderr。限时读取 stdout 首行，示例为一行 JSON。

```json
{"event":"ready","protocol":1,"version":"0.4.0-dev","pid":1234,"mode":"simulation","origin":"http://127.0.0.1:50178","api":"/v1/","ui":false,"auth":false,"seq":48,"capabilities":{"policy":true,"maxBatchOrders":8}}
```

1. 校验 `event`、`protocol`、子 PID、选定模式、`api`、`ui`、正序号及严格的 `http://127.0.0.1:端口`。实盘要求 `auth=true`。可选 `capabilities` 仅描述程序能力，缺失时按未知处理，不能据此开启交易。
2. 宿主后端只代理下表 GET，禁用重定向。实盘核对[监控发现文件](operations.md#监控与历史)并在后端处理认证。每次快照复核模式。超时、退出、认证失败或来源不符时清除旧画面并显示离线，保留用户选择，禁止自动切换到 `paper`。
3. 退出时关闭管道并等待进程释放账本。分离不会撤单，实盘仍可成交。`ready` 只表示监听就绪，账户核平另查 `monitor.verified` 和 `lastSync`。

## 只读 HTTP

| GET 路径 | 返回与限制 |
|---|---|
| `/v1/snapshot` | 最新快照，`?seq=48` 精确回看第 48 次提交 |
| `/v1/snapshot?close=T&seq=N` | 实盘专用。返回 `seq ≤ N` 且 `signal.closeMs` 等于 T 的首张快照。省略序号查到最新提交 |
| `/v1/history?before=11&limit=3` | 序号小于 11 的最近三条摘要，按升序返回。省略 `before` 从最新一页开始，下一页用首条序号。`limit` 默认 100，范围 1 至 200 |
| `/v1/candles?interval=1h` | 仅 `paper` 和实盘。`1m`、`30m`、`1h` 或 `1d`，至多 160 根闭合线。1 分钟线缓存 15 秒，其他缓存 60 秒。离线回放返回 404，上游异常返回 503 |
| `/v1/events` | SSE 推送 `data: {"seq":48}`，仅通知变化 |

`Host` 必须匹配本机地址，若有 `Origin` 须同源。实盘检查 Basic 和 `Sec-Fetch-Site`。参数错误 400，认证失败 401，来源错误 403，记录缺失 404，写请求 405，存储异常或尚无实盘画面 503。

## 自定义前端与 SSE

首次读取快照，SSE 连接、重连及事件到达时重读。跳号用历史分页补查。`paper` 可在相同序号更新断线状态。`seq` 是小于 9223372036854775807 的正整数，实盘同一收盘可有多次提交。

- 时间用 UTC 毫秒。K 线末毫秒为 `T`，收盘边界为 `T+1`。实盘边界成交计入下一根。`observedAt` 是观察时间，`lastSync` 是核账时间。单张实盘快照最多带 160 根线、160 笔成交和 160 条状态。
- 金额、数量和成交价用十进制字符串。`funds` 金额为 `null` 表示未知。Carry 已筹专款等于 `reserved + dipFrozen`，冻结部分已计入挂单占用。`gap` 是目标缺口。`heldHype` 与 `parkedCash` 不可用于普通报价。历史记录可能缺少起始权益和盈亏字段。
- 只为 `orders[].onBook` 确认的剩余挂单画线。待撤或未核实仍可能占资。实盘跨快照用 `key`，`id` 仅本帧有效。卖单 `allocation` 可带成本批次、手续费预留和最低价。V3 的 `minPriceBasis=priceLimit` 指配置下限。H 按批次计算。来源不明时仅作参考。
- `monitor.strategy` 与 `monitor.policy.bids` 为可扩展字符串，未知值直接显示原文。档数上限读 `monitor.policy.levels`。`breakout` 和 `rangeUnit` 描述突破留币与单格基准，实际在簿量以订单为准。

## 应用和 Agent 只读客户端

在另一个终端执行 `python examples/workbench/client.py 50178`，端口换成实际值。[标准库客户端](../examples/workbench/client.py)仅读取一次推送和对应快照、历史。也可用 `Client(app.read_json)` 接入现有只读代理。默认仅接受 `simulation`，其他模式须显式传入 `modes=('paper',)` 或 `modes=('live',)`。`LocalJSON` 只用于无需认证的本机模拟。

## 独立 Rust 核心

`cargo run --locked --no-default-features --example core` 打印 `checkpoint verified`。在[示例](../examples/core.rs)中，`Model::push` 接收连续闭合半小时线和观测时间，前 684 根用于预热。恢复需要检查点、截至该点的 685 根可信线和当前时间。超过 72 小时须重新核实历史。

## 嵌入图表

按[首页](../README.zh-CN.md)启动带界面的独立模拟，另开终端运行 `python examples/workbench/embed.py 50178`，换成实际端口。60 秒内打开输出的[单次示例页面](../examples/workbench/embed.py)。模拟允许同源与 `http://127.0.0.1:*` 祖先页面嵌入 `/embed`，让框内页面自行取数。实盘只允许同源。反向代理须对页面、`assets/` 和 `v1/` 使用同一前缀并保留本机访问限制。
