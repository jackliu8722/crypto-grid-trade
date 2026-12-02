# 第三阶段：Binance 接入（`adapter-binance`）实施计划

> **For agentic workers:** Steps use checkbox (`- [ ]`) syntax for tracking. 复选框为待实施任务，不代表实现或验证结果。**2026-12-02 更新**：Task 0 设计补遗的 6 类契约已由用户批准（E、F、G、I、J 按推荐批准；H 按用户意见定稿），补遗状态升级为「已批准」并写入锁定值（见补遗 §11），Task 0 复选框已勾选完成；Task 1 起按执行约定逐个开始，需单独授权，不据此自动进入编码。Task 0 的批准不等于实盘、Testnet 账户或部署授权。

**Goal:** 新增 `adapter-binance` crate，把 `exchange-api::ExchangeAdapter` 契约接到 Binance 现货协议，并让第二阶段的运行时能够用**真实形态的费用与成交**完成闭环；全部行为只对本地 HTTP/WS 模拟端点验证。不连接 Testnet 或生产账户，不产生真实交易。

**Architecture:** 协议差异全部限制在 `adapter-binance` 内；`grid-core` 不出现 Binance 字段、状态码或交易对格式。`exchange-api` 的 trait 方法签名不变，仅增量增加可后台写入的事件流构造。Adapter 自持后台线程维持 WS 连接，REST 调用仍由 `TaskRunner` 的执行器解析。费用资产进入核心的改动（契约 H）是本阶段唯一触及策略状态机的部分。

**Tech Stack:** Rust 2024、MSRV 1.89、Cargo workspace；`binance-sdk = "=80.1.0"`（`default-features = false`，`spot` + `rustls-tls`）；`rust_decimal`/Serde 沿用；测试侧用 `hyper` 与 `tokio-tungstenite` 搭本地模拟端点（均为 dev-dependency，且已随 SDK 进入 lock）。

---

## 1. 依据、范围与当前事实

- 业务真源：[现货网格需求 v0.14](../specs/2026-11-30-spot-grid-requirements.md) §3.5.1 费用、§5.2 异常重启、§6.2 Adapter 能力契约、§10 配置与操作边界、§11 验收场景（A13–A16、A21、A33–A36、A39、A41–A42、A45、A54）。
- 技术真源：[现货网格技术设计 v0.2](../specs/2026-11-30-spot-grid-technical-design.md) §7 统一 Adapter 契约与 Binance 映射、§11.1 验证分层、§11.3 实施阶段。
- 阶段契约：[第三阶段设计补遗](../specs/2026-12-02-phase3-binance-adapter-design.md)（已批准 · 6 类契约已锁定，见补遗 §11）；[第二阶段设计补遗](../specs/2026-12-01-phase2-reliable-runtime-design.md) B4/D3/D4。
- 项目契约：[AGENTS.md](../../../AGENTS.md)。
- 编写时 `main = 82a26cd`：workspace 有 `grid-core`、`exchange-api`、`grid-store`、`grid-runtime` 四个 crate，321 个测试；无网络、无真实 Adapter、无运行入口。[第二阶段验收记录](../../phase2-validation.md) §12 登记的未做项：账户级共享余额协调、`binance-sdk` 接入、私有流。

### 阶段交付边界

| 本阶段交付（阶段 3） | 后续阶段负责 |
| --- | --- |
| `adapter-binance`：标识、规则、REST、行情与私有流、统一错误 | 阶段 4：TOML/CLI、环境变量命名、控制 socket、状态视图、日志轮转、退出信号、真实请求退避计时 |
| 本地 HTTP/WS 模拟端点（测试支持）与映射 fixture | Testnet/实盘验证、部署、生产凭证 |
| 费用资产与净到账串接（契约 H）：成交与费用原始数据本地记录 | 账户级共享余额协调（需单独设计） |
| 用 Binance Adapter 跑通运行时闭环与恢复的端到端证据 | 运行事件循环中的归属过滤（阶段 4 入口） |
| 阶段验收与实际验证记录 | 多账户/跨交易所、永续、cancel-replace |

