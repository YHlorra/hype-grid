use super::*;
use grid_engine::{
    hex_id,
    ledger::{Ledger, Limits},
    market::mainnet_fixture,
};

#[test]
fn exact_decimal_and_nonzero_ids() {
    for v in [
        json!(1.2),
        json!("+2"),
        json!("2e1"),
        json!("2_0"),
        json!("2."),
        json!("0.00000000000000000000000000001"),
        Value::Null,
    ] {
        assert_eq!(decimal(&v), Err(Data));
    }
    assert!(!hex_id("0x00000000000000000000000000000000", 32));
    assert!(!hex_id("0x1", 40));
}
#[test]
fn clock_rollback_drift_expiry_and_close_boundary() {
    let c = Clock {
        network: Network::Mainnet,
        sampled: Instant::now(),
        wall: 1000,
        low: 2000,
        high: 2100,
    };
    assert!(c.interval(999, Duration::ZERO).is_err());
    assert!(c.interval(2000, Duration::ZERO).is_err());
    assert!(c.interval(62000, Duration::from_secs(61)).is_err());
    assert_eq!(c.interval(2000, Duration::from_secs(1)), Ok((3000, 3100)));
    let c = Clock {
        low: BAR_MS - 1_000,
        high: BAR_MS + 1,
        wall: wall_ms().unwrap(),
        ..c
    };
    assert_eq!(c.now_ms(), Err(VenueError::Clock));
}
#[test]
fn closed_sorted_contiguous_history_only() {
    let m = mainnet_fixture();
    let bar = |i: i64| json!({"s":"@107","i":"30m","t":i*BAR_MS,"T":(i+1)*BAR_MS-1,"o":"80","h":"81","l":"79","c":"80","v":"10","n":9});
    let read = |v| closed_page(&v, &m, BAR_MS, 3 * BAR_MS);
    assert_eq!(read(json!([bar(1), bar(1), bar(2)])).unwrap().len(), 2);
    for v in [
        json!([]),
        json!([bar(1)]),
        json!([bar(2), bar(1)]),
        json!([bar(1), bar(3)]),
    ] {
        assert!(read(v).is_err());
    }
    let mut wrong = bar(1);
    wrong["c"] = json!("80.01");
    assert!(read(json!([bar(1), wrong, bar(2)])).is_err());
    wrong["v"] = json!(10);
    assert!(read(json!([wrong, bar(2)])).is_err());
}
#[test]
fn stale_crossed_and_empty_book() {
    let m = mainnet_fixture();
    let mut v = json!({"time":9000,"coin":"@107","levels":[[{"px":"80","sz":"1","n":1}],[{"px":"81","sz":"1","n":1}]]});
    assert_eq!(parse_book(&v, &m, (9000, 9200)).unwrap().bid, dec!(80));
    assert!(parse_book(&v, &m, (13_999, 14_000)).is_ok());
    assert_eq!(parse_book(&v, &m, (14_000, 14_001)), Err(VenueError::Clock));
    assert!(parse_book(&v, &m, (14900, 15000)).is_err());
    v["levels"][1][0]["px"] = json!("79");
    assert!(parse_book(&v, &m, (9000, 9200)).is_err());
    v["levels"][1] = json!([]);
    assert!(parse_book(&v, &m, (9000, 9200)).is_err());
}
fn order() -> Value {
    json!({"coin":"@107","oid":7,"tif":"Alo","timestamp":1000,"limitPx":"80","side":"B","origSz":"2","sz":"1","isTrigger":false,"reduceOnly":false,"orderType":"Limit","cloid":"0x11111111111111111111111111111111"})
}
#[test]
fn order_identity_partial_and_unknown_status() {
    let m = mainnet_fixture();
    let mut v =
        json!({"status":"order","order":{"order":order(),"status":"open","statusTimestamp":1100}});
    let query = |v: &Value| account::parse_status(&m, OrderId::Oid(7), v);
    assert_eq!(query(&v).unwrap().order.remaining, D::ONE);
    assert!(
        account::parse_status(&m, OrderId::Cloid("0x22222222222222222222222222222222"), &v)
            .is_err()
    );
    v["order"]["status"] = json!("canceled");
    assert_eq!(query(&v).unwrap().state, OrderState::Canceled);
    for state in ["filled", "newRejected", "triggered"] {
        v["order"]["status"] = json!(state);
        assert!(query(&v).is_err());
    }
    assert_eq!(
        query(&json!({"status":"unknownOid"})),
        Err(VenueError::UnknownOrder)
    );
}
#[test]
fn order_status_post_only_rechecks_but_hard_rejections_pause() {
    let m = mainnet_fixture();
    let mut v = json!({"status":"order","order":{"order":order(),"status":"badAloPxRejected","statusTimestamp":1100}});
    v["order"]["order"]["sz"] = json!("2");
    for (name, expected) in [
        ("badAloPxRejected", OrderState::Rejected),
        ("rejected", OrderState::RejectedPause),
        ("tickRejected", OrderState::RejectedPause),
        ("minTradeNtlRejected", OrderState::RejectedPause),
        ("minTradeSpotNtlRejected", OrderState::RejectedPause),
        ("insufficientSpotBalanceRejected", OrderState::RejectedPause),
        ("oracleRejected", OrderState::RejectedPause),
    ] {
        v["order"]["status"] = json!(name);
        assert_eq!(
            account::parse_status(&m, OrderId::Oid(7), &v)
                .unwrap()
                .state,
            expected
        );
        v["order"]["order"]["sz"] = json!("1");
        assert!(account::parse_status(&m, OrderId::Oid(7), &v).is_err());
        v["order"]["order"]["sz"] = json!("2");
    }
}
#[test]
fn manual_order_holds_and_spot_fee_rates() {
    let m = mainnet_fixture();
    let l = Ledger::new("test".into(), Limits::simulation(), vec![]).unwrap();
    let mut v = json!({"balances":[{"coin":"HYPE","token":150,"total":"2.5","hold":"0.1"},{"coin":"USDC","token":0,"total":"560","hold":"80"}]});
    let snapshot = |v: &Value| account::parse_account(&m, &l, v, &json!([order()]));
    let (a, _) = snapshot(&v).unwrap();
    assert_eq!(
        (a.free_cash, a.free_hype, a.manual_buys, a.manual_cost),
        (dec!(480), dec!(2.4), D::ONE, dec!(80))
    );
    v["balances"][1]["hold"] = json!("79.99");
    assert!(snapshot(&v).is_err());
    v["balances"][1]["hold"] = json!("80");
    v["balances"][0]["token"] = json!(1105);
    assert!(snapshot(&v).is_err());
    let fees=account::parse_fees(&json!({"userSpotAddRate":"-0.00001","userSpotCrossRate":"0.0007","activeReferralDiscount":"0.04"})).unwrap();
    assert_eq!(fees.maker, dec!(-0.00001));
}

