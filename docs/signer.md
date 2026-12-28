# HYPE Grid 一次性签名桥

[bridge.py](../signer/bridge.py) 默认关闭。仓库不带授权文件和凭据。脚本每次只处理一条请求，不提交交易，不启动服务。仅支持独立代理代表实际主账户交易。主账户本身、子账户、金库、多签和无法确认到期时间的代理均不在支持范围内。

## Rust 调用约定

启用 Cargo 的 `app` 功能后，[Signer](../src/bridge.rs) 接受受信任的 Python 解释器和脚本的绝对路径。`Signer::new(python, bridge, agent, account)` 的最后两个参数依次为代理地址、实际主账户地址。构造时只检查文件路径和地址，不发请求。两个地址必须不同。

调用方先核对当前 `Binding` 与运行授权一致，确保配置摘要覆盖代理身份和风险限额，再持久化意图和 `nonce`。`signer.sign(&binding, &pending).await` 返回 `Result<Vec<u8>, SignError>`。Rust 按小写主账户计算 SHA-256 并与 `binding.account_sha256()` 比对，检查网络对应的资产、挂单 `cloid` 和截止时间。挂单截止时间必须早于清理窗口，撤单截止时间必须早于授权到期。成功后再次核对授权、盘口和时效，交给同一网络和主账户的 `AccountClient::submit`，直接使用返回的字节。错误不含底层异常或报文。

Rust 将 `-I`、`-B` 和脚本路径作为独立参数传入 `Command`。以下为部署路径示例。

| 平台 | 可执行文件 | 固定参数，依次传入 |
|---|---|---|
| Windows | `C:\HypeGridSigner\.venv\Scripts\python.exe` | `-I`、`-B`、`C:\HypeGridSigner\bridge.py` |
| Unix | `/opt/hype-grid-signer/.venv/bin/python` | `-I`、`-B`、`/opt/hype-grid-signer/bridge.py` |

脚本扩展名须为 `.py`。Windows 仅接受盘符绝对路径和 `.exe` 解释器。子进程工作目录为脚本所在目录，启动时清空继承环境。Windows 仅保留 `SystemRoot`。Linux 只转交符合 `unix:path=/run/user/<数字 UID>/bus` 格式的 `DBUS_SESSION_BUS_ADDRESS`，需使用可信用户的本地 Secret Service 会话。禁止从网页、环境、参数或输入报文传递密钥、凭据路径或授权配置。

1. 向 stdin 写一行 UTF-8 JSON，含末尾 LF 共不超过 4096 字节，随即**关闭 stdin**。脚本等到 EOF 才处理，拒绝多行、重复键、未知字段和浮点数。
2. 外层恰有 `network`、`account`、`signer`、`nonce`、`expiresAfter`、`grantDeadline`、`action` 七个字段。网络限 `mainnet`、`testnet`。两个地址均为 `0x` 加 40 位十六进制，非零且不同。时间为 UTC 整数毫秒。`nonce` 最多领先本机 1 秒，`expiresAfter` 须晚于当前时间和 `nonce`，距两者均不得超过 30 秒。`grantDeadline` 取自 `binding.terms().expires_ms`，仅供签名器校验，不写入交易所报文。
3. 按 [market.rs](../src/market.rs) 的结构直接序列化 `action`。挂单字段依次为 `type, orders, grouping`，唯一订单依次为 `a, b, p, s, r, t, c`。撤单依次为 `type, cancels`，唯一撤单依次为 `a, o`。不要经会排序的 JSON 映射中转。签名后原样使用相同动作、`nonce` 和 `expiresAfter`，省略 `vaultAddress`。
4. 只接受退出码 0 且 stdout 为单行 JSON，恰有 `r`、`s`、`v`。前两项为 `0x` 加 64 位小写十六进制，`v` 为整数 27 或 28。脚本拒绝时退出码 1，无输出。Rust 丢弃 stderr，stdout 含换行最多 256 字节。执行器给出的 `pending.deadline` 最多距预留时刻 9 秒，签名桥拒绝超过 `nonce + 9000` 的截止时间。Rust 将签名超时设为 5 秒与剩余时间减 2 秒的较小值。签名前后剩余时间都须大于 2 秒，给复查和发单留出时间。签名桥不延长 `expiresAfter`。超时、取消或过量输出会丢弃子进程句柄，由 Tokio 的 `kill_on_drop` 请求终止直接子进程。失败一律停发，不记录原报文、账户或签名。

挂单可能在请求过期后继续留在订单簿上。**新挂单要求本机 `grant.json` 与交易所代理的 `validUntil` 均不早于 `grantDeadline`**，以便覆盖整个清理窗口。任一方提前到期，即使还能提交当前请求，也拒绝新挂单。撤单保留清理能力，无须覆盖剩余授权期。两种操作都要求 `expiresAfter` 严格早于 `grantDeadline` 和双方的 `validUntil`。这些检查复用现有授权数据，不增加查询次数。

## 本机授权与凭据

仅在已获账户和用途授权后部署。在受保护的独立目录中部署脚本，使用专用 Python 3.12 虚拟环境安装 [requirements.txt](../signer/requirements.txt)。解释器、依赖、脚本、授权文件及其父目录均须防止非授权写入。进程隔离不能防御同一 OS 用户下的恶意程序。需要强隔离时，使用独立 OS 身份及受限启动器，让 Rust 身份无权读取签名器凭据、修改授权或替换代码。

