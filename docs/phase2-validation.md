# 阶段 2 数据目录初始化收敛验证（2026-12-03）

> **版本分界**：本文件上半部分为需求 1.0 单状态文件与 REST 轮询方案的阶段 2 验证记录；文末旧事件账本/快照/协调器记录仅保留历史事实（旧路径已于阶段 3 Task 6 退役）。全部 A01–A23 整体验收见[阶段 3 验证记录](phase3-validation.md)。

基线 `beee016`，分支 `feat/phase1-simplified`，开始时工作区干净。用户明确数据目录启动时提供，可为进程当前目录，无权限直接报错；取消待确认的额外边界参数方案。本记录补齐二次复核剩余的外层目录权限兼容问题，下方原“待确认”记录保留为历史事实。

## 实现与回归

- `create_state_root` 简化为创建传入数据目录并同步该目录，不再枚举和同步外部祖先；现有初始化参数、相对路径和缺失多级目录创建行为保持。
- 以数据目录为范围，创建、读写、同步失败仍直接返回；内部交易所、账户目录同步、失败重试、独占锁、私有文件权限及原子保存保持。外层路径及数据目录在其父目录中的目录项不在本程序的断电持久性保证内，见技术设计 §10、计划 §7。
- 原四项祖先同步单元测试依据新确认的行为调整为：只同步传入目录、同步失败返回、失败后重试确认、既有目录不额外同步外层路径。修改后先执行旧生产代码，观察四项预期失败，再简化实现并通过；没有删除账户目录自身/父目录同步失败后的重试断言。
- 新增真实权限测试 `initialization_accepts_a_search_only_external_parent`：外层目录 `0111`、数据目录可读写，旧实现先因 `Permission denied` 失败，修复后初始化、加载及重开成功。另覆盖数据目录不可写时直接返回 IO 错误；特权测试用户可能绕过 Unix mode bits，测试按实际写入能力判断。
- 新增子进程测试 `initialization_uses_the_child_process_working_directory_for_relative_paths`，分别使用 `.` 和 `relative/data` 初始化、加载、重开，并检查正式状态文件位置；不修改并行测试进程的当前目录。

## 实际验证

最终代码修改后执行以下命令，全部退出 0：

| 命令 | 观察结果 |
| --- | --- |
| `cargo test -p grid-store --locked --offline` | **67 passed / 0 failed**，含状态文件 19 项、目录等单元 7 项、原子保存 3 项及旧存储测试 |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo test --workspace --locked --offline` | **490 passed / 0 failed / 0 ignored / 0 filtered**，含全部测试目标和 doc-tests |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | MSRV 全目标检查完成 |
| `git diff --check`、本次文档相对链接核查 | 无空白诊断，链接目标存在 |

独立只读审查重新读取差异、存储调用方、初始化/打开/保存及目录辅助函数，独立运行 `cargo test -p grid-store --locked`，67 项通过，结论为 `No issues found in the inspected scope.` 主代理另审查最终差异；未新增公共接口、配置、依赖或存储格式，`AGENTS.md` 未修改。无真实断电、跨平台文件系统或远端 CI 结论，无真实账户、Testnet、推送、PR、合并和部署。

---

# 阶段 2 二次复核修复验证（2026-12-03）

基线 `2564d87`，分支 `feat/phase1-simplified`，开始时工作区干净。用户要求修复二次复核发现的五项问题；本轮完成其中四项，祖先目录权限兼容涉及持久化边界契约，已提出选择、尚未收到答复。不得把下方历史审查结论当作当前五项全部完成。

## 本轮修复与回归

| 问题 | 实现与实际证据 |
| --- | --- |
| 持久化成交来源绕过入站验证 | 核心在状态关系检查前复验每笔订单：原委托量、最终累计上界、Filled 数量一致性，以及复用 `merge_fill` 检查身份、费用、成交数量并拒绝持久化重复成交。`persisted_order_facts_must_be_valid_before_they_can_fund_new_actions` 覆盖正常待卖状态单字段损坏、外来成交、重复成交及最终数量越界；`restart_rejects_buy_fills_exceeding_original_order_before_trading` 覆盖保存、重开拒绝和锁释放。两项先失败后通过 |
| 后排序策略基础配置未被账户预检阻断 | 核心导出已有 `validate_polling_config`，运行时在任何请求前复用。`account_preflight_rejects_each_invalid_static_config_before_any_request` 对零初始买单数、零单格金额、零预算逐一验证 `InvalidState`、零 Adapter 调用及重开屏障；先失败后通过 |
| 固定目标不合法误挡实际卖价合法的返买 | `try_buy` 使用与实际卖单一致的 `ceil(max(target, best_ask))`。`changed_tick_rebuy_checks_the_aligned_actual_sell_price` 验证 930 返买、940.02 卖价、940 固定目标和网格不变；`rebuy_sell_notional_uses_the_current_ask_instead_of_raw_target` 覆盖卖一抬高使名义金额合法。两项先失败后通过 |
| 账户目录失败残留重试漏刷父目录 | 初始化落盘标记后同时确认账户、交易所与根目录；私有同步回调贯通目录创建，生产调用仍为真实 `sync_dir`。既有空账户目录测试先因未确认交易所目录失败，修复后通过；另对创建账户目录时同步自身和父目录失败逐一注入，确认残留为空、重试成功且全部必要目录已同步 |

## 实际验证

最终代码修改后执行以下命令，全部退出 0：

| 命令 | 观察结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo test --workspace --locked --offline` | **487 passed / 0 failed / 0 ignored / 0 filtered**，含全部测试目标和 doc-tests |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | MSRV 全目标检查完成 |
| `git diff --check` | 无空白诊断 |

