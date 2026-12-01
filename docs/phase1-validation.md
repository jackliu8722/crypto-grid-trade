# 第一阶段验收与实际验证记录

本记录只登记实际执行的命令与直接检查到的源码事实；不把规划中、建议中或示例中的能力写成已实现或已通过。所有「通过」均限定为本地离线/模拟验证，不授予账户、实盘或部署权限。

## 1. 验证环境

| 项 | 实际值 |
| --- | --- |
| 记录日期 | 2026-12-01 |
| 分支 | `feat/phase1-task11-validation` |
| 基线提交 | `19994c6`（`fix/phase1-review-m3`） |
| `main` / `origin/main` | `fafc05e`（PR #4，Task 2） |
| 本次验证对象 | `main..HEAD` 共 14 个提交（Task 3–10 全部实现 + H1/M1/M2/M3 四个 review 修复），全部未合并进 `main` |
| 默认工具链 | `cargo 1.94.1` / `rustc 1.94.1`（`rust-toolchain.toml`：`channel = "stable"`，profile `minimal`，组件 rustfmt/clippy） |
| 最低工具链 | `cargo 1.89.0` / `rustc 1.89.0`（`Cargo.toml`：`rust-version = "1.89"`） |
| workspace | `resolver = "3"`，edition 2024，成员 `crates/grid-core`、`crates/exchange-api` |
| 工作区状态 | 干净，无未跟踪文件（`git status --porcelain` 为空） |

工具链版本为 `cargo --version` / `rustc --version` / `cargo +1.89.0 --version` / `rustc +1.89.0 --version` 的实际输出。实现期间使用了 stable（高于 MSRV），故按计划额外执行最低工具链检查（见第 2 节 #6）。

## 2. 实际命令与结果

按计划 Task 11 指定顺序执行。退出码为紧接命令捕获的实际值，非推测。

| # | 命令 | 退出码 | 实际结果 |
| --- | --- | --- | --- |
| 1 | `cargo test --workspace --locked` | 0 | 120 passed / 0 failed；15 个测试二进制（11 个集成测试文件 + 2 个 lib 单元测试 0 个 + 2 个 doc-test 0 个） |
| 2 | `cargo fmt --all -- --check` | 0 | 无 diff 输出 |
| 3 | `cargo clippy --workspace --all-targets --locked -- -D warnings` | 0 | 无 warning、无 error |
| 4 | `cargo build --workspace --locked` | 0 | `Finished dev profile` |
| 5 | `git diff --check` | 0 | 无输出（0 行） |
| 6 | `cargo +1.89.0 check --workspace --all-targets --locked` | 0 | `Checking grid-core` / `Checking exchange-api`，`Finished dev profile` |
| 7 | `git diff --no-index --check /dev/null docs/phase1-validation.md`（新增未跟踪文件单独检查） | 1* | 输出 0 行，无空白错误；见 2.1 节 |

失败原因栏：本次执行无失败命令，无需修复本阶段原因；未跳过任何必要检查。\* #7 的退出码 1 是 `--no-index` 表示「与 `/dev/null` 存在差异」的正常语义，不是检查失败。

### 2.1 新增未跟踪文件单独检查

`git diff --check` 不覆盖新增未跟踪文件，按 AGENTS.md §5 单独执行：

```bash
git diff --no-index --check /dev/null docs/phase1-validation.md
```

实际结果：输出为空（0 行），无 trailing whitespace / 空白错误。以故意带尾随空格的对照文件验证过同一命令会输出 `trailing whitespace` 且退出码为 3，确认该检查有效；本文件退出码 1 仅表示与 `/dev/null` 有差异。

## 3. 测试清单（120 个，全部通过）

来源：`cargo test --workspace --locked -- --list` 的枚举与实际运行输出。时间、标识与全部事实由测试显式注入；无网络、无 `sleep`、无随机。

