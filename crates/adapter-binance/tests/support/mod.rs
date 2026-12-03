//! 测试支持模块按测试目标分别编译，未使用的导出不代表缺陷。
#![allow(dead_code, unused_imports)]

//! 本地 HTTP 模拟端点：脚本化响应 + 请求记录，不连接任何真实交易所。

pub mod mock_http;
pub mod mock_ws;
pub mod stateful_http;

pub use mock_http::{MockExchange, MockResponse};
pub use mock_ws::MockWs;
