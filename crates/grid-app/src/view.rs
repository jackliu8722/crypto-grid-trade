//! Read-only view of committed account snapshots; no config, owner or Adapter is needed.
use std::collections::BTreeSet;
use std::path::Path;

use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use grid_core::polling::{PollingState, PollingStatus, budget_used, validate_polling_state};
use grid_store::layout::validate_id;
use grid_store::state_file::{AccountIdentity, AccountState, read_committed_state};

/// Retain no filesystem/parser/core errors, which may contain paths or private payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusUnavailable;
impl std::fmt::Display for StatusUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("status unavailable")
    }
}
impl std::error::Error for StatusUnavailable {}

fn directory(path: &Path) -> Result<(), StatusUnavailable> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| StatusUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StatusUnavailable);
    }
    Ok(())
}

fn validate_account(account: &AccountState<PollingState>) -> Result<(), StatusUnavailable> {
    if account.strategies.is_empty() {
        return Err(StatusUnavailable);
    }
    let mut instruments = BTreeSet::new();
    let mut prefixes: Vec<&str> = vec![];
    for (id, state) in &account.strategies {
        validate_id(state.strategy_id.as_str()).map_err(|_| StatusUnavailable)?;
        crate::asset(&state.instrument.base_asset, "base_asset").map_err(|_| StatusUnavailable)?;
        crate::asset(&state.instrument.quote_asset, "quote_asset")
            .map_err(|_| StatusUnavailable)?;
        if id != state.strategy_id.as_str()
            || state.account.exchange_id != account.identity.exchange_id
            || state.account.account_id != account.identity.account_id
            || state.account.market != MarketKind::Spot
            || state.instrument.market != MarketKind::Spot
            || state.instrument.base_asset == state.instrument.quote_asset
            || state.config_fingerprint.is_empty()
            || !instruments.insert(&state.instrument)
            || prefixes.iter().any(|prefix| {
                prefix.starts_with(&state.sequence.prefix)
                    || state.sequence.prefix.starts_with(prefix)
            })
        {
            return Err(StatusUnavailable);
        }
        validate_polling_state(state).map_err(|_| StatusUnavailable)?;
        prefixes.push(&state.sequence.prefix);
        // Display only IDs accepted by the existing identifier alphabet. Do not escape
        // arbitrary stored strings: reject invalid display identities and omit raw
        // exchange IDs, fills, fees and fingerprints entirely.
        for order in &state.orders {
            let id = &order.key.client_order_id;
            validate_id(id).map_err(|_| StatusUnavailable)?;
            if id.len() > 36 {
                return Err(StatusUnavailable);
            }
        }
    }
    Ok(())
}

