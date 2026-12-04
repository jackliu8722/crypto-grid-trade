mod common;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;

use adapter_binance::config::Clock;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use grid_app::ConfigError;
use grid_app::startup::prepare_startup;
use grid_core::model::ids::InstrumentId;
use grid_core::model::market::MarketKind;
use mock_http::{MockExchange, MockResponse};

fn two_accounts() -> String {
    let second = common::VALID
        .split_once("[[accounts]]")
        .unwrap()
        .1
        .replace("primary", "secondary")
        .replace("strategy_id = \"btc\"", "strategy_id = \"secondary-btc\"");
    format!("{}\n[[accounts]]{second}", common::VALID)
}

#[test]
fn invalid_local_config_never_reads_credentials() {
    for (input, expected) in [
        ("[invalid".to_owned(), ConfigError::Parse),
        (
            common::VALID.replace("grid_count = 10", "grid_count = 0"),
            ConfigError::Invalid("grid"),
        ),
        (
            common::VALID.replace("strategy_budget = \"100\"", "strategy_budget = \"0\""),
            ConfigError::Invalid("strategy"),
        ),
    ] {
        let mut reads = 0;
        let result = prepare_startup(
            &input,
            |_| {
                reads += 1;
                Some("FICTIONAL_STARTUP_CREDENTIAL_SENTINEL".into())
            },
            Clock::fixed(123_456),
        );
        assert_eq!(result.unwrap_err(), expected);
        assert_eq!(
            reads, 0,
            "local validation must precede credential resolution"
        );
    }
}

#[test]
fn shared_environment_references_are_read_once_even_across_credential_fields() {
    for same_reference in [false, true] {
        let input = if same_reference {
            two_accounts().replace("GRID_TEST_SECRET", "GRID_TEST_KEY")
        } else {
            two_accounts()
        };
        let mut reads = BTreeMap::new();
        let startup = prepare_startup(
            &input,
            |name| {
                *reads.entry(name.to_owned()).or_insert(0) += 1;
                Some("FICTIONAL_SHARED_CREDENTIAL_SENTINEL".into())
            },
            Clock::fixed(123_456),
        )
        .unwrap();
        assert_eq!(startup.config.accounts.len(), 2);
        assert_eq!(startup.config.strategies.len(), 2);
        assert_eq!(reads.len(), if same_reference { 1 } else { 2 });
        assert!(reads.values().all(|count| *count == 1));
        assert_eq!(
            format!("{:?}", Ok::<_, ConfigError>(&startup)),
            "Ok(Startup { .. })"
        );
    }
}

