# 第二阶段：单状态文件与 REST 轮询运行时实施计划

> **For agentic workers:** 使用 `superpowers:executing-plans` 按任务执行。任务状态与下一步统一维护在[开发规划](../../development-plan.md)；本文件只保留实施步骤与验收要求，提交与其他操作遵守会话授权。

**Goal:** 用一个账户 JSON 状态文件和一个两段式主循环完成策略运行、重启续跑及停止，不依赖事件账本、私有流和独立恢复。

**Architecture:** 顺序查询每个交易对，完整收集状态后调用阶段 1 的纯决策，再保存本轮全部订单意图并逐笔执行；保留每笔已发生结果。重启和停止都进入同一轮询入口，只改变可生成的动作。

**Tech Stack:** Rust 2024 / MSRV 1.89、Serde JSON、标准库文件锁/刷盘/原子替换、已有 Tokio；网络测试使用内存 Mock，故障测试使用临时目录和注入时钟。

---

## 1. 依据、前置条件与边界

- 本版日期：2026-12-02；替代本文件旧“文件账本与账户协调器”任务清单；历史状态和阶段 2 补遗不代表新任务完成。
- 真源：[需求 1.0](../specs/2026-11-30-spot-grid-requirements.md) §5–§10；[技术设计 1.0](../specs/2026-11-30-spot-grid-technical-design.md) §4、§6–§10。
- 前置：[阶段 1](2026-11-30-phase1-core-and-adapter.md)的模型、纯规划器和 REST 契约通过相应验证；不沿用旧事件驱动器作为新生产流程。
- 编写基线为 `5d88cd41` 上的旧实现；[阶段 2 验证记录](../../phase2-validation.md)保留历史证据，本版实施后单独登记命令与基线。
- 本阶段不提供生产账户连接、CLI 或部署，不运行 Testnet。

## 2. 文件职责与切换方式

| 路径 | 处理 |
| --- | --- |
| `crates/grid-store/src/{state_file,error,lib}.rs` | 实施时创建 `state_file.rs`，提供 JSON 状态读写、版本/身份校验和原子保存 |
| `crates/grid-store/src/layout.rs` | 复用标识校验、目录权限和独占锁；账户路径不再按单个交易对分文件 |
| `crates/grid-store/tests/{state_file,atomic_save}.rs` | 实施时创建，验证状态文件与故障边界 |
| `crates/grid-runtime/src/{poller,executor}.rs` | 实施时创建：单轮查询/规划和按意图执行；不实现私有流或恢复线程 |
| `crates/grid-runtime/src/{clock,error,lib}.rs` | 显式时间、错误和新入口导出；旧入口暂留到阶段 3 切换 |
| `crates/grid-runtime/tests/{polling_cycle,polling_restart,polling_stop}.rs` | 实施时创建，验证同一主循环的运行、崩溃和停止 |
| `crates/grid-runtime/tests/support/mock_adapter.rs` | 扩展 REST 脚本和调用记录，不共享旧事件驱动器算法 |
| `crates/grid-store/src/{journal,record,segments,checksum,ledger,snapshot}.rs`、`crates/grid-runtime/src/{persist,recovery,coordinator,tasks}.rs` | 旧消费者切换后由阶段 3 清理，旧日志格式不能当新版 JSON 读取 |

不自动迁移、删除或覆盖已存在的旧日志/快照。新入口检测到旧格式目录时明确报告不兼容并停止；若需要导入真实旧状态，先另定资产及订单映射方案。本计划不执行数据迁移。

## 3. 执行约定

每个任务先补能暴露所述行为的测试，再观察相关失败、实现、聚焦验证和自审。下列命令是执行要求，实际结果见对应验证记录。用临时目录，不读取用户真实状态或凭证。

### Task 1：账户状态文件与原子提交

**Files:** `crates/grid-store/src/{state_file,layout,error,lib}.rs`、`crates/grid-store/tests/{state_file,atomic_save}.rs`。

