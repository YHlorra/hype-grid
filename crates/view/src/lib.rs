//! Only this projection crosses the read-only HTTP boundary.
pub mod live;
type ReadResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
use grid_engine::{
    candle::Candle,
    crash::Trigger,
    ledger::{Available, Fill, Ledger, Order, Phase, Purpose, Risk},
    market::Side,
    signal::{Reason, Signal, Stage},
    simulation::{Changes, Simulation},
};
use rust_decimal::Decimal as D;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const SNAPSHOT_WINDOW: usize = 160;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub seq: u64,
    pub time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    price: D,
    side: i8,
    stage: Stage,
    rebuild: bool,
    dip_release: bool,
    #[serde(default)]
    released: bool,
    #[serde(default)]
    halted: bool,
    reason: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Frame {
    pub summary: Summary,
    pub bar: Candle,
    pub signal: Signal,
    pub status: String,
    pub next: String,
    pub market: String,
    pub funds: Value,
    pub orders: Vec<Value>,
    pub fills: Vec<Value>,
    pub crash: Option<String>,
    pub mode: String,
}

impl Summary {
    pub fn new(seq: u64, s: &Signal, l: &Ledger, reason: String) -> Self {
        Self {
            seq,
            time: s.close_ms,
            observed_at: None,
            status: None,
            price: s.close,
            side: s.side,
            stage: s.stage,
            rebuild: s.rebuild,
            dip_release: s.dip_release,
            released: l.released(),
            halted: l.halted(),
            reason,
        }
    }
}

pub fn crash_label(trigger: Trigger) -> String {
    match trigger {
        Trigger::CrashProtect => "急跌熔断 · 禁止新买",
        Trigger::ExtremeDip => "极端下跌 · 禁止新买",
    }
    .to_owned()
}

pub fn funds(l: &Ledger, mark: D, available: Option<Available>) -> Value {
    let initial = l.limits();
    let excess = l.excess(mark);
    let equity = l.cash() + l.hype() * mark;
    let initial_eq = l.initial_equity_or(mark);
    let pnl = equity - initial_eq;
    let pnl_pct = if initial_eq > D::ZERO {
        pnl / initial_eq * D::from(100)
    } else {
        D::ZERO
    };
    let cost = l
        .lots()
        .iter()
        .map(|v| v.cost)
        .sum::<D>()
        .checked_div(l.hype() - initial.base)
        .unwrap_or_default();
    let mut value = json!({
        "cash": l.cash(), "freeCash": available.map(|a| a.cash),
        "hype": l.hype(), "freeHype": available.map(|a| a.hype),
        "lockedHype": available.map(|a| a.locked_hype),
        "base": initial.base, "reserve": if l.range().is_some(){D::ZERO}else{initial.reserve},
        "reserved": available.map(|a| (l.reserve() - a.gap).max(D::ZERO)),
        "gap": available.map(|a| a.gap), "cost": cost, "equity": equity,
        "initialEquity": initial_eq, "pnlUsdc": pnl, "pnlPct": pnl_pct,
        "excessUsdc": excess, "excessHype": excess / mark,
        "initialHype": l.initial_hype(), "initialCash": initial.cash, "released": l.released()
    });
    if l.carry_active() {
        let total = l.carry_funded();
        let frozen = l.carry_frozen();
        value["reserve"] = json!(initial.reserve);
        value["reserved"] = json!(available.map(|_| total - frozen));
        value["gap"] = json!(available.map(|_| (initial.reserve - total).max(D::ZERO)));
        value["dipFrozen"] = json!(frozen);
        value["parkedCash"] = json!(l.carry_capital().map(|c| c.parked));
        value["heldHype"] = json!(l.carry_capital().map(|c| c.held));
        value["lockedCash"] = json!(available.map(|a| a.locked_cash));
    }
    value
}

// HYPE/USDC on both supported networks uses szDecimals=2. The strategy grid
// caps fractional digits at three, and integers are always legal.
fn sell_floor(raw: D) -> Option<D> {
    grid_engine::market::round_price(Side::Sell, raw, 2).ok()
}

