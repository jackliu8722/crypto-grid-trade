# 第三阶段「Binance 接入」技术设计补遗（已批准 · 6 类契约已锁定）

> **历史参考（已被取代）**：本补遗记录 2026-12-02 旧版 HTTP+WS/私有流/估费方案的批准契约；现行需求 1.0 已切换为 REST-only 架构，当前有效设计以[现货网格技术设计](2026-11-30-spot-grid-technical-design.md)为准，旧 WS/私有流/估费路径已于 2026-12-21 退役。

> **状态**：2026-12-02 用户就契约 E、F、G、I、J 逐项「按推荐批准」；契约 H 按用户同日意见定稿（费用只记录、不估值、不阻塞，买入扣基础币按净到账）并随之批准。补遗由草稿升级为**已批准**，作为阶段 3 实现契约；批准记录与锁定值见 §11。**本文件不代表已接入账户、已安装依赖到仓库、已连接交易所或已获实盘/部署授权。**

## 0. 定位与依据

- 技术设计 §11.3：阶段 3 为「Binance 接入：锁定并验证官方 `binance-sdk`，封装规则、REST、私有流及统一错误；通过本地 HTTP/WS 模拟端点验证精度、maker、重试控制和恢复所需能力」。
- 技术设计 §7.1–§7.3：统一 Adapter 契约、第一版协议选择、SDK 封装与接入验收 6 条。
- 第二阶段补遗 D4：`binance-sdk` 版本与 feature 明确留阶段 3 设计，阶段 2 未固化。
- 第二阶段验收记录 §6/§12 登记的输入：未接 `binance-sdk`、真实 HTTP/WS、私有流与真实凭证；账户级共享余额协调未实现。

| 项 | 依据 |
| --- | --- |
| 业务规则（不改动） | [现货网格需求](2026-11-30-spot-grid-requirements.md) §3.5.1 费用、§5.2 异常重启、§6.2 Adapter 能力契约、§10 配置与操作边界、§11 验收场景 |
| 协议与 SDK 选择 | [现货网格技术设计](2026-11-30-spot-grid-technical-design.md) §7 |
| 现有契约 | [第二阶段设计补遗](2026-12-01-phase2-reliable-runtime-design.md)（B4 私有流、D3 退避计时、D4 不固化清单）；[第二阶段验收记录](../../phase2-validation.md) |
| 实施计划 | [第三阶段实施计划](../plans/2026-12-02-phase3-binance-adapter.md) |
| 授权边界 | [AGENTS.md](../../../AGENTS.md) §3；实盘、Testnet 账户、部署均需对应操作明确授权 |

**范围**：新增 `adapter-binance` crate，把 `exchange-api::ExchangeAdapter` 契约接到 Binance 现货协议；用本地 HTTP/WS 模拟端点验证。阶段 4（TOML/CLI、控制 socket、状态视图、日志轮转、退出信号、真实请求退避计时执行）不在本补遗。不实现多账户调度、跨交易所、永续、cancel-replace。

## 1. 已确认、无需重新确认

- 核心不依赖 Binance 的交易对字符串、原始状态码、响应结构或事件字段；协议差异全部在 Adapter 内转换（需求 §6.2、AGENTS.md §4）。
- 必需能力：原生 maker-only、客户端标识查单、单订单最终状态及成交费用、有效盘口、余额、可检测健康的私有事件流。缺能力在启动前拒绝对应策略，不伪造能力（A42）。
- `QueryObservation::NotFound` 与查询报错分开；一次未查到不能证明旧下单失败。`SubmitObservation` 三态分明（技术设计 §7.1）。
- 交易提交禁止自动重试；超时、部分 5xx、连接丢失都表示结果未知，先核实旧请求；不换 ID 盲目重发（技术设计 §7.2、A14）。
- SDK 重连成功本身不能解除核心未核实屏障（技术设计 §7.3 第 3 条；第二阶段补遗 B4）。
- 凭证仅经环境变量或已批准安全机制注入；不写源码/示例/测试/fixture/状态文件/命令行；日志、错误、HTTP/WS 追踪脱敏（AGENTS.md §3）。

## 2. 编写时核验到的事实

标签：`Confirmed` = 2026-12-02 直接检查；`Inferred` = 有证据推导；`Unverified` = 未核验。核验只读取公开文档、crates.io 元数据，并在 `/tmp` 独立 crate 做了一次编译探针（未改动本仓库）。

