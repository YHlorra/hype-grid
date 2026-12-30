# 接入 HYPE Grid

## hosted

工作台启动时只拉起一个子进程，页面切换和刷新共用这个进程。页面可以用任意技术栈。网格参数、报价、核账和风险判断统一由 Rust 处理。独立模式可选用文末的内嵌图表，寄宿模式下 `/`、`/embed` 和网页资源均返回 404。

| 直接传给可执行文件的参数 | 预期 mode | 数据来源 |
|---|---|---|
| `hosted demo --data DIR` | `simulation` | 本地生成，无需账户 |
| `hosted replay FILE --data DIR` | `simulation` | 本机闭合 K 线文件 |
| `hosted paper --data DIR` | `paper` | 公开行情，模拟订单 |
| `hosted live restart CONFIG` | `live` | 仅限已有有效续跑授权的账户，会执行真实策略 |

1. 参考[可运行的 Python 父进程](../examples/workbench/hosted.py)。直接启动二进制，使用独立的 stdin 和 stdout 管道，stderr 单独消费。模拟默认自动选端口，可用 `--port` 指定。保持 stdin 打开，避免其他子进程继承写端。不要传 `--once`。
2. 对启动设置超时。读取 stdout 首行，示例见下。校验协议、子 PID、`mode`、`auth`、`ui`、`api`、正序号和严格的 `http://127.0.0.1:端口`。遇到 EOF、超时、模式不符、无效地址或子进程退出，标记离线，关闭管道并等待回收。禁止静默切换到其他账户或模拟。
3. 通过工作台后端提供同源只读代理，只转发下列 GET 请求，禁用重定向。先读快照并复核模式，然后订阅 SSE，重连后重新取快照。`ready` 只表示监听就绪，实盘仍须检查账户核实状态、告警、未决订单和行情时间。
4. 实盘的 `auth` 必须为 `true`。按[运行指南](operations.md)从受保护的本机发现文件核对 PID、地址并配置 Basic 认证。凭据仅由宿主后端读取。首次授权和变更授权仅在终端完成。管道不会执行交易指令。
5. 工作台退出时关闭 stdin，等待后端退出并释放锁。实盘允许在途写入收尾，已有订单、占用、未决状态和授权会保留。需要撤单时应使用独立的授权操作流程。

```json
{"event":"ready","protocol":1,"version":"0.3.0","pid":1234,"mode":"simulation","origin":"http://127.0.0.1:50178","api":"/v1/","ui":false,"auth":false,"seq":48}
```

## 应用和 Agent 只读客户端

内置页面可选，JSON 和 SSE 接口不依赖 CRT、Node.js 或前端构建。先运行离线模拟，按输出地址中的端口接入。

```sh
cargo run --locked -- demo --port 0
python examples/workbench/client.py 50178
```

将 `50178` 换成实际端口。[标准库客户端](../examples/workbench/client.py)提供 `Client(read_json)`，应用或 Agent 只需实现一个 `read_json(path)`。它返回 JSON 解码后的值，并在非成功响应时抛出异常。客户端只生成下面四个接口中的 JSON 查询路径，不管理引擎或账户。

```python
from examples.workbench.client import Client, LocalJSON

client = Client(LocalJSON(50178).read_json)
snapshot = client.snapshot()
rows = client.history(limit=20)
previous = client.history(before=rows[0]['seq'], limit=20) if rows else []
```

也可使用 `Client(app.read_json)` 接入已有只读代理。默认只接受 `simulation` 快照。公开行情模拟须显式使用 `Client(app.read_json, modes=('paper',))`，已有实盘监控须显式使用 `modes=('live',)`。实盘认证由应用在本机受保护的传输层处理，不能把密码放进 URL、命令行、Agent 提示词或展示内容。示例 `LocalJSON` 使用直连回环 HTTP，无代理、无重定向，只适用于无需认证的模拟服务。

`client.candles('1h')` 查询闭合 K 线，支持 `1m`、`30m`、`1h` 和 `1d`。该接口在离线模拟和回放返回 404，调用方应展示缺失状态。快照本身已经包含用于决策的闭合半小时线。金额和数量保留十进制字符串，应用计算时使用 `decimal.Decimal`。

## 自定义前端与 SSE

自定义前端直接使用只读 JSON，或经应用自己的同源代理访问。原生图表并非接入前提。SSE 使用 `GET /v1/events`，消息只通知提交序号，不携带交易权限或完整快照。

1. 首次连接先获取最新快照，SSE 建连或重连后再读取一次，补齐两次操作之间的提交。
2. 收到序号后读取最新快照。需要精确回看时请求 `snapshot(seq=N)`，若并发提交已推进，最新快照的序号可能更大。
3. 跳号时通过历史分页补查摘要。`paper` 在同一序号可更新断线状态，因此不能只按序号丢弃同序号通知。
4. 断开后重连并重新读取快照。SSE 存活、行情新鲜、账户核实是不同事实。

命令行示例只读取一次 SSE 及其精确快照，然后退出，不保留后台进程。完整接口和字段约束见下文。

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

本机反向代理可将整个模拟器挂在同一前缀下。例如访问 `/proxy/ui/embed` 或 `/proxy/ui/embed/` 时，静态资源和只读接口分别使用 `/proxy/ui/assets/` 和 `/proxy/ui/v1/`。代理转发时移除前缀，并保留本机访问限制。
