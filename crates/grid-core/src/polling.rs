//! REST 轮询的持久化事实与纯决策；不读取 IO、时间或凭证。
//! 旧事件路径只为迁移兼容暂存，不能与本模块同时管理订单。
mod model;
pub use model::*;
mod sizing;
pub use crate::model::amount::SellRatio;
pub use sizing::*;
mod plan;
pub use plan::*;
