# HYPE Grid 源码审计｜撤单超时后，哪笔钱还能用？

**撤单超时后，原单剩余资金继续占用。** 即使订单从挂单列表消失，也要核对终态和逐笔成交，才能确定可释放金额。历史界面要能还原当时掌握的证据，避免让后来补到的成交看起来像当时已知。

2026-12-28 17:39 至 17:42（北京时间）查阅以下公开版本。链接固定到提交和行号。本文区分源码行为与 HYPE Grid 的设计建议，执行边界沿用[全自动任务声明](automation.md)，性能口径沿用[工程验收目标](research.md)。未运行上游程序、连接交易账户或测试交易性能。

| 项目与发行标签 | 核查范围 | 许可与采用范围 |
|---|---|---|
| NautilusTrader `v1.231.0` | Python 实盘执行引擎、Cython 订单模型 | [LGPL v3](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/LICENSE#L1-L9)，只研究对账规则 |
| Hummingbot `v2.18.0` | Hyperliquid 现货、订单跟踪、网格执行器 | [Apache-2.0](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/LICENSE#L1-L3)，只研究成交与配对 |
| VeighNa / vn.py `4.6.0` | 桌面终端的委托、成交和 K 线 | [MIT](https://github.com/vnpy/vnpy/blob/799f1db7b46e9d71e1362927a0af9eab00c62ae4/LICENSE#L1-L13)，借鉴交互，不引入 Qt |
| TradingView Lightweight Charts `v5.4.0` | 时间序列、成交标记、绘图调度 | [Apache-2.0](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/LICENSE#L1-L3)，候选浏览器依赖 |

若分发图表库，随包保留[许可及适用声明](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/LICENSE#L89-L114)，修改文件须标明。独立页和嵌入页的图表正文均展示 [NOTICE 原文](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/NOTICE#L1-L2) 和 [TradingView 链接](https://www.tradingview.com/)。[项目说明](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/README.md#L125-L130)明确 `attributionLogo` 可满足链接要求，仍需保留署名文字。

## 1. 同一笔成交经两个通道到达

Hummingbot 的 Hyperliquid 现货适配器在[主动查询](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/connector/exchange/hyperliquid/hyperliquid_exchange.py#L521-L549)中按交易所订单号 `oid` 找单，在[实时推送](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/connector/exchange/hyperliquid/hyperliquid_exchange.py#L591-L632)中按客户订单号 `cloid` 找单并检查市场。两条路径都把成交号 `tid`、数量、价格、费用及币种交给订单跟踪器。[单笔订单内部](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/core/data_type/in_flight_order.py#L353-L371)在累加前跳过已见成交号。两个订单号同时不匹配才会触发该处的身份拒绝条件。

NautilusTrader 的[订单模型](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/model/orders/base.pyx#L1109-L1123)比较成交号、方向、价格和数量。[实盘对账](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L3418-L3437)遇到相同成交号还会[比较手续费及币种、流动性方向和时间](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L2259-L2277)，发现差异时[告警并保留缓存](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L3474-L3483)。

**建议**在 SQLite 对 `(网络, 实际账户, 市场, oid, tid)` 建唯一约束。先核对订单归属和字段对应，再比较规范化的逐笔事实。相同内容重复到达时直接返回已有结果。同号异费、两个订单号互相矛盾或关键字段缺失时保留两份证据，冻结受影响的配对。成交、手续费、净库存和配对义务在同一事务内更新。重启后仍靠账本去重，缓存只加速查询。

**反例**是同毫秒同价同量的两次部分成交。按时间和价格去重会漏一笔。反过来，把查询和推送的来源写入唯一键，会把同一笔记两次。Hummingbot [网格反手数量](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/strategy_v2/executors/grid_executor/grid_executor.py#L447-L475)在费用币种为基础币且打开扣费选项时才减费。本项目按每笔实际扣币计算，不能用配置开关放大可卖量。按[原算例](research.md)，买入 0.13 HYPE 后净得 0.129948，能挂的 0.12 乘以 81.88 仅为 9.8256 USDC，留在库存等合并。

## 2. 超时、乱序与重连对账

| 上游实际分支 | HYPE Grid 采用与舍弃 |
|---|---|
| NautilusTrader [限制重复查询、检查事件积压并查询原单](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L723-L765)。达到重试上限且队列无积压时，[本地为已提交单生成拒绝、为待改或待撤单生成取消事件](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L767-L792) | 采用查原单、退避和积压检查。队列清空只能说明本机暂无待处理消息。重试耗尽仍保留占用、告警并查证，禁止据此补同一档 |
| Hummingbot [默认失联阈值为 3](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/connector/client_order_tracker.py#L32-L45)，[计数超过阈值才将未终结订单标为失败并转入失联表](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/connector/client_order_tracker.py#L230-L249)。[网格执行器](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/strategy_v2/executors/grid_executor/grid_executor.py#L786-L824)处理匹配的撤销或失败事件时重置对应档位的订单 | 分开保存订单归属、在簿状态和资金占用。档位重置不能抹掉已成交的批次，也不能证明原单不再成交 |
| Hummingbot 收到 `FILLED` 且本地尚未完成时[最多等 5 秒](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/connector/client_order_tracker.py#L32-L36)，[超时告警后继续处理状态](https://github.com/hummingbot/hummingbot/blob/3351adad0a09f6a57a202219d3e52fe794672421/hummingbot/connector/client_order_tracker.py#L276-L293)。NautilusTrader 对通过检查的成交[先应用，再检查时间倒序](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L3378-L3398) | 分别展示「交易所已成交」和「明细待核」。迟来的真实成交仍核账。旧的在簿通知不能重开已确认终态，矛盾时再查询。补到的历史信号不触发过期挂单 |
| NautilusTrader [分开返回缺失成交和查询错误](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L1204-L1235)。当报告累计量较大时，[已关闭单跳过推算，未关闭单可生成推算成交](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L3195-L3227)，[早于推算时点的明细可能被跳过](https://github.com/nautechsystems/nautilus_trader/blob/27a8e54e7ac3c57d6cbf8891f0283dfbaee97317/nautilus_trader/live/execution_engine.py#L3405-L3416) | 保留查询成功与覆盖范围两个判断。累计差额可提示风险，不能还原各笔费用和成本，禁止直接生成可卖批次。已关闭单也要查清差额 |

**建议的恢复顺序**

1. 暂停受影响的新增订单，先接收并保存实时回报。按上次连续核清的位置向前重叠查询，逐单核实 `cloid ↔ oid`，比对挂单、成交和账户余额。未能对应的外部订单只计账户风险。
2. 按[接口限制](research.md)拆分触顶的时间段。同毫秒仍截断、历史超出保留范围或查询失败时记录缺口。即使收到了更新的推送，也不把连续核清位置越过缺口。
3. 将多次查询期间到达的回报按相同规则合并。若余额或挂单在查询间变化，重查受影响部分。逐单核对累计量与逐笔合计，按币种核对手续费和账户变化。确认撤销且成交已齐，才释放未成交余量。授权、风险和用户运行意图仍允许时，按最新目标重新规划。

## 3. 历史网格如何回看

vn.py 把[逐笔成交和委托状态分表展示](https://github.com/vnpy/vnpy/blob/799f1db7b46e9d71e1362927a0af9eab00c62ae4/vnpy/trader/ui/widget.py#L507-L540)。[批量历史按时间排序并重建索引，单根新时间直接取末尾索引](https://github.com/vnpy/vnpy/blob/799f1db7b46e9d71e1362927a0af9eab00c62ae4/vnpy/chart/manager.py#L29-L64)。[历史加载后移到右端，实时更新仅在接近右端时跟随](https://github.com/vnpy/vnpy/blob/799f1db7b46e9d71e1362927a0af9eab00c62ae4/vnpy/chart/widget.py#L167-L194)。

**建议**给每条记录保存交易所事件毫秒、本机接收毫秒和账本提交序号。点事件时，从最近且不晚于该序号的快照重放到该笔，画出当时的计划、在簿、待确认和保护状态。补到的旧成交按发生时间标在图上，详情另列入账时间。回看更早的决策时隐藏当时未知的明细，保留「待核」提示。实时区继续显示当前风险，用户点「回到最新」才移动历史视窗。

**反例**是已有 10:00 与 11:00 两根 K 线，之后补到 10:30。把中间缺口当作新尾部会错序。Lightweight Charts [普通更新拒绝早于尾部的点，历史更新拒绝时间轴上不存在的点，启用数据合并时也拒绝历史更新](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/src/model/data-layer.ts#L247-L271)。因此实时尾部走[增量路径](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/src/model/data-layer.ts#L288-L313)，中间补缺时合并、校验、排序后整体替换所载窗口，以时间恢复选中点和视窗，避免复用漂移的数组下标。

## 4. 哪些更新可以合并

- vn.py [单根更新只使对应图片失效](https://github.com/vnpy/vnpy/blob/799f1db7b46e9d71e1362927a0af9eab00c62ae4/vnpy/chart/item.py#L82-L106)，[按可见区域绘制并复用单根图片](https://github.com/vnpy/vnpy/blob/799f1db7b46e9d71e1362927a0af9eab00c62ae4/vnpy/chart/item.py#L127-L165)。浏览器可借鉴按窗口取数和局部更新，无需额外持有全历史图片。
- Lightweight Charts [合并重绘请求并安排动画帧](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/src/gui/chart-widget.ts#L715-L731)。[标记数据失效后先遍历传入的全部标记，再对可见范围布局](https://github.com/tradingview/lightweight-charts/blob/09f8159f48e7ce48472c8f15a8d99c7d5240fd74/src/plugins/series-markers/pane-view.ts#L205-L257)。即使屏幕只露出几十根，每条推送重送全部历史标记仍有全量处理成本。建议只给视窗和相邻页传标记，同根密集成交显示笔数，展开后按序号查逐笔。
- Rust 执行器逐笔提交交易事实。只读客户端可以合并同帧报价和绘图请求，慢客户端断流后按序号补取或重取快照。盘中风控独立处理原始盘口，不能因页面合帧漏掉急跌。

### 待跑的故障回放与性能对照

| 构造输入 | 预期结果 |
|---|---|
| 同单两笔不同 `tid` 同毫秒成交，重连重复第一笔，重启再投递两笔 | 账本恰好两笔，费用和库存各计一次。再改第一笔的费用币种，应隔离冲突，库存不增加 |
| 买单 1.00 HYPE 撤单超时，先报已撤且累计成交 0.40，本地只见 0.25，后到 0.15，再到旧在簿消息 | 差额 0.15 未核清前不补单。核清后按实际费用记入买入批次，只释放对应 0.60 的未成交占用，旧消息不重开订单 |
| 复盘停在 10:00，补入 10:30，收到 11:00 后才补报的早期成交 | 视窗不跳到最新，时间顺序正确。补报前后的快照分别显示当时已知状态 |
| 固定机器、同一回放和两个客户端，对照全历史刷新与视窗增量，再加入十倍行情与慢客户端 | 比较浏览器每帧耗时 P99、堆峰值、传输字节，以及引擎内存与保护耗时。核对账本一致、零漏记。引擎本机保护 P99 低于 10 ms 是目标，终点为撤单意图落盘且入队，交易所确认另计 |

## 5. 复核记录

在 `hype-grid/` 下用 PowerShell 7、`gh` 和 Python 复核。采集时用 `gh api repos/<owner>/<repo>/releases/latest` 取标签，再查 `commits/<tag>` 和 `git/trees/<sha>?recursive=1`。用 `contents` 的原始响应缓存文本，逐个比对 Git blob。以下命令直接使用文内固定提交，读取本地缓存，缺文件时只在内存中获取公开原文。每组按相对路径排序，对「路径 UTF-8 字节、零字节、文件 SHA-256 原始摘要」连续计算 SHA-256。

```powershell
$ErrorActionPreference = 'Stop'
@'
from pathlib import Path
import hashlib, re, subprocess
text = Path('docs/source-audit.md').read_text(encoding='utf-8')
refs = re.findall(r'https://github\.com/([^/]+/[^/]+)/blob/([a-f0-9]{40})/([^#)]+)#L(\d+)-L(\d+)', text)
assert len(refs) == text.split('```powershell')[0].count('](https://github.com/')
files = {}
for repo, rev, path, lo, hi in refs:
    group = files.setdefault((repo, rev), {})
    if path not in group:
        p = Path('.research-cache/upstream', repo, rev, path)
        group[path] = p.read_bytes() if p.exists() else subprocess.check_output([
            'gh','api',f'repos/{repo}/contents/{path}?ref={rev}','-H','Accept: application/vnd.github.raw+json'])
    assert 1 <= int(lo) <= int(hi) <= len(group[path].decode('utf-8').splitlines()), path
assert len(files) == 4 and sum(map(len, files.values())) == 19
for (repo, rev), group in files.items():
    h = hashlib.sha256()
    for path, b in sorted(group.items()):
        h.update(path.encode() + b'\0' + hashlib.sha256(b).digest())
    assert h.hexdigest() in text, repo
    print(repo, rev, len(group), h.hexdigest())
print('line ranges:', len(refs))
'@ | python -B -
if ($LASTEXITCODE -ne 0) { throw 'Source verification failed' }
```

| 缓存分组 | 文件数 | SHA-256 |
|---|---:|---|
| `nautechsystems/nautilus_trader` | 3 | `be9bb6caa2d2176a97da051edd29399a5cbc9df8a16a623631537e1a98def3cd` |
| `hummingbot/hummingbot` | 5 | `9a52d18536531ef75c042645f707c4c3b466056fa3c31243824452a1c48ad5c3` |
| `vnpy/vnpy` | 5 | `afb0ccf74dc381c62b10eba272868588532d56bac02517ef6f7675296bbef262` |
| `tradingview/lightweight-charts` | 6 | `139e24578dee1d49cb70555afc9f82ba15619d7d384d50788ab49ce568640d3b` |
