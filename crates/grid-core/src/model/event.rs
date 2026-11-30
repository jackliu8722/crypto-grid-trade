//! 动作类型与幂等动作键。

use crate::model::ids::{GridId, RoundId, RunId};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ActionKind {
    NewBuy,
    SourceSell,
    ReplaceSell,
    Query,
    Cancel,
}

/// 幂等键：RunId + GridId + RoundId + ActionKind（技术设计第 4.3 节）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ActionKey {
    pub run_id: RunId,
    pub grid_id: GridId,
    pub round_id: RoundId,
    pub action: ActionKind,
}