- 定义带 `schema_version`、账户身份、按交易对分组内容的状态负载。JSON 解析、未知版本、错误账户、无效路径标识和不完整必要字段均报错；缺失状态不自动重建有运行历史的账户。
- 区分明确首次初始化与已有账户状态丢失：初始化必须显式走新建分支，非空旧目录或已初始化的运行记录不能因 `state.json` 缺失变成空仓。停止标记、固定网格和未完成后继动作往返不丢失。
- 持有独占运行锁直至退出；验证同目录第二实例无法写入，不能用删除锁文件解除锁。状态目录和文件设置最小访问权限。
- 在同目录临时文件写完整 JSON → `sync_all` → rename 原子替换 → 同步父目录；失败返回持久化错误，禁止相应后续交易提交。未确认临时文件不能覆盖有效状态或自动当作最新状态。
- 故障点测试分别在写临时文件、刷盘、rename 前后、目录同步失败时注入中断；重新读取要么得到完整旧状态，要么完整新状态，不出现半份状态。rename 后但确认失败时退出交易，重启读取实际文件核实。
- 执行 `cargo test -p grid-store --test state_file --test atomic_save --locked`：版本、丢失、损坏、锁和原子保存用例通过。

**建议提交主题：** `refactor(store): persist one atomic json state per account`。实际提交以会话授权为准。

### Task 2：只读查询段与逐轮协调

**Files:** `crates/grid-runtime/src/{poller,clock,error,lib}.rs`、`crates/grid-runtime/tests/polling_cycle.rs`、`tests/support/mock_adapter.rs`。

- 建立单轮入口，显式接收账户状态、Adapter、时间和配置。正常启动、重启、停止都调用它，不保留生产 `recover_known_orders` 的另一套协调步骤。
- 每交易对查询 `open_orders`，匹配前缀与本地意图；查询本地已知但列表未出现的订单最终状态和所需成交明细。仅相似前缀、没有可证明网格关系的订单不能猜测认领或撤销，应报告归属异常。
- 同一交易对状态段完成前不下单；在查询状态阶段取一次本轮盘口，后续规划/护栏/提交共用。不在每个订单校验内再次请求盘口；不使用上一轮缓存冒充本轮快照。
- 成交明细遍历所有分页，校验游标前进、完整性、订单身份及数量覆盖；缺费用只保留待补事实和原订单，不以零手续费生成卖量。
- 成功查询到的事实可保存，但状态段查询失败时不基于不完整集合计算缺口或提交新单；跳过该交易对并继续其他对。
- 为每个 REST future 设置请求超时。记录每交易对下一次到期时间；未到期跳过，不在处理 A 时睡眠阻塞已到期的 B。轮询周期不能承诺小于所有顺序请求的实际耗时。
- 测试查询完成后才生成候选计划，查询段 POST/DELETE 为零；单交易对每轮恰一次盘口；A 超时后 B 被处理；同一轮多买单终结只形成一个总缺口。首笔实际下单前的端到端顺序由 Task 3 补证。
- 执行 `cargo test -p grid-runtime --test polling_cycle --locked`，覆盖 A16、A18、A19、A22、A23。

**建议提交主题：** `refactor(runtime): collect rest observations before planning each cycle`。

### Task 3：先保存意图再执行动作

**Files:** `crates/grid-runtime/src/{poller,executor,error}.rs`、`crates/grid-runtime/tests/polling_cycle.rs`、`crates/grid-runtime/tests/polling_restart.rs`。

- 一次规划本轮动作，先检查停止标记、批次来源、规则、区间和预算；同一笔活动/未知/待发买单的占用只能计一次。预算不足不阻断合法卖单。
- 分配并原子保存本轮全部新 ID 与完整提交参数，再发送第一笔请求。存储失败时调用记录中 POST/DELETE 数量为零。
- “统一下单”表示固定动作清单后依序发请求，不是 Binance 原子批量事务。每笔结果分别记录；后续失败不能回滚已接受订单或丢掉前序回执。
- 每笔交易请求结果落到状态：确认、明确拒绝、待核实。无法解析/请求超时均不能清空意图，后续动作保存失败则停止进一步提交并等待下轮/重启核实。
- 明确 maker 拒单本轮不再发；下一轮只用新一轮盘口重算卖价，买价保持原格价。未知请求仍按保存的原 ID/原参数查询，不能和普通拒单混在一起重发。
- 追价撤旧本轮不挂替换；下一轮查到旧单终态、完整成交后只挂剩余计划量。撤单回执未知或旧单仍活动时保持占位。
- 写入前崩溃、写入后发送前崩溃、接受后回执前崩溃、部分动作完成后崩溃，重启同一入口均不能产生第二笔相同业务订单。
- 执行 `cargo test -p grid-runtime --test polling_cycle --test polling_restart --locked`，覆盖 A13、A14、A17、A22、A23。

**建议提交主题：** `refactor(runtime): save order intents before sequential execution`。

