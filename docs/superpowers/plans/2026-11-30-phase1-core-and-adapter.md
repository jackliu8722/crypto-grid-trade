# 第一阶段：现货网格核心与模拟 Adapter 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 建立可离线验证的 Rust 核心和统一 Adapter 契约，证明多交易对现货网格、利润囤币、资金隔离及订单闭环满足已确认需求。

**Architecture:** `grid-core` 接收显式事件和时间，生成候选状态、领域事件及外部动作；不直接读写文件或访问网络。`exchange-api` 定义对象安全的标准接口，并以测试支持中的模拟实现验证契约。测试驱动器代替尚未实现的账户协调器，仅在模拟提交确认后安装候选状态和发送动作。

**Tech Stack:** Rust 2024、最低 Rust 1.89、Cargo workspace、`rust_decimal`、Serde；模拟 Adapter 的异步契约测试按需使用 Tokio。

---

## 1. 依据、范围与当前事实

- 业务真源：[现货网格需求 v0.14](../specs/2026-11-30-spot-grid-requirements.md)。
- 技术真源：[现货网格技术设计 v0.2](../specs/2026-11-30-spot-grid-technical-design.md)。
- 项目契约：[AGENTS.md](../../../AGENTS.md)。
- 2026-11-30 用户在设计审阅后同意进入第一阶段实施计划；本计划不调整已确认的业务规则。
- 编写时仓库只有文档，没有 `Cargo.toml`、生产代码或可执行的 Rust 测试。下面所有复选框、测试及命令都是待实施内容，不是验证结果。
- 本次只形成计划；实施过程中沿任务顺序验证、审查和提交，不要求用户重复确认已经批准的业务规则。

### 阶段交付边界

| 本阶段交付 | 后续阶段负责 |
| --- | --- |
| 实际有内容的 `grid-core`、`exchange-api` 两个 crate | `grid-store`、`grid-runtime`、`adapter-binance`、`grid-app` |
| 标准身份、金额、归属、订单、意图和份额模型 | 文件格式及磁盘提交、锁、快照、真实恢复 |
| 网格生成、选格、数量维护、买卖及结算状态转换 | 网络任务调度、真实连接、限频与退避计时执行 |
| 费用、留币、资产成本守恒、预算与共享预占 | 封装官方 `binance-sdk`、协议映射、生产凭证及账户权限 |
| 核心停止、错误屏障及新运行转换 | TOML、CLI、控制 socket、日志轮转及状态美化 |
| 测试支持中的模拟 Adapter 和闭环驱动器 | 进程信号、退出等待、离线状态缓存 |

停止及恢复的**领域语义**本阶段验证；真实文件崩溃、服务重连和进程退出不在本阶段宣称完成。永续仅保留 `MarketKind` 和能力检查边界，不加入保证金、资金费或仓位模型。

## 2. 文件职责与依赖

只在对应任务开始时创建有内容的文件，不预建其余四个空 crate。

| 路径 | 职责 |
| --- | --- |
| `Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml`、`.gitignore` | workspace、锁定依赖、最低工具链、构建目录排除 |
| `crates/grid-core/Cargo.toml`、`src/lib.rs` | 纯核心 crate 和公开模块 |
| `crates/grid-core/src/model/mod.rs` | 领域模型导出 |
| `crates/grid-core/src/model/{ids,amount,market,order,batch,event,state}.rs` | 身份、金额、市场规则、订单、资产份额、输入输出和账户状态 |
| `crates/grid-core/src/{grid,fees,settlement,funds,risk,strategy}.rs` | 六个业务单元；各文件只有对应职责 |
| `crates/grid-core/tests/support/mod.rs` | 小型构造函数和不变量断言；不实现另一套策略算法 |
| `crates/grid-core/tests/{amounts,grid,settlement,funds,risk,orders,strategy,repricing,lifecycle}.rs` | 按行为组织的核心测试 |
| `crates/exchange-api/Cargo.toml`、`src/lib.rs`、`src/{adapter,types}.rs` | 标准 Adapter、结果和事件契约 |
| `crates/exchange-api/tests/support/{mod,mock_adapter,driver}.rs` | 受控响应、显式时间和提交闸门；只编译到测试 |
| `crates/exchange-api/tests/{adapter_contract,closed_loop}.rs` | 动态分发契约及完整闭环场景 |
| `docs/phase1-validation.md` | 实施后记录实际命令、结果及未验证边界 |
| `AGENTS.md` | 工程建立后更新当前事实与文档索引 |