fn unified_spot_only() -> Value {
    json!({
        "assetPositions": [],
        "marginSummary": {"totalNtlPos": "0", "totalMarginUsed": "0"},
        "crossMarginSummary": {"totalNtlPos": "0", "totalMarginUsed": "0"},
        "crossMaintenanceMarginUsed": "0"
    })
}

#[test]
fn unified_spot_only_requires_full_usdc_and_spot_orders() {
    for balances in [
        json!({"tokenToAvailableAfterMaintenance": [[0, "48.08"]]}),
        json!({"tokenToAvailableAfterMaintenance": [[0, "48.09"], [150, "1"]]}),
    ] {
        for orders in [json!([]), json!([order()]), json!([{"coin": "HYPE/USDC"}])] {
            assert_eq!(
                account::verify_unified_spot_only(
                    &unified_spot_only(),
                    &balances,
                    &orders,
                    dec!(48.08)
                ),
                Ok(())
            );
        }
    }
}

#[test]
fn unified_spot_only_rejects_perp_or_malformed_orders() {
    for orders in [
        json!(null),
        json!({}),
        json!([null]),
        json!([{}]),
        json!([{"coin": ""}]),
        json!([{"coin": 107}]),
        json!([{"coin": "BTC"}]),
        json!([{"coin": "HYPE"}]),
        json!([order(), {"coin": "ETH"}]),
    ] {
        assert_eq!(
            account::verify_unified_spot_only(
                &unified_spot_only(),
                &json!({"tokenToAvailableAfterMaintenance": [[0, "48.08"]]}),
                &orders,
                dec!(48.08)
            ),
            Err(VenueError::Account)
        );
    }
}

fn reject_clearinghouse(clearinghouse: &Value) {
    let balances = json!({"tokenToAvailableAfterMaintenance": [[0, "48.08"]]});
    assert_eq!(
        account::verify_unified_spot_only(clearinghouse, &balances, &json!([]), dec!(48.08)),
        Err(VenueError::Account),
        "unexpected account result for {clearinghouse}"
    );
}

#[test]
fn unified_spot_only_rejects_positions_or_missing_position_evidence() {
    for positions in [json!([{}]), json!({}), json!(null), json!("[]")] {
        let mut clearinghouse = unified_spot_only();
        clearinghouse["assetPositions"] = positions;
        reject_clearinghouse(&clearinghouse);
    }
    let mut clearinghouse = unified_spot_only();
    clearinghouse
        .as_object_mut()
        .unwrap()
        .remove("assetPositions");
    reject_clearinghouse(&clearinghouse);
}

