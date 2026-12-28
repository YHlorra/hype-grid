# 资金与风险分支覆盖率

2026-12-28 在 Windows x64 上实测，基线报告生成于 19:49:17，完整报告生成于 19:49:27（UTC+8）。四个模块的分支覆盖率均达到 95% 门槛，合计 **486/498（97.59%）**。基线共 23 项，包括 14 项库测试和 9 项[资金测试](funds-tests.md)，其中一项验证 10,000 组随机序列。完整测量另含 [16 项边界测试](../tests/boundaries.rs)和 [8 项手续费与库存测试](../tests/fee_guard.rs)，共 47 项。

| 源文件 | 基线分支 | 完整分支 | 完整行覆盖 |
|---|---:|---:|---:|
| [ledger.rs](../src/ledger.rs) | 175/272（64.34%） | 266/272（97.79%） | 579/586（98.81%） |
| [planner.rs](../src/planner.rs) | 55/102（53.92%） | 99/102（97.06%） | 186/187（99.47%） |
| [crash.rs](../src/crash.rs) | 31/46（67.39%） | 44/46（95.65%） | 152/153（99.35%） |
| [authority.rs](../src/authority.rs) | 71/78（91.03%） | 77/78（98.72%） | 362/377（96.02%） |
| 合计 | 332/498（66.67%） | 486/498（97.59%） | 1279/1303（98.16%） |

基线行覆盖为 1223/1303（93.86%）。分支覆盖统计编译器记录的条件结果，已覆盖数为 LLVM 的 `Branches` 减去 `Missed Branches`，合计按分支数加权。只统计上表四个源文件在 `--no-default-features` 下编译的代码，含文件内的单元测试。外部测试可触发这些分支，测试文件本身、其他模块和依赖不计入分母。测试使用内存中的合成数据，未启用 `app`，未验证数据库、网络、签名或真实交易。

## 复跑

在 `hype-grid/` 使用 PowerShell 7.4 以上版本、Windows `tar.exe`、已安装的 `nightly-2025-10-01-x86_64-pc-windows-msvc` 和已缓存的 Cargo 依赖，依次执行以下命令。

```powershell
pwsh -NoProfile -File tools/coverage.ps1 -Baseline
pwsh -NoProfile -File tools/coverage.ps1
rustfmt --edition 2024 --check tests/boundaries.rs tests/fee_guard.rs
```

[脚本](../tools/coverage.ps1)在本地缺少压缩包时从 [Rust 官方源](https://static.rust-lang.org/dist/2025-10-01/llvm-tools-nightly-x86_64-pc-windows-msvc.tar.xz) 下载到 `target/coverage-tools/`。每次解包前用脚本中固定的 `llvm-tools-preview` 发布摘要校验 SHA-256，预期值为 `821bac6eaa733a41889d621355bdfcfb2dbce1ac6a02f5467b45ea06f7ae3f08`。仅解出 `llvm-cov.exe` 和 `llvm-profdata.exe`。

构建参数为 `--locked --offline --target-dir target/coverage -j 1 --no-default-features --lib --test funds --no-run --message-format=json-render-diagnostics`，完整测量追加 `--test boundaries --test fee_guard`。编译器使用 `-C instrument-coverage -Z coverage-options=branch`。脚本从本次 Cargo 输出取得测试程序，逐个单线程运行，构建限时 180 秒，每个测试程序限时 60 秒。`llvm-profdata merge` 仅合并本轮数据。`llvm-cov report` 输出表格，`llvm-cov export` 保留分支明细。两种模式遇到测试失败或缺少分支数据都会报错。完整测量还会检查每个文件的原始计数，任一低于 95% 即失败。

每次运行打印 `target/coverage/<运行编号>/`。复核时查看同一目录的 `report.txt` 和 `coverage.json`，后续编译可能替换 `debug/deps/` 中的测试程序。本次产物的 SHA-256 如下。

| 模式 | 运行编号 | 文件 | SHA-256 |
|---|---|---|---|
| 基线 | `7426ade09f4f44ab99117beca454091a` | `report.txt` | `9BBDFD43C1B6CA17239E9077B8D909CA5385FFE9424659AE7FD971D13E1818FE` |
| 基线 | `7426ade09f4f44ab99117beca454091a` | `coverage.json` | `094D3F89074E08C19B144C44DA4E2DDC51C8A9D0932A4F1030EF6AB375802701` |
| 完整 | `792afb66615944c2bf002fe90f0dc411` | `report.txt` | `E87A28E6F98962EC404D9B3B6102773FD5B71CD706F68BBFDA2BE721F8E12828` |
| 完整 | `792afb66615944c2bf002fe90f0dc411` | `coverage.json` | `C625F6B611CCC1A9902D93AB1C28C0D8EE17D4FC3CBDA89B506B92311FEF6C69` |

## 剩余 12 个分支

- `ledger.rs` 有 6 个。第 446、447 行检查卖出后持仓低于底仓或买单成本超过账本现金。第 552 行检查本地订单编号重复，第 619 行检查 `Unknown` 订单已有不同的交易所编号。第 760、768 行检查卖出时单个批次数量不足或扣完分配批次后仍有余量待扣。
- `planner.rs` 有 3 个。第 176 行未出现有待配对卖量却没有成本批次的情况。第 192、193 行未出现配对买价不低于中价或卖价不高于中价的情况。
- `crash.rs` 有 2 个。第 67 行的小时缺口在送入 `Model` 时已被拦截。第 179 行未出现已对账且具备恢复收盘证据、盘口时间仍不晚于触发时间的情况。
- `authority.rs` 有 1 个。`Binding::new` 的库测试实例覆盖 13/14，外部测试实例覆盖 8/14。第 68 行的 `expires_ms <= cleanup_ms` 在库测试中未取真，[边界测试](../tests/boundaries.rs#L907)触发了两者相等的情况。按 LLVM 文件汇总保留这 1 个缺口，未手工合并同坐标的结果。
