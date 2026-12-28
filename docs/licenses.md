# HYPE Grid 分发许可

HYPE Grid 自有代码采用 [MIT](../LICENSE)，版权归 HYPE Grid contributors。交付源码、可执行程序或独立前端时，随包提供 `LICENSE` 和 [THIRD_PARTY_NOTICES.txt](../THIRD_PARTY_NOTICES.txt)。网页用户应能取得这两份文件。第三方组件沿用各自条款，修改 Apache-2.0 覆盖的文件时须标明改动。

## 复核与更新

在 `hype-grid/` 下使用 Python 3.11 以上版本、Cargo 和已有的锁定依赖。先检查，更新依赖或目标平台后核对变更，再重新生成。工具不安装依赖，不运行构建脚本，不联网。

```powershell
python -B tools/licenses.py --check
python -B tools/licenses.py --write
python -B tools/licenses.py --check
```

省略参数等同 `--check`。`--write` 只在采集成功后写 `THIRD_PARTY_NOTICES.txt`。默认目标为 `x86_64-pc-windows-msvc`，其他目标给两条命令都加 `--target <Rust 目标三元组>`，每个发行包使用自己的输出。切换功能集、引入新的包来源或分发 `node_modules` 时，先调整[脚本](../tools/licenses.py)覆盖范围。

退出码非零时，按报错检查锁、缓存、安装版本与许可原文。发现新许可表达式或图表库版本变化时，先复查条款、上游声明及来源，再更新脚本。只读检查还会比较项目 MIT 文本和重建后的完整通知。Git 检出时的 CRLF 与 LF 视为相同。

## 2026-12-28 核对结果

默认 `app` 功能开启，`ui` 复用同一组 Rust 依赖。按包名和版本统计 Rust 依赖，按安装路径统计 npm 锁条目，均排除项目本身。通知包含 227 组去重文本和单列的 TradingView NOTICE。

| 范围 | 锁定 | 纳入通知 | 判定依据 |
|---|---:|---:|---|
| Rust | 197 | 142 | 13 个直接、129 个传递。120 个在普通依赖链上，22 个仅用于构建或过程宏。55 个未进入此目标的默认构建图 |
| npm 生产 | 22 | 22 | 5 个直接、17 个传递。21 个 MIT，图表库为 Apache-2.0 |
| npm 构建、类型和平台包 | 70 | 3 | 67 个 `dev`，另有 `@types/react`、`@types/react-dom`、`csstype` 三个仅类型条目。50 个可选平台包未安装，只查锁内声明。保留 Vite、Rollup、esbuild 可能注入浏览器的辅助代码所适用的核心 MIT 文本 |

Rust 以 `cargo metadata --format-version 1 --frozen --filter-platform x86_64-pc-windows-msvc` 取包信息，用 `cargo tree --frozen --target x86_64-pc-windows-msvc --edges normal,build` 确定实际构建范围，再以 `--edges normal,no-proc-macro` 区分普通依赖。只读打开对应元数据路径指向的注册表缓存中的同版本 `.crate`，按 `Cargo.lock` 核对 SHA-256，在内存中取出许可、版权、声明和可识别的源码头。需要 Cargo 标准注册表缓存布局。npm 对照 `web/package.json`、`web/package-lock.json` 和本地已安装包的名称、版本及许可字段，读取生产包和上述三个工具的许可文件。

### 需单独保留的条款

- `OR` 与旧式 `MIT/Apache-2.0` 表示许可可选。`AND` 要同时满足，两种情况均保留包内文本。重点核对 `ring` 的 Apache-2.0、ISC、BoringSSL、fiat 与 once_cell，`matchit` 的 MIT 与 BSD-3-Clause，以及 `unicode-ident` 的附加 Unicode-3.0。`futures-channel` 的队列源码另含 BSD 条款，`tracing-core` 和 `atomic-waker` 也附带第三方许可。
- `tokio-tungstenite` 0.28.0 和含 `process`、`io-util` 功能的 `tokio` 1.55.1 采用 MIT。`futures-util` 0.3.34、`tungstenite` 0.28.0 可选 MIT 或 Apache-2.0。经 `tungstenite → rand → rand_chacha → ppv-lite86` 引入的 [zerocopy 0.8.66](https://crates.io/crates/zerocopy/0.8.66) 可选 BSD-2-Clause、Apache-2.0 或 MIT。工具校验三份许可文件，并核对 `rand`、`rand_chacha`、`rand_core` 的 `COPYRIGHT`。
- ICU 等组件带 Unicode-3.0。`webpki-roots` 0.26.11 与 1.0.12 的根证书数据随附 CDLA-Permissive-2.0。`libsqlite3-sys` 的 Rust 代码为 MIT，`bundled` 携带的 SQLite 3.55.0 由上游[声明为公有领域](https://www.sqlite.org/copyright.html)。
- `lightweight-charts` 5.4.0 的 [NOTICE](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/NOTICE) 未随 npm 包提供。脚本内置上游原文，保留其中的 2025 年、生产模块的 2026 年及 Apache 文件中的 2023 年。[上游要求](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/README.md#L125-L130)页面展示署名和 [TradingView 链接](https://www.tradingview.com/)。已在 `web/src/Chart.tsx` 和本地 `web/dist/assets/app.js` 核对文字及链接。Chromium 检查了独立页、嵌入页和 390 像素窄屏的署名可见性及链接目标，未发起外站跳转。
- 图表包 README 声明含部分 [tslib](https://raw.githubusercontent.com/microsoft/tslib/main/LICENSE.txt)（0BSD），未列具体版本。其依赖 [fancy-canvas 2.1.0](https://registry.npmjs.org/fancy-canvas/2.1.0) 仅声明 MIT，脚本补入[对应标签的完整许可](https://raw.githubusercontent.com/tradingview/fancy-canvas/2.1.0/LICENSE)。npm 注册表的 `integrity` 与锁一致，未核实发布包和标签源码逐文件对应关系。

### 可选 Python 签名器

[签名桥](signer.md#依赖与复核)默认关闭，通过独立进程调用。仓库提供桥接脚本和[依赖清单](../signer/requirements.txt)，不捆绑 Python SDK 或虚拟环境。`hyperliquid-python-sdk` 0.24.1、`eth-account` 0.13.7、`keyring` 25.7.0 由部署者另装，三项直接依赖均为 MIT，未计入本通知。官方 Python SDK 与使用 MPL-2.0 的社区 Rust 库 `hypersdk` 是两个独立项目。

若随发行包提供 wheel、解释器或虚拟环境，须另按目标系统锁定并核查实际分发的直接和传递依赖，保留各自版权及许可。当前未锁定 Python 传递依赖，`tools/licenses.py --check` 只覆盖 Rust 与前端。

### 分发前还要确认

当前构建图和 npm 生产依赖是保守清单。未逐字节证明最终链接或打包结果，未审计 Rust 标准库、系统运行库、额外安装器和所有源码深处的声明。脚本识别常用许可文件名和指定源码前 4096 字节中的常见版权注释。需在实际发行物中另查新增资源、生成代码、通知可达性及依赖修改情况。

本次实际依赖的许可表达式中未发现 GPL、LGPL、AGPL 或 MPL。[源码调研](source-audit.md)中的 NautilusTrader、Hummingbot、vn.py 和[协议核验](protocol.md)中的 `hypersdk` 均未进入默认构建图。后续若引入 `hypersdk`，按其 MPL-2.0 条款核对受覆盖源码和修改的获取方式。原始行情的再分发授权仍待确认，不随软件打包。
