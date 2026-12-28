# HYPE Grid 本机接入

只算信号就用 Rust 库。已有工作台可以嵌入整页，也可以用本机程序读取快照。下面的命令都从仓库根目录运行，只用合成行情和模拟账本，无需钱包或凭据。

## Rust 直接调用

需要 Rust 1.89 或更高版本。依赖已缓存时，可以在命令里加 `--offline`。

```sh
cargo run --locked --no-default-features --example core
```

[core.rs](../examples/core.rs) 只引用 `hype_grid`。前 684 根半小时线用于预热，第 685 根输出 `@107 close=81.506 step=2.00% stage=Open`。随后程序恢复检查点，比较两条路径的下一根信号，成功时打印 `checkpoint verified`。

在相邻的 Rust 项目里，把这一行放进 `Cargo.toml` 的 `[dependencies]`，再把示例复制到 `src/main.rs`。`path` 相对宿主的 `Cargo.toml`。关闭默认功能可省去 HTTP、异步运行时和 SQLite 依赖，核心仍使用序列化和十进制运算等库。

```toml
hype-grid = { path = "../hype-grid", default-features = false }
```

替换合成数据时，按时间顺序传入连续、已收盘的 `@107`、`30m` K 线。`Model::push(bar, observed_ms)` 的第二个参数是可信观测时间，示例的模拟时钟刚好走到收盘。重复提交相同的末根会返回已有结果，按市场和 `close_ms` 去重。恢复时同时提供检查点、截至该点的 685 根可信原始线和当前时间，超过 72 小时需从可信历史重新计算。

## 启动模拟器

终端 A 执行以下命令。只读数据可以跳过两行 `npm`，并去掉 `--features ui`。已有带界面的可执行文件时，直接运行 `hype-grid demo --data runtime/workbench --port 0`。

```sh
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --data runtime/workbench --port 0
```

`--port 0` 让系统分配空闲端口。假设启动行包含 `http://127.0.0.1:50178/`，下文的 `50178` 都换成你看到的端口。新目录从快照 `#48` 开始，默认每 5 秒推进一根。复用目录会续跑，另起实例请换目录。保留终端 A，结束时按 `Ctrl+C`。`--once` 只输出快照，不监听端口。

## 在工作台里看图

终端 B 用 Python 3 标准库运行[嵌入示例](../examples/workbench/embed.py)。

```sh
python examples/workbench/embed.py 50178
```

在 60 秒内打开它打印的**第二个地址**。该端口只响应一次，返回宿主页后脚本退出。图表会继续从终端 A 更新。要刷新宿主页，请重新运行脚本并打开新地址。

已有本机 HTTP 工作台可以直接放入这个元素，端口指向终端 A。

```html
<iframe title="HYPE Grid 模拟" src="http://127.0.0.1:50178/embed"
        width="100%" height="800" referrerpolicy="no-referrer"></iframe>
```

- `/embed` 和 `/` 使用同一套前端，前者为紧凑布局。`/embed` 返回 404 时，确认启用了 `ui` 并已将新构建的前端编入当前进程。
- 模拟器的 `frame-ancestors` 允许 `'self'` 和 `http://127.0.0.1:*`。所有祖先页面都用该回环地址，避免 `file://`、`localhost` 和外站。宿主若限制 `frame-src`，只放行模拟器的确切来源。实盘只允许同源嵌入，不能用上述跨端口示例。
- 浏览器把不同端口视为不同来源。让框内页面自己读 API，父页不读取框内 DOM，也不跨端口调用 `fetch` 或 `EventSource`。无需增加浏览器权限、开放 CORS 或转发端口。

## 自己读取数据

[client.py](../examples/workbench/client.py) 直连回环地址，取一条 SSE 通知，按序号读取对应快照和前三条历史摘要，然后退出。

```sh
python examples/workbench/client.py 50178
```

例如新目录的首个窗口可能打印 `simulation #48 close=74.281 orders=4 previous=[45, 46, 47]`。序号随模拟推进而变化。

| GET 路径 | 返回内容 |
| --- | --- |
| `/v1/snapshot` | 最新完整快照 |
| `/v1/snapshot?seq=10` | 截至第 10 次决策的快照。`seq` 是正整数，须小于 `9223372036854775807` |
| `/v1/history?before=11&limit=3` | 小于 11 的最近三条摘要，按序号升序返回 `8, 9, 10`。省略 `before` 从最新一页开始。`limit` 默认 100，范围 1 至 200。用本页首条 `seq` 作下一页 `before`，空数组表示结束 |
| `/v1/events` | `text/event-stream`。连接时先发当前序号，随后通知最新变化。空闲时约每 12 秒发送保活注释 |

**快照字段**

