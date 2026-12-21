# 第三阶段「Binance 接入」验收与实际验证记录

## 需求 1.0：新版 REST 轮询实施记录

新版依据[需求](superpowers/specs/2026-11-30-spot-grid-requirements.md)、[技术设计](superpowers/specs/2026-11-30-spot-grid-technical-design.md)和[阶段 3 实施计划](superpowers/plans/2026-12-02-phase3-binance-adapter.md)实施，进度只维护在[开发规划](development-plan.md)。以下旧版 HTTP/WS 和结算测试不作为新版阶段 3 的完成证据。

### 实施基线（2026-12-03）

分支 `feat/phase3-rest`，基线为 PR #13 合并提交 `be8a68c`，工作区从干净的 `main` 创建。只使用本地模拟端点与虚构凭证，不访问真实账户或 Testnet，不执行实盘或部署。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test --workspace --locked --offline` | 退出码 0；490 passed / 0 failed |

该命令通过 `CARGO_TARGET_DIR` 复用本地构建缓存，不改变编译选项或测试范围。

### Task 1：REST 配置、规则与活动订单（2026-12-03）

本任务补齐活动订单快照的原数量、方向和实际价格，运行时对已有本地订单核对这些请求事实；人工订单仍由运行时识别归属。MARKET 人工单报告的零价格可以保留，不用于生成本策略订单。

规则增加可选价格上下界，缺失字段的旧序列化保持兼容；`None` 不新增 JSON 字段。已知动态过滤器由交易所最终执行，本地校验不声称覆盖动态限额。SDK 固定版本与 TLS 选择不变，REST 配置显式超时、关闭自动重试，REST 构造不再要求 WS URL。

| 命令 | 实际结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo test -p adapter-binance --test skeleton --test rules --test rest --locked --offline` | 退出码 0；35 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 退出码 0；506 passed / 0 failed |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |

聚焦回归覆盖 REST-only 配置、`permissionSets` 现货权限、不同交易对与人工挂单、`PENDING_CANCEL` 活动占位、未知/缺字段拒绝、价格界限和 HTTP 端点对非法步长/名义额的真实拒单；运行时测试同时覆盖挂单列表和单独查单的原数量/方向/价格冲突。实现提交为 `d4712a3`；父任务在提交后再次执行聚焦命令，35 passed / 0 failed。其余结果读取本次完整验证日志，并核对实现者命令与退出码。规格和质量两次独立审查均未发现范围内问题；两位审查者分别重跑上述 35 项 Adapter 测试、7 项核心网格测试及 16 项轮询测试，均无失败，提交差异空白检查通过。Task 2 的提交未知结果、费用完整性和分页尚不作为本任务完成证据。

### Task 2：提交三态、费用事实与完整分页（2026-12-03）

实现提交 `9d53f9b`。交易请求的超时、断线、截断或坏成功体保留为未知；只读坏响应报告不可用，原 ID 的 NotFound 与查询失败分开。下单回执核对请求事实，撤单按 `origClientOrderId` 核对原单，不把新的撤单 ID 当作原订单身份。

`myTrades` 首次显式使用 `fromId=0`，后续游标严格递增；1005 笔样例覆盖两页，检查累计数量与全部原币费用。缺少费用数量或资产保留 `None`，异常成交、错归属和游标溢出拒绝；超精度数值不静默舍入。盘口同样核对交易对及精确价格；静态规则无法精确表达时保持不支持。未修改核心全局数字解析和旧估费接口。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p adapter-binance --test mapping --test rest --test rules --locked --offline` | 退出码 0；57 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 退出码 0；527 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check` | 退出码 0 |

已读取最终聚焦和全仓日志，并核对验证汇总中的命令、退出码及格式/lint/构建/MSRV 日志；父任务在提交后再次执行聚焦命令，57 passed / 0 failed。先失败证据包括提交/取消坏响应、身份冲突、完整分页、缺费用、精度和盘口身份；修正后上述聚焦回归通过。429/418 退避保留完整毫秒数，SDK 自动重试关闭；业务错误与 Debug 输出检查不包含虚构凭证及签名。

A13 仅验证未知请求沿原 ID 反复查询、NotFound 不重发、后续 Found 认领；**自动同 ID 重试仍未启用，不标为全项通过**。应用状态文件中的费用闭环、停止中坏响应及实际主循环重启证据由 Task 3 补齐。规格和质量两次独立审查均未发现范围内问题，两位审查者分别执行上述聚焦命令，均为 57 passed / 0 failed；质量审查者另核对本任务提交差异的空白检查，退出码 0。

### Task 3：真实 SDK、HTTP 与持久化轮询闭环（2026-12-03）

实现提交 `85424da`。旧事件驱动端到端测试替换为 19 项新版测试：本地 HTTP 服务维护订单与逐笔成交，自行校验 maker、步长和名义额；真实 Binance SDK、`PollingRuntime::run_once` 和 `state.json` 共同驱动闭环。不调用旧 Coordinator、事件注入或独立恢复入口。仅新增现有 `grid-store` 的开发依赖，生产代码及外部依赖版本未改变。

| 测试（`crates/adapter-binance/tests/e2e.rs`） | 实际证据 |
| --- | --- |
| `polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` | 毛量 0.100、基础币费 0.0001、到账 0.0999、计划卖量 0.098；比例留币和精度残余分别记录；多次部分卖出及两次跨轮撤改；整批释放 94 预算后唯一原格返买 |
| `quote_and_bnb_buy_fees_keep_full_base_and_persist_original_asset_amount` | 买入 BNB/计价币费用保留原币金额，重读 JSON，基础币到账不扣该费用 |
| `all_1005_trades_reach_runtime_and_disk_and_missing_fee_blocks_successor_until_requery` | 1005 笔完整分页进入运行时和文件；末笔缺费用时不建卖单，重开后补齐费用再生成唯一后继 |
| `multiple_terminal_buys_fill_the_shared_deficit_once_per_cycle` | 多买单终结只统一补一次缺口；HTTP POST 回调读取文件，确认全部意图先保存、前笔回执在下一笔提交前保存 |
| `sell_book_move_after_query_rejects_frozen_price_then_next_cycle_reprices_same_batch_target` | 本轮盘口查询后市场变化，由原生 maker 拒单；下一轮按新卖一重算实际价，批次、目标价与计划量保持 |
| `unknown_request_not_found_preserves_id_parameters_budget_until_later_found_while_stopping`、`truncated_or_malformed_success_response_stays_unknown_then_stop_queries_original_before_cancel` | 超时、200 截断、坏 JSON、503 保留未知；停止重开沿原 ID 核实；NotFound 保留参数和预算，Found 后撤原单，不重发 |
| `stopping_cancel_fill_race_waits_for_next_http_trade_query_and_never_places_successor` | 停止撤单期间新增部分/全部成交；回执不代替明细，下一轮查清保存后才报告 Stopped，不新增卖单或买单 |
| `cancellation_at_query_prepared_and_accepted_http_boundaries_reopens_same_file_without_recovery_api`、`cancellation_after_intent_save_before_sdk_post_preserves_original_prepared_request` | 查询中、意图保存后、请求已接受但回执未保存时取消 future，再重开同一文件运行相同入口；SDK POST 前精确窗口使用测试委托门闩，确认当时 HTTP POST 数为零 |
| `atomic_intent_save_failure_sends_nothing_and_reopen_uses_previous_file`、`receipt_save_failure_blocks_later_pair_requests_and_reopen_claims_original_sdk_order`、`failure_before_successor_save_requeries_complete_facts_then_creates_exactly_one_sell` | 真实临时路径写入失败阻断后续交易；回执保存失败同时阻断后续订单和下一交易对；修复测试故障、重开后从文件与交易所事实继续 |
| 其余场景及每轮共享断言 | 人工单不接管不撤销；单交易对超时/429/余额不足隔离；越界暂停买入并继续合法卖出；非法小残余保留批次和全额预算；回执保存后重启不重复提交；每交易对每轮一次盘口且该交易对全部查询先于提交 |

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p adapter-binance --test e2e --locked --offline` | 退出码 0；19 passed / 0 failed |
| `cargo test -p grid-runtime --locked --offline` | 退出码 0；137 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 退出码 0；544 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、`git diff --cached --check` | 均退出码 0；暂存检查覆盖全部新增文件 |

已核对本任务命令/退出码索引及日志；父任务在提交后独立重跑 19 项 e2e，全部通过。规格和质量两次独立审查均未发现范围内问题：规格审查者重跑 19 项 e2e；质量审查者重跑 19 项 e2e 与 37 项 REST 测试，均通过；两位审查者的提交差异空白检查均通过。质量审查者首次未指定共享缓存的编译主动中断，没有测试结果，不计作通过。

新增集成测试直接验证既有生产行为，未暴露须修改生产代码的缺陷，未人为制造先失败记录。崩溃窗口证据是确定性 future 取消、实际保存故障及重新打开文件，不等同于 OS 杀进程、断电或物理磁盘故障实验。A13 自动同 ID 重试仍未启用，不能以本组保守认领证据标为全项通过。

---

### Task 4 配置子集：严格本地检查与业务指纹（2026-12-03）

新增实际可用的 `grid config check --config <file>` 和 `grid-app` crate。该命令只解析一次 TOML、检查本地配置与凭证环境变量存在性，不构造 Adapter、不打开状态或锁、不创建数据目录，也不发起网络请求。输出仅包含检查类别和计数，不宣称已核验交易所步长或名义额规则。