| 事实 | 结果 | 标签 |
| --- | --- | --- |
| `binance-sdk` 最新发布 | `80.1.0`，2026-11-30 发布；2025-06-16 首次发布以来共 108 个版本，约每周多次发布 | Confirmed |
| SDK 声明的最低 Rust 版本 | 未声明（crates.io `rust_version` 为空，`Cargo.toml` 无 `rust-version`），edition 2024 | Confirmed |
| Rust 1.89 编译 | 独立 crate 以 `default-features = false, features = ["spot","rustls-tls"]` 依赖 `=80.1.0`，`cargo +1.89.0 check --locked` 退出码 0；解析并锁定 314 个包 | Confirmed（macOS arm64，仅 `check`，未链接运行） |
| feature | 默认 feature 只有 `openssl-tls`（引入 `openssl`、`tokio-native-tls`）；另有 `rustls-tls`；`spot` 不启用额外依赖 | Confirmed |
| 无条件依赖 | `tokio`（`full`）、`reqwest ^0.12`（json/multipart/blocking）、`tokio-tungstenite ^0.26`、`reqwest-middleware ^0.3`、`rust_decimal ^1.37.2`、`uuid`（v4）、`rand`、`ed25519-dalek` 等 | Confirmed |
| 与现有 `Cargo.lock` 的重合 | `rust_decimal 1.43.0`、`serde 1.0.229`、`serde_json 1.0.154`、`sha2 0.10.9` 一致；`tokio` 会由 `1.53.1` 升到 `1.54.1` | Confirmed |
| 依赖规模 | 现有 workspace 锁 66 个包；引入 SDK 后约 314 个 | Confirmed |
| SDK REST 自动重试 | 仅对 `GET`/`DELETE` 且状态 500/502/503/504 或无状态（网络错误）时重试；`POST` 不重试；`retries`/`backoff` 可配置 | Confirmed（阅读 80.1.0 源码 `common/utils.rs`） |
| SDK 端点默认值 | `base_path`/`ws_url` 未设置时默认**生产端点**；另有 `production()`/`testnet()`/demo 构造 | Confirmed |
| SDK 可注入项 | REST：`base_path`、`timeout`、`retries`、`backoff`、`timestamp_provider`；WS API/Streams：`ws_url`、`reconnect_delay`、`timestamp_provider`；WS API 另有 `auto_session_relogon`（默认 true） | Confirmed |
| SDK 日志 | `logger::init()` 为可选的 tracing 订阅器；SDK 自身 WS 日志会输出连接 URL | Confirmed |
| 下单参数与响应精度 | `NewOrderParams` 的 `price`/`quantity` 为 `rust_decimal::Decimal`；响应的 `price`/`origQty`/`executedQty`/`cummulativeQuoteQty` 为字符串 | Confirmed |
| 私有流事件包装 | `{"subscriptionId": N, "event": {…}}`；`executionReport` 含 `c`、`i`、`x`、`X`、`l`、`z`、`L`、`n`、`N`、`T`、`E`、`r` | Confirmed（官方 `user-data-stream.md`） |
| bookTicker 载荷 | `u`、`s`、`b`、`B`、`a`、`A`，**没有事件时间字段** | Confirmed（官方 `web-socket-streams.md`） |
| 连接时限 | WS API 与 WS Streams 单连接 24 小时有效；服务器每 20 秒 ping，1 分钟内未 pong 即断开 | Confirmed |
| SDK 自动续期 | README 称在 24 小时期满前自动续期 WS 连接 | Inferred（仅文档，未实测） |
| `LIMIT_MAKER` 拒单 | 撮合引擎以 `-2010`（REST 下单）返回，文本 `Order would immediately match and take.`；余额不足同为 `-2010`/`-1010` 族，文本不同 | Confirmed（官方 `errors.md`） |
| 私有流拒单原因 | `executionReport.r` 为机器可读枚举：`WOULD_MATCH_IMMEDIATELY`、`INSUFFICIENT_BALANCES` 等 | Confirmed |
| 结果未知类错误 | `-1000`、`-1001`、`-1006`、`-1007`；HTTP 5xx「execution status is UNKNOWN」 | Confirmed |
| 查无此单 | `-2013 Order does not exist.`；`-2026 ORDER_ARCHIVED`（超过 90 天的零成交终态单被归档） | Confirmed |
| 限频 | HTTP 429 带 `Retry-After`；418 为 IP 封禁（2 分钟到 3 天） | Confirmed |
| 时间窗 | `recvWindow` 默认 5000 ms、上限 60000 ms；`-1021` 表示时间戳在窗口外 | Confirmed |
| 成交明细 | `GET /api/v3/myTrades` 需要 `symbol`，可按 `orderId` 过滤，`fromId` 分页 | Confirmed（技术设计 §7.2 与官方目录） |
| `newClientOrderId` 约束 | 官方说明「在未成交订单中唯一；前一单已成交时可接受相同 ID」；字符集与 36 字符上限的出处本次**未在官方页面核验到** | Unverified |
| SDK 重连后是否自动恢复用户数据订阅 | 未核验 | Unverified |
| 本地 HTTP/WS 模拟端点下 SDK 的实际行为 | 未执行 | Unverified |

