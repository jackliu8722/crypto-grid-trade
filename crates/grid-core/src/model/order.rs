//! 订单记录、归属与逐笔成交去重。

use crate::fees::{ActualFee, FeeAsset};
use crate::model::CoreError;
use crate::model::amount::{BaseQty, Price, QuoteAmount};
use crate::model::event::ActionKey;
use crate::model::ids::{
    AccountKey, AttemptId, BatchId, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId,
};
use crate::model::state::{OrderStatus, SubmissionTrust};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

/// 本地归属：账户、标的、运行及批次。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ownership {
    pub account: AccountKey,
    pub instrument: InstrumentId,
    pub run_id: RunId,
    pub batch_id: Option<BatchId>,
}

/// 一笔逐笔成交观察；同一 FillKey 只记一次。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillObservation {
    pub fill_key: FillKey,
    pub qty: BaseQty,
    pub quote: QuoteAmount,
    /// 实际手续费；缺费用时为 `None`，不填充零值。
    /// 买入扣基础币时，策略按「数量 − 基础币费用」记净到账（契约 H2）。
    pub fee: Option<ActualFee>,
}

/// 订单状态观察；携带可选累计成交量与本次动作键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusObservation {
    pub key: OrderKey,
    pub status: OrderStatus,
    pub cumulative_qty: Option<BaseQty>,
    pub action_key: ActionKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRecord {
    pub key: OrderKey,
    pub owner: Ownership,
    pub side: OrderSide,
    pub target_price: Price,
    pub actual_price: Price,
    pub planned_qty: BaseQty,
    pub filled_qty: BaseQty,
    pub filled_quote: QuoteAmount,
    pub fee: QuoteAmount,
    pub status: OrderStatus,
    pub submission: SubmissionTrust,
    pub attempt_id: AttemptId,
    pub seen_fills: BTreeSet<FillKey>,
    pub terminal_actions: BTreeSet<ActionKey>,
}

impl OrderRecord {
    /// 精确归属匹配；不认领陌生订单或仅有相似前缀的订单。
    pub fn claim(&self, key: &OrderKey) -> bool {
        self.key.matches(key)
    }

    /// 逐笔成交：按 FillKey 去重，累计只增不减，超出计划量返回资产异常。
    /// 返回 true 表示本次确实记入一笔新成交。终结后仍允许补录遗漏成交。
    pub fn apply_fill(&mut self, fill: &FillObservation) -> Result<bool, CoreError> {
        if self.seen_fills.contains(&fill.fill_key) {
            return Ok(false);
        }
        let next = self.filled_qty.checked_add(fill.qty)?;
        if next > self.planned_qty {
            return Err(CoreError::AssetAnomaly(
                "fill quantity exceeds planned quantity".to_owned(),
            ));
        }
        self.seen_fills.insert(fill.fill_key.clone());
        self.filled_qty = next;
        self.filled_quote = self.filled_quote.checked_add(fill.quote)?;
        // 只有计价币费用计入本记录的计价币费用累计；基础币/第三币费用
        // 保留在 FillObservation.fee 原币种事实中，不折算、不填零。
        if let Some(actual) = &fill.fee
            && matches!(actual.asset, FeeAsset::Quote)
        {
            let amount = crate::model::amount::QuoteAmount::new(actual.amount)
                .map_err(|_| CoreError::AssetAnomaly("invalid quote fee amount".to_owned()))?;
            self.fee = self.fee.checked_add(amount)?;
        }
        Ok(true)
    }

