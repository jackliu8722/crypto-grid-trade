# 第二阶段「可靠运行」验收与实际验证记录

本记录只登记实际执行的本地检查与模拟验证，不代表实盘、部署或账户授权。依据：[需求 §8/§11](superpowers/specs/2026-11-30-spot-grid-requirements.md)、[技术设计 §8/§11](superpowers/specs/2026-11-30-spot-grid-technical-design.md)、[阶段 2 设计补遗](superpowers/specs/2026-12-01-phase2-reliable-runtime-design.md)、[阶段 2 计划](superpowers/plans/2026-12-01-phase2-reliable-runtime.md)。第一阶段基线见 [阶段一验证记录](phase1-validation.md)。

## 1. 本轮对象

| 项目 | 实际状态 |
| --- | --- |
| 日期 | 2026-12-01 |
| 分支 | `feat/task1-grid-store-journal`（Task 1–5 各一个本地提交；未 push、未建 PR、未合并） |
| 基线 | `b362b27`（第一阶段收口，`main`/`origin/main` 同点） |
| 工作区 | 阶段 2 计划与设计补遗已在 Task 6 作为独立本地提交纳入版本控制；本分支未 push、未合并到 `main` |
| 工具链 | cargo / rustc 1.94.1；额外检查 MSRV 1.89.0 |
| workspace | 新增 `grid-store`、`grid-runtime`；既有 `grid-core`、`exchange-api` 公共接口未改动 |
| 生产路径 | 无真实账户、网络、真实凭证、墙上时钟；测试用临时目录真实文件 IO + 模拟 Adapter |

## 2. 实际验证

以下为最终整仓检查结果，不把中途失败算作通过；全部命令实际执行、退出码均为 0。

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo test --workspace --locked --offline` | 退出码 0；321 passed / 0 failed |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件空白检查 | `git diff --no-index --check /dev/null <文件>` 逐个检查，均无空白问题 |
| 生产路径扫描 | `grid-store/src`、`grid-runtime/src` 无 `unwrap`/`expect`/`panic!`/`#[allow]` |

`--offline` 依据：本阶段新增依赖（`sha2 0.10.9`、`digest 0.10.7`、`block-buffer 0.10.4`、`crypto-common 0.1.7`、`generic-array 0.14.7`、`typenum 1.20.1`、`cpufeatures 0.2.17`、`version_check 0.9.5`、`tokio 1.53.1`（仅 `rt` feature）、`pin-project-lite 0.2.17`）及其传递依赖全部本地缓存，不需网络。首次解析依赖未用 `--locked`，之后全部使用 `--locked`；`Cargo.lock` 已由 MSRV 感知解析器锁定为 Rust 1.89 兼容版本。`File::try_lock` 已在 1.89 工具链实测可用。

## 3. 测试清单

数量来自最终整仓测试实际输出与 `cargo test --workspace --locked --offline -- --list`（321 项一致）。时间、标识、成交与 Adapter 响应全部显式注入，不用 `sleep`、真实凭证或交易所。

| 测试文件（均位于 crates/ 下） | 数量 | 阶段 |
| --- | --- | --- |
| `grid-core/tests/amounts.rs` | 9 | 第一阶段 |
| `grid-core/tests/funds.rs` | 12 | 第一阶段 |
| `grid-core/tests/grid.rs` | 5 | 第一阶段 |
| `grid-core/tests/lifecycle.rs` | 11 | 第一阶段 |
| `grid-core/tests/orders.rs` | 7 | 第一阶段 |
| `grid-core/tests/repricing.rs` | 23 | 第一阶段 |
| `grid-core/tests/review_round4.rs` | 41 | 第一阶段 |
| `grid-core/tests/risk.rs` | 7 | 第一阶段 |
| `grid-core/tests/settlement.rs` | 9 | 第一阶段 |
| `grid-core/tests/strategy.rs` | 36 | 第一阶段 |
| `exchange-api/tests/adapter_contract.rs` | 13 | 第一阶段 |
| `exchange-api/tests/closed_loop.rs` | 32 | 第一阶段 |
| `grid-store/tests/store.rs` | 15 | Task 1 |
| `grid-store/tests/locks_rotation_recovery.rs` | 23 | Task 2 / 契约回归 / 第二轮 #4 #5 #13 |
| `grid-store/src/layout.rs`（lib 单元测试） | 1 | 第二轮 #12 |
| `grid-runtime/tests/commit_gate.rs` | 14 | Task 3 / 审阅回归 |
| `grid-runtime/tests/recovery.rs` | 17 | Task 4 / Task 5 / 审阅回归 |
| `grid-runtime/tests/crash_windows.rs` | 10 | Task 5 |
| `grid-runtime/tests/contract_regressions.rs` | 13 | 14 项契约缺陷回归 |
| `grid-runtime/tests/recovery_gate_regressions.rs` | 23 | 第二轮 13 项缺陷回归、卖单挂出上报（§11）、第三轮 5 项回归（§12） |
| **合计** | **321** | |