严格校验必填字段、未知/重复字段、账户引用、身份及同账户交易对/前缀冲突，包含 disabled 策略；只默认需求明确的两个业务计时。资产数值限定字符串且精确解析，超精度不舍入。业务指纹采用 v1 固定字段顺序、长度前缀与 SHA-256，归一化 Decimal；包括身份、网格/策略参数和 poll/reprice 业务时序，排除启用标记、数据路径、端点、凭证引用与值、传输超时和盘口有效期。未修改核心全局数字解析。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-app --test config --test cli --locked --offline` | 退出码 0；19 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 退出码 0；563 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件逐项空白检查 | 无空白诊断 |

父任务独立重跑 19 项聚焦测试，并核读本次最终全仓日志。规格审查发现身份长度未对齐存储的 64 字节边界、空 userinfo 被 URL 解析器规范化两项问题；补充测试观察失败后修复，规格复核通过。质量审查无范围内问题，独立重跑 19 项测试、应用 crate MSRV 和格式检查，并用 Python 独立核对固定指纹向量。新增文件空白检查的首个 wrapper 曾将 `git diff --no-index` 的正常差异码 1 误判为失败；已修正并重跑，所有新文件均无空白诊断。

仅新增 TOML 解析所需的三个锁包，未升级已有锁包；SHA-256、URL 解析复用已有锁定版本。CLI 子进程测试核对检查后目录仍只有输入文件；敏感哨兵不进入错误、Debug 或输出。运行组合、交易所规则初始化、已有固定表复用、根锁共享、限频、控制/信号、只读状态和日志不作为本子集完成证据。Task 4 尚未整体验收。

---

### Task 4 存储子集：多账户共享唯一根锁（2026-12-03）

`StateRoot` 持有数据根独占锁，多个账户通过同一 `Arc` 共享；每账户仍独占自己的锁。账户路径只能从根 guard 派生，最后一个 guard 或 store 释放后才解除根锁。旧 `StateFile::initialize/open`、JSON 格式、保存失败后必须重开以及启动者提供数据目录的语义保持不变。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-store --locked --offline` | 退出码 0；75 passed / 0 failed |
| `cargo test -p grid-runtime -p adapter-binance --locked --offline` | 退出码 0；225 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy -p grid-store -p grid-runtime -p adapter-binance --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build -p grid-store -p grid-runtime -p adapter-binance --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check -p grid-store -p grid-runtime -p adapter-binance --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增测试空白检查 | 无空白诊断 |

新增测试覆盖同根多账户、同账户互斥、引用生命周期、子进程争锁、根锁删除/替换、缺状态拒绝初始化及保存失败屏障。独立质量审查发现两个初始化交错可能使用过期的空目录判断覆盖已有状态；通过测试门闩确定性复现（修前退出 101），修复为取得账户锁后再次检查目录内容（修后退出 0），原有状态保持不变。

已核读修后完整验证日志与退出码；父任务独立重跑全部 75 项存储测试。规格复核与新的独立质量审查均未发现范围内问题，两位审查者也分别执行全部存储测试。该子集不提供应用启动、限频、控制或信号行为，不表示 Task 4 已完成。

### Task 4 启动子集：初始化、固定表复用与普通轮询（2026-12-03）

新增单账户 `bootstrap_account`：先本地读取并核对完整已有状态与配置，再交给同一个 `PollingRuntime::run_once`。新账户只接受缺失或真正空目录；全部启用策略完成规则查询、固定表生成及全网格合法量/名义额检查后一次初始化，不保存半套策略。残留标记、锁、临时文件或旧目录不视为空账户，不删除或迁移。

已有价格表不重新生成，订单、未知请求、预算、最低买点和停止事实保留。已有禁用策略必须已经确认 `Stopped`；不能靠配置禁用遗忘订单，已停止策略也不因重新启用配置自动运行。新增但未启用的策略不查询、不初始化；已保存策略的轮询配置集合保持一一对应。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-app --test local_run --test config --test cli --locked --offline` | 退出码 0；35 passed / 0 failed（16 启动、15 配置、4 CLI） |
| `cargo test -p grid-store -p grid-runtime --locked --offline` | 退出码 0；212 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 退出码 0；587 passed / 0 failed / 0 ignored |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件逐项空白检查 | 无空白诊断 |

真实 SDK、本地 HTTP 与实际 `state.json` 覆盖新建后运行、POST 时意图已经保存、重开不重复下单、共享根下两账户、固定表复用、配置/状态不兼容首 HTTP 前拒绝、禁用与停止、规则/初始化失败，以及未知请求与预算完整保留。新增公开边界仅为根 guard 派生账户布局及复用完整账户配置校验；没有改变 JSON 或订单算法，锁文件没有外部依赖升级。

实施时先用失败测试验证尚无启动功能。自审发现等差 `L=1/U=2/N=3/tick=1e-28` 的合法末价为 `1.9999999999999999999999999999`，强求末价等于上界会在首次保存后拒绝自己的价格表；先复现失败，再沿用核心的闭区间语义修复，重开保留原表。父任务独立重跑 16 项启动测试，核读全仓日志、命令与退出码。

规格和质量两次独立审查均未发现范围内问题，两位审查者分别重跑 16 项启动测试，均通过。未额外执行启动 future 取消故障注入，线程池任务在取消时的锁所有权为源码审查推断，不当作故障实验结果。

此子集仅提供单账户组合库，不提供全应用所有者、跨账户启动预检、运行 CLI、限频或控制/信号行为，Task 4 尚未完成。所有验证使用本地模拟端点与虚构凭证。

### Task 4 传输子集：配置超时接入 SDK（2026-12-03）

新增 `BinanceAdapter::with_request_timeout`，毫秒超时必须为正，传入锁定 SDK 的 HTTP 客户端；旧 `new` 保持 5000ms，SDK 自动重试仍关闭。应用通过 `PreparedAccount::binance_adapter` 组合账户、显式端点、配置超时及注入的凭证/时钟，不在 factory 内读取环境或墙上时钟。仅将已有内部 Adapter 依赖改为应用生产依赖，`Cargo.lock` 无变化。

本地 HTTP 收到请求后保持不响应，以 100ms SDK 超时和 2s 测试护栏验证：GET 返回 `Unavailable`，POST/DELETE 保留 `OutcomeUnknown`，各只发送一次，原 client ID 和 attempt 不改写，错误/Debug 不包含虚构敏感哨兵。Factory 测试同时核对实际端点、账户与签名时间戳接线。旧固定超时、接受零超时及遗漏 factory 超时接线均有退出码 101 的先失败记录，修正后通过；不依赖 `sleep` 或精确耗时断言。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p adapter-binance --test rest --test skeleton -p grid-app --test adapter_factory --test local_run --test config --test cli --locked --offline` | 退出码 0；82 passed / 0 failed |
| `cargo test -p adapter-binance --locked --offline` | 退出码 0；90 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 退出码 0；591 passed / 0 failed / 0 ignored |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件空白检查 | 无空白诊断 |

父任务已核读聚焦、全 Adapter、全仓及各检查日志与退出码，独立重跑 2 项 factory 测试和 1 项 GET/POST/DELETE 超时测试，均通过。规格审查独立重跑 2 项显式超时测试；其后的独立质量审查重跑零超时测试，两轮均未发现范围内问题。三方均核读锁定 SDK 的配置到 HTTP 客户端调用链。

本子集不改变运行时外层超时，不实现请求权重调度、全应用所有者、运行 CLI 或控制/信号。Task 4 仍未完成；全部网络验证仅使用本地模拟端点与虚构凭证。

### Task 4 多账户子集：全部本地预检后才查询规则（2026-12-03）

新增 `bootstrap_accounts`，复用拆分后的单账户预检与初始化：先验证完整配置、Adapter 集合及全部已有账户，再查询新账户规则并逐账户初始化。已有账户的 runtime、账户锁和共享根锁保持到组合结束；返回的 runtime 继续持锁。公共 prepared 数据的账户/策略身份、归属和超时/盘口有效期必须一致，包含禁用策略；不读取环境或凭证。

新全禁用账户不查询、不创建账户文件，也不加入结果。后续账户规则失败时，不回滚或删除前面已完整初始化的账户；错误返回释放本轮句柄，所有账户均未执行交易周期。组合启动从不发送 POST/DELETE，不提供跨账户原子提交。旧单账户入口继续复用相同校验、固定表、订单与预算保留规则。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-app --locked --offline` | 退出码 0；45 passed / 0 failed，含 8 项跨账户测试 |
| `cargo test -p grid-app --test accounts --test local_run --locked --offline` | 父任务独立执行，退出码 0；24 passed / 0 failed |
| `cargo test --workspace --locked --offline` | 父任务执行，退出码 0；599 passed / 0 failed / 0 ignored |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件逐行空白与末尾换行检查 | 无空白诊断 |

行为测试先证明顺次组合会在发现后账户损坏前查询前账户规则，以及账户与策略的 timeout/book-age 偏离仍被接受，两类先失败均退出 101。修正后覆盖损坏/指纹不符/禁用但未停止时禁止新增 HTTP、两新账户初始化后再普通运行、全部已有事实零 HTTP 重开、后账户规则失败保留前账户完整状态，以及规则查询期间的账户锁和返回句柄的根锁生命周期。父任务已核读失败、应用测试及格式/lint/构建/MSRV 日志；全仓日志统计覆盖 56 个测试与文档目标。

规格及其后的独立质量审查分别重跑 8 项跨账户测试，均未发现范围内问题。首次质量代理因平台会话错误未完成，已由新代理重新完成审查。本子集不提供全应用运行循环、运行 CLI、限频或控制/信号，Task 4 仍未完成；仅使用本地模拟端点与虚构凭证。

### Task 4 所有者子集：顺序运行账户与失败隔离（2026-12-03）

新增应用库 `Application`，集中持有共享根锁、所有注入 Adapter 及各账户 runtime；全禁用且无账户状态时仍保持根锁。构造仅复用完整启动预检，不执行交易；`run_once` 按账户键顺序调用既有 `PollingRuntime::run_once`，不复制订单算法或配置。只读账户状态及结果访问器不开放可变 runtime。

账户保存/校验等致命失败转成静态错误类别，保留该 runtime 的阻断状态，不自动重开，后面的账户仍执行。普通查询失败保留逐策略结果，按既有轮询间隔在下一轮重试。所有者和报告默认 `Debug` 隐藏内部数据；显式结果中的嵌套类型可能带私有文本，访问器注明调用方必须按静态类别渲染，不能直接记日志。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-app --locked --offline` | 退出码 0；52 passed / 0 failed（新增 2 unit、5 集成测试） |
| `cargo test -p grid-app --lib --test application --locked --offline` | 父任务独立执行，退出码 0；7 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件独立空白检查 | 无空白诊断 |

