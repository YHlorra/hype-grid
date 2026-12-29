# 本机运行与故障排查

## 免钱包体验

Windows x64 压缩包解压后运行 `hype-grid.exe`。浏览器打开控制台给出的本机地址。运行目录需要写权限，默认数据保存在当前工作目录的 `runtime/`。换空目录可独立开局，原账本不会被删除。`demo`、`replay` 和 `paper` 的订单均为模拟，前两种不访问交易所。

| 现象 | 处理 |
|---|---|
| `Address already in use` | 用 `demo --port 0` 自动选端口，按新地址访问 |
| `Locked` | 检查是否已有进程持有该模拟账本。不要删除锁文件。并行模拟请换 `--data` |
| 首页是 API 文字或 `/embed` 返回 404 | 源码构建缺少内嵌 UI。按 [README](../README.zh-CN.md) 先构建前端，再加 `--features ui` |
| 点击早期 K 线没有决策 | 前 684 根为预热。通过下方决策表选择有序号的记录。历史锁定时点“回到最新” |
| `paper` 没有新决策 | 每 30 分钟收盘才推进，核对最后收盘 UTC 时间、行情断线提示及控制台。首次连接等待最多 45 秒，公开源不可用时可单独运行 `demo` |
| 回放报错 | 文件须为原始数组，每行含 `s,i,t,T,o,h,l,c,v,n`。使用区分大小写的解析器。`T+1` 是下一根的起点，缺根、冲突、形成中或错误市场会拒绝 |
| 数据库损坏、版本不符或写满 | 停进程，保全数据库及同名 WAL、SHM 文件。修复存储，使用可信的整套备份。不得删库重置真实订单归属 |

## 配置预览

`hype-grid.exe live preview examples/config.example.json` 只解析 Windows 示例，打印开账假设和授权摘要后退出。示例地址为占位值，期限已经过去，无法用于交易。Unix 构建需改成当地系统的绝对路径。这个预览不读账户，也不创建授权。

实盘适配属于实验功能。以下是供审计和独立部署使用的接口说明，**当前未通过真实交易验收**。单独的交易权限和资金风险评估必须早于任何实际启用。不要把密钥放在配置、终端参数、环境变量或浏览器里。

| 字段 | 含义 |
|---|---|
| `network` | `mainnet` 或 `testnet`，只支持对应的 HYPE/USDC 现货 |
| `account`、`agent` | 主账户与专用代理地址须非零且不同。支持 `userAbstraction=disabled` 和 `userAbstraction=unifiedAccount`。统一账户须无永续仓位、保证金占用或永续挂单。`frontendOpenOrders` 必须是数组，每项的 `coin` 须为以 `@` 开头或含 `/` 的现货交易对。`tokenToAvailableAfterMaintenance` 必须是非空的 `[token_id, amount_str]` 列表，所有金额须为非负精确十进制字符串，且必须恰有一项 token `0`（USDC），金额不低于现货 USDC 总额。若还交易 builder perp DEX，建议为网格另用专属的 `userAbstraction=disabled` 账户 |
| `python`、`bridge` | 专用解释器和受保护的签名脚本绝对路径。独立授权与凭据保存在签名端 |
| `limits.cash`、`reserve` | 策略开账 USDC 总额与其中的深跌专款。有效的企稳信号可释放专款。震荡建网时，若没有活动买单且普通资金不够一笔，最多借用专款挂一笔扣费后仍够卖出的最小买单。下跌、急跌和实盘重启时锁回专款，排队撤买 |
| `base`、`maximum` | 保护底仓至少 1 HYPE，持仓上限同时考虑手工单、未确认买单和潜在 HYPE 返佣 |
| `lower`、`upper` | 买卖共同遵守的 USDC 价格边界 |
| `fee`、`profit` | 十进制比例字符串。实盘费率预留至少 `0.0004`，实际 maker 绝对值超过预留即停。有手工挂单还核对 taker 费率。`profit` 为卖出批次的最低净收益目标 |
| `lots[]` | 每个可售开账批次有唯一的 `source`、UTC 毫秒 `time`、净数量 `qty` 和含费总成本 `cost`。底仓另计。没有可售批次时使用空数组，不从账户均价猜成本 |
| `terms` | `expires_ms` 为 UTC 绝对截止毫秒，`cleanup_ms` 为到期前停止新增的时长，至少 60000 毫秒。`allow_restart` 为布尔值。清理时间不足、断网或代理失权时仍可能遗留订单 |

