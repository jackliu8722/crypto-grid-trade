//! 统一交易所 Adapter 契约：核心与交易所协议之间的 REST-only 边界。
//!
//! 本 crate 不依赖 Tokio、HTTP、文件系统、Binance SDK 或墙上时钟；
//! 协议差异由具体 Adapter 转换，核心只依赖标准契约类型。

pub mod adapter;
pub mod polling;
pub mod types;

pub use adapter::{AdapterFuture, ExchangeAdapter};
pub use types::*;