| 测试文件 | 数量 | 测试名 |
| --- | --- | --- |
| `crates/grid-core/tests/amounts.rs` | 9 | `decimal_addition_is_exact`、`construction_rules`、`retention_ratio_bounds`、`checked_ops_reject_division_by_zero_and_overflow`、`serde_uses_strings_and_rejects_numeric_tokens`、`all_newtypes_serialize_as_strings`、`price_alignment_uses_step_not_decimal_places`、`quantity_alignment_floors_to_step`、`zero_step_is_rejected` |
| `crates/grid-core/tests/funds.rs` | 10 | `two_strategies_share_the_same_free_balance`、`definite_rejection_releases_the_reservation`、`unknown_result_keeps_the_reservation`、`confirmed_lock_is_not_deducted_twice`、`reservation_to_cost_keeps_total_occupancy`、`partial_settlement_releases_only_consumed_cost`、`balance_observation_requires_proof`、`partial_confirmation_only_removes_proven_reservations`、`profit_source_and_third_fee_reserves_are_separate`、`concurrent_external_debit_never_makes_available_negative` |
| `crates/grid-core/tests/grid.rs` | 4 | `arithmetic_grid_and_initial_buy_selection`、`geometric_grid_and_rejections`、`startup_static_profit_check`、`static_rules_reject_configuration_not_runtime_limits` |
| `crates/grid-core/tests/lifecycle.rs` | 11 | `stop_sets_barrier_invalidates_intents_and_cancels_only_owned_orders`、`stop_progress_only_enters_stopped_when_all_orders_settled`、`stopping_records_fills_without_new_orders_and_other_strategy_continues`、`manual_recover_preserves_sell_orders_and_completes_recovery`、`stopped_strategy_does_not_auto_recover`、`lifecycle_barriers_are_not_bypassed_by_reconnect_or_normal_start`、`ended_strategy_never_replays_old_intents`、`end_and_rebuild_requires_settled_orders_then_archives_old_run`、`fully_sold_round_is_not_counted_as_exited_holdings`、`rejected_retry_restores_placeholder_and_tracks_confirmed_order`、`core_state_round_trip_preserves_barriers_intents_and_batches` |
| `crates/grid-core/tests/orders.rs` | 7 | `fill_keys_are_scoped_by_instrument`、`duplicate_fill_is_counted_once`、`repeated_terminal_event_emits_no_new_action`、`late_open_does_not_revive_terminal_order_but_missing_fill_can_be_recorded`、`unknown_and_similar_prefix_orders_are_not_claimed`、`regressing_cumulative_value_does_not_override_confirmed`、`fill_beyond_planned_quantity_is_asset_anomaly` |
| `crates/grid-core/tests/repricing.rs` | 20 | `initial_sell_price_is_max_of_target_and_fresh_ask`、`buy_orders_always_use_grid_price_and_are_maker_only`、`no_reprice_before_wait_elapsed`、`replacement_is_blocked_when_not_running`、`retry_rejected_is_blocked_when_not_running`、`timer_does_not_reprice_when_not_running`、`timeout_with_lower_ask_requests_cancel_then_replaces`、`candidate_never_below_target_price`、`ask_equal_or_higher_than_listed_keeps_order`、`partial_fill_does_not_reset_timer`、`replacement_listing_resets_timer`、`unknown_cancel_blocks_replacement_and_only_queries`、`missing_fees_block_replacement_until_completed`、`full_fill_closes_round_without_replacement`、`maker_rejection_waits_fresh_book_then_retries_original_price`、`unknown_submission_keeps_old_attempt_and_isolates_not_found`、`cancel_race_uses_only_verified_remaining_quantity`、`late_fill_after_cancel_is_recorded_once_without_recomputing`、`dynamic_rules_block_reprice_without_changing_price`、`every_external_order_is_maker_only` |
| `crates/grid-core/tests/risk.rs` | 7 | `buy_only_restriction_still_allows_source_sell`、`stale_data_blocks_new_orders_but_not_query_or_cancel`、`stopping_blocks_all_new_trading`、`journal_failure_is_an_account_level_barrier`、`non_running_lifecycle_waits_with_a_stable_reason`、`missing_state_is_rejected_not_assumed_allowed`、`funds_shortage_only_blocks_that_task` |
| `crates/grid-core/tests/settlement.rs` | 9 | `no_fee_precise_samples`、`user_1010_sample_exposes_quantization_bias`、`quote_fee_sample_quantizes_without_exact_recovery_claim`、`legal_step_selection_is_nearest_and_never_oversells`、`complete_fee_table_conserves_assets`、`partial_fill_then_reprice_only_recomputes_remaining`、`boundary_cases`、`third_asset_valuation_prefers_direct_path_and_rejects_cycles`、`fee_readiness_returns_stable_wait_reasons` |
| `crates/grid-core/tests/strategy.rs` | 23 | `start_creates_three_buys_and_no_sell`、`filled_observation_rejects_cumulative_beyond_planned_quantity`、`late_filled_observation_never_reduces_confirmed_quantity`、`buy_filled_creates_sell_and_one_bottom_buy`、`partial_fill_records_without_sell_or_replenishment`、`duplicate_fill_event_is_idempotent`、`duplicate_terminal_observation_does_not_replay_round`、`sell_terminal_without_fee_does_not_rebuy`、`full_settlement_closes_round_with_unique_rebuy`、`repeated_settlement_and_fee_events_do_not_open_second_round`、`maintenance_cancel_at_or_above_minimum_adds_nothing`、`maintenance_cancel_below_minimum_buys_bottom`、`maintenance_full_buy_uses_one_shared_candidate`、`maintenance_full_buy_above_minimum_still_adds_bottom`、`maintenance_existing_placeholder_not_duplicated`、`maintenance_all_canceled_uses_saved_bottom_reference`、`maintenance_at_lowest_grid_keeps_gap_without_wraparound`、`unknown_manual_order_triggers_no_strategy_action`、`invalidated_intent_not_revived_by_balance_or_timer`、`partial_cancel_with_asset_creates_residual_sell_without_extra_bottom_buy`、`failed_transition_does_not_mutate_input_state`、`external_action_kinds_are_distinguished`、`environment_inputs_cover_book_health_and_now` |
| `crates/exchange-api/tests/adapter_contract.rs` | 12 | `object_safety_send_sync_and_arc_dispatch`、`capabilities_are_explicit_and_missing_maker_is_detectable`、`missing_maker_capability_is_rejected_not_faked`、`place_maker_keeps_original_price_qty_and_identifiers`、`incomplete_fill_page_and_missing_fee_are_reported`、`private_stream_disconnect_health_event_is_delivered`、`single_not_found_is_not_a_submit_failure`、`adapter_error_variants_are_distinct`、`exhausted_queue_returns_explicit_test_error_not_fake_success`、`calls_capture_request_shape_and_query_or_cancel_targets`、`native_symbol_mapping_does_not_change_standard_request`、`every_interface_method_returns_standard_contract_types` |
| `crates/exchange-api/tests/closed_loop.rs` | 8 | `driver_gates_candidate_until_commit`、`commit_failure_keeps_committed_state_blocks_sends_and_sets_journal_barrier`、`full_closed_loop_path`、`two_instruments_shared_funds_path`、`pre_send_permission_races_recheck_current_state`、`not_sent_then_unknown_retained_not_cleared_by_health`、`duplicate_and_out_of_order_paths_do_not_oversell_or_duplicate`、`invariants_hold_across_mixed_inputs` |
| **合计** | **120** | 11 个集成测试文件；2 个 lib 单元测试二进制与 2 个 doc-test 二进制各 0 个测试 |

