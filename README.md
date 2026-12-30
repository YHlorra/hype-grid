# HYPE Grid

[简体中文](README.zh-CN.md) · [Watch the demo](https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4)

Run a HYPE/USDC spot grid on Hyperliquid and replay its decisions locally. Click a candle to see why the grid changed. Expand a sell order to see which lots it draws from and what each one cost.

**Start offline.** The demo uses synthetic prices and simulated orders. You don't need a wallet or API key. Live trading is experimental and has not passed production acceptance. Keep real funds out of this build.

**0.3.2** checks the full placement budget before signing, including post-signature account verification. Upgrade the executable and signer together. See [operations](docs/operations.md).

**0.3.1 repairs lost acknowledgements.** Exchange orders, fills and balances determine execution. Local records track ownership and cost. The engine looks up the exchange record first. An expired placement without an exchange ID requires two independent checks before a reservation can be released. Preserve your ledger on upgrade. Never resubmit an unresolved request. See [recovery rules](docs/operations.md#未决新单恢复).

**Version 0.2.0** rebuilds order and fill indexes from existing checkpoints. Account notifications can wake reconciliation early. New orders still require fresh exchange data after signing. The optional signer preloads libraries in a one-shot process. See [operation and upgrade notes](docs/operations.md) and [offline checks](docs/run-log.md).

![HYPE Grid at decision 48 with the crash guard active and four sell orders open](docs/screens/terminal.png)

## Choose how to run v0.3.0

| Mode | Windows command | What opens |
|---|---|---|
| Standalone | `.\hype-grid.exe demo --port 0` | Open the printed URL for the bundled React dashboard |
| Hosted | `.\hype-grid.exe hosted demo --data workbench-data` | Your workbench renders its own UI. Only the loopback API starts |

Both use the same Rust strategy, account checks, signer and ledger. Use the same data directory to resume a session after the previous owner exits. Keep secrets and runtime files local.

**Try a complete workbench launch.** In the extracted Windows folder run `python examples/workbench/hosted.py .\hype-grid.exe`. This [Python example](examples/workbench/hosted.py) uses a temporary offline ledger, reads an event, a snapshot and history, then closes the child. To build only the backend from source on Linux or macOS, use Rust and a C compiler. You can omit `web/` and Node entirely.

```sh
cargo build --locked --release
python examples/workbench/hosted.py target/release/hype-grid
```

Have your app spawn the executable directly with `hosted demo`, `hosted replay FILE` or `hosted paper`. Keep stdin open. Read one JSON line on stdout, check `event=ready`, `protocol=1`, child PID, mode and loopback origin. Proxy `GET /v1/snapshot` and `GET /v1/events` through your app. Re-read on reconnect. Close stdin and wait on exit. No dashboard or iframe is served. See the [host contract](docs/api.md#hosted) for authentication and failure handling. Live restart requires prior interactive authorization. Disconnecting does not cancel resting orders.

## Run the demo

**Windows x64.** Look for `hype-grid-windows-x64.zip` and `SHA256SUMS.txt` on the [Releases page](https://github.com/YHlorra/hype-grid/releases). Check the ZIP's SHA-256 against the matching line, extract it into a writable folder and run `hype-grid.exe`. GitHub's **Download ZIP** contains source code.

To build from source, install **Rust 1.89+**, **Git**, a C compiler for SQLite (**MSVC C++ Build Tools on Windows**), **Node.js 22.12+** and **npm**.

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --port 0
```

Open the local URL printed in the console. A new ledger starts at **#48** and advances one 30-minute candle every five seconds. The interface is in Chinese and uses UTC. Press `Ctrl+C` in the console to stop. Run the last command again to resume from `runtime/`.

At **#48**, the crash guard has pulled the bids. Of the 6.4984 HYPE held, 1 is protected and 5.49 is reserved for asks. That leaves 0.0084 HYPE available to sell.

- In **挂单** (orders), click a sell order's status to [inspect its lots](docs/screens/allocation.png).
- In **决策** (decisions), select a row to [pin a snapshot](docs/screens/history.png). Click **回到最新** to follow the grid again.
- **相对静置** compares the grid with holding the starting HYPE and USDC.

## Use your own data

Save a Hyperliquid `candleSnapshot` array as `.research-cache/bars.json` (685 to 5,000 consecutive closed `@107` 30-minute candles).

**Interactive replay** serves the local GUI on an available port.

```sh
cargo run --locked --features ui -- replay .research-cache/bars.json --port 0
```

**Batch replay** prints the final snapshot as JSON and exits.

```sh
cargo run --locked --features ui -- replay .research-cache/bars.json --once
```

Use `paper` for public mainnet prices with simulated orders.

## Connect an app or agent

The built-in UI is optional. Run the local JSON and SSE server without `--features ui`, Node.js or a frontend build.

```sh
cargo run --locked -- demo --port 0
python examples/workbench/client.py 50178
```

Replace `50178` with the printed port. The Python stdlib [adapter](examples/workbench/client.py) accepts a single `read_json(path)` function and exposes `snapshot()`, `history()` and `candles()`. Supply your app's read-only proxy or `LocalJSON(port).read_json`. It expects simulation by default. It never starts an engine or sends trade commands. The [API guide](docs/api.md) covers custom frontends, SSE ordering, explicit mode selection and optional iframe embedding. Public candle requests require `paper` or a live monitor. Offline demo and replay return 404 for that endpoint.

The Rust core has **five direct dependencies** and runs without the application or GUI features.

```sh
cargo run --locked --no-default-features --example core
```

## Key terms

| Term | Meaning |
| --- | --- |
| `Alo` | Post-only limit order. A price that would cross the book is rejected. |
| `FIFO` | First in, first out. Sales draw from the oldest eligible inventory lots. |
| `ATR / ER` | Average true range measures volatility. Efficiency ratio measures how directly price moves. |
| Dip reserve / 深跌专款 | USDC set aside from ordinary grid buying, with release and limited support-buy rules in [operations](docs/operations.md). |
| `cloid` | Client order ID used to look up an order when its receipt is missing. |
| `userAbstraction` | Hyperliquid account mode checked before live operation. Supported modes and spot-only requirements are in [operations](docs/operations.md). |

## Local checks

After the first build, run `python -B tools/check.py` with Python 3.11+, rustfmt and Clippy. `--lint` checks the public sources and dependencies, runs rustfmt and Clippy, builds and tests the frontend, and verifies package licenses on Windows. The full check also runs Rust tests and offline smoke tests.

[Operations and risks](docs/operations.md) · [Replay evidence](docs/run-log.md) · [Development notes](docs/build-in-public.md) · [MIT](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.txt)