fn allocation(ledger: &Ledger, order: &Order) -> Option<Value> {
    if order.side != Side::Sell || order.lots.is_empty() {
        return None;
    }
    let mut inventory = ledger.lots().iter();
    let mut lots = Vec::with_capacity(order.lots.len());
    let mut qty = D::ZERO;
    let mut floor = D::ZERO;
    // Both lists are FIFO. Match only this order's remaining allocations.
    for part in &order.lots {
        let lot = inventory.find(|l| l.source == part.source)?;
        let cost = lot.cost.checked_div(lot.qty)?;
        qty += part.qty;
        floor = floor.max(lot.floor(ledger.limits()));
        lots.push(json!({"qty": part.qty.normalize(), "unitCost": cost.normalize()}));
    }
    let mut value = json!({
        "qty": qty.normalize(), "feeReserve": (qty - order.remaining()).normalize(),
        "lots": lots, "minPrice": if ledger.range().is_some(){ledger.limits().lower}else{sell_floor(floor)?}
    });
    if ledger.range().is_some() {
        value["minPriceBasis"] = json!("priceLimit");
    }
    Some(value)
}

pub fn orders(l: &Ledger, live: Option<(u64, &[String])>) -> Vec<Value> {
    let mut active = l.active().collect::<Vec<_>>();
    active.sort_by_key(|o| o.price);
    active
        .into_iter()
        .enumerate()
        .map(|(i, o)| {
            let (status, on_book) = match o.phase {
                Phase::Cancelling => ("撤单中", false),
                _ if live.is_some_and(|(_, pending)| pending.contains(&o.id)) => {
                    ("待撤 · 未确认", false)
                }
                Phase::Open => {
                    let (open, partial) = if live.is_some() {
                        ("挂单中", "部分成交")
                    } else {
                        ("模拟挂单中", "模拟部分成交")
                    };
                    (if o.filled > D::ZERO { partial } else { open }, true)
                }
                Phase::Prepared => ("待发", false),
                _ => ("待核实", false),
            };
            let purpose = match o.quote_purpose() {
                grid_engine::ledger::QuotePurpose::Classic(Purpose::Grid) => "动态网格",
                grid_engine::ledger::QuotePurpose::Range { .. } => "自动区间 V3",
                grid_engine::ledger::QuotePurpose::Carry { .. } => "Carry V3",
                grid_engine::ledger::QuotePurpose::Classic(Purpose::Support) => "储备支撑",
                grid_engine::ledger::QuotePurpose::Classic(Purpose::Pair) => "成交配对",
                grid_engine::ledger::QuotePurpose::Classic(Purpose::Remainder) => "余量补挂",
            };
            let id = live.map_or_else(|| o.id.clone(), |(seq, _)| format!("#{seq}-{}", i + 1));
            let mut row = json!({
                "id": id, "side": o.side, "price": o.price, "qty": o.remaining(),
                "purpose": purpose, "status": status, "onBook": on_book, "created": o.created
            });
            if live.is_some() {
                row["key"] = json!(format!("{:x}", Sha256::digest(o.id.as_bytes())));
            }
            if let Some(details) = allocation(l, o) {
                row["allocation"] = details;
            }
            row
        })
        .collect()
}

pub fn fill(f: &Fill) -> Value {
    json!({"time":f.time,"side":f.side,"price":f.price,"qty":f.qty,"fee":f.fee,"token":f.token})
}

impl Frame {
    pub fn as_snapshot(
        &self,
        candles: impl Serialize,
        fills: impl Serialize,
        timeline: impl Serialize,
    ) -> Value {
        json!({
            "seq": self.summary.seq, "mode": self.mode, "status": self.status,
            "reason": self.summary.reason, "next": self.next, "market": self.market,
            "signal": self.signal, "candles": candles, "funds": self.funds,
            "orders": self.orders, "fills": fills, "timeline": timeline, "crash": self.crash
        })
    }