依赖只允许 `exchange-api → grid-core`；核心没有 Tokio、HTTP、文件系统、环境变量或真实时钟。先按需引入 `rust_decimal` 和 Serde；Tokio 仅在 `exchange-api` 的 dev-dependencies 中使用。阶段内不需要 HTTP、签名、TOML、CLI、日志框架或随机测试库。

金额全部按十进制字符串序列化。公开类型先满足本阶段调用方，不预先扩展为通用交易框架；Adapter 的最低能力仍完整保留技术设计第 7.1 节的接口。

后续 `adapter-binance` 封装官方 `binance-sdk`；SDK 类型不进入本阶段两个 crate 的公共接口。第一阶段不增加 SDK 依赖，Task 9 的模拟实现继续验证标准契约。第三阶段按技术设计第 7.3 节验证发布版本、最低工具链、精度、maker、重试控制及本地模拟端点，不另行开发通用签名或网络协议层。

## 3. 执行约定

每个任务遵循以下顺序，任务内部每个测试场景单独完成一轮：

1. 写指定行为测试，运行并观察与预期相关的失败；不能把依赖下载失败当作有效失败证据。
2. 添加实现所需的最小类型、状态转换或数值算法；不通过删除断言或改宽容差消除失败。
3. 运行该任务的聚焦测试，修复后再运行已受影响的测试。
4. 审查本任务差异，按列出的提交主题提交任务相关文件，不夹带用户修改。

初建工程且还没有 lockfile 时允许用未加 `--locked` 的 Cargo 命令完成首次依赖解析，生成后全部验证使用 `--locked`。具体依赖版本须在实施时核验官方兼容性并记录；本计划不声称某组依赖已经编译。

测试可使用 `unwrap` / `expect` 简化已知样例的构造；生产路径返回结构化错误。数值断言优先使用精确有限十进制样例；存在除法尾差时，以本次实际量化单位为界，并同时验证来源和成本守恒。

## 4. 任务清单

### Task 1：建立工程与精确金额边界

**文件：** 根工程文件；`grid-core/Cargo.toml`、`src/lib.rs`、`model/mod.rs`、`model/amount.rs`、`tests/amounts.rs`。

- [x] 创建仅包含 `crates/grid-core` 的 workspace；设置 `edition = "2024"`、`rust-version = "1.89"`、resolver 3，工具链文件使用 `stable`、minimal profile 和 rustfmt/clippy；`rust-version` 保留 1.89 作为 MSRV 下界，由 Task 11 的 `cargo +1.89.0 check --workspace --all-targets --locked` 显式验证。不替换机器全局工具链。
- [x] 添加 `Price`、`BaseQty`、`QuoteAmount`、`QuotePnl`、`RetentionRatio` newtype、`AmountError`、checked 运算和字符串 Serde；测试使用 `serde_json` dev-dependency。构造规则：价格为正、资产量非负、损益 `QuotePnl` 允许负数、留币比例在 `[0,1]`；不同单位不能隐式相加，币种一致性由所属标的校验。
- [x] 写并运行 `amounts` 测试：`0.1 + 0.2 = 0.3`；比例 0/0.5/1 合法，负数和大于 1 拒绝；除零和溢出返回错误；JSON 序列化保持字符串，数值 token 输入拒绝。
- [x] 实现向上价格对齐和向下数量对齐，测试非十次幂步长：价格 `100.01`、tick `0.05` 得 `100.05`；数量 `1.234`、step `0.005` 得 `1.230`。不以小数位数替代步长。
- [x] 运行以下检查并审查 lockfile 及新增依赖：

```bash
cargo test -p grid-core --test amounts --locked
cargo fmt --all -- --check
cargo clippy -p grid-core --all-targets --locked -- -D warnings
```

**预期：** 上述金额和序列化用例成功；生产代码没有 `f64` 中转、溢出归零或可恢复路径 panic。

**提交主题：** `feat(core): establish workspace and precise asset amounts`

### Task 2：建立身份、归属与不可重复处理的记录

