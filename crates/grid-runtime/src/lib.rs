//! `grid-runtime`：单账户 REST 轮询协调器与原子持久化执行器。
//!
//! `poller` 完成只读 REST 查询并返回候选计划；`executor::PollingRuntime`
//! 原子保存整轮意图后逐笔发送请求并保存回执；时间与 Adapter 均由调用方显式注入。

pub mod executor;
pub mod poller;
