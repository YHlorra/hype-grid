# HYPE Grid 调研复核记录

2026-12-28，北京时间。以下相对路径从 `hype-grid` 目录起算。`.research-cache/` 仅作本地复核，已列入 `.gitignore`。本页保留首轮调研记录，后续核对按证据来源列在末节。外部观测限于公开行情、市场信息和公开资料，未查真实账户、签名、交易或发布。

## 输入与目录

读入附件 `pasted-text.txt` 共 183 行，按原文件字节计算 SHA-256，得到 `01CD01BF11461282AAF939EBC5B5F80F9095B2A329939F84D7721553A5F6EE4E`。首轮创建 `hype-grid/` 时，`git -C .. check-ignore -v -- hype-grid/` 命中父仓库 `.git/info/exclude` 第 58 行。当时尚未初始化子仓库。后续独立仓库以 `f7f250d` 保存调研基线，原稿复原件与附件散列一致。原稿、私有策略源码和钱包材料不随包分发。

## 首轮协议和工具链调研

[Hyperliquid SDK 列表](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api)用于辨别官方与社区实现。下列命令记录上游版本核对过程。当前 Rust 工程依赖见 [Cargo.toml](../Cargo.toml)，构建无需 Go。

查阅报告各节链接中的官方资料。用 `Invoke-WebRequest` 获取 GitBook Markdown，缓存于 `.research-cache/`。主要原文为 `asset-ids.md`、`exchange-endpoint.md`、`info-endpoint.md`、`websocket-subscriptions.md`、`tick-and-lot-size.md`、`fees.md`、`nonces-and-api-wallets.md`、`signing.md`、`error-responses.md` 和 `rate-limits-and-user-limits.md`。GitHub 原始文件用 `gh api` 读取。对报告内五个固定版本源码链接发送 HEAD 请求，均返回 200。

```powershell
go version
node --version
gh api repos/sonirico/go-hyperliquid/releases/latest --jq '.tag_name'
gh api repos/sonirico/go-hyperliquid/commits/v0.52.7 --jq '.html_url'
gh api 'repos/sonirico/go-hyperliquid/contents/go.mod?ref=v0.52.7' --jq '.content | @base64d | split("\n") | .[:17][]'
gh api 'repos/sonirico/go-hyperliquid/contents/exchange_orders.go?ref=v0.52.7' --jq '.content | @base64d | split("\n") | .[:17][]'
```

本机返回 `go1.27.0 windows/amd64` 和 `v26.15.1`。调研时 Go SDK 稳定版为 `v0.52.7`，提交 `33264fd00b017b9faba38daaa7c312d505a75cbd`。复核时以此版本为准。另查 Go 开发分支 `40e1e3d976541445e03991c1b0de1a70eaa9a238`、Python `8d8e554faf30b53be91deb69679aba4ee8cdf626`、Rust `820b56a12282c42013a5c7086ba871af60bdab89`。缓存中的 `info.go.txt`、`exchange.go.txt` 和 `go.mod.txt` 属于开发分支。该次没有构建 SDK 或测试签名。

