#![allow(dead_code)]

//! 测试支持：确定性模拟 Adapter 与单状态文件测试辅助。
//! 纯内存、无网络端点、无墙上时钟；队列耗尽返回 `Unavailable`，不伪造成功。

pub mod mock_adapter;
pub mod polling_disk;

pub use mock_adapter::MockAdapter;
