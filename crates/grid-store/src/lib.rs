//! `grid-store`：单账户 JSON 原子状态文件、独占文件锁与目录/权限约束。
//!
//! 本 crate 只负责文件持久化格式与完整性，不实现交易策略、不接入账户、
//! 不读取墙上时钟；身份、时间与状态负载均由调用方显式注入。

pub mod error;
pub mod layout;
pub mod state_file;

pub use error::StoreError;
pub use layout::{FileLock, validate_id};
