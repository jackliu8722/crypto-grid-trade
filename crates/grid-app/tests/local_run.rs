mod common;
#[allow(dead_code)] // Shared venue helpers also support unrelated Adapter scenarios.
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)] // Shared venue helpers also support unrelated Adapter scenarios.
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use grid_app::bootstrap::{BootstrappedAccount, bootstrap_account};
use grid_app::{PreparedConfig, prepare_config};
use grid_core::model::ids::TimestampMillis;
use grid_runtime::executor::StrategyStatus;
use grid_store::state_file::{AccountIdentity, AccountStateLayout, StateRoot};
use stateful_http::Venue;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

struct Fixture {
    path: PathBuf,
    root: Arc<StateRoot>,
    config: PreparedConfig,
    venue: Venue,
    adapter: BinanceAdapter,
}
impl Fixture {
    async fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "grid-app-local-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let input = common::VALID
            .replace("lower_price = \"100\"", "lower_price = \"900\"")
            .replace("upper_price = \"200\"", "upper_price = \"960\"")
            .replace("grid_count = 10", "grid_count = 6")
            .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
            .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"");
        let config = prepare_config(&input, |_| true).unwrap();
        let venue = Venue::new();
        venue.symbol("BTCUSDT", "BTC");
        let adapter = adapter(&config, &venue, 0);
        let root_path = path.clone();
        let root = Arc::new(
            tokio::task::spawn_blocking(move || StateRoot::create(root_path))
                .await
                .unwrap()
                .unwrap(),
        );
        Self {
            path,
            root,
            config,
            venue,
            adapter,
        }
    }
    async fn bootstrap(
        &self,
    ) -> Result<Option<BootstrappedAccount>, grid_app::bootstrap::BootstrapError> {
        bootstrap_account(
            self.root.clone(),
            &self.config.accounts[0],
            self.config.strategies.iter(),
            &self.adapter,
            || TimestampMillis(100_000),
        )
        .await
    }
    fn layout(&self) -> AccountStateLayout {
        AccountStateLayout::new(&self.path, &identity()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
fn identity() -> AccountIdentity {
    AccountIdentity {
        exchange_id: "binance".into(),
        account_id: "primary".into(),
    }
}
fn adapter(config: &PreparedConfig, venue: &Venue, account: usize) -> BinanceAdapter {
    BinanceAdapter::new(BinanceConfig {
        account: config.accounts[account].key.clone(),
        endpoints: Endpoints {
            rest: venue.http.base_url.clone(),
            ws_streams: String::new(),
            ws_api: String::new(),
        },
        credentials: Credentials {
            api_key: "fictional-key".into(),
            api_secret: "fictional-secret".into(),
        },
        clock: Clock::fixed(100_000),
    })
    .unwrap()
}
#[tokio::test]
async fn new_account_persists_before_orders_and_reopen_does_not_duplicate_posts() {
    let f = Fixture::new().await;
    let mut boot = f.bootstrap().await.unwrap().unwrap();
    assert!(f.layout().state_path.exists());
    assert!(f.venue.posts().is_empty());
    assert_eq!(boot.runtime.state().strategies["btc"].prices.len(), 7);
    let state_path = f.layout().state_path;
    f.venue.observe(move |request| {
        if request.method == "POST" {
            let saved: grid_store::state_file::AccountState<grid_core::polling::PollingState> =
                serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
            assert!(
                saved.strategies["btc"].orders.iter().any(|o| {
                    o.key.client_order_id == stateful_http::params(request)["newClientOrderId"]
                        && o.request_pending
                }),
                "POST before its intent was saved"
            );
        }
    });
    boot.runtime
        .run_once(&f.adapter, || TimestampMillis(100_000), &boot.configs)
        .await
        .unwrap();
    f.venue.clear_observer();
    assert_eq!(f.venue.posts().len(), 2);
    let saved = boot.runtime.state().clone();
    drop(boot);
    let before = f.venue.requests().len();
    let mut reopened = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(
        f.venue.requests().len(),
        before,
        "existing account bootstrap is entirely local"
    );
    assert_eq!(reopened.runtime.state(), &saved);
    reopened
        .runtime
        .run_once(&f.adapter, || TimestampMillis(100_001), &reopened.configs)
        .await
        .unwrap();
    assert_eq!(f.venue.posts().len(), 2);
}
#[tokio::test]
async fn disabled_new_account_is_inactive_without_files_or_http() {
    let mut f = Fixture::new().await;
    f.config.strategies[0].enabled = false;
    assert!(f.bootstrap().await.unwrap().is_none());
    assert!(!f.layout().account_dir.exists());
    assert!(f.venue.requests().is_empty());
}
#[tokio::test]
async fn leftovers_are_rejected_before_http_even_when_disabled() {
    for entry in [
        "initialized",
        "state.json.tmp",
        "account.lock",
        "snapshot.json",
        "spot",
    ] {
        let mut f = Fixture::new().await;
        f.config.strategies[0].enabled = false;
        let dir = f.layout().account_dir;
        std::fs::create_dir_all(&dir).unwrap();
        if entry == "spot" {
            std::fs::create_dir(dir.join(entry)).unwrap();
        } else {
            std::fs::write(dir.join(entry), b"leftover").unwrap();
        }
        assert!(f.bootstrap().await.is_err(), "accepted leftover {entry}");
        assert!(f.venue.requests().is_empty());
        assert!(!dir.join("state.json").exists());
    }
}

fn second_strategy() -> grid_app::PreparedStrategy {
    prepare_config(
        &common::VALID
            .replace("\"btc\"", "\"eth\"")
            .replace("\"BTC\"", "\"ETH\"")
            .replace("\"btc-\"", "\"eth-\""),
        |_| true,
    )
    .unwrap()
    .strategies
    .remove(0)
}
fn edit_state(f: &Fixture, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = f.layout().state_path;
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut state);
    std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
}
#[tokio::test]
async fn existing_grid_is_preserved_without_querying_changed_rules() {
    let f = Fixture::new().await;
    let boot = f.bootstrap().await.unwrap().unwrap();
    let mut expected = boot.runtime.state().clone();
    drop(boot);
    // This remains a valid historical fixed table; do not generate it again.
    edit_state(&f, |s| {
        s["strategies"]["btc"]["prices"][1] = serde_json::json!("911")
    });
    expected.strategies.get_mut("btc").unwrap().prices[1] = "911".parse().unwrap();
    f.venue.fault(
        "GET",
        "/api/v3/exchangeInfo",
        "BTCUSDT",
        mock_http::MockResponse::json(500, "private response"),
        false,
    );
    let before = f.venue.requests().len();
    let reopened = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(reopened.runtime.state(), &expected);
    assert_eq!(f.venue.requests().len(), before);
}
#[tokio::test]
async fn incompatible_saved_account_is_rejected_before_first_http() {
    for corruption in [
        "schema",
        "identity",
        "key",
        "instrument",
        "fingerprint",
        "prefix",
        "length",
        "lower",
        "upper",
        "order",
        "missing-config",
        "new-enabled",
        "sell-ratio",
    ] {
        let mut f = Fixture::new().await;
        drop(f.bootstrap().await.unwrap().unwrap());
        edit_state(&f, |s| match corruption {
            "schema" => s["schema_version"] = serde_json::json!(999),
            "identity" => s["identity"]["account_id"] = serde_json::json!("other"),
            "key" => s["strategies"]["btc"]["strategy_id"] = serde_json::json!("different"),
            "instrument" => {
                s["strategies"]["btc"]["instrument"]["base_asset"] = serde_json::json!("ETH")
            }
            "fingerprint" => {
                s["strategies"]["btc"]["config_fingerprint"] = serde_json::json!("legacy-profit")
            }
            "prefix" => s["strategies"]["btc"]["sequence"]["prefix"] = serde_json::json!("other-"),
            "length" => {
                s["strategies"]["btc"]["prices"]
                    .as_array_mut()
                    .unwrap()
                    .pop();
            }
            "lower" => s["strategies"]["btc"]["prices"][0] = serde_json::json!("899"),
            "upper" => s["strategies"]["btc"]["prices"][6] = serde_json::json!("961"),
            "order" => s["strategies"]["btc"]["prices"][1] = serde_json::json!("900"),
            _ => {}
        });
        match corruption {
            "missing-config" => f.config.strategies.clear(),
            "new-enabled" => f.config.strategies.push(second_strategy()),
            "sell-ratio" => {
                f.config.strategies[0].polling.strategy.sell_ratio = "0.98".parse().unwrap()
            }
            _ => {}
        }
        let before = f.venue.requests().len();
        assert!(f.bootstrap().await.is_err(), "accepted {corruption}");
        assert_eq!(
            f.venue.requests().len(),
            before,
            "HTTP before rejecting {corruption}"
        );
    }
}
#[tokio::test]
async fn missing_or_corrupt_existing_state_never_becomes_new() {
    for corruption in ["missing", "corrupt", "marker"] {
        let f = Fixture::new().await;
        drop(f.bootstrap().await.unwrap().unwrap());
        let layout = f.layout();
        match corruption {
            "missing" => std::fs::remove_file(&layout.state_path).unwrap(),
            "corrupt" => std::fs::write(&layout.state_path, b"private malformed config").unwrap(),
            "marker" => std::fs::remove_file(&layout.initialized_path).unwrap(),
            _ => unreachable!(),
        }
        let before = f.venue.requests().len();
        let error = f.bootstrap().await.err().unwrap();
        assert_eq!(f.venue.requests().len(), before);
        let text = format!("{error:?} {error}");
        assert!(!text.contains("private"));
        assert!(!text.contains(&f.path.to_string_lossy().to_string()));
    }
}
#[tokio::test]
async fn disabled_running_or_stopping_strategies_require_explicit_owner_stop() {
    for stopping in [false, true] {
        let mut f = Fixture::new().await;
        let mut boot = f.bootstrap().await.unwrap().unwrap();
        if stopping {
            boot.runtime
                .run_once(&f.adapter, || TimestampMillis(100_000), &boot.configs)
                .await
                .unwrap();
            boot.runtime
                .request_stop("btc", TimestampMillis(100_001))
                .await
                .unwrap();
            assert_eq!(
                boot.runtime.strategy_status("btc"),
                Some(StrategyStatus::Stopping)
            );
        }
        drop(boot);
        f.config.strategies[0].enabled = false;
        let before = f.venue.requests().len();
        assert!(f.bootstrap().await.is_err());
        assert_eq!(f.venue.requests().len(), before);
    }
}
#[tokio::test]
async fn stopped_strategy_is_retained_and_never_implicitly_resumed() {
    let mut f = Fixture::new().await;
    let mut boot = f.bootstrap().await.unwrap().unwrap();
    boot.runtime
        .request_stop("btc", TimestampMillis(100_001))
        .await
        .unwrap();
    let saved = boot.runtime.state().clone();
    drop(boot);
    let before = f.venue.requests().len();
    for enabled in [false, true] {
        f.config.strategies[0].enabled = enabled;
        let boot = f.bootstrap().await.unwrap().unwrap();
        assert_eq!(boot.runtime.state(), &saved);
        assert_eq!(
            boot.runtime.strategy_status("btc"),
            Some(StrategyStatus::Stopped)
        );
        assert_eq!(boot.configs.len(), 1);
    }
    let mut added = second_strategy();
    added.enabled = false;
    f.config.strategies.push(added);
    let boot = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(boot.configs.len(), 1);
    assert_eq!(boot.runtime.state(), &saved);
    assert_eq!(f.venue.requests().len(), before);
}
#[tokio::test]
async fn failed_later_strategy_rules_do_not_persist_partial_account() {
    let mut f = Fixture::new().await;
    f.config.strategies.push(second_strategy());
    assert_eq!(
        f.bootstrap().await.err(),
        Some(grid_app::bootstrap::BootstrapError::Rules)
    ); // ETH is deliberately unknown to venue.
    assert!(f.venue.requests().len() >= 2);
    assert!(f.venue.posts().is_empty());
    assert!(!f.layout().account_dir.exists());
}
#[tokio::test]
async fn static_grid_failure_does_not_persist_or_trade() {
    let mut f = Fixture::new().await;
    // Valid pure config but below venue notional/quantity constraints on every grid.
    let tiny = common::VALID.replace(
        "grid_quote_amount = \"10\"",
        "grid_quote_amount = \"0.001\"",
    );
    f.config = prepare_config(&tiny, |_| true).unwrap();
    assert_eq!(
        f.bootstrap().await.err(),
        Some(grid_app::bootstrap::BootstrapError::Grid)
    );
    assert!(f.venue.posts().is_empty());
    assert!(!f.layout().account_dir.exists());
}
#[tokio::test]
async fn initialization_failure_after_rules_never_allows_orders() {
    let f = Fixture::new().await;
    let dir = f.layout().account_dir;
    let residue = dir.clone();
    f.venue.observe(move |_| {
        std::fs::create_dir_all(&residue).unwrap();
        std::fs::write(residue.join("state.json.tmp"), b"incomplete").unwrap();
    });
    assert!(f.bootstrap().await.is_err());
    assert!(f.venue.posts().is_empty());
    assert!(!dir.join("state.json").exists());
}
#[tokio::test]
async fn two_accounts_share_one_root_and_have_separate_persisted_state() {
    let mut f = Fixture::new().await;
    let mut second = prepare_config(
        &common::VALID.replace("\"primary\"", "\"secondary\""),
        |_| true,
    )
    .unwrap();
    f.config.accounts.push(second.accounts.remove(0));
    f.config.strategies.push(second.strategies.remove(0));
    let second_adapter = adapter(&f.config, &f.venue, 1);
    let first = bootstrap_account(
        f.root.clone(),
        &f.config.accounts[0],
        f.config
            .strategies
            .iter()
            .filter(|s| s.account == f.config.accounts[0].key),
        &f.adapter,
        || TimestampMillis(100_000),
    )
    .await
    .unwrap()
    .unwrap();
    let second = bootstrap_account(
        f.root.clone(),
        &f.config.accounts[1],
        f.config
            .strategies
            .iter()
            .filter(|s| s.account == f.config.accounts[1].key),
        &second_adapter,
        || TimestampMillis(100_000),
    )
    .await
    .unwrap()
    .unwrap();
    assert_ne!(
        first.runtime.state().identity,
        second.runtime.state().identity
    );
    assert!(f.path.join("binance/primary/state.json").exists());
    assert!(f.path.join("binance/secondary/state.json").exists());
}

#[tokio::test]
async fn new_disabled_strategy_is_not_initialized_or_queried() {
    let mut f = Fixture::new().await;
    let mut disabled = second_strategy();
    disabled.enabled = false;
    f.config.strategies.push(disabled);
    let boot = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(boot.runtime.state().strategies.len(), 1);
    assert_eq!(boot.configs.len(), 1);
    assert!(f.venue.requests().iter().all(|r| !r.target.contains("ETH")));
}
#[tokio::test]
async fn a_truly_empty_account_directory_can_be_explicitly_initialized() {
    let f = Fixture::new().await;
    let layout = f.layout();
    std::fs::create_dir_all(&layout.account_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&layout.exchange_dir, &layout.account_dir] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let boot = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(boot.configs.len(), 1);
    assert!(layout.state_path.exists());
    assert!(f.venue.posts().is_empty());
}
#[tokio::test]
async fn unknown_order_and_occupied_budget_survive_bootstrap_unchanged() {
    let f = Fixture::new().await;
    let mut boot = f.bootstrap().await.unwrap().unwrap();
    f.venue.fault(
        "POST",
        "/api/v3/order",
        "BTCUSDT",
        mock_http::MockResponse::truncated(),
        true,
    );
    boot.runtime
        .run_once(&f.adapter, || TimestampMillis(100_000), &boot.configs)
        .await
        .unwrap();
    let saved = boot.runtime.state().clone();
    assert_eq!(
        saved.strategies["btc"].orders[0].status,
        grid_core::polling::PollingStatus::Unknown
    );
    let budget = grid_core::polling::budget_used(&saved.strategies["btc"]).unwrap();
    assert!(budget.get() > rust_decimal::Decimal::ZERO);
    drop(boot);
    let before = f.venue.requests().len();
    let reopened = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(reopened.runtime.state(), &saved);
    assert_eq!(
        grid_core::polling::budget_used(&reopened.runtime.state().strategies["btc"]).unwrap(),
        budget
    );
    assert_eq!(f.venue.requests().len(), before);
    assert_eq!(format!("{reopened:?}"), "BootstrappedAccount { .. }");
}

#[tokio::test]
async fn arithmetic_rounding_below_upper_is_accepted_and_preserved_on_reopen() {
    let mut f = Fixture::new().await;
    f.config = prepare_config(
        &common::VALID
            .replace("lower_price = \"100\"", "lower_price = \"1\"")
            .replace("upper_price = \"200\"", "upper_price = \"2\"")
            .replace("grid_count = 10", "grid_count = 3"),
        |_| true,
    )
    .unwrap();
    f.venue.fault("GET", "/api/v3/exchangeInfo", "BTCUSDT", mock_http::MockResponse::json(200, &serde_json::json!({"symbols":[{
        "symbol":"BTCUSDT", "baseAsset":"BTC", "quoteAsset":"USDT", "status":"TRADING", "isSpotTradingAllowed":true,
        "permissions":["SPOT"], "orderTypes":["LIMIT_MAKER"], "filters":[
            {"filterType":"PRICE_FILTER", "minPrice":"0", "maxPrice":"0", "tickSize":"0.0000000000000000000000000001"},
            {"filterType":"LOT_SIZE", "minQty":"0.001", "maxQty":"1000", "stepSize":"0.001"},
            {"filterType":"NOTIONAL", "minNotional":"1", "maxNotional":"1000000"}
        ]}]}).to_string()), false);
    let boot = f.bootstrap().await.unwrap().unwrap();
    let saved = boot.runtime.state().clone();
    assert_eq!(
        saved.strategies["btc"]
            .prices
            .last()
            .unwrap()
            .get()
            .to_string(),
        "1.9999999999999999999999999999"
    );
    drop(boot);
    let before = f.venue.requests().len();
    let reopened = f.bootstrap().await.unwrap().unwrap();
    assert_eq!(reopened.runtime.state(), &saved);
    assert_eq!(f.venue.requests().len(), before);
}
