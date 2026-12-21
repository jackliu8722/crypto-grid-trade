mod support;
use exchange_api::*;
use grid_core::model::ids::*;
use grid_core::model::market::*;
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use support::*;

fn instrument() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}
fn key(id: &str) -> OrderKey {
    OrderKey::new(
        AccountKey::new("mock", "account", MarketKind::Spot),
        instrument(),
        id,
        None,
    )
}
fn snap(id: &str) -> OrderSnapshot {
    OrderSnapshot {
        original_qty: "0.1".parse().unwrap(),
        side: grid_core::model::order::OrderSide::Buy,
        price: "920".parse().unwrap(),
        key: key(id),
        status: OrderStatus::Open,
        filled_qty: "0".parse().unwrap(),
        cumulative_quote: "0".parse().unwrap(),
    }
}

#[test]
fn object_safe_open_orders_preserves_manual_orders_and_query_failure_is_not_absence() {
    let mock = MockAdapter::new(Capabilities::all(), "BTC/USDT");
    mock.arrange_open_orders(Ok(vec![snap("grid-1"), snap("manual")]));
    mock.arrange_query(Ok(QueryObservation::NotFound));
    mock.arrange_query(Err(AdapterError::OutcomeUnknown));
    let adapter: &dyn ExchangeAdapter = &mock;
    let instrument = instrument();
    assert_eq!(block_on(adapter.open_orders(&instrument)).unwrap().len(), 2);
    assert_eq!(
        block_on(adapter.query_order(&key("grid-1"))),
        Ok(QueryObservation::NotFound)
    );
    assert_eq!(
        block_on(adapter.query_order(&key("grid-1"))),
        Err(AdapterError::OutcomeUnknown)
    );
    assert!(block_on(adapter.open_orders(&instrument)).is_err());
    assert!(matches!(&mock.calls()[0], Call::OpenOrders { instrument: i } if i == &instrument));
}

#[test]
fn native_maker_request_is_unchanged_and_submit_outcomes_are_explicit() {
    let request = PreparedOrder {
        draft: OrderDraft {
            instrument: instrument(),
            side: OrderSide::Sell,
            price: "950.01".parse().unwrap(),
            qty: "0.098".parse().unwrap(),
        },
        client_order_id: "grid-1".into(),
        attempt_id: AttemptId::new("grid-1"),
    };
    let no_maker = MockAdapter::new(Capabilities::without_maker(), "BTCUSDT");
    assert!(!no_maker.capabilities().maker_only);
    assert_eq!(
        block_on(no_maker.place_maker(&request)),
        Err(AdapterError::Unsupported)
    );
    for outcome in [
        SubmitObservation::Accepted { key: key("grid-1") },
        SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::MakerWouldTake,
        },
        SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new("grid-1"),
        },
    ] {
        let mock = MockAdapter::new(Capabilities::all(), "BTC_USDT");
        mock.arrange_submit(Ok(outcome.clone()));
        assert_eq!(block_on(mock.place_maker(&request)).unwrap(), outcome);
        assert_eq!(
            mock.calls(),
            vec![Call::PlaceMaker {
                request: request.clone()
            }]
        );
    }
}
#[test]
fn pagination_advances_missing_fee_stays_missing_and_empty_script_fails() {
    let mock = MockAdapter::new(Capabilities::all(), "BTCUSDT");
    mock.arrange_fills(Ok(FillPage {
        fills: vec![FillRecord {
            fill_key: FillKey::new(key("grid-1").account, instrument(), "grid-1", "10"),
            qty: "0.1".parse().unwrap(),
            quote: "92".parse().unwrap(),
            fee: None,
            at: TimestampMillis(0),
        }],
        next_cursor: Some("11".into()),
        complete: false,
    }));
    mock.arrange_fills(Ok(FillPage {
        fills: vec![],
        next_cursor: None,
        complete: true,
    }));
    let first = block_on(mock.order_fills(&OrderFillQuery {
        key: key("grid-1"),
        cursor: None,
    }))
    .unwrap();
    assert!(first.fills[0].fee.is_none());
    assert!(!first.complete);
    let second = block_on(mock.order_fills(&OrderFillQuery {
        key: key("grid-1"),
        cursor: first.next_cursor,
    }))
    .unwrap();
    assert!(second.complete);
    assert!(
        block_on(mock.order_fills(&OrderFillQuery {
            key: key("grid-1"),
            cursor: None
        }))
        .is_err()
    );
    assert!(
        matches!(&mock.calls()[1], Call::OrderFills { query } if query.cursor.as_deref() == Some("11"))
    );
}

