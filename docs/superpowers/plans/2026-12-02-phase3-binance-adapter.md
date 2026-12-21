# 第三阶段：Binance REST 接入、运行入口与整体验收实施计划

> **For agentic workers:** 使用 `superpowers:executing-plans` 按任务执行。任务状态与下一步统一维护在[开发规划](../../development-plan.md)；本文件只保留实施步骤与验收要求，提交与其他操作遵守会话授权。

**Goal:** 把现有 Binance REST 封装接入新版主循环，完成配置、运行、停止、只读状态和日志，并以本地 HTTP 模拟覆盖 A01–A23。

**Architecture:** 继续隔离 SDK 与领域逻辑，复用阶段 1 的纯规划和阶段 2 的单状态文件主循环。运行入口只负责组合；先读状态后查交易所，动作先保存再发送；删除旧事件、私有流和结算路径，最终只有一种运行语义。

**Tech Stack:** Rust 2024 / MSRV 1.89、现有 `binance-sdk = "=80.1.0"`（`default-features=false`，`spot`、`rustls-tls`）、Serde/JSON、Tokio；配置采用 TOML，CLI/日志库按实际需要加入且验证 MSRV。本地 HTTP mock 沿用现有测试支持。

---

## 1. 依据与阶段重置

- 本版日期：2026-12-02，替代本文件旧任务清单；旧 WS/健康/费用结算任务状态不沿用。
- 真源：[需求 1.0](../specs/2026-11-30-spot-grid-requirements.md)、[技术设计 1.0](../specs/2026-11-30-spot-grid-technical-design.md)。
- 前置：[阶段 1](2026-11-30-phase1-core-and-adapter.md)和[阶段 2](2026-12-01-phase2-reliable-runtime.md)对应任务通过验证。
- 现有 `adapter-binance` 是可复用但需修正的旧实现，不能把 [旧阶段 3 验证记录](../../phase3-validation.md)或旧设计补遗的已批准/已完成标记当作本版验收。
- 本阶段吸收旧计划“阶段 4 运行入口”的必要内容，不再另建一份阶段 4 计划。新增功能只围绕需求 1.0，不恢复 WebSocket、控制协议事件去重、利润结算或独立恢复。
- 只使用本地模拟 HTTP、虚构凭证；不会访问 Testnet、生产账户或执行实盘交易、部署。

## 2. 文件职责

| 路径 | 处理 |
| --- | --- |
| `crates/adapter-binance/src/{config,lib,rest,rules,mapping,models,transport,error}.rs` | 保留 SDK REST，补挂单接口、规则、未知结果、分页和显式超时 |
| `crates/adapter-binance/tests/{rest,rules,mapping,e2e,skeleton}.rs`、`tests/support/mock_http.rs` | 验证真实 SDK 对本地 HTTP 的行为，mock 检查订单合法性和完整请求次序 |
| `crates/adapter-binance/src/streams.rs`、`tests/streams.rs`、`tests/support/mock_ws.rs` | 最终切换后删除，不继续修复 WS 私有流方案 |
| `crates/grid-app/Cargo.toml`、`src/{main,config,cli,logging,view,control}.rs` | 实施时创建：配置、组合、只读状态、停止命令和日志；不复制策略算法 |
| `crates/grid-app/tests/{config,cli,status,local_run}.rs` | 实施时创建：本地配置、命令与 HTTP 轮询验收 |
| 根 `Cargo.toml`、`Cargo.lock`、各 crate `Cargo.toml` | 注册有实际内容的应用 crate，按需加入配置/CLI/日志依赖，清理直接 WS 测试依赖，不顺带升级 SDK |
| `docs/phase1-validation.md`、`docs/phase2-validation.md`、`docs/phase3-validation.md`、`AGENTS.md` | 验证记录保存新旧依据边界和实际执行证据；AGENTS 仅维护稳定规则、工程边界及文档索引，进度统一更新开发规划 |

