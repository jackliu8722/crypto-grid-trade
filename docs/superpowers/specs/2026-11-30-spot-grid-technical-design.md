# 现货网格交易系统技术设计

- 日期：2026-11-30
- 版本：0.2
- 状态：2026-11-30 已整体审阅，用户同意进入第一阶段实施计划；本文件不表示已经实现或批准实盘运行。
- 业务依据：[现货网格需求 v0.14](2026-11-30-spot-grid-requirements.md)。
- 本轮产物：模块、接口、状态机、账本、配置、命令及验证设计。业务需求保持不变，不创建 Rust 工程。
- 0.2 调整：按用户建议采用官方 `binance-sdk` 封装 Binance Adapter；统一接口、业务规则及第一阶段交付范围不变。

## 1. 设计选择与边界

### 1.1 方案比较

| 方案 | 优点 | 代价 | 首版选择 |
| --- | --- | --- | --- |
| 模块化单体；每账户串行状态协调器，异步网络任务 | 资金与订单状态有单一修改入口；容易回放和模拟 | 同账户状态决策串行，需要避免阻塞 IO | 推荐 |
| 每策略独立 actor，另设账户资金 actor | 各策略调度独立 | 资金预占、持久化和停止需要跨 actor 协调 | 暂不采用 |
| 每订单独立任务，共享锁保护状态 | 直接表达单笔订单生命周期 | 锁顺序、撤改单竞态和恢复一致性较难审查 | 暂不采用 |

采用第一个方案。串行的是内存状态决策，不是在事件循环中等待一次 HTTP 请求完成；网络、磁盘写入和日志输出由独立工作任务执行，结果重新进入协调器。

首版一个进程管理一个交易所现货账户，下挂多个交易对策略；这些策略在业务上独立，共享资金、限频和账本。模型保留账户身份，但本次不实现多账户运行、跨账户交易、跨交易所资金调拨或分布式协调。

### 1.2 技术建议

| 内容 | 建议 |
| --- | --- |
| Rust | 2024 edition；最低 Rust 1.89，使用标准库文件锁 |
| 异步运行时 | Tokio；有界事件队列、定时器、网络任务 |
| 精确计算 | `rust_decimal`；资产相关运算使用 checked 方法及显式舍入 |
| 配置与序列化 | TOML、Serde、JSON；持久化十进制值序列化为字符串 |
| Binance 通信 | 官方 `binance-sdk`，仅由 `adapter-binance` 直接依赖；启用所需现货能力及 rustls TLS，具体 feature 与版本在接入时验证 |
| CLI / 日志 | `clap`、`tracing`；终端表格先使用普通文本 |
| 标识与校验和 | 运行记录使用 UUID；业务记录使用 SHA-256 校验和 |
| 本地控制 | Unix domain socket；首版面向 Linux/macOS |

这些是新增工程的建议，不是既有依赖。实施时选择兼容的具体版本、锁定 `Cargo.lock` 并记录工具链；不在此声称已编译这些组合。核心保持平台无关，Windows 控制通道另行适配，不引入 HTTP 管理服务。

## 2. 工程边界与依赖

建议建立一个 Cargo workspace，六个 crate：

| crate | 职责 | 允许依赖的项目 crate |
| --- | --- | --- |
| `grid-core` | 领域类型、价格生成、网格规则、份额结算、资金预占、风控、纯状态转换 | 无 |
| `exchange-api` | 标准行情、规则、订单查询结果、异步 Adapter 接口 | `grid-core` |
| `grid-store` | 事件账本、快照、校验、账户目录锁 | `grid-core` |
| `grid-runtime` | 协调器、恢复、调度、外部动作、控制命令和状态投影 | `grid-core`、`exchange-api`、`grid-store` |
| `adapter-binance` | 封装官方 `binance-sdk`，转换标准请求、规则、盘口、订单、成交、健康及错误 | `exchange-api`、`grid-core` |
| `grid-app` | 可执行程序 `grid`；配置、CLI、Adapter 注册、日志与终端输出 | 上述 crate |

`grid-core` 不依赖 Tokio、HTTP、文件系统、Binance 或墙上时钟。状态转换接收显式时间及输入，输出领域事件、待执行动作或拒绝原因。

`grid-runtime` 通过 `Arc<dyn ExchangeAdapter>` 使用交易所；具体 Adapter 在 `grid-app` 注册。新增兼容现货交易所只新增 Adapter 和注册、配置映射。核心不得按交易所名字分支。

`binance-sdk` 的请求、响应、错误和连接类型只出现在 `adapter-binance` 内部；`exchange-api`、`grid-runtime` 和 `grid-core` 不依赖或重新导出 SDK 类型。SDK 负责签名、请求构造及 REST/WebSocket 通信，Adapter 负责把协议能力转换为本项目契约；资金预占、订单归属、策略闭环及恢复决策仍由核心与运行时负责。[R9]

```mermaid
flowchart LR
    CLI[CLI / 本地控制] --> Runtime[账户协调器]
    Runtime --> Core[领域状态转换]
    Core --> Commit[事件批次与持久化动作]
    Commit --> Store[文件账本工作线程]
    Store -->|持久化确认| Runtime
    Runtime -->|已提交的外部动作| Adapter[统一 Adapter]
    Adapter --> Exchange[交易所]
    Exchange --> Adapter
    Adapter -->|标准订单与成交事件| Runtime
    Runtime --> View[只读状态视图]
```

建议目录按职责拆分，不要求一开始创建空模块：

```text
crates/
  grid-core/src/
    model/          标识、订单、批次、份额、事件及状态
    grid.rs         价格点与选格
    strategy.rs     闭环、底部补买与返买
    settlement.rs   费用、成本与利润囤币
    funds.rs        资金预占及占用转换
    risk.rs         动作权限检查
  exchange-api/src/
    adapter.rs      对象安全的统一接口
    types.rs        规则、盘口、费用及查询观察结果
  grid-store/src/
    journal.rs      追加、校验及回放
    snapshot.rs     快照及分段切换
    lock.rs         文件锁
  grid-runtime/src/
    coordinator.rs  串行决策与提交
    executor.rs     网络任务与优先级
    recovery.rs     已知订单恢复
    control.rs      本地控制协议
    view.rs         查询投影
  adapter-binance/src/
    client.rs       SDK 客户端、凭证注入及连接配置
    rest.rs         标准请求与 SDK REST 调用封装
    streams.rs      SDK 公共流、私有事件及健康转换
    mapping.rs      协议、规则及错误转换
  grid-app/src/
    main.rs         组合根
    config.rs       TOML 校验
    cli.rs          命令
    registry.rs     Adapter 工厂
    logging.rs      终端及文件日志
```