除上表所列 lib 单元测试外，其余 lib / doc-test 各 0 项。较第一阶段基线（205 项）新增 116 项，未删除或放宽任何既有断言；未改动 `grid-core`/`exchange-api` 公共接口。Task 5 编写崩溃窗口证据时发现「重启后未决计划动作未纳入查询」缺口，已补 `restart_queries_unresolved_planned_actions_by_original_client_id` 失败优先回归；合并前独立审阅又发现两处确定性缺陷并各补一项失败优先回归（见 §9）；用户随后提出的 14 项契约缺陷逐项复现并修复后，新增 `contract_regressions.rs` 13 项回归（见 §10）；第二轮 13 项缺陷修复后新增 22 项回归，卖单挂出上报修复后新增 2 项（见 §11），第三轮 5 项缺陷修复后新增 5 项（见 §12）。

## 4. 崩溃窗口与重启证据（Task 5）

证据使用真实临时目录文件 IO、`sync_all`、原子替换、文件锁与确定性故障注入（`CommitFault` 只失败、不绕过）。技术设计 §8.3 的 7 类崩溃点与本阶段测试的对应：

| 崩溃点 | 证据测试 | 关键断言 |
| --- | --- | --- |
| 意图及预占尚未完成持久化 | `w1_intent_not_persisted_discards_candidate` | 追加前失败：候选状态不安装、账本无该批次、重启后无策略、无未决动作 |
| 已准备请求，但尚未发送 | `w2_prepared_request_not_sent_is_verified_by_known_order_query` | 重启后按稳定客户端 ID 查询原请求，不凭内存阶段猜「未发送」；`queried_orders > 0` |
| 下单被接受，响应未落账 | `w3_accepted_response_not_committed_keeps_old_identity_unresolved` | 交易所已接受但回执提交失败：旧订单身份仍为未决，重启必须查询，不重复下单 |
| 成交已落账，后续提交缺失 | `w4_fill_committed_then_later_submit_missing` | 成交批次已提交、后续批次未提交；重启状态与成交后状态逐字段一致 |
| 撤单中崩溃 / 结果未知 | `w5_unknown_in_flight_request_is_queried_on_restart` | `OutcomeUnknown` 落账后重启状态守恒，恢复查询旧请求后才放行 |
| 快照替换中崩溃 | `w6_snapshot_replace_crash_keeps_recovery_chain`、`snapshot_fallback_when_current_missing_keeps_recovery_chain` | 快照失败置账本屏障；已提交日志批次与上一有效快照保留，不按空账户处理 |
| 保留挂单退出后重启 | `w7_keep_orders_exit_then_restart` | 重启状态与退出前一致、网格格数与订单身份守恒，恢复查询已知订单后放行 |

补充证据：`duplicate_events_do_not_double_count_after_restart`（重复/迟到同 event_id 不重复记账）、`repeated_restart_is_deterministic`（多次重启状态逐字段一致）、`second_process_cannot_open_same_account_directory`（同目录第二实例被独占锁拒绝）、`incomplete_trailing_line_is_quarantined_then_clean`（半行只隔离一次且不静默回放）、`sequence_gap_across_segments_is_rejected`、`bad_complete_line_is_error_protected`、`tail_in_non_last_segment_is_error_protected`（序号断裂/中段损坏/非末段残段错误保护）。所有窗口均断言网格格数（9 格）、买入订单客户端 ID 唯一、利润囤币与精度残余为 0，即数量、批次、订单、成交守恒。

## 5. 验收场景追踪