## 3. 执行约定

行为任务先失败验证、再最小实现、聚焦验证和自审。每个任务列出的命令为验证要求，实际结果见对应验证记录。新增依赖首次更新 lock 后检查差异；随后全部 Cargo 验证使用 `--locked`。

### Task 1：REST 配置与 Binance 规则/挂单接口

**Files:** `crates/adapter-binance/src/{config,lib,rest,models,rules}.rs`、`tests/{skeleton,rules,rest}.rs`。

- 配置只要求显式 REST 端点、账户、注入凭证和时钟；移除强制要求 WS URL 的构造校验。SDK 保持精确版本、现有 TLS 选择，REST 请求配置超时，交易自动重试关闭。
- 实现 `GET /api/v3/openOrders` 按交易对读取完整活动订单；标准快照含原数量、已成交量、方向、实际价格、client ID 和交易所 ID，运行时负责策略归属。
- 修正 `exchangeInfo` 当前现货权限字段、价格/数量/名义额过滤器；未知/禁用但无法安全表达的必要规则明确返回不支持，不能假装全部合法。
- 价格、数量、成交金额和费用全程字符串/Decimal；明确 `PENDING_CANCEL` 不是最终取消。响应未知状态返回查询错误，不猜测终态或把缺少字段填成已确认零成交。
- 测试 `permissions=[]` 且 `permissionSets=[["SPOT"]]` 的正常规则、不同交易对快照映射、含手工单的挂单列表、LOT_SIZE/NOTIONAL 拒单；mock 必须拒绝 `step=0.001` 时的 `qty=0.0999` 请求。
- 执行 `cargo test -p adapter-binance --test skeleton --test rules --test rest --locked`。

**建议提交主题：** `refactor(binance): expose rest polling rules and open orders`。提交按会话授权执行。

### Task 2：提交三态、费用事实与完整分页

**Files:** `crates/adapter-binance/src/{transport,mapping,rest,models}.rs`、`tests/{mapping,rest}.rs`、`tests/support/mock_http.rs`。

- 区分发送前参数拒绝、交易所明确拒绝、发送后结果未知；对 POST/DELETE 的超时、连接中断、200 截断体或无法解析成功体返回 `OutcomeUnknown`，只读失败返回 `Unavailable`。
- 关闭 SDK GET/DELETE 默认重试，调用次数由 mock 记录；交易请求一次只到达一次，下一轮业务重试由运行时决定。429/418 的退避指示脱敏后上报。
- 查单始终可用原 client ID，NotFound 与查询失败分开。取消回执仍须核实剩余量和最终状态，不能因请求已发就重挂卖单。
- 为 `myTrades` 核实当前可用的 orderId/fromId 参数组合，首请求从覆盖完整订单的起点开始，持续分页直到完整。大于 1000 笔的样例需累计全部数量和费用；禁止拿最近 1000 笔当完整历史。
- 每笔成交原始费用为可缺失事实，包含基础币/quote/第三币资产及数量；买卖手续费都保存但不估值、不结算利润。缺字段不能填零，异常负数/溢出/订单错配返回错误。
- 验证 `LIMIT_MAKER` 无 `timeInForce` 降级、Decimal 精度、原 ID 不改写、200 坏响应后停止仍保留订单身份、分页完整、BNB 原币事实保存，以及 SDK 错误/Debug/日志不泄露密钥和签名。
- 执行 `cargo test -p adapter-binance --test mapping --test rest --locked`；阶段 2 Task 4 的同 ID 重试协议结论在本地 HTTP 上验证，不能用无条件成功 mock 代替证据。

**建议提交主题：** `fix(binance): preserve unknown results and complete raw trade facts`。

### Task 3：真实 SDK 与新主循环的本地闭环

**Files:** `crates/adapter-binance/tests/e2e.rs`、`tests/support/mock_http.rs`；按场景修正 `crates/grid-runtime/src/{poller,executor}.rs`。