## 3. 契约 E：SDK 版本、feature 与依赖（已批准）

### E.1 问题

SDK 发布频率很高、未声明 MSRV；默认 feature 引入系统 OpenSSL；`tokio full` 是无条件依赖，会改动现有 `Cargo.lock`。

### E.2 推荐的锁定值

1. **E1 版本**：`binance-sdk = "=80.1.0"`，精确版本。升级 SDK 一律作为独立变更单独核验与批准，不与其他改动混在一个提交。
2. **E2 feature**：`default-features = false, features = ["spot", "rustls-tls"]`。不启用 `openssl-tls`（避免依赖系统 OpenSSL），不启用其它业务线 feature。
3. **E3 依赖引入方式**：新增依赖与 `Cargo.lock` 更新单独成一个提交，该提交只做「引入 `adapter-binance` crate 骨架 + 依赖」，并用现有 321 项测试与 MSRV 1.89 检查证明既有行为不变。
4. **E4 接受的连带变化**：workspace 的 `tokio` 在 lock 中升到 `1.54.1`（本仓库各 crate 的 `tokio` feature 声明不变，运行时仍只显式启用 `rt`）。

### E.3 影响与风险

- 依赖规模从 66 个包增至约 315 个；`Cargo.lock` 变化大但与业务代码无关。风险：**中**。
- MSRV 证据目前只有 `cargo +1.89.0 check`；完整 `test`/`clippy`/链接运行的证据在实施时补齐。

**批准状态：✅ 已批准（2026-12-02 按推荐采纳）。**

## 4. 契约 F：端点、凭证、执行模型与时间（已批准）

### F.1 推荐的锁定值

1. **F1 端点必须显式注入，无内置生产默认**：Adapter 构造时 REST、WS API、WS Streams 三个端点全部由调用方显式提供；不使用 SDK 的 `production()`/`testnet()`/demo 构造，也不接受留空（SDK 留空会默认生产端点）。测试指向本地模拟端点。
2. **F2 凭证**：Adapter 构造函数接收凭证结构体，由调用方从环境变量或已批准安全来源构造；环境变量命名与配置字段属阶段 4。凭证只存在于 Adapter 实例内，`Debug` 输出脱敏，不进入任何持久化对象、事件或错误文本。
3. **F3 SDK 自动重试全部关闭**：REST `retries = 0`。SDK 对 `POST` 本就不重试，但会对 `GET`/`DELETE` 重试；撤单（`DELETE`）可能改变订单状态，因此同样关闭。重试与退避由运行时统一调度（真实计时执行属阶段 4，见第二阶段补遗 D3）。
4. **F4 时间窗与时间源**：`recvWindow` 固定 5000 ms；签名时间戳与「本地接收时间」来自 Adapter 注入的时间源（生产为系统时钟，测试为固定值）。收到 `-1021` 返回可重试的 `Unavailable` 并带诊断，不在 Adapter 内自动校正时钟偏差。
5. **F5 限频**：Adapter 不实现自发限速，只把 429/418 及 `Retry-After` 转成 `RateLimited { retry_after_ms }` 交运行时处理；统一限频与退避规则属运行时/阶段 4。

### F.2 执行模型（公共接口的增量变更）