新增七项测试（核心三项、执行/重启两项、目录单元两项）。核心和运行时 54 项聚焦测试通过，相关修复获独立只读审查；目录重试修复已由主代理检查差异和故障回归，独立存储审查任务因工具后端错误未执行，不能称其已独立复核。

## 未完成项与边界

祖先权限回归仍存在。当前 `initialize(root, …)` 不携带“哪些祖先由部署持久化”的信息；遇到仅可遍历祖先就停止同步，会漏掉上次失败留下的目录，不能以此修复。待用户确认引入明确持久化边界的初始化接口，或保留严格同步并明确权限约束；未增加该接口、未改目录权限、未忽略任何同步错误。

JSON、schema、依赖及锁文件未改；仅增加纯配置校验导出和私有同步回调，旧目录创建工具的生产行为不变。无真实断电、跨平台文件系统验证，无真实账户、Testnet、推送、PR、合并、部署或远端 CI 结论。进度仅在开发规划维护，`AGENTS.md` 未修改。

---

# 阶段 2 整体审查修复验证（2026-12-03）

基线 `6a55247`，分支 `feat/phase1-simplified`，开始时工作区干净。用户在整体只读审查后要求修复五项问题；本记录只描述本轮实际观察，下面原验收及旧版记录保留历史事实。实施依据为阶段 2 计划 §5，开发进度只维护在开发规划，未修改 `AGENTS.md`。

## 修复与回归证据

| 问题 | 修复与可复现证据 |
| --- | --- |
| 状态语义损坏造成同格重复买入 | `validate_polling_state` 在恢复前核对固定网格、阶段、方向、目标格、唯一占用、批次原始买入与历史卖出事实；禁止待卖阶段隐藏活动卖单、伪造批次完成及降低累计已卖缓存。`polling_plan` 中 `inconsistent_persisted_cell_ownership_is_rejected_before_new_orders`、`awaiting_sell_cannot_hide_an_active_sell_or_a_false_completed_batch`、`persisted_sold_quantity_must_cover_terminal_sell_facts_before_replacement` 均先见预期断言失败，修复后通过 |
| 内部归属损坏未阻断账户 | `PollingRuntime::open/from_store` 先校验整个账户，`run_once` 在首个请求前检查全部策略配置和来源，失败返回结构化 `ExecutionError::InvalidState` 并保留屏障。`restart_rejects_semantically_corrupt_state_and_releases_its_locks`、`account_preflight_checks_later_strategy_before_any_earlier_pair_request` 先失败后通过；分别验证坏状态拒绝、锁释放和零请求。原来源损坏测试改为断言更早拒绝，未放宽资产断言 |
| 规则收紧阻断停止 | 仅首次无订单启动做全网格静态校验；运行期当前规则检查对应新动作，不阻断旧订单事实与停止撤单。`changed_rules_keep_known_facts_and_wait_for_legal_new_actions`、`changed_exchange_rules_do_not_block_stop_cancels_or_terminal_fact_saves` 先因 RuleViolation 失败后通过，覆盖最小数量、最小名义金额及价格步长变化，确认有 DELETE、成交落盘、重开仍 Stopped、新单零提交 |
| 多级数据根目录刷盘遗漏 | `create_state_root` 逐级创建并同步目录与父目录；既有祖先也同步，补齐失败或中断留下的路径。状态根单元回归先失败后通过，覆盖逐级顺序、每个同步点失败立即返回、失败后重试和完整既有路径；集成验证多级初始化/重开及已有内容权限保留 |
| 卖单追价提前计时 | 接受回执保存确认时间；Prepared/Unknown 首次查到活动订单时保守计时，后续不重置。`polling_listing_time` 两项先失败后通过，验证规划到确认延迟 4 秒、实际挂单 56 秒不撤/满 60 秒才撤、落盘重开及原 ID/价格/数量不变 |

## 本轮实际执行结果

新增回归分别观察到预期失败后再实现修复。最终全量命令在所有代码修复后重新执行，全部退出 0：