#[test]
fn unified_spot_only_rejects_nonzero_or_malformed_margin_evidence() {
    for path in [
        "/marginSummary/totalNtlPos",
        "/marginSummary/totalMarginUsed",
        "/crossMarginSummary/totalNtlPos",
        "/crossMarginSummary/totalMarginUsed",
        "/crossMaintenanceMarginUsed",
    ] {
        for value in [
            json!("0.000000000001"),
            json!("-1"),
            json!(0),
            json!("0e0"),
            json!(null),
        ] {
            let mut clearinghouse = unified_spot_only();
            *clearinghouse.pointer_mut(path).unwrap() = value;
            reject_clearinghouse(&clearinghouse);
        }
    }
    for missing in [
        "marginSummary",
        "crossMarginSummary",
        "crossMaintenanceMarginUsed",
    ] {
        let mut clearinghouse = unified_spot_only();
        clearinghouse.as_object_mut().unwrap().remove(missing);
        reject_clearinghouse(&clearinghouse);
    }
}

#[test]
fn unified_spot_only_rejects_usdc_haircut() {
    assert_eq!(
        account::verify_unified_spot_only(
            &unified_spot_only(),
            &json!({"tokenToAvailableAfterMaintenance": [[0, "48.07"]]}),
            &json!([]),
            dec!(48.08)
        ),
        Err(VenueError::Account)
    );
}

#[test]
fn unified_spot_only_rejects_malformed_availability_and_duplicate_usdc() {
    for balances in [json!(null), json!([]), json!({})] {
        assert_eq!(
            account::verify_unified_spot_only(
                &unified_spot_only(),
                &balances,
                &json!([]),
                dec!(48.08)
            ),
            Err(VenueError::Account)
        );
    }
    for available in [
        json!(null),
        json!([]),
        json!([[150, "1"]]),
        json!([[0, "48.08"], [150, "-0.000001"]]),
        json!([[0, "48.08"], [150, "0.00000000000000000000000000001"]]),
        json!({}),
        json!("48.08"),
        json!([null]),
        json!([[]]),
        json!([[0]]),
        json!([[0, "48.08", "extra"]]),
        json!([[0, 48.08]]),
        json!([[0, "48.08"], [0, "48.08"]]),
        json!([["0", "48.08"]]),
        json!([[-1, "48.08"]]),
        json!([[0.5, "48.08"]]),
        json!([[150, "invalid"]]),
        json!([[150, 1]]),
    ] {
        assert_eq!(
            account::verify_unified_spot_only(
                &unified_spot_only(),
                &json!({"tokenToAvailableAfterMaintenance": available}),
                &json!([]),
                dec!(48.08)
            ),
            Err(VenueError::Account)
        );
    }
}

#[test]
fn signer_reserves_full_role_query_weight_and_cancellation_headroom() {
    let venue = Venue::new(Network::Mainnet).unwrap();
    assert!(Venue::audit_headroom());
    let used = reserve(538, 1060).unwrap();
    assert!(Venue::audit_headroom());
    used.store(539, Ordering::Relaxed);
    assert!(!Venue::audit_headroom());
    used.store(758, Ordering::Relaxed);
    assert!(Venue::placement_headroom());
    used.store(759, Ordering::Relaxed);
    assert!(!Venue::placement_headroom());
    // Enough for a signer alone is insufficient for signing plus recheck.
    used.store(921, Ordering::Relaxed);
    assert!(!Venue::audit_headroom());
    assert_eq!(venue.reserve_signer(), Err(VenueError::RateLimit));
    // Reducing a prior reservation by one makes exactly 140 available.
    used.store(920, Ordering::Relaxed);
    venue.reserve_signer().unwrap();
    let signer = REQUESTS.lock().unwrap().back().unwrap().1.clone();
    assert_eq!(signer.load(Ordering::Relaxed), 140);
    assert!(reserve(1, 1060).is_err());
    let cancellations = reserve(140, 1200).unwrap();
    assert!(reserve(1, 1200).is_err());
    signer.store(0, Ordering::Relaxed);
    used.store(0, Ordering::Relaxed);
    cancellations.store(0, Ordering::Relaxed);
}

#[test]
fn rolling_budget_waits_for_the_first_sufficient_expiry_without_consuming() {
    let now = Instant::now();
    let ticket = |weight| Arc::new(AtomicU32::new(weight));
    let first = ticket(200);
    let second = ticket(300);
    let third = ticket(300);
    let requests = VecDeque::from([
        (now - Duration::from_secs(50), first.clone()),
        (now - Duration::from_secs(20), second.clone()),
        (now - Duration::from_secs(10), third.clone()),
    ]);
    let submit = RequestWork::Submit.requirements(5, true);
    assert_eq!(
        request_wait_at(&requests, now, submit),
        Duration::from_secs(10)
    );
    assert_eq!(
        request_wait_at(&requests, now + Duration::from_secs(10), submit),
        Duration::ZERO
    );
    assert_eq!(requests.len(), 3);
    assert_eq!(first.load(Ordering::Relaxed), 200);
    // A failed request keeps its full ticket. A validated response can lower it.
    assert_eq!(
        request_wait_at(&requests, now, [(600, 1000), (0, 1200)]),
        Duration::from_secs(40)
    );
    second.store(0, Ordering::Relaxed);
    assert_eq!(request_wait_at(&requests, now, submit), Duration::ZERO);
    assert_eq!(third.load(Ordering::Relaxed), 300);
}

