# HYPE Grid

[简体中文](README.zh-CN.md) · [Watch the demo](https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4) · [Windows downloads](https://github.com/YHlorra/hype-grid/releases/latest)

Replay a Hyperliquid HYPE/USDC spot grid on your own machine. Pick a candle to see why orders moved, inspect the inventory behind each sell, and compare the result with holding the same assets.

**Start offline.** The demo uses synthetic prices and simulated orders. No wallet, API key or signer is needed. Live trading is experimental and can lose funds.

## Run the demo

**Windows x64** · Download `hype-grid-windows-x64.zip` and `SHA256SUMS.txt` from the same release. Compare `Get-FileHash .\hype-grid-windows-x64.zip` with the matching SHA-256, extract to a writable folder and run `hype-grid.exe`. GitHub’s “Source code” archives require a build.

**From source** · Use Git, Rust 1.89+, a C compiler for SQLite (MSVC C++ Build Tools on Windows), Node.js 22.12+ and npm.

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --port 0
```

Open the loopback URL printed in the terminal. The Chinese dashboard uses UTC. A fresh demo starts at **#48** and advances one candle every five seconds. Stop with `Ctrl+C` and run the same command again to resume from `runtime/`.

![Offline decision 48 with four asks and buying paused](docs/screens/terminal.png)

At **#48**, the H model has paused buying. Why can it sell only 0.0084 more HYPE? Of 6.4984 held, 1 is protected and 5.49 is already on offer. Open a sell order under **挂单** to [inspect its lots](docs/screens/allocation.png).

## Where to go next

- **Replay your candles** or run simulated orders against public prices with `paper`. See [modes and recovery](docs/operations.md).
- **Build a client** with the [hosted example](examples/workbench/hosted.py) and [read-only API](docs/api.md). The Rust backend runs without Node or a browser.
- **Review changes since the last release** in the [upgrade guide](docs/operations.md#升级与回退). The source branch includes opt-in V3 policies and batch execution. The demo still runs the H model.

**For a coding agent** · “Build the offline demo in a clean checkout, run `demo --once` twice with the same temporary data folder, and confirm identical simulation snapshots at sequence 144. Stop there. Leave accounts, signers and running instances untouched.”

[Replay assumptions](docs/run-log.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [MIT](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.txt)