## 2. 成功标准、约束、非目标、验证方法

- **成功标准**：
  - `ExchangeAdapter` 全部方法由 Binance 协议实现，映射与补遗 §5 锁定表逐行对应，每行有测试。
  - 数量、价格、金额、费用全程 `Decimal`，不经 `f64`；Adapter 不改写核心传入的价格、数量、方向或客户端订单 ID。
  - `POST` 与 `DELETE` 均不被 SDK 自动重试；结果未知的下单/撤单返回 `OutcomeUnknown`，只读查询返回 `Unavailable`。
  - 私有流断开后不提前报健康；重连不算恢复。
  - 真实形态的费用（买入扣基础币、卖出扣计价币）能让运行时完成买入→卖出→结算→返买闭环，不以毛买入数量超额挂卖。
  - 现有 321 项测试不回归；`grid-core`/`exchange-api` 公共接口除登记的增量变更外不变。

- **约束**：
  - 实盘、Testnet 账户、部署、启停服务、生产配置修改需对应操作明确授权（AGENTS.md §3）。实现交易能力、通过测试不替代授权。
  - 凭证仅经环境变量或已批准安全机制注入；不写源码/示例/测试/fixture/状态文件/命令行；日志、错误、HTTP/WS 追踪、`Debug` 输出脱敏；测试用虚构凭证与本地模拟端点。
  - `rust-version = "1.89"` 为 MSRV 下界；SDK 未声明 MSRV，每项任务都执行 `cargo +1.89.0 check --workspace --all-targets --locked`。
  - 新增依赖说明必要性并锁定 `Cargo.lock`；SDK 引入与升级各自独立成提交，不与功能改动混合。
  - 公共接口、存储格式变更前列明读写方与恢复路径；错误为结构化类型，不靠匹配展示字符串驱动交易重试（唯一登记例外见补遗 §5 G.1）。

- **非目标**：不重认业务需求；不实现阶段 4 内容；不做本地费用估值（盈亏以交易所数据为准，本地只记录成交与费用原始数据）；不实现账户级共享余额协调；不连接 Testnet 或生产；不实现自发限速、自动时钟校正、cancel-replace、`PERCENT_PRICE` 族本地评估；不生成大量空模块。

- **验证方法**（技术设计 §11.1 分层；补遗契约 I）：脱敏 fixture 的纯映射测试 → 本地 HTTP 模拟端点的 REST 行为 → 本地 WS 模拟端点的流行为 → Binance Adapter + 模拟交易所 + `grid-runtime` 的端到端 → 脱敏断言。

## 3. 文件职责与依赖

只在对应任务开始且契约获批后创建有内容的新文件，不预建空模块。

| 路径 | 职责 |
| --- | --- |
| `Cargo.toml`（workspace.members） | 追加 `adapter-binance` |
| `crates/adapter-binance/src/` | 配置（端点、凭证、时间源）、标识映射、规则与本地校验、REST 映射、行情与私有流、错误分类；不含网格业务逻辑 |
| `crates/adapter-binance/tests/support/` | 本地 HTTP/WS 模拟端点与脱敏 fixture |
| `crates/exchange-api/src/types.rs` | 仅增量：可后台写入的事件流构造（契约 F） |
| `crates/grid-core/`、`crates/grid-runtime/` | 仅在契约 H 范围内改动（费用资产与净到账） |
| `docs/phase3-validation.md` | 实施后记录实际命令、结果及未验证边界 |
| `AGENTS.md` | 新增 crate 后更新工程事实与文档索引 |

依赖方向：`adapter-binance → exchange-api → grid-core`；`adapter-binance` 另依赖 `binance-sdk`、`tokio`、`rust_decimal`、`serde`/`serde_json`。没有任何生产 crate 反向依赖 `adapter-binance`。