- `exchange-api::ExchangeAdapter` trait **方法签名不变**。
- `AdapterEventStream` 目前只能是「预先装好的队列」。真实私有流需要后台持续推送，因此在 `exchange-api` 增加一个**增量**构造：共享的有界队列 + 写入端。后台线程写入，`next_event()` 仍是非阻塞读取，既有 `new(events)` 不变。
- Adapter 自持一个后台线程与 Tokio 运行时来维持 WS 连接（SDK 的连接需要运行时常驻）；`TaskRunner` 的 current-thread 执行器继续用于解析立即就绪或单次 REST future，接口不变。
- 有界队列满时不静默丢弃：记为不健康并发出 `Health { connected: false }`，由恢复流程重新核实。

### F.3 风险

- 公共接口有一处增量变更（`exchange-api`）；按 AGENTS.md §2/§4 先列明、批准后再做。风险：**中**。
- SDK 内部 WS 重连使用真实计时（`reconnect_delay`）。这是连接维护，不是请求退避；第二阶段补遗 D3 的「确定性定时器」约束针对的是运行时调度，不受影响。

**批准状态：✅ 已批准（2026-12-02 按推荐采纳）。**

## 5. 契约 G：协议映射锁定表（已批准）

Adapter 只做协议转换，不改核心已校验的价格、数量、方向或订单类型。

| 编号 | 项 | 锁定值 |
| --- | --- | --- |
| G1 | 标识 | `InstrumentId { base, quote }` → `symbol = BASE + QUOTE`（大写）；`AccountKey.exchange_id = "binance"`，`account_id` 是本地标签，不发送交易所；`exchange_order_id` 存 `orderId` 的十进制字符串 |
| G2 | 客户端订单 ID | 原样使用核心生成的 `client_order_id`，Adapter 不改写、不重新生成。发送前做保守校验（长度 ≤ 36、字符集限于字母数字及 `_ - . :`）；不合规则返回 `InvalidOrder` 且**不发送**。官方字符集与长度出处待实施时核验（§2 标 Unverified） |
| G3 | 下单 | `type = LIMIT_MAKER`、`quantity` 与 `price` 按 `Decimal` 传 SDK、响应取 `RESULT`。接受 → `Accepted { key }`（带 `orderId`） |
| G4 | 明确拒单 | `-2010`/`-1010` 族：文本 `Order would immediately match and take.` → `DefinitivelyRejected { MakerWouldTake }`；`Account has insufficient balance for requested action.` → `DefinitivelyRejected { InsufficientFunds }`；其它明确拒单码（`-1100/-1102/-1111/-1116/-1121/-2014/-2015` 等）→ `DefinitivelyRejected { InvalidOrder }` 或 `Unsupported` |
| G5 | 结果未知 | HTTP 5xx、`-1000/-1001/-1006/-1007`、超时、连接错误：对下单与撤单返回 `OutcomeUnknown`；对只读查询返回 `Unavailable` |
| G6 | 限频与时间窗 | 429 / `-1003` → `RateLimited { retry_after_ms }`；418 → `RateLimited { retry_after_ms }`（封禁期）；`-1021` → `Unavailable` |
| G7 | 查单 | `symbol + origClientOrderId`；`-2013`、`-2026` → `NotFound`；其它错误按 G5/G6 |
| G8 | 订单状态 | `NEW`/`PENDING_NEW` → `Open`；`PARTIALLY_FILLED` → `PartiallyFilled`；`FILLED` → `Filled`；`CANCELED` → `Canceled`；`EXPIRED`/`EXPIRED_IN_MATCH` → `Expired`；`REJECTED` → `Rejected`。未知状态字符串 → `Unavailable`，不猜测 |
| G9 | 撤单 | `symbol + origClientOrderId`，不用 `cancelRestrictions`；响应 `CANCELED`/`EXPIRED` → `Canceled { final_filled_qty = executedQty }`；`-2011` → `NotFound`（随后由运行时重新查单定终态）；5xx/未知 → `OutcomeUnknown`。不使用一体式 cancel-replace |
| G10 | 成交明细 | `GET /api/v3/myTrades`，`symbol + orderId`，`fromId` 作游标，`limit = 1000`；只保留 `orderId` 相符的记录；`complete = 本页不足 1000`；`exchange_fill_id = trade id`；`fee` 取 `commission`/`commissionAsset`，字段缺失时为 `None`，不填零 |
| G11 | 规则 | `exchangeInfo`：`PRICE_FILTER.tickSize` → `price_tick`；`LOT_SIZE` → `qty_step`/`min_qty`/`max_qty`；`NOTIONAL` 或 `MIN_NOTIONAL` → `min_quote_amount`；`max_quote_amount` 取 `NOTIONAL.maxNotional`，没有该过滤器时用 `maxQty × maxPrice`，两者都有才可用，否则 `Unsupported`。步长为 0（规则禁用）→ `Unsupported`。`orderTypes` 不含 `LIMIT_MAKER`、权限不含 `SPOT`、或状态不是 `TRADING` → `Unsupported`，启动前拒绝策略 |
| G12 | 动态校验 | `validate_order` 只本地评估价格步长、数量步长、最小/最大名义额，并用最近盘口做「会立即成交」的**提示性**预判；不评估依赖均价的 `PERCENT_PRICE` 族。交易所原生 `LIMIT_MAKER` 仍是唯一保证，本地预判不替代它 |
| G13 | 余额 | `GET /api/v3/account` → 每个资产一条 `BalanceSnapshot { asset, free, locked }` |
| G14 | 费率 | `GET /api/v3/account/commission` → `FeeEstimate`，保守费率取 `standard + tax`，有效期由注入时钟加固定时长；扣费资产口径见契约 H |
| G15 | 盘口 | 公共 `<symbol>@bookTicker` 订阅 → `BookSnapshot`，`received_at` 取**本地接收时间**；bookTicker 无事件时间，不伪造交易所时间。REST `ticker/bookTicker` 仅用于重新确认，同样记本地接收时间 |
| G16 | 私有流 | WS API `session.logon` → `userDataStream.subscribe.signature`；解包 `{subscriptionId, event}`。`executionReport` → `Order` 事件（`TRADE` 时另产一条 `Fill`）；`outboundAccountPosition`/`balanceUpdate` → `Balance`；`eventStreamTerminated` 与连接断开 → `Health { connected: false }`。**只有 logon 与订阅都成功后才发 `Health { connected: true }`**；每次断开后即使 SDK 自动重连，也要重新订阅成功才算恢复 |
| G17 | 非本策略订单 | Adapter 不做策略归属过滤（它不知道策略），账户级事件全部上报；归属过滤由运行时在进入核心前完成（第二阶段恢复流程已实现，运行事件循环属阶段 4） |