- [Go v0.52.7](https://github.com/sonirico/go-hyperliquid/releases/tag/v0.52.7) 的 [go.mod](https://github.com/sonirico/go-hyperliquid/blob/v0.52.7/go.mod) 要求 Go 1.27.4。[下单字段](https://github.com/sonirico/go-hyperliquid/blob/v0.52.7/exchange_orders.go#L9-L17)使用 `float64`，另查[元数据与订单查询](https://github.com/sonirico/go-hyperliquid/blob/v0.52.7/info.go)。
- 对照[官方 Python 的市场映射](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/8d8e554faf30b53be91deb69679aba4ee8cdf626/hyperliquid/info.py#L44-L55)和[社区 Rust 的订单字段](https://github.com/infinitefield/hypersdk/blob/820b56a12282c42013a5c7086ba871af60bdab89/src/hypercore/types/info.rs#L355-L366)。后续对 `hypersdk 0.5.0` 发布包的独立核对、固定提交和 SHA-256 见[协议核验](protocol.md)。

## 公开行情

17:14 使用 `Invoke-RestMethod` 向 `https://api.hyperliquid.xyz/info` 和 `https://api.hyperliquid-testnet.xyz/info` 分别发送 JSON `{ "type": "spotMeta" }`。按 `tokens` 表中的 HYPE、USDC 编号匹配 `universe` 中有序的代币对，分别得到 `@107`、`@1035`。主网在 17:16 返回三段 `candleSnapshot`，以下为请求构造方式。`startTime` 包括预热期，`endTime` 为样本日最后一毫秒。历史接口窗口会滚动，日后按原时间请求可能拿不到完整长度。

```powershell
$ErrorActionPreference = 'Stop'
foreach ($day in '2026-10-09','2026-10-29','2026-11-14') {
    $start = ([DateTimeOffset]::Parse($day+'T00:00:00Z')).ToUnixTimeMilliseconds()
    $req = @{type='candleSnapshot';req=@{coin='@107';interval='30m';startTime=$start-684*1800000;endTime=$start+86400000-1}} | ConvertTo-Json -Compress
    $r = Invoke-WebRequest -Method Post -Uri 'https://api.hyperliquid.xyz/info' -Body $req -ContentType 'application/json' -TimeoutSec 12
    $bars = ConvertFrom-Json -InputObject $r.Content -AsHashtable -NoEnumerate
    $bars.Count
}
```

初次解析返回一项，直接用默认 `ConvertFrom-Json` 复查时报告 `Cannot convert the JSON string because it contains keys with different casing`。改为区分大小写的哈希表，分别读取 `['t']`、`['T']`。将原始响应正文以 UTF-8 无 BOM 保存，再用 Python 十进制独立计算。

| 本地样本文件 | SHA-256 |
|---|---|
| `.research-cache/2026-10-09.json` | `DFE1EFC9175B0D62144B06BDB0D7EEB8DA4EEC61A4E87AFA2F65AAD208BADDAD` |
| `.research-cache/2026-10-29.json` | `FE76925B162FDC38F8C259683602BCC8C0E0145B206C6CE731CFE1F598205E83` |
| `.research-cache/2026-11-14.json` | `057F68D1E11AFA64E6A184DF25E1ADE68546E47D59CD62F54F6B8CCA6888AAA5` |

## 离线重算

以下命令只读缓存。依次输出样本日、决策根数、涨跌幅百分数、振幅百分数，最后输出唯一时间戳数量和两个费用算例结果。

```powershell
python -c "import json,pathlib,datetime as dt; from decimal import Decimal as D
seen=set()
for day in ('2026-10-09','2026-10-29','2026-11-14'):
 a=json.loads(pathlib.Path('.research-cache',day+'.json').read_text(encoding='utf-8')); start=int(dt.datetime.fromisoformat(day+'T00:00:00+00:00').timestamp()*1000); assert len(a)==732
 for i,b in enumerate(a):
  assert b['s']=='@107' and b['i']=='30m' and b['t']==start+(i-684)*1800000 and b['T']==b['t']+1799999 and b['t'] not in seen; seen.add(b['t'])
  o,h,l,c=[D(b[k]) for k in 'ohlc']; assert 0<l<=min(o,c)<=max(o,c)<=h and b['n']>0 and D(b['v'])>0 and all(p%D('0.001')==0 for p in (o,h,l,c))
 d=a[684:]; print(day,len(d),round((D(d[-1]['c'])/D(d[0]['o'])-1)*100,4),round((max(D(b['h']) for b in d)/min(D(b['l']) for b in d)-1)*100,4))
print(len(seen),D('0.13')*D('0.9996'),D('0.12')*D('81.88'))"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
```

```text
2026-10-09 48 -0.0558 3.8726
2026-10-29 48 10.1585 24.0229
2026-11-14 48 -10.2652 19.8167
2196 0.129948 9.8256
```

## 首轮文档校验

`Get-FileHash -Algorithm SHA256` 对以下文件取值。标点检查的 Bash 包装命令首次返回 127，改用本机 `python` 调用同一个 `check_punctuation.py --lang zh` 检查中文文稿。下表只标识首轮文件字节，后续修订的文档会有不同散列。

| 文件 | SHA-256 |
|---|---|
| `docs/research.md` | `4BB71D28AA1FCF472764ED1B49D57E1468DC0AC03E15327E6EDB0715B15AC24B` |
| `docs/automation.md` | `7A0CA0DE6FDF5855BB9BFE5095DF345BE6028A07EB5CBF92F7F8C6C3F9B9A84B` |
| `docs/field-notes.md` | `F935CD599594DBE9A02A0CE21B4185C91C11A2656745B6977AC0A22B7C70CB6E` |
| `AGENTS.md` | `61BF18B4A2F6A7BF5653E587A07043470E01FDCDBCFF2BC413863B5D8B8750C6` |
| `.gitignore` | `D5961A130CA5B010814C45BBBDA5A8E73277E269D05287D9F47838F1441B77A5` |

## 后续复核与边界

| 证据 | 复核结果与限制 |
|---|---|
| [原模型与保护规则](rules.md) · [滚动输出及散列](oracle.md) | 按实际源文件字节核对原模型。原在线入口逐根输出保存在本地 `oracle-<日期>.json`。连续推进与滚动恢复存在浮点差异，跨实现对照使用滚动结果 |
| [Rust 逐字段对照](../examples/parity.rs) | 具备上表三份行情及对应三份原始输出时，在项目根目录运行 `cargo run --locked --example parity`。记录为 `unique_bars=2196 decisions=144 restarts=6`。上涨保护 25 根，下跌保护 17 根，专款释放信号 1 次。第 24 根恢复后再核剩余 24 根，第 48 根只核同根。无本地输入时不能重跑该对照 |
| [模拟回放](replay.md) · [资金测试](funds-tests.md) | 两种撮合情景均仅横盘日略胜静置。原稿试验 175、176 的原始成交和收益未独立核实。模拟不证明真实排队或成交 |
| [协议复查](protocol.md) · [公开行情短测](feed.md) | 17:42 复查两网 `spotMeta` 和主网 `exchangeStatus`。18:51 主网探针取得 829 根闭合线与 3 帧 `bbo`。账户核账逻辑使用 REST，未向真实账户发起查询 |
| [首轮性能](performance.md) · [十倍合成盘口](burst.md) | 首次启动超标，测试队列耗时与合成盘口吞吐各自独立。正式风险落盘入队 P99、持续负载和真实断线恢复不能由这两项短测推断 |
| [签名桥](signer.md) · [监控](monitor.md) | 无密钥测试和本机只读监控不构成签名或资金操作授权。测试网、主网交易及对外发布均须另行授权 |

## 发行检查

2026 年 12 月 28 日在 Windows x64 运行。复跑默认检查用 `python -B tools/check.py`，需先构建依赖并缓存 Rust 包。`--reference` 需要本地六份参考输入，`--browser` 使用 Python Playwright 及匹配的 Chromium。`--shots` 和录制脚本会更新对应的图片和录像。

```powershell
python -B tools/check.py --reference
pwsh -NoProfile -File tools/coverage.ps1 -Baseline
pwsh -NoProfile -File tools/coverage.ps1
cargo build --release --offline --locked --features ui --bin hype-grid --example bench --example burst -j 2
python -B tools/bench.py
cargo test --release --features ui --locked --offline --bin hype-grid -j 2 committed_risk_queue_latency -- --nocapture
cargo test --release --features ui --locked --offline --bin hype-grid -j 2 durable_monitor_history_reopens_without_a_listener -- --nocapture
.\target\release\examples\burst.exe
python -B tools/browser_test.py --release --shots
python -B tools/record_demo.py --release
ffprobe -v error -count_frames -show_entries stream=codec_name,codec_type,width,height,avg_frame_rate,duration,nb_read_frames -of json docs/screens/walkthrough.mp4
```

- 19:48 启动的离线检查运行 105 项不同 Rust 测试，另有示例重复两项。13 项 Python 测试禁用第三方模块。Vite 报告 Radix 的 `use client` 指令在客户端打包时被忽略，类型检查、构建、严格 Clippy、测试与许可检查均退出成功。两档模拟重启后分别得到相同的 53,825 与 55,718 字节快照，成交分别为 14 笔和 25 笔。历史工具读取了模拟库第 46 至 48 条，并用合成状态检查了未知余额和账户字段隔离。
- [故障审计](safety.md)记录了首次运行 `strict_single_status_no_raw_errors`、`maximum_rebate_and_fee_reach_exact_limits_after_restart` 均失败，退出码 101。修正后连同暂停重启用例逐项通过，再跑全量。[分支报告](coverage.md)附四份本机产物校验和。[性能对照](results.md)附正式执行器单独计时命令与程序校验和。
- 发行程序的本机 HTTP 只绑定临时回环端口。实际 Python 客户端输出 `simulation #49 close=74.215 orders=4 previous=[46, 47, 48]`。一次性宿主页打开真实 `/embed`，浏览器检查七个 Canvas、图表内零个 SVG、署名链接、缩放和十字线、历史、成交、订单详情、断线及跨进程锁。未打开用户日常浏览器。
- 无监听的 10,001 条合成提交和 512 次强制写完整图表的风险计时分开运行，[记录了主库大小与重开成本](results.md)。另在浏览器第二页拦截本机模拟快照构造监控响应，未连接交易账户。首次创建第二页时报 `Please use browser.new_context()`，改为显式创建隔离上下文后，检查了推送期间历史分页和输入保持不变、按序号回看、缺失记录提示，以及第 40 条以内按收盘边界回看第 24 条。
- [交互录像](screens/walkthrough.mp4)为 Chromium 151 捕获的 138 张变化帧，按时间戳保持画面，编码为 H.264、1440 × 900、30 fps、647 帧、21.566667 秒，无音轨。SHA-256 为 `51E8AD64078218D35FDC97A588D542760A529EF21AEB1A81D5597806D0F191A5`。抽查 12 个时间点，6.5 秒为历史第 28 次决策，16 秒的卖单分配为 1.50 和 0.33 HYPE 两个批次。脚本核对第 26 次决策保持固定时最新序号从 52 到 53，再恢复跟随。抽帧无法证明显示器逐帧流畅度。

在已构建的 Windows 项目根目录运行 `python -B tools/package.py`。脚本按白名单生成 `dist/hype-grid-source.zip`、`dist/hype-grid-windows-x64.zip` 和 `dist/SHA256SUMS.txt`，比较内嵌 JS、CSS、首页和第三方声明，逐项读回 ZIP，独立解压运行 `demo --once`。校验和文件在包外，重打包后按当次文件校验。

## 独立解压检查

回归时又运行了 `python -B tools/check.py --reference --browser`。在 `target/` 下分别创建随机空目录解压两份归档，未共用原工程的构建目录或 `node_modules`。校验两份归档的共同文件逐字节一致，源码清单与 `git ls-files --cached --others --exclude-standard -z` 一致。以下为 19:57 打包后的检查，后续校正文档时以程序、源码和资源字节一致为复用条件。

- Windows 包无参数启动前确认 8787 空闲。首页、嵌入页、JS、CSS、许可和快照均返回 200，默认 5 秒后序号从 48 到 49。结束自有测试进程并核对端口释放。在另一副本中执行 `hype-grid.exe replay <本地样本> --once`，再加 `--stress`，每档各跑两遍。三天共六组，重启前后每组输出字节相同，超额与[回放表](replay.md)一致。离线查询第 46 至 48 条前后主库哈希不变。将临时模拟库第 47 条摘要改成全零后，查询退出码 1，标准输出为空。
- 源码包使用已缓存依赖，依次运行 `cargo run --offline --locked --no-default-features --example core -j 2`、`npm --prefix web ci --offline --no-audit --no-fund`、`npm --prefix web --offline run build` 和 `cargo build --offline --locked --features ui -j 2`。npm 提示 `esbuild@0.28.2` 的安装脚本未列入 `allowScripts`，未变更系统许可。重建的首页、JS 和 CSS 与发行程序内嵌字节一致。独立调试构建运行两次 `demo --once`，均为第 144 条、14 笔模拟成交、53,825 字节，输出完全一致。未做跨机器构建或可执行文件逐字节重现。
