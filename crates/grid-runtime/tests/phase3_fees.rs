//! 契约 H：扣费资产如实入账；买入扣基础币按净到账；第三币费用不阻塞结算。

mod support;

use exchange_api::{OrderSnapshot, QueryObservation, SubmitObservation};
use grid_core::fees::{ActualFee, FeeAsset};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{BuyPoint, EnvironmentChange, EventId, InputEvent, Observation};
use grid_core::model::ids::{
    AccountKey, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, TimestampMillis,
};
use grid_core::model::market::MarketKind;
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::{FillObservation, StatusObservation};
use grid_core::model::state::OrderStatus;
use grid_runtime::{Coordinator, DispatchOutcome, RuntimeConfig, TaskRunner, recover_known_orders};
use rust_decimal::Decimal;
use support::MockAdapter;

fn account() -> AccountKey {
    AccountKey::new("binance", "sim-account", MarketKind::Spot)
}
fn btc() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}
fn strategy() -> grid_core::model::ids::StrategyId {
    grid_core::model::ids::StrategyId::new("btc-grid")
}

fn cfg(dir: &std::path::Path, budget: &str) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: dir.to_path_buf(),
        exchange: "binance".to_owned(),
        account: "sim-account".to_owned(),
        market: "BTCUSDT".to_owned(),
        strategy_budget: budget.parse().unwrap(),
        book_max_age_ms: 5_000,
        sell_reprice_wait_ms: 60_000,
        snapshot_every_commits: 1000,
        snapshot_every_ms: 60_000,
        max_queue_depth: 64,
        initial_now_ms: 1_000,
    }
}

fn start_input() -> InputEvent {
    InputEvent::Start {
        rules: InstrumentRules {
            min_price: None,
            max_price: None,
            price_tick: "0.01".parse::<Price>().unwrap(),
            qty_step: "0.001".parse::<BaseQty>().unwrap(),
            min_qty: "0.001".parse().unwrap(),
            max_qty: "10000".parse().unwrap(),
            min_quote_amount: "1".parse::<QuoteAmount>().unwrap(),
            max_quote_amount: "1000000".parse().unwrap(),
        },
        grid_quote_amount: "99".parse().unwrap(),
        event_id: EventId::new("ev-start"),
        strategy: strategy(),
        run_id: RunId::new("run-1"),
        instrument: btc(),
        prices: vec!["920".parse().unwrap(), "930".parse().unwrap()],
        initial_buy_levels: 1,
        buy_points: vec![BuyPoint {
            price: "920".parse().unwrap(),
            qty: "0.100".parse().unwrap(),
            client_order_id: "buy-920".to_owned(),
        }],
    }
}

fn book_input(ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(format!("book-{ms}")),
        strategy: strategy(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: btc(),
            best_bid: "919".parse().unwrap(),
            best_ask: "921".parse().unwrap(),
            received_at: TimestampMillis(ms),
        }),
    }
}

fn fill_observation(asset: FeeAsset) -> FillObservation {
    FillObservation {
        fill_key: FillKey::new(account(), btc(), "buy-920", "fill-1"),
        qty: "0.100".parse().unwrap(),
        quote: "92".parse().unwrap(),
        fee: Some(ActualFee {
            asset,
            amount: Decimal::new(1, 4),
            valuation: None,
            recovered: true,
        }),
    }
}

fn status_filled() -> InputEvent {
    InputEvent::Observation {
        event_id: EventId::new("status-filled"),
        strategy: strategy(),
        observation: Observation::Order(StatusObservation {
            key: OrderKey::new(account(), btc(), "buy-920", Some("ex-1".to_owned())),
            status: OrderStatus::Filled,
            cumulative_qty: Some("0.100".parse().unwrap()),
            action_key: grid_core::model::event::ActionKey {
                run_id: RunId::new("run-1"),
                grid_id: GridId::new("920"),
                round_id: RoundId::new("r-0"),
                action: grid_core::model::event::ActionKind::Query,
            },
        }),
    }
}

fn confirmed_buy(dir: &std::path::Path) -> (Coordinator, TaskRunner) {
    let runner = TaskRunner::new(8).unwrap();
    let (mut c, _) = Coordinator::open(cfg(dir, "1000")).unwrap();
    c.submit(start_input()).unwrap();
    c.submit(book_input(1_000)).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_submit(Ok(SubmitObservation::Accepted {
        key: OrderKey::new(account(), btc(), "buy-920", Some("ex-1".to_owned())),
    }));
    let DispatchOutcome::Ready(item) = c.dispatch_next() else {
        panic!("buy must be ready");
    };
    let out = runner
        .run(&adapter, &account(), &btc(), &[(*item).clone()], "place")
        .unwrap();
    for event in &out.events {
        c.submit(event.clone()).unwrap();
    }
    (c, runner)
}

