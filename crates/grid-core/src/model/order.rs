//! 订单记录、归属与逐笔成交去重。

use crate::model::CoreError;
use crate::model::amount::{BaseQty, Price, QuoteAmount};
use crate::model::event::ActionKey;
use crate::model::ids::{AccountKey, AttemptId, BatchId, FillKey, InstrumentId, OrderKey, RunId};
use crate::model::state::{OrderStatus, SubmissionTrust};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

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
    pub fee: QuoteAmount,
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
        self.fee = self.fee.checked_add(fill.fee)?;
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