## 4. 验收追踪（对照计划 §5 / 需求 §11 的 A01–A79）

状态定义：

- `核心已覆盖（本地）`：本阶段对应的核心语义有本地行为测试且通过；**不等于**该需求场景端到端完成，真实交易所、持久化、运行入口部分见第 7 节。
- `部分`：只验证领域转换或模拟边界，整个需求场景未完成。
- `未实施`：属于后续阶段，本阶段无实现、无测试。

| 需求编号 | 本阶段任务 | 覆盖边界（计划 §5） | 主要测试 | 登记状态 |
| --- | --- | --- | --- | --- |
| A01–A03、A66、A68 | 4、6 | 核心：价格表、只持 U、严格低买一选格、候选不足 | `grid.rs`、`strategy.rs::start_creates_three_buys_and_no_sell`、`maintenance_at_lowest_grid_keeps_gap_without_wraparound` | 核心已覆盖（本地） |
| A04–A06、A12、A23、A25–A29、A78 | 2、6、10 | 核心：轮次、去重、底补和数量维护 | `strategy.rs`（`buy_filled_creates_sell_and_one_bottom_buy`、`maintenance_*`、`full_settlement_closes_round_with_unique_rebuy`）、`orders.rs::duplicate_fill_is_counted_once` | 核心已覆盖（本地） |
| A07–A09、A17、A40、A47–A49、A73–A76 | 3、7、10 | 核心：逐笔来源/费用、独立留币及舍入 | `settlement.rs`（`complete_fee_table_conserves_assets`、`legal_step_selection_is_nearest_and_never_oversells`、`user_1010_sample_exposes_quantization_bias`）、`repricing.rs::cancel_race_uses_only_verified_remaining_quantity` | 核心已覆盖（本地）；运行时真实费用变化致净盈余不正的暂停格逻辑仅静态检查覆盖，标部分 |
| A10–A11、A24、A34、A79 | 5、10 | 核心：共享预占和已显式输入的风险参数；配置默认填充后续 | `funds.rs`、`risk.rs::funds_shortage_only_blocks_that_task`、`closed_loop.rs::two_instruments_shared_funds_path` | 核心已覆盖（本地）；完整配置拒绝与默认值填充未实施 |
| A18、A69 | 4、5、6、7 | 核心：固定区间、保留旧单、区间外合法卖出 | `grid.rs::static_rules_reject_configuration_not_runtime_limits`、`strategy.rs`、`risk.rs::stale_data_blocks_new_orders_but_not_query_or_cancel` | 核心已覆盖（本地） |
| A35–A39、A42、A67、A70 | 7、9、10 | 核心及模拟契约：maker、计时和撤改；真实退避调度后续 | `repricing.rs`（`timeout_with_lower_ask_requests_cancel_then_replaces`、`maker_rejection_waits_fresh_book_then_retries_original_price`、`every_external_order_is_maker_only`）、`adapter_contract.rs::missing_maker_capability_is_rejected_not_faked` | 核心已覆盖（本地）；真实退避调度未实施 |
| A13–A16、A22、A30–A32、A41、A43–A46、A57 | 2、6–10 | 跨层部分：归属、已知订单观察合并及待处理动作；磁盘恢复后续 | `orders.rs::unknown_and_similar_prefix_orders_are_not_claimed`、`lifecycle.rs::manual_recover_preserves_sell_orders_and_completes_recovery`、`strategy.rs::unknown_manual_order_triggers_no_strategy_action` | 部分 |
| A21 | 9、10 | 跨层部分：核心只依赖标准契约；真实新增 Adapter 后验证整体接入 | `adapter_contract.rs::every_interface_method_returns_standard_contract_types`、依赖方向检查（第 5 节） | 部分 |
| A33、A71–A72 | 5、8、10 | 跨层部分：健康和人工恢复屏障；生产心跳、重连及跨进程持久化后续 | `risk.rs::journal_failure_is_an_account_level_barrier`、`lifecycle.rs::lifecycle_barriers_are_not_bypassed_by_reconnect_or_normal_start`、`closed_loop.rs::commit_failure_keeps_committed_state_blocks_sends_and_sets_journal_barrier` | 部分 |
| A54、A56 | 2、8、10 | 核心：手工订单隔离、旧持币退出管理；运行入口后续 | `strategy.rs::unknown_manual_order_triggers_no_strategy_action`、`lifecycle.rs::end_and_rebuild_requires_settled_orders_then_archives_old_run`、`fully_sold_round_is_not_counted_as_exited_holdings` | 核心已覆盖（本地）；运行入口未实施 |
| A19–A20 | 后续第二阶段 | 真实文件半写、快照、锁和进程重启 | 无 | 未实施 |
| A50–A53、A55、A58–A60 | 后续运行入口阶段 | 视图、配置读取、日志及其故障输出 | 无 | 未实施 |
| A61–A65、A77 | 8、10；后续运行入口阶段 | 跨层部分：停止屏障与在途语义；退出模式、信号和等待上限后续 | `lifecycle.rs::stop_*`、`closed_loop.rs::pre_send_permission_races_recheck_current_state` | 部分 |

