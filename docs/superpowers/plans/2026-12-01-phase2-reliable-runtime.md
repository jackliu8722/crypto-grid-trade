# 第二阶段：可靠运行（文件账本与账户协调器）实施计划

> **For agentic workers:** Steps use checkbox (`- [ ]`) syntax for tracking. 复选框为待实施任务，不代表实现或验证结果。**2026-12-01 更新**：Task 0 技术设计补遗的 4 类契约（18 项决策点）已由用户逐项「按推荐批准」，补遗状态升级为「已批准」并写入锁定值（见补遗 §8/§9），Task 0 复选框已勾选完成；Task 1 起仍按执行约定逐个开始，需单独授权，不据此自动进入编码。

**Goal:** 把第一阶段的候选提交闸门、共享资金预占和已知订单恢复的领域语义接入真实文件持久化与账户协调器；用真实文件 IO 与确定性故障场景证明任意持久化边界崩溃后可恢复、不重复处理、不漏闭环。不接入真实账户、不产生实盘交易。

**Architecture:** 沿用技术设计 §1.1 方案 1：`grid-runtime` 是每账户唯一的串行状态决策入口，`grid-core`/`exchange-api` 保持纯领域与标准契约不变。网络、磁盘写入和日志由独立工作任务执行，结果重新进入协调器。串行的是内存状态决策，不在事件循环中等待 HTTP。第一阶段 `TestDriver`（`exchange-api/tests/support/driver.rs`）只作为测试支持，不升级为生产运行时；本阶段从它提炼提交闸门语义，不复制其测试专用假设。

**Tech Stack:** Rust 2024、MSRV 1.89、Cargo workspace；`rust_decimal`/Serde 沿用第一阶段；本阶段新增文件 IO 与锁（标准库）、Tokio（有界队列/定时器/异步任务）、SHA-256 校验。`binance-sdk`、TOML/CLI/日志框架属阶段 3/4，本阶段不引入。

---

## 1. 依据、范围与当前事实

- 业务真源：[现货网格需求 v0.14](../specs/2026-11-30-spot-grid-requirements.md) §8 本地文件持久化、§10 配置与操作边界、§13 需求确认状态与后续设计边界；业务规则已整体确认，本计划不调整。
- 技术真源：[现货网格技术设计 v0.2](../specs/2026-11-30-spot-grid-technical-design.md) §1.1/§1.2 工程边界、§8 文件账本与恢复、§11.1 验证分层、§11.3 实施阶段划分。
- 第一阶段收口：[第一阶段实施计划](2026-11-30-phase1-core-and-adapter.md) §6 与 [阶段验证记录](../../phase1-validation.md) 已登记本阶段输入：「文件账本与账户协调器，将本阶段的提交闸门和标准动作接入真实持久化、异步执行和已知订单恢复，再补真实崩溃窗口及重启证据」。
- 项目契约：[AGENTS.md](../../../AGENTS.md)。
- 2026-12-01 用户在讨论后确定：第二阶段范围 **仅技术设计 §11.3 阶段 2「可靠运行」**（阶段 3 Binance 接入、阶段 4 运行入口不在本阶段）。处理方式：**先产出技术设计补遗**，锁定实现契约后再进入实现。
- 编写时 `main = b362b27`：workspace 只有 `grid-core`、`exchange-api` 两个 crate（`grid-core` 纯领域、`exchange-api` 标准契约 + 测试内模拟实现）；205 个测试；无真实文件持久化、网络、账户协调器或运行入口。除 Task 0（设计补遗已批准）外，下面其余复选框、测试及命令都是待实施内容，不是验证结果。

### 阶段交付边界

| 本阶段交付（阶段 2） | 后续阶段负责 |
| --- | --- |
| `grid-store`：追加事件日志、快照、校验和、文件锁、恢复 | 阶段 3：`adapter-binance` 封装 `binance-sdk`、协议映射、私有流 |
| `grid-runtime`：每账户串行协调器、生产提交闸门、异步任务、确定性定时器 | 阶段 4：TOML/CLI/控制 socket/状态美化/日志轮转/退出信号 |
| 已知订单恢复串接 `query_order`/`order_fills`/余额核实（模拟 Adapter） | 真实账户权限、生产凭证、实盘/部署 |
| 真实文件崩溃窗口与重启证据（A19–A20、A13–A16、A30–A32、A43–A46 场景证据） | 多账户/跨交易所/分布式协调、永续 |
| 阶段验收与实际验证记录 | 进程退出模式、离线状态缓存、CLI 退出码 |