## 授权与运行状态

1. 独立部署前先核实账户模式、现货冻结、批次凭证、代理有效期与本机权限。签名端按下方说明单独安装。同一代理不得用于其他程序。把配置放在本机受保护的 `live.json`，为可执行文件旁的 `live-state` 设置私有权限。禁止跨主机或跨独立目录复制运行。
2. `live approve CONFIG` 会在交互终端显示网络、地址尾号、授权摘要、边界、库存、未决单及到期时间。输入该次提示的准确确认短语会启动自动执行，可能产生真实订单。预演有效期不超过 10 分钟、下一收盘及授权到期时间，另受 60 秒校时样本有效期约束。过期需重新预演。签名器要求新单同时拥有撤单权，代理和独立本机许可均要覆盖完整运行授权。
3. `live restart CONFIG` 只使用已有检查点，要求批准过重启、绑定一致且未停止。启动后先核账。追加 `--monitor 0` 打开带认证的本机只读监控。不带该参数时没有监控网站。账户和代理各有文件锁，同机另占最多两个由身份摘要选出的回环端口作为互斥信号，端口不处理请求。端口冲突会拒绝启动。
4. 配置与签名身份、批次和资金范围绑定。主动续期需要重新交互授权，保留已有账本和请求编号。涉及预算、批次或身份的变更会拒绝复用旧库。当前没有在线资金迁移功能。

`live restart CONFIG --monitor 0 --headless` 可在无终端环境中重启。事先须通过 `live approve` 交互授权并允许重启。审批仍要求在终端手动输入确认短语。`--monitor 0` 可省略，启用时会自动选端口并提供本机只读监控。无终端模式下不会打印监控地址、用户名或密码文件路径，可从 `live-state/monitor.json` 查找连接信息。

运行期间请保持标准输入管道打开。程序丢弃所有输入，遇到 EOF 或读取错误时会等已发出的交易请求处理完毕再退出，清理 `monitor.json` 和本次的 `monitor-*.key`。退出本身保留 `Running` 意图，不撤销在簿订单。退出后挂单仍可能成交。

| 本机控制台输入 | 结果 |
|---|---|
| `status` | 查看 UTC 时间、行情年龄、最近核账时间、未决数、待撤数及策略资金 |
| `pause` | 保存暂停意图，禁止新增，在权限范围内撤策略单 |
| `resume` | 仅解除主动暂停，再次核账和检查行情后才可新增 |
| `stop` 或 `Ctrl+C` | 持久停止，尝试清理。主循环在清理 90 秒后检查是否仍有未决订单，网络等待可能延长退出时间。遗留单需要独立核对 |
| `revoke` | 撤销本地运行许可，停止签名。不会撤销交易所代理或替你清掉在簿单 |
| `accept-external USDC总额 HYPE总量` | 只用于人工已查明的账户外部变化。须已暂停、曾完成核账、无未决动作、无策略和该市场手工挂单。输入的两项总额须与下一次交易所核账完全匹配。只更新对账基准，策略现金与 FIFO 库存不变，仍须主动恢复 |

## 签名端的独立权限

只在获得对应账户和用途的授权后部署。签名器支持独立代理代表标准主账户，无法确认代理到期时间的账户、金库、子账户和多签不适用。专用 Python 3.12 环境按[依赖清单](../signer/requirements.txt)安装。限制对解释器、[脚本](../signer/bridge.py)、授权文件及父目录的写入。相同系统用户下的进程隔离无法防御恶意程序，强隔离需要独立系统身份和受限启动器。

签名端读取脚本真实路径旁的 `grant.json`，最大 4096 字节。以下是关闭状态的模板，不含凭据。

```json
{
  "enabled": false,
  "network": "testnet",
  "account": "<主账户地址>",
  "signer": "<独立代理地址>",
  "validUntil": 0,
  "actions": [],
  "minPrice": "<最低价>",
  "maxPrice": "<最高价>",
  "maxOrderHype": "<单笔数量上限>",
  "maxOrderUsdc": "<单笔名义额上限>"
}
```