明确：**未将 A01–A79 全部标为完成**。上表 13 行中，标 `未实施` 的 2 行、标 `部分` 的 4 行，以及 `核心已覆盖（本地）` 行内注明的后续部分，均不在本阶段完成范围。A79 的无隐式预算规则在核心构造时要求调用方显式提供预算（`AccountFunds::reserve` 需显式 `amount`，不以账户余额代填）；完整配置拒绝与默认值填充属后续配置阶段，未实施。

核心测试使用显式输入参数，未把测试中的资金、费率、价格和交易对作为生产默认值。

## 5. 生产路径与依赖方向检查

| 检查项 | 方法 | 实际结果 |
| --- | --- | --- |
| 核心无网络/异步/HTTP/WS | `grep -rnE 'std::net\|tokio\|reqwest\|hyper\|TcpStream\|WebSocket\|async fn\|\.await\|spawn'` 于两个 `src/` | 无命中 |
| 核心无文件 IO / 墙上时钟 | `grep -rnE 'std::fs\|std::io\|File::\|read_to_string\|println!\|SystemTime\|Instant::now\|chrono\|env::var'` 于两个 `src/` | 无命中 |
| 无浮点 | `grep -rnE '\bf32\b\|\bf64\b'` 于两个 `src/` | 无命中 |
| 生产路径无 `unwrap`/`expect`/`panic!` | `grep -rnE '\.unwrap\(\|\.expect\(\|panic!\|unreachable!\|todo!'` 于两个 `src/` | 无命中（`funds.rs::available` 的 `unwrap_or(Decimal::ZERO)` 为 `Option` 兜底，非可恢复错误处理） |
| 无 lint 抑制掩盖缺陷 | `grep -rn '#\[allow'` 于两个 `src/` | 无命中 |
| 无 Binance 原始字段/错误码/交易对格式分支 | `grep -rniE 'binance\|BTCUSDT\|clientOrderId\|orderId\|origQty\|symbol'` 于两个 `src/` | 仅 `exchange-api/src/lib.rs:3` 文档注释「不依赖 … Binance SDK」，非字段分支 |
| 无真实凭证 / 环境变量读取 | `grep -rniE 'api[_-]?key\|secret\|password\|credential\|std::env'` 于两个 `src/` | 无命中 |
| 无默认生产连接 | 同上 + `Cargo.lock` 包清单 | 依赖仅 `rust_decimal`、`serde`/`serde_derive`、`serde_json` 及其宏/数值传递依赖；无网络/异步运行时依赖 |
| 依赖方向正确 | 两个 `Cargo.toml` + `grep -rn 'exchange_api\|exchange-api' crates/grid-core/` | `grid-core` 不引用 `exchange-api`；`exchange-api` 单向依赖 `grid-core` |
| 无空后续 crate | `test -s crates/*/src/lib.rs` + 测试文件计数 | 两个 crate 均有非空 `src/lib.rs` 与集成测试（9 / 2 个文件） |
| 无生成目录入库 | `git ls-files \| grep -E '(^\|/)(target\|node_modules\|\.venv)/\|\.log$'`；`.gitignore` | 无命中；`.gitignore` 含 `/target` |
| 新增未跟踪文件单独检查 | `git diff --no-index --check /dev/null <新文件>` | 见第 2.1 节 / 第 9 节 |