**文件：** `model/{ids,market,order,batch,event,state}.rs`、`model/mod.rs`、`tests/orders.rs`、`tests/support/mod.rs`。

- [x] 定义 `AccountKey`、`InstrumentId`、`StrategyId`、`RunId`、`GridId`、`RoundId`、`IntentId`、`AttemptId`、`OrderKey`、`FillKey`、`BatchId`、`SliceId`、`ReservationId`。标识由调用方注入，核心不自行读时间或生成随机数。
- [x] 在 `ids.rs` 定义显式时间 `TimestampMillis`；在 `market.rs` 定义 `MarketKind`、`InstrumentRules` 和带接收时间的 `BookSnapshot`；在 `model/mod.rs` 定义汇总数值、规则、状态及资产异常的 `CoreError`。`ActionKind` 区分新增买、来源卖、替换卖、查询和撤单，供权限与动作键共用。
- [x] 将状态分开：生命周期、限制原因集合、订单状态、提交可信度、意图状态和结算状态，取值沿用技术设计第 4.1 节。`OrderKey` 保留原生订单 ID 字符串，但核心不解析交易所专属格式。
- [x] 定义 `OrderRecord`、`BuyBatch`、`SellAllocation`、`SettlementSlice`、`GridRound` 和账户中的策略映射；来源必须关联账户、标的、运行及批次。保护资产、尘埃和退出管理资产单独记录。
- [x] 为 `orders` 写行为测试：跨标的相同成交 ID 不能碰撞；重复成交只增加一次数量与费用；重复终结事件不重复生成动作；终结后旧 `Open` 不复活订单，遗漏的真实成交仍能补录；陌生订单和仅有相似前缀的订单不认领。
- [x] 实现成交去重与累计状态合并。累计值倒退不覆盖已确认值；实际成交超出订单或来源上限时返回资产异常，不截断掩盖。
- [x] 运行聚焦测试和已有 `amounts` 测试。

```bash
cargo test -p grid-core --test orders --locked
cargo test -p grid-core --test amounts --locked
```

**预期：** 本地记录决定归属，账户总余额不自动形成可售来源；单笔成交和终结动作均有稳定去重键。

**提交主题：** `feat(core): model order ownership and idempotent fills`

### Task 3：费用、卖量估算与逐笔利润囤币

**文件：** `fees.rs`、`settlement.rs`、`model/batch.rs`、`tests/settlement.rs`。

- [x] 定义 `FeeEstimate`（扣费资产、保守上界及有效期）、实际费用及估值证据，保留原币种、数量、换算路径、价格、来源、时点及恢复补算标记。费用不明、路径缺失或过期返回对应等待状态。
- [x] 先写无费用的精确有限样例：`Q=1,C=1000,p=1250`，留币比例 0/0.5/1 分别卖 `1/0.9/0.8`、留 `0/0.1/0.2`，回款 `1250/1125/1000`。再添加用户 1010 卖价样例，并显式检查量化偏差。
- [x] 仅计价币卖出费使用下式，不把它直接套到其他扣费方式：

```text
S = ((1-a)*Q + a*C/p) / (1-a*f)
R = Q-S
E = p*S*(1-f) + p*R-C
```

- [x] 添加可精确核验的计价币卖出费样例：`Q=1,C=1000,p=1250,a=1,f=0.001` 时，未量化 `S=1000/1248.75`；数量量化后验证合法、不超卖、费用预留及真实回款偏差，不断言精确回收 1000。
- [x] 分配成交来源和成本：按 `实际卖量/原计划卖量` 冻结各自份额，最后一笔只吸收算术尾差。按技术设计第 6.3 节计算实际留币及剩余成本；不以最后成交价重算历史。

```text
k=c/q
h=q-s-b
r_target=a*(p*s-u-v-k*(s+b))/((1-a)*p+a*k)
r=floor_internal(clamp(r_target,0,h))
used_cost=k*(s+b+r)
E=p*s-u-v+p*r-used_cost
remaining_qty=h-r
remaining_cost=c-used_cost
```