| 命令 | 观察结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo test --workspace --locked --offline` | **480 passed / 0 failed / 0 ignored / 0 filtered**，含所有测试目标及 doc-tests |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | MSRV 检查完成 |
| `git diff --check`、新增测试文件独立空白检查 | 无空白错误 |

最终新增 15 项回归；核心规划 24 项，新版运行时 54 项（查询 15、计时 2、执行/重启 25、停止 12），新版存储状态/原子保存 19 项及根目录单元测试 4 项。全量 480 项同时包含兼容保留的旧路径，不把全部测试称为新版运行时测试。

独立规格与代码质量审查重新核对当前差异，确认正常拒单历史、终态待费用、卖单替换、原格返买、停止、普通重启和请求失败隔离回归兼容；复核发现的累计已卖缓存、目录同步失败后重试缺口均加入失败回归并修复。最终审查范围内未发现剩余高置信高/中问题。

JSON 字段、schema 版本、已有订单 ID/参数、固定网格和未知请求保守保留语义未变。公共 Rust API 新增 `validate_polling_state` 和 `ExecutionError::InvalidState`；仓库内调用方已检查并通过全目标编译。配置/持久化语义不一致现在阻断账户；普通 Adapter 请求错误仍按交易对隔离。

目录同步为本机真实文件 IO 配合确定性故障注入，未做真实断电、跨平台文件系统实验。未接入真实账户、Testnet、生产 CLI 或部署；无推送、PR、合并和远端 CI 结论。阶段 3 仍待实施。

---

# 新版阶段 2 整体验收（Task 6）

日期：2026-12-03。依据[新版阶段 2 计划](superpowers/plans/2026-12-01-phase2-reliable-runtime.md) Task 6 及完成判据。代码基线 `487ce7d`（已包含 Task 1–5），分支 `feat/phase1-simplified`，沿用指定 worktree；开始时工作区干净。本轮只更新本记录、计划和 AGENTS 索引，无生产代码、测试、依赖或存储格式变更；验证与差异审查完成后按用户要求创建本地提交。

**Confirmed：新版阶段 2 Task 1–6 本地验收完成。** 验收对象是账户单 JSON、REST 事实收集、先持久化再执行、未知订单保留及同一轮询入口的运行/重启/停止。下方 Task 1–5 分项和旧事件账本记录保留为各自历史证据；旧账本测试通过不作为新版 JSON 已验证的依据。

## 完成判据与可复现证据

以下路径均为当前仓库实际测试，全部在本轮 workspace 命令中执行。新版运行时聚焦 **49 项**（15 查询 + 23 执行/重启 + 11 停止），新版 JSON 存储 **17 项**（14 状态文件 + 3 原子保存）。它们属于全 workspace 465 项的一部分，不能把全部 465 项都称为新版运行时测试。

| 完成判据 / 范围 | 当前证据与结果 |
| --- | --- |
| 正常循环，先保存再请求 | `crates/grid-runtime/tests/polling_restart.rs::saves_all_intents_before_first_post_and_each_receipt_before_next_post` 在真实 JSON 上检查首笔 POST 前全部意图及第二笔 POST 前第一笔回执；`intent_save_failure_sends_no_post_or_delete_and_blocks_reuse`、`cancellation_intent_save_failure_sends_no_delete` 验证保存失败零交易请求 |
| 唯一盘口与统一缺口 A22/A23 | 同文件 `multiple_terminal_buys_submit_only_one_total_deficit_after_all_queries` 验证全部查询先于提交、多买终结只算一次缺口、卖单先于买单且仅一次盘口；`polling_cycle.rs::collects_before_planning_uses_one_book_and_never_submits_or_installs_intents` 验证查询段只读 |
| 同一入口正常重启 A14 | `polling_restart.rs::ordinary_restart_retains_valid_old_buys_sells_batches_and_fixed_grid`、`downtime_terminal_orders_prepare_only_missing_successors_once_across_restarts` 验证固定网格、旧单和批次保留，停机成交只补缺失动作，再次重启不重复；保存、发送及回执窗口由同文件相应用例覆盖 |
| 停止与重启 A15 | `polling_stop.rs::stop_is_durable_before_cancel_and_only_verified_terminal_facts_complete_it`、`restart_immediately_after_stop_marker_continues_cancelling_original_orders`、`cancelled_stop_cycle_has_durable_marker_and_cancel_intents_before_first_delete` 验证停止先落盘、重启续停和取消屏障；`buy_fill_during_stop_is_saved_without_sell_or_replenishment`、`sell_cancel_race_saves_final_fill_without_replacement_or_rebuy` 验证成交记账且不新增订单 |
| 未知身份 A13 的安全部分 | `polling_restart.rs::repeated_not_found_keeps_original_unknown_until_a_later_found_fact` 验证两轮 NotFound 后第三轮 Found + 完整成交认领，期间无重发；`polling_stop.rs::unknown_submit_not_found_keeps_stop_pending_until_claimed_and_cancelled` 验证停止仍保留身份、查到活动单继续撤。自动同 ID 重试保持关闭，完整协议边界沿用 Task 4 |
| 多交易对失败隔离 A16 | `polling_cycle.rs::timeout_isolated_and_not_due_pair_does_not_sleep_before_other_pair` 验证 A 超时/未到期不阻塞 B；`polling_stop.rs::query_error_keeps_stopping_and_other_pair_still_places_orders` 验证另一对实际执行。持久化错误按账户屏障停止后续交易，不与单对查询失败混同 |
| 预算与净来源 A17 | `polling_restart.rs::budget_exhaustion_still_executes_sell_from_actual_batch_and_only_one_reserved_buy`、`corrupted_batch_source_is_not_allowed_to_fund_a_sell` 验证预算不足不阻断来源合法卖单、未知占用只计一次、来源损坏拒绝；`crates/grid-core/tests/polling_grid.rs::budget_counts_full_order_or_whole_batch_once_and_never_net_cost` 和 `sell_ratio_and_exact_retained_dust_split` 验证整批成本与卖量/留币/尾差守恒；缺费用、乱序/重复成交和卖单替换余量由现有 polling 测试覆盖 |
| 文件完整性与原子保存 | `crates/grid-store/tests/atomic_save.rs::every_interruption_keeps_one_complete_state_and_blocks_further_saves_until_reopen` 逐一注入临时写、刷盘、rename 前后和目录同步失败，重开只得完整旧/新状态；其余用例验证连续替换与真实临时写失败。`state_file.rs` 验证身份/版本/字段/损坏/缺失、锁、权限和临时文件不提升 |
| 新旧存储隔离 | `state_file.rs::legacy_nonempty_account_directory_and_unconfirmed_tmp_are_not_initialized` 验证旧 snapshot 和 `spot/journal` 保留并拒绝初始化；`rejected_legacy_initialization_preserves_existing_directory_permissions` 验证拒绝前不改旧目录权限；代码核查 `StateFile::open` 的目录检查先于加载，不调用旧账本读取/迁移 |
| 本地验证与授权边界 | 下表全部命令退出 0；无真实凭证、账户数据、Testnet、生产访问、推送、PR、合并或部署。当前仓库未发现 `.github/workflows`，没有远端 CI 结果 |

## 新运行路径核查与阶段 3 清理清单

**Confirmed：** 重新读取 `grid-runtime::{executor,poller}`、`grid-core::polling::{model,plan,sizing}`、`exchange-api::polling`、`grid-store::state_file` 及其导出和调用方。调用链为 `PollingRuntime::run_once` → `Poller::poll_pair` → 完整 REST 查询 / `plan_cycle` → `StateFile::save` → 顺序撤单/卖单/买单 → 逐笔保存；普通重启只重新打开 `StateFile` 后调用同一入口，停止先 `request_stop` 保存意图再继续 `run_once`。

新运行时实际调用 Adapter 的 `open_orders`、`query_order`、`order_fills`、`instrument_rules`、`best_book`、`capabilities`、`place_maker`、`cancel_order`；没有调用 `subscribe`、`estimate_fees`、旧动态 `validate_order`、`Coordinator`、`TaskRunner` 或 `recover_known_orders`。没有事件回放或恢复线程参与。结论来自调用链和导出核查，非仅依据全仓术语搜索。

`state_file` 仍复用 `layout` 的锁/权限工具，以及 `snapshot::sync_dir` 的目录刷盘函数；该函数只执行目录 `File::open(...).sync_all()`，并未读取/写入旧快照或回放事件。阶段 3 删除旧文件时需保留或迁移这些有效工具，不能直接整文件删除造成悬空调用。

以下旧实现目前仍编译、导出并受旧测试覆盖，**尚未删除**；清理属于[阶段 3 Task 6](superpowers/plans/2026-12-02-phase3-binance-adapter.md)，本次不提前实施：

| 旧入口 / 模块 | 切换后的处理边界 |
| --- | --- |
| `grid-runtime/src/{coordinator,tasks,recovery,persist}.rs` 及 `lib.rs` 中 `Coordinator` / `TaskRunner` / `recover_known_orders` / 事件持久化导出 | 切换全部调用方后删除旧协调、事件和独立恢复；保留有效安全断言并迁入新版测试 |
| `grid-store/src/{journal,record,segments,checksum,ledger,snapshot}.rs` 及旧导出 | 删除旧日志/快照实现前迁移 `sync_dir`、锁与权限等仍被新状态文件依赖的工具；不删除用户磁盘数据，不隐式迁移 |
| `adapter-binance/src/streams.rs`、流测试与 `exchange-api` 中订阅/共享事件流/估费接口 | 接通新版 REST 并切换消费者后清理；当前 trait 和测试 Mock 仍包含旧方法不等同于新版运行时调用它们 |
| `grid-core` 的旧事件策略、资金/风险/费用/结算路径及相关导出/测试 | 检查实际调用方，保留新版使用的金额、规则及原始费用转换所需类型；按阶段 3 计划逐项清理，不能机械删除同名模块 |

## 本轮实际执行

全部 Cargo 命令使用 `--locked --offline`，依赖已缓存；MSRV 使用独立临时构建目录，复用已有缓存。

| 命令 | 观察结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出 0，无格式差异 |
| `cargo test --workspace --locked --offline` | 退出 0，**465 passed / 0 failed / 0 ignored / 0 filtered**，全部测试目标及 doc-tests 完成 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出 0，无 warning/error |
| `cargo build --workspace --locked --offline` | 退出 0，构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline --target-dir <临时构建目录>` | 退出 0，MSRV 检查完成 |
| `git diff --check`、本次文档相对链接核查、最终暂存差异检查 | 无空白诊断，链接目标存在，范围仅阶段验收文档和索引 |