### Task 4：未知结果和同 ID 重试的协议边界

**Files:** `crates/grid-runtime/src/{poller,executor}.rs`、`crates/grid-runtime/tests/polling_restart.rs`；如需补充协议事实，仅修改现有技术设计的对应段落。

- 对 `Prepared` 或 `Unknown` 都先查原 ID，Found 后按真实状态认领；一次或多次 NotFound 不直接释放预算、不补另一格、不用新 ID 重发。
- 已核实 Binance 官方边界：`newClientOrderId` 只要求未结订单中唯一，同 ID 只有前单已成交后才可能再次被接受；查单 `-2013` 仅表示订单不存在，`-2026` 还可能是 90 天前无成交的已归档取消/过期单；`myTrades` 可不传 `orderId` 查询账户成交，但不支持按 client ID 筛选，响应也不含 client ID；未知 `orderId` 时，空的最近成交页不能证明该 client ID 无成交。
- 将证据和处置写回技术设计：本阶段不实现自动同 ID 重试，也不自行指定轮数阈值；在无法证明“未提交且无成交”前持续保留原 ID、占位和预算，等待后续可核实事实或人工处理。
- 测试交易所已成交但查询暂滞后的多轮场景：连续两轮 NotFound 保留 Unknown 原 ID，第三轮 Found + 完整成交明细后认领为 Filled，期间不重下、不遗忘停止状态。
- 执行 `cargo test -p grid-runtime --test polling_restart --locked`，逐项登记 A13 的证据和未覆盖边界。

**建议提交主题：** `fix(runtime): keep unknown orders reserved until verified`。

### Task 5：停止与普通重启复用同一入口

**Files:** `crates/grid-runtime/src/executor.rs`（停止控制与执行器）、复用 `crates/grid-runtime/src/poller.rs`、`crates/grid-runtime/tests/{polling_stop,polling_restart}.rs`。

- 先保存策略 `Stopping`，再撤本策略订单。查询和撤单可以继续，所有新买/新卖/替换意图禁止发送；未知下单身份不能因停止被删除。
- 确认全部订单终结并保存期间成交后标 `Stopped`；网络错误、未知结果或保存失败时维持 `Stopping`，不能报告停止完成。
- 重启后 `Stopping` 继续同一查询/撤单逻辑，`Stopped` 不挂单；其他交易对仍正常轮询。
- 普通重启保留有效旧买单和卖单，不沿用旧设计的“撤旧买单重排”；停机期间终结订单只补缺失后继动作，不模拟不存在的连续交易。
- 测试 A14、A15、A16，并覆盖停止中买入成交、撤卖单时再成交、结果未知下单后停止、保存停止标记后立即重启。
- 执行 `cargo test -p grid-runtime --test polling_stop --test polling_restart --locked`。

**建议提交主题：** `refactor(runtime): continue polling through stop and restart`。

### Task 6：阶段验收

**Files:** `docs/phase2-validation.md`、实施涉及的代码和测试。

- 记录同一入口下的正常循环、重启、停止、失败隔离和原子存储证据，旧日志格式验证另列历史，不写成新状态文件已验证。
- 检查无私有流、事件回放或单独恢复入口参与新运行路径；旧入口待阶段 3 清理时明确列出。
- 运行 `cargo fmt --all -- --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo build --workspace --locked`、`cargo +1.89.0 check --workspace --all-targets --locked`、`git diff --check`。

## 4. 完成判据与交接

- 状态文件完整性和持久化先于请求成立。
- 运行/重启/停止使用同一个主循环，A13 未决契约有明确处置。
- 多交易对请求失败隔离、预算和净来源不变量成立。
- 新旧存储隔离，不自动删除或猜测迁移。
- 本地验证按实际命令登记；无真实账户操作。

完成后进入[阶段 3](2026-12-02-phase3-binance-adapter.md)：补全并验证 Binance REST，接运行入口，清理旧代码并覆盖全部 A01–A23。

## 5. 整体审查修复实施步骤（2026-12-03）

用户已要求修复整体审查发现的五项问题。本节沿用需求 §8–§9 和技术设计 §4.3、§10，不新增业务规则、配置字段或状态版本；进度仍只维护在开发规划。