初始 API 缺失的编译失败单独记录；空 `run_once` 行为桩导致 2 项运行测试失败（退出 101），委托真实 runtime 后通过。另有主动破坏脱敏实现后的回归失败证据，不冒充最初的行为 RED。父任务已核读上述日志、全部应用测试及格式/lint/构建/MSRV 的命令和退出码。

真实 SDK、本地 HTTP 和状态文件测试覆盖全禁用根锁生命周期、构造前全账户预检、确定性账户顺序、POST 前意图已保存、普通重开无重复订单、账户锁路径变动导致保存失败后持续阻断 HTTP，及另一账户继续处理。查询失败测试验证下一轮恢复；敏感错误哨兵验证默认输出不展开内部错误。

规格及其后的独立质量审查分别重跑全部 7 项聚焦测试，均未发现范围内问题。本次只新增应用组合库，未改 runtime/core/store/adapter、格式或依赖；未重复全仓测试，最近全仓 599 项结果属于前一多账户预检基线。本子集没有定时循环、运行 CLI、环境凭证读取、限频、控制或信号，Task 4 仍未完成。

## Task 4 子集：一次性启动凭证解析（2026-12-04）

在应用所有者基线 `ceb8a94` 上新增 `startup::prepare_startup`：完整本地配置校验通过后，按环境变量引用去重调用注入解析器；跨账户、key/secret 共用引用只读取一次。缺失和空值返回静态字段错误，非空凭证不 trim，全部解析成功后才构造拥有的 Adapter。临时缓存随函数退出释放，返回对象不保存额外凭证缓存，默认 Debug 隐藏内容。

| 实际命令 | 结果 |
| --- | --- |
| `cargo test -p grid-app --test startup --locked --offline` | 4 passed / 0 failed；父任务和两轮独立审查分别重跑 |
| `cargo test -p grid-app --locked --offline` | 56 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件独立空白检查 | 无空白诊断 |

行为 RED 分别观察到：本地业务配置无效时仍调用两次解析器，以及共享引用重复读取、缺少 Adapter 接线。最小实现后 4 项测试通过。API 尚不存在的初始编译失败独立记录，不当作行为 RED。测试覆盖首/后账户的 key/secret 缺失及空值、零 HTTP 与零目录创建、跨字段共享、非空值不 trim，以及真实 SDK 对各账户本地端点使用同一动态注入时钟。父任务核读实现、测试、RED 与检查日志，独立规格和后续质量审查均未发现范围内问题。

本子集不读取真实环境变量或墙上时钟，不获取状态锁或写文件，不改变 CLI、依赖、运行循环、限频和控制行为。未重复全仓测试；最近全仓 599 项结果仍属于此前多账户预检基线。Task 4 尚未完成。

## 停止组合子集：应用所有者委托（2026-12-04）

基于 `27c8fae`，`Application` 新增 `request_stop` 和 `strategy_status`，直接复用既有 runtime 的停止持久化与状态派生。停止请求成功只表示意图已保存；后续普通轮询负责查询、撤单和保存完整终态。不存在账户、未初始化账户或不属于该账户的策略返回静态 `UnknownStrategy`；runtime 错误只保留既有静态类别。

| 实际命令 | 结果 |
| --- | --- |
| `cargo test -p grid-app --test application owner_stop --locked --offline` | 3 passed / 0 failed；父任务及两轮独立审查分别重跑 |
| `cargo test -p grid-app --locked --offline` | 59 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check` | 退出码 0 |

缺 API 的编译失败与临时行为桩下的 3 项失败分开记录；最终桩已替换。真实 SDK、本地 HTTP 与状态文件覆盖停止意图先落盘且零 HTTP、重复幂等、撤单前保存取消意图、下一轮确认终态后才报告 `Stopped`、停止完成后普通重开不恢复下单、多账户隔离，以及保存失败后持续阻断该账户而其余账户继续。未知目标不写状态、不发请求，且不污染后续有效操作。父任务核读差异、行为 RED、应用测试及全部检查日志，独立规格和后续质量审查均未发现范围内问题。

仅修改应用委托和测试，未改 runtime/core/store/Adapter、格式、依赖或控制方式。本子集未新增 Application future 取消实验，也未执行全仓测试；取消屏障复用既有 runtime，不能宣称本次验证了进程信号处理。停止命令传输、信号语义、CLI、定时循环与日志仍待实施。

## 只读状态子集：已提交状态的无锁读取（2026-12-04）

基于 `4da9f40`，存储新增 `read_committed_state<T>`，仅从已有账户读取原子提交的 `state.json`；不取得根锁或账户锁，不创建、修复或修改文件。复用 `load` 的 JSON、schema、身份及重复策略键校验，策略负载的业务校验留给调用方。目录、普通文件、初始化标记及权限检查保留，缺失锁文件视为不完整目录，不创建替代文件。未增加数据根或祖先权限要求。

| 实际命令 | 结果 |
| --- | --- |
| `cargo test -p grid-store --test read_committed_state --locked --offline` | 13 passed / 0 failed；父任务及两轮独立审查分别重跑 |
| `cargo test -p grid-store --locked --offline` | 88 passed / 0 failed |
| `cargo test -p grid-runtime --locked --offline` | 137 passed / 0 failed |
| `cargo test -p grid-app --locked --offline` | 59 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件独立空白检查 | 无空白诊断 |

初始缺 API 编译失败单独记录；返回缺失的临时行为桩在持锁读取和边界测试中失败，最终替换后通过。测试覆盖跨进程持双写锁读取、第二写入者仍被拒绝、读前后文件内容及目录项不变、半截临时文件不影响正式状态、缺失正式文件不提升临时文件，以及损坏/身份/版本/重复键/旧目录/权限/链接拒绝。屏障并发 32 次原子保存只观察到完整旧版或新版，不依赖 sleep；测试在完成同步后再断言结果，避免失败时卡住线程。

为避免临时文件正常 rename 时 `exists + metadata` 竞态，文件类型与权限使用同一份 metadata；writer 原有锁句柄校验顺序和保存屏障不变。父任务核读最终差异、RED 及全部验证日志，规格和质量审查均未发现范围内问题。最后仅调整并发测试的失败报告方式后，聚焦、fmt、clippy、MSRV 和空白检查重跑通过。未执行全仓测试或其他平台实验，未实现状态视图、CLI 或查询时间记录。

## 只读状态子集：status 命令与文本视图（2026-12-04）

基于 `b661a5b`，新增 `grid status --data-dir <path>` 和 `view::read_status`。仅发现 Binance 账户，使用已提交状态读取接口，再执行核心不变量及账户/策略身份、Spot、资产、唯一交易对和前缀检查；全部有效后才返回文本。缺失、损坏、旧目录或任一坏账户均静态报告 `status unavailable`，不输出半份成功结果。原 `config check` 行为保留。

输出按账户、交易对和价格稳定排序，覆盖固定网格、订单目标/实际价、方向、数量、剩余量、状态和 pending 标记、未完成批次及预算占用。只显示合法身份字段，不展开原始 JSON、fingerprint、交易所订单 ID、成交或费用文本。停止标记只称 `stop_intent`，不推断运行进程状态；保存时间单独显示，查询时间明确为 `last_query_at=not recorded`。

| 实际命令 | 结果 |
| --- | --- |
| `cargo test -p grid-app --test status --test cli --locked --offline` | 12 passed / 0 failed；父任务及两轮独立审查分别重跑 |
| `cargo test -p grid-app --locked --offline` | 67 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check`、新增文件独立空白检查 | 无空白诊断 |

初始缺 API 编译失败单列；缺少视图/命令实现时 6 项行为失败，最小实现及边界补充后新增 8 项状态测试通过。测试使用真实 `PollingRuntime` 持有写锁，子进程清空凭证环境仍能查询，HTTP 请求数为零，目录项和文件字节不变。覆盖多账户/交易对排序、未知订单/未完成批次/预算展示、独立的合法 Perpetual 枚举和前缀冲突拒绝、坏后账户零部分输出、错误及原始私有字段哨兵，以及缺失/重复/未知参数。

父任务核读最终实现、测试、RED 及全部检查日志，规格和后续质量审查均未发现范围内问题。未改变 schema 或依赖，未执行全 workspace 测试、真实账户或部署。查询元数据、停止命令传输和日志未实现；查询时间不可用属于明确的部分交付，Task 5 尚未整体验收。

## Task 4 重启规则：遗留卖出闭环人工处理（2026-12-04）

按用户最新确认调整普通 `run_once` 启动边界；本节替代此前记录中“重开后自动补旧卖单、返买”的当前行为说明，原执行结果作为历史证据保留。两个 runtime 打开入口均从已有格子建立纯内存边界：首次核实仍活动的旧买单保留并计数，其后成交正常闭环；首次终态买单、旧卖单及待卖/待返买闭环保留人工处理，不追价撤改、不自动补卖或返买。只按原买点规则补缺口，不重铺网格；显式策略停止仍撤本策略全部活动订单。

