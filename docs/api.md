# 接入 HYPE Grid

## 独立 Rust 核心

在仓库根目录运行 `cargo run --locked --no-default-features --example core`。[示例](../examples/core.rs)比较恢复前后的下一次信号，成功时打印 `checkpoint verified`。相邻项目可以在 `Cargo.toml` 的 `[dependencies]` 下加入这一行。

```toml
hype-grid = { path = "../hype-grid", default-features = false }
```

`Model::push(bar, observed_ms)` 接受连续、已闭合的半小时线和可信观测时间。前 684 根用于预热，重复提交完全相同的末根会返回原决策。按市场与 `close_ms` 去重。恢复需要检查点、截至该点的 685 根可信线和当前时间，超过 72 小时须从可信历史重新计算。嵌入方自行负责账户独占和交易授权。

## 嵌入图表

按 [README](../README.zh-CN.md) 启动模拟。假设程序打印 `http://127.0.0.1:50178/`，将下文的 `50178` 换成实际端口。在另一个终端用 Python 3 运行 [iframe 示例](../examples/workbench/embed.py)或[只读客户端](../examples/workbench/client.py)。

```sh
python examples/workbench/embed.py 50178
python examples/workbench/client.py 50178
```

在 60 秒内打开第一条命令打印的地址。示例宿主只响应一次，随后退出，图表继续从模拟器更新。第二条命令读取一次推送、对应快照和前三条历史摘要。只需数据时可跳过前端构建，运行 `cargo run --locked -- demo --port 0`。

```html
<iframe title="HYPE Grid" src="http://127.0.0.1:50178/embed"
        width="100%" height="800" referrerpolicy="no-referrer"></iframe>
```

模拟器允许同源及 `http://127.0.0.1:*` 祖先页。让框内页面自己读取数据，父页不要跨端口请求 API。实盘只允许同源嵌入，不能用上述跨端口示例。监控认证与凭据管理见[运行指南](operations.md)。

本机反向代理可将整个模拟器挂在同一前缀下。例如访问 `/proxy/ui/embed` 或 `/proxy/ui/embed/` 时，静态资源和只读接口分别使用 `/proxy/ui/assets/` 和 `/proxy/ui/v1/`。代理转发时移除前缀，并保留下文的本机访问限制。

## 只读 HTTP

| GET 请求 | 返回内容 |
|---|---|
| `/v1/snapshot` | 最新快照。加 `?seq=48` 精确回看第 48 次提交 |
| `/v1/history?before=11&limit=3` | 小于 11 的最近三条摘要，按序号升序返回。省略 `before` 从最新一页开始。`limit` 默认 100，允许 1 至 200。下一页用首条 `seq` 作 `before` |
| `/v1/candles?interval=1m\|30m\|1h\|1d` | `paper` 与实盘读取当前市场最近最多 160 根闭合线，忽略尚未闭合的尾线，格式同快照 `candles`。`interval` 只接受所列四种值，`1m` 缓存 15 秒，其余缓存 60 秒。模拟与回放直接返回 404，上游异常返回 503 |
| `/v1/events` | SSE 消息 `data: {"seq":48}`。首次连接和序号变化时重新取快照，跳号时用历史接口补查。`paper` 断线或恢复可在同一序号更新 |
| `/v1/snapshot?close=T&seq=N` | 实盘专用。读取 `seq ≤ N` 且 `signal.closeMs` 等于 `T` 的首张快照。省略 `seq` 查到最新提交 |

`Host` 必须是实际的 `127.0.0.1:端口`，若带 `Origin` 须同源。实盘还校验 Basic 认证及 `Sec-Fetch-Site`。参数错误返回 400，认证失败 401，来源错误 403，缺失快照 404，写请求 405，存储异常或实盘尚无可回看快照 503。`seq` 是小于 `9223372036854775807` 的正整数。

- `mode` 为 `simulation`、`paper` 或 `live`。模拟序号对应决策，实盘序号对应数据库提交，同一收盘可有多次核账。推送连接正常不代表行情或账户已核实。
- 时间为 UTC 毫秒。`candles` 中的 `t` 是起点，`T` 是末毫秒，闭合时刻为 `T + 1`。`signal.closeMs` 是最新收盘。恰在边界的实盘成交归入下一根，模拟按收盘结算。
- 金额、数量和成交价是十进制字符串，指标如 `signal.step` 是数字。`funds` 中可用量、占用、预留或缺口为 `null` 时表示未知。持币扣除底仓和卖单占用后，实盘还受账户可用余额限制。
- `funds.initialEquity` 为起始权益，`pnlUsdc` 为总权益减起始权益，`pnlPct` 为总盈亏占起始权益的百分比。旧快照可能缺少这些字段。
- `orders[].onBook` 表示已确认挂单中，部分成交的剩余挂单也算。待撤、待核实或已收到全成交回执但未核齐逐笔成交时，均不画当前挂单线，仍保留资金占用。旧快照可能缺少此字段。实盘 `id` 只在当前快照有效，跨快照用 `key`。卖单 `allocation` 列出批次 `lots`、手续费预留 `feeReserve` 和最低卖价 `minPrice`。缺失明细时不能用全账户均价代替。
- `monitor.observedAt` 是实盘观测时间，`lastSync` 是上次核账时间。实盘每张快照最多带 160 根闭合线、160 笔成交和 160 条状态。更早的快照可跨重启读取。首个信号前的摘要、未记录的盘中变化没有对应图表。