- `actions` 取 `buy`、`sell`、`cancel` 的无重复子集。买卖必须同时授权撤单。新单要求本机 `validUntil` 和交易所代理到期时间均覆盖整个运行期。撤单仍须在各项权限有效期内完成。禁用时先停发，再原子替换为 `enabled=false` 的配置。已有订单需另行核对。
- 代理凭据留在 Windows Credential Manager、macOS Keychain 或 Linux Secret Service。服务名为 `hype-grid/<network>/<account>`，用户名为 `<signer>`，地址用小写。系统存储可能要求交互解锁。Linux 需要可信的用户 D-Bus 会话。不要通过命令行、页面、配置或日志传递私钥。
- 签名端先用 `userRole` 和 `extraAgents` 核实双方关系。执行器复核单笔 `Alo`、网络、期限、预算与归属，不能用全账户撤单清理手工单。授权查询和实际提交有时间差。断网、失权、暂停或停止后，在簿单仍可能成交。

## 监控与历史

- 启用监控后，`live-state/monitor.json` 提供模式、进程号、回环地址、密码文件名和启动时间（UTC 毫秒）。正常退出时自动清理。异常退出后应核对进程和地址，不能只凭文件存在判断服务在线。
- 实盘默认关闭 HTTP。监控使用上述回环地址，交互模式也会在终端显示连接提示。用户名为 `grid`，随机密码在本次 `live-state/monitor-*.key`。密码只在本机认证框输入，不放入 URL 或日志。退出时程序尝试清理，异常退出后可能残留。Windows 须事先限制目录 ACL，Unix 凭据文件权限为 `0600`。Basic 走明文回环 HTTP，禁止转发或公开暴露。
- 关闭浏览器不会停止引擎。推送、余额核实、成交及收盘时间要分开看。历史会持续占用磁盘，脱敏画面与私有账本共用数据库，不能公开数据库文件。停机期间不会补造盘中状态。[接口说明](api.md)列出回看规则。
- 只在程序正常退出、数据库不再变化的可信副本上执行 `python -B tools/history.py runtime/demo-Normal-v3.sqlite --through 48 --count 3`。工具只读摘要，发现同名 WAL、SHM 或回滚日志会拒绝打开。不要删除这些文件来绕过检查。

## 异常处置

- `feed_offline`、`clock_unavailable`、`book_time` 出现时暂停新增。先查系统时间和公开源可用性。超时不能证明订单已撤。超过 72 小时的启动恢复要求从交易所重新获取完整 685 根检查点窗口及其后所有缺失线。超出可查窗口或哈希不符时保留原账本，禁止跳过缺段。
- `account_evidence_missing`、`account_not_balanced` 或 `fill_conflict` 要核对订单状态、累计成交、逐笔费用、账户模式、手工订单和资产转移。无法解释的差额保持冻结。`accept-external` 不能解决缺失成交或批次成本。
- `rejected_review` 表示交易所明确拒绝新单，执行器保存暂停状态并排队清理归属挂单。核对最小额、精度、价格限制和余额后再决定是否恢复。`rejected_recheck_book` 仅用于只挂单报价会立即成交，重新核账和评估盘口后才能继续。
- `not_sent_signer_or_recheck` 或 `transport_preflight_rejected` 说明本地未进入提交。检查独立授权、代理有效期、限额和时钟。`outcome_unknown` 表示可能已经发送，保留最坏占用。收到全成交回执后也要等逐笔成交与费用核清才能结算。`unknown_order_exhausted` 后仍定时查证。禁止凭挂单列表消失推断拒单或手工复制同一笔交易。
- 告警保存在 SQLite 状态和本机控制台，监控仅显示脱敏摘要。当前没有外部通知服务。若控制台或磁盘异常，直接在交易所核实真实在簿单与代理状态。没有任何本地策略能保证断网时撤成。

## 本地检查与分发

首次构建后运行 `python -B tools/check.py`。加 `--browser` 需安装 Python Playwright 和对应的 Chromium。`--reference` 需要[指定的历史样本](run-log.md)。Windows 上的 `pwsh -File tools/coverage.ps1` 另需 `nightly-2025-10-01`，首次运行会下载并校验配套 LLVM 工具。

在 Windows x64 上依次运行 `npm --prefix web run build`、`cargo build --locked --release --features ui` 和 `python -B tools/package.py`，生成本地源码包、程序包和 SHA-256 清单。分发时保留 [MIT 许可证](../LICENSE)、[第三方声明](../THIRD_PARTY_NOTICES.txt)及图表上的 [TradingView 署名](https://www.tradingview.com/)。[许可检查](../tools/licenses.py)默认面向 `x86_64-pc-windows-msvc`，其他目标须单独复核。包内不含 Python 签名依赖，若另行分发，需独立锁定并审查传递依赖和许可。