不增加 JSON 字段、存储版本、持久化发送阶段或队列恢复协议。人工旧格继续保存成交及原币费用；旧卖成交不自动完成批次、释放成本或重用原格。固定表、订单身份、序号、停止及预算规则保留。首次有效活动或终态快照通过身份、参数与累计量校验后立即固定内存分类，后续查询失败不会丢失；失败轮次不安装半轮订单事实或写盘。

`grid-runtime/tests/restart_policy.rs` 覆盖两个打开入口、旧卖不追价与显式停止、停机买成交只补下方缺口、活动旧买后续新成交、旧卖成交保留预算、待卖/待返买不补旧闭环、活动确认后盘口/自身明细/后续订单失败、非法快照、首见终态锁定、NotFound 后迟到活动确认。原 listing 测试改由本进程产生新卖单，继续验证实际接受回执时间起算的 56 秒不撤、60 秒撤；Adapter HTTP 连续追价与返买仍保留，重开场景改验遗留卖出人工处理。

| 实际执行 | 结果 |
| --- | --- |
| 新增启动边界回归，修改生产代码前 | 4 个预期失败、1 个既有通过；实现后 5 个通过 |
| 审查缺口回归，修正前 | 2 个预期失败、6 个通过；修正后 8 个通过，另补 NotFound 场景 |
| `cargo test --workspace --locked --offline`（首次实现、审查修正前） | 退出码 0；639 passed / 0 failed，不作为最终修正全仓证据 |
| `cargo test -p grid-runtime --locked --offline`（最终修正后） | 退出码 0；146 passed / 0 failed |
| `cargo test -p grid-app -p adapter-binance --locked --offline`（最终修正后） | 退出码 0；157 passed / 0 failed，含 19 项本地 HTTP e2e |
| 受影响轮询、重启、停止及计时聚焦测试（最终修正后） | 退出码 0；66 passed / 0 failed，含 9 项新增测试 |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |

规格审查发现首次活动证据被后续查询失败丢弃的问题；修正后独立复核 38 项相关测试通过。独立质量审查未发现范围内问题，复跑运行时重启、计时和停止相关 50 项以及核心规划 27 项，共 77 项测试通过。父任务核读最终日志并复跑运行时、应用及 Adapter 测试，分别为 146 项和 157 项通过；差异空白和 5 份文档本地链接检查无问题。新增未跟踪测试逐文件空白检查无诊断（`git diff --no-index` 的正常差异退出码为 1）。所有网络验证仅用本地模拟端点与虚构凭证；未访问真实账户、Testnet 或执行部署。此切片不代表 Task 4、阶段 3 或 A01–A23 整体完成；内存限频、定时循环及 `grid run` 尚待接线。

## Task 4 纯内存限频准入与执行器延后队列（2026-12-04）

基于 `6ae4cda`，按两个连续切片完成纯内存限频最小实现，不新增任何磁盘字段、恢复协议或持久化发送阶段：

1. **切片 1（`exchange-api` + `grid-runtime`）**：`AdapterError` 新增仅发送前产生的 `LocalDeferred { retry_after_ms }`；`PollingRuntime` 以纯内存 `deferred` 队列保存本轮剩余动作、原盘口与规则，`PairExecution` 新增 `Deferred { retry_at, receipts }`。到期后优先继续该策略剩余动作且不重查、不重复已执行动作；继续前重做 `place_guard`（旧盘口过期记 `StaleBook`、显式停止拦截新单记 `InvalidOrder` 均 0 HTTP）；真实发送后未知及 429/418 `RateLimited` 绝不入队列，继续保留原 ID 查询；保存失败或 future 取消的重开屏障照常阻断队列；另一策略不受阻塞。只读查询遇 `LocalDeferred` 终止当前轮并保留 `next_due = max(poll_due, retry_at)`，不实现跨轮查询续传。
2. **切片 2（`adapter-binance` + `grid-app` 工厂）**：新增 `rate_limit::SharedRateLimiter` 并在 `transport::call_with_meta` 集中 HTTP 边界执行同步原子准入（绝不 sleep）。IP 维度（`REQUEST_WEIGHT` / `RAW_REQUESTS` / 共享 `Retry-After`）跨账户共享，账户维度（`ORDERS`）按 `AccountKey` 隔离；未就绪仅允许串行 `/api/v3/exchangeInfo` 引导（RAII 守卫释放），不猜测普通请求限额；路由成本按官方 Binance Spot REST 核验（`exchangeInfo=20`、`bookTicker(symbol)=2`、`openOrders(symbol)=6`、`GET order=4`、`POST order=1+1 order`、`DELETE order=1`、`myTrades(orderId)=5`、`account=20`、`account/commission=20`，含每页 `myTrades` 及缺 `orderId` 时的前置查单）；成功响应头 `X-MBX-USED-WEIGHT-*` / `X-MBX-ORDER-COUNT-*` 只向上校准，不向下覆盖；429/418 更新共享 `Retry-After` 并保留发送后错误；`exchangeInfo.rateLimits` 动态更新原地修改限额、保留同窗口已有用量。`PreparedAccount` 新增 `binance_adapter_with_limiter`。

| 实际命令 | 结果 |
| --- | --- |
| `cargo test -p grid-runtime --test polling_defer --locked`（实现前） | 退出码 101（缺 `PairExecution::Deferred`） |
| `cargo test -p grid-runtime --test polling_defer --locked`（实现后） | 退出码 0；8 passed / 0 failed |
| `cargo test -p adapter-binance --test rate_limit --locked` | 退出码 0；7 passed / 0 failed |
| `cargo test --workspace --locked` | 退出码 0；658 passed / 0 failed / 0 ignored |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` 与 3 个新增文件 `git diff --no-index --check /dev/null <file>` | 无空白诊断 |

限制与未验证边界：此最小切片不实现跨轮只读查询续传，若单轮只读查询总成本持续超过窗口可用量将无法完成该轮；SDK 在响应体截断时可能丢失 `Retry-After` 的既有边界未改变；全部网络验证仅使用本地模拟 HTTP 与虚构凭证，未连接真实账户/Testnet、未接线定时循环或 `grid run` CLI，不代表 Task 4 或 A01–A23 整体完成。

## 阶段 3 审查修复：延后队列短路、共享限频引导与空转优化（2026-12-04）

基于 `953c2cb`，一次性修复阶段 3 审查发现的四项问题：

1. **延后 `Place` 停止与盘口过期短路（`grid-runtime/src/executor.rs`）**：队头为 `Place` 且已 `stopped` 或原盘口超出 `book_max_age_ms` 时不再空等 `retry_at`（如 24h `ORDERS DAY` 窗口），立即本地拒绝并清空队列，避免阻塞已挂活动单撤单与轮询；未过期时 `NotDue { next_due }` 上限收敛到 `stale_at`。
2. **共享限频接线与存量重启自动引导（`grid-app/src/{startup,application}.rs`）**：`prepare_startup` 默认为全部账户注入同一进程级 `SharedRateLimiter`；`Application::from_startup` / `with_rate_limiter` 保持存量账户预检零 HTTP，在首次 `run_once` 检测到未就绪时自动执行一次串行 `instrument_rules` 引导，消除存量重启与 `openOrders` 先行顺序的死锁。
3. **已彻底停止策略跳过空转与规则 60s 缓存（`grid-runtime/src/{executor,poller}.rs`）**：`is_strategy_stopped_facts` 为真时直接跳过查询与写盘（0 HTTP、0 `fsync`）；空动作且状态无变化轮次跳过冗余 `fsync`；`Poller` 为同交易对规则增加 60s 内存缓存并到期自动刷新。
4. **Adapter 端点校验纵深防御（`adapter-binance/src/config.rs`）**：`BinanceConfig::validate` 收紧为与 `grid-app::endpoint` 一致，拒绝空白/控制字符、userinfo (`@`)、query (`?`)、fragment (`#`) 与非法 host/port。

| 实际命令 | 结果 |
| --- | --- |
| `cargo test -p grid-runtime --locked` | 退出码 0（含 `polling_defer` 新增 4 项，共 12 passed） |
| `cargo test --workspace --locked` | 退出码 0；663 passed / 0 failed / 0 ignored |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` | 无空白诊断 |

## Task 4 定时轮询循环与 `grid run` CLI（2026-12-20）

基于 `cb2d739`，完成 Task 4 定时循环、`grid run --config <file>` CLI 与真实环境变量凭证读取接线（不引入未定稿的跨进程控制通道或 `SIGINT`/`SIGTERM` 退出策略）：

1. **调度观测下沉（`grid-runtime/src/{poller,executor}.rs`、`grid-app/src/application.rs`）**：`Poller::next_due_for`、`PollingRuntime::{is_blocked, next_due_at}` 与 `Application::{has_blocked_account, next_due_at}` 暴露跨账户最早活跃唤醒时间；复用 `deferred_wake_at` 使延后 `Place` 在 `retry_at`、更早的盘口过期点 `stale_at` 或显式停止时立即唤醒；已彻底 `Stopped` 策略与已阻断账户不参与唤醒。
2. **纯内存定时循环与生产入口（`grid-app/src/{runner,lib,main}.rs`、`grid-app/Cargo.toml`）**：新增 `runner::{run_loop, run_configured, run_configured_with, LoopExit, RunError}`，按跨账户最早到期时间休眠、绝不忙轮询，也不在慢轮次后突发补跑；全停/全禁用返回 `LoopExit::Idle`（0 HTTP），全阻断返回 `RunError::AllAccountsBlocked`（退出码 1）；`grid run --config <file>` 使用 `tokio` `current_thread`（开启 `"net"` 以支持本地模拟/HTTP 客户端，不改动 `Cargo.lock`）、`Clock::system()` 与真实环境变量一次解析启动循环，所有错误与输出严格脱敏（不泄露凭证、环境变量名或路径）。

| 实际命令 | 结果 |
| --- | --- |
| `cargo check -p grid-app --all-targets --locked` | 退出码 0（`tokio` 启用 `"net"` 后未改动 `Cargo.lock`） |
| `cargo test -p grid-app --test runner --test cli --locked` | 退出码 0；14 passed / 0 failed（`runner` 6 项 + `cli` 8 项） |
| `cargo test --workspace --locked` | 退出码 0；673 passed / 0 failed / 0 ignored |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` 与 `runner.rs` / `tests/runner.rs` `git diff --no-index --check /dev/null <file>` | 无空白诊断 |