1. **持久化语义与账户屏障**：先在 `polling_plan` / `polling_restart` 加入 Idle 仍引用活动买单、方向/目标格错误、批次占用不一致及多交易对账户错归属的回归，观察失败。由核心提供不依赖当前交易规则的状态关系校验；运行时打开时校验全账户，运行前按全部配置核对来源/指纹，任何损坏在首个 REST/POST/DELETE 前拒绝。普通 Adapter 请求失败继续按交易对隔离。验证原正常重启、零成交拒单历史、批次完成返买仍可运行。
2. **规则变化与停止**：为 `polling_stop` 增加当前最小数量/名义金额收紧仍撤原单并保存期间成交的回归；为 `polling_plan` 覆盖新动作非法时保留来源。首次无订单运行保留全网格静态校验；已有订单的运行期只对新动作使用当前规则，不让新单静态限制阻止事实归并或停止撤单。
3. **目录持久化**：在 `state_file` 覆盖多级新数据根路径。沿最近已存在祖先逐级创建缺失目录，每级同步自身与父目录；保持已有目录内容/权限、独占锁和失败即不放行交易的行为。用确定性同步调用记录核验祖先目录项，不将模拟验证写成真实断电实验。
4. **挂单计时**：在 `polling_restart` 使用注入时钟，使规划与实际提交确认相差 4 秒；断言新卖单实际挂出未满追价等待时间时不撤，满时才撤。接受回执保存时更新 `listed_at`，未知请求首次查询到活动单时从确认时保守计时，避免重启后把规划耗时算成真实挂单时间；不重复重置已确认订单。
5. **验收与交付**：先运行新增聚焦回归，再执行全 workspace 测试、格式、Clippy、构建和 Rust 1.89 检查；独立复核修复与兼容边界，结果追加到阶段 2 验证记录，任务状态只更新开发规划。差异审查后按既有授权本地提交，不推送、不接入真实账户。

## 6. 二次复核修复步骤（2026-12-03）

沿用上述恢复、配置及持久化契约；不改变 JSON 格式、交易参数或真实账户授权。

1. **成交来源**：在 `polling_plan` 和 `polling_restart` 保存正常待卖状态后，分别破坏原委托数量、成交身份、重复成交和最终累计；先观察恢复放行的回归失败。核心在状态关系校验之前重验每笔订单成交事实及数量上界，恢复必须报 `InvalidState`，不能发起 Adapter 请求。
2. **账户配置**：在后排序策略中分别设置零初始买单数、零单格金额和零预算，断言首个请求前返回 `InvalidState`，实例进入重开屏障。由核心公开既有纯配置校验，运行时预检复用，保留普通查询失败隔离。
3. **运行期返买**：覆盖旧买价仍合法、旧目标不整除新 tick，但实际卖价向上取整后合法的返买；同时覆盖盘口抬高后名义金额恢复合法。未来卖腿预检复用实际卖单定价，不改固定目标或首次静态网格验证。
4. **目录兼容及失败重试**：以真实权限测试覆盖可遍历不可读祖先下的初始化；用同步回调注入账户目录自身及父目录失败，断言重试成功前已确认账户、交易所和根目录。持久化边界须明确，不忽略同步错误、不修改外部权限，保留多级创建和中断重试证据。
5. **验收**：运行新增聚焦测试并观察由失败转通过，再执行 workspace 测试、格式、Clippy、构建、MSRV 和差异检查；验证结果记入阶段 2 验证记录，进度只记开发规划，按逻辑变更创建本地提交。

## 7. 按启动数据目录收敛初始化（2026-12-03）

用户明确数据目录由启动时提供，可为进程当前目录；无权限直接返回错误，不增加权限配置或持久化边界参数。本节取代 §5–§6 中向数据根以上同步祖先目录的要求。

1. `StateFile::initialize` 保持现有参数和缺失目录创建行为，以传入的数据目录作为操作范围。相对路径沿用进程当前目录；只同步数据目录及其内部交易所、账户目录，不向父目录或文件系统根扩展。数据目录自身在外层目录中的目录项由启动环境负责，程序不承诺外层路径的断电持久性。
2. 修改原祖先同步单元测试，验证仅确认传入目录、同步失败直接返回和重试再次确认；保留账户目录失败后重试同步父目录的回归。新增真实权限测试：外层目录只有遍历权限仍可初始化，数据目录不可写则直接报错。
3. 用隔离子进程验证 `.` 和相对数据目录的初始化、保存及重开，不修改测试进程全局当前目录。运行存储聚焦测试及适用 workspace 检查，更新技术设计、验证记录和开发规划，创建本地提交，不推送。
