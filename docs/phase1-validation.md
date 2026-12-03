# 新版阶段 1 验收与实际验证记录

日期：2026-12-02。依据需求 1.0、技术设计 1.0 与当前阶段 1 计划。本节是新版证据；下方历史记录仅证明旧实现，不映射到新版 A01–A23。

## 新版对象与结论

- 基线：`9247f4d`；分支 `feat/phase1-simplified`，用户指定的既有 worktree。开始时无未提交改动，基线 workspace 测试 361 passed / 0 failed。
- 工具链：rustc 1.94.1；另实际使用 1.89.0 检查 MSRV。依赖已缓存，以下 Cargo 命令实际添加 `--offline`，无依赖或锁文件变更。
- **新版阶段 1 本地验收完成**：Task 1–4 聚焦测试通过；全 workspace 398 项通过，格式、Clippy、构建与 MSRV 检查通过。用户确认的零活动买单参照已实现。该结论仅限本阶段纯决策及 REST 契约。
- 没有暂存、提交、推送、PR、合并或部署；未访问真实账户。新增代码未接生产运行入口。

## 实际命令与观察结果

| 命令 | 实际结果 |
| --- | --- |
| `cargo test -p grid-core --test polling_model --locked --offline` | 退出 0，5 passed |
| `cargo test -p grid-core --test polling_grid --locked --offline` | 退出 0，4 passed |
| `cargo test -p grid-core --test polling_plan --locked --offline` | 与 polling_model/grid 合并运行退出 0；20 passed |
| `cargo test -p exchange-api --test rest_contract --locked --offline` | 退出 0，5 passed |
| `cargo test -p adapter-binance --test mapping --test rest --locked --offline` | 最终全量输出对应目标：7 + 14 passed |
| `cargo check --workspace --all-targets --locked --offline` | 退出 0，全部 Adapter 实现者与旧消费者兼容 |
| `cargo test --workspace --locked --offline` | **退出 0；398 passed / 0 failed / 0 ignored / 0 filtered**，所有 workspace 测试及 doc-tests 完成 |
| `cargo fmt --all -- --check` | 退出 0 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出 0 |
| `cargo build --workspace --locked --offline` | 退出 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出 0 |
| `git diff --check` | 退出 0；未跟踪文件另逐一做 no-index 空白检查 |

历史过程：业务边界确认前的全量验收曾退出 101（395 passed / 1 failed），也曾执行过滤该用例的排查运行；这些都不是最终通过证据。用户确认后，扩展后的规划器测试先实际观察到 17 passed / 3 failed，补齐持久化参照分支后 20 passed；最终无过滤的全量结果以上表为准。

## 已确认并实现：零活动买单的最低参照

用户于 2026-12-02 经示例解释后确认：首次启动按买一选格；首次铺单后，若没有活动买单和本轮已准备的原格返买，沿用持久化的已准备买单最低点，从它下一格向下补。原格返买不受该向下规则限制；有活动买单时仍以当前最低活动买点为参照。

实现使用现有 `lowest_buy_index`，成功准备买单才向下更新。预算不足、越界或无合法候选不会清空参照；JSON 往返重启沿用，不重新按新盘口选启动买点。需求 §5.1/§12 和技术设计 §4.1/§6.1 已登记本次确认。

`zero_active_buys_continue_below_persisted_reference` 验证原 940/930 买单全成交后产生 2 笔有来源卖单，并补 920/910；新增用例验证预算等待后 JSON 重启、盘口变为 955 仍补 920/910、重复轮询不重复补买、全部人工撤单后向下补及到 900 后不越界。原格返买和首次选格回归仍通过。独立只读复核未发现本轮范围内问题。

## 新版实际覆盖

| 场景 | 证据及边界 |
| --- | --- |
| A01–A03、A10 | `polling_grid` 等差/等比/规范化与静态卖量；`polling_plan` 首次选格、候选不足和零候选等待 |
| A04–A07、A23 | 买入事实完整后卖单；有剩余活动买点时多笔成交只算一次总缺口；卖完原格返买及重启去重；人工撤买原格跳过；零活动沿用持久化参照、JSON 重启及下边界均有回归 |
| A08–A09 | `polling_model` 0.100 成交、0.0001 BTC 费用→0.0999；None→Some 不重复数量；BNB 原币 JSON 往返；`rest_contract` 真实标准事实转换到 planner |
| A11–A12 | 只撤旧、下一轮终态且明细齐才替换；替换只承接剩余固定计划卖量；同价/更高/未到时不撤，价格向上对齐 |
| A17 | 实际买入 quote 成本，不按净到账重算；部分卖出不释放整批成本；预算190.23、成本92拒绝新增98.28；预算不拦有来源卖单 |
| A18–A19 | 手工单不认领、不计数、不撤；越界暂停买入、继续有来源卖出 |
| A22 | 动作价格由唯一输入盘口固定，返回后盘口变化不改动作；原生 LIMIT_MAKER 本地 HTTP 断言。完整运行时顺序由阶段2/3交付 |
| 持久化事实与资产保护 | 策略状态 JSON 往返，序号持续，费用原币保留；冲突/超额事实、重复批次引用和卖单身份、坏索引与ID复用返回结构化错误 |
| REST 契约 | openOrders 显式标的；动态分发；脚本耗尽报错；Found/NotFound/Err；Accepted/明确拒绝/未知；缺费用和分页；两种实际模拟符号映射共用决策 |