限制与未验证边界：所有定时循环与 CLI 网络测试均使用注入虚拟时钟、确定性 `sleep` 与本地 HTTP 模拟服务及虚构凭证；未连接真实 Binance 账户/Testnet，未实现跨进程 `strategy stop` 控制通道、`SIGINT`/`SIGTERM` 信号处理、`last_query_at` 记录与脱敏业务日志，不代表 Task 4 整体或 A01–A23 验收完成。

## Task 4–5 收口：`control.sock` 停止、信号退出、查询元数据与双路脱敏日志（2026-12-20）

在 `2b3c1d4`（控制与信号设计定稿）与 `eb575d0`（控制 socket 及信号实现）基础上，完成 Task 4 与 Task 5 全部剩余能力及本地验证：

1. **跨进程控制与 `SIGINT`/`SIGTERM`（`eb575d0`，`grid-runtime/src/{poller,executor}.rs`、`grid-app/src/{control,application,runner,main}.rs`）**：
   - `grid run` 在持有 `StateRoot` 后绑定 `0600` 权限 `<data_dir>/control.sock`（拒绝符号链接/非 socket/硬链接异常，清理陈旧 socket，退出即销毁）；`Poller::wake_now` 在 `request_stop` 从未停转为停时立即清除冷却等待以立刻执行普通撤单轮。
   - `grid strategy stop --data-dir <path> --id <strategy>` 通过有界行 JSON 协议向唯一所有者请求停止，明确区分 `stopping`、`stopped` 与 `unknown_strategy`；运行进程缺失时退出并报 `runtime not running`，不另起协调器且磁盘零改动。
   - 轮询休眠期收到 `SIGINT` / `SIGTERM` 立即返回 `LoopExit::SignalShutdown`；`run_once` 执行期间收到信号先安全完成当前步及原子落盘再退出（不触发 `ReopenRequired`），不置 `stopped = true` 且不撤活动挂单。
   - `Cargo.toml` 启用 `tokio` `sync`/`signal`/`io-util`/`macros` 与 `serde_json`，`Cargo.lock` 保持零变更。
2. **只读查询元数据与双路脱敏业务日志（`grid-app/src/{logging,view,runner,lib}.rs`）**：
   - 非权威 `<data_dir>/status.json`（`schema_version = 1`、`0600`、写前校验平文件与硬链接、`spawn_blocking` 原子 `temp + sync_all + rename`）保存逐账户与逐策略 `last_query_at` 及闭合静态 `LastErrorCode`；已彻底 `Stopped` 策略空跳过时不伪造查询时间。
   - `view::read_status`（`grid status --data-dir <path>`）零 HTTP、无锁校验并展示 `last_query_at` 与 `last_error`；`status.json` 损坏、多出未知字段、权限非 `0600` 或为符号链接时整份输出拒为 `status unavailable`。
   - `BusinessLogger` 基于 `PassSnapshot` 前后差异将结构化脱敏事件（启动/退出、停止请求、下单接受/拒绝/未知、未知转明确、成交、批次创建与完成、追价/停止撤单、本地限频延后、查询失败与账户级错误）同步缓冲并于 `spawn_blocking` 写入终端（`stderr`）与 `<data_dir>/logs/grid.log`（`logs/` `0700`、`grid.log` `0600`）；日志或 `status.json` IO 故障在终端发出脱敏告警，绝不掩盖或清除 `AccountRunError::Store` / `RunError::AllAccountsBlocked`。

| 实际命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0（消除 `result_unit_err` 为 `ObservabilityUnavailable` 后无警告） |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `cargo test --workspace --locked` | 退出码 0；685 passed / 0 failed / 0 ignored（含 `cli` 10 项含真实子进程 `strategy stop` 与 `SIGTERM`、`control` 5 项、`status` 10 项、`logging` 3 项） |
| `cargo test -p grid-store --test state_file --locked` | 退出码 0；19 passed / 0 failed（说明：此前一次全仓运行中 `exclusive_lock_lasts_until_drop_and_lock_files_are_not_removed` 曾出现一次瞬态 `LockHeld`，单跑 19/19 及最终全仓 685/0 均通过） |
| `git diff --check` 与 `logging.rs` / `tests/logging.rs` 逐文件空白检查 | 无空白诊断 |

未验证边界：所有网络交互均使用本地模拟 HTTP 与虚构凭证；未连接真实 Binance 账户/Testnet、未执行真实下单或部署；Task 6（清理旧事件/WS/账本路径）与 Task 7（A01–A23 完整逐项核验）尚待执行。

## Task 6：删除旧事件驱动路径与文档对齐（2026-12-21）

完成旧事件驱动、WS/私有流、日志账本、快照、独立恢复协调器与估费路径的整体退役清理，并同步更新工程契约与历史参考文档：

1. **各 crate 旧路径清理与费用契约统一**：
   - `grid-core`：删除 `fees`/`funds`/`risk`/`settlement`/`strategy`/`model::{batch,event}` 及其对应旧测试与支持代码；仅保留 `grid`、`model`、`polling`。
   - `exchange-api`：删除 `estimate_fees`、`validate_order`、`subscribe`、`healthy_private_stream`、`AdapterEventStream`、`SubscriptionRequest` 及旧闭环/共享流测试；将 `FillRecord.fee` 统一为 `Option<grid_core::polling::RawFee>`，并在 `rest_contract` 补充能力缺口拒绝校验。
   - `grid-store`：删除 `checksum`/`journal`/`ledger`/`record`/`segments`/`snapshot`、旧 `DataLayout`/`verify_permissions` 及旧账本测试；保留 `StateRoot`、`StateFile` 原子提交、目录/文件锁、权限断言、硬链接/符号链接检查与旧目录兼容拒绝（不删除、不隐式迁移存量目录）；移除未用直连依赖 `sha2`。
   - `grid-runtime`：删除 `clock`/`coordinator`/`error`/`persist`/`recovery`/`tasks` 及旧 `commit_gate`/`crash_windows`/`recovery` 等测试；仅保留 `executor` 与 `poller`；移除未用运行时直连依赖 `serde`。
   - `adapter-binance` 与 `grid-app`：删除 `streams.rs`、`tests/streams.rs`、`tests/support/mock_ws.rs`、`/api/v3/account/commission` 估费与 `Endpoints::{ws_streams, ws_api}`；`rest::order_fills` 直接构建 `RawFee`；移除 `futures-util` 与 `tokio-tungstenite` 开发依赖。
2. **`Cargo.lock` 裁剪说明**：只移除上述 4 条不再使用的 workspace 直连依赖边（`adapter-binance -> futures-util`、`adapter-binance -> tokio-tungstenite`、`grid-runtime -> serde`、`grid-store -> sha2`），零版本升级、零新增依赖包。官方 `binance-sdk = "=80.1.0"` 自身在 `Cargo.lock` 中仍传递包含 `tokio-tungstenite` 与 `futures-util`，但本仓库各 crate 已不含任何 WS 依赖声明或 WS 代码。
3. **文档与契约对齐**：在[第二阶段设计补遗](superpowers/specs/2026-12-01-phase2-reliable-runtime-design.md)与[第三阶段设计补遗](superpowers/specs/2026-12-02-phase3-binance-adapter-design.md)文首增加历史参考提示；更新[AGENTS.md](../AGENTS.md) 为六个 crate 及 REST-only 依赖边界（不写入任务进度或测试数量）；更新[开发规划](development-plan.md) 进度与未决事项。

| 实际命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `cargo test --workspace --locked` | 退出码 0；359 passed / 0 failed / 0 ignored（清理后全仓保留测试，含本地 HTTP `e2e`、启动、控制、`status`、日志与存储安全测试） |
| `git diff --check` | 退出码 0，无空白诊断 |

未验证边界：所有网络验证仅使用本地模拟 HTTP 与虚构凭证；未连接真实 Binance 账户/Testnet、未执行真实下单、推送或部署；Task 7（A01–A23 完整逐项验收与最终验证记录）尚待执行。

## Task 7：A01–A23 整体验收与最终验证记录（2026-12-21）

- **执行基线**：分支 `feat/phase3-rest`，基于 Task 6 提交 `3157ebe`（新增 1 项同进程缺费用补齐 HTTP e2e 测试）；全仓仅保留 REST 轮询路径与单账户 JSON 状态文件；全部网络验证仅使用本地模拟 HTTP 与虚构凭证。

### A01–A23 逐项验收映射