## 验收结论与交接边界

独立只读审查重新核对本轮三个文档、关键源码和测试断言，并汇总本轮 workspace 日志；结论：`No issues found in the inspected scope.` 审查者执行 `git diff --check` 退出 0，没有独立重跑 Cargo；上表 Cargo 结果来自本轮主代理实际执行。

新版阶段 2 完成判据均有当前代码和本轮测试证据，可进入阶段 3。**A13 自动同 ID 重试未启用**：当前 Adapter 不能证明未知请求未提交且无成交，NotFound 或空成交页不充当证明。未知结果保守保留可能需要后续事实或人工处理，不能将安全保留称为自动重试验收通过。

预算为每策略上限，不是账户共享余额预占；账户可用余额和真实交易所行为未由本轮内存 Adapter 证明。原子保存和崩溃窗口为真实临时文件 IO 配合确定性故障/取消模拟，未做真实断电、强杀或跨平台文件系统实验。

本轮本地验收不代表新版 Binance SDK/HTTP 接入、生产 CLI、状态/日志/控制协议、旧代码清理或全部 A01–A23 整体验收已完成；这些仍在阶段 3。workspace 中旧 Binance 本地模拟测试继续通过，不能替代新版 SDK→轮询→JSON 的闭环证据。没有真实账户操作或远端检查结论。

