//! 现货网格核心：领域类型、固定网格、REST 轮询模型与纯决策。
//!
//! 本 crate 不依赖 Tokio、HTTP、文件系统、环境变量或墙上时钟。

pub mod grid;
pub mod model;
pub mod polling;
