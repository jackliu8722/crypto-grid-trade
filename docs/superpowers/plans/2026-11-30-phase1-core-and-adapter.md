# 第一阶段：简化网格核心与 REST 契约实施计划

> **For agentic workers:** 使用 `superpowers:executing-plans` 按任务执行；复选框只登记本版实施进度。用户已授权本版阶段 1 实施与验收，未授权提交或推送。

**Goal:** 按需求 1.0 建立纯轮询决策、固定卖出比例及最小 REST 契约，为单主循环提供可验证的业务基础。

**Architecture:** 沿用现有 crate 边界，复用金额和价格算法；把事件输入转换改为“持久化状态 + 本轮完整观察 → 候选状态 + 动作清单”。成交费用只记录原币事实，预算只在整批完成后释放；不引入私有流、份额结算和第二套恢复流程。

**Tech Stack:** Rust 2024 / MSRV 1.89、已有 `rust_decimal`、Serde；测试使用可控内存 Adapter，不连接账户。

---

## 1. 版本依据与当前基线

- 本版日期：2026-12-02；替代本文件旧任务清单，不沿用旧 `[x]` 表示新需求完成。
- 业务依据：[现货网格需求 1.0](../specs/2026-11-30-spot-grid-requirements.md)。
- 技术依据：[技术设计 1.0](../specs/2026-11-30-spot-grid-technical-design.md)。
- 编写基线：`5d88cd41`，已有五个 crate，包含旧事件核心、账本、恢复和 Binance WS；这些代码的存在不等于本版任务完成。
- 旧计划的执行状态可从 Git 历史查询；[旧阶段验证记录](../../phase1-validation.md)只证明记录时的旧代码行为，不映射到新 A01–A23。
- 旧阶段 2/3 补遗、历史修复计划不再驱动新开发；发生冲突时以需求 1.0 和技术设计 1.0 为准。
- 后续顺序：[阶段 2](2026-12-01-phase2-reliable-runtime.md) → [阶段 3](2026-12-02-phase3-binance-adapter.md)。

## 2. 改造约束与文件职责

本版是替换既有实现的计划，不重新搭空工程。实现开始前核对 Git 状态，在专用分支/工作区实施；不覆盖当前需求和设计文档修改，不删除用户状态文件。

| 文件 | 本阶段处理 |
| --- | --- |
| `crates/grid-core/src/model/amount.rs`、`grid.rs` | 复用 checked 运算、精度对齐和固定网格算法，移除盈利估算依赖 |
| `crates/grid-core/src/model/{order,batch,state}.rs` | 增加简单订单、批次、原始成交费用和闭环阶段模型 |
| `crates/grid-core/src/polling.rs`（实施时创建） | 纯轮询观察归并和动作规划；不含 IO |
| `crates/grid-core/src/{fees,funds,risk,settlement,strategy}.rs` | 盘点调用方；本阶段不扩大旧模型，阶段 3 切换后清理过时接口 |
| `crates/exchange-api/src/{adapter,types,lib}.rs` | 增加 REST 挂单查询契约，统一查询、提交和费用事实 |
| `crates/exchange-api/tests/{adapter_contract,rest_contract}.rs` | 更新受影响调用方，验证最小 REST 契约；新文件实施时创建 |
| `crates/grid-core/tests/{polling_model,polling_grid,polling_plan}.rs`（实施时创建） | 业务不变量和逐轮场景，不复制策略算法 |
| `crates/adapter-binance/src/{lib,rest}.rs`、所有测试 Mock | 契约增加 `open_orders` 时同步适配，不能提交已知无法编译的 workspace |

允许短暂增加独立的 `polling` 模块以保持逐任务可编译；它只有一个生产切换点，阶段 3 必须删除旧事件路径，不能让两套策略同时管理同一状态或订单。

## 3. 执行和验证约定

每个行为任务按“添加行为断言 → 运行并观察相关失败 → 最小实现 → 聚焦验证 → 自审”执行。下列命令和预期均是实施要求，尚未运行。依赖缓存充分时可加 `--offline`；使用 `--locked`，不顺带升级 SDK 或其他依赖。

旧需求专有测试可在对应生产能力正式退役时替换或删除，但必须说明对应规则已取消；仍有效的 maker、未知结果、不超卖、精度和持久化安全断言需要迁移，不能为通过测试直接弱化。

## 4. 任务清单