## 3. 领域模型与不变量

### 3.1 身份与资产归属

| 类型 | 身份及用途 |
| --- | --- |
| `AccountKey` | `exchange_id + account_id + market`；无凭证 |
| `InstrumentId` | 标准基础币、计价币及市场；原生交易对映射留在 Adapter |
| `StrategyId` | 配置中的稳定标识 |
| `RunId` | 一次策略运行记录；普通重启不变，主动结束重建后改变 |
| `GridId` / `RoundId` | 固定价格表中的区间与买卖轮次 |
| `IntentId` | 本地业务动作身份，关联轮次及动作类型 |
| `AttemptId` | 意图的一次实际外部提交；明确拒绝后重试产生新值 |
| `OrderKey` | 账户、市场、标的、客户端 ID 与可空的交易所 ID |
| `FillKey` | 账户、市场、标的、订单及交易所成交 ID |
| `BatchId` / `SliceId` | 买入批次与独立结算份额 |
| `ReservationId` | 一次资金或基础币来源预占，关联 `AttemptId` |

交易所成交 ID 不假设跨标的全局唯一。未知订单即使带相似客户端前缀，也不能仅凭前缀认领；必须能匹配本地提交记录。

资产分为未闭环批次、已结算利润囤币、精度残余、已退出策略管理资产及外部资产。任何卖单都要持有具体批次来源预占，账户 BTC 总余额不能作为来源证明。

### 3.2 主要记录

- `GridDefinition`：已规范化价格表、生成参数、规则版本及配置指纹。
- `GridRound`：本格当前轮次、买单及批次引用、卖出过程、返买动作标记。
- `OrderRecord`：归属、方向、目标价、实际价、请求代次、累计成交、最终状态和追价计时。
- `BuyBatch`：毛成交、净到账、买入成本、费用、已分配及未分配资产和成本。
- `SellAllocation`：一笔卖单占用的来源资产、成本份额、计划卖量、预计留币和费用预留。
- `SettlementSlice`：独立成交及其来源份额、实际费用、估值证据、净盈余、目标及实际留币、结算状态。
- `BuyIntent` / `SellIntent`：动作原因、候选格、状态、重试条件和关联源事件。
- `AccountFunds`：已核实余额、未反映在余额中的本地扣减、请求预占及策略资金占用。

价格、基础币数量、计价币金额用不同 newtype 包装 Decimal；只有显式定价运算允许相互转换。超出可表示范围、除零或无法满足精度时返回错误，不截断成零或使用 `f64` 补算账本。[R7]

### 第一阶段事件与状态契约补充（2026-12-01 第四轮修复）

`InputEvent::Start` 必须显式提供原配置 `grid_quote_amount` 和已核实的 `InstrumentRules`；启动候选为空也保存预算。`EndAndRebuild` 显式提供新预算，保留同一标的的规则，补买数量始终按配置金额除以候选价并按数量步长向下对齐，不从首单舍入后的名义额反推。

轮次归档携带 `RunId + GridId + RoundId`。卖出终态、费用完成与结算完成观察必须携带运行身份；旧运行通知不得改变新运行。每次 `ActionResult` 必须携带对应请求的 `OrderKey`，撤单结果也必须绑定具体订单；交易所 ID 尚未知时可以为空，但缺字段的迟到通知不能擦除已经确认的 ID。初次卖单、重试和替换均在输出提交动作前保存身份；`SellListed` 只能确认已准备的同代次请求。

买单状态累计和逐笔累计分别记录，取最大值；卖单按每个提交代次独立记录后汇总。累计不能倒退，超额返回资产异常；不能通过截断隐藏。`FILLED` 只证明成交终结，不能代替费用齐全与结算完成，轮次须等待这些明确事实后才关闭。

第五轮补充：补买在首个可信订单或成交观察到达时即从待提交占位转为活动订单，保留逐笔与状态累计；迟到 REST ACK 只合并身份。生命周期屏障过滤的卖单不登记已发代次，恢复时保存实际输出的订单身份。历史卖单 ACK 可以补齐原代次身份，但不能覆盖当前代次或接受冲突交易所 ID。

`CellRound.sell_attempts` 按客户端订单 ID 保存完整 `OrderKey`、计划量、成交量及具体份额；每份额独立保存数量、费用完成和结算完成。`FeeCompleted` / `SettlementCompleted` 必须携带 `RunId + GridId + RoundId + OrderKey + SliceId + qty`；同订单同份额重复观察幂等，数量冲突和超额报资产异常，完成通知可先于状态到达。轮次汇总字段只用于展示，关闭必须逐代次核对全部实际成交份额的费用和结算，不能让旧代次完成覆盖替换单。

`SellTerminal` 携带具体订单、该代次最终累计成交和当前剩余残余，不接受整轮费用或结算计数作为完成依据。准备替换单时清除当前卖单终态和残余标记，保留旧代次明细。费用与终态任一先到都按当前代次完成覆盖推进。恢复查询遍历所有未完整结算的历史卖单代次，不能只查询最新卖单。

测试驱动器用完整 `FillKey` 编码事件身份，并双向核对核心活动批次与资金来源。资金等待和行情等待保留原有效动作，分别由余额或新鲜盘口输入唤醒并重新核验；未知请求继续查询原 ID，使用显式模拟时间调度，停止交易不终止核实。该组装仍仅用于确定性测试，不是生产调度或恢复运行时。

第六轮补充：停止失效的是新增交易任务，不能删除实际卖单身份、状态/逐笔累计和成交去重事实。保留卖单上下文接收停止撤单的终态与竞态成交，停止期间不新增卖单、替换单或返买。买单的每次可信状态观察同样合并 `OrderKey`，不能让早到 Fill 使后续 WS 身份丢失。

`RecoverComplete` / 显式 `Resume` 转回 Running 后重新检查当前轮次；屏障内已完成的轮次归档并只生成一次原位返买。实际输出卖单时同步登记业务动作；恢复根据已保存卖出代次判断已有卖单，保留有效残余卖单身份，不凭缺失动作标记覆盖它。

测试驱动器遇到查询 `Unavailable` / `OutcomeUnknown` 时保留原查询并延后一个显式模拟毫秒；`RateLimited` 至少等待 `max(retry_after_ms, 1)`。保留原始失败观察及资金预占，不把查询错误当 NotFound，不重新下单；永久分类明确失败。此调度仅用于确定性测试，不是生产重试参数。