本阶段保持 `grid-core` 与 `exchange-api` 公共接口不变；如接口确需变更，按 AGENTS.md §2 先检查读写方与恢复路径并形成方案，不暗改。技术设计中的「建议值」（快照周期、日志大小、命令拼写、SDK 版本）不是已批准实现，按用户选择由 Task 0 设计补遗逐项列明并交批准；不静默固化为默认行为。

## 2. 成功标准、约束、非目标、验证方法（AGENTS.md §2）

- **成功标准**：提交闸门落到真实文件账本；任意持久化边界崩溃后可恢复，不重复处理、不漏闭环；事件/快照序列可校验、损坏不静默跳过；`grid-core`/`exchange-api` 公共接口与既有 205 项行为测试保持兼容；资金/订单/费用/恢复覆盖确定性与故障场景。

- **约束**：
  - 实盘下单、撤改单、启动交易、部署、启停服务、修改生产配置或风控限额需**对应操作的明确授权**（AGENTS.md §3）；实现交易能力、通过测试、服务运行都不替代实盘/部署授权。凭证仅经环境变量或已批准安全机制注入，不写源码/示例/测试/fixture/状态文件/命令行；日志与生效配置输出脱敏；本地测试用模拟凭证与模拟端点，不隐式连生产账户。
  - `rust-version = "1.89"` 为 MSRV 下界；实现期间用其他工具链时额外执行 `cargo +1.89.0 check --workspace --all-targets --locked`。新增依赖说明必要性，锁定 `Cargo.lock`，依赖升级与无关功能变更分开。
  - 存储格式、配置契约、公共接口变更前检查读写方、恢复路径与兼容性，不暗改既有格式。
  - 纯领域路径不得用 `unwrap`/`expect`/`panic!` 处理可恢复错误；错误为结构化类型，区分明确拒绝、资金不足、限频、可重试、结果未知。异步路径不执行阻塞 IO、不持有同步锁跨越 `.await`；并发处理保护批次、资金预占和订单状态一致性。

- **非目标**：不重认业务需求；不实现多账户/跨交易所/分布式协调；不实现永续；不引入 HTTP 管理服务；不生成大量空模块；不把第一阶段模拟驱动器升级为生产运行时；不固化阶段 3/4 的建议值。

- **验证方法**（技术设计 §11.1 分层）：
  - `grid-store`：临时目录与真实文件 IO；逐写入边界崩溃、半行、坏校验、序号断裂、分段轮换、锁竞争。
  - `grid-runtime`：模拟 Adapter、确定性定时器与可注入失败的存储；完整买卖、撤改、停止、重启、多交易对资金竞争。
  - 资金与恢复路径覆盖：部分成交、重复/乱序事件、断线、拒单、未知下单结果、撤单成交竞态、共享资金竞争、日志或快照写入过程中的崩溃恢复。
  - 测试验证外部可观察行为和资产不变量，不机械复刻实现；模拟时间和事件可控，不用不稳定 `sleep` 代替确定性同步。

## 3. 文件职责与依赖

只在对应任务开始并获契约批准后创建有内容的新 crate，不预建空 crate。

| 路径 | 职责 |
| --- | --- |
| `Cargo.toml`（workspace.members） | 追加 `grid-store`、`grid-runtime`；依赖方向 `grid-runtime → grid-store → grid-core`、`grid-runtime → exchange-api` |
| `crates/grid-store/` | 追加事件日志、周期快照、`schema_version/seq/batch_id/校验和`、文件锁、恢复与损坏隔离；不实现交易策略 |
| `crates/grid-runtime/` | 每账户串行协调器、有界事件队列、生产提交闸门（先持久化意图再发外部动作）、异步任务与确定性定时器；模拟 Adapter 仅在测试支持 |
| `crates/grid-core/`、`crates/exchange-api/` | 保持现有公共接口；仅在契约变更后按方案做最小兼容调整 |
| `docs/superpowers/specs/2026-12-01-phase2-reliable-runtime-design.md` | Task 0 技术设计补遗（已批准 · 4 类契约已锁定，见补遗 §8/§9） |
| `docs/phase2-validation.md` | 实施后记录实际命令、结果及未验证边界 |
| `AGENTS.md` | 新增 crate 后更新工程事实与文档索引 |

依赖只允许 `grid-runtime → {grid-store, exchange-api, grid-core}`、`grid-store → grid-core`。核心保持平台无关。新增依赖的发布版本、feature 与 Rust 1.89 兼容性在实施时核验并记录；本计划不声称某组依赖已编译。金额全部按十进制字符串序列化。