#[test]
fn native_symbol_mapping_does_not_change_polling_decisions() {
    use grid_core::polling::*;
    let state = PollingState {
        account: key("x").account,
        strategy_id: StrategyId::new("grid"),
        instrument: instrument(),
        config_fingerprint: "cfg".into(),
        prices: ["900", "910", "920"].map(|p| p.parse().unwrap()).to_vec(),
        stopped: false,
        sequence: OrderSequence {
            prefix: "grid-".into(),
            next: 1,
        },
        initialized: false,
        lowest_buy_index: None,
        cells: vec![PollingCell::default(); 2],
        orders: vec![],
        batches: vec![],
    };
    let config = PollingConfig {
        grid_quote_amount: "100".parse().unwrap(),
        sell_ratio: "0.99".parse().unwrap(),
        strategy_budget: "1000".parse().unwrap(),
        initial_buy_levels: 1,
        reprice_wait_ms: 60000,
    };
    let mut plans = vec![];
    for symbol in ["BTCUSDT", "BTC/USDT"] {
        let mock = MockAdapter::new(Capabilities::all(), symbol);
        mock.arrange_open_orders(Ok(vec![]));
        mock.arrange_native_book(
            symbol,
            BookSnapshot {
                instrument: instrument(),
                best_bid: "915".parse().unwrap(),
                best_ask: "916".parse().unwrap(),
                received_at: TimestampMillis(1),
            },
        )
        .unwrap();
        assert!(
            block_on(mock.open_orders(&instrument()))
                .unwrap()
                .is_empty()
        );
        let book = block_on(mock.best_book(&instrument())).unwrap();
        let rules = InstrumentRules {
            min_price: None,
            max_price: None,
            price_tick: "0.01".parse().unwrap(),
            qty_step: "0.001".parse().unwrap(),
            min_qty: "0.001".parse().unwrap(),
            max_qty: "100".parse().unwrap(),
            min_quote_amount: "1".parse().unwrap(),
            max_quote_amount: "1000000".parse().unwrap(),
        };
        plans.push(
            plan_cycle(
                &state,
                &config,
                &rules,
                &CycleObservation {
                    open_orders: vec![],
                    known_orders: vec![],
                    book,
                    now: TimestampMillis(1),
                },
            )
            .unwrap(),
        );
    }
    assert_eq!(plans[0], plans[1]);
}

#[test]
fn rest_facts_feed_polling_with_raw_base_and_third_fees_and_complete_pages() {
    use grid_core::polling::*;
    for asset in ["BTC", "BNB"] {
        let mut state = PollingState {
            account: key("grid-1").account,
            strategy_id: StrategyId::new("grid"),
            instrument: instrument(),
            config_fingerprint: "cfg".into(),
            prices: ["900", "910", "920"].map(|p| p.parse().unwrap()).to_vec(),
            stopped: false,
            sequence: OrderSequence {
                prefix: "grid-".into(),
                next: 2,
            },
            initialized: true,
            lowest_buy_index: Some(0),
            cells: vec![PollingCell::default(); 2],
            orders: vec![],
            batches: vec![],
        };
        let order = PollingOrder::prepared(
            key("grid-1"),
            OrderSide::Buy,
            "900".parse().unwrap(),
            "900".parse().unwrap(),
            "0.1".parse().unwrap(),
            TimestampMillis(0),
        );
        state.orders.push(order);
        state.cells[0].phase = GridPhase::BuyOpen;
        state.cells[0].buy_order_id = Some("grid-1".into());
        let snapshot = OrderSnapshot {
            original_qty: "0.1".parse().unwrap(),
            side: grid_core::model::order::OrderSide::Buy,
            price: "900".parse().unwrap(),
            key: key("grid-1"),
            status: OrderStatus::Filled,
            filled_qty: "0.1".parse().unwrap(),
            cumulative_quote: "90".parse().unwrap(),
        };
        let mut fill = FillRecord {
            fill_key: FillKey::new(key("grid-1").account, instrument(), "grid-1", "10"),
            qty: "0.1".parse().unwrap(),
            quote: "90".parse().unwrap(),
            fee: None,
            at: TimestampMillis(0),
        };
        let mut page = FillPage {
            fills: vec![fill.clone()],
            next_cursor: Some("11".into()),
            complete: false,
        };
        let config = PollingConfig {
            grid_quote_amount: "90".parse().unwrap(),
            sell_ratio: "0.99".parse().unwrap(),
            strategy_budget: "1000".parse().unwrap(),
            initial_buy_levels: 1,
            reprice_wait_ms: 60000,
        };
        let rules = InstrumentRules {
            min_price: None,
            max_price: None,
            price_tick: "0.01".parse().unwrap(),
            qty_step: "0.001".parse().unwrap(),
            min_qty: "0.001".parse().unwrap(),
            max_qty: "100".parse().unwrap(),
            min_quote_amount: "1".parse().unwrap(),
            max_quote_amount: "1000000".parse().unwrap(),
        };
        let observation = |seen| CycleObservation {
            open_orders: vec![],
            known_orders: vec![seen],
            book: BookSnapshot {
                instrument: instrument(),
                best_bid: "905".parse().unwrap(),
                best_ask: "906".parse().unwrap(),
                received_at: TimestampMillis(1),
            },
            now: TimestampMillis(1),
        };
        let waiting = plan_cycle(
            &state,
            &config,
            &rules,
            &observation(snapshot.to_polling(&[page.clone()]).unwrap()),
        )
        .unwrap();
        assert!(waiting.actions.is_empty());
        fill.fee = Some(RawFee {
            asset: asset.to_owned(),
            amount: "0.0001".parse().unwrap(),
        });
        page.fills = vec![fill];
        page.next_cursor = None;
        page.complete = true;
        let completed = plan_cycle(
            &waiting.state,
            &config,
            &rules,
            &observation(snapshot.to_polling(&[page.clone()]).unwrap()),
        )
        .unwrap();
        assert_eq!(
            completed.state.orders[0].gross_qty().unwrap(),
            "0.1".parse().unwrap()
        );
        assert_eq!(
            completed.state.batches[0].actual_received,
            if asset == "BTC" { "0.0999" } else { "0.1" }
                .parse()
                .unwrap()
        );
        assert!(completed.actions.iter().any(
            |a| matches!(a, PollingAction::Place { order, .. } if order.side == OrderSide::Sell)
        ));
        if asset == "BNB" {
            assert_eq!(
                completed.state.orders[0].fills[0]
                    .fee
                    .as_ref()
                    .unwrap()
                    .asset,
                "BNB"
            );
        }
        page.complete = false;
        page.next_cursor = None;
        assert!(snapshot.to_polling(&[page]).is_err());
    }
}