第七轮补充：Stop 不回退已确认的卖单终态或待替换状态，也不重复撤销这些已知终态订单。显式恢复到 Running 时，与异常恢复共用缺失首次卖单检查；停止期间买入成交形成的批次只生成一次卖单，并保留已有卖出代次。

`RepriceContext.replacement_after_stop` 保存停止后恢复的剩余卖出意图，缺字段反序列化默认为 false。停止期间仍禁止新单；显式恢复且旧单终结、费用及剩余量已核实后，允许按当前合法候选重挂，包括与旧价相同或更高的价格。提交新代次时清除此标记，普通追价保持只降价的原规则。测试驱动器所有查询入队按策略和完整 `OrderKey` 去重，不缩短已有查询的退避期限。

当前核心使用完整运行身份与序号生成本地请求 ID；真实 Adapter 接入时仍须按第 7.2 节编码为交易所允许的客户端 ID，并保存可逆关联，不能把当前长本地 ID 直接作为 Binance 协议字段。此阶段尚无已发布的持久化文件或生产调用方，本次内部事件及序列化状态调整未提供旧版快照迁移。

### 3.3 必须保持的不变量

1. 每个 `RunId + GridId` 同时最多一轮未完成买卖。
2. 同一订单源资产不能被第二笔有效卖单或未知卖单请求重复预占。
3. 成交只记一次，累计数量不回退；结算只完成一次，历史结果不因改价重算。
4. 批次来源数量等于已售、基础币费用、利润囤币、残余及其他仍受管理数量之和。
5. 批次成本等于所有已分配份额成本与未分配成本之和；同一费用只计一次。
6. 所有外部交易动作都有已持久化的意图、提交参数及稳定关联标识。
7. `Stopping`、`Stopped`、已结束运行记录不产生新增交易；停止允许撤单、查询及记账。
8. 只限制买入的风险原因不阻止有合法来源的闭环卖出。

## 4. 状态与事件处理

### 4.1 状态分层

策略生命周期使用 `Starting → Recovering → Running → Stopping → Stopped`，不可继续的错误进入 `Error`；主动结束旧记录后为 `Ended`。

区间、行情、连接和买入上限作为独立限制原因集合，不用单个枚举互相覆盖。展示时可投影为 `OutOfRange` 或 `RiskPaused`，同时显示全部原因。

| 动作 | 正常运行 | 仅禁买 | 行情/私有流未核实 | 停止中 | 已停止/已结束 |
| --- | --- | --- | --- | --- | --- |
| 新买单 | 校验后允许 | 等待 | 等待 | 禁止 | 禁止 |
| 有来源的新卖单 | 校验后允许 | 校验后允许 | 等待所需数据及通道恢复 | 禁止 | 禁止 |
| 卖单追价替换 | 校验后允许 | 校验后允许 | 不新增替换单 | 禁止 | 禁止 |
| 查询/吸收成交 | 允许 | 允许 | 可用查询通道下允许 | 允许 | 按未完成事项允许 |
| 撤本策略订单 | 按原因允许 | 按原因允许 | 可用执行通道下允许 | 继续停止 | 仅核实遗留停止事项 |

账本故障单独形成账户级禁止提交；不能通过重新连接交易所自动解除。

订单状态与请求状态分离：

- 订单：`Unconfirmed / Open / PartiallyFilled / Filled / Canceled / Expired / Rejected`。
- 请求：`Prepared / SentUnknown / Confirmed / DefinitivelyRejected`。
- 意图：`Pending / Waiting(reason) / InFlight / Completed / Invalidated`。
- 结算：`AwaitingDetails / AwaitingValuation / Ready / Settled`。

本地超时只改变请求可信度，不能把订单变成 `Rejected`。较晚收到的旧 `Open` 通知不能复活终结订单；终结后仍可补录此前遗漏的真实成交及费用。

### 4.2 事件循环与持久化动作

每账户协调器独占可变状态。一个业务输入先得到候选状态及 `EventBatch`，提交成功前不对外公布候选状态，也不释放对应资金。

```text
标准输入事件 / 控制命令
→ 纯状态转换与校验
→ EventBatch（状态变化 + 业务意图 + 资金变化 + 外部动作记录）
→ 独立文件线程追加并 sync_all
→ 收到 CommitAck
→ 安装已提交状态并更新只读视图
→ 调度本批次允许的外部动作
→ 网络结果回到标准输入队列
```

同账户同一时间只允许一个未确认的账本提交，其他输入有界排队。磁盘故障暂停该账户交易；普通网络请求异步执行，资金不足不阻塞协调器。

已有意图转为可提交时，还须单独提交 `AttemptPrepared` 及预占。执行器发送前检查运行代次、停止屏障及有效期；被停止屏障挡住的任务记录 `NotSent`，不伪装成交易所拒绝。

网络结果、私有成交和控制消息使用有界可靠队列。队列满不能静默丢弃成交；持续无法消费时使连接失去就绪资格，并通过已知订单查询补齐。盘口允许每标的覆盖旧值，健康变化必须单独通知。队列及背压采用 Tokio 同步通道实现。[R8]

查询、停止撤单、闭环卖出和新增买入分别排队；前两类有保留调度机会，后两类按策略轮询，避免一个等待任务占住所有额度。交易所硬限频不能绕过。

### 4.3 关键动作与幂等

| 输入 | 同一批次需记下的结果 |
| --- | --- |
| 买单最终完全成交 | 成交、批次、对应卖出意图、底部补买触发标记；补买未能选点时保留缺口 |
| 部分买单终结 | 最终资产及费用、残余批次、必要卖出意图、最低数量维护；不再计整单成交补买 |
| 卖出成交 | `FillKey`、来源份额、费用/待结算标记；不提前返买 |
| 整轮可关闭 | 全部结算完成、轮次关闭标记、唯一原位返买意图 |
| 人工撤策略买单 | 原意图失效、最终成交、底部参照及合并后的数量缺口 |
| 停止 | 持久化 `Stopping`、停止屏障、意图失效及应撤订单引用 |

幂等键采用 `RunId + GridId + RoundId + ActionKind`；追价再加替换代次。一个意图可有多个明确拒绝后的提交代次，未知代次未核实前不创建新代次。

人工撤单通过“本地是否存在对应撤单意图”辨识。不能只依据通知中没有撤单发起者而把恢复撤单误判为人工撤单。

## 5. 网格、数量维护与追价

### 5.1 价格与启动

等差用精确 Decimal 运算；等比采用 Decimal 二分求根计算公共比例，再生成并规范化价格表。两端点直接使用配置的 `L/U`，只对内部点做幂运算。最多迭代 128 次；精确命中可表示的根，或上下界生成的全部内部规范化价格相同且价格表通过校验时才接受，否则拒绝该配置，不猜测恰在 tick 边界的结果。账本保存最终表，普通重启不重新求根。