- 由 mock HTTP 自身维护活动订单、部分成交、撤单及成交列表；订单参数违反规则即拒绝。测试通过 SDK 和新主循环驱动状态，不能手工安排“先 Fill 后 Filled”绕过真实查询顺序。
- 运行买入 → 完整明细 → 扣基础币 → 比例卖量取整 → 多次部分成交/撤改 → 剩余计划卖量完成 → 整批释放预算 → 唯一原格返买。另跑 BNB 和 quote 手续费，重读 state.json 仍能找到原始币种和金额。
- 覆盖断在准备前、准备后、POST 后、回执保存前和后继动作保存前的崩溃；重开同一文件并执行相同 poll 入口，不额外调用恢复专用方法。
- 覆盖 maker 拒单、提交后盘口变化、停止中的未知请求、多个交易对其一超时/限频/余额不足、人工单、买一越界和不足合法量的残余。
- 记录每交易对一轮只有一次 book 请求，所有查询先于交易提交，追价替换严格在下一轮核实后出现，多买单成交缺口只算一次。
- 执行 `cargo test -p adapter-binance --test e2e --locked`、`cargo test -p grid-runtime --locked`；必要本地端口权限不足如实申请，不能改连生产验证。

**建议提交主题：** `test(runtime): verify polling cycles with binance http fixtures`。

### Task 4：运行入口与启动配置

**Files:** `Cargo.toml`、`Cargo.lock`、`crates/grid-app/Cargo.toml`、`src/{main,config,cli}.rs`、`tests/{config,cli,local_run}.rs`（应用 crate 文件均实施时创建）。

- 创建有实际功能的 `grid` 二进制，注册新主循环、JSON store 和 REST Adapter；只启动一份可变状态所有者，普通运行和重启走相同入口。
- TOML 严格解析需求 §3 参数和身份，未知字段、重复/重叠策略前缀、账户引用错误、非法比例/范围及缺预算拒绝启动；`poll_interval_ms=3000`、`reprice_wait_ms=60000` 只采用需求明确值，不增加隐式资金阈值。
- 凭证只从环境变量或批准机制读取，`config check` 仅本地校验不发网络/交易请求；启动读取一次，不热加载。未启用实例有已知订单时不能靠禁用配置遗忘状态。
- 保存已有固定价格表；发现业务配置与状态不兼容时明确拒绝静默替换，不能把旧利润比例当作新 `sell_ratio`，不能重排有效旧挂单。重启保留首次核实仍活动的买单，只按原最低点规则补缺口；遗留卖单、待卖和待返买闭环交人工处理，不自动撤改或补动作，继续保留事实、格子及预算。显式策略停止仍撤本策略全部挂单。
- 先用重开测试覆盖旧卖单不追价、旧买停机成交不补卖、活动买单后续成交正常及显式停止；启动边界只保存在 runtime 内存，不改 JSON 结构。
- 请求匀速、交易对顺序调度，服从 Binance 当前请求权重和 Retry-After；实现时核验限额，不把 SDK 注释数值直接当固定实盘配置。限频队列只在内存，不增加持久化发送阶段或崩溃恢复协议；本地未发送延后须与实际发送后未知区分。
- 定时循环调用唯一 Application 所有者，时间来自显式注入的同一基准；等待各交易对最早到期时间，不忙轮询，不因漏过多轮而补跑密集请求。真实环境凭证仅在启动时解析一次。
- 限频最小实现分为两个连续切片：先在标准错误增加仅发送前产生的 `LocalDeferred`，执行器以内存保存本轮剩余动作与原盘口，到期先继续该策略动作；延后不记未知或交易所拒单。继续前重做原护栏，盘口过期按既有 `StaleBook` 记录；真实已发送未知不入队列。保存失败/取消的重开屏障继续有效，不新增磁盘字段。
- 再在 Adapter 集中 HTTP 边界使用共享内存多窗口预算：IP 权重/请求数跨账户共享，订单数按账户区分；动态限额来自 `exchangeInfo.rateLimits`，每实际 HTTP 依据已核验路由成本原子准入，包含成交分页和额外查单；成功头只向上校准用量，429/418 更新共享 Retry-After。未就绪只允许串行规则引导，不猜测普通请求限额。准入不 sleep，避免把排队时间计入 HTTP 超时。
- 只读查询遇本地延后终止当前轮，下一次到期重查；保留已发送查询的成本。此最小切片不实现跨轮查询续传；单轮查询成本持续超过窗口可用量的配置可能无法完成，需如实报告该限制，不能标记无限分页/任意低限额适用。
- 聚焦验收先观察失败：延后首笔/后续下单及撤单无 HTTP、无 Unknown 回执；额度恢复续原动作且不重复已执行动作；旧盘口过期不发送；显式停止能阻止队列新单；发送后未知仍查原 ID；另一策略照常轮询；保存失败阻断队列。随后验证共享桶、账户桶隔离、每页扣费、429/418 与动态限额更新不清用量。