| 编号 | 场景要点 | 验收状态 | 实际测试路径与名称（新 REST 路径） |
| --- | --- | --- | --- |
| A01 | 等差网格生成与价差合法性 | 已通过（本地模拟） | `grid-core/tests/grid.rs::arithmetic_grid_and_initial_buy_selection`、`grid-core/tests/polling_grid.rs::arithmetic_geometric_and_normalization_boundaries`、`grid-app/tests/local_run.rs::arithmetic_rounding_below_upper_is_accepted_and_preserved_on_reopen` |
| A02 | 等比网格严格递增与合法性 | 已通过（本地模拟） | `grid-core/tests/grid.rs::geometric_grid_and_rejections`、`grid-core/tests/polling_grid.rs::arithmetic_geometric_and_normalization_boundaries` |
| A03 | 首次启动按买一严格低于挂 N 个买单 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a03_startup_selects_nearest_lower_points_and_persists_intents`、`grid-app/tests/local_run.rs::new_account_persists_before_orders_and_reopen_does_not_duplicate_posts`、`adapter-binance/tests/e2e.rs::polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` |
| A04 | 买单成交且活动买单够数时只挂卖单不补买 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a04_a05_a23_all_fills_are_merged_before_one_deficit_calculation` |
| A05 | 买单成交后不足 N 笔统一从最低买点向下补 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::{a04_a05_a23_all_fills_are_merged_before_one_deficit_calculation, zero_active_buys_continue_below_persisted_reference, zero_active_reference_survives_json_restart_and_changed_book}`、`adapter-binance/tests/e2e.rs::multiple_terminal_buys_fill_the_shared_deficit_once_per_cycle` |
| A06 | 卖单完全成交后在原格重新挂买单 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a06_sell_completion_rebuys_original_cell_once_across_restart`、`adapter-binance/tests/e2e.rs::polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` |
| A07 | 人工撤买单后从最低买点向下补，不补回原格 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::{a07_a18_manual_cancel_is_skipped_and_foreign_orders_never_adopted, all_buys_manually_canceled_continue_lower_and_stop_at_grid_bottom}` |
| A08 | 买入扣基础币按净到账乘比例并合法取整 | 已通过（本地模拟） | `grid-core/tests/polling_grid.rs::sell_ratio_and_exact_retained_dust_split`、`adapter-binance/tests/e2e.rs::{polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy, illegal_small_remaining_sell_is_retained_without_overselling_or_releasing_budget}` |
| A09 | 买入扣 BNB 或计价币保留全额基础币与原币费用 | 已通过（本地模拟） | `grid-core/tests/polling_model.rs::raw_third_asset_fee_survives_json_after_order_is_done`、`exchange-api/tests/rest_contract.rs::rest_facts_feed_polling_with_raw_base_and_third_fees_and_complete_pages`、`adapter-binance/tests/rest.rs::my_trades_records_all_fee_assets`、`adapter-binance/tests/e2e.rs::quote_and_bnb_buy_fees_keep_full_base_and_persist_original_asset_amount` |
| A10 | 计划买量乘卖出比例不足最小下单量时拒绝配置 | 已通过（本地模拟） | `grid-core/tests/polling_grid.rs::startup_checks_legal_sell_without_profit_or_fee_estimates`、`grid-app/tests/local_run.rs::static_grid_failure_does_not_persist_or_trade` |
| A11 | 卖单超时且卖一更低时撤旧并按剩余量重挂 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a11_a12_cancel_only_then_replace_next_cycle_without_multiplying_ratio_again`、`grid-runtime/tests/polling_listing_time.rs::accepted_sell_waits_full_interval_from_actual_confirmation_in_current_process`、`adapter-binance/tests/e2e.rs::polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` |
| A12 | 卖单未超时或卖一同价/更高时保留原单不撤改 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a11_a12_cancel_only_then_replace_next_cycle_without_multiplying_ratio_again`、`grid-runtime/tests/polling_listing_time.rs::accepted_sell_waits_full_interval_from_actual_confirmation_in_current_process`、`adapter-binance/tests/e2e.rs::polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` |
| A13 | 下单响应未知时沿原 ID 核实与同 ID 重试边界 | **部分通过（保守处置；自动同 ID 重试未启用）** | `adapter-binance/tests/rest.rs::{mutation_timeouts_are_unknown_without_sdk_retry, mutation_transport_failures_preserve_unknown_and_read_failures_are_unavailable, submit_rejections_and_unknown_results_are_not_confused}`、`grid-runtime/tests/polling_restart.rs::{post_timeout_is_persisted_unknown_and_never_clears_intent, repeated_not_found_keeps_original_unknown_until_a_later_found_fact, saved_before_send_restart_finds_orders_or_retains_original_prepared_without_resending}`、`adapter-binance/tests/e2e.rs::{unknown_request_not_found_preserves_id_parameters_budget_until_later_found_while_stopping, truncated_or_malformed_success_response_stays_unknown_then_stop_queries_original_before_cancel}`（说明：已验证未知请求沿原 ID 查证、NotFound 保留参数与预算不盲发、Found 后认领；连续多轮 NotFound 后自动同 ID 重试未启用，仍保留原 ID 与人工核实边界） |
| A14 | 停机重启保留活动买单与事实，遗留卖出交人工处理 | 已通过（本地模拟） | `grid-runtime/tests/restart_policy.rs`（全部 9 项）、`grid-runtime/tests/polling_restart.rs::{ordinary_restart_retains_valid_old_buys_sells_batches_and_fixed_grid, downtime_terminal_orders_leave_old_successors_manual_across_restarts, multiple_downtime_terminal_buys_only_submit_total_buy_deficit_after_all_queries}`、`adapter-binance/tests/e2e.rs::{saved_place_and_successor_receipts_survive_restart_without_duplicate_posts, cancellation_at_query_prepared_and_accepted_http_boundaries_reopens_same_file_without_recovery_api, all_1005_trades_reach_disk_and_restarted_missing_fee_keeps_old_sell_manual}`、`grid-app/tests/control.rs::{signal_shutdown_interrupts_sleep_without_setting_stopped_or_cancelling_orders, signal_shutdown_mid_run_once_lets_current_save_finish_cleanly_without_reopen_barrier}`、`grid-app/tests/cli.rs::cli_run_sigterm_exits_cleanly_preserving_open_orders_and_unstopped_state` |
| A15 | 策略停止撤单确认终结并跨重启保持停止 | 已通过（本地模拟） | `grid-runtime/tests/polling_stop.rs`（全部 12 项）、`adapter-binance/tests/e2e.rs::stopping_cancel_fill_race_waits_for_next_http_trade_query_and_never_places_successor`、`grid-app/tests/local_run.rs::stopped_strategy_is_retained_and_never_implicitly_resumed`、`grid-app/tests/control.rs::{control_stop_persists_intent_wakes_loop_and_cancels_orders_with_0600_socket, stop_cli_when_runtime_not_running_fails_without_spawning_coordinator_or_mutating_state}`、`grid-app/tests/cli.rs::{cli_run_and_strategy_stop_cancels_orders_and_cleans_socket, run_reopens_stopped_account_with_zero_http_and_preserves_stopped_state}` |
| A16 | 多交易对与多账户顺序轮询、失败隔离 | 已通过（本地模拟） | `grid-runtime/tests/polling_cycle.rs::timeout_isolated_and_not_due_pair_does_not_sleep_before_other_pair`、`grid-runtime/tests/polling_stop.rs::query_error_keeps_stopping_and_other_pair_still_places_orders`、`grid-runtime/tests/polling_defer.rs::other_strategy_continues_polling_while_one_is_deferred`、`adapter-binance/tests/e2e.rs::one_pair_timeout_rate_limit_or_insufficient_balance_does_not_block_other_symbol`、`grid-app/tests/application.rs::{failed_account_stays_blocked_while_other_account_continues, query_failure_is_reported_without_blocking_other_accounts_or_implicit_trades}`、`grid-app/tests/runner.rs::loop_skips_blocked_account_while_serving_healthy_account_and_exits_when_all_blocked` |
| A17 | 达到策略预算上限时拒绝买单但继续合法卖单 | 已通过（本地模拟） | `grid-core/tests/polling_grid.rs::budget_counts_full_order_or_whole_batch_once_and_never_net_cost`、`grid-core/tests/polling_plan.rs::a17_a19_budget_and_out_of_range_block_only_buys`、`adapter-binance/tests/e2e.rs::polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` |
| A18 | 同交易对手工订单不接管、不撤改、不计入买单数 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a07_a18_manual_cancel_is_skipped_and_foreign_orders_never_adopted`、`exchange-api/tests/rest_contract.rs::object_safe_open_orders_preserves_manual_orders_and_query_failure_is_not_absence`、`grid-runtime/tests/polling_cycle.rs::manual_orders_ignored_but_same_prefix_orphan_blocks_pair`、`adapter-binance/tests/rest.rs::open_orders_retains_manual_orders_and_precise_symbol_specific_facts`、`adapter-binance/tests/e2e.rs::manual_order_is_ignored_and_never_canceled_by_strategy_stop` |
| A19 | 买一超出网格区间时暂停新增买入并继续闭环卖单 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a17_a19_budget_and_out_of_range_block_only_buys`、`grid-runtime/tests/polling_cycle.rs::out_of_range_book_pauses_buys`、`adapter-binance/tests/e2e.rs::out_of_range_bid_blocks_buys_but_continues_batch_sell_and_later_original_rebuy` |
| A20 | 源码、配置、状态、错误、Debug 与双路日志凭证脱敏 | 已通过（本地模拟） | `adapter-binance/tests/skeleton.rs::credentials_are_redacted_in_debug`、`adapter-binance/tests/rest.rs::{error_text_never_leaks_credentials, large_retry_after_and_untrusted_error_text_remain_structured_and_redacted}`、`grid-app/tests/config.rs::{debug_and_environment_errors_do_not_reveal_config_or_reference_values, rejects_endpoint_auth_query_fragment_and_non_http_schemes_without_echo}`、`grid-app/tests/cli.rs::{parser_errors_and_missing_environment_are_sanitized, run_errors_never_disclose_credentials_env_names_or_config_paths, run_exits_idle_when_all_strategies_disabled_and_redacts_env_credentials, run_rejects_locked_state_root_without_leaking_paths_or_credentials}`、`grid-app/tests/logging.rs::dual_sink_business_logs_cover_orders_fills_batches_reprice_unknown_and_redaction`、`grid-app/tests/status.rs::business_and_display_identity_corruption_are_rejected_without_leaking_payloads`、`grid-app/src/application.rs::tests::{fatal_error_categories_discard_raw_details, report_debug_never_formats_nested_private_adapter_errors}`；`crates/*/src/` 生产代码静态扫描零真实端点/凭证字面量 |
| A21 | 状态文件损坏、符号链接、旧目录或不兼容配置禁止交易 | 已通过（本地模拟） | `grid-store/tests/state_file.rs::{unknown_version_wrong_account_and_incomplete_or_corrupt_json_are_rejected, symlink_or_shared_state_files_are_rejected_without_modifying_target, legacy_nonempty_account_directory_and_unconfirmed_tmp_are_not_initialized}`、`grid-store/tests/read_committed_state.rs::{invalid_committed_states_are_rejected_without_changing_files_or_exposing_payloads, legacy_account_directories_are_rejected_even_when_committed_state_exists, unsafe_permissions_are_rejected_without_being_repaired}`、`grid-runtime/tests/polling_restart.rs::{restart_rejects_semantically_corrupt_state_and_releases_its_locks, restart_rejects_buy_fills_exceeding_original_order_before_trading, corrupted_batch_source_is_not_allowed_to_fund_a_sell}`、`grid-app/tests/local_run.rs::{missing_or_corrupt_existing_state_never_becomes_new, incompatible_saved_account_is_rejected_before_first_http, leftovers_are_rejected_before_http_even_when_disabled}`、`grid-app/tests/status.rs::{missing_empty_corrupt_legacy_or_later_bad_accounts_fail_without_partial_output, corrupt_unknown_field_wrong_mode_or_symlink_status_meta_fails_unavailable}` |
| A22 | 单轮唯一盘口快照、第二段不重查，变化由 maker 拒单下轮重算 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a22_actions_are_fixed_to_the_single_snapshot_and_tick_ceiling`、`grid-runtime/tests/polling_cycle.rs::collects_before_planning_uses_one_book_and_never_submits_or_installs_intents`、`grid-runtime/tests/polling_restart.rs::maker_rejection_not_retried_in_same_round_next_round_buy_keeps_grid_price`、`adapter-binance/tests/e2e.rs::{sell_book_move_after_query_rejects_frozen_price_then_next_cycle_reprices_same_batch_target, venue_rejects_invalid_parameters_and_post_query_book_move_stays_maker_only}` |
| A23 | 同轮多买单成交统一计算一次缺口并一次性提交 | 已通过（本地模拟） | `grid-core/tests/polling_plan.rs::a04_a05_a23_all_fills_are_merged_before_one_deficit_calculation`、`grid-runtime/tests/polling_cycle.rs::missing_orders_and_all_fill_pages_resolve_before_one_total_deficit`、`grid-runtime/tests/polling_restart.rs::multiple_downtime_terminal_buys_only_submit_total_buy_deficit_after_all_queries`、`adapter-binance/tests/e2e.rs::multiple_terminal_buys_fill_the_shared_deficit_once_per_cycle` |

### 关键独立场景复核（全部基于新 REST 路径）

| 独立场景 | 验证测试（`crates/adapter-binance/tests/e2e.rs`） | 实际结果 |
| --- | --- | --- |
| 200 响应截断后保留未知，随后策略停止先沿原 ID 查询确认 | `truncated_or_malformed_success_response_stays_unknown_then_stop_queries_original_before_cancel` | 通过 |
| 同轮多买单成交合并后只计算一次缺口、统一补单 | `multiple_terminal_buys_fill_the_shared_deficit_once_per_cycle` | 通过 |
| 净到账或部分成交后剩余可卖量不足合法步长时不超卖、不释放批次预算 | `illegal_small_remaining_sell_is_retained_without_overselling_or_releasing_budget` | 通过 |
| 超过 1000 笔成交（1005 fills）双页分页与全部成交落盘 | `all_1005_trades_reach_disk_and_restarted_missing_fee_keeps_old_sell_manual` | 通过 |
| 缺费用阻断后继，费用补齐后同进程建唯一卖单 / 重启后遗留卖出交人工 | `missing_fee_blocks_successor_then_same_process_next_cycle_creates_single_sell`（新增）与 `all_1005_trades_reach_disk_and_restarted_missing_fee_keeps_old_sell_manual` | 通过 |
| 买入与卖出产生的原始 BNB 费用资产名与数量落盘 | `quote_and_bnb_buy_fees_keep_full_base_and_persist_original_asset_amount`、`polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` | 通过 |
| 整批完全卖出后一次性释放全额占用预算并仅原格返买一次 | `polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy` | 通过 |
| 原子意图/回执/后继保存故障阻断发送、重开保留上一完整状态 | `atomic_intent_save_failure_sends_nothing_and_reopen_uses_previous_file`、`receipt_save_failure_blocks_later_pair_requests_and_reopen_claims_original_sdk_order`、`failure_before_successor_save_requeries_facts_and_leaves_old_sell_for_manual_handling` | 通过 |

### 最终全仓验证命令与观察结果

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p adapter-binance --test e2e --locked` | 退出码 0；`20 passed / 0 failed`（含新增同进程缺费用补齐回归） |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `cargo test --workspace --locked` | 最终无过滤全仓运行退出码 0；`360 passed / 0 failed / 0 ignored`（注：此前并发编译负荷下的首次全仓运行中，`grid-app/tests/cli.rs` 两项子进程 5s 轮询测试曾超时失败；单跑 `cli` 2.99s `10 passed / 0 failed` 及最终全仓重跑 `360 passed / 0 failed` 均通过） |
| `crates/*/src/` 静态凭证/生产端点扫描 | 0 命中 |
| `git diff --check` / `git diff --cached --check` | 退出码 0 |

未验证边界与授权说明：本验收完成仅证明本地软件契约与模拟 HTTP 闭环通过，**不授予真实 Binance 账户访问、Testnet 访问、实盘下单、部署、推送、PR 或合并权限**；A13 自动同 ID 重试仍未启用、只读查询超限不跨轮续传、SDK 响应体截断可能丢失 `Retry-After`，且无物理断电、真实网络抖动或远端 CI 检查实验证据。

### 阶段 3 最终复核修复（2026-12-21）

针对阶段 3 复核发现的 4 项 Medium 与 2 项 Low 问题完成收敛修复并补充回归验证（`Cargo.lock` 保持零变更）：

1. **启动顺序延后（`grid-app/src/runner.rs`）**：将 `ControlServer::bind_async`、`BusinessLogger::open` 与 `StatusMetaStore::load_or_empty` 移至 `Application::from_startup` 成功之后，避免预检/初始化失败残留 `logs/grid.log` 或引导期提前暴露不可接收请求的 socket；新增 `tests/control.rs::bootstrap_failure_never_binds_control_socket_or_creates_logs`。
2. **控制停止写盘失败可观测（`grid-app/src/{runner,logging}.rs`）**：`control.sock` 停止遇到 `AccountRunError::Store` / `ReopenRequired` 时同步调用 `StatusMetaStore::record_account_error` 并刷盘 `status.json`；新增 `tests/control.rs::control_stop_store_failure_records_account_error_in_status_meta`。
3. **动作限频延后错误码与查询时间语义（`grid-runtime/src/executor.rs`、`grid-app/src/{application,logging}.rs`）**：新增 `LastErrorCode::ActionLocalDeferred`（`action_local_deferred`）区分动作级与查询级延后，并通过 `PassSnapshot` 的 `was_deferred` 保证纯延后动作恢复轮（零新查询）不覆盖真实 `last_query_at`；扩展 `tests/logging.rs::deferred_rate_limit_action_is_logged_with_local_reason`。
4. **多账户限频引导防连坐（`grid-app/src/application.rs`）**：`prime_rate_limits` 跳过已阻断账户并顺序尝试活跃账户直到 `limiter.is_initialized()` 为真；新增 `tests/application.rs::prime_rate_limits_falls_through_failing_first_account_to_healthy_second_account`。
5. **控制 socket 绑定权限竞态与阻塞 IO（`grid-app/src/control.rs`）**：在 `<data_dir>/.cs.tmp`（`0700`）内完成 bind 与 `0600` 权限设置后再原子 `rename` 至 `control.sock`，通过 `spawn_blocking` 提供 `bind_async`/`close` 并保留 `Drop` 兜底。
6. **子进程 CLI 测试高负载等待加固（`grid-app/tests/cli.rs`）**：两项 `cli_run_*` 子进程测试 `wait_until` 护栏调整为 `15_000` ms 并附带脱敏状态诊断。

| 复核后最终命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-app --test control --test logging --test application --test cli --locked` | 退出码 0；`30 passed / 0 failed`（含全部新增回归与 macOS socket rename 实测） |
| `cargo fmt --all -- --check` | 退出码 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0 |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `cargo test --workspace --locked` | 退出码 0；`363 passed / 0 failed / 0 ignored` |