### G.1 错误匹配规则的边界

- 先按**数值错误码**分类。
- 只有 `-1010/-2010` 族必须再按消息文本区分「会立即成交」与「余额不足」，因为官方文档在这族里只提供文本区分。实现用官方文档的固定字符串常量精确比较，不做模糊匹配；文本不在已知集合内一律按 `InvalidOrder`。这是对 AGENTS.md §4「不靠匹配展示字符串驱动交易重试」的**唯一登记例外**，批准后生效。
- 私有流的拒单原因优先使用机器可读的 `r` 字段，不依赖文本。

### G.2 风险

- 映射表即 Adapter 行为契约；一旦接入真实协议，改动需要重新验证。风险：**中**。

**批准状态：✅ 已批准（2026-12-02 按推荐采纳）。**

## 6. 契约 H：费用资产与净到账（已批准）

> **2026-12-02 用户意见**：「估算不需要非常准确，扣 BNB 就扣 BNB，直接扣 BTC 就按实际得到多少算」。据此把原推荐中的「第三币费用保持待结算」与「开启 BNB 抵扣拒绝启动」两项**撤销**，契约简化为下面的 H1–H4。

### H.1 问题

Binance 买入成交的手续费默认扣**基础币**（买到 0.1 BTC，实际到账少于 0.1），开启 BNB 抵扣时扣 BNB；卖出通常扣计价币。当前实现有一处必须修、一处可以放宽：

- **必须修**：`grid-core` 的 `strategy` 路径不消费买入成交的费用，买入数量按毛量计入。真实成交扣基础币时，可卖数量会大于实际到账，卖单会被交易所以余额不足拒绝，闭环走不完（需求 §3.5.1、A09）。
- **可以放宽**：`grid-runtime` 在第二阶段为保持保守，要求成交费用必须是计价币，否则报错并阻止放行。按用户意见，扣费资产是哪种不影响放行。

### H.2 推荐的锁定值