## 4. 执行约定

每个任务遵循第一阶段计划 §3 的顺序：先写行为测试观察失败、再加最小实现、聚焦测试、审查差异、按提交主题提交，不夹带用户修改。全部验证使用 `--locked`（首次新依赖解析除外）。测试可用 `unwrap`/`expect` 简化已知样例构造；生产路径返回结构化错误。数值断言优先精确有限十进制样例，存在除法尾差时以本次实际量化单位为界并同时验证来源与成本守恒。

跨模块、公共接口、配置契约、存储、依赖变更先形成可审阅方案（Task 0）。任务内部出现新的业务、接口、资产或安全影响时，先说明差异并解决歧义，不继续猜测。

## 5. 任务清单

### Task 0：第二阶段技术设计补遗（已完成 · 4 类契约已批准锁定）
- [x] 产出 `docs/superpowers/specs/2026-12-01-phase2-reliable-runtime-design.md`，逐项锁定 4 类实现契约：①账本事件格式与 `DomainEvent` 映射；②快照/日志/校验和/恢复与崩溃窗口格式；③目录标识、权限与双锁；④阶段 2 运行时参数与所需配置字段子集（阶段 3/4 的 SDK 版本、命令拼写、日志轮转值明确列为「本阶段不固化」）。
- [x] 复核第一阶段 `AccountState`/`StrategyRuntime` Serde 形状与 `pending_buys_serde`；标注「本阶段无已发布生产快照、无旧快照迁移」的影响边界。
- [x] 把 4 类契约逐项交用户批准（2026-12-01 已按推荐批准）；**Task 1 起仍需按契约单独授权，不自动进入编码**。
- **验证**：文档与需求 §8/§13、技术设计 §8/§11.1 一致性；链接、引用、术语差异检查。
- **提交主题**：`docs(core): add phase two reliable-runtime design addendum (approved, contracts locked)`

### Task 1：`grid-store` 事件日志与快照格式（依赖 Task 0 契约 ①②批准）
- [ ] 实现追加事件日志（每行完整 + 换行 + `sync_all` 成功后应答）、批次事件、`schema_version/seq/batch_id/committed_at/payload_json/checksum_sha256` 编码与 SHA-256 校验；严格递增序号、未知版本拒绝、不自动迁移或跳过。
- [ ] 周期快照（临时文件 + 刷盘 + 原子替换 + 父目录同步）、最后序号、校验和、全部去重信息；中间无当前文件时回退上一有效快照与日志，不把文件缺失当空账户。
- [ ] 行为测试：完整行/半行/坏校验/序号断裂/中段损坏、原子替换失败保留旧恢复链。
- **验证**：`cargo test -p grid-store --locked`；`cargo clippy -p grid-store --all-targets --locked -- -D warnings`；`git diff --check`。
- **提交主题**：`feat(store): append-only journal, atomic snapshots and checksum`

### Task 2：`grid-store` 锁、分段轮换与恢复（依赖 Task 1）
- [ ] 数据根独占锁 + 账户锁（`File::try_lock`，保留句柄至退出，不用 PID 文件替代）；目录标识只接受 ASCII 字母数字 `_`/`-` 长度 1–64，禁止路径穿越；目录 0700、状态文件 0600。
- [ ] 日志段轮换（`last_seq+1` 命名、同步目录）、`quarantine/` 尾部隔离；只保留当前与上一快照及恢复所需段，确认覆盖关系后才清理；已完成批次与历史结算仍在快照，不随段清理丢失。
- [ ] 恢复：加载/锁定/校验账户本地状态；回放 `last_seq` 之后完整有效记录；`Stopping` 只继续停止、`Stopped` 不自动启动、`Ended` 只保留历史；费用待结算即使订单终结仍在恢复集合。
- **验证**：`cargo test -p grid-store --locked`（锁竞争、分段轮换、崩溃窗口表 §8.3 的 7 类崩溃点）；聚焦与受影响测试。
- **提交主题**：`feat(store): file locks, journal rotation and recovery`