    pub fn project(
        engine: &Simulation,
        change: &Changes,
        seq: u64,
        label: &str,
    ) -> Result<Self, Risk> {
        let l = &engine.paper.ledger;
        let a = l.available(&l.simulated_account())?;
        let s = engine.model.signal().ok_or(Risk::Facts)?;
        let bar = engine.model.history().back().ok_or(Risk::Facts)?.clone();
        let crash = engine.paper.circuit.active.map(crash_label);
        let status = if crash.is_some() {
            "急跌保护"
        } else if s.side < 0 {
            "下跌保护"
        } else if s.side > 0 {
            "上涨保护"
        } else if a.gap > D::ZERO {
            "专款不足"
        } else if s.rebuild {
            "重建网格"
        } else {
            "区间挂单"
        };
        let text = if crash.is_some() {
            if s.dip_release {
                "本次释放被熔断拦截，专款继续冻结"
            } else {
                "已撤策略买单，保留可用专款与原有卖单"
            }
        } else if s.side < 0 {
            if s.stage == Stage::Watch {
                "跌势减弱，观察收复，暂停买入"
            } else {
                "下行趋势确认，暂停买入，保留已有卖单"
            }
        } else if s.side > 0 {
            if s.stage == Stage::Watch {
                "涨势减弱，观察回落，暂停卖出"
            } else {
                "上行趋势确认，暂停卖出，保留已有买单"
            }
        } else if a.gap > D::ZERO {
            "现金不足以恢复专款，停止新增买单"
        } else if s.dip_release && l.released() {
            "下跌保护解除，释放专款并按新中心重建"
        } else if change.recovered {
            "完整小时线与盘口恢复，重新布网"
        } else if matches!(s.reason, Reason::Range | Reason::Reclaim) {
            "方向保护解除，按当前波动重建"
        } else if s.rebuild {
            if seq == 1 {
                "预热完成，按小时波动建立网格"
            } else {
                "中心、步距或慢趋势达到重建条件"
            }
        } else if change.paired > 0 {
            "按净成交量和批次成本挂出配对单"
        } else if change.fills > 0 {
            "按限价记入模拟成交，保留不足一单的尾差"
        } else {
            "中心和步距未越界，维持当前网格"
        };
        let mut reason = text.to_owned();
        if change.placed + change.cancelled + change.fills > 0 {
            reason.push_str(&format!(
                " · 挂 {} 撤 {} 成 {}",
                change.placed, change.cancelled, change.fills
            ));
        }
        let next = if crash.is_some() {
            "等待后续完整小时线、盘口和对账全部通过".into()
        } else if s.side != 0 && !s.established {
            "等待连续两个平静小时，再首次建网".into()
        } else if s.side != 0 {
            format!(
                "慢趋势平静后，连续两次收回 {:.3} 内或形成箱体 · 已收回 {} 次",
                s.edge, s.safe
            )
        } else {
            format!(
                "整点中心越过 {:.3} 或 {:.3}，或步距变化 ≥ {}%",
                s.center * (1. - s.step),
                s.center * (1. + s.step),
                grid_engine::signal::STEP_RESET * 100.
            )
        };
        let summary = Summary::new(seq, s, l, reason);
        let funds = funds(l, s.close, Some(a));
        let orders = orders(l, None);
        let fills = l
            .fills()
            .filter(|f| f.time >= bar.start && f.time <= s.close_ms)
            .map(fill)
            .collect();
        Ok(Self {
            summary,
            bar,
            signal: s.clone(),
            status: status.to_owned(),
            next,
            market: label.to_owned(),
            funds,
            orders,
            fills,
            crash,
            mode: "simulation".to_owned(),
        })
    }
}

pub fn snapshot(frames: &[Frame], warmup: &[Candle]) -> Option<Value> {
    let frames = &frames[frames.len().saturating_sub(SNAPSHOT_WINDOW)..];
    let f = frames.last()?;
    let mut candles = Vec::with_capacity(SNAPSHOT_WINDOW);
    if frames[0].summary.seq == 1 {
        let needed = SNAPSHOT_WINDOW - frames.len();
        candles.extend(&warmup[warmup.len().saturating_sub(needed)..]);
    }
    candles.extend(frames.iter().map(|f| &f.bar));
    Some(f.as_snapshot(
        candles,
        frames.iter().flat_map(|r| &r.fills).collect::<Vec<_>>(),
        frames.iter().map(|r| &r.summary).collect::<Vec<_>>(),
    ))
}

