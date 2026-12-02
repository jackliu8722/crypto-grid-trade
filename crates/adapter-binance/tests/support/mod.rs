//! 本地 HTTP 模拟端点：脚本化响应 + 请求记录，不连接任何真实交易所。

pub mod mock_http;

pub use mock_http::{MockExchange, MockResponse};