价格统一向上对齐 tick 后检查 `L ≤ P[i] ≤ U`、严格递增及全部静态规则；任何格不合法则拒绝策略，不合并格。选择严格低于新鲜买一的最近空闲买点。

买量为 `floor_to_step(grid_quote_amount / buy_price)`，成交名义额不能超过单格金额，费用单独预留。最小名义额不满足时拒绝静态配置，不通过加量突破单格金额。

### 5.2 合并补买

处理事件前保存最低活动、有效意图及未知请求的买点参照。先生成完全买入应有的一笔底部补买及已完成轮次返买，再计算最低数量缺口，统一去重。

缺口统计为：

```text
occupied_buy_slots = 已确认活动买单数 + 不与其重叠的有效待买/未知请求占位数
minimum_gap = max(initial_buy_levels - occupied_buy_slots, 0)
```

一个在途请求不能同时算意图和未知订单两次。最低数量是目标，受区间、资金及限额约束，不保证一直达到。

底部候选只向下查找空闲格，不向上回绕。保存的参照用于没有活动买单的情况，恢复重排按需求第 5.2 节重新建立当前候选，并保留人工取消事实。

### 5.3 Maker 与卖单追价

买单始终原网格价。卖单候选为 `ceil_to_tick(max(target_price, fresh_best_ask))`，允许高于网格上边界，但必须通过实时交易规则。

原单确认挂出后按配置开始计时，默认 60 秒；部分成交不重置。时间到且候选价低于当前挂价才创建撤单意图：

```text
RepriceRequested → CancelPrepared → CancelUnknown/TerminalConfirmed
→ 完成已成交份额确认与结算
→ 释放未成交份额的旧来源预占
→ 按剩余资产、成本及新价创建下一代卖单
```

任何一步未知都不新挂卖单。确认完全成交则终止追价，按整轮完成条件处理。单个买卖限额不能让这条流程改成卖囤币或吃单。

进程内用单调时钟；持久化挂单确认时间、累计等待及最后时间信息。重启先查明旧单并取得有效盘口，再恢复计时判断；检测到墙钟倒退或不可信时重新等待完整周期并显示原因，不把重启直接当作撤单触发。

## 6. 资金、费用与独立结算

### 6.1 资金预占与余额

同账户只有资金协调器分配计价币及费用资产。新增买入需同时满足策略预算、共享可用余额及单笔上限。

策略预算统计“仍挂买单及在途请求保留额 + 未闭环批次未释放成本”；成交时预占转成本，不能两边同时计入。卖出份额结算后释放其成本占用，利润囤币另作资产暴露展示。

交易所 `free` 已经扣除其已锁资金，不能再从 `free` 重复减所有已确认挂单。协调器只扣未能证明已反映在该余额版本中的本地预占和待反映扣款；未知请求保留。

外部余额事件与订单事件不假设原子或到达有序。存在并发扣款或快照覆盖不确定时采取保守保留，安排余额刷新；在刷新期间新增的本地预占仍须扣除。不能凭一次余额增长就释放未知请求。只有确认来源后才解除保留，允许暂时少用资金。

卖出须同时满足“批次净来源足够”和“账户可用基础币足够”，后者不足只阻塞该卖出任务。第三币费用资产同样预留，排除所有策略已保护的持币及囤币来源，不能假设 BNB 永远足够。

### 6.2 费用模型

`FeeEstimate` 包含方向、费用资产、保守上界及有效时间；`ActualFee` 保存成交实际数量和币种。费率获取失败时新依赖任务等待，不回退为零。

Binance 费率估计需考虑适用的 maker、买/卖方向、特殊费及税费项目；未确认折扣不可用于提高盈利估计。第三币不足可能改变扣费路径，提交前据此检查来源与费用预留。[R1]

买入净基础币为毛到账减基础币买入费；计价币买入费计成本；第三币买入费估值后计成本。第三币折算使用新鲜中间价，保存直接或多跳路径，排除环路；不可估值则待结算，不跨批次猜费用。

### 6.3 下单估算与成交结算

仅扣计价币卖出费时，使用需求第 3.5.1 节公式：

```text
S = ((1-a)Q + aC/p) / (1-af)
R = Q-S
E = pS(1-f) + pR-C
pR = aE
```

其中 `Q` 是分配给本卖单的净来源，`C` 为其成本，`p` 为价格，`a` 为留币比例。其他扣费资产通过费用模型消耗来源或费用余额，不直接套用这个特例。

卖量规范化按“合法且不超卖 → 尽量满足计划净回款 → 接近留币比例”选择临近合法步长，并保存选择前后的偏差。禁止以已有囤币提供手续费或凑量。

卖单提交前冻结 `SellAllocation(Q, C, planned_sell, fee_reserve)`。一笔成交占计划卖量的比例决定该笔独立来源与成本份额；最后一笔承担算术分摊尾差，确保总量守恒：

```text
fill_fraction = fill_qty / allocation.planned_sell
source_share = allocation.source_qty × fill_fraction
cost_share = allocation.cost × fill_fraction
```

上述比例先划定每笔成交可用的来源及成本边界；费用变化后的调整只能在此边界内进行，不挪用其他已结算份额。各笔使用自己的成交价及真实费用结算。成交未明、费用缺失或估值缺失的份额不完成结算，也不重复分配给替换单。

对一个预分配份额，设 `q` 为其来源数量、`c` 为其成本、`s` 为实际卖量、`b` 为实际基础币卖出费、`u` 为计价币卖出费、`v` 为第三币卖出费的计价币估值。买入费用已在 `q/c` 中体现，不再计入 `u/v`。用本份额单位成本 `k=c/q`，求解本次实际能确认的利润留币：

```text
h = q-s-b                         # 本份额尚未消耗的基础币
r_target = a × (p×s-u-v-k×(s+b)) / ((1-a)×p+a×k)
r = clamp(r_target, 0, h)          # 实际留币；再按内部精度向下取整
used_cost = k × (s+b+r)
E = p×s-u-v+p×r-used_cost
remaining_qty = h-r
remaining_cost = c-used_cost
```

`q/c` 均须为正，`h` 不得为负；超出来源属于资产异常，不能靠 clamp 掩盖。公式来自 `p×r=a×E`，扣基础币费体现为来源消耗，不能再把同一笔费加进成本扣一次。无费用偏差与舍入时，它与下单前公式一致。