#[test]
fn dynamic_audits_and_cancels_respect_distinct_ceilings() {
    assert_eq!(RequestWork::Audit.requirements(5, true)[0], (251, 1000));
    assert_eq!(RequestWork::Audit.requirements(0, false)[0], (121, 1000));
    assert_eq!(RequestWork::Place.requirements(5, true)[0], (456, 1000));
    assert_eq!(RequestWork::Submit.requirements(0, false)[0], (242, 1000));
    let now = Instant::now();
    let used = Arc::new(AtomicU32::new(904));
    let requests = VecDeque::from([(now, used.clone())]);
    assert_eq!(
        request_wait_at(
            &requests,
            now,
            RequestWork::Cancel { status_reads: 8 }.requirements(8, true)
        ),
        Duration::ZERO
    );
    assert_eq!(
        request_wait_at(&requests, now, RequestWork::Audit.requirements(8, true)),
        Duration::from_secs(60)
    );
    used.store(905, Ordering::Relaxed);
    // The standard switch already has all five identities from the audit.
    assert_eq!(
        request_wait_at(
            &requests,
            now,
            RequestWork::Cancel { status_reads: 0 }.requirements(5, true)
        ),
        Duration::ZERO
    );
    assert_eq!(
        request_wait_at(
            &requests,
            now,
            RequestWork::Cancel { status_reads: 8 }.requirements(8, true)
        ),
        Duration::from_secs(60)
    );
    used.store(758, Ordering::Relaxed);
    assert_eq!(
        request_wait_at(&requests, now, RequestWork::Submit.requirements(0, false)),
        Duration::ZERO
    );
    used.store(759, Ordering::Relaxed);
    assert_eq!(
        request_wait_at(&requests, now, RequestWork::Submit.requirements(0, false)),
        Duration::from_secs(60)
    );
}

#[test]
fn five_cancels_seven_orders_replay_budget_at_the_actual_ticket_expiry() {
    // Start after the policy audit. Synthetic prior usage expires as one
    // burst. Durations are trace medians, not exchange latency guarantees.
    for (used, age_s) in [(150, 30), (350, 30), (550, 30), (550, 10)] {
        let origin = Instant::now();
        let mut time = origin;
        let mut q = VecDeque::new();
        let ms = Duration::from_millis;
        let ticket = |n| Arc::new(AtomicU32::new(n));
        q.push_back((origin - Duration::from_secs(age_s), ticket(used)));
        let wait = |queue: &VecDeque<_>, t, work: RequestWork, n| {
            request_wait_at(queue, t, work.requirements(n, true))
        };
        assert_eq!(
            wait(&q, time, RequestWork::Cancel { status_reads: 0 }, 5),
            Duration::ZERO
        );
        q.push_back((time, ticket(SIGNER_WEIGHT + 1)));
        time += ms(1437 + 976 + 500);
        // The first read must settle already-sent cancellations. Account
        // snapshot 62, one short history 21 and address allowance 20.
        let audit = |n: u32| 2 * n + 62 + 21 + 20;
        q.push_back((time, ticket(audit(5))));
        time += ms(1108);
        let defer = wait(&q, time, RequestWork::Submit, 0);
        if !defer.is_zero() {
            time += defer;
            time += wait(&q, time, RequestWork::Place, 0);
            // The delayed quote needs new evidence, not the stale first read.
            q.push_back((time, ticket(audit(0))));
            time += ms(1108);
        }
        assert_eq!(wait(&q, time, RequestWork::Submit, 0), Duration::ZERO);
        q.push_back((time, ticket(SIGNER_WEIGHT + 62 + 1)));
        time += ms(1516 + 1000 + 500);
        time += wait(&q, time, RequestWork::Audit, 7);
        time += ms(1108);
        let elapsed = time - origin;
        eprintln!("budget replay used={used} prior_age={age_s}s elapsed={elapsed:?}");
        assert_eq!(
            elapsed,
            match used {
                150 => ms(8145),
                350 => Duration::from_secs(60 - age_s) + ms(1108),
                _ => Duration::from_secs(60 - age_s) + ms(1108 + 1516 + 1000 + 500 + 1108),
            }
        );
    }
}