### Task 1：收敛持久化模型与订单事实

**Files:** `crates/grid-core/src/model/{order,batch,state,amount}.rs`、`src/polling.rs`、`src/lib.rs`；`crates/grid-core/tests/polling_model.rs`。

- [x] 保存账户/策略/网格身份、固定价格表、停止标记、网格阶段（空闲、买单挂出、待卖、卖单挂出、待返买）及持久化订单序号；使用序号生成有策略前缀且不超协议长度的 ID，不靠进程内计数重启归零。
- [x] 订单记录包含提交参数、交易所 ID、请求是否待核实、撤单是否待核实、最终累计量及后继动作是否完成。请求结果和订单最终状态分开表示；`PENDING_CANCEL` 不能当终态。
- [x] 批次保存毛成交、净到账、实际买入 quote 金额、固定计划卖量、累计已卖量、当前及历史卖单身份、比例留下的币和精度残余。卖量在买入事实完整后计算一次，撤改单只承接剩余计划卖量，不再次乘 `sell_ratio`。
- [x] 按订单 + trade ID 保存成交数量、quote 金额、费用资产/金额；支持缺费用后同一笔补齐，不能重复累计数量。已完成订单的原始费用仍可从状态文件读取；不计算费用估值或利润。
- [x] 增加 JSON 往返和重复归并用例：`0.100` 成交、`0.0001 BTC` 费用，净到账应为 `0.0999`；`None → Some` 不重复增加 `0.100`；BNB 费用往返后保留币种和金额；超额或冲突事实返回结构化错误。
- [x] 执行 `cargo test -p grid-core --test polling_model --locked`：上述断言全部通过后才勾选；执行 workspace check 确认调用方兼容。

**建议提交主题：** `refactor(core): model polling orders and raw fill facts`。提交须遵守会话授权，不因本计划自动获得提交权限。

### Task 2：固定网格、卖量和整批预算

**Files:** `crates/grid-core/src/grid.rs`、`src/model/amount.rs`、`src/polling.rs`；`crates/grid-core/tests/polling_grid.rs`。

- [x] 复用已有等差、等比生成算法，去掉 `FeeEstimate`、盈利公式和估值门槛；规范化后严格递增、区间内、无重复，否则拒绝配置。
- [x] 启动校验每格 `floor_to_step(grid_quote_amount / price)` 及该量乘 `sell_ratio` 后的合法卖量；比例只允许 `(0,1]`，不把旧利润留币比例字段自动解释成卖出比例。
- [x] 明确取整计算并写独立数值样例：`actual_received=0.0999`、`sell_ratio=0.99`、`step=0.001`，计划卖量 `0.098`；留存量与精度残余可区分，合计不得超过净来源。
- [x] 预算占用只计算一次：活动/未知买单全额预留 + 未完成批次实际买入 quote 金额 + 本轮新买单逐笔预留。部分卖出不释放批次成本；计划卖量全部完成后整批释放。
- [x] 添加预算反例：已支付 `92`，扣基础币费后成本仍为 `92`；预算 `190.23` 时不能再挂名义额 `98.28` 买单。预算限制不阻止合法来源卖单。
- [x] 覆盖 A01–A03、A08–A10、A17、A19：候选不足只挂可用格，零候选不作为静态配置错误，买一越界不新增买单。
- [x] 执行 `cargo test -p grid-core --test polling_grid --locked`：精确数值、边界和预算用例通过。

**建议提交主题：** `refactor(core): size sells by ratio and reserve whole batch cost`。

### Task 3：两段式纯动作规划

**2026-12-02 实际状态：** 用户已确认零活动买单时沿用持久化最低买点，只从该点下方向下补；首次启动仍按买一选格，原格返买独立执行。对应分支与重启、预算等待、全部人工撤单及下边界回归已通过；全 workspace 398 项通过，格式、Clippy、构建、MSRV 及空白检查通过，见验证记录。

**Files:** `crates/grid-core/src/polling.rs`、`src/model/{state,order,batch}.rs`；`crates/grid-core/tests/polling_plan.rs`。