---

# 新版阶段 2 Task 5 验证记录

日期：2026-12-03。依据新版阶段 2 计划 Task 5、需求 §9 / A14–A16、技术设计 §6 / §10。基线 `3ffe242`，分支 `feat/phase1-simplified`，沿用指定 worktree；开始时工作区干净。实施与验证期间未暂存或提交，后续按用户要求创建本地提交；无推送、PR、合并、部署、Testnet 或真实账户操作。下方 Task 1–4 与旧事件账本记录均为历史证据。

## 实现与兼容边界

- `PollingRuntime::request_stop` 先原子保存现有 `stopped` 标记，再由同一 `run_once` 查询、撤单和保存每笔回执。不增加独立停止/恢复循环，不调用旧事件入口。
- `StrategyStatus` 从停止意图、完整订单事实及执行屏障派生 `Running` / `Stopping` / `Stopped`；不添加 JSON 字段、版本迁移或依赖。已有 `stopped` 字段表示禁止新单的意图，不能仅凭它报告停止完成。
- 停止策略不生成新买、新卖、替换或返买；完整成交仍进入原订单和批次。全部订单终态、成交/费用完整、无待核实请求且保存成功后才报告 `Stopped`。已保存的完整事实在重开后继续证明停止进度，已停止策略不自动挂单。
- 撤单 ACK 保持待核实；Unknown / Prepared 的原 ID、参数与预算占位不因停止或 NotFound 消失。未知下单仍不自动重试，沿用 Task 4 的保守边界。
- 保存失败或执行 future 被取消后禁止继续交易，必须重开实际文件。查询失败只影响当前交易对；其他交易对继续轮询。`request_stop` 成功只说明意图已保存，调用方须继续 `run_once` 并查询进度。
- Task 5 的最小实现点位于执行器：只读 poller 和纯规划器已有停止时仅撤单/记账行为，无须修改其算法。技术设计 §10 已补充现有字段的派生状态语义。

## 聚焦证据

新增 `polling_stop` 11 项；`polling_restart` 新增 2 项，现共 23 项（其中一项分别验证停机买入成交和卖出成交）。均使用临时目录真实文件 IO、内存 Adapter、注入业务时间和暂停的 Tokio 时间，无真实 sleep。

| 范围 | 实际证据 |
| --- | --- |
| 停止先落盘 | 请求停止后读取正式 JSON；首笔 DELETE 等待中读取 JSON，确认停止标记及全部撤单意图已保存；取消 future 后禁止复用，重开继续撤原单 |
| 停止完成边界 | 撤单 ACK 后仍为 Stopping；下一轮终态及完整成交保存后才为 Stopped；正式 JSON 等于内存状态，重开仍保持停止 |
| 成交竞态 | 停止中买入成交创建真实来源批次但不下卖单/补买；撤卖单竞态成交更新实际卖量，不替换、不返买 |
| 未知与缺费用 | Unknown / Prepared 连续 NotFound 保留全部原订单；后续查到活动单继续撤；终态缺费用跨重启保持 Stopping，补齐后只合并一次成交 |
| 失败与隔离 | 停止标记保存失败无任何请求；最终事实保存失败不能报告 Stopped，重开继续 Stopping；停止交易对请求失败时另一对仍执行买单 |
| 普通重启 A14 | 有效旧买卖单、固定网格、批次和序号保持；停机成交仅补缺失卖单/向下补买或原格返买，再次重启不重复生成 |
| 已停止重启 A15 | 已停止策略不自动挂单；空策略停止请求幂等，未知策略返回错误且不阻塞合法停止 |

先运行新停止测试，观察缺失 `StrategyStatus` / `request_stop` / `strategy_status` 的编译失败，再补最小实现。普通重启用例直接验证已有同一入口的行为，没有为其新增生产算法。独立只读审查追读执行器、poller、规划器、事实完整性和原子保存路径，并独立执行 34 项聚焦测试：`No issues found in the inspected scope.`

## 实际验证

以下命令实际执行成功；依赖已缓存，Cargo 除独立审查的聚焦命令外使用 `--locked --offline`。

