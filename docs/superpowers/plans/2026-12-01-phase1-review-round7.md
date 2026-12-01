# 第一阶段第七轮审查修复计划

目标：修复 main `bb69204` 审查确认的四项停止恢复与查询退避缺陷，沿用已确认的原批次闭环、maker-only、来源隔离和显式恢复规则。使用专用分支；不访问交易账户，不增加生产运行时或事件字段。追价上下文增加停止恢复标记，缺字段默认 false，保持旧状态可读。

## 实施步骤

- [x] 将外置探针迁入正式回归并确认失败：已知撤单终态后 Stop、目标价卖单停止后恢复、停止期间买入成交后恢复、卖单提交临时错误后的查询限频。
- [x] 核心：停止保留已确认的终态/待替换事实，不再次撤销已知终态订单；显式恢复与 RecoverComplete 共用缺失首次卖单检查，保留已有代次身份。
- [x] 核心：用停止恢复标记区分普通追价；旧单已确认终结后，显式恢复按当前合法候选重挂。覆盖同价、更高价、新代次清除标记和普通追价不抬价；旧状态缺字段可读。
- [x] 测试驱动器：按策略及完整订单身份合并查询入口，保留已有查询的延后期限；临时错误、NotFound 和 Found 的原身份核实及资金预占语义保持不变。
- [x] 运行聚焦回归及受影响测试，独立复核差异，运行 workspace 测试、格式、Clippy、构建、MSRV 和空白检查。
- [x] 同步技术设计及阶段验证记录，仅登记实际观察结果。

## 文件与验证

- `crates/grid-core/src/model/order.rs`、`crates/grid-core/src/strategy.rs`、`crates/grid-core/tests/review_round4.rs`：停止与恢复的状态转换、卖单数量和唯一性。
- `crates/exchange-api/tests/support/driver.rs`、`crates/exchange-api/tests/closed_loop.rs`：自然生成的卖单未知查询链及显式时间退避。
- `docs/superpowers/specs/2026-11-30-spot-grid-technical-design.md`、`docs/phase1-validation.md`：规则说明及验证证据。

成功标准：四条原复现全部通过；停止期间无新增交易；恢复只卖剩余来源且不重复下单；查询限频到期前不调用 Adapter；现有活动单同价/涨价不撤改行为保留。提交、推送和合并遵循用户已有及后续授权。