## 6. 独立审阅记录

- **既有证据**：前次对 `main..HEAD` 的整体只读 review 产出 H1（累计成交量超计划/倒退）、M1（可用额为负）、M2（归档高估旧持币）、M3（拒单重试占位未重建）；均已修复并有回归测试，提交 `feb1e01`、`7630e3f`、`edf5b57`、`19994c6`。
- **本轮复核**：按 AGENTS.md §6 重新读取当前源码执行（非复述前次结论），范围为资金、订单、费用及状态机相关改动：
  - `funds.rs` 全文（`available`、`reserve`、`release_cost`、`observe_balance`）
  - `model/order.rs::apply_fill` / `apply_status`（FillKey 去重、累计只增、超计划拒、终结不复活、terminal_actions 去重）
  - `settlement.rs::settle_slice` / `estimate_sell`、`fees.rs`（正性校验、`h` 上界、分母正性、留币 clamp 到剩余余量、全程 `checked_*`）
  - `strategy.rs` 四处修复的当前源码：`strategy.rs:291`（H1）、`funds.rs:83`（M1）、`strategy.rs:328/520/934/1169/1732`（M2 的 `remaining_qty` 链路）、`strategy.rs:1644`（M3 占位恢复）
- **方法**：只读复核 + 第 2 节实际测试；不把口头结论代替实际测试。
- **事实标签**：上述均为 `Confirmed`（直接执行或读取）。
- **结论**：`No issues found in the inspected scope.` 四处修复当前源码与意图一致，未发现新的高/中严重度缺陷。
- **边界说明**：本轮复核由当前会话以只读方式执行，非第三方人工审阅；未重新全量审查 `main..HEAD` 的 14 个提交，前次整体 review 的结论与修复记录作为既有证据保留。