- [x] 写完整数值表：留币比例 0/0.5/1 × 买入费扣基础币/计价币/第三币 × 卖出费扣基础币/计价币/第三币。第三币优先直接路径，其次无环多跳；缺估值只阻塞依赖该费用的份额。
- [x] 写部分成交后改价用例：旧单高价成交部分，先保存该份额结算；旧单终结后，仅将未成交来源及可用残余按低价重新估算；重复旧成交或补算估值不改变已结算结果。
- [x] 写边界用例：`h<0` 或非正 `q/c` 报资产异常；实际费上涨导致无净利润时留币为零，仅暂停该格下一轮；不能合法下单的残余仍占格，不能转成利润；相邻合法数量选取遵守“不超卖、净回款、比例”优先级。
- [x] 对每个样例同时断言数量及成本守恒、费用不重复、留币不能再分配。正确性基准使用独立资产等式，不在测试中复制被测求解函数。

```bash
cargo test -p grid-core --test settlement --locked
```

**预期：** `源数量=已售+基础币费+已结算留币+仍管理数量`；`源成本=已消耗成本+仍管理成本`；舍入误差有明确归属。

**提交主题：** `feat(core): settle per-fill fees and retained profit assets`

### Task 4：网格生成、启动选格与静态盈利检查

**文件：** `grid.rs`、`fees.rs`、`tests/grid.rs`，按需补 `model/state.rs`。

- [x] 定义 `GridDefinition` 和 `GridMode`，复用 Task 2 的 `InstrumentRules/BookSnapshot` 和 Task 3 的 `FeeEstimate`，`exchange-api` 复用这些类型，不反向依赖。
- [x] 写等差用例：`L=900,U=1100,N=20,tick=1` 得 21 点；买一 1000、目标 3 笔，候选严格为 `[990,980,970]`。买一在边界时区间内判断成立，但仍须严格低于买一选格；买一 899/1101 禁止新增买入。
- [x] 写等比用例：`L=100,U=121,N=2,tick=0.01` 得 `[100,110,121]`；向上 tick 后重合、越界、根不收敛或 checked 运算溢出均拒绝；两端点不由累乘漂移。
- [x] 实现等比 Decimal 二分求根，最多 128 次，以精确根或上下界得到相同内部规范化表为接受条件；不能以相邻两次结果相同冒充收敛证明。结果保存到 `GridDefinition`，后续状态转换使用此表。
- [x] 写启动检查：每格买量 `floor_to_step(单格金额/买价)`，手续费额外预留；卖量静态合法及保守净盈余逐格检查，不借更优卖价救亏损格；费用未知返回等待远端依赖，不能当成零费率。当前候选不足 3、零候选和资金不足均与静态配置无效区分。
- [x] 测试费率改变使某格净盈余从正变为零/负时，错误包含具体 `GridId`；动态交易限制仅在提交前检查，不以远端格此刻不能挂单拒绝整个配置。

```bash
cargo test -p grid-core --test grid --locked
```

**预期：** 生成表合法且固定；静态不合法配置拒绝，合法但暂不可提交的任务可等待。启动盈利检查复用 Task 3 的费用与卖量计算，不维护第二套盈亏公式。

**提交主题：** `feat(core): generate validated grids and select initial buys`

### Task 5：共享资金预占与分层动作权限

**文件：** `funds.rs`、`risk.rs`、`model/state.rs`、`tests/{funds,risk}.rs`。

- [x] 实现计价币预占、成交转批次成本、明确拒绝释放和未知请求保留；每项以 `ReservationId/AttemptId` 关联。卖出来源预占和第三币手续费预留分开，不能消费保护资产。
- [x] 资金测试固定输入：free 150、两个策略各申请名义额 100，最多一个成功；明确失败释放后另一任务能继续，结果未知不释放；订单锁款已证实反映为 free 50 后不能再重复扣 100。
- [x] 实现余额观察版本及证明关系：仅当账户查询或匹配扣款能够证明某预占已反映，才移除相应本地扣减；乱序、部分确认、并发外部扣款时保守保留并请求刷新。不凭余额增长推断未知请求失败。
- [x] 测试预算转换：预占 100 转成本 100 后总占用仍为 100；部分卖出结算只释放其已消耗成本；利润囤币单独展示，不重新计作未闭环本金。
- [x] 使用 `ActionKind` 和限制原因集合检查权限：仅禁买仍允许有来源的卖出；盘口过期或私有流未核实禁止新买、新卖及替换；停止禁止所有新增交易；账本故障是账户级屏障，普通重连不能解除。
- [x] 对每个等待返回稳定原因；资金不足仅阻塞该任务，不修改另一策略生命周期或已有订单。状态缺失时拒绝，不默认全部放行。

