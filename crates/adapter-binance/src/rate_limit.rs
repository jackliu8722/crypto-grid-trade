//! 进程内纯内存多窗口限频准入。
//!
//! - IP 维度（`REQUEST_WEIGHT` / `RAW_REQUESTS` / 共享 `Retry-After`）跨账户共享；
//! - 账户维度（`ORDERS`）按 `AccountKey` 隔离；
//! - 未就绪前只允许串行 `/api/v3/exchangeInfo` 规则引导，不猜测普通请求限额；
//! - 准入完全在同步内存锁内完成，绝不 sleep，避免把排队时间计入 HTTP 超时。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use binance_sdk::models::{Interval, RateLimitType, RestApiRateLimit};
use grid_core::model::ids::AccountKey;
use http::Method;
use serde_json::Value;

use crate::error::ErrorClass;
use crate::models::RateLimitEntry;

/// 未就绪或引导在途时的保守延后提示；调用方下一次到期重查。
const BOOTSTRAP_RETRY_MS: u64 = 1_000;
/// 收到 429/418 但缺少 `Retry-After` 头时的最小保守冷却，防止同毫秒继续触发封禁。
const MIN_RATE_LIMIT_COOLDOWN_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteCost {
    pub weight: u64,
    pub raw_requests: u64,
    pub orders: u64,
    pub is_exchange_info: bool,
}