补充修复均先观察失败再修改：明确拒单原格重试、终态待明细不占活动名额、PENDING_CANCEL 不误终态、HTTP200缺累计字段不补零、坏状态索引及重复来源保护。独立只读审查发现的问题已按回归修复；本次确认的零活动参照也已实现并回归通过。

官方协议于本次实现时核验：[REST openOrders](https://github.com/binance/binance-spot-api-docs/blob/master/rest-api.md#current-open-orders-user_data)、[订单状态](https://github.com/binance/binance-spot-api-docs/blob/master/enums.md#order-status-status)。`PENDING_CANCEL` 目前官方标记 unused，观察到时保守映射为非终态，不确认已撤销。没有写死新增限频阈值。

## 临时旧入口与后续边界

旧 `strategy/fees/funds/risk/settlement`、ExchangeAdapter 的 `subscribe/estimate_fees`、旧 grid-runtime 协调/恢复/事件账本和 Binance WS 仍为既有消费者保留；新 polling 不调用这些接口。阶段 3 切换消费者后统一清理，不允许两条策略路径同时管理同一订单。

本阶段只有纯事实/规划及 REST 契约。阶段 2 的账户 JSON 原子存储、主循环、提交前保存/失败隔离/停止恢复，以及阶段 3 的运行入口和全场景本地 HTTP 闭环，均未在本次实现。不能把纯状态 JSON 往返称作文件持久化完成，也不能把模拟 maker 测试称作真实账户验证。

---

# 历史记录：旧版第一阶段验收与实际验证

本记录只登记实际检查和本地模拟验证。历史记录保存在 Git 中；第七轮曾有 203 个测试通过，对合并后的 main 独立审查仍发现两项数量合法性边界缺陷；旧的完成结论不能作为当前正确性的证明。

## 1. 本轮对象

| 项目 | 实际状态 |
| --- | --- |
| 日期 | 2026-12-01 |
| 分支 | `fix/phase1-review-round8` |
| 基线 | `c2be57c`，本地 main 的第七轮修复合并提交；未向远端查询新状态 |
| 工作区 | 本轮修改已按用户授权提交；推送、PR、合并与部署需单独授权，实际 Git 状态以提交历史为准 |
| 工具链 | cargo / rustc 1.94.1；额外检查 MSRV 1.89.0 |
| workspace | `grid-core`、`exchange-api`；无真实交易所、账户或网络访问 |

## 2. 实际验证

以下为最终检查结果，不把中途失败算作通过。

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace --locked` | 退出码 0；205 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件空白检查 | 本轮无新增文件；已跟踪文件由 `git diff --check` 覆盖 |

修复过程：对 main 的独立只读审查发现两项数量合法性边界缺陷；两项正式回归先观察到失败（0 数量买单动作、静态检查对 0 计划卖量返回 Ready），修复后转绿。另补「规则修复后可重新补买」的确定性恢复断言。最终整仓检查以上表为准。

## 3. 测试清单

数量来自最终整仓测试的实际输出。所有时间、标识和成交事实显式注入，不依赖 sleep、真实凭证或交易所。

| 测试文件（均位于 crates/ 下） | 数量 |
| --- | --- |
| `grid-core/tests/amounts.rs` | 9 |
| `grid-core/tests/funds.rs` | 12 |
| `grid-core/tests/grid.rs` | 5 |
| `grid-core/tests/lifecycle.rs` | 11 |
| `grid-core/tests/orders.rs` | 7 |
| `grid-core/tests/repricing.rs` | 23 |
| `grid-core/tests/review_round4.rs` | 41 |
| `grid-core/tests/risk.rs` | 7 |
| `grid-core/tests/settlement.rs` | 9 |
| `grid-core/tests/strategy.rs` | 36 |
| `exchange-api/tests/adapter_contract.rs` | 13 |
| `exchange-api/tests/closed_loop.rs` | 32 |
| **合计** | **205** |

另有两个 lib 测试和两个 doc-test，各 0 项。较第七轮基线新增 2 项回归（grid 1、strategy 1），未删除或放宽既有断言，未增加依赖、事件字段或状态字段。

## 4. 第八轮审查修复与证据

对 `main`（`c2be57c`）的独立只读审查重新读取核心源码，并在 `/tmp` 独立项目构造复现；生产路径基线（无网络/IO/墙钟/凭证/panic/f64/lint 抑制）干净。确认两项 🟡 Medium、一项 🟢 Low，未发现 🔴 High。

| 问题 | 本轮处理与回归 |
| --- | --- |
| `replenish` 未校验补买数量合法性，可输出 0 数量买单 | 数量按步长对齐后校验 `> 0`、`min_qty/max_qty` 及名义额范围；不满足时保留缺口、发出 `Waiting(Rules)`、不输出动作也不占用去重标记。回归覆盖 0 数量拒绝与规则修复后重新补买 |
| `check_static_profit` 在计划卖量为 0 时按账面估值放行 | 逐格校验 `planned_sell > 0` 且不低于 `min_qty`，否则返回带 `GridId` 的 `RuleViolation`。回归覆盖 `L=100,U=400,N=1`、步长 1、100% 留币的边界配置 |

🟢 Low（`BalanceSnapshot` 对所有资产统一使用 `QuoteAmount` 计价币金额类型）仅类型语义、无正确性影响，按审查结论保持不动。两项修复均先以失败回归复现，再实施最小改动；未改公共数值接口 `estimate_sell`（其 `planned_sell=0` 由调用方显式处理），避免影响既有数值测试与驱动器装配。

另已复核未发现问题的范围：跨运行迟到 ACK 的双重校验、补买占位被 Canceled 消费后改补其他格（需求 A26）、轮次逐代次关闭条件、身份合并防冲突/防擦除、停止恢复与查询去重、驱动器提交闸门与守恒断言。第七轮及更早修复证据保留在 Git 历史；旧的通过结论不替代本轮检查。

## 5. 验收追踪与边界

| 范围 / 需求编号 | 当前证据与结论 |
| --- | --- |
| 价格表、启动选格：A01–A03、A66、A68 | grid / strategy 核心测试；真实运行入口未实施 |
| 买卖闭环、底补、返买、去重：A04–A06、A12、A23、A25–A29、A78 | strategy / repricing / review_round4；两轮全量成交跨层路径有证据 |
| 来源、费用、留币和舍入：A07–A09、A17、A40、A47–A49、A73–A76 | settlement / fees 领域数值覆盖；通用留币策略装配仍为部分覆盖 |
| 共享资金、权限：A10–A11、A24、A34、A79 | funds / risk / closed_loop；完整配置默认值和拒绝逻辑后续 |
| 固定区间、已有单：A18、A69 | grid / strategy / risk 核心覆盖 |
| maker、追价、撤改：A35–A39、A42、A67、A70 | repricing 及模拟 Adapter 契约；真实协议和退避调度后续 |
| 归属与恢复：A13–A16、A22、A30–A32、A41、A43–A46、A57 | 身份、观察合并及状态转换部分覆盖；真实恢复流程后续 |
| Adapter 扩展：A21 | 统一契约和依赖方向；真实新增 Adapter 接入未实施 |
| 健康与屏障：A33、A71–A72 | risk / lifecycle / closed_loop；心跳、异步竞态与磁盘恢复后续 |
| 外部订单、旧资产：A54、A56 | strategy / lifecycle 领域隔离；运行入口后续 |
| 文件恢复：A19–A20 | 未实施，第二阶段 |
| 配置、日志、视图、命令：A50–A53、A55、A58–A60 | 未实施，运行入口阶段 |
| 停止与退出：A61–A65、A77 | 屏障和状态转换部分覆盖；信号、退出模式及等待上限后续 |

连续两轮实际资金集成限定全量成交、显式零计价币买费、零留币比例及实际计价币卖费。正比例留币、其他费用资产及部分成交结算目前由领域数值测试覆盖，不能宣称已全部接入策略跨层装配。完整路径中的部分成交撤改验证核心状态机，不等于该路径已完成逐笔资金集成。

Query Found 当前只确认订单身份，成交状态和明细仍须另外输入。提交闸门只证明候选提交前以及已置位故障屏障时不会发送或预占；未模拟持久化预占、发送中途崩溃、异步竞态或完整进程恢复。测试驱动器不是生产 executor。

当前长本地请求 ID 不能直接作为 Binance 客户端订单字段；真实 Adapter 仍须按技术设计编码并保存稳定关联。内部事件和序列化状态契约有调整，没有旧快照迁移；本阶段尚无已发布的生产快照。

## 6. 完成判据

本轮已确认缺陷完成修复，适用的本地测试、lint、构建和 MSRV 检查通过。整体阶段仍以实施计划及上表实际覆盖边界为准：不能把 205 个测试通过表述为全部需求、全部跨层路径、真实交易、持久化或运行系统已经完成。

本地检查不能替代远端 CI、人类审阅或生产验收。截至本次提交，没有访问账户、真实下单、撤单、推送、创建 PR、合并或部署。

## 7. 复现

在包含本轮提交的分支或合并后的 `main` 上执行：

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo +1.89.0 check --workspace --all-targets --locked
git diff --check
```

本轮无新增文件；`git diff --check` 覆盖全部已跟踪改动。
