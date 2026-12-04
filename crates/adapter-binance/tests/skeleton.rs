//! Task 1：配置显式化、凭证脱敏、能力声明。

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use exchange_api::{Capabilities, ExchangeAdapter};
use grid_core::model::ids::AccountKey;
use grid_core::model::market::MarketKind;

fn config(rest: &str, ws_streams: &str, ws_api: &str) -> BinanceConfig {
    BinanceConfig {
        account: AccountKey::new("binance", "sim-account", MarketKind::Spot),
        endpoints: Endpoints {
            rest: rest.to_owned(),
            ws_streams: ws_streams.to_owned(),
            ws_api: ws_api.to_owned(),
        },
        credentials: Credentials {
            api_key: "fake-key".to_owned(),
            api_secret: "fake-secret".to_owned(),
        },
        clock: Clock::fixed(1_700_000_000_000),
    }
}

#[test]
fn explicit_endpoints_are_required() {
    let good = config(
        "http://127.0.0.1:9000",
        "ws://127.0.0.1:9001",
        "ws://127.0.0.1:9002",
    );
    assert!(good.validate().is_ok());
    for (rest, streams, api) in [
        ("", "ws://127.0.0.1:9001", "ws://127.0.0.1:9002"),
        (
            "127.0.0.1:9000",
            "ws://127.0.0.1:9001",
            "ws://127.0.0.1:9002",
        ),
    ] {
        assert!(config(rest, streams, api).validate().is_err());
    }
}

#[test]
fn credentials_are_redacted_in_debug() {
    let cfg = config(
        "http://127.0.0.1:9000",
        "ws://127.0.0.1:9001",
        "ws://127.0.0.1:9002",
    );
    let rendered = format!("{cfg:?}");
    assert!(!rendered.contains("fake-key"));
    assert!(!rendered.contains("fake-secret"));
    assert!(rendered.contains("<redacted>"));
}

#[test]
fn skeleton_declares_all_required_capabilities() {
    let adapter = BinanceAdapter::new(config(
        "http://127.0.0.1:9000",
        "ws://127.0.0.1:9001",
        "ws://127.0.0.1:9002",
    ))
    .unwrap();
    assert_eq!(adapter.capabilities(), Capabilities::all());
    assert_eq!(adapter.clock().now_ms(), 1_700_000_000_000);
}

#[test]
fn invalid_config_is_rejected_before_any_client_is_built() {
    let mut cfg = config(
        "http://127.0.0.1:9000",
        "ws://127.0.0.1:9001",
        "ws://127.0.0.1:9002",
    );
    cfg.credentials.api_secret.clear();
    assert!(BinanceAdapter::new(cfg).is_err());
}

#[test]
fn rest_only_configuration_does_not_require_websocket_urls() {
    assert!(BinanceAdapter::new(config("http://127.0.0.1:9000", "", "")).is_ok());
}

#[test]
fn rest_endpoint_must_use_http_and_account_must_be_explicit() {
    for bad in [
        "ws://127.0.0.1:9000",
        "http://user:pass@127.0.0.1:9000",
        "http://@127.0.0.1:9000",
        "http://127.0.0.1:9000?k=v",
        "http://127.0.0.1:9000#frag",
        "http://127.0.0.1:9000 ",
        "http://127.0.0.1:9000\n",
        "http://127.0.0.1:",
        "http://:9000",
        "http://127.0.0.1:99999",
    ] {
        assert!(
            config(bad, "", "").validate().is_err(),
            "expected invalid endpoint: {bad}"
        );
    }
    assert!(config("https://[::1]:9000", "", "").validate().is_ok());
    let mut cfg = config("http://127.0.0.1:9000", "", "");
    cfg.account.account_id.clear();
    assert!(cfg.validate().is_err());
}

#[test]
fn explicit_request_timeout_must_be_positive_without_disclosing_configuration() {
    let mut cfg = config("http://127.0.0.1:9000", "", "");
    cfg.credentials.api_key = "FICTIONAL_TIMEOUT_KEY_SENTINEL".into();
    cfg.credentials.api_secret = "FICTIONAL_TIMEOUT_SECRET_SENTINEL".into();
    let Err(error) = BinanceAdapter::with_request_timeout(cfg, 0) else {
        panic!("zero request timeout must be rejected");
    };
    assert_eq!(
        error,
        adapter_binance::error::ConfigError::Invalid("request timeout must be positive".into())
    );
    for rendered in [error.to_string(), format!("{error:?}")] {
        assert!(!rendered.contains("FICTIONAL_TIMEOUT_KEY_SENTINEL"));
        assert!(!rendered.contains("FICTIONAL_TIMEOUT_SECRET_SENTINEL"));
    }
    assert!(
        BinanceAdapter::with_request_timeout(config("http://127.0.0.1:9000", "", ""), 1).is_ok()
    );
}