1. **H1 Adapter 如实上报扣费资产**：`ActualFee.asset` 取 `commissionAsset`：计价币 → `FeeAsset::Quote`，基础币 → `FeeAsset::Base`，其它（如 BNB）→ `FeeAsset::Third(资产)`。字段缺失时为 `None`，不填零。
2. **H2 买入扣基础币按净到账**：`FillObservation` 增加扣费资产信息（增量字段，旧形状可读）；策略对买入成交按「数量 − 基础币费用」记净到账，来源与可卖数量都以净到账为准。
3. **H3 第三币费用只记录、不估值、不阻塞**：扣 BNB 等第三币时，费用按原币种数量记录为事实；该份额照常结算，不等待估值。买入到账与卖出回款不因第三币费用改变。
4. **H4 计价币费用只记录、不阻塞**：按实际数量记录为事实，该份额照常结算。运行时去掉「费用必须是计价币」的限制，三种扣费资产都可以入账；费用缺失（`None`）时仍保持待结算，不猜零费用。

### H.3 与需求 §3.5.1 的差异（需同步）

需求 §3.5.1 写的是「扣第三币时保留原币种数量并另行估值」「第三币费用按结算时新鲜盘口中间价折算到计价币，保存路径、价格与来源」。H3 **不做估值**，只保留原币种数量。这是用户 2026-12-02 的业务决定，与本补遗一同批准后，需要同步修订需求 §3.5.1 的对应表述，不在本补遗里悄悄改需求。

用户的口径：盈亏与估值以交易所数据为准，不在本进程里看；本地只负责把成交与费用的原始数据记下来。因此任何阶段都**不做本地费用估值**，不只是阶段 3 推迟。折算到计价币的第三币费用因此不计入成本与净盈亏。

### H.4 影响与风险

- H2 改动 `grid-core` 公共类型与策略状态机，涉及数量与来源，必须先有失败优先的端到端回归再实现。风险：**中**。
- H3/H4 不再有产品限制：开启 BNB 抵扣的账户可以正常启动。
- 风险合计：**中**。

**批准状态：✅ 已批准（2026-12-02 按用户意见定稿 H1–H4）。**

## 7. 契约 I：验证方式与本地模拟端点（已批准）

1. **I1 只用本地模拟端点**：全部测试把 SDK 指向本机 HTTP 与 WS 模拟服务，使用虚构凭证。不连接 Testnet 或生产账户；SDK 自带的生产默认端点因 F1 不可达。
2. **I2 模拟服务实现**：测试支持模块（`tests/support`），HTTP 部分用 `hyper`，WS 部分用 `tokio-tungstenite` 的服务端能力，均作为 dev-dependency。两者都已因 SDK 出现在 lock 中，不新增第三方包。
3. **I3 验证分层**：
   - 纯映射：用脱敏 JSON fixture 测 `exchangeInfo`、下单/查单/撤单响应、`executionReport` 的转换，覆盖 G1–G17 每一行。
   - REST 行为：对本地 HTTP 模拟端点测 `LIMIT_MAKER` 参数、精度不经 `f64`、`-2010` 两种文本、`-2013`、5xx、超时、429/418、`POST`/`DELETE` 均不被 SDK 重试。
   - 流行为：对本地 WS 模拟端点测 bookTicker、订阅包装、断开与重连后不提前报健康、队列满时转不健康。
   - 端到端：用 Binance Adapter + 模拟交易所替换第二阶段的模拟 Adapter，跑 `grid-runtime` 的买入→成交→卖出→结算→返买、重启恢复、停止撤单。
   - 安全：断言凭证、签名、认证头不出现在错误文本、事件、`Debug` 输出与测试失败信息中。
4. **I4 失败优先与独立探针**：每个任务先写会失败的行为测试；交付前用独立探针跑端到端场景，不把自写测试通过当作契约成立的证据（第二阶段三轮缺陷的教训）。

**批准状态：✅ 已批准（2026-12-02 按推荐采纳）。**

## 8. 契约 J：阶段 3 明确不做（已批准）

| 项 | 处理 |
| --- | --- |
| 账户级共享余额协调 | 不做。第二阶段选定的方案 A 只区分策略上限，多策略合计仍可能超过账户实际可用余额。真实场景下由交易所以余额不足明确拒单，运行时按已有逻辑让该任务等待。完整协调需单独设计 |
| 真实请求退避计时、统一限频 | 阶段 4 |
| TOML/CLI、环境变量命名、控制 socket、状态视图、日志轮转、退出信号 | 阶段 4 |
| 本地费用估值（任何扣费资产） | 不做：盈亏与估值以交易所数据为准，本地只记录成交与费用的原始数据（H3） |
| cancel-replace、`PERCENT_PRICE` 族本地评估、自发限速、自动时钟校正 | 不做 |
| 多账户调度、跨交易所、永续、Testnet/实盘验证、部署 | 不做，且需单独授权 |