按实施计划 §5 要求登记 A19–A20、A13–A16、A30–A32、A43–A46 的证据强度。标签：`已验证（本阶段）` = 本阶段有真实文件 IO 或确定性故障回归；`沿用第一阶段` = 第一阶段纯领域测试已覆盖、阶段 2 未改变该行为；`部分验证` = 覆盖前置条件但未覆盖完整业务闭环；`Unverified` = 尚未验证。

| 编号 | 结论 | 说明 |
| --- | --- | --- |
| A19 | 已验证（本阶段） | 半行尾部隔离且不回放、状态未知订单不重复提交（`w*`、grid-store 尾部/序号测试） |
| A20 | 部分验证 | 同进程双句柄独占锁冲突已验证；真实第二进程并发 `Unverified` |
| A13 | 沿用第一阶段 | `unknown_manual_order_triggers_no_strategy_action`；恢复只收集已知订单键，未认领陌生订单 |
| A14 | 已验证（本阶段） | `w3`/`w5` 与恢复查询原请求；`recovered_unresolved` 计划下单动作只转为查询、不重发 |
| A15 | 部分验证 | `w7`/`w4` 覆盖保留挂单重启与成交落账；停机期间完整补卖/撤旧买重排的端到端闭环 `Unverified` |
| A16 | 沿用第一阶段 | `stopping_records_fills_without_new_orders_and_other_strategy_continues`、`cancel_race_uses_only_verified_remaining_quantity` |
| A30 | 部分验证 | `w4` 覆盖成交已落账后崩溃；重启撤单竞态完全成交的完整重排 `Unverified` |
| A31 | 沿用第一阶段 | `partial_cancel_with_asset_creates_residual_sell_without_extra_bottom_buy` |
| A32 | 沿用第一阶段 | `replenishment_does_not_place_zero_quantity_buy`、`maintenance_*` 系列 |
| A43 | 沿用第一阶段 | 卖单终结与剩余份额相关测试；阶段 2 未改核心闭环 |
| A44 | 已验证（本阶段） | `stopped_strategy_is_not_auto_recovered` 与 `stopped_strategy_does_not_auto_recover`（阶段 1）；恢复门控对 Stopped/Ended/Stopping 不发 `RecoverComplete` |
| A45 | 部分验证 | `incomplete_fill_page_blocks_release`、`cancel_result_marks_fees_incomplete`（费用未恢复不放行）；重启后独立结算不重复份额的完整路径 `Unverified` |
| A46 | 已验证（本阶段） | `w2`/`w4` 与 `unresolved_actions`：持久化事件中计划动作与回执配对，未决动作恢复补查询，不与已有意图重复 |

## 6. 未验证边界与生产边界

- 真实账户、实盘下单/撤改单、部署、启停服务与生产配置修改均**未授权、未执行**；实现交易能力、通过测试或本地服务运行不替代授权。
- 未接入 `binance-sdk`、真实 HTTP/WS、私有流、真实凭证（阶段 3）；TOML/CLI/控制 socket/状态视图/日志轮转/退出信号（阶段 4）未实现。
- 崩溃窗口用确定性落盘状态与「只失败」故障注入模拟，**未执行真实进程 kill**；磁盘满、EIO、权限故障、跨平台目录 `fsync` 语义 `Unverified`（本机 macOS 已实测目录 `fsync` 可用）。
- 历史无限增长时的磁盘占用不承诺固定上限，归档前不截断事实记录（契约 B5）；阶段 2 不清理历史日志段。
- 快照/日志格式一经落盘即为磁盘契约；`schema_version` 未知版本拒绝写入、不自动迁移或跳过，本阶段**无迁移能力**。
- 独立持久化事件枚举的 `StateCommitted.state_json` 仍是 `AccountState` 的 Serde 形状（作为带版本的不透明负载），未与 `grid-core` 内部形状完全解耦；后续形状变更需要迁移设计。
- 真实第二进程锁竞争、锁句柄崩溃后释放的跨进程行为 `Unverified`。

## 7. 与计划/设计补遗的偏差

