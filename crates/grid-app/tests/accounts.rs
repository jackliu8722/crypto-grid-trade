mod common;
#[allow(dead_code)] // Only the HTTP helpers needed for this bootstrap scope are used.
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)] // Only the venue helpers needed for this bootstrap scope are used.
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{Clock, Credentials};
use exchange_api::ExchangeAdapter;
use grid_app::bootstrap::{
    BootstrapError, BootstrappedAccount, bootstrap_account, bootstrap_accounts,
};
use grid_app::{PreparedConfig, prepare_config};
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_store::state_file::{AccountIdentity, AccountStateLayout, StateFile, StateRoot};
use stateful_http::Venue;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

struct Fixture {
    path: PathBuf,
    root: Option<Arc<StateRoot>>,
    config: PreparedConfig,
    venues: Vec<Venue>,
    adapters: Vec<BinanceAdapter>,
}
impl Fixture {
    async fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "grid-app-accounts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let input = common::VALID
            .replace("lower_price = \"100\"", "lower_price = \"900\"")
            .replace("upper_price = \"200\"", "upper_price = \"960\"")
            .replace("grid_count = 10", "grid_count = 6")
            .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
            .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"");
        let mut config = prepare_config(&input, |_| true).unwrap();
        let mut second = prepare_config(
            &input
                .replace("\"primary\"", "\"secondary\"")
                .replace("\"btc\"", "\"eth\"")
                .replace("\"BTC\"", "\"ETH\"")
                .replace("\"btc-\"", "\"eth-\""),
            |_| true,
        )
        .unwrap();
        config.accounts.append(&mut second.accounts);
        config.strategies.append(&mut second.strategies);
        let venues = vec![Venue::new(), Venue::new()];
        venues[0].symbol("BTCUSDT", "BTC");
        venues[1].symbol("ETHUSDT", "ETH");
        let adapters = config
            .accounts
            .iter_mut()
            .zip(&venues)
            .map(|(account, venue)| {
                account.rest_endpoint = venue.http.base_url.clone();
                account
                    .binance_adapter(
                        Credentials {
                            api_key: "fictional-key".into(),
                            api_secret: "fictional-secret".into(),
                        },
                        Clock::fixed(100_000),
                    )
                    .unwrap()
            })
            .collect();
        let root_path = path.clone();
        let root = Arc::new(
            tokio::task::spawn_blocking(move || StateRoot::create(root_path))
                .await
                .unwrap()
                .unwrap(),
        );
        Self {
            path,
            root: Some(root),
            config,
            venues,
            adapters,
        }
    }
    fn adapter_map(&self) -> BTreeMap<AccountKey, &dyn ExchangeAdapter> {
        self.config
            .accounts
            .iter()
            .zip(&self.adapters)
            .map(|(account, adapter)| (account.key.clone(), adapter as &dyn ExchangeAdapter))
            .collect()
    }
    async fn bootstrap(&self) -> Result<BTreeMap<AccountKey, BootstrappedAccount>, BootstrapError> {
        bootstrap_accounts(
            self.root.as_ref().unwrap().clone(),
            &self.config,
            &self.adapter_map(),
            || TimestampMillis(100_000),
        )
        .await
    }
    async fn single(&self, index: usize) -> BootstrappedAccount {
        let account = &self.config.accounts[index];
        bootstrap_account(
            self.root.as_ref().unwrap().clone(),
            account,
            self.config
                .strategies
                .iter()
                .filter(|strategy| strategy.account == account.key),
            &self.adapters[index],
            || TimestampMillis(100_000),
        )
        .await
        .unwrap()
        .unwrap()
    }
    fn layout(&self, index: usize) -> AccountStateLayout {
        let account = &self.config.accounts[index];
        AccountStateLayout::new(
            &self.path,
            &AccountIdentity {
                exchange_id: account.key.exchange_id.clone(),
                account_id: account.key.account_id.clone(),
            },
        )
        .unwrap()
    }
    fn requests(&self) -> Vec<usize> {
        self.venues.iter().map(|v| v.requests().len()).collect()
    }
    fn edit_state(&self, index: usize, edit: impl FnOnce(&mut serde_json::Value)) {
        let path = self.layout(index).state_path;
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut state);
        std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[tokio::test]