#[test]
fn missing_or_empty_credentials_are_static_errors_before_network_or_file_writes() {
    static NEXT_PATH: AtomicU64 = AtomicU64::new(0);
    let server = MockExchange::start(vec![]);
    for missing in [
        "GRID_TEST_KEY",
        "GRID_TEST_SECRET",
        "LATER_KEY",
        "LATER_SECRET",
    ] {
        for empty in [false, true] {
            let root = std::path::Path::new("/tmp").join(format!(
                "grid-app-credentials-{}-{}",
                std::process::id(),
                NEXT_PATH.fetch_add(1, Ordering::Relaxed),
            ));
            assert!(!root.exists());
            let input = two_accounts();
            let (first_account, second_account) = input.rsplit_once("[[accounts]]").unwrap();
            let input = format!(
                "{first_account}[[accounts]]{}",
                second_account
                    .replace("GRID_TEST_KEY", "LATER_KEY")
                    .replace("GRID_TEST_SECRET", "LATER_SECRET")
            )
            .replace("http://127.0.0.1:1", &server.base_url)
            .replace(
                "data_dir = \".\"",
                &format!("data_dir = '{}'", root.display()),
            );
            let result = prepare_startup(
                &input,
                |name| {
                    if name == missing {
                        empty.then(String::new)
                    } else {
                        Some("FICTIONAL_PRIVATE_CREDENTIAL_SENTINEL".into())
                    }
                },
                Clock::fixed(123_456),
            );
            let error = result.as_ref().unwrap_err();
            assert_eq!(
                *error,
                ConfigError::MissingEnvironment(if missing.ends_with("SECRET") {
                    "api_secret_env"
                } else {
                    "api_key_env"
                })
            );
            for rendered in [format!("{result:?}"), error.to_string()] {
                assert!(!rendered.contains(missing));
                assert!(!rendered.contains("SENTINEL"));
                assert!(!rendered.contains(&*root.to_string_lossy()));
            }
            assert!(!root.exists(), "startup must not create the data directory");
            assert!(server.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn owned_adapters_use_each_account_endpoint_and_the_same_injected_clock() {
    let exchange_info = || {
        MockResponse::json(
            200,
            r#"{"rateLimits":[{"rateLimitType":"REQUEST_WEIGHT","interval":"MINUTE","intervalNum":1,"limit":6000},{"rateLimitType":"ORDERS","interval":"SECOND","intervalNum":10,"limit":100}],"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","isSpotTradingAllowed":true,"permissions":[],"permissionSets":[["SPOT"]],"orderTypes":["LIMIT_MAKER"],"filters":[{"filterType":"PRICE_FILTER","minPrice":"0","maxPrice":"0","tickSize":"0.01"},{"filterType":"LOT_SIZE","minQty":"0.001","maxQty":"1000","stepSize":"0.001"},{"filterType":"NOTIONAL","minNotional":"1","maxNotional":"1000000"}]}]}"#,
        )
    };
    let response = || {
        MockResponse::json(
            200,
            r#"[{"symbol":"BTCUSDT","orderId":42,"clientOrderId":"startup-client","side":"BUY","price":"920","origQty":"0.1","executedQty":"0","cummulativeQuoteQty":"0","status":"NEW"}]"#,
        )
    };
    let first = MockExchange::start(vec![exchange_info(), response(), response()]);
    let second = MockExchange::start(vec![response(), response()]);
    let input = two_accounts()
        .replacen("http://127.0.0.1:1", &first.base_url, 1)
        .replace("http://127.0.0.1:1", &second.base_url);
    let now = Arc::new(AtomicU64::new(123_456));
    let clock_now = now.clone();
    let startup = prepare_startup(
        &input,
        |_| Some(" ".into()),
        Clock::new(Arc::new(move || clock_now.load(Ordering::Relaxed))),
    )
    .unwrap();
    assert_eq!(format!("{startup:?}"), "Startup { .. }");
    assert!(first.requests().is_empty());
    assert!(second.requests().is_empty());
    assert_eq!(startup.adapters.len(), 2);
    assert!(!startup.rate_limiter.is_initialized());
    let instrument = InstrumentId::new("BTC", "USDT", MarketKind::Spot);
    // Shared rate limiter blocks ordinary calls before exchangeInfo bootstrap.
    for account in &startup.config.accounts {
        assert!(matches!(
            startup.adapters[&account.key]
                .open_orders(&instrument)
                .await,
            Err(exchange_api::AdapterError::LocalDeferred { .. })
        ));
    }
    assert!(first.requests().is_empty());
    assert!(second.requests().is_empty());
    // One bootstrap on account 1 initializes the shared limiter for both accounts.
    startup.adapters[&startup.config.accounts[0].key]
        .instrument_rules(&instrument)
        .await
        .unwrap();
    assert!(startup.rate_limiter.is_initialized());
    for timestamp in [123_456, 234_567] {
        now.store(timestamp, Ordering::Relaxed);
        for account in &startup.config.accounts {
            let orders = startup.adapters[&account.key]
                .open_orders(&instrument)
                .await
                .unwrap();
            assert_eq!(orders.len(), 1);
            assert_eq!(orders[0].key.account, account.key);
        }
    }
    let first_open: Vec<_> = first
        .requests()
        .into_iter()
        .filter(|r| r.target.starts_with("/api/v3/openOrders?"))
        .collect();
    let second_open = second.requests();
    for requests in [&first_open, &second_open] {
        assert_eq!(requests.len(), 2);
        for (request, timestamp) in requests.iter().zip([123_456, 234_567]) {
            assert_eq!(request.method, "GET");
            assert!(request.target.starts_with("/api/v3/openOrders?"));
            assert!(request.target.contains(&format!("timestamp={timestamp}")));
            assert!(request.target.contains("symbol=BTCUSDT"));
        }
    }
}