| 项 | 计划/补遗表述 | 实际实现与理由 |
| --- | --- | --- |
| 运行时技术栈 | 计划 Tech Stack 写「Tokio（有界队列/定时器/异步任务）」 | 仅用 `tokio` `rt` feature 作 current-thread 执行器解析模拟 Adapter 的立即就绪 future；有界队列为 `VecDeque` + 容量检查，时间由 `Clock` 注入，不使用 `tokio::time`/`sleep`。理由：已批准补遗契约 D3「确定性定时器与可注入时钟；真实退避计时执行属阶段 4」、AGENTS.md §5 确定性同步要求与 §4 最小依赖。真实异步 I/O 与退避计时留阶段 3/4 |
| 持久化事件与 `DomainEvent` 映射 | 补遗 A1「独立持久化事件枚举」、A5「持久化事件 → 恢复成 `AccountState` 并与 `decide` 一致」 | 磁盘记录外框为 `grid-runtime` 自有 `PersistedBatch`/`PersistedEvent`（不复用 `DomainEvent` Serde 形状）；批次内 `StateCommitted` 带提交后状态，使恢复无需重跑 `decide` 即可确定性还原并做逐字段一致性断言。A5 的「与直接 `decide` 结果一致」由 `state_is_restored_from_committed_batch_after_restart` 与 `snapshot_replays_only_records_after_last_seq` 验证 |
| 快照周期触发 | 补遗 B1「每 1000 提交或 60 秒可配置初值」 | `Coordinator::maybe_snapshot()` 按提交数与注入时钟同时判定，由运行时在提交边界调用；测试用显式小阈值验证，未悄悄固化为默认值 |
| 配置注入 | 补遗 D1「阶段 2 不实现 TOML/CLI」 | `RuntimeConfig` 全部字段显式构造、无 `Default`，资金上限为正值校验（D2）；无端点/凭证字段 |

## 8. Git / PR 状态

阶段 2 全部改动（Task 1–6、合并前独立审阅修复、三轮用户缺陷修复、卖单挂出上报修复，以及计划、设计补遗与验收记录）通过 PR #12 提交至 `origin`（https://github.com/jackliu8722/crypto-grid-trade/pull/12）。仓库无 CI workflow；本地验证见 §2。PR 合并、`main` 同步与分支清理按用户授权执行，最终状态以远端仓库为准；未授权实盘、部署或生产配置变更。

## 9. 合并前独立审阅（只读复核 + 已修缺陷）

用户要求「先补独立审阅再合并」。本轮重新读取当前源码（不复用之前结论），审查 `main..HEAD` 的提交闸门、恢复编排、持久化格式与守恒断言。结论：未发现 🔴 High；发现 2 处 🟡 Medium 确定性缺陷并已按失败优先回归修复；另列 2 项需设计决策的 🟡 Medium 与若干 🟢 Low（未擅自修改）。

| 级别 | 问题 / 证据 | 处理 |
| --- | --- | --- |
| 🟡 Medium | `Coordinator::step` 取队首输入，核心明确拒绝（如重复 `Start` 的 `StateConflict`）或持久化映射失败时以 `?` 上抛且输入不出队，后续每个 `submit` 反复处理同一失败，事件队列永久阻塞 | **已修**：`fix(runtime): do not block the event queue on rejected inputs`。回归 `rejected_core_input_does_not_permanently_block_the_event_queue` 先失败后转绿 |
| 🟡 Medium | `recover_known_orders` 用 `submit` 发 `ManualRecover`/`RecoverComplete`，而 `submit` 处理队首；恢复前队列非空时控制事件错位，恢复返回 `released=true` 但生命周期仍停在 `Recovering`（虚假放行） | **已修**：`fix(runtime): refuse known-order recovery while inputs are queued`。回归 `recovery_refuses_to_release_with_pending_queued_inputs` 先失败后转绿 |
| 🟡 Medium | `pre_send_check` 只校验单笔名义额 ≤ `strategy_budget`，未串接 `grid-core::funds::AccountFunds` 的 `available()`/`reserve()` 累计共享资金占用；技术设计 §11.3 阶段 2 含「资金预占」，第一阶段 `TestDriver` 有该语义 | **未修，需设计决策**：`AccountFunds` 当前不实现 Serde，接入需决定资金状态的持久化位置与格式（存储格式/公共接口变更）。按 AGENTS.md §2/§3.3 应先形成可审阅方案并批准，不在只读审阅中擅自扩范围。建议作为独立后续任务 |
| 🟡 Medium | 账户级 `journal_barrier` 仅内存态，重启后 `Coordinator::open` 置 false；若调用方不先走 `recover_known_orders` 即可提交新输入。账本写失败时屏障本身无法落盘（写不进去），故只能内存态 | **未修，已登记边界**：生产运行入口与流程编排属阶段 4；阶段 2 由测试驱动负责先恢复后提交。真实账户/实盘未授权，见 §6 |
| 🟢 Low | `journal_barrier` 置位后进程内无显式解除路径（仅重启），`ControlCommand::JournalFault { repaired: true }` 只清策略级屏障 | 保守方向、不造成资金风险；不修改 |
| 🟢 Low | `Ledger::take_snapshot` 若在无新提交时被重复调用，会覆盖 `snapshot.previous.json` 并 `File::create` 同名空段；`Coordinator::maybe_snapshot` 已有 `commits == 0` 保护 | 正常流程不触发，恢复链仍自洽；不修改 |
| 🟢 Low | `quarantine_tail` 同名隔离文件会被后续残段覆盖；旧残段为未提交字节、无状态意义 | 不影响恢复；不修改 |
| 🟢 Low | `TaskRunner` 的 `attempt_id` 与 `event_id` 共用计数后缀，仅用于标识 | 无正确性影响；不修改 |