```bash
cargo test -p grid-core --test funds --locked
cargo test -p grid-core --test risk --locked
```

**预期：** 多交易对不重复花同一笔资金；仅禁买原因不阻断闭环卖出，数据及账本屏障优先级正确。

**提交主题：** `feat(core): coordinate funds and enforce action permissions`

### Task 6：纯状态转换与买卖闭环

**文件：** `strategy.rs`、`model/{event,state}.rs`、`tests/strategy.rs`、`tests/support/mod.rs`。

- [x] 建立以下最小转换边界。候选状态和动作只在调用方接受 `Transition` 后生效；核心无 IO，失败转换不部分修改原状态。

```rust
pub fn decide(
    current: &AccountState,
    input: &InputEvent,
    now: TimestampMillis,
) -> Result<Transition, CoreError>;

pub struct Transition {
    pub next: AccountState,
    pub events: Vec<DomainEvent>,
    pub actions: Vec<ExternalAction>,
}
```

- [x] 输入至少包含启动、盘口/健康/余额变化、订单观察、逐笔成交、费用补齐、时间推进、停止/启动/人工恢复/结束重建及动作结果。动作至少区分 maker 下单、查单、撤单、成交明细查询和余额刷新。时间及新标识由测试驱动器显式注入。
- [x] 写启动只有计价币场景：三笔买意图、没有卖单；已买完全成交生成对应卖出和一笔底部补买，两个任务不互相等待资金。仍挂单的部分买入只记录批次，不卖、不触发完全买入补单。
- [x] 写返买场景：卖单终结但费用未明不返买；全部份额结算且无残余才关闭轮次并生成唯一原位返买。重复终结、成交和结算补齐事件都不产生第二轮动作。
- [x] 写数量维护表：

| 事件前状态 | 输入 | 新增结果 |
| --- | --- | --- |
| 990/980/970/960，最低 3 | 人工撤 990 | 不补 990，不新挂买单 |
| 980/970/960，最低 3 | 人工撤 980 | 底部 950 一笔 |
| 990/980/970，最低 3 | 990 完全买入 | 卖出意图及底部 960，缺口不重复补 |
| 990/980/970/960，最低 3 | 990 完全买入 | 即使仍有 3 笔，也申请底部 950 |
| 已有有效待买或未知请求 | 再次检查最低数量 | 占位计一次，不重复申请 |
| 全部买单被人工撤销 | 最后一次终结确认 | 按事件前/保存底部参照向下选，不回到原价 |
| 已在最低格且无更低空格 | 完全买入或数量不足 | 保存缺口，不向上回绕 |

- [x] 同批次合并完全买入补买、原位返买及最低维护；先计已有有效意图/未知占位，底部逐个分配，跳过全部未闭环格。部分买单撤销后有资产则生成残余闭环，不额外触发一次完全买入补单。
- [x] 输出事件带运行、格、轮、动作键；原价意图被人工取消后失效，后续余额或定时器不能把它复活。手工未知订单输入不能触发策略动作。

```bash
cargo test -p grid-core --test strategy --locked
cargo test -p grid-core --test orders --locked
```

**预期：** 每格一轮，所有买单数量来源共用去重和资金检查；循环只卖本策略实际买入资产。

**提交主题：** `feat(core): implement grid rounds and deduplicated replenishment`

### Task 7：Maker 价格与卖单撤改状态机

**文件：** `strategy.rs`、`model/{order,event}.rs`、`tests/repricing.rs`。

- [x] 写价格样例：目标 100，卖一 101 时挂 101；60 秒前不追，满 60 秒且卖一 100.5 时先撤旧单；卖一 99.8 时最低 100；卖一等于或高于旧价不撤。买单始终原格价。
- [x] 成功挂单确认时间开启等待，部分成交不重置，替换单确认后重置；时间用输入推进，测试不 `sleep`。
- [x] 实现 `RepriceRequested → CancelPrepared → 查询/终结确认 → 成交费用确认 → 重新估量 → 新代次`。撤单结果未知、费用缺失或旧单仍活动时禁止替换；完全成交则转整轮结算，不再新卖。
- [x] 明确 maker 拒单后原意图等待新鲜盘口及重试时机；不改变买价或退化为 taker。提交结果未知时保留旧 AttemptId 查询，持续 NotFound 隔离，不创建新 ID 重发。
- [x] 写撤改竞态：撤单期间再部分成交、完全成交、先收到取消再收到成交、响应丢失。新单数量只来源于核实后的剩余，旧份额利润不重算。
- [x] 新卖价可高于网格上界，但不能低于目标价；不满足动态规则则等待合法候选，不私改传入价格。

