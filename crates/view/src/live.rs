//! Encode only the public projection. Callers own transaction and cache lifetimes.
use crate::{Frame, SNAPSHOT_WINDOW, Summary};
use grid_engine::{
    authority::Intent, candle::Candle, execution::ExecutionState, ledger::Account, market::Network,
    signal::Model,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[derive(Serialize, Deserialize)]
pub struct Image {
    pub frame: Frame,
    pub candles: Vec<Candle>,
}

#[derive(Serialize, Deserialize)]
pub struct Record {
    pub summary: Summary,
    pub health: Value,
    pub anchor: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<Image>,
}

#[derive(Deserialize)]
pub struct Row {
    pub archive: Option<Record>,
}

#[derive(Clone, Copy, Default)]
pub struct Archive(Option<([u8; 32], u64)>);

impl Archive {
    /// Add only public data to this commit. The writer aborts on any commit error.
    pub fn encode<I, Q>(
        &mut self,
        mut status_row: Value,
        seq: u64,
        run: &ExecutionState<I, Q>,
        model: &Model,
        account: Option<&Account>,
        now: i64,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        let Some(signal) = model.signal() else {
            return Ok(serde_json::to_vec(&status_row)?);
        };
        let bar = model.history().back().ok_or("missing archive candle")?;
        let candles = model
            .history()
            .iter()
            .skip(model.history().len().saturating_sub(SNAPSHOT_WINDOW))
            .cloned()
            .collect();
        let ledger = &run.ledger;
        let v3 = ledger
            .range()
            .map(|g| g.display(signal.clone()))
            .transpose()?;
        let signal = v3.as_ref().unwrap_or(signal);
        let available = account.and_then(|a| ledger.available(a).ok());
        let reserve_gap = available.map(|a| {
            if ledger.carry_active() {
                (ledger.limits().reserve - ledger.carry_funded()).max(rust_decimal::Decimal::ZERO)
            } else {
                a.gap
            }
        });
        let pending = ledger.active().filter(|o| o.pending()).count();
        let intent = run.authority.intent();
        let status = match intent {
            Intent::Stopped => "已停止",
            Intent::Paused => "已暂停",
            _ if run.alarm.is_some() => "运行告警",
            _ if ledger.halted() => "急跌保护",
            _ if !run.withdrawals.is_empty() => "等待撤单确认",
            _ if pending != 0 || available.is_none() => "等待核账",
            _ if signal.side < 0 => "下跌保护",
            _ if signal.side > 0 => "上涨保护",
            _ if reserve_gap.is_some_and(|gap| gap > rust_decimal::Decimal::ZERO) => "专款不足",
            _ => "核账通过",
        };
        let alarm = run.alarm.as_deref().map(|code| match code {
            "CancelOnly(StaleMarket)" => "等待新鲜盘口，暂缓新增",
            "feed_offline" => "行情断线",
            "missing_history" | "history_conflict_or_gap" => "历史行情缺失或冲突",
            "book_time" => "盘口时间异常",
            "clock_retry" => "交易所时钟刷新延迟，暂缓新增",
            "clock_unavailable" => "交易所时钟不可用",
            "venue_unavailable" => "交易所暂不可用",
            "read_budget" => "等待核账请求额度，暂缓新增",
            "read_retry" => "核账请求延迟，暂缓新增",
            "account_evidence_missing" => "账户核账证据不完整",
            "order_evidence_missing" => "订单归属或终态未核实，等待交易所确认",
            "absence_unconfirmed" => "未决订单查证不完整，保留占用",
            "expired_unobserved" => "过期请求未发现交易影响，等待重新核账",
            "placement_cooldown" => "连续提交未获确认，暂缓新增",
            "fill_conflict" => "成交记录冲突",
            "account_not_balanced" => "账户与账本未核平",
            "not_sent_signer_or_recheck" => "发送前检查未通过",
            "not_sent_signer_budget" => "签名前请求额度不足，未发送",
            "not_sent_signer" => "签名环节未通过，未发送",
            "not_sent_account_read" => "签名后未取得有效账户快照，未发送",
            "not_sent_account_check" => "签名后余额、费率或挂单检查未通过，未发送",
            "not_sent_final_check" => "发送前最终检查未通过，未发送",
            "not_sent_interrupted" => "准备期间状态变化，未发送",
            "transport_preflight_rejected" => "提交前本地检查未通过，未发送",
            "address_limit" if v3.is_some() => "账户下单额度不足，暂缓新增",
            "address_limit" => "账户请求额度不足",
            "address_limit_unavailable" => "账户下单额度未核实，暂缓新增",
            "read_only_Expired" | "read_only_expired" => "授权到期，仅查账",
            "read_only_Revoked" | "read_only_revoked" => "授权已撤销，仅查账",
            "outcome_unknown" => "订单结果未知",
            "unknown_order_exhausted" => "订单仍未确认，继续定期查证",
            "rejected_recheck_book" => "订单被拒，等待复核盘口",
            "rejected_review" => "挂单被拒，已暂停，请核查余额和报价规则",
            "revoked_check_resting_orders" => "授权已撤销，请核实遗留挂单",
            _ => "执行异常，请查看本机状态",
        });
        let decision = if ledger.carry_active() {
            if ledger.carry_capital().is_none() {
                "Carry V3 交接中"
            } else if signal.rebuild {
                "Carry V3 区间重建"
            } else {
                "Carry V3"
            }
        } else if v3.is_some() {
            if signal.rebuild {
                "V3 区间重建"
            } else {
                "V3 自动区间"
            }
        } else if ledger.halted() {
            "急跌禁买"
        } else if signal.side != 0 {
            "方向保护"
        } else if signal.dip_release && ledger.released() {
            "专款释放"
        } else if signal.rebuild {
            "收盘重建信号"
        } else {
            "保持网格"
        };
        let reason = format!(
            "{} · {decision} · 未决 {} · 待撤 {}",
            alarm.unwrap_or(status),
            pending,
            run.withdrawals.len()
        );
        let next = if intent == Intent::Paused {
            "已手动暂停，不新增挂单".into()
        } else if intent == Intent::Stopped {
            "已停止运行，请以交易所终态为准".into()
        } else if !run.withdrawals.is_empty() {
            "等待撤单确认，以交易所终态为准".into()
        } else if run.alarm.is_some() {
            "等待告警解除与账户核平".into()
        } else if ledger.halted() {
            "等待完整小时线、盘口恢复与核账通过".into()
        } else if v3.is_some() {
            "V3 · 两根收盘价与 6 小时均价同向出界，距离上次建网至少 6 小时".into()
        } else if signal.side != 0 {
            format!(
                "慢趋势平静后，连续 2 次收回 {:.3} 内恢复（已收回 {} 次）",
                signal.edge, signal.safe
            )
        } else {
            format!(
                "整点中心越过 {:.3} – {:.3} 或步距变动 ≥ {}% 触发调网",
                signal.center * (1. - signal.step),
                signal.center * (1. + signal.step),
                grid_engine::signal::STEP_RESET * 100.
            )
        };
        let mut summary = Summary::new(0, signal, ledger, reason);
        summary.status = Some(status.into());
        let network = match run.authority.binding().network() {
            Network::Mainnet => "主网",
            Network::Testnet => "测试网",
        };
        // Ledger keys are not chronological. Never emit the exchange IDs used for tie breaking.
        let mut fills = ledger
            .fills_from(i64::MIN)
            .rev()
            .filter(|f| f.time <= now)
            .take(SNAPSHOT_WINDOW)
            .map(crate::fill)
            .collect::<Vec<_>>();
        fills.reverse();
        let frame = Frame {
            summary,
            signal: signal.clone(),
            bar: bar.clone(),
            status: status.into(),
            next,
            market: format!("{} · {network}", signal.market),
            funds: crate::funds(ledger, signal.close, available),
            orders: crate::orders(ledger, Some((0, &run.withdrawals))),
            fills,
            crash: run.circuit.active.map(crate::crash_label),
            mode: "live".into(),
        };
        let health = json!({
            "strategy":run.authority.binding().strategy_version(),
            "policy":ledger.carry_policy(),
            "breakout":ledger.breakout_active(),
            "rangeUnit":ledger.carry_capital().map(|c|c.unit),
            "observedAt": now, "lastSync": (run.last_sync > 0).then_some(run.last_sync),
            "verified": available.is_some(), "pending": pending, "withdrawals": run.withdrawals.len(),
            "intent": intent, "alarm": alarm, "window": SNAPSHOT_WINDOW
        });
        // Only observations and health change on most audits. Reuse one immutable
        // image directly, never a chain of deltas. Restart always starts a new anchor.
        let mut summary = frame.summary.clone();
        summary.seq = seq;
        summary.observed_at = Some(now);
        let image = Image { frame, candles };
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &image)?;
        let digest: [u8; 32] = hash.finalize().into();
        let anchor = self
            .0
            .filter(|(prev, n)| *prev == digest && *n < seq)
            .map_or(seq, |(_, n)| n);
        status_row["archive"] = serde_json::to_value(Record {
            summary,
            health,
            anchor,
            image: (anchor == seq).then_some(image),
        })?;
        let bytes = serde_json::to_vec(&status_row)?;
        self.0 = Some((digest, anchor));
        Ok(bytes)
    }
}