审阅后全套验证重新执行：fmt / 276 项测试 / clippy `-D warnings` / build / MSRV 1.89 / `git diff --check` 全部退出码 0；生产路径无 `unwrap`/`expect`/`panic!`/`#[allow]`。`docs` 未因审阅改动业务规则或公共接口。

## 10. 用户提出的 14 项契约缺陷（已全部修复）

用户逐项列出 14 项问题并要求核查。核查方法：重新读取 7 个相关源文件当前内容，并在 `/tmp` 独立 crate（path 依赖工作区 4 个 crate，复用仓库 `MockAdapter`）复现行为断言，**未修改仓库**。`umask 022` 下 14 项全部 `Confirmed`（直接检查源码 + 探针观察）。随后用户授权「就在当前分支修」，按依赖关系分组实施。

| 编号 | 修复要点 | 回归（均在 `contract_regressions.rs` / grid-store 测试） |
| --- | --- | --- |
| #1 | `TaskRunner::run` 事件身份改为「调用方注入的持久化 namespace + 实例单调递增执行号 + 动作序号」，去掉每次 run 重置的局部计数器；`Coordinator::allocate_event_tag()` 以账本 `last_seq` 为命名空间起点 | `r1_execution_ids_are_unique_across_batches` |
| #12 | `run()` 返回 `RunOutcome { events, failed }`，逐动作独立交付；后续失败不丢弃前序成功回执；`run_strict()` 保留严格模式 | `r12_partial_batch_keeps_earlier_successes` |
| #2 | `unresolved_actions(recovered, state)` 合并日志未决与**完整 `AccountState` 重建**（`pending_buys` / `cells[].buy` / `sell_key` / `sell_attempts`），快照后日志为空也能恢复；`recovery_queries_from_state` 在恢复流程中同样合并 | `r2_snapshot_rebuilds_pending_buys_as_recovery_queries` |
| #3 | 计划与回执按 `OrderKey.client_order_id` 配对消解，不再按可复用的 `ActionKey`；同业务键的新客户端 ID 重试不再被旧回执误消解 | `r3_old_receipt_does_not_suppress_new_client_id_retry` |
| #4 | 私有流事件实际映射为 `InputEvent` 并提交核心（Book/Order/Fill/Balance），按成交身份去重；`Health(false)` 直接阻止放行 | `r4_stream_facts_are_merged_and_disconnect_blocks_release` |
| #5 | 逐项统计 `StillNotFound`、非终态观察、未知撤单与 `pending_buys`；有未知请求禁止 `RecoverComplete` | `r5_not_found_requests_block_recovery_completion` |
| #6 | `Coordinator::open` 对已有策略运行记录置 `recovery_barrier`；`pre_send_check` 在屏障下返回 `PrivateStreamUnverified`；仅核实完成后 `clear_recovery_barrier()` | `r6_restart_sets_recovery_barrier_until_verified` |
| #7 | 从已持久化状态重建所有策略的累计计价币占用，`used + notional > strategy_budget` 即拒绝；不再用单笔比较 | `r7_cumulative_notional_is_bounded_by_strategy_budget` |
| #8 | `recover()` 以跨段连续游标遍历全部有效记录；无快照时首段必须从 1 开始、段名首序号必须等于段内首条记录 seq、空段只允许接续链的最后一段；缺失历史返回 `MissingHistory` | `missing_opening_history_is_error_protected` |
| #9 | 永久失效动作（`Lifecycle`）直接清除不压回队首；暂时等待动作移入独立 `waiting_actions`，由 `retry_waiting()` 显式重试 | `r9_invalid_actions_do_not_block_cancel_forever` |
| #10 | 发送前核对 `manual_invalidated`、实际 `client_order_id` 是否仍在 `pending_buys` / `cells[].buy` 中 | `r10_manually_invalidated_intent_is_not_resent` |
| #11 | 新买/卖/替换必须存在已验证 `book_at_ms` 与 `rules`，且盘口与动作年龄都在有效期内；查询/撤单不受旧报价阻塞 | `r11_missing_verified_book_blocks_new_buy`、`pre_send_check_blocks_stale_book_after_time_advance` |
| #13 | `Stopping` 恢复走独立分支（仅查询/撤单/记账），核实无未知请求后发 `StopProgress` 进入 `Stopped` | `r13_stopping_restart_completes_stop_verification` |
| #14 | `create_private_file()` 统一以 0600 创建并校正日志段/快照/隔离/锁文件；`verify_permissions()` 检查已有目录 0700、文件 0600；新增 `StoreError::Permission` | `all_state_files_are_created_0600`、`loose_existing_state_file_permissions_are_rejected` |