---

## 旧版历史记录（2026-12-02）

> 以下保留 `feat/phase3-binance-adapter` 分支旧版实施时的实际命令与结果。[第三阶段设计补遗](superpowers/specs/2026-12-02-phase3-binance-adapter-design.md)为当时依据；新版以文首需求 1.0 文档为准。旧条款编号、阶段编号、WS、费用结算和公共接口说明只描述当时基线，不代表当前契约。本记录不表示已连接真实账户、已使用 Testnet、已实盘下单或已部署。

## 1. 本轮对象

- 新增 `adapter-binance` crate：官方 `binance-sdk = "=80.1.0"`（`default-features = false`，`spot` + `rustls-tls`）、协议映射、本地 HTTP/WS 模拟端点测试。
- `exchange-api`：增量增加可后台写入的共享有界事件流（`AdapterEventStream::shared` / `AdapterEventSender`），trait 方法签名不变。
- `grid-core`：`FillObservation.fee` 改为 `Option<ActualFee>`；`CellBuy.base_fee_qty` 记录扣基础币的买入手续费；卖出来源按净到账。
- `grid-runtime`：`TaskRunner` 启用 IO/时间驱动；成交按扣费资产如实入账，费用缺失的份额保持待结算。
- 需求 §3.5.1 按用户 2026-12-02 决定修订：第三币费用只记录、不估值、不阻塞；盈亏与估值以交易所数据为准。