| 命令 | 观察结果 |
| --- | --- |
| `cargo test -p grid-runtime --test polling_stop --test polling_restart --locked` | **11 + 23 = 34 passed / 0 failed**；独立审查实际执行 |
| `cargo test --workspace --locked --offline` | **465 passed / 0 failed / 0 ignored**；包含全部测试目标和 doc-tests |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline --target-dir <临时构建目录>` | MSRV 检查完成 |
| `git diff --check`；新增停止测试另做 `git diff --no-index --check /dev/null <文件>` | 无空白诊断（no-index 因新增文件差异返回 1） |

Task 5 完成；Task 6 的整阶段证据汇总和完成判据仍待执行，本记录不等同于阶段 2 整体验收。故障窗口由可控保存失败和 future 取消构造，不等同于真实强杀或断电实验；没有远端 CI 结果。

---

# 新版阶段 2 Task 3–4 验证记录

日期：2026-12-03。依据需求 1.0、技术设计 §6/§8/§10 和新版阶段 2 计划 Task 3–4。以下 Task 2、Task 1 记录为各自实施时的历史结果。

## 对象与实现边界

- Git 基线 `9247f4d`、分支 `feat/phase1-simplified`，沿用指定 worktree；保留阶段 1、Task 1–2 全部未提交改动。未暂存、提交、推送、创建 PR、合并或部署。
- 新增 `grid-runtime::executor::PollingRuntime`，独占账户状态文件与内存；打开、读取和保存经 `spawn_blocking` 执行，不在异步路径直接刷盘。每对完整查询/规划/保存/执行后再处理下一对；查询失败仍隔离，持久化错误则阻断账户后续交易。
- 本轮全部新 ID、固定价格/数量、网格与批次关系以及撤单标记先保存，再按撤单、卖单、买单顺序执行。提交只复用本轮盘口，不再调用旧动态校验、估费或私有流；显式正值 `book_max_age_ms` 控制每笔提交时快照有效性，无新增默认值。
- 每笔确认、明确拒绝或未知回执分别保存。订单兼容增加可选 `last_receipt`，旧 JSON 缺失该字段时可读为 None，无版本迁移；撤单确认数量被后续查询严格核对，不把 ACK 当费用完整证明。
- 保存失败后不回滚已发生请求或前序回执，禁止继续提交；运行 future 被取消后同样要求重开实际文件核实。Prepared/Unknown 重启先查原 ID，NotFound 不释放、不生成另一 ID、不自动重发。
- 来源校验核对原买单完整成交、费用、净到账和实际金额，以及比例分配守恒；历史卖量只定一次，不使用当前数量步长重算。实际新动作按当前交易规则检查；预算不足不阻断合法来源卖单。
- Task 4 已完成协议核验与保守处置：`Prepared`/`Unknown` 先查原 ID；多轮 `NotFound` 持续保留原 ID、占位和预算；后续 `Found` 才认领。由于 Binance 官方事实不足以证明“未提交且无成交”，本阶段不启用自动同 ID 重试，不自定义轮数阈值。Task 5 的完整 Stopping/Stopped 装配仍未完成。本轮不连接真实账户、不运行 Testnet，也不提供生产 CLI 或部署。

## 聚焦验证与证据强度

`polling_cycle` 15 项保留通过；`polling_restart` 现为 21 项，模型兼容测试新增 1 项。测试使用临时目录真实状态文件与内存 Adapter；业务时间注入，Tokio 时间暂停，不以真实 sleep 等待。

| 范围 | 实际证据 |
| --- | --- |
| 先保存再请求 | 第一笔 POST 的测试回调读取真实 JSON，确认全部意图及参数已在盘；第二笔回调确认前笔 Open 已保存；意图保存失败分别断言零 POST 和零 DELETE |
| 固定动作与唯一盘口 | 多买单同轮终结生成两卖两买，只计算一次总缺口；全部查询早于第一笔 POST，卖单先于买单，仅一次盘口 |
| 已发生结果不回滚 | 前笔接受、后笔未知仍保留前笔 Open 和后笔 Unknown；回执保存失败后无后续 POST，内存保留观察到的接受事实，磁盘原意图待重开核实 |
| 请求错误 | 下单超时、未知错误和错误身份回执保存为 Unknown，原 ID/参数保留；maker 明确拒绝本轮不重试，后轮买价保持原格、卖价使用新盘口但目标/计划量不变 |
| 撤旧与剩余量 | 撤单 ACK 不触发同轮替换；下一轮终态和费用完整后只挂剩余计划量；未知撤单后查明仍活动可再撤原单；已确认累计量冲突报异常、不多卖 |
| 来源与规则 | 预算满仍挂合法卖单、未知买单只占一次；虚增来源或挪用留币的批次被拒绝；交易所步长细化保留合法历史固定卖量 |
| 重启窗口 | 保存失败前零交易；已保存未发送从原 ID 查询；接受但回执未保存仍从原意图查询；部分动作完成后保留前序回执；运行 future 在 POST 待回执时被取消后禁止复用，重开不重复提交 |
| 未知结果 A13 | 连续两轮 `NotFound` 仍保留原 `client_order_id`、占位和预算；第三轮 `Found` + 完整成交页认领为真实终态；没有可证明未提交事实前不自动同 ID 重试 |
| 存储兼容 | `last_receipt` 往返不丢失；删除该新增字段的旧订单 JSON 仍能读取，身份保持 |

崩溃窗口采用保存失败、预先保存中间状态、测试回调和取消 future 确定性构造，不等同于真实进程强杀、断电或硬件故障实验。存储原子性基础证据见 Task 1。A13 本轮覆盖未知身份保留、防重复以及后续 Found 认领；A14 覆盖普通重开续查；A17 覆盖已验证来源和预算；A22/A23 补齐查询至实际模拟提交的顺序与唯一快照。不能据此声称完整阶段 2 或所有场景均已验收。

实施先运行新测试观察缺少 executor/配置字段导致编译失败，再实现。补充回归分别先复现批次来源损坏、未知撤单卡住、撤单确认累计被降级，以及历史卖量随当前步长重算误拒；最小修复后通过。独立只读审查发现的撤单数量和步长兼容问题均已关闭，检查范围无未解决高/中问题。

## 最终验证

下列最终命令实际执行、退出码均为 0。依赖已缓存，Cargo 使用 `--locked --offline`。首次整仓 Clippy 报 `collapsible_if`，等价合并条件后重跑通过，不将首次失败算作通过。

| 命令 | 观察结果 |
| --- | --- |
| `cargo test -p grid-runtime --test polling_restart --locked --offline` | **21 passed / 0 failed** |
| `cargo test -p grid-runtime --test polling_cycle --test polling_restart --locked --offline` | **15 + 21 = 36 passed / 0 failed** |
| `cargo test --workspace --locked --offline` | **452 passed / 0 failed / 0 ignored / 0 filtered**；全部 workspace 目标及 doc-tests 完成 |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline --target-dir <临时构建目录>` | MSRV 检查完成 |
| `git diff --check`；全部 19 个未跟踪文件分别 no-index 空白检查 | 无空白诊断 |
| 更新文档中的相对链接、生产新增文件 panic/unwrap/expect/lint 抑制扫描 | 链接目标存在，无所列生产模式 |