实现偏差说明：#7 的累计占用从已持久化 `AccountState` 重建（等价于来源/成本/预占的快照），未新增独立的 `AccountFunds` 持久化字段，避免未经方案批准改动磁盘格式；#1 的执行身份以持久化账本序号为命名空间（非随机源、非墙上时钟），符合契约 A4/D3。既有测试随行为变更同步（注入已验证盘口、恢复 mock 改为核实终态），未删除或放宽断言。

修复后全套验证重新执行：fmt / **292 项测试** / clippy `-D warnings` / build / MSRV 1.89 / `git diff --check` 全部退出码 0；生产路径无 `unwrap`/`expect`/`panic!`/`#[allow]`。

## 11. 第二轮 13 项缺陷（已全部修复）

用户逐项列出 13 项问题并要求核查。核查方法：重新读取 `coordinator.rs`、`recovery.rs`、`tasks.rs`、`persist.rs`、`ledger.rs`、`layout.rs`、`journal.rs`、`segments.rs` 当前内容，并用临时探针测试文件（未跟踪，核验后删除，`git status` 干净）复现行为，**核查阶段未修改仓库**。13 项全部 `Confirmed`；两处与描述有出入：#2 的「预算 200」序列在修复前被 #8 的重复计入先行拦截（记账空洞独立存在）；#4 仅在回退上一快照且更早的段同时缺失时静默跳过（更早段仍在时报 `sequence gap`）。随后用户授权「修」，在当前分支逐项修复。