```bash
cargo test -p grid-core --test repricing --locked
cargo test -p grid-core --test settlement --locked
```

**预期：** 所有外部下单动作只有 maker 类型；任何未知旧单都不与替换单同时占用同一份来源。

**提交主题：** `feat(core): enforce maker prices and confirmed sell replacement`

### Task 8：停止、错误恢复与主动新运行的领域语义

**文件：** `strategy.rs`、`risk.rs`、`model/{event,state}.rs`、`tests/lifecycle.rs`。

- [x] 停止转换同批次输出 `Stopping`、停止屏障、待买/待卖意图失效及所管订单撤单引用。未知请求保持待核实；只有已确认无活动/未知订单才进入 `Stopped`。
- [x] 写停止期间成交测试：记录真实资产、费用及残余，不新卖、不补买、不返买、不追价；另一策略继续。停止仅撤本地可证明归属的订单。
- [x] 普通恢复领域输入处理已知订单终态及缺失费用；保留有效卖单，旧买单确认撤销后按当前盘口合并候选。停机期间成交可补必要闭环，但不虚构期间连续底部补单。真实查询次序和持久化重启留到第二阶段。
- [x] `Stopped` 不因普通启动自动运行；显式 start 才恢复同记录闭环；错误屏障仅修复校验后显式 resume 解除；`Ended` 不再执行旧意图。
- [x] 主动新运行先核实旧订单及未知请求全部终结，原记录留历史，旧持币退出管理，新运行只用计价币；旧费用缺失如实保留，不要求卖完旧币，不把旧持币计为已完成收益。
- [x] 序列化再反序列化核心状态，确认状态、屏障、去重、意图及批次未丢失。这只是模型往返测试，不称为磁盘恢复验证。

```bash
cargo test -p grid-core --test lifecycle --locked
cargo test -p grid-core --test risk --locked
```

**预期：** 停止和错误屏障不被普通重连绕过；切换运行记录不混卖旧持仓。

**提交主题：** `feat(core): model strategy stop and run lifecycle barriers`

### Task 9：统一 Adapter 接口与可控模拟实现

**文件：** 根 `Cargo.toml`；`exchange-api/Cargo.toml`、`src/{lib,adapter,types}.rs`、`tests/adapter_contract.rs`、`tests/support/{mod,mock_adapter}.rs`。

- [x] 将第二个 crate 加入 workspace，定义技术设计第 7.1 节完整 `ExchangeAdapter` 接口，返回装箱、Send 的 Future；保留 `Arc<dyn ExchangeAdapter>` 可用性。必要时为生命周期增加显式关联，不能以编译不过为由删除能力。
- [x] 为 `Capabilities`、`ValidationResult`、`SubmitObservation`、`QueryObservation`、`CancelObservation`、`FillPage`、`AdapterEventStream` 和统一错误建立类型；传输通道不向核心泄漏。NotFound 与明确拒单、查询异常分开。
- [x] 检查标准接口、依赖及测试支持未引用或重新导出 `binance-sdk` 类型；未来 SDK 封装和本阶段模拟实现必须满足同一套契约，不为方便 SDK 接入改变资金、费用或未知结果语义。
- [x] 模拟实现放在 `tests/support`，所有返回值由测试脚本显式安排：规则、盘口、余额、估费、动态校验、下单结果、查询、撤单、分页和私有事件。使用受控队列，队列为空返回明确测试错误，不创建假成功。
- [x] 提供调用记录用于断言：请求类型、标识、价格、数量、查询对象及撤单对象。只记录测试数据，不接受真实 URL、环境凭证或生产调用入口。
- [x] 写对象安全、Send 及全部接口契约测试。至少覆盖缺 maker 能力拒绝、原价原量提交、成交分页不完整、fee 缺失、私有流断开健康事件、单次 NotFound 不等于下单失败，以及统一错误分型。
- [x] 同一套标准请求分别通过两组原生符号映射的模拟数据，验证策略不匹配交易所名称/原生交易对格式；这只是可替换性证据，不声称已有第二个真实交易所。

