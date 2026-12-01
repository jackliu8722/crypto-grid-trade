//! 测试支持：可控模拟 Adapter、最小 Future 执行器与跨层测试驱动器。
//!
//! 所有返回值由测试脚本显式排入受控队列；队列为空返回明确错误，绝伪造成功。

// 支持模块同时服务于 adapter_contract 与 closed_loop 两个测试二进制，
// 单个二进制未使用的安排方法与执行器不应误报为缺陷。
#![allow(dead_code)]

pub mod driver;
pub mod mock_adapter;

pub use mock_adapter::*;

use std::future::Future;
use std::task::{Context, Poll, Waker};

/// 模拟实现的 Future 立即就绪，无需异步运行时或 sleep。
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = Box::pin(fut);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("mock adapter future must be immediately ready"),
    }
}