async fn every_existing_account_is_preflighted_before_any_new_account_http() {
    for corruption in ["malformed", "fingerprint", "disabled-running"] {
        let mut f = Fixture::new().await;
        drop(f.single(1).await);
        match corruption {
            "malformed" => {
                std::fs::write(f.layout(1).state_path, b"private malformed state").unwrap()
            }
            "fingerprint" => f.edit_state(1, |state| {
                state["strategies"]["eth"]["config_fingerprint"] = serde_json::json!("old");
            }),
            "disabled-running" => f.config.strategies[1].enabled = false,
            _ => unreachable!(),
        }
        let before = f.requests();
        let error = f.bootstrap().await.err().unwrap();
        assert_eq!(
            f.requests(),
            before,
            "new-account HTTP happened before rejecting existing {corruption}"
        );
        assert!(!f.layout(0).state_path.exists());
        assert!(f.venues.iter().all(|v| v.posts().is_empty()));
        let text = format!("{error:?} {error}");
        assert!(!text.contains("private"));
        assert!(!text.contains(&f.path.to_string_lossy().to_string()));
    }
}

#[tokio::test]
async fn new_accounts_only_persist_rules_then_caller_can_trade_and_reopen_all_facts_locally() {
    let f = Fixture::new().await;
    let mut boots = f.bootstrap().await.unwrap();
    assert_eq!(boots.len(), 2);
    for (index, account) in f.config.accounts.iter().enumerate() {
        assert!(f.layout(index).state_path.exists());
        assert_eq!(f.venues[index].requests().len(), 1);
        assert!(
            f.venues[index]
                .requests()
                .iter()
                .all(|r| r.method == "GET" && r.target.starts_with("/api/v3/exchangeInfo"))
        );
        let boot = boots.get_mut(&account.key).unwrap();
        assert_eq!(boot.runtime.state().strategies.len(), 1);
        boot.runtime
            .run_once(
                &f.adapters[index],
                || TimestampMillis(100_000),
                &boot.configs,
            )
            .await
            .unwrap();
        assert_eq!(f.venues[index].posts().len(), 2);
    }
    let saved: BTreeMap<_, _> = boots
        .iter()
        .map(|(key, boot)| (key.clone(), boot.runtime.state().clone()))
        .collect();
    drop(boots);
    let before = f.requests();
    let reopened = f.bootstrap().await.unwrap();
    assert_eq!(f.requests(), before);
    for (key, boot) in reopened {
        assert_eq!(boot.runtime.state(), &saved[&key]);
    }
}

#[tokio::test]
async fn disabled_new_accounts_are_omitted_without_account_files_or_http() {
    let mut f = Fixture::new().await;
    f.config.strategies[0].enabled = false;
    let boots = f.bootstrap().await.unwrap();
    assert_eq!(boots.len(), 1);
    assert!(!boots.contains_key(&f.config.accounts[0].key));
    assert!(!f.layout(0).account_dir.exists());
    assert!(f.venues[0].requests().is_empty());
    assert!(f.venues.iter().all(|v| v.posts().is_empty()));
}

#[tokio::test]
async fn later_account_rules_failure_preserves_complete_first_state_and_releases_account_locks() {
    let f = Fixture::new().await;
    f.venues[1].fault(
        "GET",
        "/api/v3/exchangeInfo",
        "ETHUSDT",
        mock_http::MockResponse::json(500, "private venue error"),
        false,
    );
    assert_eq!(f.bootstrap().await.err(), Some(BootstrapError::Rules));
    assert!(f.layout(0).initialized_path.exists());
    assert!(f.layout(0).state_path.exists());
    assert!(!f.layout(1).account_dir.exists());
    assert!(f.venues.iter().all(|v| v.posts().is_empty()));
    let before = f.venues[0].requests().len();
    let reopened = f.single(0).await;
    assert_eq!(reopened.runtime.state().strategies.len(), 1);
    assert_eq!(f.venues[0].requests().len(), before);
}

#[tokio::test]
async fn existing_account_lock_remains_held_while_an_earlier_new_account_queries_rules() {
    let f = Fixture::new().await;
    let existing = f.single(1).await;
    let saved = existing.runtime.state().clone();
    drop(existing);
    let root = f.root.as_ref().unwrap().clone();
    let identity = saved.identity.clone();
    f.venues[0].observe(move |_| {
        assert!(
            StateFile::open_in_root::<grid_core::polling::PollingState>(
                root.clone(),
                identity.clone(),
            )
            .is_err(),
            "existing account lock released before new-account HTTP"
        );
    });
    let boots = f.bootstrap().await.unwrap();
    f.venues[0].clear_observer();
    assert_eq!(boots[&f.config.accounts[1].key].runtime.state(), &saved);
}