- 实施控制前在现有技术设计中澄清 `strategy stop` 如何送到唯一状态所有者，以及进程信号/退出行为；只实现需求的策略停止语义，不恢复旧双退出模式和复杂控制协议。客户端不能直接并发改 state.json。
- 执行 `cargo test -p grid-app --test config --test cli --test local_run --locked`，全部网络测试通过注入的本地端点和虚构凭证运行。

**建议提交主题：** `feat(app): run configured spot grids through one polling loop`。

### Task 5：只读状态、停止命令与日志

**Files:** `crates/grid-app/src/{cli,control,logging,view,main}.rs`、`tests/{status,cli,local_run}.rs`。

- 实现 `grid status` 从原子提交的状态读取，按交易对/价格排列目标价、实际价、方向、数量、状态、未完成批次和未知请求；标记最后查询时间，不冒充实时交易所状态。
- `status` 不初始化状态、不触发查询/恢复/订单请求；状态缺失/损坏报告不可用而不是空订单。输出可先普通文本，终端美化不扩展任务范围。
- `strategy stop` 通过已定的最小控制入口请求主循环持久化停止，区分已请求、停止中和确认完成；只有终态和保存均完成才显示成功。运行进程缺失时不能另起交易协调器替它撤单。
- 同时输出终端与文件业务日志，记录策略、订单、批次、操作、结果与脱敏原因；无原始带签名 URL、认证头或未筛选私有响应。普通日志失败可见，不能抹掉关键状态保存失败。
- 测试 A15、A20、A21：读取状态的交易请求计数为零；停止中不新增订单；密钥/secret/签名不进入状态、日志、错误、Debug 和命令行。
- 执行 `cargo test -p grid-app --test status --test cli --test local_run --locked`。

**建议提交主题：** `feat(app): expose read-only grid status and strategy stop`。

### Task 6：删除旧运行路径与文档对齐

**Files:** `crates/adapter-binance/src/streams.rs`、`crates/exchange-api/src/{adapter,types}.rs`、`crates/grid-core/src/{fees,funds,risk,settlement,strategy}.rs`、`crates/grid-runtime/src/{persist,recovery,coordinator,tasks}.rs`、`crates/grid-store/src/{journal,record,segments,checksum,ledger,snapshot}.rs`；各 `lib.rs`、调用方、对应旧测试和 manifests；`AGENTS.md`、原阶段 2/3 补遗。

