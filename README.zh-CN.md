# HYPE Grid

[English](README.md) · [演示视频](https://github.com/YHlorra/hype-grid/raw/refs/heads/main/docs/screens/walkthrough.mp4) · [Windows 下载](https://github.com/YHlorra/hype-grid/releases/latest)

在本机回看 Hyperliquid 的 HYPE/USDC 现货网格。点一根 K 线，查看网格为什么调整、每笔卖单用了哪些持仓批次，以及扣费后和静置持有相比差多少。

**先跑离线演示。** 行情由程序生成，订单全部模拟，无需钱包、API 密钥或签名器。实盘功能仍处于实验阶段，可能损失资金。

## 运行演示

**Windows x64** · 从同一版发行页下载 `hype-grid-windows-x64.zip` 和 `SHA256SUMS.txt`。用 `Get-FileHash .\hype-grid-windows-x64.zip` 核对清单中的 SHA-256，解压到可写目录，运行 `hype-grid.exe`。GitHub 的 “Source code” 压缩包需要自行编译。

**从源码运行** · 准备 Git、Rust 1.89+、编译 SQLite 的 C 工具链（Windows 使用 MSVC C++ Build Tools）、Node.js 22.12+ 和 npm。

```sh
git clone https://github.com/YHlorra/hype-grid.git
cd hype-grid
npm --prefix web ci
npm --prefix web run build
cargo run --locked --features ui -- demo --port 0
```

打开终端打印的本机地址。中文界面按 UTC 显示时间，新演示从 **#48** 开始，每五秒推进一根 K 线。按 `Ctrl+C` 停止，重跑同一条命令即可从 `runtime/` 续接。

![离线演示第 48 次决策，暂停买入并保留四笔卖单](docs/screens/terminal.png)

在 **#48**，H 模型已暂停买入。持有 6.4984 HYPE，为什么只能再卖 0.0084？因为底仓保护了 1 枚，另外 5.49 枚已挂卖。在「挂单」里点开卖单状态即可[查看成本批次](docs/screens/allocation.png)。

## 下一步

- **回放自己的行情**，或用 `paper` 接入公开行情模拟交易。见[运行与恢复](docs/operations.md)。
- **接入自己的前端**，从[宿主示例](examples/workbench/hosted.py)和[只读接口](docs/api.md)开始。Rust 后端可以脱离 Node 和浏览器独立运行。
- **查看源码与上一发行版的差异**，见[升级指南](docs/operations.md#升级与回退)。源码分支已支持可选的 V3 策略和批量撤挂，演示继续使用 H 模型。

**交给编码 Agent** · “在干净检出中构建离线演示，用同一临时数据目录执行两次 `demo --once`，确认两次模拟快照逐字节一致且序号为 144，随后停止。不要访问账户、签名器或已有运行实例。”

[回放假设](docs/run-log.md) · [贡献指南](CONTRIBUTING.md) · [安全说明](SECURITY.md) · [MIT 许可](LICENSE) · [第三方声明](THIRD_PARTY_NOTICES.txt)