### Task 3：`grid-runtime` 串行协调器与生产提交闸门（依赖 Task 0 契约 ③④批准）
- [ ] 每账户唯一串行状态决策入口；有界事件队列、确定性定时器、`std` 时间仅由显式注入或用可控模拟时间。
- [ ] 生产提交闸门：候选状态与领域事件先经 `grid-store` 持久化（意图及稳定客户端标识先于外部动作），提交确认后才安装状态并发送动作；提交失败保留原已提交状态、丢弃候选、禁止动作发送。复用第一阶段 `pre_send_check` 语义（权限、运行代次、有效期、共享资金），但由运行时而非测试驱动器持有账户级屏障。
- [ ] 保持 `grid-core`/`exchange-api` 公共接口不变；如需调整先形成方案。
- **验证**：`cargo test -p grid-runtime --locked`；提交闸门失败、未确认候选不安装、不发送；`cargo clippy -p grid-runtime --all-targets --locked -- -D warnings`。
- **提交主题**：`feat(runtime): per-account coordinator and persisted commit gate`

### Task 4：异步任务、模拟 Adapter 与已知订单恢复串接（依赖 Task 3）
- [ ] 网络/磁盘/日志由独立工作任务执行，结果重新进入协调器；不持同步锁跨 `.await`。
- [ ] 已知订单恢复串接 `query_order`/`order_fills`/`balances` 转成核心 `Observation`；订阅私有流后缓冲事件、查询已知订单及必要成交、核实余额和未决事项后才放行；事件无法连续覆盖时靠已知订单查询补齐，不凭「已重连」放行。
- [ ] 模拟 Adapter 与模拟时间可控；测试默认无法调用私有生产 API，默认运行配置不指向模拟端点。
- **验证**：`cargo test -p grid-runtime --locked`（完整买卖、撤改、停止、重启、多交易对资金竞争）；崩溃窗口与恢复不重复处理/不漏闭环。
- **提交主题**：`feat(runtime): async tasks, deterministic timers and known-order recovery`

### Task 5：崩溃窗口与重启证据、阶段验收与实际验证记录（依赖 Task 1–4）
- [ ] 真实文件 IO 证据覆盖：意图/预占未持久化、请求已准备未发送、下单接受响应未落账、成交落账后续提交缺失、撤单中崩溃、快照替换中崩溃、保留挂单退出后重启；断言资金、批次、订单、成交守恒，重复/乱序/迟到事件不重复记账。
- [ ] 全套验证：`cargo fmt --all -- --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo build --workspace --locked`、`cargo +1.89.0 check --workspace --all-targets --locked`、`git diff --check`；新增未跟踪文件单独空白检查。
- [ ] 产出 `docs/phase2-validation.md`，按 §11.1 分层登记实际命令与结果、未验证项与生产边界；按第 5 节验收追踪登记 A19–A20、A13–A16、A30–A32、A43–A46 的证据强度，不把未运行/部分执行写成通过。
- **验证**：完整 workspace 全套命令；文档清单与 `cargo test -- --list` 一致性；链接、引用、术语检查。
- **提交主题**：`docs(core): record phase two validation and recovery evidence`

### Task 6：契约维护（依赖 Task 5）
- [ ] 更新 `AGENTS.md` 工程事实（新增 crate、验证入口范围）与文档索引；仅工程事实，不复制业务规则；不得引用不存在的文件作为当前约束。
- **验证**：`git diff --check`；索引链接存在性。
- **提交主题**：`docs(core): update workspace facts and doc index for phase two`

## 6. 完成判据与下一阶段

第二阶段（阶段 2）仅在以下条件全部满足时完成：

- [x] Task 0 的 4 类契约经用户逐项批准；补遗状态由「草稿·待批准」更新为「已批准」并把锁定值写入补遗。

- [ ] 两个新 crate 可编译，通过适用的测试、格式、lint、构建检查；最低工具链有验证证据；新增依赖经核验后锁定 `Cargo.lock`。
- [ ] 提交闸门、快照、日志、校验和、锁、恢复与崩溃窗口按需求 §8.2 覆盖；任意边界崩溃后可恢复、不重复处理、不漏闭环；`grid-core`/`exchange-api` 接口兼容且既有行为不回归。
- [ ] 数量、成本、费用、预算守恒与资产不变量在真实文件 IO 场景仍成立；资金和恢复路径按 AGENTS.md §5 覆盖故障场景。
- [ ] 阶段验收记录与实际验证结果一致；未验证项（真实账户、实盘、部署、阶段 3/4 能力）明确登记，不表述为已通过。

之后进入第三阶段计划：按技术设计 §7.3 锁定并验证官方 `binance-sdk` 发布版本、协议映射与本地 HTTP/WS 模拟端点验收；再进入第四阶段：配置、控制、退出、状态和日志。阶段 3/4 的真实账户与实盘授权仍按 AGENTS.md §3 单独取得，不因本阶段实现交易能力而自动获得。