- 逐个检查所有调用方并切换新版入口，移除 WS/共享事件流/估费接口和测试 mock_ws；不为 SDK 的传递依赖误称完全没有 WS 依赖，只要求本项目生产路径不使用它。
- 清理旧事件策略、利润份额结算、预估费用、事件日志/快照回放和独立恢复入口；仍有效的金额、规则、锁和安全断言迁入新版测试，取消的规则用需求条款说明后删除对应测试。
- 旧状态文件留在用户磁盘，不能随代码删除、自动迁移或把无法识别的目录当空仓；升级入口对旧格式返回明确错误。
- 在旧阶段 2/3 设计补遗顶部标注“已被需求/设计 1.0 替代，仅作历史参考”，不改写旧批准事实。AGENTS 仅在稳定规则、工程边界或文档链接变化时更新；任务进度统一更新开发规划。
- 执行 `cargo check --workspace --all-targets --locked` 和全套测试确认无悬空旧接口。检查 `src` 导出及生产调用链，不以全仓词语搜索中不存在历史术语作为通过条件。

**建议提交主题：** `refactor(workspace): retire event-driven trading paths`。

### Task 7：A01–A23 整体验收与记录

**Files:** `docs/phase3-validation.md`、`docs/phase1-validation.md`、`docs/phase2-validation.md`（只增加明确的版本分界和本版实际记录）、相关测试。

- 按第 4 节逐项附真实测试路径/名称、执行基线、命令和结果；未实现、未跑、受阻或部分覆盖不能标完成。
- 对关键独立场景再次验证：200 响应截断后停止、同轮多成交、净到账非法步长、>1000 fills、缺费用后补齐、原始 BNB 费用落文件、整批预算释放、原子保存故障。结果必须来自新运行路径。
- 执行 `cargo fmt --all -- --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo build --workspace --locked`、`cargo +1.89.0 check --workspace --all-targets --locked`、`git diff --check`。
- 未解决的业务/协议边界（含未知结果同 ID 重试、无活动买单时最低参照、控制/信号规则）在现有真源文档定稿后才验收相关能力，不能默认填阈值或标完成。

## 4. 验收责任与完成判据

以下映射只登记计划覆盖位置；完成状态见开发规划，实际证据见验证记录。

| 需求场景 | 主要任务和证据 |
| --- | --- |
| A01–A03 | 阶段 1 Task 2/3；本阶段 Task 3/4 的真实规则与启动选格 |
| A04–A07 | 阶段 1 Task 3；本阶段 Task 3 的逐轮买卖及最低数量 |
| A08–A10 | 阶段 1 Task 1/2；本阶段 Task 2/3 的实际费用、比例和合法卖量 |
| A11–A12 | 阶段 1 Task 3、阶段 2 Task 3；本阶段 Task 3 的跨轮撤改单 |
| A13 | 阶段 2 Task 3/4；本阶段 Task 2/3 的未知结果与协议证据 |
| A14–A15 | 阶段 2 Task 5；本阶段 Task 3/5 的持久化重启和停止 |
| A16 | 阶段 2 Task 2、Task 5；本阶段 Task 3/4 的顺序轮询与超时隔离 |
| A17 | 阶段 1 Task 2、阶段 2 Task 3；本阶段 Task 3 的全额批次预算 |
| A18–A19 | 阶段 1 Task 3、阶段 2 Task 2；本阶段 Task 3 的手工单与越界 |
| A20 | 本阶段 Task 2/4/5，检查日志/状态/错误/配置输出和凭证来源 |
| A21 | 阶段 2 Task 1；本阶段 Task 4/5 的错误报告和禁止交易 |
| A22–A23 | 阶段 1 Task 3、阶段 2 Task 2/3；本阶段 Task 3 的请求次序与单轮盘口 |

- 三阶段新任务按真实证据完成，全部 A01–A23 有可复现本地验收。
- 生产只有 REST 轮询路径和账户单 JSON 状态，无旧恢复/事件流依赖。
- 新旧存储安全隔离，无数据删除或隐式迁移。
- 配置/状态/日志不含真实凭证，无真实账户或部署操作。
- 文档索引、计划进度与实际代码一致；远端 CI 若有要求，另行确认，不能用本地测试替代。

本计划结束仅表示本地软件验收完成，不授予生产账户访问、实盘下单、部署或合并权限。