    /// 状态观察：终结后旧 Open 不复活，重复终结不重复生成动作；
    /// 观察方报告的累计值倒退时不覆盖本地已确认值。
    pub fn apply_status(&mut self, obs: &StatusObservation) -> Result<Vec<ActionKey>, CoreError> {
        if !self.claim(&obs.key) {
            return Err(CoreError::AssetAnomaly(
                "order key does not match local record".to_owned(),
            ));
        }
        if let Some(reported) = obs.cumulative_qty {
            if reported > self.planned_qty {
                return Err(CoreError::AssetAnomaly(
                    "reported cumulative quantity exceeds planned quantity".to_owned(),
                ));
            }
            self.filled_qty = std::cmp::max(self.filled_qty, reported);
        }
        if self.status.is_terminal() {
            return Ok(Vec::new());
        }
        self.status = obs.status;
        if self.status.is_terminal() && self.terminal_actions.insert(obs.action_key.clone()) {
            Ok(vec![obs.action_key.clone()])
        } else {
            Ok(Vec::new())
        }
    }
}

// ---------------------------------------------------------------- Task 7：卖单撤改状态机

/// 每次外部卖单独立归并累计量；旧代次保留用于迟到成交去重。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SellProgress {
    pub order_key: OrderKey,
    pub planned_qty: BaseQty,
    pub fill_cumulative: BaseQty,
    pub status_cumulative: BaseQty,
}

/// 撤改流程：只有旧单终结确认、费用齐全、旧单不再活动后才允许新代次。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepriceState {
    /// 正常挂单，等待成交或超时。
    Idle,
    /// 超时且存在更低合法候选，已请求撤单。
    RepriceRequested,
    /// 撤单动作已发出，等待终结确认；此时旧单仍活动，禁止替换。
    CancelPrepared,
    /// 撤单结果未知/响应丢失，查询中，禁止替换。
    CancelUnknown,
    /// 旧单终结已确认，等待成交费用补齐。
    TerminalConfirmed,
    /// 终结、费用、剩余均已核实，可重新估量并挂新代次。
    ReadyToReplace,
    /// 替换单已发出，等待其确认挂出；不从发出时重新计时。
    AwaitingListing,
}

/// 一格一轮的卖单追价事实；所有时间与标识由调用方显式注入。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepriceContext {
    pub grid_id: GridId,
    pub round_id: RoundId,
    /// 原网格目标卖价：追价不得低于它。
    pub target_price: Price,
    /// 当前实际挂价。
    pub listed_price: Price,
    /// 挂单确认时间（毫秒，显式注入）。
    pub listed_at_ms: u64,
    /// 等待周期，默认 60 秒由输入注入，不写死。
    pub wait_ms: u64,
    /// 最后观察时间，用于检测墙钟倒退。
    pub last_seen_ms: u64,
    pub generation: u32,
    pub state: RepriceState,
    /// 本轮计划卖出数量（来自买入批次）。
    pub planned_qty: BaseQty,
    /// 已确认累计成交；替换单数量只取核实后的剩余。
    pub confirmed_filled_qty: BaseQty,
    pub fees_complete: bool,
    pub old_order_key: OrderKey,
    pub client_order_id: String,
    pub attempt_id: AttemptId,
    /// maker 明确拒单后等待新鲜盘口再原价重试。
    pub maker_rejected: bool,
    pub rejected_at_ms: Option<u64>,
    /// Stop 后显式恢复允许按当前合法候选重挂，不受旧价追价门槛限制。
    #[serde(default)]
    pub replacement_after_stop: bool,
    /// 提交结果未知时持续 NotFound 的次数，用于隔离而非重发。
    pub not_found_queries: u32,
    /// 终结后补录的成交键，避免重复累计、不重算已结算份额。
    pub seen_fill_keys: BTreeSet<FillKey>,
    pub order_progress: BTreeMap<String, SellProgress>,
}

/// 明确 maker 拒单的原意图：等待新鲜盘口后按原价、原量、maker-only 重试。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedIntent {
    pub grid_id: GridId,
    pub side: OrderSide,
    pub price: Price,
    pub qty: BaseQty,
    pub client_order_id: String,
    /// 原挂单的幂等键；重试沿用同一键，避免 rebuy 与启动意图键不一致。
    pub action_key: ActionKey,
    pub rejected_at_ms: u64,
}
