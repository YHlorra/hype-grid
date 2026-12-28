<a id="readme-top"></a>
<div align="center">

# HYPE Grid

**A self-hosted Rust grid engine for HYPE/USDC spot on Hyperliquid**

[简体中文](README.zh-CN.md) · [Quick start](#quick-start) · [Watch the 22-second demo][demo] · [API & embedding][api] · [Safety review][safety]

[![MIT license][license-badge]][license] [![Version 0.1.0][version-badge]][manifest] [![Last commit][commit-badge]][commits]

</div>

Click a candle to see why the grid changed, which orders were open and how much cash was still available. Expand an ask to trace its price back to the inventory lots it would sell. Compare the result with simply holding the starting HYPE and USDC.

> [!WARNING]
> **The default demo runs offline with synthetic prices.** No wallet, API key, cloud service or external database is required. Live execution is experimental. Account reconciliation, signing, order acceptance and cancellation have not been tested together on an exchange account. Keep real funds out of this build.

![The local terminal at decision 48. The crash guard has pulled the bids, four asks remain and 120 USDC is reserved.](docs/screens/terminal.png)

**Why can the grid sell only 0.0084 HYPE?** In this snapshot it holds 6.4984 HYPE. The strategy protects 1 HYPE and the four asks already reserve 5.49 HYPE. The remainder is smaller than one 0.01 HYPE order increment. [Inspect the lot allocation](docs/screens/allocation.png).

<details>
<summary>On this page</summary>

[Quick start](#quick-start) · [Market data and simulation](#modes) · [Integration](#integration) · [Replay and benchmarks](#evidence) · [Safety and testing](#safety)

</details>

<a id="quick-start"></a>
## Quick start

**From GitHub** · Install stable Rust, a native C toolchain for bundled SQLite, Node.js 22.12+ and npm. The terminal uses Chinese labels and UTC timestamps. The charts use [TradingView Lightweight Charts][charts].

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --release --locked --features ui -- demo
```

**Already have a Windows x64 build?** Extract it into a writable directory and double-click `hype-grid.exe`. GitHub's **Download ZIP** contains source code. To build the executable yourself, the commands above produce `target/release/hype-grid.exe` on Windows.

Open [127.0.0.1:8787](http://127.0.0.1:8787/) and leave the console running. A fresh demo starts at snapshot `#48` and advances one simulated 30-minute candle every five seconds.

1. Click a recent candle or a row in **决策** (decisions). The [historical view](docs/screens/history.png) stays pinned while the latest sequence advances. Click **回到最新** to resume following.
2. Under **挂单** (orders), expand a sell order to see its first-in, first-out (FIFO) lots, unit costs and minimum price. **成交** lists fills and fees.
3. Check **相对静置** to see the difference from holding the starting 3 HYPE and 480 USDC. The 120 USDC reserve is already part of that cash.

Closing the browser leaves the engine running. Press `Ctrl+C` in the console to stop the demo. It resumes from SQLite in `runtime/`. If the port is taken or you want a separate ledger, use `cargo run --locked --features ui -- demo --port 0 --data runtime/second` and open the printed address.

<p align="right"><a href="#readme-top">Back to top</a></p>

<a id="modes"></a>
## Market data and simulation

The H model warms up on 684 closed candles. It adjusts the grid around a moving center, with up to four bids and four asks. Directional protection can withdraw one side. A sharp intrabar drop blocks new buys and takes priority over releasing the dip reserve. [Strategy rules][rules] · [Market data][feed]

Append one of these argument sets to `cargo run --release --locked --features ui --` or to the compiled executable. None requires credentials.

| Arguments | Input | Result |
|---|---|---|
| `demo --once --data runtime/batch` | Synthetic prices | A fresh ledger reaches decision 144, prints JSON and exits |
| `demo --stress --interval-ms 500` | Synthetic prices | Ten times the default pace with higher fees and stricter fills |
| `replay bars.json --once` | 685 to 5,000 consecutive closed `@107` candles, 30m | Checks a local `candleSnapshot` array and replays it in order |
| `paper` | Public mainnet prices | Simulated orders, updated at confirmed 30-minute closes |
| `inspect` | Public mainnet REST | Prints market identity, exchange time and best quotes, then exits |

A simulated fill requires the close to cross the limit price. Touching it intrabar is insufficient. [Fill assumptions and fees][replay]

<p align="right"><a href="#readme-top">Back to top</a></p>

<a id="integration"></a>
## Integration

**Rust library.** Run the [checkpoint example][core] without Node.js, SQLite or the HTTP server. It prints `checkpoint verified` after comparing the next signal before and after recovery.

```sh
cargo run --locked --no-default-features --example core
```

For a sibling Rust project, add this dependency to `Cargo.toml`.

```toml
[dependencies]
hype-grid = { path = "../hype-grid", default-features = false }
```

**Local workbench.** With the demo running, use the [Python client][client] or [embed the terminal][embed] in a page served from `http://127.0.0.1`. The examples use the default port.

```sh
python examples/workbench/client.py 8787
```

| Read-only endpoint | Use |
|---|---|
| `GET /v1/snapshot?seq=48` | Read a recorded decision, balances, orders, lots and fills. Omit `seq` for the latest. |
| `GET /v1/history?before=48&limit=10` | Page through earlier summaries. |
| `GET /v1/events` | Subscribe to sequence updates via SSE. Fetch a fresh snapshot after reconnecting. |
| `GET /embed` | Embed the compact terminal in a local iframe. Requires the `ui` build. |

For HTTP only, run `cargo run --locked -- demo` without the frontend. The optional [live monitor][monitor] requires authentication and same-origin embedding. It can read recorded snapshots across restarts on the same ledger. [Architecture][architecture] · [API reference][api]

<p align="right"><a href="#readme-top">Back to top</a></p>

<a id="evidence"></a>
## Replay and benchmarks

All 144 decisions across 2,196 historical candles matched the [reference model's rolling output][oracle] field by field. Each sample day starts with the same assets. The table shows **simulated closing equity minus the value of holding those assets**, in USDC after fees.

| UTC day | HYPE move | Normal | Stress |
|---|---:|---:|---:|
| 2026-10-09 | -0.06% | +0.49 | +0.39 |
| 2026-10-29 | +10.16% | -1.03 | -6.12 |
| 2026-11-14 | -10.27% | -34.74 | -34.89 |

Only the flat day beat holding. On the falling day the grid accumulated almost 9 HYPE and took a larger loss. Three independent days cannot establish profitability. The [replay report][replay] includes the assumptions and recovery checks. Raw exchange responses and the private reference implementation are excluded.

On one Windows 11 x64 laptop, the executable with UI was 9.37 MB and the default simulation peaked at 12.59 MB of process memory, excluding the browser. The first launch took 831 ms to return a usable snapshot, over the 500 ms target. Across 512 synthetic risk events, local cancellation queue persistence took 4.267 ms at P99. Exchange acknowledgement time was not measured. [Benchmarks][results] · [Load test][burst]

<p align="right"><a href="#readme-top">Back to top</a></p>

<a id="safety"></a>
## Safety and testing

The execution adapter reserves funds before sending an order. If the outcome is unknown, the reservation stays in place while the engine checks the original order and fills. An order can still fill during a network outage or after shutdown. Live execution requires a separate signer and explicit local authorization. Read the [safety review][safety], [operating guide][operations] and [known limitations][limits] first.

For offline development checks, install Python 3.11+, `rustfmt` and Clippy. Build once to cache dependencies. Add `--browser` for the isolated Chromium tests with Python Playwright installed.

```sh
python -B tools/check.py
```

The [fault tests][tests] include 10,000 randomized histories. The [97.59% branch coverage][coverage] figure covers four funds and risk modules, including their unit tests. It excludes the exchange transport and live application. [Development notes][notes]

HYPE Grid is an independent project under the [MIT license][license]. Include the license and [third-party notices][notices] when redistributing it.

<p align="right"><a href="#readme-top">Back to top</a></p>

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