/// Read every known Binance account before producing any output. These are separately
/// committed account snapshots, not a cross-account transaction or live exchange query.
/// Missing, incompatible or invalid accounts fail the whole view without partial output.
pub fn read_status(root: &Path) -> Result<String, StatusUnavailable> {
    directory(root)?;
    let exchange = root.join("binance");
    directory(&exchange)?;
    let mut ids = BTreeSet::new();
    for entry in std::fs::read_dir(&exchange).map_err(|_| StatusUnavailable)? {
        let entry = entry.map_err(|_| StatusUnavailable)?;
        directory(&entry.path())?;
        let id = entry
            .file_name()
            .into_string()
            .map_err(|_| StatusUnavailable)?;
        validate_id(&id).map_err(|_| StatusUnavailable)?;
        ids.insert(id);
    }
    if ids.is_empty() {
        return Err(StatusUnavailable);
    }
    let observability = crate::logging::read_observability(root).map_err(|_| StatusUnavailable)?;
    let mut accounts = Vec::new();
    for id in ids {
        let identity = AccountIdentity {
            exchange_id: "binance".into(),
            account_id: id,
        };
        let state =
            read_committed_state::<PollingState>(root, identity).map_err(|_| StatusUnavailable)?;
        validate_account(&state)?;
        accounts.push(state);
    }
    let mut text =
        String::from("saved snapshots; not atomic across accounts; not live exchange state\n");
    for account in accounts {
        let acct_obs = observability
            .as_ref()
            .and_then(|obs| obs.accounts.get(&account.identity.account_id));
        let acct_query = acct_obs
            .and_then(|obs| obs.last_query_at)
            .map_or_else(|| "not recorded".to_owned(), |ts| ts.to_string());
        let acct_error = acct_obs
            .and_then(|obs| obs.last_error)
            .map_or("none", |code| code.as_str());
        text.push_str(&format!(
            "account=binance/{} saved snapshot last_saved_at={} last_query_at={} last_error={}\n",
            account.identity.account_id, account.last_saved_at, acct_query, acct_error
        ));
        let mut strategies: Vec<_> = account.strategies.values().collect();
        strategies.sort_by_key(|state| (&state.instrument, &state.strategy_id));
        for state in strategies {
            let strat_obs = acct_obs.and_then(|obs| obs.strategies.get(state.strategy_id.as_str()));
            let strat_query = strat_obs
                .and_then(|obs| obs.last_query_at)
                .map_or_else(|| "not recorded".to_owned(), |ts| ts.to_string());
            let strat_error = strat_obs
                .and_then(|obs| obs.last_error)
                .map_or("none", |code| code.as_str());
            text.push_str(&format!(
                "  pair={}/{} strategy={} stop_intent={} budget_used={} {} last_query_at={} last_error={}\n",
                state.instrument.base_asset,
                state.instrument.quote_asset,
                state.strategy_id,
                state.stopped,
                budget_used(state).map_err(|_| StatusUnavailable)?,
                state.instrument.quote_asset,
                strat_query,
                strat_error
            ));
            for price in &state.prices {
                text.push_str(&format!("    grid_price={price}\n"));
            }
            let mut orders: Vec<_> = state.orders.iter().collect();
            orders
                .sort_by_key(|order| (order.target_price, order.price, &order.key.client_order_id));
            for order in orders {
                let filled = order
                    .final_qty
                    .unwrap_or(order.gross_qty().map_err(|_| StatusUnavailable)?);
                let remaining = order
                    .qty
                    .checked_sub(filled)
                    .map_err(|_| StatusUnavailable)?;
                text.push_str(&format!(
                    "    order={} target_price={} actual_price={} side={} qty={} remaining={} status={} request_pending={} cancel_pending={}\n",
                    order.key.client_order_id, order.target_price, order.price,
                    match order.side { OrderSide::Buy => "Buy", OrderSide::Sell => "Sell" },
                    order.qty, remaining, status(order.status), order.request_pending, order.cancel_pending
                ));
            }
            let mut batches: Vec<_> = state
                .batches
                .iter()
                .filter(|batch| !batch.complete)
                .collect();
            batches.sort_by_key(|batch| (batch.target_price, &batch.buy_order_id));
            for batch in batches {
                let remaining = batch
                    .planned_sell
                    .checked_sub(batch.sold_qty)
                    .map_err(|_| StatusUnavailable)?;
                text.push_str(&format!(
                    "    batch buy={} target_price={} received={} planned={} sold={} remaining={} retained={} dust={}\n",
                    batch.buy_order_id, batch.target_price, batch.actual_received, batch.planned_sell,
                    batch.sold_qty, remaining, batch.retained, batch.dust
                ));
            }
        }
    }
    Ok(text)
}

fn status(status: PollingStatus) -> &'static str {
    match status {
        PollingStatus::Prepared => "Prepared",
        PollingStatus::Unknown => "Unknown",
        PollingStatus::Open => "Open",
        PollingStatus::PartiallyFilled => "PartiallyFilled",
        PollingStatus::PendingCancel => "PendingCancel",
        PollingStatus::Filled => "Filled",
        PollingStatus::Canceled => "Canceled",
        PollingStatus::Expired => "Expired",
        PollingStatus::Rejected => "Rejected",
    }
}
