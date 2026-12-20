//! 新版只读轮询：完整查询后只生成候选计划，不安装意图、不写盘、不发送交易。
//! 调用方须在启用 time 的 Tokio runtime 中调用；业务时间显式注入。
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use exchange_api::{
    AdapterError, AdapterFuture, ExchangeAdapter, OrderFillQuery, OrderSnapshot, QueryObservation,
};
use grid_core::model::CoreError;
use grid_core::model::ids::{InstrumentId, TimestampMillis};
use grid_core::model::market::InstrumentRules;
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::{
    CycleObservation, CyclePlan, GridPhase, ObservedOrder, PollingConfig, PollingOrder,
    PollingState, PollingStatus, plan_cycle_with_manual_cells, validate_polling_config,
    validate_polling_state,
};
use grid_store::state_file::{AccountState, STATE_SCHEMA_VERSION};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairPollingConfig {
    pub instrument: InstrumentId,
    pub config_fingerprint: String,
    pub strategy: PollingConfig,
    pub poll_interval_ms: u64,
    pub request_timeout_ms: u64,
    /// 必须显式提供；执行段仅检查本轮快照，不重取盘口。
    pub book_max_age_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryKind {
    OpenOrders,
    Order,
    Fills,
    Rules,
    Book,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollError {
    Config(&'static str),
    Ownership,
    InvalidObservation(&'static str),
    Timeout(QueryKind),
    Adapter {
        kind: QueryKind,
        error: AdapterError,
    },
    Core(CoreError),
}

/// 包含本轮唯一盘口；Task 3 保存全部意图后才能执行 plan.actions。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOnlyCycle {
    pub observation: CycleObservation,
    pub rules: InstrumentRules,
    pub plan: CyclePlan,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairCycle {
    NotDue { next_due: TimestampMillis },
    Planned(Box<ReadOnlyCycle>),
    Failed(PollError),
}

/// 本次启动的人工处理边界；首次核实仍活动的旧买单继续正常闭环。
#[derive(Default)]
struct RestartBoundary {
    manual_cells: BTreeSet<usize>,
    unconfirmed_buys: BTreeMap<String, usize>,
}

impl RestartBoundary {
    // 已验证快照的首次分类立即生效；后续分页/其它订单/盘口失败不回退。
    // 只修改内存启动边界，订单事实仍须整轮成功后才可安装。
    fn confirm(&mut self, observed: &ObservedOrder) {
        if !observed.status.is_terminal()
            && !matches!(
                observed.status,
                PollingStatus::Open | PollingStatus::PartiallyFilled
            )
        {
            return;
        }
        if let Some(i) = self.unconfirmed_buys.remove(&observed.key.client_order_id)
            && !observed.status.is_terminal()
        {
            self.manual_cells.remove(&i);
        }
    }
}

/// 同交易对规则内存缓存有效期（毫秒）：避免每 3 秒重复消耗 20 权重，同时按分钟刷新动态规则与限额。
const RULES_CACHE_TTL_MS: u64 = 60_000;

/// 只保存调度时间、短期规则缓存和本次启动边界；不持久化订单事实或候选意图。
#[derive(Default)]
pub struct Poller {
    next_due: BTreeMap<(String, String, String), TimestampMillis>,
    restart: BTreeMap<String, RestartBoundary>,
    rules_cache: BTreeMap<InstrumentId, (InstrumentRules, TimestampMillis)>,
}
impl Poller {
    pub(crate) fn next_due_for(
        &self,
        identity: &grid_store::state_file::AccountIdentity,
        id: &str,
    ) -> Option<TimestampMillis> {
        let key = (
            identity.exchange_id.clone(),
            identity.account_id.clone(),
            id.to_string(),
        );
        self.next_due.get(&key).copied()
    }

    pub(crate) fn wake_now(
        &mut self,
        identity: &grid_store::state_file::AccountIdentity,
        id: &str,
    ) {
        let key = (
            identity.exchange_id.clone(),
            identity.account_id.clone(),
            id.to_string(),
        );
        self.next_due.remove(&key);
    }

    pub(crate) fn for_restart(account: &AccountState<PollingState>) -> Self {
        let restart = account
            .strategies
            .iter()
            .map(|(id, state)| {
                let mut boundary = RestartBoundary::default();
                for (i, cell) in state.cells.iter().enumerate() {
                    if cell.phase == GridPhase::Idle {
                        continue;
                    }
                    boundary.manual_cells.insert(i);
                    if cell.phase == GridPhase::BuyOpen
                        && let Some(order) = cell.buy_order_id.as_ref().and_then(|cid| {
                            state.orders.iter().find(|o| &o.key.client_order_id == cid)
                        })
                        && !order.status.is_terminal()
                    {
                        boundary
                            .unconfirmed_buys
                            .insert(order.key.client_order_id.clone(), i);
                    }
                }
                (id.clone(), boundary)
            })
            .collect();
        Self {
            restart,
            ..Self::default()
        }
    }

    /// 顺序处理所有配置/已有策略；遗漏配置或状态明确报错。失败只影响当前交易对。
    /// 时钟必须与 Adapter 的 received_at 使用同一时间基准，且单调不回退。
    /// next_due 以本交易对查询开始时的显式时间加间隔计算；顺序请求耗时可能长于间隔，不在此 sleep。
    pub async fn poll_account(
        &mut self,
        account: &AccountState<PollingState>,
        adapter: &dyn ExchangeAdapter,
        clock: impl Fn() -> TimestampMillis,
        configs: &BTreeMap<String, PairPollingConfig>,
    ) -> BTreeMap<String, PairCycle> {
        let ids: BTreeSet<_> = account.strategies.keys().chain(configs.keys()).collect();
        let mut results = BTreeMap::new();
        for id in ids {
            results.insert(
                id.clone(),
                self.poll_pair(account, id, adapter, &clock, configs).await,
            );
        }
        results
    }

    pub(crate) async fn poll_pair(
        &mut self,
        account: &AccountState<PollingState>,
        id: &str,
        adapter: &dyn ExchangeAdapter,
        clock: &impl Fn() -> TimestampMillis,
        configs: &BTreeMap<String, PairPollingConfig>,
    ) -> PairCycle {
        let (Some(state), Some(config)) = (account.strategies.get(id), configs.get(id)) else {
            return PairCycle::Failed(PollError::Config("missing strategy state or config"));
        };
        if let Err(error) = validate_pair(account, state, config) {
            return PairCycle::Failed(error);
        }
        if account
            .strategies
            .iter()
            .any(|(other_id, other)| other_id != id && other.instrument == state.instrument)
        {
            return PairCycle::Failed(PollError::Ownership);
        }
        let now = clock();
        let Some(next) = now
            .0
            .checked_add(config.poll_interval_ms)
            .map(TimestampMillis)
        else {
            return PairCycle::Failed(PollError::Config("next due time overflow"));
        };
        let key = (
            account.identity.exchange_id.clone(),
            account.identity.account_id.clone(),
            id.to_string(),
        );
        if let Some(due) = self.next_due.get(&key).filter(|due| **due > now) {
            return PairCycle::NotDue { next_due: *due };
        }
        self.next_due.insert(key.clone(), next);
        let boundary = self.restart.entry(id.to_string()).or_default();
        match collect_cycle(
            state,
            adapter,
            clock,
            config,
            boundary,
            &mut self.rules_cache,
        )
        .await
        {
            Ok(cycle) => PairCycle::Planned(Box::new(cycle)),
            Err(error) => {
                if let PollError::Adapter {
                    error: AdapterError::LocalDeferred { retry_after_ms },
                    ..
                } = &error
                {
                    let retry_at = TimestampMillis(clock().0.saturating_add(*retry_after_ms));
                    if retry_at > next {
                        self.next_due.insert(key, retry_at);
                    }
                }
                PairCycle::Failed(error)
            }
        }
    }
}

/// 在任何交易对请求前核对全部持久化状态，防止后一对损坏时前一对已经提交。
pub(crate) fn validate_account_state(
    account: &AccountState<PollingState>,
) -> Result<(), PollError> {
    let mut instruments = BTreeSet::new();
    for state in account.strategies.values() {
        if account.schema_version != STATE_SCHEMA_VERSION
            || account.identity.exchange_id != state.account.exchange_id
            || account.identity.account_id != state.account.account_id
            || state.account.market != state.instrument.market
            || !instruments.insert(&state.instrument)
        {
            return Err(PollError::Ownership);
        }
        validate_polling_state(state).map_err(PollError::Core)?;
    }
    Ok(())
}

/// Validate the complete persisted account/config set without exchange requests.
pub fn validate_account_config(
    account: &AccountState<PollingState>,
    configs: &BTreeMap<String, PairPollingConfig>,
) -> Result<(), PollError> {
    validate_account_state(account)?;
    if account.strategies.len() != configs.len() {
        return Err(PollError::Config("missing strategy state or config"));
    }
    for (id, state) in &account.strategies {
        let config = configs
            .get(id)
            .ok_or(PollError::Config("missing strategy config"))?;
        validate_pair(account, state, config)?;
    }
    Ok(())
}

fn validate_pair(
    account: &AccountState<PollingState>,
    state: &PollingState,
    config: &PairPollingConfig,
) -> Result<(), PollError> {
    validate_polling_config(&config.strategy).map_err(PollError::Core)?;
    if account.schema_version != STATE_SCHEMA_VERSION
        || account.identity.exchange_id != state.account.exchange_id
        || account.identity.account_id != state.account.account_id
        || state.instrument != config.instrument
        || state.account.market != state.instrument.market
        || state.config_fingerprint.is_empty()
        || state.config_fingerprint != config.config_fingerprint
        || config.request_timeout_ms == 0
        || config.poll_interval_ms == 0
        || config.book_max_age_ms == 0
    {
        return Err(PollError::Config(
            "account, instrument, fingerprint or timing mismatch",
        ));
    }
    validate_polling_state(state).map_err(PollError::Core)?;
    let mut ids = BTreeSet::new();
    for order in &state.orders {
        let id = &order.key.client_order_id;
        let linked = match order.side {
            OrderSide::Buy => {
                state
                    .cells
                    .iter()
                    .any(|c| c.buy_order_id.as_ref() == Some(id))
                    || state.batches.iter().any(|b| &b.buy_order_id == id)
            }
            OrderSide::Sell => state.batches.iter().any(|b| b.sell_order_ids.contains(id)),
        };
        if order.key.account != state.account
            || order.key.instrument != state.instrument
            || !id.starts_with(&state.sequence.prefix)
            || !ids.insert(id)
            || !(linked
                || (order.side == OrderSide::Buy
                    && order.successor_prepared
                    && order.facts_complete().map_err(PollError::Core)?
                    && order.gross_qty().map_err(PollError::Core)?.get().is_zero()
                    && state
                        .prices
                        .iter()
                        .take(state.cells.len())
                        .any(|p| *p == order.target_price)))
        {
            return Err(PollError::Ownership);
        }
    }
    for batch in &state.batches {
        let Some(buy) = state
            .orders
            .iter()
            .find(|o| o.key.client_order_id == batch.buy_order_id)
        else {
            return Err(PollError::Ownership);
        };
        let total = batch
            .planned_sell
            .checked_add(batch.retained)
            .and_then(|q| q.checked_add(batch.dust))
            .map_err(|e| PollError::Core(e.into()))?;
        if buy.side != OrderSide::Buy
            || !buy.facts_complete().map_err(PollError::Core)?
            || buy.gross_qty().map_err(PollError::Core)? != batch.gross_qty
            || buy.actual_received().map_err(PollError::Core)? != Some(batch.actual_received)
            || buy.actual_quote().map_err(PollError::Core)? != batch.actual_buy_quote
            || total != batch.actual_received
        {
            return Err(PollError::Ownership);
        }
        // 卖量只在创建批次时取整一次；当前交易所步长不能改写历史计划。
        let raw = batch
            .actual_received
            .get()
            .checked_mul(config.strategy.sell_ratio.get())
            .ok_or_else(|| PollError::Core(grid_core::model::AmountError::Overflow.into()))?;
        let retained = batch
            .actual_received
            .get()
            .checked_sub(raw)
            .ok_or_else(|| PollError::Core(grid_core::model::AmountError::Overflow.into()))?;
        if batch.retained.get() != retained
            || batch
                .planned_sell
                .checked_add(batch.dust)
                .map_err(|e| PollError::Core(e.into()))?
                .get()
                != raw
        {
            return Err(PollError::Ownership);
        }
        for id in &batch.sell_order_ids {
            let Some(sell) = state.orders.iter().find(|o| &o.key.client_order_id == id) else {
                return Err(PollError::Ownership);
            };
            if sell.side != OrderSide::Sell || sell.target_price != batch.target_price {
                return Err(PollError::Ownership);
            }
        }
    }
    Ok(())
}

async fn request<T>(
    kind: QueryKind,
    timeout_ms: u64,
    future: AdapterFuture<'_, T>,
) -> Result<T, PollError> {
    tokio::time::timeout(Duration::from_millis(timeout_ms), future)
        .await
        .map_err(|_| PollError::Timeout(kind))?
        .map_err(|error| PollError::Adapter { kind, error })
}

async fn collect_cycle(
    state: &PollingState,
    adapter: &dyn ExchangeAdapter,
    clock: &impl Fn() -> TimestampMillis,
    config: &PairPollingConfig,
    boundary: &mut RestartBoundary,
    rules_cache: &mut BTreeMap<InstrumentId, (InstrumentRules, TimestampMillis)>,
) -> Result<ReadOnlyCycle, PollError> {
    let timeout = config.request_timeout_ms;
    let opens = request(
        QueryKind::OpenOrders,
        timeout,
        adapter.open_orders(&state.instrument),
    )
    .await?;
    let mut seen_ids = BTreeSet::new();
    let mut owned = BTreeMap::new();
    for snapshot in opens {
        if snapshot.key.account != state.account
            || snapshot.key.instrument != state.instrument
            || !seen_ids.insert(snapshot.key.client_order_id.clone())
            || !matches!(
                snapshot.status,
                OrderStatus::Open | OrderStatus::PartiallyFilled
            )
        {
            return Err(PollError::InvalidObservation("invalid open order list"));
        }
        if let Some(local) = state
            .orders
            .iter()
            .find(|o| o.key.client_order_id == snapshot.key.client_order_id)
        {
            let observed = validate_order_snapshot(local, &snapshot)?;
            boundary.confirm(&observed);
            owned.insert(snapshot.key.client_order_id.clone(), snapshot);
        } else if snapshot
            .key
            .client_order_id
            .starts_with(&state.sequence.prefix)
        {
            return Err(PollError::Ownership);
        }
        // 无本地身份、无本策略前缀的人工单不参与规划。
    }
    let mut open_orders = vec![];
    let mut known_orders = vec![];
    for local in &state.orders {
        if let Some(snapshot) = owned.remove(&local.key.client_order_id) {
            open_orders.push(collect_order(local, snapshot, adapter, timeout, boundary).await?);
        } else if !local.status.is_terminal() || !local.facts_complete().map_err(PollError::Core)? {
            match request(QueryKind::Order, timeout, adapter.query_order(&local.key)).await? {
                QueryObservation::Found(snapshot) => {
                    known_orders
                        .push(collect_order(local, *snapshot, adapter, timeout, boundary).await?);
                }
                // 不证明拒绝、不释放占位、不重发；Task 4 另定可证明重试边界。
                QueryObservation::NotFound => {}
            }
        }
    }
    let rules_now = clock();
    let rules = if let Some((cached, fetched_at)) = rules_cache.get(&state.instrument)
        && rules_now >= *fetched_at
        && rules_now.0.saturating_sub(fetched_at.0) < RULES_CACHE_TTL_MS
    {
        cached.clone()
    } else {
        let fresh = request(
            QueryKind::Rules,
            timeout,
            adapter.instrument_rules(&state.instrument),
        )
        .await?;
        rules_cache.insert(state.instrument.clone(), (fresh.clone(), clock()));
        fresh
    };
    let book = request(
        QueryKind::Book,
        timeout,
        adapter.best_book(&state.instrument),
    )
    .await?;
    let observation = CycleObservation {
        open_orders,
        known_orders,
        book,
        now: clock(),
    };
    let mut reconciled = state.clone();
    for seen in observation
        .open_orders
        .iter()
        .chain(&observation.known_orders)
    {
        if matches!(
            seen.status,
            grid_core::polling::PollingStatus::Open
                | grid_core::polling::PollingStatus::PartiallyFilled
        ) && let Some(order) = reconciled
            .orders
            .iter_mut()
            .find(|o| o.key.matches(&seen.key))
        {
            if matches!(
                order.status,
                grid_core::polling::PollingStatus::Prepared
                    | grid_core::polling::PollingStatus::Unknown
            ) {
                // 无可信挂出时间时，从首次确认活动开始保守计时；后续查询不重置。
                order.listed_at = observation.now;
            }
            // 上轮撤单未核实、这轮明确仍活动：允许再次撤原单，绝不先建替换。
            order.cancel_pending = false;
        }
    }
    let plan = plan_cycle_with_manual_cells(
        &reconciled,
        &config.strategy,
        &rules,
        &observation,
        &boundary.manual_cells,
    )
    .map_err(PollError::Core)?;
    Ok(ReadOnlyCycle {
        observation,
        rules,
        plan,
    })
}

fn validate_order_snapshot(
    local: &PollingOrder,
    snapshot: &OrderSnapshot,
) -> Result<ObservedOrder, PollError> {
    if !local.key.matches(&snapshot.key) {
        return Err(PollError::Ownership);
    }
    if snapshot.original_qty != local.qty
        || snapshot.side != local.side
        || snapshot.price != local.price.get()
    {
        return Err(PollError::InvalidObservation(
            "order request facts conflict with local order",
        ));
    }
    if let Some(grid_core::polling::PollingReceipt::CancelConfirmed { filled_qty }) =
        &local.last_receipt
        && (!matches!(
            snapshot.status,
            OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Expired
        ) || snapshot.filled_qty != *filled_qty)
    {
        return Err(PollError::InvalidObservation(
            "order conflicts with confirmed cancel execution",
        ));
    }
    if snapshot.filled_qty > local.qty
        || (snapshot.status == OrderStatus::Filled && snapshot.filled_qty != local.qty)
        || local.gross_qty().map_err(PollError::Core)? > snapshot.filled_qty
        || local.actual_quote().map_err(PollError::Core)? > snapshot.cumulative_quote
        || (local.final_qty.is_some()
            && matches!(
                snapshot.status,
                OrderStatus::Filled
                    | OrderStatus::Canceled
                    | OrderStatus::Expired
                    | OrderStatus::Rejected
            )
            && (local.final_qty != Some(snapshot.filled_qty)
                || local.final_quote != Some(snapshot.cumulative_quote)))
    {
        return Err(PollError::InvalidObservation(
            "order cumulative facts conflict with local order",
        ));
    }
    let observed = snapshot
        .to_polling(&[])
        .map_err(|error| PollError::Adapter {
            kind: QueryKind::Order,
            error,
        })?;
    Ok(observed)
}

async fn collect_order(
    local: &PollingOrder,
    snapshot: OrderSnapshot,
    adapter: &dyn ExchangeAdapter,
    timeout: u64,
    boundary: &mut RestartBoundary,
) -> Result<ObservedOrder, PollError> {
    let mut observed = validate_order_snapshot(local, &snapshot)?;
    boundary.confirm(&observed);
    if !observed.status.is_terminal() && snapshot.filled_qty.get().is_zero() {
        return Ok(observed);
    }
    let mut pages = vec![];
    let mut cursor = None;
    let mut cursors = BTreeSet::new();
    loop {
        let query = OrderFillQuery {
            key: snapshot.key.clone(),
            cursor: cursor.clone(),
        };
        let page = request(QueryKind::Fills, timeout, adapter.order_fills(&query)).await?;
        if page.complete != page.next_cursor.is_none() {
            return Err(PollError::InvalidObservation(
                "inconsistent fill pagination",
            ));
        }
        if let Some(next) = &page.next_cursor
            && (next.is_empty() || !cursors.insert(next.clone()))
        {
            return Err(PollError::InvalidObservation("fill cursor did not advance"));
        }
        cursor = page.next_cursor.clone();
        pages.push(page);
        if cursor.is_none() {
            break;
        }
    }
    observed = snapshot
        .to_polling(&pages)
        .map_err(|error| PollError::Adapter {
            kind: QueryKind::Fills,
            error,
        })?;
    // 以完整分页本身证明覆盖；不能用本地旧成交填补缺页。重叠页按 trade ID 去重。
    let mut facts = local.clone();
    facts.fills.clear();
    facts.final_qty = None;
    facts.final_quote = None;
    for fill in &observed.fills {
        facts.merge_fill(fill).map_err(PollError::Core)?;
    }
    if facts.gross_qty().map_err(PollError::Core)? != observed.cumulative_qty
        || facts.actual_quote().map_err(PollError::Core)? != observed.cumulative_quote
    {
        return Err(PollError::InvalidObservation(
            "fills do not cover cumulative execution",
        ));
    }
    observed.fills = facts.fills;
    Ok(observed)
}