## 4. 执行约定

沿用第二阶段计划 §4：先写会失败的行为测试，再加最小实现，聚焦测试，审查差异，按提交主题提交。全部验证使用 `--locked`（首次解析新依赖除外）。测试可用 `unwrap`/`expect` 简化样例构造；生产路径返回结构化错误。

本阶段额外约定：

1. **先列场景再写代码**：每个任务开始前先把该任务要满足的验收场景与故障场景写成清单，测试照场景写，不照实现写。
2. **交付前独立探针**：每个任务交付前，用不进入仓库的独立探针跑一遍该任务的端到端场景，再报告结果；不把自写测试全部通过当作契约成立的证据，也不在验证记录里把「有测试覆盖」写成「已验证」。
3. **修复按场景补回归**：审查或用户发现的缺陷，按其对应的验收场景补失败优先回归，不只针对字面探针打补丁。
4. **公开事实先核验**：涉及 SDK 行为或交易所协议的断言，实施时重新核验官方文档或锁定版本源码；核验不到的标 `Unverified`，不写成事实。

## 5. 任务清单

### Task 0：第三阶段技术设计补遗批准（已完成 · 6 类契约已批准锁定）
- [x] 用户逐项审阅并批准契约 E–J；把采纳情况与修改写入补遗 §11，补遗状态由「草稿 · 待批准」更新为「已批准」。
- [x] 确认契约 H 与需求 §3.5.1 的差异：第三币费用只记录、不估值（用户 2026-12-02 意见）；需求对应表述的修订安排在 Task 5。
- [x] **验证**：补遗与需求 §3.5.1/§6.2/§11、技术设计 §7/§11.3 一致性；链接、引用、术语检查（H-需求 登记的一处差异已单列）。
- **提交主题**：`docs(core): approve phase three binance adapter design addendum`

### Task 1：依赖引入与 Adapter 骨架（依赖 Task 0 契约 E、F 批准）
- [ ] 新建 `crates/adapter-binance`：`Cargo.toml` 依赖 `binance-sdk = "=80.1.0"`（`default-features = false`，`spot` + `rustls-tls`）；配置类型（三个显式端点、凭证、时间源）与构造校验（端点缺失即拒绝，不落到 SDK 的生产默认值；凭证 `Debug` 脱敏）；`capabilities()` 返回全部必需能力。
- [ ] 本提交只含依赖、lock 与骨架，不含任何协议实现。
- [ ] **验证**：`cargo test --workspace --locked`（现有 321 项不变）、`cargo +1.89.0 check --workspace --all-targets --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`；记录 lock 中新增包数量与 `tokio` 版本变化。
- **提交主题**：`feat(adapter-binance): add crate skeleton with pinned binance-sdk`

### Task 2：标识、交易规则与本地校验（依赖 Task 1）
- [ ] 标识映射（G1、G2）：交易对、账户标签、交易所订单 ID；客户端订单 ID 保守校验，不合规则 `InvalidOrder` 且不发送。实施时核验官方字符集与长度出处并记录。
- [ ] 规则映射（G11）：`exchangeInfo` → `InstrumentRules`；步长为 0、缺 `LIMIT_MAKER`、无 `SPOT` 权限、非 `TRADING` → `Unsupported`。
- [ ] 本地校验（G12）：价格/数量步长、最小与最大名义额、基于最近盘口的提示性预判；明确它不替代交易所原生 `LIMIT_MAKER`。
- [ ] 费率读取（G14）。
- [ ] 失败优先测试：脱敏 `exchangeInfo` fixture、各过滤器缺失或禁用、非法客户端订单 ID、精度边界。
- **验证**：`cargo test -p adapter-binance --locked`；映射表 G1/G2/G11/G12/G14 每行至少一项断言；无 `f64`（`grep` 断言）。
- **提交主题**：`feat(adapter-binance): instrument rules and local order validation`