本 Task 没有新增依赖或改动 Cargo.lock；Tokio 时间 feature 来自 Task 2。实现规模约 350 行执行器，配套 21 项涉及真实文件保存和崩溃窗口的测试；因资金与恢复边界跨层，超过普通小修改的行数建议，未混入独立功能。Task 3、Task 4 完成；Task 5 的完整停止装配仍待实施。

---

# 新版阶段 2 Task 2 验证记录

日期：2026-12-03。依据需求 1.0、技术设计 §6 和新版阶段 2 计划 Task 2。本节只登记只读 REST 查询与候选规划，未将后续执行能力算作完成。

## 对象与边界

- Git 基线仍为 `9247f4d`，分支 `feat/phase1-simplified`；保留阶段 1 和 Task 1 的全部未提交成果。沿用指定 worktree，没有暂存、提交、推送、PR 或部署。
- 新增 `grid-runtime::poller`，显式接收 `AccountState<PollingState>`、Adapter、时钟回调和各交易对配置。按稳定交易对标识顺序处理，调度键包含交易所、账户和交易对；查询失败返回结构化原因并继续其他交易对，未到期不等待。
- 查询全部挂单，匹配本地订单身份及网格/批次关系；普通人工单忽略，同前缀孤立单及身份冲突报错。本地 Prepared/Unknown 查不到仍保留原 ID、占位和预算。
- 对缺失活动订单及终态待补事实查询原 ID；有成交的活动订单也补成交页。从初始游标遍历至完整页，拒绝游标循环、缺页、异单成交、数量或金额不覆盖；重叠成交去重，缺费用保留 None。完整历史终态不重复查询。
- 盘口每对每轮仅取一次，查询全部成功后调用纯规划器，返回观察及候选计划；不安装候选意图、不写盘、不发 POST/DELETE。Task 3 才验证保存先于执行、实际提交顺序和逐笔回执。Task 4 的安全同 ID 重试、Task 5 的完整停止状态装配尚未完成。
- 每个 REST future 都有超时。时钟须与 Adapter 接收时间同基准且不回退；每对开始时读调度时间，盘口返回后重新读观察时间。周期不承诺短于顺序请求总耗时。
- Tokio 仅增加生产 `time` 和测试 `test-util` feature，无新依赖和锁文件变更。测试全部为内存 Adapter 与暂停的 Tokio 虚拟时间，无真实账户、凭证或网络。

## 聚焦证据

新增 `polling_cycle` 共 15 项测试，覆盖：查询后规划、唯一盘口及只读不安装、人工单与孤立前缀、同轮多买终结只形成一个总缺口、全部分页和重叠去重、缺费用下轮补齐、请求失败丢弃候选、所有 REST 类型超时、A 失败 B 正常、未到期不阻塞、跨账户调度独立、NotFound 保留原意图、越界暂停买入、错误本地身份/配置、合法拒单历史、REST 后较晚盘口时间。

A16/A18 的查询段直接覆盖；A19 的查询至规划覆盖；A22 的唯一快照及 A23 的统一缺口覆盖。首笔下单前的实际顺序及全部执行验收仍须由 Task 3 补证，本轮不声称这些场景的交易执行已经验收。

先运行新测试观察缺少 poller 模块的编译失败，再实现。补充回归先分别复现历史拒单 `Ownership`、较晚盘口 `StateConflict`、跨账户错误 `NotDue`，最小修复后通过。独立只读审查发现的前两项问题已关闭，并复核最后的账户调度键变更；检查范围内无未解决高/中问题。

## 实际验证

以下命令实际执行并退出 0；依赖已缓存，Cargo 使用 `--locked --offline`。中途 Clippy 首次因 `nonminimal_bool` 失败，等价简化后重跑通过；不将首次失败算作通过。