/// 按官方 Binance Spot REST 文档核验的路由成本；未登记路由明确拒绝，不猜测成本。
pub fn route_cost(
    method: &Method,
    path: &str,
    params: &BTreeMap<String, Value>,
) -> Option<RouteCost> {
    match (method, path) {
        (&Method::GET, "/api/v3/exchangeInfo") => Some(RouteCost {
            weight: 20,
            raw_requests: 1,
            orders: 0,
            is_exchange_info: true,
        }),
        (&Method::GET, "/api/v3/ticker/bookTicker") => Some(RouteCost {
            weight: if params.contains_key("symbol") { 2 } else { 4 },
            raw_requests: 1,
            orders: 0,
            is_exchange_info: false,
        }),
        (&Method::GET, "/api/v3/openOrders") => Some(RouteCost {
            weight: if params.contains_key("symbol") { 6 } else { 80 },
            raw_requests: 1,
            orders: 0,
            is_exchange_info: false,
        }),
        (&Method::GET, "/api/v3/order") => Some(RouteCost {
            weight: 4,
            raw_requests: 1,
            orders: 0,
            is_exchange_info: false,
        }),
        (&Method::POST, "/api/v3/order") => Some(RouteCost {
            // 保守按 1 预扣 REQUEST_WEIGHT（失败或未免权时计费），并扣 1 笔账户 ORDERS。
            weight: 1,
            raw_requests: 1,
            orders: 1,
            is_exchange_info: false,
        }),
        (&Method::DELETE, "/api/v3/order") => Some(RouteCost {
            weight: 1,
            raw_requests: 1,
            orders: 0,
            is_exchange_info: false,
        }),
        (&Method::GET, "/api/v3/myTrades") => Some(RouteCost {
            weight: if params.contains_key("orderId") {
                5
            } else {
                20
            },
            raw_requests: 1,
            orders: 0,
            is_exchange_info: false,
        }),
        (&Method::GET, "/api/v3/account") | (&Method::GET, "/api/v3/account/commission") => {
            Some(RouteCost {
                weight: 20,
                raw_requests: 1,
                orders: 0,
                is_exchange_info: false,
            })
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum IpLimitKind {
    RequestWeight,
    RawRequests,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IpWindowKey {
    kind: IpLimitKind,
    interval_ms: u64,
}

#[derive(Clone, Copy, Debug)]
struct WindowBucket {
    limit: u64,
    window_start_ms: u64,
    used: u64,
}

impl WindowBucket {
    fn new(limit: u64, interval_ms: u64, now_ms: u64) -> Self {
        Self {
            limit,
            window_start_ms: window_start(now_ms, interval_ms),
            used: 0,
        }
    }

    /// 仅当时间进入更新窗口时重置用量；时钟抖动回退绝不清零已有用量。
    fn roll(&mut self, interval_ms: u64, now_ms: u64) {
        let start = window_start(now_ms, interval_ms);
        if start > self.window_start_ms {
            self.window_start_ms = start;
            self.used = 0;
        }
    }

    fn wait_ms(&self, interval_ms: u64, now_ms: u64) -> u64 {
        self.window_start_ms
            .saturating_add(interval_ms)
            .saturating_sub(now_ms)
            .max(1)
    }
}

fn window_start(now_ms: u64, interval_ms: u64) -> u64 {
    now_ms - (now_ms % interval_ms)
}

fn interval_ms_from_str(interval: &str, interval_num: u32) -> Option<u64> {
    if interval_num == 0 {
        return None;
    }
    let unit: u64 = match interval {
        "SECOND" => 1_000,
        "MINUTE" => 60_000,
        "HOUR" => 3_600_000,
        "DAY" => 86_400_000,
        _ => return None,
    };
    unit.checked_mul(u64::from(interval_num))
}

fn interval_ms_from_sdk(interval: &Interval, interval_num: u32) -> Option<u64> {
    if interval_num == 0 {
        return None;
    }
    let unit: u64 = match interval {
        Interval::Second => 1_000,
        Interval::Minute => 60_000,
        Interval::Hour => 3_600_000,
        Interval::Day => 86_400_000,
    };
    unit.checked_mul(u64::from(interval_num))
}

#[derive(Default)]
struct State {
    initialized: bool,
    bootstrap_in_flight: bool,
    retry_after_until_ms: u64,
    ip_buckets: BTreeMap<IpWindowKey, WindowBucket>,
    order_limits: BTreeMap<u64, u64>,
    account_order_buckets: BTreeMap<AccountKey, BTreeMap<u64, WindowBucket>>,
}

/// 跨账户共享的纯内存多窗口限频器。
pub struct SharedRateLimiter {
    state: Mutex<State>,
}

/// 单次请求的准入凭证；若为未就绪引导请求，析构时自动释放串行引导锁。
pub struct AcquirePermit {
    limiter: Arc<SharedRateLimiter>,
    is_bootstrap: bool,
    cost: RouteCost,
}

impl AcquirePermit {
    pub fn is_bootstrap(&self) -> bool {
        self.is_bootstrap
    }

    pub fn cost(&self) -> RouteCost {
        self.cost
    }
}

impl Drop for AcquirePermit {
    fn drop(&mut self) {
        if self.is_bootstrap {
            let mut state = self.limiter.lock();
            state.bootstrap_in_flight = false;
        }
    }
}

impl SharedRateLimiter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
        })
    }

    pub fn is_initialized(&self) -> bool {
        self.lock().initialized
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 发送前原子准入：绝不 sleep，任一窗口不足则不扣减任何桶并返回 `LocalDeferred`。
    pub fn try_acquire(
        self: &Arc<Self>,
        account: &AccountKey,
        cost: RouteCost,
        now_ms: u64,
    ) -> Result<AcquirePermit, ErrorClass> {
        let mut state = self.lock();
        if now_ms < state.retry_after_until_ms {
            return Err(ErrorClass::LocalDeferred {
                retry_after_ms: state.retry_after_until_ms - now_ms,
            });
        }
        if !state.initialized {
            if !cost.is_exchange_info || state.bootstrap_in_flight {
                return Err(ErrorClass::LocalDeferred {
                    retry_after_ms: BOOTSTRAP_RETRY_MS,
                });
            }
            state.bootstrap_in_flight = true;
            return Ok(AcquirePermit {
                limiter: Arc::clone(self),
                is_bootstrap: true,
                cost,
            });
        }

        // 第一遍：滚动所有相关窗口并原子检查额度；任一不足都不扣减。
        let mut max_wait: Option<u64> = None;
        for (key, bucket) in &mut state.ip_buckets {
            bucket.roll(key.interval_ms, now_ms);
            let needed = match key.kind {
                IpLimitKind::RequestWeight => cost.weight,
                IpLimitKind::RawRequests => cost.raw_requests,
            };
            if needed == 0 {
                continue;
            }
            if needed > bucket.limit {
                return Err(ErrorClass::Unavailable(
                    "request cost exceeds exchange rate limit".to_owned(),
                ));
            }
            if bucket.used.saturating_add(needed) > bucket.limit {
                let wait = bucket.wait_ms(key.interval_ms, now_ms);
                max_wait = Some(max_wait.map_or(wait, |prev| prev.max(wait)));
            }
        }
        if cost.orders > 0 {
            let order_limits = state.order_limits.clone();
            let buckets = state
                .account_order_buckets
                .entry(account.clone())
                .or_default();
            for (interval_ms, limit) in order_limits {
                let bucket = buckets
                    .entry(interval_ms)
                    .or_insert_with(|| WindowBucket::new(limit, interval_ms, now_ms));
                bucket.limit = limit;
                bucket.roll(interval_ms, now_ms);
                if cost.orders > bucket.limit {
                    return Err(ErrorClass::Unavailable(
                        "order cost exceeds exchange rate limit".to_owned(),
                    ));
                }
                if bucket.used.saturating_add(cost.orders) > bucket.limit {
                    let wait = bucket.wait_ms(interval_ms, now_ms);
                    max_wait = Some(max_wait.map_or(wait, |prev| prev.max(wait)));
                }
            }
        }

        if let Some(retry_after_ms) = max_wait {
            return Err(ErrorClass::LocalDeferred { retry_after_ms });
        }

        // 第二遍：全部窗口充足，原子扣减。
        for (key, bucket) in &mut state.ip_buckets {
            let needed = match key.kind {
                IpLimitKind::RequestWeight => cost.weight,
                IpLimitKind::RawRequests => cost.raw_requests,
            };
            bucket.used = bucket.used.saturating_add(needed);
        }
        if cost.orders > 0 {
            let order_limits: Vec<u64> = state.order_limits.keys().copied().collect();
            if let Some(buckets) = state.account_order_buckets.get_mut(account) {
                for interval_ms in order_limits {
                    if let Some(bucket) = buckets.get_mut(&interval_ms) {
                        bucket.used = bucket.used.saturating_add(cost.orders);
                    }
                }
            }
        }

        Ok(AcquirePermit {
            limiter: Arc::clone(self),
            is_bootstrap: false,
            cost,
        })
    }

    /// 成功响应头只向上校准已用量，绝不向下覆盖本地记账。
    pub fn record_headers(&self, account: &AccountKey, headers: &[RestApiRateLimit], now_ms: u64) {
        if headers.is_empty() {
            return;
        }
        let mut state = self.lock();
        if !state.initialized {
            return;
        }
        apply_headers_locked(&mut state, account, headers, now_ms);
    }

    /// 真实收到 429/418 时更新共享 Retry-After 冷却截止时间（跨账户生效）。
    pub fn record_rate_limited(&self, retry_after_ms: u64, now_ms: u64) {
        let cooldown = retry_after_ms.max(MIN_RATE_LIMIT_COOLDOWN_MS);
        let until = now_ms.saturating_add(cooldown);
        let mut state = self.lock();
        if until > state.retry_after_until_ms {
            state.retry_after_until_ms = until;
        }
    }

    /// 安装或更新来自 `exchangeInfo.rateLimits` 的动态限额，保留同窗口已有用量。
    /// 若本次为首次引导，同时补记本次引导请求的成本并用其响应头向上校准。
    pub fn apply_exchange_info(
        &self,
        account: &AccountKey,
        entries: &[RateLimitEntry],
        headers: &[RestApiRateLimit],
        was_bootstrap: bool,
        bootstrap_cost: RouteCost,
        now_ms: u64,
    ) -> Result<(), ErrorClass> {
        let mut next_ip: BTreeMap<IpWindowKey, u64> = BTreeMap::new();
        let mut next_orders: BTreeMap<u64, u64> = BTreeMap::new();
        let mut has_weight = false;

        for entry in entries {
            if entry.limit == 0 {
                return Err(ErrorClass::Unsupported);
            }
            let Some(interval_ms) = interval_ms_from_str(&entry.interval, entry.interval_num)
            else {
                return Err(ErrorClass::Unsupported);
            };
            match entry.rate_limit_type.as_str() {
                "REQUEST_WEIGHT" => {
                    has_weight = true;
                    next_ip
                        .entry(IpWindowKey {
                            kind: IpLimitKind::RequestWeight,
                            interval_ms,
                        })
                        .and_modify(|limit| *limit = (*limit).min(entry.limit))
                        .or_insert(entry.limit);
                }
                "RAW_REQUESTS" => {
                    next_ip
                        .entry(IpWindowKey {
                            kind: IpLimitKind::RawRequests,
                            interval_ms,
                        })
                        .and_modify(|limit| *limit = (*limit).min(entry.limit))
                        .or_insert(entry.limit);
                }
                "ORDERS" => {
                    next_orders
                        .entry(interval_ms)
                        .and_modify(|limit| *limit = (*limit).min(entry.limit))
                        .or_insert(entry.limit);
                }
                _ => return Err(ErrorClass::Unsupported),
            }
        }
        if !has_weight {
            return Err(ErrorClass::Unsupported);
        }

        let mut state = self.lock();
        // 原地更新 IP 桶：同窗口保留已有用量，不因限额变更清零。
        let mut updated_ip = BTreeMap::new();
        for (key, limit) in next_ip {
            let mut bucket = state
                .ip_buckets
                .remove(&key)
                .unwrap_or_else(|| WindowBucket::new(limit, key.interval_ms, now_ms));
            bucket.roll(key.interval_ms, now_ms);
            bucket.limit = limit;
            if was_bootstrap {
                let cost = match key.kind {
                    IpLimitKind::RequestWeight => bootstrap_cost.weight,
                    IpLimitKind::RawRequests => bootstrap_cost.raw_requests,
                };
                bucket.used = bucket.used.saturating_add(cost);
            }
            updated_ip.insert(key, bucket);
        }
        state.ip_buckets = updated_ip;

        // 原地更新所有账户的 ORDERS 桶：同窗口保留已有用量。
        state.order_limits = next_orders.clone();
        for buckets in state.account_order_buckets.values_mut() {
            let mut updated = BTreeMap::new();
            for (&interval_ms, &limit) in &next_orders {
                if let Some(mut existing) = buckets.remove(&interval_ms) {
                    existing.roll(interval_ms, now_ms);
                    existing.limit = limit;
                    updated.insert(interval_ms, existing);
                }
            }
            *buckets = updated;
        }

        state.initialized = true;
        apply_headers_locked(&mut state, account, headers, now_ms);
        Ok(())
    }
}

fn apply_headers_locked(
    state: &mut State,
    account: &AccountKey,
    headers: &[RestApiRateLimit],
    now_ms: u64,
) {
    for reported in headers {
        let Some(interval_ms) = interval_ms_from_sdk(&reported.interval, reported.interval_num)
        else {
            continue;
        };
        let count = u64::from(reported.count);
        match reported.rate_limit_type {
            RateLimitType::RequestWeight => {
                let key = IpWindowKey {
                    kind: IpLimitKind::RequestWeight,
                    interval_ms,
                };
                if let Some(bucket) = state.ip_buckets.get_mut(&key) {
                    bucket.roll(interval_ms, now_ms);
                    bucket.used = bucket.used.max(count);
                }
            }
            RateLimitType::Orders => {
                if let Some(&limit) = state.order_limits.get(&interval_ms) {
                    let bucket = state
                        .account_order_buckets
                        .entry(account.clone())
                        .or_default()
                        .entry(interval_ms)
                        .or_insert_with(|| WindowBucket::new(limit, interval_ms, now_ms));
                    bucket.limit = limit;
                    bucket.roll(interval_ms, now_ms);
                    bucket.used = bucket.used.max(count);
                }
            }
            RateLimitType::RawRequests => {
                let key = IpWindowKey {
                    kind: IpLimitKind::RawRequests,
                    interval_ms,
                };
                if let Some(bucket) = state.ip_buckets.get_mut(&key) {
                    bucket.roll(interval_ms, now_ms);
                    bucket.used = bucket.used.max(count);
                }
            }
        }
    }
}