脚本只读其真实路径同目录下的 `grant.json`，UTF-8，最多 4096 字节。以下模板无效且关闭，地址和期限须由部署者在本机设置。不要提交本机文件。禁用时先停发，在本机原子替换为 `enabled=false` 的配置。撤销授权不会自动撤销在簿订单。

```json
{
  "enabled": false,
  "network": "testnet",
  "account": "<实际主账户地址>",
  "signer": "<独立代理地址>",
  "validUntil": 0,
  "actions": [],
  "minPrice": "<最低价>",
  "maxPrice": "<最高价>",
  "maxOrderHype": "<单笔数量上限>",
  "maxOrderUsdc": "<单笔名义额上限>"
}
```

- `enabled` 必须为布尔值 `true`。`validUntil` 为 UTC 截止毫秒。`actions` 仅允许 `buy`、`sell`、`cancel` 的无重复子集。买单必须同时具备 `buy` 和 `cancel`，卖单必须同时具备 `sell` 和 `cancel`。只授予 `cancel` 可以清理归属订单。四项额度均为正十进制字符串，整数部分最多 10 位，价格、数量、名义额分别最多 3、2、5 位小数。价格区间和两个单笔上限均含边界。
- [HYPE/USDC 规则](protocol.md)固定主网资产号 `10107`、测试网 `11035`。下单限单笔 `Alo`、`grouping=na`、`r=false` 和非零 128 位 `cloid`。价格和数量须去尾零，非整数价格最多 5 位有效数字。单笔至少 10.50 USDC。撤单只允许对应资产和非零 `u64` 订单号。
- 本机授权通过后，脚本每次向所选网络的官方 `/info` 发三次只读查询。两次 [userRole](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint) 要求主账户为 `user`、代理为 `agent` 且 `data.user` 匹配主账户。[extraAgents](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/4e436273ab1bec32ca9cd78918f203daaf4fc0a5/hyperliquid/info.py#L744-L761) 必须唯一匹配代理并给出有效 `validUntil`。未列出的代理会被拒绝。三次查询并发执行，最多三个工作线程，每个请求独占一条 HTTPS 连接。使用系统默认信任链，强制验证证书和主机名，禁止重定向。每次套接字操作超时 2 秒，整组查询最多等待 3 秒，每条响应最多 16 KiB。任一路失败、超时或数据不符即拒绝，Rust 另计进程总时限及查询配额。授权查询与最终提交之间存在时间差，执行器须在发送前复查权限和时效。
- 只有上述校验通过才读取代理凭据。Windows 固定使用 Credential Manager，macOS 使用 Keychain，Linux 使用 Secret Service。通过本机受保护的凭据管理设施预置并解锁专用条目，服务名为 `hype-grid/<network>/<account>`，用户名为 `<signer>`，地址全部小写。秘密值仅限该代理的 `0x` 加 64 位十六进制私钥。脚本核对其派生地址。无通用后端选择、文件或明文回退。未解锁的 OS 存储可能要求交互，部署者须确认无人值守条件。

主账户地址不属于这类动作的签名字段，授权检查不能省略。Rust 负责签名人独占、持久化递增 `nonce`、动态市场身份、账户模式、累计预算、库存、盘口和撤单归属。仅凭 `a,o` 无法证明是策略订单。单笔限制不能替代[执行器风控](automation.md)。

## 依赖与复核

2026-12-28 核对 [PyPI 0.24.1](https://pypi.org/pypi/hyperliquid-python-sdk/0.24.1/json) 的纯 Python wheel，SHA-256 为 `72c23a7bec967f31d4091e120693199549bbadbe4197dd2716906bb407b99552`。包内 [签名函数](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/4e436273ab1bec32ca9cd78918f203daaf4fc0a5/hyperliquid/utils/signing.py#L240-L244)、[交易构造](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/4e436273ab1bec32ca9cd78918f203daaf4fc0a5/hyperliquid/exchange.py#L306-L324)、`info.py` 和 [MIT 许可](https://github.com/hyperliquid-dex/hyperliquid-python-sdk/blob/4e436273ab1bec32ca9cd78918f203daaf4fc0a5/LICENSE.md) 与标签 `0.24.1` 对应提交的文件逐字节一致。桥直接调用 `sign_l1_action`，第三个参数为 `None`，保留动作顺序并传入截止时间。SDK 返回的短十六进制值在输出时左补零。

[eth-account 0.13.7](https://pypi.org/pypi/eth-account/0.13.7/json) 和 [keyring 25.7.0](https://pypi.org/pypi/keyring/25.7.0/json) 也采用 MIT 许可。仓库仅引用依赖。分发包含依赖的副本时须保留版权和许可声明。直接依赖固定版本，传递依赖未锁定，打包前须按目标系统复核版本、摘要和许可。

从项目根目录运行 `cargo test --offline --locked --features app --lib bridge::tests`，用自造数据检查 Rust 请求与提交报文的字段顺序、地址和期限校验、输出解析。`python -I -B -S signer/test_bridge.py -v` 禁用第三方包，检查解析、授权判断和静默拒绝。两组检查均不签名，未验证真实账户响应、OS 凭据读取、签名结果、进程超时终止或交易所接受情况。