费用变动可能使目标留币超过本份额余量，只取可用数量并记录比例偏差；剩余未留币数量及其成本回到本批次待售来源，不能把这部分未回收本金记为利润。预留给仍活动卖单的部分继续锁定；只有旧单终结并完成成交确认后，才将未成交部分及可用残余合并到下一笔卖出计划。新单重新计算，不能沿用旧价卖量。最后一笔成本尾差从原份额余额结清，不能结算时消耗一次成本、补卖时再消耗一次。

运行中净盈余不正：该份额不产生利润囤币，记录损益，暂停本格下一轮买入；已有批次继续按原底价处理。批次不足最小合法订单的残余继续占格，不自动归零或再买币凑量。

整轮关闭必须满足：没有活动/未知卖单、待售资产已按规则处理、没有无法归类残余，且全部份额已结算。无需卖出的已确认利润囤币不阻止关闭。

## 7. 统一 Adapter 契约与 Binance 映射

### 7.1 接口形状

以下是接口设计草图，关联类型采用本文件的领域模型；不是已编译代码：

```rust
pub type AdapterFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;

pub trait ExchangeAdapter: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn instrument_rules<'a>(&'a self, instrument: &'a InstrumentId)
        -> AdapterFuture<'a, InstrumentRules>;
    fn best_book<'a>(&'a self, instrument: &'a InstrumentId)
        -> AdapterFuture<'a, BookSnapshot>;
    fn balances(&self) -> AdapterFuture<'_, BalanceSnapshot>;
    fn estimate_fees<'a>(&'a self, order: &'a OrderDraft)
        -> AdapterFuture<'a, FeeEstimate>;
    fn validate_order<'a>(&'a self, order: &'a OrderDraft)
        -> AdapterFuture<'a, ValidationResult>;
    fn place_maker<'a>(&'a self, request: &'a PreparedOrder)
        -> AdapterFuture<'a, SubmitObservation>;
    fn query_order<'a>(&'a self, key: &'a OrderKey)
        -> AdapterFuture<'a, QueryObservation>;
    fn cancel_order<'a>(&'a self, key: &'a OrderKey)
        -> AdapterFuture<'a, CancelObservation>;
    fn order_fills<'a>(&'a self, query: &'a OrderFillQuery)
        -> AdapterFuture<'a, FillPage>;
    fn subscribe(&self, request: SubscriptionRequest)
        -> AdapterFuture<'_, AdapterEventStream>;
}
```

接口使用装箱 Future 保持动态分发；输入借用覆盖 Future 生命周期。完整类型定义及实现仍须在工程建立后通过编译验证。

必需能力：原生 maker-only、客户端标识查单、单订单最终状态及成交费用、有效盘口、余额和可检测健康的私有事件。缺能力则拒绝对应策略。

`InstrumentRules` 表达静态步长、数量/金额范围及订单资源约束；动态限制由 `validate_order` 返回统一的可提交或原因结果。Adapter 不能暗改核心传入的价格、数量或订单类型。

`QueryObservation` 区分 `Found` 与 `NotFound`，查询报错另用错误类型；一次未查到不能证明旧下单失败。`SubmitObservation` 区分已接受、明确拒绝和结果未知。

`FillPage` 带下一页游标及完整性信息。累计成交与逐笔明细未对齐时不能只凭“已 FILLED”完成费用结算；分页只查询本地已知订单。

错误统一为 `MakerWouldTake / InsufficientFunds / RateLimited(retry_after) / InvalidOrder / Unauthorized / Unavailable / OutcomeUnknown / Unsupported`，保留脱敏诊断信息。核心不匹配 Binance 文本消息。

### 7.2 Binance 第一版协议选择

通过官方 `binance-sdk` 的现货模块调用以下能力；表中路径用于核验底层协议语义，不要求项目自行实现 HTTP 请求、WebSocket 协议或签名算法。具体 SDK 方法及参数以接入时锁定的发布版本为准。[R9]

| 能力 | 映射 |
| --- | --- |
| 交易规则 | `GET /api/v3/exchangeInfo`，转换过滤器 |
| 盘口 | 公共 bookTicker 订阅；必要时 `GET /api/v3/ticker/bookTicker` 重新确认 |
| 下单 | `POST /api/v3/order`，`type=LIMIT_MAKER` |
| 单订单查询/撤销 | `GET /api/v3/order`、`DELETE /api/v3/order` |
| 已知订单成交 | `GET /api/v3/myTrades`，按 `symbol + orderId` 分页 |
| 余额/费率 | `GET /api/v3/account`、`GET /api/v3/account/commission` |
| 私有流 | WebSocket API `userDataStream.subscribe.signature`，解析订阅包装中的账户与订单事件 |

以上映射已查阅官方协议，但未调用账户接口或验证实盘权限。[R1][R2][R3][R4]

客户端订单 ID 从本地 `AttemptId` 编码，遵守交易所字符及长度约束；本地永不复用一次已发送请求的 ID。交易所允许某些已结束订单 ID 再用，不构成本项目的永久幂等保证。[R1]

HTTP 超时、部分服务器错误及连接丢失可能表示执行结果未知，先核实旧请求；`NotFound` 持续无法消除歧义时隔离该任务，不通过换 ID 盲目重发。限频遵守服务端退避指示。[R1]

不使用交易所一体式 cancel-replace；首版统一走“撤单确认再下单”。公共流保活和私有流健康由 Adapter 管理，核心只接收标准健康事件。[R2][R5]

bookTicker 没有新价格不代表行情断线，但超过配置有效期（默认 5 秒）的旧盘口仍不可直接用于新订单；通过受限频约束的 REST 重新确认，并记录本地接收时间。无法确认则等待，不伪造新鲜时间。

HTTP 禁止自动重试交易提交；签名、认证头、带签名 URL 和原始私有响应不得进入 tracing。凭证仅在 Adapter 创建时注入，持久化对象不持有凭证。

### 7.3 SDK 封装与接入验收

采用官方仓库 `binance/binance-connector-rust` 发布的 `binance-sdk`，不将其他同名或相似名称库视为已选依赖。只启用所需现货及 TLS 功能，锁定具体发布版本并提交 `Cargo.lock`；不以主分支源码代替发布版本的兼容性证据。[R9]

Adapter 接入时须验证：