| 编号 | 修复要点 | 回归 |
| --- | --- | --- |
| #1 | 发送闸门按动作类型核对意图：`NewBuy` 查待买占位/活动买单，`SourceSell` 查所属轮次当前代次（未关闭、未终结），`ReplaceSell` 查追价上下文的当前代次；不再对全部下单动作只认买单身份 | `q1_source_sell_passes_the_dispatch_gate`、`q1_replace_sell_passes_the_dispatch_gate` |
| #2 | 共享占用从已持久化状态重建为「待买占位 + 活动买单全额预占 + 未闭环轮次未卖出数量的买入成本」；成交后预占转为批次成本，不随订单状态迁移消失 | `q2_unsold_round_cost_counts_against_budget` |
| #3 | 恢复只查询并归并**所属策略**的已知订单；私有流的订单/成交按策略归属过滤；`Coordinator` 以 `recovery_pending` 集合记录待恢复策略，全部完成才解除账户级屏障（`mark_strategy_recovered`） | `q3_recovery_keeps_strategy_ownership_and_account_barrier` |
| #4 | `recover()` 要求快照之后第一条记录恰为 `last_seq + 1`，否则 `MissingHistory` | `journal_gap_right_after_snapshot_is_error_protected`、`snapshot_anchored_history_still_replays_when_contiguous` |
| #5 | 日志末序号落后于快照视为历史不完整，`Ledger::open` 拒绝（`MissingHistory`）；`last_seq` 不低于快照序号，写入器不再从快照之前的序号续写 | `journal_behind_snapshot_is_rejected_not_resumed`、`snapshot_written_before_rotation_resumes_in_place` |
| #6 | 恢复先提交 `ManualRecover` 进入 `Recovering`，再归并缓冲的流事实；轮次创建时预置、尚未登记代次的 `sell_key` 不作为已知订单查询；从未确认的请求连续两次 `NotFound` 后按原客户端 ID 重新调度 | `q6_buffered_fill_is_merged_inside_recovering`、`q6d_emitted_but_unsent_sell_is_redispatched`、`q6b_never_sent_intents_are_redispatched_with_original_ids` |
| #7 | 卖单成交按订单归属生成逐笔份额的 `FeeCompleted` 与 `SettlementCompleted`；放行前检查每个未闭环代次的费用与结算覆盖，未覆盖计入未决 | `q7_sell_fill_with_fee_settles_the_round`、`q7_sell_fill_without_recovered_fee_blocks_release` |
| #8 | 候选买单自身的预占（占位或活动买单）从占用中扣除后再比较预算，只计一次 | `q8_candidate_reservation_is_counted_once` |
| #9 | 按每笔订单的恢复目标判定：核实为 Open 的旧卖单保留并计入 `retained_orders`；旧买单撤销后重新查询，确认终态与竞态成交后才放行 | `q9_open_sell_is_retained_and_recovery_completes`、`q9b_normal_recovery_cancels_old_buys` |
| #10 | `Stopping` 重启后按持久化停止意图重建撤单（全部活动订单），撤单后重新查询；订单全部终结且无未知请求才发 `StopProgress(true, true)`，否则保持 `Stopping` | `q10_stopping_restart_cancels_and_completes`、`q10_stopping_stays_stopping_while_orders_remain_open` |
| #11 | 等待中的交易动作在新的已验证盘口到达后重新核验（`prepared_at_ms` 更新为该盘口时间），不再因创建时间永久滞留；盘口本身过期时仍等待 | `q11_stale_action_is_revalidated_by_fresh_book` |
| #12 | `create_dirs` 逐级创建目录链，每新建一级同步该目录及其父目录；数据根新建时同步其父目录 | `create_dirs_builds_the_full_chain`（仅验证目录链创建；断电持久性见下方边界） |
| #13 | `JournalWriter::open` 统一使用私有文件选项：新建即 0600，已存在文件校正为 0600 | `journal_writer_creates_and_corrects_private_files` |

既有测试的同步修改（未删除或放宽断言）：

- `r5_not_found_requests_block_recovery_completion`：原场景是三笔**从未发出**的 `Prepared` 意图 `NotFound`，按技术设计 §8.3「已准备但尚未发送一律按可能已发出核实旧标识」，核实 `NotFound` 即为从未发出，原断言会造成永久卡死。改为「已确认订单 `NotFound` 保持隔离」，原断言全部保留。
- 恢复类 mock 原先对任意订单都返回同一 `buy-920` 订单键；恢复按客户端 ID 归并结果后，改为按真实订单键返回（`canceled_for`），`incomplete_fill_page_blocks_release` 改由首笔 `Filled` 触发成交明细查询。断言不变。
- 新增结果未知的在途请求场景 `q6c_sent_unknown_request_not_found_stays_isolated`，覆盖 `SentUnknown` + `NotFound` 的隔离。

范围外缺陷（用户授权后修复）：核查 #1 时观察到运行时在卖单被交易所接受后只上报「下单已确认」，从不上报「已挂出」（`SellListed`），核心的追价上下文停留在 `AwaitingListing`，追价计时在运行时永不启动，卖单不会跟随行情重挂。修复：`Coordinator::step` 在卖单确认回执提交后，紧接着按追价上下文提交同一代次的 `SellListed`（挂出时间取注入时钟，等待周期取新增的显式配置 `RuntimeConfig::sell_reprice_wait_ms`，校验为正、无默认值）；该提交失败时挂出事实留在事件队列由下一次 `step` 重试，不静默丢失。回归先失败后转绿：`s1_confirmed_sell_is_reported_listed_and_starts_reprice_timer`、`s2_reprice_timer_cancels_stale_sell_after_wait_period`（等待周期内不追价，超过周期且出现更低合法候选时撤销旧卖单）。

