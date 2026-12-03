//! Task 6：Binance Adapter + 本地模拟交易所 + grid-runtime 的独立端到端闭环。
//!
//! 场景：买单挂出 → 成交（扣 BTC 手续费）→ 按净到账挂卖单 → 恢复核实卖单成交
//! （扣 USDT 手续费）→ 结算关闭。全部对本地 HTTP/WS 模拟端点，无真实账户。

mod support;

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use exchange_api::{ExchangeAdapter, FillPage, FillRecord, OrderFillQuery};
use grid_core::fees::FeeAsset;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, BuyPoint, EnvironmentChange, EventId, ExternalAction, InputEvent,
    Observation,
};
use grid_core::model::ids::{
    AccountKey, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId, TimestampMillis,
};
use grid_core::model::market::MarketKind;
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::{FillObservation, StatusObservation};
use grid_core::model::state::OrderStatus;
use grid_runtime::{Coordinator, DispatchOutcome, RuntimeConfig, TaskRunner, recover_known_orders};
use support::{MockExchange, MockResponse, MockWs};

fn account() -> AccountKey {
    AccountKey::new("binance", "sim-account", MarketKind::Spot)
}
fn btc() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}
fn strategy() -> StrategyId {
    StrategyId::new("btc-grid")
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

fn adapter_config(http: &MockExchange, streams: &MockWs, api: &MockWs) -> BinanceConfig {
    BinanceConfig {
        account: account(),
        endpoints: Endpoints {
            rest: http.base_url.clone(),
            ws_streams: streams.url.clone(),
            ws_api: api.url.clone(),
        },
        credentials: Credentials {
            api_key: "fake-key".to_owned(),
            api_secret: "fake-secret".to_owned(),
        },
        clock: Clock::fixed(1_700_000_000_000),
    }
}

fn start() -> InputEvent {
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

fn book() -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new("ev-book"),
        strategy: strategy(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: btc(),
            best_bid: "919".parse().unwrap(),
            best_ask: "921".parse().unwrap(),
            received_at: TimestampMillis(1_000),
        }),
    }
}

fn order_response(client: &str, id: i64, status: &str, executed: &str) -> MockResponse {
    let (side, price, quantity) = if id == 43 {
        ("SELL", "930", "0.0999")
    } else {
        ("BUY", "920", "0.100")
    };
    MockResponse::json(
        200,
        &format!(
            r#"{{"symbol":"BTCUSDT","orderId":{id},"clientOrderId":"{client}","side":"{side}","price":"{price}","origQty":"{quantity}","executedQty":"{executed}","cummulativeQuoteQty":"92.00000000","status":"{status}"}}"#
        ),
    )
}

fn trade(
    order_id: i64,
    trade_id: i64,
    commission: &str,
    commission_asset: &str,
    qty: &str,
    quote: &str,
) -> String {
    format!(
        r#"{{"id":{trade_id},"orderId":{order_id},"symbol":"BTCUSDT","price":"920","qty":"{qty}","quoteQty":"{quote}","commission":"{commission}","commissionAsset":"{commission_asset}","time":1700000000000,"isBuyer":true,"isMaker":true}}"#
    )
}

fn observation_fill(record: &FillRecord) -> InputEvent {
    InputEvent::Observation {
        event_id: EventId::new(format!("fill-{}", record.fill_key.exchange_fill_id)),
        strategy: strategy(),
        observation: Observation::Fill(FillObservation {
            fill_key: record.fill_key.clone(),
            qty: record.qty,
            quote: record.quote,
            fee: record.fee.clone(),
        }),
    }
}

fn order_filled(client: &str, exchange_id: &str) -> InputEvent {
    InputEvent::Observation {
        event_id: EventId::new(format!("filled-{client}")),
        strategy: strategy(),
        observation: Observation::Order(StatusObservation {
            key: OrderKey::new(account(), btc(), client, Some(exchange_id.to_owned())),
            status: OrderStatus::Filled,
            cumulative_qty: Some("0.100".parse().unwrap()),
            action_key: ActionKey {
                run_id: RunId::new("run-1"),
                grid_id: GridId::new("920"),
                round_id: RoundId::new("r-0"),
                action: ActionKind::Query,
            },
        }),
    }
}