1. **精度与参数：** 当前核对的 SDK 下单参数支持 Decimal；仍须对锁定版本检查价格、数量、金额及费用的请求和响应转换，不经过 `f64`。Adapter 不改变核心已校验价格、数量，强制映射原生 `LIMIT_MAKER` 并传入本地生成的客户端订单 ID。[R10]
2. **重试与未知结果：** SDK 提供重试配置；交易客户端关闭 SDK 的 HTTP 自动重试，另核查 WebSocket 重连不会自动重放有副作用请求。重试与退避由运行时统一调度，SDK 调用超时不直接等于明确拒单；未知时先查原请求。只读查询可由运行时按统一限频与退避规则重试。[R9]
3. **私有流与健康：** 使用 SDK 的订阅及连接能力，将订单、成交、余额和连接变化转成标准事件。SDK 重连成功本身不能解除核心未核实屏障；须核实已知订单、未知请求及余额后再恢复交易。
4. **分页与费用：** 核验 SDK 对已知订单查单、成交分页、实际费用、费率及全部所需过滤器的覆盖，不能以 SDK 调用成功代替成交明细完整性或费用结算完成。
5. **可验证性与日志：** 锁定版本须能连接本地 HTTP/WS 模拟端点，以验证参数、错误、断线及未知结果；检查 SDK 自身日志和错误链同样不泄露凭证或原始私有数据，不能只检查自有日志。
6. **依赖兼容性：** 验证所选发布版本、feature 和传递依赖与 Rust 1.89 的兼容性。若能力或兼容性不满足，先记录具体缺口，优先选择满足要求的官方发布版本；确需少量补充调用时限制在 Adapter 内并说明原因，不绕过统一契约或静默调整最低工具链。

SDK 减少协议开发，但不替代本项目的契约测试、资金安全及恢复验证。以上验收尚未执行，不表示已安装依赖、编译 SDK 或接通账户。

`MarketKind` 保留 `Spot / Perpetual`；当前工厂拒绝永续配置。未来持仓、杠杆和保证金使用独立接口，不在现货订单中堆放无效字段。

## 8. 文件账本与恢复

### 8.1 一账户一本事实账

需求第 8.1 节目录是布局建议。本设计采用同账户一份事实账本，在一条事件批次中记录策略意图及账户资金变化，避免两份事实文件要求原子更新：

```text
data/
  runtime.lock
  control.sock
  <exchange>/<account>/<market>/
    account.lock
    snapshot.json
    snapshot.previous.json
    journal/
      events-00000000000000000001.jsonl
      events-00000000000000001001.jsonl
    quarantine/                 损坏尾部隔离副本
    views/
      status.json               可重建的查询缓存，不是恢复依据
logs/
  grid.log
  grid.1.log ... grid.4.log
```

快照内按 `StrategyId + RunId` 分区；策略状态仍独立。账户事实账损坏可能影响该账户所有策略，不承诺在共同存储失效时继续下单。目录保留账户层级用于身份隔离，不代表首版实现多账户调度。

目录标识只接受 ASCII 字母、数字、`_`、`-`，长度 1–64；用户指定的数据根目录单独规范化，禁止标识造成路径穿越。目录 0700、状态/控制文件 0600，不保存凭证。

进程持有数据根独占锁，各账户再持有账户锁。使用 `File::try_lock` 并保留句柄至退出；不能用 PID 文件存在与否替代锁，不删除另一个进程持有的锁文件。[R6]

### 8.2 记录、提交及快照

每行记录结构如下。示例为虚构的停止请求，为阅读而展开；实际每批次写一行：

```json
{
  "schema_version": 1,
  "seq": 42,
  "batch_id": "aebec80f-0000-4000-8000-000000000042",
  "committed_at": "2026-11-30T08:00:00Z",
  "payload_json": "{\"events\":[{\"kind\":\"StoppingRequested\",\"strategy_id\":\"btc-grid\",\"run_id\":\"7b9b59c0-0000-4000-8000-000000000001\"}]}",
  "checksum_sha256": "8e982788d1c76261de09b17584e8b980eaa1aac5a7bad2da954a76310bdf037b"
}
```

批次事件不能为空，`payload_json` 是被校验的原始 UTF-8 字符串。按 `schema_version / seq / batch_id / committed_at / payload_json` 顺序编码，各字段前加 8 字节无符号大端字节长度；整数先转十进制 ASCII，其余转 UTF-8。对拼接结果计算 SHA-256 并用小写十六进制保存，避免重新序列化对象键顺序改变校验结果。示例校验和使用上述规则生成，但不构成完整历史回放链。

同一账户的事件序号严格递增。读者验证版本、校验和、连续序号、批次唯一性及领域不变量；未知版本拒绝写入，不自动迁移或跳过。

业务提交逐条写完整行及换行，再 `sync_all`，成功后应答。批次可包含多个相关领域事件，但不因等待凑批延迟一笔已就绪的外部提交。

快照建议每 1000 个提交或 60 秒生成一次，任一条件满足且存在新提交即触发，暂停新批次提交完成切换；这些是技术建议值，与 60 秒追价计时无关。

快照包含账户身份、完整已提交状态、最后序号、校验和、各版本及所有去重信息。先写临时文件并同步，再将有效当前快照原子移到上一快照位置，最后将临时文件原子移到当前位置，每次目录变更都同步父目录；失败保留旧恢复链。中间没有当前文件时允许回退到有效上一快照及日志，不把文件缺失当作空账户。[R6]

切换后新建以 `last_seq + 1` 命名的新日志段并同步目录，再恢复提交。至少保留当前与上一快照，以及从上一有效快照起恢复所需的全部段；只有确认覆盖关系后才清理旧段。已完成批次和历史结算信息仍在快照中，不能随日志段清理而丢失查询历史。

首版不承诺历史无限增长时仍有固定磁盘占用；普通日志有上限，恢复账本保留真实业务历史。另行设计归档前不截断事实记录。

### 8.3 损坏与崩溃窗口

末段最后没有换行的字节只能视作未提交尾部，复制到 `quarantine` 后移除该尾部，再核实已知请求。完整行校验失败、序号断裂或中段损坏进入错误保护，不能跳过。

| 崩溃点 | 恢复动作 |
| --- | --- |
| 意图及预占尚未完成持久化 | 不应已经发送外部动作；丢弃未确认候选状态 |
| 已准备请求，但尚未发送 | 一律按可能已发出核实旧标识，不能靠内存阶段猜未发送 |
| 下单被接受，响应未落账 | 查客户端 ID 或已有交易所 ID，恢复真实订单 |
| 成交已落账，后续提交缺失 | 回放批次内动作/检查业务动作键，补调度未完成动作 |
| 撤单中崩溃 | 查询旧单及累计成交；确认终结后才考虑替换 |
| 快照替换中崩溃 | 使用有效快照及连续日志段，不按文件时间猜状态 |
| 保留挂单退出后重启 | 已知卖单保留，旧买单确认撤销后重排 |