| 命令 | 观察结果 |
| --- | --- |
| `cargo test -p grid-runtime --test polling_cycle --locked --offline` | **15 passed / 0 failed** |
| `cargo test --workspace --locked --offline` | **430 passed / 0 failed / 0 ignored / 0 filtered**，含全部 doc-tests |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline --target-dir <临时构建目录>` | MSRV 检查完成 |
| `git diff --check`；全部未跟踪文件另逐一 `git diff --no-index --check /dev/null <文件>` | 无空白错误 |

新版运行路径未调用旧私有流、事件账本、恢复入口或估费接口。新生产文件未引入 `unwrap`/`expect`/`panic!`/lint 抑制。验证记录均为本地测试，不代替后续远端 CI 或实际账户验收。

Task 2 完成；下一项为 Task 3 的意图原子保存与逐笔执行。

---

# 新版阶段 2 Task 1 验证记录

日期：2026-12-02。依据需求 1.0、技术设计 §10 和新版阶段 2 计划 Task 1。本节只证明单账户状态文件存储能力；下方旧事件账本记录为历史证据，不作为新版运行时已完成的依据。

## 对象与范围

- Git 基线：`9247f4d`；当前分支 `feat/phase1-simplified`，沿用用户指定的原 worktree。开始前已有阶段 1 全部未提交改动，本次保留这些改动；阶段 1 本地验收基线 398 项通过。
- 新增 `grid-store::state_file`：账户 JSON 封装、明确初始化/打开、身份和版本检查、独占锁、最小权限、同目录原子替换。存储依赖方向未改变，没有新增依赖或锁文件变更。
- `AccountState<T>` 用泛型保存交易对分组的完整策略负载；`grid-store` 不依赖 core。具体 `PollingState` 的内部账户/网格/订单/批次关系由后续 runtime 以领域类型反序列化并校验，本轮测试使用完整字段的模拟负载。
- 本次没有实现阶段 2 Task 2–5 的主循环、执行器、未知结果和停止装配；未访问真实账户或用户持久化数据。没有暂存、提交、推送、PR、合并或部署。

## 实际验证

以下均为最终命令，退出码 0。依赖已缓存，Cargo 使用 `--locked --offline`。

| 命令 | 观察结果 |
| --- | --- |
| `cargo test -p grid-store --test state_file --test atomic_save --locked --offline` | 14 + 3 = 17 passed / 0 failed |
| `cargo fmt --all -- --check` | 无格式差异 |
| `cargo test --workspace --locked --offline` | **415 passed / 0 failed / 0 ignored / 0 filtered**；全部 workspace 目标及 doc-tests 完成 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 无 warning/error |
| `cargo build --workspace --locked --offline` | 构建完成 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | MSRV 检查完成 |
| `git diff --check` | 无空白错误；新文件另逐一 no-index 检查，无诊断 |

## 证据与边界

| 范围 | 实际测试证据 |
| --- | --- |
| JSON 与归属 | 停止标记、固定网格、待处理订单和最低参照往返；未知版本、错误账户/交易所、缺封装或负载必要字段、重复交易对键和坏 JSON 被拒绝；解析错误不回显负载 |
| 初始化与缺失 | 普通打开不创建空仓；初始化只接受空账户目录；初始化标记与非空痕迹阻止丢失状态重建；运行中 state.json 被删除后保存失败 |
| 旧格式隔离 | 拒绝旧 snapshot、临时状态、锁文件或嵌套日志目录，保留内容；拒绝前不修改旧目录权限，无迁移或清理 |
| 锁 | 同进程第二句柄及独立子进程不能打开已锁账户；drop 后可重开；保留锁文件；已有句柄检测锁路径删除/替换后拒绝保存 |
| 权限和文件类型 | Unix 账户/交易所目录 0700，状态/标记/锁文件 0600；拒绝符号链接、硬链接和非普通文件，不修改链接目标 |
| 临时文件 | 普通打开仅读取正式状态，不提升完整或残缺的未确认临时文件；下次合法保存替换临时文件 |
| 原子替换 | 多次完整保存无先移走当前文件的窗口；真实临时路径写入失败不损坏正式文件或删除外部目录项 |

确定性 `SaveFault` 分别注入临时写入中断（只写半份）、临时刷盘前、rename 前、rename 后、父目录同步前失败。前 3 类重新读取完整旧状态；后 2 类重新读取完整新状态；每次错误均禁止该句柄继续保存，必须重新打开并读取实际文件。没有返回半份正式状态。注入只会失败，不能绕过持久化步骤。

上述是实际临时目录文件 IO、文件锁、sync_all 和 rename 加确定性中断的证据，不等同于真实断电/硬件故障实验。rename 后目录同步失败也不能声称新状态已持久化确认；调用方必须退出后续交易，重开核实。

实施前先运行新测试，观察缺失 state_file 接口导致编译失败，再实现。边界回归另先复现“拒绝旧目录前改权限”和“状态删除后保存重建”，均最小修复后通过。独立只读审查确认本 Task 1 范围无未解决问题。

## 后续

Task 1 完成；下一项为 Task 2 的只读 REST 查询与单轮协调。存储报错后禁止 POST/DELETE、完整领域校验、同一主循环重启/停止以及 A13 重试协议仍是后续任务，不能因本轮 415 项通过而标记阶段 2 整体完成。

---

# 历史记录：旧版第二阶段「可靠运行」验收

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