#[test]
fn end_to_end_buy_sell_settlement_over_local_mock_exchange() {
    let dir = std::env::temp_dir().join(format!("phase3-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 脚本顺序：买单 POST、买单成交、卖单 POST、恢复查单、卖单成交、余额。
    let http = MockExchange::start(vec![
        order_response("buy-920", 42, "NEW", "0"),
        MockResponse::json(
            200,
            &format!("[{}]", trade(42, 1, "0.0001", "BTC", "0.100", "92")),
        ),
        order_response("sell-1", 43, "NEW", "0"),
        // 恢复查单回执需要运行期生成的卖单客户端 ID，稍后 push_front 补齐。
        MockResponse::json(
            200,
            &format!("[{}]", trade(43, 2, "0.093", "USDT", "0.0999", "92")),
        ),
        MockResponse::json(
            200,
            r#"{"balances":[{"asset":"USDT","free":"1000","locked":"0"}]}"#,
        ),
    ]);
    let api_ws = MockWs::start(vec![]);
    let streams_ws = MockWs::start(vec![]);
    let adapter = BinanceAdapter::new(adapter_config(&http, &streams_ws, &api_ws)).unwrap();
    let runner = TaskRunner::new(16).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let (mut coord, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    coord.submit(start()).unwrap();
    coord.submit(book()).unwrap();

    // 1) 买单经 Binance Adapter 挂出。
    let DispatchOutcome::Ready(buy_action) = coord.dispatch_next() else {
        panic!("buy action must be ready");
    };
    let out = runner
        .run(
            &adapter,
            &account(),
            &btc(),
            &[(*buy_action).clone()],
            "buy",
        )
        .unwrap();
    assert!(out.failed.is_empty());
    for event in &out.events {
        coord.submit(event.clone()).unwrap();
    }

    // 2) 成交明细（扣 BTC 手续费）→ 核心按净到账记来源。
    let buy_key = OrderKey::new(account(), btc(), "buy-920", Some("42".to_owned()));
    let buy_fills: FillPage = rt
        .block_on(adapter.order_fills(&OrderFillQuery {
            key: buy_key.clone(),
            cursor: None,
        }))
        .unwrap();
    assert_eq!(
        buy_fills.fills[0].fee.as_ref().unwrap().asset,
        FeeAsset::Base
    );
    coord.submit(observation_fill(&buy_fills.fills[0])).unwrap();
    coord.submit(order_filled("buy-920", "42")).unwrap();
    let round = coord.state().strategies[&strategy()].runtime.cells[&GridId::new("920")]
        .round
        .as_ref()
        .unwrap();
    assert_eq!(
        round.batch_qty.get().to_string(),
        "0.0999",
        "source is net received base"
    );
    let sell_client = round.sell_key.as_ref().unwrap().client_order_id.clone();

    // 3) 卖单经 Binance Adapter 挂出，数量不得超过净到账。
    let mut sell_placed = false;
    for _ in 0..4 {
        if let DispatchOutcome::Ready(item) = coord.dispatch_next()
            && matches!(&item.action, ExternalAction::PlaceMakerOrder { side, .. } if *side == grid_core::model::order::OrderSide::Sell)
        {
            let sell_out = runner
                .run(&adapter, &account(), &btc(), &[(*item).clone()], "sell")
                .unwrap();
            assert!(sell_out.failed.is_empty());
            for event in &sell_out.events {
                coord.submit(event.clone()).unwrap();
            }
            sell_placed = true;
        }
    }
    assert!(sell_placed, "sell must pass the dispatch gate");
    let sell_request = http
        .requests()
        .iter()
        .find(|r| r.method == "POST" && r.target.contains("side=SELL"))
        .expect("sell POST recorded")
        .clone();
    assert!(sell_request.target.contains("type=LIMIT_MAKER"));
    assert!(sell_request.target.contains("quantity=0.0999"));
    assert!(
        sell_request.target.contains(&sell_client),
        "sell uses the committed client id"
    );

    // 4) 恢复核实卖单成交与费用，完成结算。
    // 查单回执必须携带运行期真实客户端 ID，否则会被按错配回执拒绝。
    // 标准 QueryFillDetails 只带客户端 ID，Adapter 会先查单换取交易所订单 ID。
    http.push_front_response(order_response(&sell_client, 43, "FILLED", "0.09990000"));
    http.push_front_response(order_response(&sell_client, 43, "FILLED", "0.09990000"));
    let out =
        recover_known_orders(&runner, &adapter, &mut coord, &strategy(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    let rt_state = &coord.state().strategies[&strategy()].runtime;
    assert!(
        rt_state
            .archived_rounds
            .iter()
            .any(|r| r.round.closed || r.round.fee_complete),
        "sell share with quote fee must settle"
    );

    // 断言没有把凭证写进任何请求体或错误文本。
    for request in http.requests() {
        assert!(!request.body.contains("fake-secret"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A35：maker 明确拒单不降级为 taker；结果未知先查原请求（A14）。
#[test]
fn maker_rejection_and_unknown_result_are_not_confused() {
    let dir = std::env::temp_dir().join(format!("phase3-e2e-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let http = MockExchange::start(vec![
        MockResponse::binance_error(400, -2010, "Order would immediately match and take."),
        MockResponse::json(503, "{}"),
        order_response("buy-920", 42, "FILLED", "0.10000000"),
    ]);
    let api_ws = MockWs::start(vec![]);
    let streams_ws = MockWs::start(vec![]);
    let adapter = BinanceAdapter::new(adapter_config(&http, &streams_ws, &api_ws)).unwrap();
    let runner = TaskRunner::new(8).unwrap();

    let (mut coord, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    coord.submit(start()).unwrap();
    coord.submit(book()).unwrap();
    let DispatchOutcome::Ready(action) = coord.dispatch_next() else {
        panic!("buy ready");
    };
    // 第一次：明确拒单。
    let out = runner
        .run(&adapter, &account(), &btc(), &[(*action).clone()], "reject")
        .unwrap();
    assert!(matches!(
        out.events.as_slice(),
        [InputEvent::Control {
            command: grid_core::model::event::ControlCommand::ActionResult {
                outcome: grid_core::model::event::ActionOutcome::DefinitivelyRejected,
                ..
            },
            ..
        }]
    ));
    // 第二次：结果未知。
    let out = runner
        .run(
            &adapter,
            &account(),
            &btc(),
            &[(*action).clone()],
            "unknown",
        )
        .unwrap();
    assert!(matches!(
        out.events.as_slice(),
        [InputEvent::Control {
            command: grid_core::model::event::ControlCommand::ActionResult {
                outcome: grid_core::model::event::ActionOutcome::SentUnknown,
                ..
            },
            ..
        }]
    ));
    // 查原请求，不换 ID 重发：请求里始终只有 buy-920。
    let key = OrderKey::new(account(), btc(), "buy-920", None);
    let query = ExternalAction::QueryOrder {
        action_key: ActionKey {
            run_id: RunId::new("run-1"),
            grid_id: GridId::new("920"),
            round_id: RoundId::new("r-0"),
            action: ActionKind::Query,
        },
        key,
    };
    let out = runner
        .run(
            &adapter,
            &account(),
            &btc(),
            &[grid_runtime::QueuedAction {
                strategy: strategy(),
                action: query,
                prepared_at_ms: 1_000,
            }],
            "verify",
        )
        .unwrap();
    assert!(out.failed.is_empty());
    assert!(
        http.requests()
            .iter()
            .filter(|r| r.method == "POST")
            .all(|r| r.target.contains("newClientOrderId=buy-920"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}