### 8.4 普通恢复与主动新运行

普通恢复加载、锁定并校验账户本地状态；订阅私有流后缓冲事件，查询已知订单及必要成交，合并缓存后再核实余额和所有未决事项。事件无法连续覆盖时仍靠已知订单查询补齐，不能仅凭“已重连”放行交易。

恢复期间保留有效旧卖单，撤销旧买单并确认竞态成交。补齐缺失闭环动作，合并原位返买、当前启动候选及最低数量维护；不逐个历史成交重演停机期间不存在的连续底部补买。

`Stopping` 只继续停止；`Stopped` 不自动启动；`Ended` 只保留历史。费用待结算即使订单已终结仍在恢复集合中。

主动新运行先确认旧策略订单/未知请求已终结；同一批次写入旧 `RunEnded`、旧资产退出管理及新 `RunCreated`，之后才允许新意图。旧持币不占新网格、不进入新卖单来源。

相同运行记录必须使用保存的交易配置及价格表。启动发现配置指纹改变时，不悄悄套用到旧批次；要求显式 `--new-run`，或者按原配置恢复。此限制只防止隐式改写，显式新运行不要求卖完旧币。

## 9. 配置与命令

### 9.1 TOML 配置建议

以下价格、资金和交易对均为虚构示例，不是交易建议；实际资金上限须自行填写。数字字符串保留十进制语义，时间与计数使用整数。

```toml
config_version = 1
data_dir = "./data"

[runtime]
book_max_age_secs = 5
sell_reprice_after_secs = 60
retry_initial_secs = 1
retry_max_secs = 30
exit_mode = "keep_orders"
exit_timeout_secs = 30

[storage]
snapshot_every_events = 1000
snapshot_every_secs = 60

[logging]
level = "info"
directory = "./logs"
file_max_bytes = 10485760
file_count = 5

[account]
id = "main"
exchange = "binance"
market = "spot"
api_key_env = "BINANCE_API_KEY"
api_secret_env = "BINANCE_API_SECRET"

[[strategies]]
id = "btc-grid"
account = "main"
enabled = true
base_asset = "BTC"
quote_asset = "USDT"
lower_price = "60000"
upper_price = "80000"
grid_count = 40
grid_mode = "arithmetic"
grid_quote_amount = "100"
initial_buy_levels = 3
profit_retention_ratio = "0.5"

[strategies.risk]
max_capital_quote = "1000"
# 未填写 max_active_orders 时取 grid_count
# 未填写 max_buy_quote 时取 grid_quote_amount，手续费另留
```

严格解析，未知字段、重复策略标识、非法范围、错误账户引用、相互矛盾的退避参数均拒绝。首版配置只有一个 `[account]`；数据根已有其他账户的运行记录时拒绝交易启动，不把换账户当作空状态。`initial_buy_levels` 须在 `1..=grid_count`，当前盘口可用候选不足仍按需求等待。

`enabled=false` 只阻止全新策略自动启动；已有活动或未知订单的保存状态不能靠禁用配置忽略，仍须恢复管理或显式停止。

配置启动读取一次，不监听文件。业务配置指纹覆盖账户/市场/标的、网格、单格金额及留币比例；运行参数与风控使用本次启动已校验值，调低预算不撤旧单、不阻断合法卖出，只限制新买入。

本地 `config check` 不连接交易所；实际运行启动还要完成远端规则、费用、权限和数据就绪校验。凭证环境变量名可输出，值不得输出。

### 9.2 命令建议

| 命令 | 行为 |
| --- | --- |
| `grid config check --config grid.toml` | 仅本地语法与业务参数检查；不创建状态、不连接账户 |
| `grid run --config grid.toml` | 前台运行；恢复已有运行记录，启动已启用的新策略 |
| `grid run --config grid.toml --new-run btc-grid` | 显式结束该旧运行记录后按新配置开始；仍先确认旧订单终结 |
| `grid status --data-dir ./data` | 查看全部策略及数据新鲜度 |
| `grid status --data-dir ./data --strategy btc-grid --all-grids` | 完整价格表及订单视图 |
| `grid order show --data-dir ./data --id <本地订单ID>` | 订单、来源批次、逐笔成交和结算详情 |
| `grid strategy stop --data-dir ./data --id btc-grid` | 停止指定策略，撤其订单并留资产 |
| `grid strategy start --data-dir ./data --id btc-grid` | 显式启动已停止的同一记录，恢复原批次闭环 |
| `grid strategy resume --data-dir ./data --id btc-grid` | 错误修复校验后解除人工恢复屏障；不复活已结束记录 |
| `grid shutdown --data-dir ./data --mode keep_orders` | 保留挂单退出 |
| `grid shutdown --data-dir ./data --mode cancel_orders` | 对全部所管策略执行停止后退出 |

`run` 接受 `--exit-mode` 覆盖本次运行预设；退出控制命令选择更高优先级模式。`strategy start` 只针对 `Stopped`，不能代替错误修复或用新配置替换原批次。

控制命令走 `data_dir/control.sock`；`run` 是唯一交易进程，其他命令不能另开交易协调器。控制协议使用带版本和请求 ID 的一行 JSON，请求 ID 的副作用结果持久化去重；不得自动重发一次未确认的操作为新请求。

控制 socket 权限 0600，启动不盲删仍在使用的 socket；取得根锁且确认没有现存服务后才清理崩溃遗留入口。首版无远程监听。

状态查询优先读取在线已提交视图；进程不在时汇总各账户目录下的 `views/status.json`，明确标记离线缓存及各自时间，不触发恢复或交易。在线视图更新后异步原子替换缓存，缓存写入失败只报告查询故障，不改变事实账。缓存不存在则报告不可用，不声称没有订单。

查询支持 `--output table|json`，JSON 包装字段为 `schema_version / source / generated_at / last_committed_seq / data / warnings`。价格、数量、金额仍为字符串；终端表格具体美化留到实现。

操作命令区分“请求已接受”和“处理完成”。等待上限内未完成则显示真实进度并返回非零；不能把控制连接中断当作操作失败后盲目重做。

建议退出码：`0` 完成、`2` 配置/参数错误、`3` 服务或缓存不可用、`4` 执行失败、`5` 已接受但超时未完成。退出默认及 30 秒上限沿用需求，Ctrl+C/SIGTERM 使用本次运行预设。

## 10. 可观测性与日志

状态投影与策略决策分离，使用已提交状态生成。输出需求第 9.2 节全部字段，区分目标价、实际价、待买占位、活动订单、批次残余和离线数据。