- 模拟账本的 `seq` 是决策序号，实盘的 `seq` 是 SQLite 提交序号，同一账本跨重启接续。`demo` 和 `replay` 的 `mode` 为 `simulation`。`paper` 使用公开行情和模拟账本，行情断线和恢复可能在同一序号发送通知，收到就重新读取。`market` 是展示标签，`signal.market` 是行情标识。`status`、`reason`、`next` 描述当前状态、原因和后续条件，`crash` 为空或保护说明。
- `signal` 给出收盘价 `close`、中心 `center`、步距比例 `step` 和计划档位 `bids`、`asks`。金额、数量、成交价用十进制字符串，指标如 `step` 用 JSON 数字。
- `orders` 列出活动订单。`qty` 是未成交数量，`purpose` 说明来源，取值为动态网格、成交配对或余量补挂。实盘的 `id` 只在当前快照有效，用 `key` 跨快照匹配同一笔订单。待发、待撤和待核实状态不能当作已确认在簿。
- 卖单可带 `allocation`。`lots` 逐批给出剩余分配量 `qty` 和单位成本 `unitCost`。`allocation.qty` 是分配合计，含 `feeReserve` 手续费预留。`minPrice` 是按批次成本、卖费与目标利润向上取整后的最低合法报价。缺少明细时不能用全仓均价替代。
- `funds.freeCash` 和 `funds.freeHype` 是当前可用量。`lockedHype` 是策略卖单占用。模拟第 48 次决策的净持币为 6.4984，扣除 1 枚底仓和 5.49 枚卖单占用，可卖 0.0084 HYPE。实盘还受账户可用余额限制，未核账时这些可用量和占用可为 `null`。
- `candles` 最多 160 根，开头可含预热线。模拟模式下，`timeline` 是窗口内决策摘要，`fills` 是窗口内模拟成交。时间用 UTC 毫秒。K 线的 `t` 是起点，`T` 是最后一毫秒，末根的 `T + 1` 等于 `signal.closeMs`。

**持续更新**时，按空行分隔 SSE 消息，忽略以 `:` 开头的注释。示例消息如下。

```text
id: 48
data: {"seq":48}

```

显示最新状态时，连接、重连或发现序号变化后取 `/v1/snapshot`。慢客户端可能跳号，服务端不按 `Last-Event-ID` 补发。要逐条核对，用 `/v1/history` 翻到上次处理的位置，再按序号取快照。断线时标记数据未更新，保活只能证明连接仍在。

**错误处理**见[服务端路由](../src/server.rs)和[快照投影](../src/view.rs)。`Host` 必须精确匹配 `127.0.0.1:端口`，如带 `Origin`，必须等于 `http://127.0.0.1:端口`，否则返回 403。快照和历史参数错误返回 400，指定序号不存在返回 404，POST 返回 405，历史存储读取失败可返回 503。模拟器只读且无需认证，仅在可信机器上使用。

## 实盘监控

实盘默认关闭 HTTP。开启[只读监控](monitor.md)后，页面、REST 和 SSE 都要求 Basic 认证，用户名为 `grid`，密码取自本次启动提示的本机文件。凭据缺失或错误返回 401。若请求带 `Sec-Fetch-Site`，仅接受 `same-origin` 或 `none`，否则返回 403。

- `mode=live` 时，`monitor.observedAt` 是快照观测时间。`candles`、`fills`、`timeline` 各最多 160 条，分别截至收盘、观测时间和快照序号。更早的状态可用 `/v1/history` 分页，再按 `seq` 取快照。本次启动还未发布提交时，历史返回 `[]`，快照查询返回 503。已有提交但模型尚无信号时，历史仍为空，最新快照返回 503，按序号查询只有摘要的记录返回 404。
- 仅实盘支持 `/v1/snapshot?close=T&seq=N`。`T` 是 `signal.closeMs` 的 UTC 毫秒值。返回 `seq ≤ N` 且收盘时间恰为 `T` 的首张快照，省略 `seq` 时查到最新提交。无匹配或 `N` 超过最新已发布序号时返回 404。只传 `seq` 时精确匹配序号。

## English quick start

Run `cargo run --locked --no-default-features --example core` for an offline Rust signal and checkpoint check. To embed the UI, run the two npm commands and the `cargo run` command above. Keep the simulator running and replace `50178` with its printed port.

- Run `python examples/workbench/embed.py 50178` and open the second URL within 60 seconds. The host exits after one request. The iframe keeps updating from the simulator.
- Run `python examples/workbench/client.py 50178` for one SSE notification, its snapshot and up to three earlier summaries. For continuous updates, refresh `/v1/snapshot` on reconnect or sequence changes. Use `/v1/history` to fill gaps.

Use HTTP on `127.0.0.1` for both origins. Keep API calls inside the frame or in a local client. Press `Ctrl+C` in the simulator terminal to stop. All examples use simulated data.