## 2. 实际验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo test --workspace --locked` | 退出码 0；361 passed / 0 failed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件空白检查 | `git diff --no-index --check /dev/null <文件>` 逐个检查，均无空白问题 |

`Cargo.lock` 已锁定 SDK 及其传递依赖；workspace 从四个 crate 增至五个，锁文件包数由 66 增至约 315（含 dev-dependency）。`tokio` 由 1.53.1 解析为 1.54.1，本仓库各 crate 的 feature 声明不变。

## 3. 测试清单与证据分层

| 测试文件（crates/ 下） | 数量 | 证据类型 |
| --- | --- | --- |
| `adapter-binance/tests/skeleton.rs` | 4 | 显式端点、凭证脱敏、能力声明 |
| `adapter-binance/tests/mapping.rs` | 7 | 标识、订单状态、扣费资产、错误分类 fixture |
| `adapter-binance/tests/rules.rs` | 4 | `exchangeInfo` 过滤器映射与本地校验 |
| `adapter-binance/tests/rest.rs` | 11 | 本地 HTTP 模拟端点的 REST 行为 |
| `adapter-binance/tests/streams.rs` | 6 | 事件映射、健康门控、本地 WS 模拟端点 |
| `adapter-binance/tests/e2e.rs` | 2 | Binance Adapter + 本地模拟交易所 + `grid-runtime` 端到端闭环 |
| `exchange-api/tests/shared_stream.rs` | 3 | 共享有界事件流与溢出不健康标记 |
| `grid-runtime/tests/phase3_fees.rs` | 3 | 净到账、第三币费用不阻塞、恢复结算 |
| `grid-runtime/tests/recovery_gate_regressions.rs` 等既有回归 | — | 既有 321 项行为不回归（按实际输出计入 361） |

### 映射表 G1–G17 的证据

| 契约 | 回归证据 |
| --- | --- |
| G1 标识 | `identifiers_are_mapped_both_ways`、`place_maker_uses_native_limit_maker_and_decimal_strings` |
| G2 客户端订单 ID | `client_order_id_is_conservatively_validated`、`invalid_client_order_id_is_rejected_without_sending` |
| G3 下单 | `place_maker_uses_native_limit_maker_and_decimal_strings`（断言 `type=LIMIT_MAKER`、`Decimal` 字符串、不经 `f64`） |
| G4 明确拒单 | `submit_rejections_and_unknown_results_are_not_confused`、`numeric_error_codes_are_classified_before_message_text` |
| G5 结果未知 | 同上（503 → `OutcomeUnknown`）；`cancel_confirms_only_terminal_responses` |
| G6 限频/时间窗 | `rate_limit_is_surfaced_as_structured_error`；`-1021` 分类由 `matching_engine_rejects_use_only_documented_fixed_text` 旁证 |
| G7–G8 查单 | `query_order_found_not_found_and_unknown_status` |
| G9 撤单 | `cancel_confirms_only_terminal_responses`、`sdk_auto_retry_is_disabled_for_get_and_delete` |
| G10 成交明细 | `my_trades_records_all_fee_assets_and_filters_other_orders`、`missing_fee_is_reported_as_none_not_zero` |
| G11 静态规则 | `exchange_info_filters_map_to_domain_rules`、`unsupported_symbols_are_rejected_before_startup` |
| G12 动态校验 | `local_validation_checks_steps_bounds_and_notional`、`local_maker_precheck_is_advisory_and_uses_received_book` |
| G13 余额 | `balances_commission_and_book_are_mapped_with_injected_time` |
| G14 费率 | 同上（standard + tax 保守费率） |
| G15 盘口 | 同上（`received_at` 为注入时钟） |
| G16 私有流 | `execution_report_produces_order_and_fill_with_real_fee_asset`、`local_ws_mock_drives_logon_subscribe_and_event_delivery`、`failed_private_connection_reports_unhealthy` |
| G17 账户级事件 | `account_balance_termination_and_foreign_symbol`（按订阅交易对过滤，不做策略归属） |

## 4. 端到端与故障场景证据

- `end_to_end_buy_sell_settlement_over_local_mock_exchange`：买单 POST → 成交扣 BTC → 净到账 0.0999 作为卖单来源 → 卖单 POST 断言 `quantity=0.0999` 且 `type=LIMIT_MAKER` → 恢复查单（按真实客户端 ID）→ 卖单成交扣 USDT → 结算关闭。脚本化响应全部来自本地 HTTP/WS 模拟端点。
- `maker_rejection_and_unknown_result_are_not_confused`：A35 明确 maker 拒单不降级为 taker；A14 结果未知不换 ID 重发，按原客户端 ID 查单。
- `local_ws_mock_drives_logon_subscribe_and_event_delivery`：SDK `session.logon` → `userDataStream.subscribe.signature` 成功后才报 `Health{connected:true}`；断连/失败报不健康。
- `q7_sell_fill_without_recovered_fee_blocks_release`（既有回归，本轮调整断言）：费用缺失时份额保持待结算、不放行。
- 重启恢复、停止撤单与成交并发、多策略隔离等场景沿用第二阶段 `crash_windows.rs` / `recovery_gate_regressions.rs` 的既有证据；本轮未用 Binance Adapter 重跑这些场景，见 §6 边界。

## 5. 契约 H 的证据

- `buy_fee_in_base_uses_net_received_quantity_as_source`：买入成交毛量 0.100、扣 BTC 0.0001，轮次 `batch_qty = 0.0999`。
- `quote_and_third_asset_fees_do_not_change_received_base`：扣 USDT / BNB 时基础币到账不变。
- `recovery_settles_third_asset_fee_without_valuation`：扣 BNB 的卖单份额照常结算、不做本地估值。
- `recovery_gate_regressions.rs` 中费用缺失场景：不放行。

## 6. 未验证边界与生产边界

- **真实账户、Testnet、实盘下单/撤改单、部署、启停服务、生产凭证与生产配置修改均未授权、未执行**。实现交易能力、通过测试或本地模拟端点运行不替代授权。
- SDK 接入验收只对本地 HTTP/WS 模拟端点完成；未连接 Binance 生产或 Testnet 端点，未核验真实签名响应、私有流事件覆盖、24 小时连接续期与限频行为。
- 进程级崩溃、断电、磁盘故障、跨平台 TLS/锁语义未做实验；本轮崩溃证据沿用第二阶段文件 IO 场景。
- `newClientOrderId` 的官方字符集与 36 字符上限出处未在官方页面核验到，`client_order_id_valid` 为保守校验（补遗 §2 标 `Unverified`；官方说明只确认「在未成交订单中唯一」）。
- SDK 重连后是否自动恢复用户数据订阅未验证；实现禁用 `auto_session_relogon`，断开后必须重新订阅成功才报健康。
- `PERCENT_PRICE` 族过滤器不在本地评估，依赖交易所原生 `LIMIT_MAKER` 与拒单反馈。
- 账户级共享余额协调未实现；按用户确认的方案 A，`strategy_budget` 是每策略上限，多策略合计可能超过账户实际可用余额，真实场景下由交易所以余额不足明确拒单。
- 第三币费用不折算到计价币，净盈亏不含该金额；按用户 2026-12-02 决定，以交易所数据为准。
- 费用缺失的**买入**成交按毛量记账（核心不猜测净额）；恢复路径下费用缺失份额不结算、不放行。运行事件循环中该情形仍需阶段 4 入口把关。
- 公共接口变更：`FillObservation.fee` 改为 `Option<ActualFee>`、`CellBuy` 增加带 `#[serde(default)]` 的 `base_fee_qty`。旧阶段 2 快照缺字段按 0 处理；阶段 3 无迁移工具，`schema_version` 未知版本仍拒绝写入、不自动迁移或跳过。
- 阶段 4 内容（TOML/CLI、控制 socket、状态视图、日志轮转、退出信号、真实请求退避计时执行、运行事件循环中的归属过滤）未实现。

## 7. 与计划/设计的偏差

| 项 | 说明 |
| --- | --- |
| REST 调用方式 | 通过 SDK 的 `RestApi::send_request` / `send_signed_request`（SDK 负责签名、时间戳、超时与结构化错误），响应按本项目最小模型反序列化；未逐端点调用 SDK 生成的参数结构体 |
| `QueryFillDetails` 缺交易所订单 ID | 标准 `FillKey` 不带 `exchange_order_id`，Adapter 在 `myTrades` 前先按客户端 ID 查单换取订单 ID；不改 `exchange-api` 公共接口 |
| WS 回调编排 | SDK `on_message` 会阻塞调用线程，Adapter 为每条流起一个线程；`auto_session_relogon(false)`，健康只在 logon 与订阅都成功后上报 |
| 需求 §3.5.1 | 按用户决定把「第三币费用另行估值」改为「只记录、不估值」，已同步修改需求文档 |
| 验证方式 | 交付前用 `adapter-binance/tests/e2e.rs` 作为独立端到端探针（不进入生产代码、按验收场景写），未按实现内部形状写断言 |

## 8. Git / PR 状态

Task 1–7 均以本地提交位于 `feat/phase3-binance-adapter`；阶段 3 设计补遗（已批准）、实施计划与验收记录已纳入版本控制。无 push、无 PR、无合并、无部署。合并须按 AGENTS.md §7 单独授权并满足目标仓库检查。
