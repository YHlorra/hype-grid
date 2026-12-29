# HYPE Grid

[简体中文](README.zh-CN.md) · [Watch the demo](https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4)

Run a HYPE/USDC spot grid on Hyperliquid and replay its decisions locally. Click a candle to see why the grid changed. Expand a sell order to see which lots it draws from and what each one cost.

**Start offline.** The demo uses synthetic prices and simulated orders. You don't need a wallet or API key. Live trading is experimental and hasn't been tested end to end with an exchange account. Keep real funds out of this build.

## Run the demo

You'll need stable Rust, a C compiler for SQLite, Node.js 22.12+ and npm. With the Windows x64 binary package, unzip it into a writable folder and run `hype-grid.exe`. GitHub's **Download ZIP** contains source code.

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --port 0
```

Open the local URL printed in the console. A new ledger starts at **#48** and advances one 30-minute candle every five seconds. The interface is in Chinese and uses UTC. Press `Ctrl+C` in the console to stop. Run the last command again to resume from `runtime/`.

![HYPE Grid at decision 48 with the crash guard active and four sell orders open](docs/screens/terminal.png)

At **#48**, the crash guard has pulled the bids. Of the 6.4984 HYPE held, 1 is protected and 5.49 is reserved for asks. That leaves 0.0084 HYPE available to sell.

- In **挂单** (orders), click a sell order's status to [inspect its lots](docs/screens/allocation.png).
- In **决策** (decisions), select a row to [pin a snapshot](docs/screens/history.png). Click **回到最新** to follow the grid again.
- **相对静置** compares the grid with holding the starting HYPE and USDC.

## Use your own data

Save a Hyperliquid `candleSnapshot` array as `.research-cache/bars.json` (685 to 5,000 consecutive closed `@107` 30-minute candles). Replace `demo --port 0` with `replay .research-cache/bars.json --once` to replay it. Use `paper` for public mainnet prices with simulated orders.

For the Rust engine alone, run `cargo run --locked --no-default-features --example core`. To embed the chart or read snapshots, see the [local API](docs/api.md).

After the first build, run `python -B tools/check.py` with Python 3.11+, rustfmt and Clippy. Add `--lint` for static checks and frontend tests only.

[Operations and risks](docs/operations.md) · [Replay evidence](docs/run-log.md) · [Development notes](docs/build-in-public.md) · [MIT](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.txt)