fn batch_qty(c: &Coordinator) -> String {
    c.state().strategies[&strategy()].runtime.cells[&GridId::new("920")]
        .round
        .as_ref()
        .unwrap()
        .batch_qty
        .get()
        .to_string()
}

#[test]
fn buy_fee_in_base_uses_net_received_quantity_as_source() {
    let dir = std::env::temp_dir().join(format!("phase3-base-fee-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (mut c, _) = confirmed_buy(&dir);
    c.submit(InputEvent::Observation {
        event_id: EventId::new("fill-base-fee"),
        strategy: strategy(),
        observation: Observation::Fill(fill_observation(FeeAsset::Base)),
    })
    .unwrap();
    assert_eq!(
        c.state().strategies[&strategy()].runtime.cells[&GridId::new("920")]
            .buy
            .as_ref()
            .unwrap()
            .filled_qty
            .get()
            .to_string(),
        "0.100",
        "exchange cumulative is gross; net arrives when the round is created"
    );
    c.submit(status_filled()).unwrap();
    assert_eq!(
        batch_qty(&c),
        "0.0999",
        "sell must not exceed net received base"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quote_and_third_asset_fees_do_not_change_received_base() {
    for asset in [FeeAsset::Quote, FeeAsset::Third("BNB".to_owned())] {
        let dir = std::env::temp_dir().join(format!(
            "phase3-other-fee-{}-{}",
            std::process::id(),
            match asset {
                FeeAsset::Quote => "quote",
                _ => "third",
            }
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut c, _) = confirmed_buy(&dir);
        c.submit(InputEvent::Observation {
            event_id: EventId::new("fill-other-fee"),
            strategy: strategy(),
            observation: Observation::Fill(fill_observation(asset)),
        })
        .unwrap();
        c.submit(status_filled()).unwrap();
        assert_eq!(batch_qty(&c), "0.100");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 恢复路径：第三币费用只记录，不估值、不阻塞；计价币与基础币费用同样放行。
#[test]
fn recovery_settles_third_asset_fee_without_valuation() {
    use exchange_api::{
        AdapterEvent, AdapterEventStream, BalanceSnapshot, CancelObservation, FillPage, FillRecord,
    };

    // 构造已挂出卖单的持久化状态：买单成交后由核心生成轮次，再手工确认卖单。
    let dir = std::env::temp_dir().join(format!("phase3-recover-fee-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let runner = TaskRunner::new(16).unwrap();
    {
        let (mut c, _) = confirmed_buy(&dir);
        c.submit(InputEvent::Observation {
            event_id: EventId::new("fill-quote"),
            strategy: strategy(),
            observation: Observation::Fill(fill_observation(FeeAsset::Quote)),
        })
        .unwrap();
        c.submit(status_filled()).unwrap();
        // 卖单由核心生成；直接把其确认回执并入核心（不经发送闸门）。
        let sell = c.state().strategies[&strategy()].runtime.cells[&GridId::new("920")]
            .round
            .as_ref()
            .unwrap()
            .sell_key
            .as_ref()
            .unwrap()
            .client_order_id
            .clone();
        let adapter = MockAdapter::new();
        adapter.push_submit(Ok(SubmitObservation::Accepted {
            key: OrderKey::new(account(), btc(), sell.clone(), Some("ex-sell".to_owned())),
        }));
        let mut placed = false;
        for _ in 0..4 {
            if let DispatchOutcome::Ready(item) = c.dispatch_next()
                && matches!(
                    item.action,
                    grid_core::model::event::ExternalAction::PlaceMakerOrder { .. }
                )
            {
                let out = runner
                    .run(&adapter, &account(), &btc(), &[(*item).clone()], "sell")
                    .unwrap();
                for event in &out.events {
                    c.submit(event.clone()).unwrap();
                }
                placed = true;
            }
        }
        assert!(placed);
    }
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let sell = c.state().strategies[&strategy()].runtime.cells[&GridId::new("920")]
        .round
        .as_ref()
        .unwrap()
        .sell_key
        .as_ref()
        .unwrap()
        .client_order_id
        .clone();
    // 用自定义 Adapter 返回扣 BNB 的卖单成交，并让查单显示已成交。
    let adapter = FeeAdapter::new(sell.clone());
    let out = recover_known_orders(&runner, &adapter, &mut c, &strategy(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    let rt = &c.state().strategies[&strategy()].runtime;
    assert!(
        rt.archived_rounds
            .iter()
            .any(|a| a.round.closed || a.round.fee_complete)
    );
    let _ = std::fs::remove_dir_all(&dir);

    struct FeeAdapter;
    impl FeeAdapter {
        fn new(_sell: String) -> Self {
            Self
        }
    }
    impl exchange_api::ExchangeAdapter for FeeAdapter {
        fn capabilities(&self) -> exchange_api::Capabilities {
            exchange_api::Capabilities::all()
        }
        fn instrument_rules<'a>(
            &'a self,
            _instrument: &'a InstrumentId,
        ) -> exchange_api::AdapterFuture<'a, InstrumentRules> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }
        fn best_book<'a>(
            &'a self,
            _instrument: &'a InstrumentId,
        ) -> exchange_api::AdapterFuture<'a, BookSnapshot> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }
        fn balances(&self) -> exchange_api::AdapterFuture<'_, Vec<BalanceSnapshot>> {
            Box::pin(async {
                Ok(vec![BalanceSnapshot {
                    asset: "USDT".to_owned(),
                    free: "1000".parse().unwrap(),
                    locked: "0".parse().unwrap(),
                }])
            })
        }
        fn estimate_fees<'a>(
            &'a self,
            _order: &'a exchange_api::OrderDraft,
        ) -> exchange_api::AdapterFuture<'a, grid_core::fees::FeeEstimate> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }
        fn validate_order<'a>(
            &'a self,
            _draft: &'a exchange_api::OrderDraft,
        ) -> exchange_api::AdapterFuture<'a, exchange_api::ValidationResult> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }
        fn place_maker<'a>(
            &'a self,
            _request: &'a exchange_api::PreparedOrder,
        ) -> exchange_api::AdapterFuture<'a, SubmitObservation> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }
        fn open_orders<'a>(
            &'a self,
            _instrument: &'a InstrumentId,
        ) -> exchange_api::AdapterFuture<'a, Vec<exchange_api::OrderSnapshot>> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }

        fn query_order<'a>(
            &'a self,
            key: &'a OrderKey,
        ) -> exchange_api::AdapterFuture<'a, QueryObservation> {
            Box::pin(async move {
                Ok(QueryObservation::Found(Box::new(OrderSnapshot {
                    original_qty: "0.1".parse().unwrap(),
                    side: grid_core::model::order::OrderSide::Sell,
                    price: "930".parse().unwrap(),
                    key: key.clone(),
                    status: OrderStatus::Filled,
                    filled_qty: "0.100".parse().unwrap(),
                    cumulative_quote: "93".parse().unwrap(),
                })))
            })
        }
        fn cancel_order<'a>(
            &'a self,
            _key: &'a OrderKey,
        ) -> exchange_api::AdapterFuture<'a, CancelObservation> {
            Box::pin(async { Err(exchange_api::AdapterError::Unsupported) })
        }
        fn order_fills<'a>(
            &'a self,
            query: &'a exchange_api::OrderFillQuery,
        ) -> exchange_api::AdapterFuture<'a, FillPage> {
            let cid = query.key.client_order_id.clone();
            Box::pin(async move {
                Ok(FillPage {
                    fills: vec![FillRecord {
                        fill_key: FillKey::new(account(), btc(), cid.clone(), "fx-bnb"),
                        qty: "0.100".parse().unwrap(),
                        quote: "93".parse().unwrap(),
                        fee: Some(ActualFee {
                            asset: FeeAsset::Third("BNB".to_owned()),
                            amount: Decimal::new(5, 4),
                            valuation: None,
                            recovered: true,
                        }),
                        at: TimestampMillis(1_000),
                    }],
                    next_cursor: None,
                    complete: true,
                })
            })
        }
        fn subscribe(
            &self,
            _request: exchange_api::SubscriptionRequest,
        ) -> exchange_api::AdapterFuture<'_, AdapterEventStream> {
            let _ = AdapterEvent::Health { connected: true };
            Box::pin(async { Ok(AdapterEventStream::new(vec![])) })
        }
    }
}