pub fn frames(rows: Vec<(u64, Vec<u8>)>) -> ReadResult<Vec<Frame>> {
    rows.into_iter()
        .map(|(seq, raw)| {
            let f: Frame = serde_json::from_slice(&raw)?;
            if f.summary.seq != seq {
                return Err("snapshot sequence mismatch".into());
            }
            Ok(f)
        })
        .collect()
}
pub fn summaries(rows: Vec<(u64, Vec<u8>)>) -> ReadResult<Vec<Summary>> {
    // The history list needs no order, fill, fund or chart objects.
    #[derive(Deserialize)]
    struct Header {
        summary: Summary,
    }
    rows.into_iter()
        .map(|(seq, raw)| {
            let Header { summary } = serde_json::from_slice(&raw)?;
            if summary.seq != seq {
                return Err("snapshot sequence mismatch".into());
            }
            Ok(summary)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid_engine::{
        WARMUP,
        ledger::{Due, Limits, Lot, Token},
        market::{QuoteBounds, mainnet_fixture},
        signal::Model,
        simulation::{Assumption, synthetic},
    };
    use rust_decimal::dec;

    #[test]
    fn history_matches_the_stored_summary_and_rejects_sequence_mismatches() {
        use grid_engine::{
            WARMUP,
            simulation::{Assumption, Simulation, synthetic},
        };
        let mut engine = Simulation::demo(Assumption::Normal);
        for i in 0..WARMUP {
            engine.advance(synthetic(i as u64)).unwrap();
        }
        let changes = engine.advance(synthetic(WARMUP as u64)).unwrap().unwrap();
        let frame = Frame::project(&engine, &changes, 1, "test").unwrap();
        let raw = serde_json::to_vec(&frame).unwrap();
        assert_eq!(
            json!(summaries(vec![(1, raw.clone())]).unwrap()),
            json!([frame.summary])
        );
        assert!(summaries(vec![(2, raw)]).is_err());
        assert!(summaries(vec![(1, b"{}".to_vec())]).is_err());
    }

    #[test]
    fn funds_reports_total_pnl_separately_from_excess_over_holding() {
        let l = Ledger::new(
            "test-pnl".into(),
            Limits::simulation(),
            vec![Lot {
                source: "opening".into(),
                time: 1,
                qty: dec!(2),
                cost: dec!(160),
            }],
        )
        .unwrap();
        for mark in [dec!(70), dec!(80), dec!(90)] {
            let f = funds(&l, mark, None);
            let value = |name: &str| f[name].as_str().unwrap().parse::<D>().unwrap();
            let pnl = (mark - dec!(80)) * dec!(3);
            assert_eq!(value("initialEquity"), dec!(720));
            assert_eq!(value("pnlUsdc"), pnl);
            assert_eq!(value("pnlPct"), pnl / dec!(720) * dec!(100));
            assert_eq!(value("equity"), dec!(480) + dec!(3) * mark);
            assert_eq!(value("excessUsdc"), D::ZERO);
        }
    }

    #[test]
    fn snapshot_keeps_the_latest_decisions_and_only_backfills_the_first_window() {
        let mut engine = Simulation::demo(Assumption::Normal);
        let warmup: Vec<_> = (0..WARMUP as u64).map(synthetic).collect();
        for bar in &warmup {
            engine.advance(bar.clone()).unwrap();
        }
        let mut frames = Vec::new();
        for i in 0..=SNAPSHOT_WINDOW {
            let bar = synthetic((WARMUP + i) as u64);
            let change = engine.advance(bar).unwrap().unwrap();
            frames.push(Frame::project(&engine, &change, i as u64 + 1, "test").unwrap());
        }
        let first = snapshot(&frames[..1], &warmup).unwrap();
        assert_eq!(first["candles"].as_array().unwrap().len(), 160);
        assert_eq!(first["timeline"].as_array().unwrap().len(), 1);
        assert_eq!(
            first["candles"][0]["t"],
            warmup[WARMUP - SNAPSHOT_WINDOW + 1].start
        );
        let later = snapshot(&frames[1..2], &warmup).unwrap();
        assert_eq!(later["candles"].as_array().unwrap().len(), 1);
        frames[0].fills.push(json!({"time": 0}));
        let latest = snapshot(&frames, &warmup).unwrap();
        assert_eq!(latest["timeline"][0]["seq"], 2);
        assert_eq!(latest["candles"][0]["t"], frames[1].bar.start);
        assert_eq!(latest, snapshot(&frames[1..], &[]).unwrap());
        let (mut expected, mut paper) = (latest.clone(), frames.clone());
        expected["mode"] = json!("paper");
        paper.last_mut().unwrap().mode = "paper".into();
        assert_eq!(snapshot(&paper, &warmup).unwrap(), expected);
    }

    #[test]
    fn displayed_sell_floor_rounds_up_like_market() {
        let m = mainnet_fixture();
        for raw in [
            dec!(0.0001),
            dec!(80.00101),
            dec!(99.99999),
            dec!(100.001),
            dec!(999.999),
            dec!(1456.71),
            dec!(10001.01),
            dec!(100005.111),
        ] {
            let px = sell_floor(raw).unwrap();
            assert!(px >= raw);
            assert_eq!(px, m.price(Side::Sell, raw).unwrap());
        }
    }

    #[test]
    fn live_sell_detail_tracks_remaining_fifo_without_identifiers() {
        let m = mainnet_fixture();
        let mut model = Model::new(&m.coin);
        for i in 0..=WARMUP as u64 {
            let bar = synthetic(i);
            model.push(bar.clone(), bar.close_ms()).unwrap();
        }
        let signal = model.signal().unwrap();
        let lots = [
            (dec!(0.5), dec!(35)),
            (dec!(1), dec!(110)),
            (dec!(1), dec!(160)),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (qty, cost))| Lot {
            source: format!("private-lot-{i}"),
            time: i as i64 + 1,
            qty,
            cost,
        })
        .collect();
        let mut ledger =
            Ledger::new_live("private-account".into(), Limits::simulation(), lots).unwrap();
        ledger.observe(signal, true, false).unwrap();
        let a = ledger.simulated_account();
        let id = ledger
            .prepare(
                &m,
                &a,
                QuoteBounds {
                    min_price: dec!(20),
                    max_price: dec!(180),
                    best_bid: dec!(79),
                    best_ask: dec!(80),
                },
                Due {
                    price: dec!(120),
                    qty: dec!(1),
                    side: Side::Sell,
                    purpose: Purpose::Grid,
                    time: signal.close_ms,
                },
            )
            .unwrap();
        assert_eq!(orders(&ledger, None)[0]["onBook"], false);
        ledger.dispatch_checked(&id, &a).unwrap();
        assert_eq!(orders(&ledger, Some((1, &[])))[0]["onBook"], false);
        ledger.ack(&id, 927364827).unwrap();
        let first = &orders(&ledger, Some((1, &[])))[0];
        assert_eq!(first["status"], "挂单中");
        assert_eq!(orders(&ledger, None)[0]["status"], "模拟挂单中");
        assert_eq!(first["onBook"], true);
        assert_eq!(orders(&ledger, None)[0]["onBook"], true);
        assert_eq!(
            first["allocation"],
            json!({"qty":"1.0004", "feeReserve":"0.0004", "minPrice":"111.15",
            "lots":[{"qty":"0.5","unitCost":"70"},{"qty":"0.5004","unitCost":"110"}]})
        );
        assert!(funds(&ledger, signal.close, None)["lockedHype"].is_null());
        let available = ledger.available(&a).unwrap();
        assert_eq!(
            funds(&ledger, signal.close, Some(available))["lockedHype"],
            "1.0004"
        );
        ledger
            .fill(
                &id,
                Fill {
                    oid: 927364827,
                    tid: 1,
                    time: signal.close_ms + 1,
                    side: Side::Sell,
                    price: dec!(120),
                    qty: dec!(0.5),
                    fee: dec!(0),
                    token: Token::USDC,
                },
            )
            .unwrap();
        let second = &orders(&ledger, Some((2, &[])))[0];
        assert_eq!(second["status"], "部分成交");
        assert_eq!(second["onBook"], true);
        let simulated = &orders(&ledger, None)[0];
        assert_eq!(simulated["status"], "模拟部分成交");
        assert_eq!(simulated["onBook"], true);
        assert_ne!(first["id"], second["id"]);
        assert!(first["key"].is_string() && first["key"] == second["key"]);
        assert_eq!(
            second["allocation"],
            json!({"qty":"0.5002", "feeReserve":"0.0002", "minPrice":"111.15",
            "lots":[{"qty":"0.5002","unitCost":"110"}]})
        );
        for private in [&id[..], "private-", "927364827", "source", "oid"] {
            assert!(!second.to_string().contains(private));
        }
        let queued = &orders(&ledger, Some((3, std::slice::from_ref(&id))))[0];
        assert_eq!(queued["status"], "待撤 · 未确认");
        assert_eq!(queued["onBook"], false);
        ledger.cancel(&id, 927364827).unwrap();
        let cancelling = &orders(&ledger, Some((4, std::slice::from_ref(&id))))[0];
        assert_eq!(cancelling["status"], "撤单中");
        assert_eq!(cancelling["onBook"], false);
        let mut saved = serde_json::to_value(&ledger).unwrap();
        let bars: Vec<_> = (0..=WARMUP as u64).map(synthetic).collect();
        let range = grid_engine::range::RangeGrid::build(&bars).unwrap();
        saved["range"] = json!(range);
        let v3: Ledger = serde_json::from_value(saved.clone()).unwrap();
        let detail = allocation(&v3, v3.order(&id).unwrap()).unwrap();
        assert_eq!(detail["minPriceBasis"], "priceLimit");
        assert_eq!(detail["minPrice"], json!(v3.limits().lower));
        assert!(
            allocation(&ledger, ledger.order(&id).unwrap())
                .unwrap()
                .get("minPriceBasis")
                .is_none()
        );

        // A saved Carry bid freezes part of its funded reserve, not a new deficit.
        saved["carry"] = json!({
            "capital": {"parked":"10", "held":"0.2", "upper":"1", "unit":"0.2"},
            "funded": ledger.limits().reserve, "shifted_up": false
        });
        saved["orders"][&id]["side"] = json!(Side::Buy);
        saved["orders"][&id]["price"] = json!("80");
        saved["orders"][&id]["qty"] = json!("0.3");
        saved["orders"][&id]["filled"] = json!("0");
        saved["orders"][&id]["lots"] = json!([]);
        saved["orders"][&id]["purpose"] = json!(grid_engine::ledger::QuotePurpose::Carry {
            built: range.built(),
            level: -1,
            dip: dec!(20),
            extra: false
        });
        let carry: Ledger = serde_json::from_value(saved).unwrap();
        let available = carry.available(&carry.simulated_account()).unwrap();
        let checked = funds(&carry, dec!(80), Some(available));
        assert_eq!(checked["dipFrozen"], json!(dec!(20)));
        assert_eq!(
            checked["reserved"],
            json!(carry.limits().reserve - dec!(20))
        );
        assert_eq!(checked["gap"], json!(D::ZERO));
        let unchecked = funds(&carry, dec!(80), None);
        assert!(unchecked["reserved"].is_null());
        assert!(unchecked["gap"].is_null());
        assert!(unchecked["lockedCash"].is_null());
        ledger.terminal(&id, 927364827, dec!(0.75)).unwrap();
        assert_eq!(orders(&ledger, Some((5, &[])))[0]["onBook"], false);
    }
}
