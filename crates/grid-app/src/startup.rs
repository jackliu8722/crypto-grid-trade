//! Resolve startup credentials once before explicitly constructing REST adapters.
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use adapter_binance::config::{Clock, Credentials};
use adapter_binance::rate_limit::SharedRateLimiter;
use exchange_api::ExchangeAdapter;
use grid_core::model::ids::AccountKey;

use crate::{ConfigError, PreparedConfig, prepare_config};

pub struct Startup {
    pub config: PreparedConfig,
    pub adapters: BTreeMap<AccountKey, Arc<dyn ExchangeAdapter>>,
    pub rate_limiter: Arc<SharedRateLimiter>,
}

impl fmt::Debug for Startup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Startup").finish_non_exhaustive()
    }
}

/// Validate every local field before resolving credentials. Each distinct reference
/// is read at most once; all credentials must exist before any adapter is constructed.
/// Every constructed adapter shares one in-memory rate limiter (IP shared, ORDERS per account).
/// This boundary performs no network requests, state-root acquisition or file writes.
pub fn prepare_startup(
    input: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
    clock: Clock,
) -> Result<Startup, ConfigError> {
    let config = prepare_config(input, |_| true)?;
    let mut credentials = BTreeMap::new();
    for account in &config.accounts {
        for (name, field) in [
            (&account.api_key_env, "api_key_env"),
            (&account.api_secret_env, "api_secret_env"),
        ] {
            if !credentials.contains_key(name) {
                let value = resolve(name)
                    .filter(|value| !value.is_empty())
                    .ok_or(ConfigError::MissingEnvironment(field))?;
                credentials.insert(name.clone(), value);
            }
        }
    }
    let rate_limiter = SharedRateLimiter::new();
    let mut adapters = BTreeMap::new();
    for account in &config.accounts {
        let adapter: Arc<dyn ExchangeAdapter> = Arc::new(
            account.binance_adapter_with_limiter(
                Credentials {
                    api_key: credentials
                        .get(&account.api_key_env)
                        .ok_or(ConfigError::MissingEnvironment("api_key_env"))?
                        .clone(),
                    api_secret: credentials
                        .get(&account.api_secret_env)
                        .ok_or(ConfigError::MissingEnvironment("api_secret_env"))?
                        .clone(),
                },
                clock.clone(),
                rate_limiter.clone(),
            )?,
        );
        adapters.insert(account.key.clone(), adapter);
    }
    Ok(Startup {
        config,
        adapters,
        rate_limiter,
    })
}
