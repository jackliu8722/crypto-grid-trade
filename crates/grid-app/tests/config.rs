mod common;

use common::VALID;
use grid_app::prepare_config;

fn checked(input: &str) -> grid_app::PreparedConfig {
    prepare_config(input, |_| true).unwrap()
}

fn fingerprint(input: &str) -> String {
    checked(input).strategies[0]
        .polling
        .config_fingerprint
        .clone()
}

fn add_strategy(input: &str, strategy: &str) -> String {
    format!("{input}\n[[strategies]]{strategy}")
}

fn strategy_fields() -> &'static str {
    VALID.split("[[strategies]]").nth(1).unwrap()
}

#[test]
fn prepares_complete_local_config() {
    let config = prepare_config(VALID, |_| true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(config.accounts.len(), 1);
    assert_eq!(config.strategies.len(), 1);
    assert_eq!(config.data_dir, std::path::PathBuf::from("."));
    assert_eq!(config.strategies[0].polling.poll_interval_ms, 3000);
    assert_eq!(config.strategies[0].polling.strategy.reprice_wait_ms, 60000);
    assert_eq!(config.strategies[0].polling.request_timeout_ms, 2000);
    assert_eq!(config.strategies[0].polling.book_max_age_ms, 5000);
}

#[test]
fn rejects_unknown_fields_and_missing_budget_without_echoing_input() {
    for input in [
        format!("unexpected_sensitive_field = 'SENSITIVE_SENTINEL'\n{VALID}"),
        format!("{VALID}\napi_secret = 'SENSITIVE_SENTINEL'"),
        VALID.replace(
            "api_key_env = \"GRID_TEST_KEY\"",
            "api_key_env = 'GRID_TEST_KEY'\napi_key_env = 'SENSITIVE_SENTINEL'",
        ),
        VALID.replace("enabled = true", "enabled = 'SENSITIVE_SENTINEL'"),
        VALID.replace(
            "strategy_budget = \"100\"",
            "strategy_budget = \"SENSITIVE_SENTINEL",
        ),
        VALID.replace("strategy_budget = \"100\"", ""),
        VALID.replace(
            "sell_ratio = \"0.99\"",
            "sell_ratio = \"SENSITIVE_SENTINEL\"",
        ),
    ] {
        let Err(error) = prepare_config(&input, |_| true) else {
            panic!("invalid input accepted");
        };
        assert!(!error.to_string().contains("SENSITIVE_SENTINEL"));
        assert!(!format!("{error:?}").contains("SENSITIVE_SENTINEL"));
    }
}

#[test]
fn rejects_missing_credentials_even_with_disabled_strategy() {
    assert!(
        prepare_config(&VALID.replace("enabled = true", "enabled = false"), |_| {
            false
        })
        .is_err()
    );
}

#[test]
fn every_field_except_the_two_documented_timers_is_required() {
    for line in VALID.lines().filter(|line| line.contains(" = ")) {
        assert!(
            prepare_config(&VALID.replace(line, ""), |_| true).is_err(),
            "missing field accepted: {line}"
        );
    }
}

#[test]
fn rejects_invalid_business_values_and_zero_timers() {
    for (old, new) in [
        ("lower_price = \"100\"", "lower_price = \"200\""),
        ("upper_price = \"200\"", "upper_price = \"50\""),
        ("grid_count = 10", "grid_count = 0"),
        ("grid_quote_amount = \"10\"", "grid_quote_amount = \"0\""),
        ("initial_buy_levels = 2", "initial_buy_levels = 0"),
        ("strategy_budget = \"100\"", "strategy_budget = \"0\""),
        ("sell_ratio = \"0.99\"", "sell_ratio = \"0\""),
        ("sell_ratio = \"0.99\"", "sell_ratio = \"1.01\""),
        ("grid_mode = \"arithmetic\"", "grid_mode = \"unknown\""),
        ("request_timeout_ms = 2000", "request_timeout_ms = 0"),
        ("book_max_age_ms = 5000", "book_max_age_ms = 0"),
    ] {
        assert!(
            prepare_config(&VALID.replace(old, new), |_| true).is_err(),
            "{new}"
        );
    }
    for timer in ["poll_interval_ms", "reprice_wait_ms"] {
        assert!(prepare_config(&format!("{VALID}\n{timer} = 0\n"), |_| true).is_err());
    }
    // N can exceed available buy points: selection reports a gap instead of changing config.
    assert!(
        prepare_config(
            &VALID.replace("initial_buy_levels = 2", "initial_buy_levels = 20"),
            |_| true
        )
        .is_ok()
    );
}

#[test]
fn rejects_float_or_inexact_asset_numbers() {
    for field in [
        "lower_price",
        "upper_price",
        "grid_quote_amount",
        "sell_ratio",
        "strategy_budget",
    ] {
        let old = VALID
            .lines()
            .find(|line| line.starts_with(&format!("{field} = ")))
            .unwrap();
        for value in ["0.12345678901234567890123456789", "0.99", "1"] {
            let replacement = if value.len() > 20 {
                format!("{field} = \"{value}\"")
            } else {
                format!("{field} = {value}")
            };
            assert!(
                prepare_config(&VALID.replace(old, &replacement), |_| true).is_err(),
                "{field}"
            );
        }
    }
}

#[test]
fn rejects_unsafe_identity_and_non_spot_exchange() {
    for (old, new) in [
        ("strategy_id = \"btc\"", "strategy_id = \"../btc\""),
        ("account_id = \"primary\"", "account_id = \"..\""),
        ("exchange_id = \"binance\"", "exchange_id = \"other\""),
        ("market = \"spot\"", "market = \"perpetual\""),
        ("base_asset = \"BTC\"", "base_asset = \"btc\""),
        ("base_asset = \"BTC\"", "base_asset = \"USDT\""),
        ("quote_asset = \"USDT\"", "quote_asset = \"../USDT\""),
        (
            "client_order_prefix = \"btc-\"",
            "client_order_prefix = \"\"",
        ),
        (
            "client_order_prefix = \"btc-\"",
            "client_order_prefix = \"bad prefix\"",
        ),
        ("data_dir = \".\"", "data_dir = \"\""),
        (
            "api_key_env = \"GRID_TEST_KEY\"",
            "api_key_env = \"bad=reference\"",
        ),
    ] {
        assert!(
            prepare_config(&VALID.replace(old, new), |_| true).is_err(),
            "{new}"
        );
    }
    let bad_reference = VALID.replacen("account_id = \"primary\"", "account_id = \"missing\"", 1);
    assert!(prepare_config(&bad_reference, |_| true).is_err());
}

#[test]
fn storage_identities_match_the_existing_64_byte_boundary() {
    for field in ["account_id", "strategy_id"] {
        let old = VALID
            .lines()
            .find(|line| line.starts_with(&format!("{field} = ")))
            .unwrap();
        let at_limit = VALID.replace(old, &format!("{field} = \"{}\"", "a".repeat(64)));
        assert!(prepare_config(&at_limit, |_| true).is_ok());
        let too_long = VALID.replace(old, &format!("{field} = \"{}\"", "a".repeat(65)));
        assert!(prepare_config(&too_long, |_| true).is_err(), "{field}");
    }
}

#[test]
fn rejects_empty_lists_and_duplicate_account_identity() {
    assert!(prepare_config("data_dir = '.'\naccounts = []\nstrategies = []", |_| true).is_err());
    let accounts = VALID.split("[[strategies]]").next().unwrap();
    let account = accounts.split("[[accounts]]").nth(1).unwrap();
    let input = VALID.replace(
        "[[strategies]]",
        &format!("[[accounts]]{account}\n[[strategies]]"),
    );
    assert!(prepare_config(&input, |_| true).is_err());
}

#[test]
fn rejects_duplicate_strategy_or_instrument_and_overlapping_prefixes_including_disabled() {
    for fields in [
        strategy_fields().to_owned(),
        strategy_fields()
            .replace("strategy_id = \"btc\"", "strategy_id = \"second\"")
            .replace(
                "client_order_prefix = \"btc-\"",
                "client_order_prefix = \"second-\"",
            ),
        strategy_fields()
            .replace("strategy_id = \"btc\"", "strategy_id = \"second\"")
            .replace("base_asset = \"BTC\"", "base_asset = \"ETH\""),
        strategy_fields()
            .replace("strategy_id = \"btc\"", "strategy_id = \"second\"")
            .replace("base_asset = \"BTC\"", "base_asset = \"ETH\"")
            .replace(
                "client_order_prefix = \"btc-\"",
                "client_order_prefix = \"btc-sub-\"",
            )
            .replace("enabled = true", "enabled = false"),
    ] {
        assert!(prepare_config(&add_strategy(VALID, &fields), |_| true).is_err());
    }
    let independent = strategy_fields()
        .replace("strategy_id = \"btc\"", "strategy_id = \"eth\"")
        .replace("base_asset = \"BTC\"", "base_asset = \"ETH\"")
        .replace(
            "client_order_prefix = \"btc-\"",
            "client_order_prefix = \"eth-\"",
        );
    assert_eq!(
        checked(&add_strategy(VALID, &independent)).strategies.len(),
        2
    );
}

#[test]
fn allows_same_instrument_and_prefix_on_distinct_accounts() {
    let account = VALID
        .split("[[accounts]]")
        .nth(1)
        .unwrap()
        .split("[[strategies]]")
        .next()
        .unwrap()
        .replace("account_id = \"primary\"", "account_id = \"secondary\"");
    let input = VALID.replace(
        "[[strategies]]",
        &format!("[[accounts]]{account}\n[[strategies]]"),
    );
    let strategy = strategy_fields()
        .replace("strategy_id = \"btc\"", "strategy_id = \"second\"")
        .replace("account_id = \"primary\"", "account_id = \"secondary\"");
    let result = checked(&add_strategy(&input, &strategy));
    assert_eq!(result.accounts.len(), 2);
    assert_eq!(result.strategies.len(), 2);
}

#[test]
fn rejects_endpoint_auth_query_fragment_and_non_http_schemes_without_echo() {
    for endpoint in [
        "http://SENSITIVE_SENTINEL@example.test",
        "http://@example.test",
        "http://name:SENSITIVE_SENTINEL@example.test",
        "http://example.test?signature=SENSITIVE_SENTINEL",
        "http://example.test#SENSITIVE_SENTINEL",
        "file:///SENSITIVE_SENTINEL",
        "SENSITIVE_SENTINEL",
        "http:example.test",
        " http://example.test",
        "http://example.test\n",
    ] {
        let error =
            prepare_config(&VALID.replace("http://127.0.0.1:1", endpoint), |_| true).unwrap_err();
        assert!(!format!("{error:?} {error}").contains("SENSITIVE_SENTINEL"));
    }
}

#[test]
fn fingerprint_is_versioned_normalized_and_ignores_non_business_settings() {
    let original = fingerprint(VALID);
    assert!(original.starts_with("v1:"));
    assert_eq!(original.len(), 67);
    // Independent v1 fixture fixes the byte encoding across future refactors.
    assert_eq!(
        original,
        "v1:6a648a8476c2f72a2254105ec99b4d9a1e24be63281275822339a50d4fc93a7e"
    );
    for changed in [
        VALID.replace("lower_price = \"100\"", "lower_price = \"100.00\""),
        VALID.replace("sell_ratio = \"0.99\"", "sell_ratio = \"0.9900\""),
        VALID.replace("enabled = true", "enabled = false"),
        VALID.replace("data_dir = \".\"", "data_dir = \"different-data\""),
        VALID.replace("http://127.0.0.1:1", "https://example.test/api"),
        VALID
            .replace("GRID_TEST_KEY", "DIFFERENT_KEY")
            .replace("GRID_TEST_SECRET", "DIFFERENT_SECRET"),
        VALID.replace("request_timeout_ms = 2000", "request_timeout_ms = 4000"),
        VALID.replace("book_max_age_ms = 5000", "book_max_age_ms = 1000"),
        format!("{VALID}\npoll_interval_ms = 3000\nreprice_wait_ms = 60000"),
    ] {
        assert_eq!(fingerprint(&changed), original);
    }
}

#[test]
fn fingerprint_changes_for_identity_grid_strategy_and_business_timing() {
    let original = fingerprint(VALID);
    for (old, new) in [
        ("strategy_id = \"btc\"", "strategy_id = \"second\""),
        ("account_id = \"primary\"", "account_id = \"secondary\""),
        ("base_asset = \"BTC\"", "base_asset = \"ETH\""),
        ("quote_asset = \"USDT\"", "quote_asset = \"USDC\""),
        (
            "client_order_prefix = \"btc-\"",
            "client_order_prefix = \"second-\"",
        ),
        ("lower_price = \"100\"", "lower_price = \"101\""),
        ("upper_price = \"200\"", "upper_price = \"201\""),
        ("grid_count = 10", "grid_count = 11"),
        ("grid_mode = \"arithmetic\"", "grid_mode = \"geometric\""),
        ("grid_quote_amount = \"10\"", "grid_quote_amount = \"11\""),
        ("initial_buy_levels = 2", "initial_buy_levels = 3"),
        ("sell_ratio = \"0.99\"", "sell_ratio = \"0.98\""),
        ("strategy_budget = \"100\"", "strategy_budget = \"101\""),
    ] {
        assert_ne!(fingerprint(&VALID.replace(old, new)), original, "{new}");
    }
    for timer in ["poll_interval_ms", "reprice_wait_ms"] {
        assert_ne!(fingerprint(&format!("{VALID}\n{timer} = 9000")), original);
    }
    let left = VALID
        .replace("account_id = \"primary\"", "account_id = \"a\"")
        .replace("strategy_id = \"btc\"", "strategy_id = \"bc\"");
    let right = VALID
        .replace("account_id = \"primary\"", "account_id = \"ab\"")
        .replace("strategy_id = \"btc\"", "strategy_id = \"c\"");
    assert_ne!(fingerprint(&left), fingerprint(&right));
}

#[test]
fn debug_and_environment_errors_do_not_reveal_config_or_reference_values() {
    let source = VALID.replace("GRID_TEST_SECRET", "SENSITIVE_SENTINEL");
    let config = checked(&source);
    let debug = format!(
        "{config:?} {:?} {:?}",
        config.accounts[0], config.strategies[0]
    );
    assert!(!debug.contains("SENSITIVE_SENTINEL"));
    assert!(!debug.contains("http://"));
    let error = prepare_config(&source, |_| false).unwrap_err();
    assert!(!format!("{error:?} {error}").contains("SENSITIVE_SENTINEL"));
}

#[test]
fn example_config_file_passes_local_validation() {
    const EXAMPLE: &str = include_str!("../../../examples/grid.example.toml");
    for forbidden in [
        "api.binance.com",
        "testnet.binance",
        "X-MBX-APIKEY",
        "signature=",
    ] {
        assert!(!EXAMPLE.contains(forbidden), "unexpected `{forbidden}`");
    }
    let missing = prepare_config(EXAMPLE, |_| false).unwrap_err();
    assert_eq!(
        missing,
        grid_app::ConfigError::MissingEnvironment("api_key_env")
    );

    let config = prepare_config(EXAMPLE, |name| {
        matches!(
            name,
            "BINANCE_PRIMARY_API_KEY" | "BINANCE_PRIMARY_API_SECRET"
        )
    })
    .unwrap();
    assert_eq!(config.accounts.len(), 1);
    assert_eq!(config.accounts[0].key.account_id, "primary");
    assert_eq!(config.strategies.len(), 1);
    assert_eq!(config.strategies[0].strategy_id, "btc_usdt_grid");
    assert_eq!(config.strategies[0].polling.poll_interval_ms, 3000);
    assert_eq!(config.strategies[0].polling.strategy.reprice_wait_ms, 60000);
}