**批准状态：✅ 已批准（2026-12-02 按推荐采纳）。**

## 9. 授权、凭证与验证边界（不因本补遗改变）

- 实盘下单、撤改单、启动交易、部署、启停服务、修改生产配置或风控限额需**对应操作明确授权**；实现交易能力、通过测试、服务运行都不替代授权。
- 使用 Testnet 账户同样属于访问私有账户，需要授权；本阶段验证不使用 Testnet。
- 凭证经环境变量或已批准安全机制注入；本地测试用虚构凭证与本地模拟端点，不隐式连生产。
- 公开文档核验不等于账户授权，也不等于已验证真实交易所行为。

## 10. 契约批准清单（已完成）

- [x] 契约 E（§3）：SDK 版本、feature、依赖引入方式（E1–E4）。
- [x] 契约 F（§4）：端点、凭证、重试、时间、限频、执行模型（F1–F5 + `exchange-api` 增量变更）。
- [x] 契约 G（§5）：协议映射锁定表与错误文本匹配的唯一例外（G1–G17）。
- [x] 契约 H（§6）：费用资产与净到账（H1–H4；含与需求 §3.5.1 的差异，批准后同步修订需求）。
- [x] 契约 I（§7）：验证方式与本地模拟端点（I1–I4）。
- [x] 契约 J（§8）：阶段 3 明确不做清单。

## 11. 批准记录与锁定值汇总（2026-12-02）

| 契约 | 决策点 | 锁定值 |
| --- | --- | --- |
| E1 | SDK 版本 | `binance-sdk = "=80.1.0"`；升级作为独立变更单独核验与批准 |
| E2 | feature | `default-features = false`，`spot` + `rustls-tls` |
| E3 | 依赖引入 | 依赖与 `Cargo.lock` 单独成一个提交，只含 crate 骨架 |
| E4 | 连带变化 | 接受 `tokio` 在 lock 中升到 `1.54.1` |
| F1 | 端点 | REST、WS API、WS Streams 三个端点显式注入，无生产默认 |
| F2 | 凭证 | 构造注入、`Debug` 脱敏、不进入持久化对象；环境变量命名属阶段 4 |
| F3 | 自动重试 | SDK REST `retries = 0`，`POST` 与 `DELETE` 均不自动重试 |
| F4 | 时间窗与时间源 | `recvWindow = 5000`；时间源注入；`-1021` 返回可重试 `Unavailable`，不自动校正 |
| F5 | 限频 | 不自发限速；429/418 与 `Retry-After` 转为 `RateLimited` |
| F-接口 | 执行模型 | `ExchangeAdapter` 方法签名不变；`exchange-api` 增量增加可后台写入的事件流 |
| G1–G17 | 协议映射 | 按 §5 锁定表逐行实现与测试 |
| G.1 | 文本匹配例外 | 仅 `-1010/-2010` 族按官方固定文本区分会立即成交与余额不足；未知文本按 `InvalidOrder` |
| H1 | 扣费资产上报 | 取 `commissionAsset` 映射 `Quote`/`Base`/`Third`；缺失为 `None` |
| H2 | 买入扣基础币 | 按「数量 − 基础币费用」记净到账，来源与可卖数量以净到账为准 |
| H3 | 第三币费用 | 只记录、不估值、不阻塞；任何阶段都不做本地费用估值 |
| H4 | 计价币费用 | 只记录、不阻塞；费用缺失时保持待结算 |
| H-需求 | 与需求 §3.5.1 的差异 | 批准后同步修订需求中「第三币费用另行估值」的表述（计划 Task 5） |
| I1–I4 | 验证 | 只用本地 HTTP/WS 模拟端点与虚构凭证；失败优先与独立探针写入执行约定 |
| J | 不做清单 | 账户级余额协调、真实退避计时、配置与 CLI、本地费用估值、cancel-replace、自发限速、自动时钟校正、Testnet/实盘 |

**本补遗不改变**：已确认业务规则（除 H-需求登记的一处待同步修订）、实盘/部署授权边界、凭证与脱敏约束、阶段 4 范围。
