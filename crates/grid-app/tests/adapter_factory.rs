mod common;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;

use adapter_binance::config::{Clock, Credentials};
use exchange_api::{AdapterError, ExchangeAdapter};
use grid_app::prepare_config;
use grid_core::model::ids::InstrumentId;
use grid_core::model::market::MarketKind;
use mock_http::{MockExchange, MockResponse};
use std::time::Duration;

fn credentials() -> Credentials {
    Credentials {
        api_key: "FICTIONAL_FACTORY_KEY_SENTINEL".into(),
        api_secret: "FICTIONAL_FACTORY_SECRET_SENTINEL".into(),
    }
}

#[tokio::test]
async fn prepared_account_factory_uses_endpoint_account_clock_and_http_timeout() {
    let server = MockExchange::start(vec![
        MockResponse::json(
            200,
            r#"[{"symbol":"BTCUSDT","orderId":42,"clientOrderId":"factory-client","side":"BUY","price":"920","origQty":"0.1","executedQty":"0","cummulativeQuoteQty":"0","status":"NEW"}]"#,
        ),
        MockResponse::timeout(),
    ]);
    let input = common::VALID
        .replace("http://127.0.0.1:1", &server.base_url)
        .replace("request_timeout_ms = 2000", "request_timeout_ms = 100")
        .replace("GRID_TEST_KEY", "FICTIONAL_KEY_ENV_SENTINEL")
        .replace("GRID_TEST_SECRET", "FICTIONAL_SECRET_ENV_SENTINEL");
    let prepared = prepare_config(&input, |_| true).unwrap();
    let account = &prepared.accounts[0];
    let adapter = account
        .binance_adapter(credentials(), Clock::fixed(123_456))
        .unwrap();
    let instrument = InstrumentId::new("BTC", "USDT", MarketKind::Spot);
    let orders = adapter.open_orders(&instrument).await.unwrap();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].key.account, account.key);
    assert_eq!(orders[0].key.client_order_id, "factory-client");
    assert_eq!(adapter.clock().now_ms(), 123_456);
    let result = tokio::time::timeout(Duration::from_secs(2), adapter.open_orders(&instrument))
        .await
        .expect("prepared request timeout must reach the SDK HTTP client");
    assert!(matches!(result, Err(AdapterError::Unavailable(_))));
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "each SDK call must send exactly once");
    for request in requests {
        assert_eq!(request.method, "GET");
        assert!(request.target.starts_with("/api/v3/openOrders?"));
        assert!(request.target.contains("timestamp=123456"));
        assert!(request.target.contains("symbol=BTCUSDT"));
    }
    for rendered in [
        format!("{result:?}"),
        format!("{account:?}"),
        format!("{:?}", adapter.config()),
    ] {
        for sensitive in [
            "FICTIONAL_FACTORY_KEY_SENTINEL",
            "FICTIONAL_FACTORY_SECRET_SENTINEL",
            "FICTIONAL_KEY_ENV_SENTINEL",
            "FICTIONAL_SECRET_ENV_SENTINEL",
        ] {
            assert!(!rendered.contains(sensitive));
        }
    }
}

#[test]
fn factory_rejects_invalid_inputs_with_static_redacted_errors() {
    for invalid in ["timeout", "credentials", "endpoint"] {
        let mut prepared = prepare_config(common::VALID, |_| true).unwrap();
        let account = &mut prepared.accounts[0];
        account.api_key_env = "FICTIONAL_KEY_ENV_SENTINEL".into();
        account.api_secret_env = "FICTIONAL_SECRET_ENV_SENTINEL".into();
        let mut injected = credentials();
        match invalid {
            "timeout" => account.request_timeout_ms = 0,
            "credentials" => injected.api_secret.clear(),
            _ => account.rest_endpoint = "FICTIONAL_ENDPOINT_SENTINEL".into(),
        }
        let Err(error) = account.binance_adapter(injected, Clock::fixed(123_456)) else {
            panic!("invalid {invalid} accepted");
        };
        assert_eq!(error, grid_app::ConfigError::Invalid("binance adapter"));
        for rendered in [error.to_string(), format!("{error:?}")] {
            assert!(!rendered.contains("SENTINEL"));
        }
    }
}