修复后全套验证重新执行：fmt / **316 项测试** / clippy `-D warnings` / build / MSRV 1.89 / `git diff --check` 全部退出码 0。§10 中 #5「`pending_buys` 计入未决」与 #7「累计占用只含待买与活动买单」的表述以本节为准。

本轮仍未验证或需决策的边界：

- #12 的断电持久性为 `Inferred`：未做真实断电实验，跨平台目录 `fsync` 语义未验证。
- 「连续两次 `NotFound` 即从未发出」依赖交易所按客户端订单 ID 查询的最终一致性；真实交易所行为 `Unverified`。重新调度沿用原客户端 ID，重复提交被交易所拒绝时按明确拒单处理。
- 普通恢复撤销旧买单（技术设计 §8.4）与多策略同账户隔离均已由用户确认（2026-12-02）：网格可能变化，重启后旧买单必须撤销；多策略隔离保留在阶段 2 范围内。
- 部分成交后被撤销的卖单，其余量重挂依赖核心追价状态机的后续触发，本轮未验证。
- 累计预算口径为「同时占用」，包含尚未发送的待买占位：预算小于网格全部意图之和时（如预算 200、三格 92/93/94），第一笔买单即等待资金。该口径已由用户确认（2026-12-02）。

## 12. 第三轮 5 项缺陷（已全部修复）

用户列出 5 项问题。核查方法同 §11：读取当前源码并用临时探针复现，探针核验后删除，核查阶段未修改仓库。1、2、4、5 项 `Confirmed`；第 3 项与描述有出入——私有流卖单成交在查单仍为零成交时**不会放行**（成交数量进入卖单代次，覆盖检查因缺少费用与结算事实而拦截），但该成交不会生成结算事实、也不会被成交明细查询覆盖，恢复会一直卡住。性质是可用性而非安全性，修法不变。随后用户对第 5 项选定方案 A 并授权修复。

| 编号 | 修复要点 | 回归（先失败后转绿） |
| --- | --- | --- |
| #1 | `query_round` 以请求身份建立结果槽位；回执必须与请求的账户、交易对、客户端 ID 一致（双方都带交易所订单 ID 时还须相同）；回执错配或缺少回执的请求都按失败计并阻止放行 | `p1_mismatched_query_receipt_blocks_release` |
| #2 | 未闭环批次成本只按「费用完成且已结算」的卖出份额释放；仅成交未结算的份额继续占用 | `p2_unsettled_sell_slice_keeps_its_cost_occupied` |
| #3 | 私有流卖单成交按归属同时生成费用完成与结算完成事实（与查单成交共用 `fill_with_settlement`），不再依赖后续查单 | `p3_stream_sell_fill_is_settled_by_ownership` |
| #4 | 私有流订单与成交按完整订单身份判断归属（账户、交易对、客户端 ID、交易所订单 ID 兼容），不再只按客户端 ID | `p4_stream_events_with_foreign_identity_are_not_merged` |
| #5 | 预算按策略独立：`strategy_budget` 是每个策略各自的上限，占用只统计本策略，不跨策略汇总（用户确认方案 A，2026-12-02） | `p5_budget_is_enforced_per_strategy` |

既有测试同步修改（未删除或放宽断言）：`crash_windows.rs` 的恢复 mock 原先对所有订单返回同一 `buy-920` 订单键，#1 修复后会被判为错配回执；改为按查询顺序返回带真实订单键的撤销回执，三个崩溃窗口场景的断言不变。

未纳入本轮的边界：

- 账户级共享余额协调未实现：运行时的余额查询只检查非空，不参与拦截。方案 A 只区分策略上限，多策略合计仍可能超过账户实际可用余额；需要单独设计（余额快照到资金预占的映射）。
- `persist::unresolved_actions` 的计划动作与回执配对仍按客户端 ID，仅用于恢复报告，不驱动恢复决策。

修复后全套验证重新执行：fmt / **321 项测试** / clippy `-D warnings` / build / MSRV 1.89 / `git diff --check` 全部退出码 0。
