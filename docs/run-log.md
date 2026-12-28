# HYPE Grid 调研复核记录

2026-12-28，北京时间。以下相对路径从 `hype-grid` 目录起算。`.research-cache/` 仅作本地复核，已列入 `.gitignore`。没有请求账户数据、签名、下单、改动本机工具链或发布内容。

## 输入与目录

读入附件 `pasted-text.txt` 共 183 行，按原文件字节计算 SHA-256，得到 `01CD01BF11461282AAF939EBC5B5F80F9095B2A329939F84D7721553A5F6EE4E`。检查用户指定目录、父层 `AGENTS.md` 和同名目录后创建 `hype-grid/`。运行 `git -C .. check-ignore -v -- hype-grid/`，父仓库的 `.git/info/exclude` 第 58 行匹配。未初始化子仓库，未复制个人策略源码或钱包材料。

## 协议和工具链

查阅报告各节链接中的官方资料。用 `Invoke-WebRequest` 获取 GitBook Markdown，缓存于 `.research-cache/`。主要原文为 `asset-ids.md`、`exchange-endpoint.md`、`info-endpoint.md`、`websocket-subscriptions.md`、`tick-and-lot-size.md`、`fees.md`、`nonces-and-api-wallets.md`、`signing.md`、`error-responses.md` 和 `rate-limits-and-user-limits.md`。GitHub 原始文件用 `gh api` 读取。对报告内五个固定版本源码链接发送 HEAD 请求，均返回 200。

```powershell
go version
node --version
gh api repos/sonirico/go-hyperliquid/releases/latest --jq '.tag_name'
gh api repos/sonirico/go-hyperliquid/commits/v0.52.7 --jq '.html_url'
gh api 'repos/sonirico/go-hyperliquid/contents/go.mod?ref=v0.52.7' --jq '.content | @base64d | split("\n") | .[:17][]'
gh api 'repos/sonirico/go-hyperliquid/contents/exchange_orders.go?ref=v0.52.7' --jq '.content | @base64d | split("\n") | .[:17][]'
```

本机返回 `go1.27.0 windows/amd64` 和 `v26.15.1`。调研时 Go SDK 稳定版为 `v0.52.7`，提交 `33264fd00b017b9faba38daaa7c312d505a75cbd`。复核时以此版本为准。另查 Go 开发分支 `40e1e3d976541445e03991c1b0de1a70eaa9a238`、Python `8d8e554faf30b53be91deb69679aba4ee8cdf626`、Rust `820b56a12282c42013a5c7086ba871af60bdab89`。缓存中的 `info.go.txt`、`exchange.go.txt` 和 `go.mod.txt` 属于开发分支。稳定版的字段和 Go 要求已另查。没有构建 SDK 或测试签名。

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

## 文档校验

`Get-FileHash -Algorithm SHA256` 对以下文件取值。标点检查的 Bash 包装命令首次返回 127，改用本机 `python` 调用同一个 `check_punctuation.py --lang zh` 检查中文文稿。复核未涵盖原模型逐根输出、试验 175 和 176 的收益、测试网订单、故障注入或应用性能。

| 文件 | SHA-256 |
|---|---|
| `docs/research.md` | `4BB71D28AA1FCF472764ED1B49D57E1468DC0AC03E15327E6EDB0715B15AC24B` |
| `docs/automation.md` | `7A0CA0DE6FDF5855BB9BFE5095DF345BE6028A07EB5CBF92F7F8C6C3F9B9A84B` |
| `docs/field-notes.md` | `F935CD599594DBE9A02A0CE21B4185C91C11A2656745B6977AC0A22B7C70CB6E` |
| `AGENTS.md` | `61BF18B4A2F6A7BF5653E587A07043470E01FDCDBCFF2BC413863B5D8B8750C6` |
| `.gitignore` | `D5961A130CA5B010814C45BBBDA5A8E73277E269D05287D9F47838F1441B77A5` |