#[tokio::test]
async fn returned_accounts_keep_the_only_root_lock_until_all_handles_drop() {
    let mut f = Fixture::new().await;
    let roots = f.root.take().unwrap();
    let adapters = f.adapter_map();
    let boots = bootstrap_accounts(roots, &f.config, &adapters, || TimestampMillis(100_000))
        .await
        .unwrap();
    assert!(StateRoot::open(&f.path).is_err());
    let mut handles = boots.into_values();
    let first = handles.next().unwrap();
    let second = handles.next().unwrap();
    drop(handles);
    drop(first);
    assert!(StateRoot::open(&f.path).is_err());
    drop(second);
    assert!(StateRoot::open(&f.path).is_ok());
}

#[tokio::test]
async fn malformed_public_prepared_config_and_adapter_sets_fail_before_http_or_state() {
    for invalid in [
        "missing-adapter",
        "extra-adapter",
        "duplicate-account",
        "duplicate-strategy",
        "orphan-strategy",
        "empty-accounts",
        "empty-strategies",
        "empty-path",
        "account-timeout",
        "account-endpoint",
        "account-environment",
        "unknown-exchange",
        "disabled-invalid-strategy",
    ] {
        let mut f = Fixture::new().await;
        let keys: Vec<_> = f.config.accounts.iter().map(|a| a.key.clone()).collect();
        match invalid {
            "duplicate-account" => {
                let mut duplicate = prepare_config(common::VALID, |_| true).unwrap();
                f.config.accounts.push(duplicate.accounts.remove(0));
            }
            "duplicate-strategy" => {
                // Both are individually valid, with their own current fingerprints.
                let mut duplicate = prepare_config(
                    &common::VALID.replace("\"primary\"", "\"secondary\""),
                    |_| true,
                )
                .unwrap();
                f.config.strategies[1] = duplicate.strategies.remove(0);
            }
            "orphan-strategy" => f.config.strategies[1].account.account_id = "unknown".into(),
            "empty-accounts" => f.config.accounts.clear(),
            "empty-strategies" => f.config.strategies.clear(),
            "empty-path" => f.config.data_dir = PathBuf::new(),
            "account-timeout" => f.config.accounts[1].request_timeout_ms = 0,
            "account-endpoint" => f.config.accounts[1].rest_endpoint = "invalid".into(),
            "account-environment" => f.config.accounts[1].api_key_env = "invalid-env".into(),
            "unknown-exchange" => f.config.accounts[1].key.exchange_id = "unknown".into(),
            "disabled-invalid-strategy" => {
                f.config.strategies[1].enabled = false;
                f.config.strategies[1].polling.poll_interval_ms = 0;
            }
            _ => {}
        }
        let mut adapters: BTreeMap<AccountKey, &dyn ExchangeAdapter> = keys
            .into_iter()
            .zip(f.adapters.iter().map(|a| a as &dyn ExchangeAdapter))
            .collect();
        if invalid == "missing-adapter" {
            adapters.remove(&f.config.accounts[1].key);
        } else if invalid == "extra-adapter" {
            let mut extra = f.config.accounts[0].key.clone();
            extra.account_id = "extra".into();
            adapters.insert(extra, &f.adapters[0]);
        }
        assert_eq!(
            bootstrap_accounts(
                f.root.as_ref().unwrap().clone(),
                &f.config,
                &adapters,
                || TimestampMillis(100_000),
            )
            .await
            .err(),
            Some(BootstrapError::Config),
            "accepted {invalid}"
        );
        assert_eq!(f.requests(), vec![0, 0], "HTTP before rejecting {invalid}");
        assert!(!f.path.join("binance").exists());
    }
}

#[tokio::test]
async fn account_transport_settings_cannot_diverge_from_enabled_or_disabled_strategies() {
    let mut observed = Vec::new();
    for field in ["request-timeout", "book-age"] {
        for enabled in [false, true] {
            let mut f = Fixture::new().await;
            f.config.strategies[1].enabled = enabled;
            if field == "request-timeout" {
                f.config.strategies[1].polling.request_timeout_ms += 1;
            } else {
                f.config.strategies[1].polling.book_max_age_ms += 1;
            }
            let error = f.bootstrap().await.err();
            observed.push((field, enabled, error, f.requests()));
        }
    }
    assert!(
        observed.iter().all(|(_, _, error, requests)| {
            *error == Some(BootstrapError::Config) && *requests == vec![0, 0]
        }),
        "transport mismatch accepted or issued HTTP: {observed:?}"
    );
}
