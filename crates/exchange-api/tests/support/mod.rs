//! 测试支持：可控模拟 Adapter 与最小 Future 执行器。
//!
//! 所有返回值由测试脚本显式排入受控队列；队列为空返回明确错误，绝伪造成功。

#![allow(dead_code)]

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