### Task 3：REST 映射与错误分类（依赖 Task 2）
- [ ] 下单、查单、撤单、成交明细、余额（G3–G10、G13），对本地 HTTP 模拟端点实现；REST `retries = 0`、`recvWindow = 5000`、时间源注入（F3、F4）。
- [ ] 错误分类：数值码优先；`-1010/-2010` 族用官方固定文本区分会立即成交与余额不足，未知文本按 `InvalidOrder`（G.1）。
- [ ] 本地 HTTP 模拟端点（`tests/support`，`hyper`）：可脚本化响应、延迟、断连、5xx、429/418 与 `Retry-After`，并记录收到的请求供断言。
- [ ] 失败优先场景：`LIMIT_MAKER` 与 `Decimal` 精度；`-2010` 两种文本；`-2013` 与 `-2026` → `NotFound`；5xx/超时/断连 → 下单与撤单 `OutcomeUnknown`、查询 `Unavailable`；`POST` 与 `DELETE` 各只到达一次；成交分页游标与完整性；费用字段缺失为 `None`；`orderId` 不符的成交被过滤。
- **验证**：`cargo test -p adapter-binance --locked`；脱敏断言（凭证、签名、认证头不出现在错误文本与失败信息）。
- **提交主题**：`feat(adapter-binance): rest mapping and unified error classification`

### Task 4：行情与私有流（依赖 Task 3；`exchange-api` 增量变更依赖契约 F 批准）
- [ ] `exchange-api` 增量：`AdapterEventStream` 可后台写入的共享有界队列；既有 `new(events)` 与 `next_event()` 语义不变。
- [ ] Adapter 后台线程与运行时；bookTicker 订阅与 REST 重新确认（G15），`received_at` 取本地接收时间。
- [ ] WS API `session.logon` → `userDataStream.subscribe.signature`，解包订阅事件（G16）：`executionReport` → `Order`/`Fill`，余额事件 → `Balance`，终止与断开 → `Health { connected: false }`；只有 logon 与订阅都成功才报健康；每次断开后重新订阅成功才恢复。实施时核验 SDK 重连后是否自动恢复订阅（补遗 §2 标 Unverified）并记录。
- [ ] 队列满时转不健康，不静默丢弃。
- [ ] 本地 WS 模拟端点（`tokio-tungstenite` 服务端）：可推送 bookTicker 与订阅包装事件、主动断开、模拟重连。
- [ ] 失败优先场景：订阅成功前不发健康；断开后立即不健康；重连但未重新订阅时不恢复健康；bookTicker 无事件时间时 `received_at` 为本地时间；账户级事件全部上报（不做策略归属过滤，G17）。
- **验证**：`cargo test -p adapter-binance --locked`、`cargo test -p exchange-api --locked`、`cargo test -p grid-runtime --locked`（既有事件流行为不变）。
- **提交主题**：`feat(adapter-binance): book ticker and private stream with health gating`

### Task 5：费用资产与净到账串接（依赖 Task 3；契约 H 批准）
- [ ] 先写端到端失败场景，确认现状确实失败：买入成交费用不是计价币时，第二阶段运行时拒绝该成交；毛买入数量被当作可卖数量。
- [ ] `grid-core`：`FillObservation` 增量携带扣费资产；策略对买入成交按「数量 − 基础币费用」记净到账，来源与可卖数量以净到账为准；占用成本按实际成交金额。旧形状状态可读（增量字段带默认）。
- [ ] `grid-runtime`：去掉「费用必须是计价币」的限制，三种扣费资产都入账、都不阻塞结算（H3、H4）；费用缺失时仍保持待结算。
- [ ] 修改需求 §3.5.1 中「第三币费用另行估值」的表述，与 H3 保持一致。
- [ ] 资产不变量回归：净到账 ≤ 毛成交量；可卖数量不超过净到账；同一费用不重复计入成本（需求 §3.5.1、A09）；扣 BNB 的成交照常结算且到账数量不变；恢复路径下净到账与费用不重复记账。
- **验证**：`cargo test --workspace --locked`；`cargo clippy --workspace --all-targets --locked -- -D warnings`；MSRV 1.89 检查；既有 321 项中受影响的测试须说明修改理由，不删除或放宽断言。
- **提交主题**：`feat(core): record fill fee asset and net received quantity`

