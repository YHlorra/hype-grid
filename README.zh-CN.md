# HYPE Grid

[English](README.md) · [看操作演示](https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4)

在本机运行 Hyperliquid 的 HYPE/USDC 现货动态网格。点一根 K 线，回看当时为什么调网。展开一笔卖单，查看它卖的是哪几批币、每批成本多少。

**默认离线模拟**，行情由程序生成，订单只记在本地，无需钱包或 API Key。实盘功能仍在实验阶段，尚未用交易所账户完成全流程联测。请勿接入真实资金。

## 启动模拟

从源码运行需要稳定版 Rust、编译 SQLite 所需的 C 编译器、Node.js 22.12 或更高版本和 npm。已有 Windows x64 程序包，解压到可写目录，双击 `hype-grid.exe` 即可。GitHub 的 **Download ZIP** 提供源码。

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --port 0
```

打开控制台打印的本机地址。新账本从 **#48** 开始，每 5 秒推进一根 30 分钟 K 线。界面使用中文，时间按 UTC 显示。在控制台按 `Ctrl+C` 停止，再执行最后一行就能从 `runtime/` 续跑。

![第 48 次决策触发急跌保护，网格只保留四档卖单](docs/screens/terminal.png)

在 **#48**，急跌保护已经撤掉买单。持有的 6.4984 HYPE 中，底仓保护了 1 枚，四笔卖单占用了 5.49 枚，剩下可卖的只有 0.0084 枚。

- 在「挂单」里点卖单的状态，查看[批次成本和最低卖价](docs/screens/allocation.png)。
- 在「决策」里点一行，[固定当时的画面](docs/screens/history.png)。点「回到最新」继续跟随网格。
- 看「相对静置」，比较跑网格和一直拿着起始 HYPE、USDC 的收益差额。

## 换用真实行情

把 Hyperliquid `candleSnapshot` 数组保存到 `.research-cache/bars.json`，其中需有 685 至 5,000 根连续闭合的 `@107` 半小时线。将启动命令中的 `demo --port 0` 换成 `replay .research-cache/bars.json --once` 即可回放。换成 `paper` 可用主网公开行情模拟交易。

只用 Rust 核心，运行 `cargo run --locked --no-default-features --example core`。嵌入图表或读取快照，见[本机接口](docs/api.md)。

首次构建后，准备好 Python 3.11 或更高版本、rustfmt 和 Clippy，运行 `python -B tools/check.py`。加 `--lint` 只跑静态检查和前端测试。

[操作与风险](docs/operations.md) · [回放证据](docs/run-log.md) · [开发手记](docs/build-in-public.md) · [MIT 许可证](LICENSE) · [第三方声明](THIRD_PARTY_NOTICES.txt)