```bash
cargo test -p exchange-api --test adapter_contract --locked
cargo check --workspace --all-targets --locked
```

**预期：** 接口真实可编译且可动态分发；缺能力和未知结果的语义能够传递到核心，不以交易所字符串驱动业务判断。

**提交主题：** `feat(adapter): define exchange contract and deterministic mock`

### Task 10：跨层闭环及提交前竞态验证

**文件：** `exchange-api/tests/support/driver.rs`、`exchange-api/tests/closed_loop.rs`，按失败原因修复前述范围内文件。

- [x] 编写测试驱动器：持有账户状态、模拟提交队列、已确认提交序号、显式时间及模拟 Adapter。每次先调用 `decide`，候选提交未确认前不安装状态、不执行网络动作；确认后安装并入动作队列。驱动器仅串接接口，不另算网格/留币/权限。
- [x] 模拟提交失败时保留原已提交状态，禁止动作发送，并触发账户账本屏障；不能由模拟 Adapter 成功响应“补救”未提交业务状态。此处只验证提交闸门，不代替真实文件故障测试。
- [x] 执行完整路径：只持 U 启动 → 买入 → 独立卖出与底补 → 高价卖部分 → 超时撤改 → 撤单竞态成交 → 剩余低价卖 → 所有份额结算 → 唯一原位返买。
- [x] 执行两交易对共享资金路径：A 补买因资金不足等待，A 合法卖单及 B 已有订单仍可处理；费用缺失仅影响依赖份额。
- [x] 执行提交前检查竞态：动作已准备并排队后，插入停止、盘口过期或私有流失去就绪事件，再尝试发送；测试驱动器必须重新检查当前动作权限、运行代次及有效期。
- [x] 若该代次尚未尝试发送且被屏障挡住，记录 `NotSent` 观察后才释放其预占；不能伪造交易所拒单。已有发送尝试则保留未知态，不用健康变化抹除该请求。当前为测试内同步入口；生产 executor 仍须实现相同契约。
- [x] 执行重复/乱序路径：同一成交多次输入、旧 Open 晚于 Filled、旧撤单响应不污染替换单、未知请求持续查询原 ID。Found 仅确认订单身份；成交和费用须另外输入，不代表完整恢复运行时。
- [x] 每个输入后断言每格一轮、来源互斥、已确认数量/成本和现金守恒、预算转换不重复。停止发送与未知在途另由定向用例断言；保护资产非负断言仅证明当前覆盖边界。

第四轮补充：连续两轮实际发送、回灌与 `FillRecord → estimate_sell → FillAllocator → settle_slice → release_cost` 已连接。集成路径限定全量成交、显式零买费、零留币比例和实际计价币卖费；正留币、多费用资产、部分成交结算由领域数值测试覆盖，跨层集成仍为部分覆盖。持久化预占、发送中途崩溃、异步竞态、查单恢复成交以及真实 Adapter 不在该测试驱动器实现范围。

```bash
cargo test -p exchange-api --test closed_loop --locked
cargo test --workspace --locked
```

**预期：** 形成可以重复运行的离线闭环证据；所有时间及故障顺序可控，不依赖真实网络和 `sleep`。

**提交主题：** `test(core): verify closed loops and pre-send permission races`

### Task 11：阶段验收与实际验证记录

**文件：** `docs/phase1-validation.md`、`AGENTS.md`；只在必要时修正本阶段代码。