- [x] 定义本轮观察（挂单列表、已知订单终态、完整成交明细、唯一盘口、显式时间）和动作清单；函数只计算候选状态和固定动作，不查询或提交请求。
- [x] 先归并完整买入事实再规划卖单。`Filled` 但明细未完整或费用缺字段时保留订单与占位，下一轮继续查询；这是等待原始数据，不恢复利润结算状态机。
- [x] 卖单完成生成一个原格返买意图；终态重复查询、后继动作已准备时重启，均不能生成第二笔。历史卖单的累计量按身份去重，替换单仅卖剩余计划量。
- [x] 处理全部状态后只算一次最低买单缺口：计活动买单、本轮返买和未核实买单占位各一次；缺额从最低参照向下找空闲格，跳过未完成批次和人工撤买原格，不为每个买入成交额外补一格。
- [x] 无活动买单时沿用持久化最低买点，只从该点下方向下补；规则已由用户确认并登记至需求与技术设计。首次启动仍按买一选格，原格返买独立执行，不按当前盘口重新铺网格。
- [x] 追价只规划撤旧，替换最早下一轮生成；候选 `ceil_to_tick(max(target, ask))` 严格低于挂价才撤。同价/更高、尚未超时、停止中均不追价。
- [x] 测试 A04–A07、A11–A12、A18、A22–A23：多笔成交同轮只补一个总缺口；人工撤单不原位补；旧卖单未终结不新挂；同轮动作共用盘口且执行阶段不重算。
- [x] 执行 `cargo test -p grid-core --test polling_plan --locked`：动作数量、网格归属、剩余量和幂等断言通过。

**建议提交主题：** `refactor(core): plan one polling cycle before sending orders`。

### Task 4：最小 REST 接口与可控模拟

**Files:** `crates/exchange-api/src/{adapter,types,lib}.rs`、`tests/rest_contract.rs`、`tests/support/mock_adapter.rs`；`crates/adapter-binance/src/{lib,rest}.rs`；`crates/grid-runtime/tests/support/mock_adapter.rs`。

- [x] 增加 `open_orders(instrument)`，其余保留规则、盘口、查单、成交分页、maker 下单、撤单、余额；异步借用显式写成同一 `'a`，验证对象安全且不泄漏 SDK 类型。
- [x] 同一个接口变更内同步所有实现者和调用方。旧 `subscribe` / 估费接口只为编译旧路径暂存，阶段 3 切换时统一删除；轮询模块不得调用它们。
- [x] 明确提交 Accepted / DefinitivelyRejected / OutcomeUnknown、查询 Found / NotFound / Err、撤单确认/未知/未找到，以及分页完整性。HTTP 200 坏响应也不能当明确未成交。
- [x] 模拟 Adapter 记录查询/下单次序、ID、价格和数量；按脚本返回错误，空脚本不假装成功，不读取真实凭证。
- [x] 契约测试断言原价原量 `LIMIT_MAKER`、`NotFound` 与失败分开、费用可缺失、分页游标递增、手工单不被接管。检查第二套模拟原生符号映射仍使用相同核心决策。
- [x] 执行 `cargo test -p exchange-api --test rest_contract --locked` 与 `cargo check --workspace --all-targets --locked`：全部调用方可编译。

**建议提交主题：** `refactor(adapter): add polling rest contract and open orders`。

### Task 5：阶段验收与记录

**Files:** `docs/phase1-validation.md`、`AGENTS.md`（实施时仅更新真实进度/索引）；本阶段实际改动文件。

- [x] 运行第 5 节验证并记录新基线、命令、退出码、A01–A12/A17–A19/A22–A23 的实际覆盖；旧验证记录加历史分界，不把旧断言算作本版证据。
- [x] 记录仍临时存在的旧入口，列明阶段 3 删除点；不声称轮询运行时、状态文件或运行入口已经完成。
- [x] 审查资产来源、预算、重复事实、原始费用保留及失败隔离，再进入阶段 2。

## 5. 阶段完成判据

- [x] Task 1–4 的聚焦测试通过。
- [x] `cargo fmt --all -- --check`。
- [x] `cargo test --workspace --locked`。
- [x] `cargo clippy --workspace --all-targets --locked -- -D warnings`。
- [x] `cargo build --workspace --locked`。
- [x] `cargo +1.89.0 check --workspace --all-targets --locked`。
- [x] `git diff --check`；新文件另检查内容和空白。
- [x] 没有生产账户、实盘、部署操作；未获得授权的提交/推送不执行。

本阶段成功标准是纯决策和 REST 契约成立，不是生产可运行。状态文件和主循环由阶段 2 交付，真实形态的本地 HTTP 闭环和运行入口由阶段 3 交付。
