//! 现货网格核心：领域类型与纯状态转换。
//!
//! 本 crate 不依赖 Tokio、HTTP、文件系统、环境变量或墙上时钟。

pub mod fees;
pub mod funds;
pub mod grid;
pub mod model;
pub mod risk;
pub mod settlement;
pub mod strategy;

pub mod polling;