每条业务日志带 UTC 时间、级别、模块、事件、结果及适用的账户、策略、运行、轮次、意图、订单和批次标识。等待原因采用稳定原因码加人类可读说明；重复等待按状态变化记录，避免每个调度周期刷屏。

建议文件日志单文件 10 MiB、总共 5 份，超过大小轮转；独立日志线程写入，不与业务账本共用提交队列。写失败及队列饱和通过 stderr 和状态故障字段报告，不能假称完整保存。普通日志不是恢复来源，日志故障不自动删除或重建账本。

日志字段使用白名单；HTTP 错误链先转换脱敏，禁止直接 Debug 整个请求、凭证结构或配置对象。进程启动摘要只列配置路径、非敏感标识和校验结果。

## 11. 本地验证与需求追踪

### 11.1 验证分层

- `grid-core`：显式事件和模拟时钟；价格生成、补买去重、逐笔结算、守恒及风控动作矩阵。
- `exchange-api`：共用 Adapter 契约测试，模拟 Adapter 与 Binance 转换均需满足；缺能力必须明确失败。
- `grid-store`：临时目录与真实文件 IO；逐写入边界崩溃、半行、坏校验、分段轮换、锁竞争。
- `grid-runtime`：模拟 Adapter、确定性定时器与可注入失败的存储；完整买卖、撤改、停止、重启、多交易对资金竞争。
- `adapter-binance`：使用锁定版本的真实 SDK 连接本地 HTTP/WS 模拟端点，验证标准契约、请求精度、maker 参数、重试控制、分页、健康及日志脱敏；不使用真实凭证，不运行 Testnet 或生产交易。
- `grid-app`：配置解析、CLI 退出码、控制操作去重、JSON 字段、离线状态和日志脱敏。

模拟 Adapter 放在测试支持中，不要求用户维护测试环境；不得将默认运行配置指向模拟端点。生产网络与本地测试入口分开，测试默认无法调用私有生产 API。

### 11.2 验收场景对应

| 需求场景 | 主要负责测试 |
| --- | --- |
| A01–A03、A66–A68 | 价格、启动选格、maker 买单与候选不足 |
| A04–A06、A12、A23、A25–A29、A78 | 闭环、去重、最低数量与底部补买 |
| A07–A09、A17、A40、A45、A47–A49、A73–A76 | 来源隔离、分笔费用、改价及利润囤币 |
| A10–A11、A24、A33–A34、A71–A72、A79 | 共享资金、风控分类、数据有效性与恢复屏障 |
| A13–A16、A19–A20、A22、A30–A32、A41、A43–A46 | 已知订单恢复、竞态、账本与停止 |
| A18、A69 | 固定区间、保留有效订单及区间外闭环卖出 |
| A21、A35–A39、A42、A70 | Adapter 契约、原生 maker 与追价 |
| A50–A53、A58–A60 | 状态视图、数据来源、日志与故障暴露 |
| A54–A57 | 不接管手工订单、无热加载、主动新运行 |
| A61–A65、A77 | 两种退出模式、控制及信号、超时未完成 |

某场景可在多个层覆盖，表格仅分配主要责任。上述是待实现测试设计，不表示已有测试。

核心数值额外覆盖：0/50%/100% 留币，基础币/计价币/第三币手续费，费用变化，数量尾差，改价前后独立份额，以及不能满足原目标时不超卖、不虚报本金回收。

### 11.3 实施阶段划分

1. 工程与核心闭环：领域模型、精确计算、状态转换、模拟 Adapter；先证明业务不变量。
2. 可靠运行：账户协调器、资金预占、文件提交、快照和恢复；通过故障场景后再接生产协议。
3. Binance 接入：锁定并验证官方 `binance-sdk`，封装规则、REST、私有流及统一错误；通过本地 HTTP/WS 模拟端点验证精度、maker、重试控制和恢复所需能力。
4. 运行入口：配置、控制、退出、状态和日志；串起全部验收场景。

这是阶段顺序，不替代逐任务实施计划。技术设计整体确认后，按阶段分别编写可执行计划并进入实现；不在设计阶段生成大量空模块。

第一阶段任务及验收边界见[核心与模拟 Adapter 实施计划](../plans/2026-11-30-phase1-core-and-adapter.md)。

## 12. 官方依据与设计审阅边界

2026-11-30 查阅以下官方资料；本次只读取公开文档，没有使用账户凭证。URL 以代码形式列出，便于实施时再次核验。

| 编号 | 资料 | 本设计核验内容 |
| --- | --- | --- |
| R1 | `https://github.com/binance/binance-spot-api-docs/blob/master/rest-api.md` | maker 订单、已知订单查询及成交分页、费率、未知结果与退避 |
| R2 | `https://github.com/binance/binance-spot-api-docs/blob/master/web-socket-api.md` | 签名订阅私有流与连接健康 |
| R3 | `https://github.com/binance/binance-spot-api-docs/blob/master/user-data-stream.md` | 订阅包装、订单/成交及费用事件 |
| R4 | `https://github.com/binance/binance-spot-api-docs/blob/master/filters.md` | 静态及动态交易规则 |
| R5 | `https://github.com/binance/binance-spot-api-docs/blob/master/web-socket-streams.md` | 公共盘口订阅 |
| R6 | `https://doc.rust-lang.org/stable/std/fs/struct.File.html` | Rust 1.89 文件锁及显式同步 |
| R7 | `https://docs.rs/rust_decimal/latest/rust_decimal/struct.Decimal.html` | 有界十进制及 checked 运算 |
| R8 | `https://docs.rs/tokio/latest/tokio/sync/index.html` | 有界消息通道及任务同步 |
| R9 | `https://github.com/binance/binance-connector-rust/blob/main/src/spot/README.md` | 官方 SDK 的现货 REST、WebSocket、认证及重试配置；发布版本兼容性仍待接入验证 |
| R10 | `https://github.com/binance/binance-connector-rust/blob/main/src/spot/rest_api/apis/trade_api.rs` | 已核对主分支 `NewOrderParams` 的 Decimal 价格、数量及客户端订单 ID；不代表所选发布版本已经验证 |

本设计建议整体审阅的技术选择为：六个 crate 的模块化单体、每账户串行协调器、单账户事实账本、TOML、Unix 本地控制及 CLI。业务默认值沿用需求；快照、日志上限及具体命令是本设计新增技术建议。

编译结果、依赖组合、故障验证及交易所账户权限均未验证；后续实施必须提供实际证据。设计确认不授予实盘下单、部署或生产账户操作权限。