- [x] 按第 5 节逐项登记测试文件/测试名、实际命令与结果。一个场景只覆盖了核心语义时标为“部分”，不能将 A01–A79 全部标完成。
- [x] 更新 AGENTS 中“尚无 Rust 工程”的事实及工程入口；保留真实账户、实盘与部署授权边界，不重新拷贝一份业务规则。
- [x] 依次执行以下命令，保存实际退出码与失败原因；失败就修复本阶段原因，不跳过必要检查。

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
git diff --check
```

- [x] 在最低工具链上执行；若实现期间使用了其他工具链，额外执行 `cargo +1.89.0 check --workspace --all-targets --locked`，确认最低版本承诺。因依赖网络或工具链缺失失败如实记录，未检查不写兼容。
- [x] 检查依赖方向及生产路径：无核心网络/IO/墙钟、无 Binance 字段分支、无真实凭证、无默认生产连接、无空后续 crate、无生成目录入库。新增未跟踪文件单独检查，不能只依赖 `git diff --check`。
- [x] 自审并修复已确认问题后，对资金、订单、费用及状态机改动进行独立审阅；按审阅技能执行，不将审阅者口头结论代替实际测试。
- [x] 仅提交本阶段范围文件，并明确未实现文件恢复、生产 Adapter、CLI 和实盘交易。阶段提交不包含推送、PR 合并或部署。

**预期：** 有可复现本地验证记录，并能清楚区分已通过测试、部分覆盖、未实施和受阻内容。

**提交主题：** `docs(core): record phase one validation and remaining boundaries`

## 5. 验收追踪与阶段边界

“核心”表示本阶段应有行为测试；“跨层部分”表示只验证领域转换或模拟边界，整个需求场景仍未完成；“后续”表示不应在本阶段验收记录中标为通过。

| 需求编号 | 本阶段任务 | 覆盖边界 |
| --- | --- | --- |
| A01–A03、A66、A68 | 4、6 | 核心：价格表、只持 U、严格低买一选格、候选不足 |
| A04–A06、A12、A23、A25–A29、A78 | 2、6、10 | 核心：轮次、去重、底补和数量维护 |
| A07–A09、A17、A40、A47–A49、A73–A76 | 3、7、10 | 核心：逐笔来源/费用、独立留币及舍入 |
| A10–A11、A24、A34、A79 | 5、10 | 核心：共享预占和已显式输入的风险参数；配置默认填充后续 |
| A18、A69 | 4、5、6、7 | 核心：固定区间、保留旧单、区间外合法卖出 |
| A35–A39、A42、A67、A70 | 7、9、10 | 核心及模拟契约：maker、计时和撤改；真实退避调度后续 |
| A13–A16、A22、A30–A32、A41、A43–A46、A57 | 2、6–10 | 跨层部分：归属、已知订单观察合并及待处理动作；磁盘恢复后续 |
| A21 | 9、10 | 跨层部分：核心只依赖标准契约；真实新增 Adapter 后验证整体接入 |
| A33、A71–A72 | 5、8、10 | 跨层部分：健康和人工恢复屏障；生产心跳、重连及跨进程持久化后续 |
| A54、A56 | 2、8、10 | 核心：手工订单隔离、旧持币退出管理；运行入口后续 |
| A19–A20 | 后续第二阶段 | 真实文件半写、快照、锁和进程重启 |
| A50–A53、A55、A58–A60 | 后续运行入口阶段 | 视图、配置读取、日志及其故障输出 |
| A61–A65、A77 | 8、10；后续运行入口阶段 | 跨层部分：停止屏障与在途语义；退出模式、信号和等待上限后续 |

核心测试使用显式输入参数，不把测试中的资金、费率、价格和交易对作为生产默认值。A79 的无隐式预算规则在核心构造时要求调用方提供预算，完整配置拒绝和默认值填充由配置阶段补齐。

## 6. 完成判据与下一阶段

第一阶段仅在以下条件全部满足时完成：

- [x] 两个实际 crate 可编译，通过适用的测试、格式、lint 和构建检查；最低工具链有验证证据。
- [x] 表中全部“核心”测试完成，跨层部分和后续项明确登记。
- [x] 数量、成本、费用及预算守恒断言覆盖正常路径和失败路径。
- [x] 已排队动作遇到停止、过期行情或私有流异常的发送前竞态有测试。
- [x] 最终差异经过审阅，未保留已确认的高/中严重度缺陷；实际验证记录与代码一致。
- [x] 不包含真实交易、生产凭证、部署或未授权账户操作。

之后进入第二阶段计划：文件账本与账户协调器，将本阶段的提交闸门和标准动作接入真实持久化、异步执行和已知订单恢复，再补真实崩溃窗口及重启证据。阶段一的模拟驱动器不作为生产运行时交付。