### Task 6：端到端闭环与恢复（依赖 Task 4、Task 5）
- [ ] 用 Binance Adapter + 本地模拟交易所替换第二阶段的模拟 Adapter，在 `grid-runtime` 上跑通：买入挂单→成交（扣基础币费用）→卖出挂单→成交（扣计价币费用）→结算关闭→返买；预算占用随结算释放。另跑一组扣 BNB 的成交，确认照常结算、到账数量不变。
- [ ] 重启恢复：订阅缓冲→查询已知订单→撤旧买单→成交与费用结算→放行；私有流先报成交而查单滞后时不丢事实；`NotFound` 连续两次的未发出意图按原 ID 重新调度。
- [ ] 停止：停止意图持久化后重启，重建撤单，确认终态后进入 `Stopped`。
- [ ] 故障场景：下单响应丢失→先查原请求不重复下单（A14）；`LIMIT_MAKER` 被明确拒绝→不降级为 taker（A35）；撤单与成交并发（A16、A39）；同账户存在手工订单时不被接管（A54）；断线期间不凭重连放行（A33）。
- [ ] 独立探针：以上场景先由不进入仓库的探针跑通，再固化为回归测试。
- **验证**：`cargo test --workspace --locked`；端到端断言资产与预算守恒；探针结果如实记录。
- **提交主题**：`test(runtime): end-to-end closed loop and recovery on the binance adapter`

### Task 7：阶段验收与实际验证记录、契约维护（依赖 Task 6）
- [ ] 全套验证：`cargo fmt --all -- --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo build --workspace --locked`、`cargo +1.89.0 check --workspace --all-targets --locked`、`git diff --check`；新增未跟踪文件单独空白检查。
- [ ] 产出 `docs/phase3-validation.md`：按验证分层登记实际命令与结果；逐行登记映射表 G1–G17 的证据；登记验收场景 A09、A13–A16、A21、A33–A36、A39、A41–A42、A45、A54 的证据强度；未验证项（Testnet、实盘、SDK 重连续期实测、生产端点、断电）明确标注。
- [ ] 更新 `AGENTS.md` 工程事实（五个 crate、依赖方向、验证入口）与文档索引；仅工程事实，不复制业务规则。
- **验证**：完整 workspace 全套命令；文档清单与 `cargo test -- --list` 一致性；链接与索引存在性。
- **提交主题**：`docs(core): record phase three validation and update workspace facts`

## 6. 完成判据与下一阶段

第三阶段（阶段 3）仅在以下条件全部满足时完成：

- [x] 契约 E–J 经用户逐项批准，补遗状态更新为「已批准」。
- [ ] `adapter-binance` 可编译，通过适用的测试、格式、lint、构建检查；SDK 版本与 feature 按契约锁定，`Cargo.lock` 已更新；最低工具链有验证证据。
- [ ] 映射表 G1–G17 每行有测试证据；交易提交与撤单不被自动重试；结果未知不被当作明确结果；私有流不以重连代替核实。
- [ ] 真实形态的费用下闭环、结算与预算守恒成立；不以毛买入数量超额挂卖。
- [ ] 现有 321 项测试不回归；公共接口只发生已登记的增量变更。
- [ ] 阶段验收记录与实际验证结果一致；未验证项明确登记，不表述为已通过。

之后进入第四阶段计划：配置、控制、退出、状态与日志，串起全部验收场景；账户级共享余额协调需单独设计。Testnet 与实盘授权仍按 AGENTS.md §3 单独取得，不因本阶段实现交易能力而自动获得。
