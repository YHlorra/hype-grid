<a id="readme-top"></a>
<div align="center">

# HYPE Grid

**用 Rust 构建、可自托管的 Hyperliquid HYPE/USDC 现货动态网格引擎**

[English](README.md) · [快速上手](#quick-start) · [看 22 秒操作录屏][demo] · [接入工作台][api] · [资金安全审计][safety]

[![MIT 许可证][license-badge]][license] [![版本 0.1.0][version-badge]][manifest] [![最近提交][commit-badge]][commits]

</div>

点一根 K 线，回看当时为什么调网、哪些订单还挂着、还有多少钱可用。展开卖单，可以查到每批币的成本和最低卖价。右侧的「相对静置」直接告诉你，跑网格比拿着原来的币和现金不动，多赚或少赚了多少。

> [!WARNING]
> **默认使用合成行情做离线模拟。** 无需钱包、API Key、云服务或外部数据库。实盘适配仍处于实验阶段，账户核对、签名、下单和撤单尚未在交易所账户上联测。请勿接入真实资金。

![第 48 次决策时，急跌保护已撤掉模拟买单，保留四档卖单和 120 USDC 专款。](docs/screens/terminal.png)

**持有 6.4984 HYPE，为什么只能再卖 0.0084 HYPE？** 上图中，底仓保护了 1 HYPE，四笔卖单又占用了 5.49 HYPE。余下的 0.0084 HYPE 连最小数量步长 0.01 HYPE 都不够。[展开查看卖单批次](docs/screens/allocation.png)。

<details>
<summary>目录</summary>

[快速上手](#quick-start) · [行情与模拟](#modes) · [接入工作台](#integration) · [回放与性能](#evidence) · [安全与测试](#safety)

</details>

<a id="quick-start"></a>
## 快速上手

**从 GitHub 源码启动**。准备稳定版 Rust、编译内置 SQLite 所需的 C 工具链、Node.js 22.12 或更高版本和 npm。终端使用中文界面、UTC 时间和 [TradingView Lightweight Charts][charts] 图表。

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --release --locked --features ui -- demo
```

**已有 Windows x64 程序包**，解压到可写目录，双击 `hype-grid.exe` 即可。GitHub 的 **Download ZIP** 提供源码。在 Windows 上执行上面的命令，生成的程序位于 `target/release/hype-grid.exe`。

打开 [127.0.0.1:8787](http://127.0.0.1:8787/)，保持控制台运行。新账本从快照 `#48` 开始，每 5 秒推进一根模拟的 30 分钟 K 线。

1. 点图表右侧近期的 K 线或「决策」中的一行。[历史画面](docs/screens/history.png)会固定在选中时刻，最新序号继续增加。点「回到最新」恢复跟随。
2. 在「挂单」里点卖单的状态，查看按先进先出（FIFO）分配的批次、单位成本和最低卖价。在「成交」里查看每笔成交及手续费。
3. 在「相对静置」里查看网格与初始组合的差额。起点为 3 HYPE 和 480 USDC，其中现金已含 120 USDC 深跌专款。

关闭网页后引擎继续运行。按 `Ctrl+C` 退出模拟，下次启动从 `runtime/` 中的 SQLite 账本续跑。端口被占用或想另开一局时，运行 `cargo run --locked --features ui -- demo --port 0 --data runtime/second`，打开控制台打印的新地址。

<p align="right"><a href="#readme-top">返回顶部</a></p>

<a id="modes"></a>
## 行情与模拟

H 模型用 684 根闭合 K 线预热，围绕动态中心调整网格，最多挂四档买单和四档卖单。方向保护可以撤掉一侧订单。盘中急跌会禁止新增买单，即使同时出现深跌专款释放信号，也优先执行熔断。[策略规则][rules] · [公开行情实测][feed]

在 `cargo run --release --locked --features ui --` 或编译好的程序名后加下列任一组参数，均无需凭据。

| 参数 | 行情来源 | 运行结果 |
|---|---|---|
| `demo --once --data runtime/batch` | 合成行情 | 新账本推进到第 144 次决策，输出 JSON 后退出 |
| `demo --stress --interval-ms 500` | 合成行情 | 以默认十倍速度运行，提高手续费，收紧成交条件 |
| `replay bars.json --once` | 685 至 5,000 根连续闭合的 `@107` 半小时线 | 检查本地 `candleSnapshot` 数组并依次回放 |
| `paper` | 主网公开行情 | 使用模拟订单，每根 30 分钟 K 线确认收盘后推进 |
| `inspect` | 主网公开 REST | 输出市场编号、交易所时间和买卖一档后退出 |

模拟成交要求收盘价越过挂单价。盘中碰到挂价，还不足以认定成交。[撮合假设与手续费][replay]

<p align="right"><a href="#readme-top">返回顶部</a></p>

<a id="integration"></a>
## 接入工作台

**直接调用 Rust 核心**。运行[检查点示例][core]无需 Node.js、SQLite 或 HTTP 服务。程序比较恢复前后两条路径的下一次信号，一致时打印 `checkpoint verified`。

```sh
cargo run --locked --no-default-features --example core
```

在相邻 Rust 项目的 `Cargo.toml` 里加入以下依赖。

```toml
[dependencies]
hype-grid = { path = "../hype-grid", default-features = false }
```

**本机工作台**。保持模拟器运行，用 [Python 客户端][client]读取快照，或在 `http://127.0.0.1` 提供的本机页面里[嵌入终端][embed]。以下命令使用默认端口。

```sh
python examples/workbench/client.py 8787
```

| 只读接口 | 用途 |
|---|---|
| `GET /v1/snapshot?seq=48` | 查看指定时刻的决策、余额、挂单、批次和成交。省略 `seq` 取最新快照。 |
| `GET /v1/history?before=48&limit=10` | 分页读取更早的状态摘要。 |
| `GET /v1/events` | 通过 SSE 订阅最新序号，重连后重新取快照。 |
| `GET /embed` | 在本机 iframe 中使用紧凑布局，需要启用 `ui` 构建。 |

只需 HTTP 接口时，运行 `cargo run --locked -- demo`，无需构建前端。可选的[实盘监控][monitor]需要认证，只允许同源嵌入。同一账本重启后，仍可回看已记录的快照。[架构][architecture] · [接口文档][api]

<p align="right"><a href="#readme-top">返回顶部</a></p>

<a id="evidence"></a>
## 回放与性能

三段真实行情共 2,196 根 K 线，144 次决策与[原模型在线滚动输出][oracle]逐字段一致。每个样本日都用相同的资产独立开账。下表为**网格扣费后的模拟期末权益减去静置组合期末价值**，单位为 USDC。

| 样本日（UTC） | HYPE 涨跌幅 | 正常撮合 | 压力撮合 |
|---|---:|---:|---:|
| 2026-10-09 | -0.06% | +0.49 | +0.39 |
| 2026-10-29 | +10.16% | -1.03 | -6.12 |
| 2026-11-14 | -10.27% | -34.74 | -34.89 |

两档都只有横盘日跑赢静置。下跌日网格一路买到接近 9 HYPE，跌得越深，额外持币带来的亏损越大。三个独立样本不足以判断长期收益。[回放报告][replay]列出了成交假设和恢复检查。仓库不含交易所原始响应或私有参考实现。

在一台 Windows 11 x64 笔记本上，含界面的程序为 9.37 MB，默认模拟进程峰值内存为 12.59 MB，不含浏览器。首次启动到读到快照用了 831 ms，超过 500 ms 目标。512 次合成风险事件中，本机撤单排队并写入数据库的 P99 为 4.267 ms，未测交易所确认时间。[性能对照][results] · [压力测试][burst]

<p align="right"><a href="#readme-top">返回顶部</a></p>

<a id="safety"></a>
## 安全与测试

执行器在发单前预留资金。回执不明时，程序会保留占用，查证原订单和成交。断网或停机后，交易所的挂单仍可能成交。实盘需要独立签名器和明确的本机授权。启用前请先读[资金安全审计][safety]、[操作指南][operations]和[已知限制][limits]。

开发检查需要 Python 3.11 或更高版本、`rustfmt` 和 Clippy。先完成一次构建以缓存依赖。已安装 Python Playwright 和 Chromium 时，加 `--browser` 可运行隔离浏览器测试。

```sh
python -B tools/check.py
```

[故障测试][tests]包含 10,000 组随机事件序列。[97.59% 的分支覆盖率][coverage]只统计四个资金与风控模块，含模块内单元测试。交易所传输层和实盘应用不在统计范围内。[开发记录][notes]

HYPE Grid 是独立项目，采用 [MIT 许可证][license]。分发时请随附许可证与[第三方声明][notices]。

<p align="right"><a href="#readme-top">返回顶部</a></p>

[license-badge]: https://img.shields.io/badge/license-MIT-267463
[version-badge]: https://img.shields.io/badge/version-0.1.0-425e87
[commit-badge]: https://img.shields.io/github/last-commit/YHlorra/hype-grid
[commits]: https://github.com/YHlorra/hype-grid/commits/main/
[manifest]: https://github.com/YHlorra/hype-grid/blob/main/Cargo.toml
[license]: https://github.com/YHlorra/hype-grid/blob/main/LICENSE
[notices]: https://github.com/YHlorra/hype-grid/blob/main/THIRD_PARTY_NOTICES.txt
[demo]: https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4
[charts]: https://www.tradingview.com/lightweight-charts/
[api]: https://github.com/YHlorra/hype-grid/blob/main/docs/api.md
[core]: https://github.com/YHlorra/hype-grid/blob/main/examples/core.rs
[client]: https://github.com/YHlorra/hype-grid/blob/main/examples/workbench/client.py
[embed]: https://github.com/YHlorra/hype-grid/blob/main/examples/workbench/embed.py
[architecture]: https://github.com/YHlorra/hype-grid/blob/main/docs/architecture.md
[rules]: https://github.com/YHlorra/hype-grid/blob/main/docs/rules.md
[feed]: https://github.com/YHlorra/hype-grid/blob/main/docs/feed.md
[replay]: https://github.com/YHlorra/hype-grid/blob/main/docs/replay.md
[oracle]: https://github.com/YHlorra/hype-grid/blob/main/docs/oracle.md
[results]: https://github.com/YHlorra/hype-grid/blob/main/docs/results.md
[burst]: https://github.com/YHlorra/hype-grid/blob/main/docs/burst.md
[safety]: https://github.com/YHlorra/hype-grid/blob/main/docs/safety.md
[monitor]: https://github.com/YHlorra/hype-grid/blob/main/docs/monitor.md
[operations]: https://github.com/YHlorra/hype-grid/blob/main/docs/operations.md
[limits]: https://github.com/YHlorra/hype-grid/blob/main/BLOCKED.md
[tests]: https://github.com/YHlorra/hype-grid/blob/main/docs/funds-tests.md
[coverage]: https://github.com/YHlorra/hype-grid/blob/main/docs/coverage.md
[notes]: https://github.com/YHlorra/hype-grid/tree/main/docs/build-in-public
