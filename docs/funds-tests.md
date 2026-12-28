# 离线资金测试

在 `hype-grid/` 执行 `cargo test --locked --offline --no-default-features --test funds -j 2`。仅使用内存中的合成交易事件和固定现货元数据。

## 随机序列与独立核算

`tests/funds.rs` 中 `ten_thousand_distinct_exchange_histories` 逐组初始化真实 `Ledger`，从 `0x4859_5045_2026_1228` 起连续取 10,000 个种子，每组单独初始化 SplitMix64。每组先准备并确认两买两卖，随机选单处理，改变限价、数量、成交拆分、成交时间、手续费和币种、撤单时点与终态到达次序。一个订单的两笔成交可同毫秒或逆序。终态可能先于部分或全部成交明细抵达。每笔明细再原样重放一次。用 `HashSet` 对完整的经济事件序列判重，键不含种子和订单编号。共 40,000 单、80,000 次首次入账、80,000 次重复回报，唯一性按整组判断。

`Journal` 用 `i64` 记账，单位为 10⁻¹⁰。起点为 480 USDC 和 3 HYPE，包括 120 USDC 专款和 1 HYPE 底仓。手工买单占用 20 USDC 和 0.25 HYPE 的买入空间，手工卖单占用 0.20 HYPE。每次准备、发送、撤单、终态或成交后，分别按所有剩余买单成交、所有剩余卖单成交核算。预留买单名义额的 1/2500 作费用，实收实付按逐笔带符号的费用扣对应币种。未核对的撤单余量继续占用。检查可用现金、库存、买入空间、锁定金额、专款缺口、成交数和配对义务数。期望值不从 `Ledger::available`、`simulated_account` 或生产取整函数推导。

## 定向故障

- `Range` 和 `Reclaim` 各与熔断同刻触发，检查旧信号不可重用、只撤归属买单、手工单不授予撤单权。另测撤单中全成后专款缺口与外部入金。
- 超时后在内存里序列化并恢复账本，先收到无法归属的成交，再补回执、撤单终态和晚到明细。核清前检查重发、重复准备和重新建网受阻，冲突或畸形回报不改账。
- 同毫秒成交按来源区分，收盘时刻的明细等下一根。三笔净量 0.129948 合并后只卖 0.38，留下 0.009844 HYPE。重建保留批次。另测跨批成本底线与 USDC 返佣。
- 共享账户已报告和未报告的订单占用应一致。额外现金和持币不增加授权，手工买单影响持仓上限。

仅覆盖公开账本与规划接口。超时和熔断由测试注入，未模拟网络、签名、磁盘故障、真实撮合或熔断指标计算。随机卖单费用使用 USDC，卖单扣 HYPE 由定向用例单独验证。

## 修复后复跑

发送前按最新决策时刻、权限方向、未决订单和占用重新检查。卖方的正 HYPE 费用按 FIFO 从所有未分配库存支出，不能动用本单剩余量或其他卖单的锁定批次。负费按净扣量结账，按毛成交量释放分配。原有两条失败断言保持不变，复跑同一命令得到 `9 passed; 0 failed`，含 10,000 组随机序列，耗时 1.72 秒。

## 2026-12-28 首轮复现

最小用例首次运行 `0 passed; 2 failed`，退出码 101。两个断言均保留。

- `queued_buy_cannot_spend_reinstated_reserve` 在解除下跌保护后预备买入 5 HYPE，限价 80。重建恢复 120 USDC 专款后，旧单仍可转入 `Unknown`。按预算 480 和含费占用 400.16 算，专款缺 40.16 USDC。报错 `stale buy would consume 40.16 USDC of reserve`。
- `base_fee_on_sell_uses_available_inventory_above_protected_base` 从 1 HYPE 底仓和 2 HYPE 可售批次起步，卖出 1 HYPE，另扣 0.0004 HYPE。剩余可售 0.9996，期望成交入账。实测 `left: Err(Funds)`，`right: Ok(true)`。

## 2026-12-28 离线验证记录

同一条 Cargo 命令依次运行最小复现、加入随机序列、加入四项定向故障、补齐共享账户与跨批成本。分别得到 `0 passed; 2 failed`、`1 passed; 2 failed`、`5 passed; 2 failed`、`7 passed; 2 failed`。最后一轮测试耗时 2.30 秒，Cargo 退出码 101，失败项均为上述两条。随机序列测试通过。`rustfmt --edition 2024 tests/funds.rs` 后执行 `rustfmt --edition 2024 --check tests/funds.rs` 通过。未跑 release。

`Get-FileHash -Algorithm SHA256 tests/funds.rs` 在此次验证时得到 `AA62B1D7AC48E3DDB922B5C5C54965541C8CA5E9AE663D95EBDDF4EFDD5BB53C`。
