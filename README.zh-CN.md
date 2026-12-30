# HYPE Grid

[English](README.md) · [看操作演示](https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4)

在本机运行 Hyperliquid 的 HYPE/USDC 现货动态网格。点一根 K 线，回看当时为什么调网。展开一笔卖单，查看它卖的是哪几批币、每批成本多少。

**默认离线模拟**，行情由程序生成，订单只记在本地，无需钱包或 API Key。实盘功能仍在实验阶段，尚未通过生产验收。请勿接入真实资金。

**0.3.2** 在新单签名前检查整轮请求额度，给签后账户复核和行情刷新留出余量。请配套更新引擎和签名桥，详见[运行指南](docs/operations.md)。

**0.3.1 修复未决订单恢复。** 交易所的实际挂单、成交和账户占用决定交易结果。本地保存策略归属与成本。丢失回执后先找回交易所记录，只有满足[两轮独立查证条件](docs/operations.md#未决新单恢复)的过期请求才可解除本地占用。升级时保留原账本，禁止重发旧请求。

**0.2.0 版**从已有检查点重建订单和成交索引，账户变化可以提前触发核账。签名桥使用一次性进程预加载依赖，新单签名后仍要重新读取交易所证据。详见[运行和升级说明](docs/operations.md)及[离线验收](docs/run-log.md)。

![第 48 次决策触发急跌保护，网格只保留四档卖单](docs/screens/terminal.png)

## 0.3.0 选择运行方式

| 方式 | Windows 命令 | 如何查看 |
|---|---|---|
| 独立模式 | `.\hype-grid.exe demo --port 0` | 浏览器打开终端打印的地址，使用自带 React 页面 |
| 寄宿模式 | `.\hype-grid.exe hosted demo --data workbench-data` | 工作台启动 Rust 子进程，通过本机只读接口绘制自己的页面 |

两种方式共用 Rust 引擎、网格参数、核账、签名和账本。退出原进程后用相同数据目录和场景即可续跑。密钥和运行数据仅保存在本机。

**试一次完整联动。** 在 Windows 解压目录运行 `python examples/workbench/hosted.py .\hype-grid.exe`。[示例工作台](examples/workbench/hosted.py)会创建临时模拟账本，启动后端，读取事件、快照和历史，随后关闭子进程。Linux 或 macOS 从源码只构建后端时只需 Rust 和 C 编译器，可移除 `web/`，无需 Node.js。

```sh
cargo build --locked --release
python examples/workbench/hosted.py target/release/hype-grid
```

接入自己的工作台时，直接启动 `hosted demo`、`hosted replay FILE` 或 `hosted paper`。保持标准输入管道打开，读取标准输出的首行 JSON，检查进程身份与模式，再接入快照和 SSE。寄宿模式不提供内置页面。参见[启动协议和异常处理](docs/api.md#hosted)。实盘续跑须事先交互授权，工作台退出不会自动撤单。

## 启动模拟

**Windows x64** 用户可在 [Releases](https://github.com/YHlorra/hype-grid/releases) 查找 `hype-grid-windows-x64.zip` 和 `SHA256SUMS.txt`。对照同名条目核验压缩包的 SHA-256 后，解压到可写目录，双击 `hype-grid.exe` 即可。GitHub 的 **Download ZIP** 提供源码。

从源码构建需要 **Rust 1.89 或更高版本**、**Git**、编译 SQLite 所需的 C 编译器（**Windows 使用 MSVC C++ Build Tools**）、**Node.js 22.12 或更高版本**和 **npm**。

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --port 0
```

打开控制台打印的本机地址。新账本从 **#48** 开始，每 5 秒推进一根 30 分钟 K 线。界面使用中文，时间按 UTC 显示。在控制台按 `Ctrl+C` 停止，再执行最后一行就能从 `runtime/` 续跑。

在 **#48**，急跌保护已经撤掉买单。持有的 6.4984 HYPE 中，底仓保护了 1 枚，四笔卖单占用了 5.49 枚，剩下可卖的只有 0.0084 枚。

- 在「挂单」里点卖单的状态，查看[批次成本和最低卖价](docs/screens/allocation.png)。
- 在「决策」里点一行，[固定当时的画面](docs/screens/history.png)。点「回到最新」继续跟随网格。
- 看「相对静置」，比较跑网格和一直拿着起始 HYPE、USDC 的收益差额。

## 换用真实行情

把 Hyperliquid `candleSnapshot` 数组保存到 `.research-cache/bars.json`，其中需有 685 至 5,000 根连续闭合的 `@107` 半小时线。在本机界面回放时运行以下命令。

```sh
cargo run --locked --features ui -- replay .research-cache/bars.json --port 0
```

批量回放并输出最终 JSON 快照时加上 `--once`。

```sh
cargo run --locked --features ui -- replay .research-cache/bars.json --once
```

换成 `paper` 可用主网公开行情模拟交易。

## 接入应用或 Agent

内置界面可选。不加 `--features ui` 即可运行本机 JSON 与 SSE 服务，无需 Node.js 或构建前端。

```sh
cargo run --locked -- demo --port 0
python examples/workbench/client.py 50178
```

将 `50178` 换成程序打印的端口。Python 标准库[适配器](examples/workbench/client.py)只需一个 `read_json(path)` 函数，就能调用 `snapshot()`、`history()` 和 `candles()`。可以传入应用的只读代理，也可用 `LocalJSON(port).read_json`。默认只接受模拟模式，不启动引擎、不发送交易命令。[接口指南](docs/api.md)说明自定义前端、SSE 时序、显式选择模式及可选的 iframe 接入。独立 K 线请求需要 `paper` 或实盘监控，离线模拟与回放在该接口返回 404。

Rust 核心只有 **5 个直接依赖**，无需启用应用或界面功能即可运行。

```sh
cargo run --locked --no-default-features --example core
```

## 常用术语

| 术语 | 含义 |
| --- | --- |
| `Alo` | 只挂单的限价委托。若价格会立即吃单，交易所会拒绝。 |
| `FIFO` | 先进先出。卖出时从符合条件的最早库存批次扣减。 |
| `ATR / ER` | 平均真实波幅衡量波动，效率比率衡量价格走势的方向性。 |
| 深跌专款 / Dip reserve | 从普通网格买入资金中预留的 USDC，释放和有限支撑买入条件见[操作指南](docs/operations.md)。 |
| `cloid` | 客户端订单编号，回执丢失时用它查询订单、核对成交。 |
| `userAbstraction` | 实盘前核验的 Hyperliquid 账户模式。支持的模式和仅现货要求见[操作指南](docs/operations.md)。 |

## 本地检查

首次构建后，准备好 Python 3.11 或更高版本、rustfmt 和 Clippy，运行 `python -B tools/check.py`。`--lint` 执行源码与依赖静态检查、Rust 格式检查和 Clippy、前端构建与测试，并在 Windows 上核验程序包许可证。完整检查还会运行 Rust 测试和离线冒烟测试。

[操作与风险](docs/operations.md) · [回放证据](docs/run-log.md) · [开发手记](docs/build-in-public.md) · [MIT 许可证](LICENSE) · [第三方声明](THIRD_PARTY_NOTICES.txt)