## 7. 未实现与边界

明确未实现（本阶段不验收、不声称通过）：

- 文件恢复、日志半写、快照、锁与进程重启（A19–A20，第二阶段）
- 真实生产 Adapter / Binance SDK 映射、真实退避调度与真实交易所接入
- CLI、运行入口、网格视图、配置读取与默认值填充、日志及故障输出（A50–A53、A55、A58–A60）
- 退出模式、信号、等待上限、Ctrl+C / SIGTERM（A61–A65、A77）
- 实盘交易、部署、生产凭证、真实账户或私有数据访问
- `exchange-api` 当前仅为标准契约与测试内确定性模拟实现；`TestDriver` 不作为生产运行时交付

本阶段提交仅包含文档与契约索引，不包含推送、PR 合并或部署。

## 8. 完成判据对照（计划 §6）

| 判据 | 证据 | 结论 |
| --- | --- | --- |
| 两个实际 crate 可编译，通过适用的测试、格式、lint 和构建检查；最低工具链有验证证据 | 第 2 节 #1–#4 退出码 0；#6 `cargo +1.89.0 check` 退出码 0 | 满足 |
| 表中全部「核心」测试完成，跨层部分和后续项明确登记 | 第 3 节 120 个测试清单；第 4 节按需求编号逐行登记 | 满足（登记口径见第 4 节状态定义） |
| 数量、成本、费用及预算守恒断言覆盖正常路径和失败路径 | `settlement.rs::complete_fee_table_conserves_assets` / `boundary_cases` / `legal_step_selection_is_nearest_and_never_oversells`；`funds.rs::reserve` 不足拒绝、`release_cost` 超额拒绝；`strategy.rs::filled_observation_rejects_cumulative_beyond_planned_quantity`；`orders.rs::fill_beyond_planned_quantity_is_asset_anomaly` | 满足 |
| 已排队动作遇到停止、过期行情或私有流异常的发送前竞态有测试 | `closed_loop.rs::pre_send_permission_races_recheck_current_state` / `commit_failure_keeps_committed_state_blocks_sends_and_sets_journal_barrier` / `not_sent_then_unknown_retained_not_cleared_by_health`；`risk.rs::stale_data_blocks_new_orders_but_not_query_or_cancel` / `stopping_blocks_all_new_trading` | 满足 |
| 最终差异经过审阅，未保留已确认的高/中严重度缺陷；实际验证记录与代码一致 | 第 6 节（前次 H1/M1/M2/M3 全部修复 + 本轮重新读取复核）；第 2 节实际执行结果 | 满足（审阅边界见第 6 节） |
| 不包含真实交易、生产凭证、部署或未授权账户操作 | 第 5 节凭证/网络/IO 检查；本阶段仅本地离线验证 | 满足 |

## 9. 复现方法

```bash
git checkout feat/phase1-task11-validation
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
git diff --check
cargo +1.89.0 check --workspace --all-targets --locked
git diff --no-index --check /dev/null docs/phase1-validation.md
```

不需要 Binance Testnet；本地验证不授予账户或实盘权限，也不能替代仓库实际要求的远端检查。

### 提交前补记

第 2.1 节新增文件空白检查已于提交前执行，结果见该节；`git diff --check`（已跟踪文件）退出码 0。`docs/phase1-validation.md` 为本次唯一新增未跟踪文件，已单独检查。
