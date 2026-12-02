# 现货网格交易系统技术设计

- 日期：2026-12-02
- 版本：1.0
- 状态：依据《现货网格需求》1.0 重写；本文替代本文件此前版本及其事件驱动、WebSocket、独立恢复和事件账本设计。
- 业务依据：[现货网格需求](2026-11-30-spot-grid-requirements.md)。
- 本文是技术设计，不表示已经接入账户、提交订单、部署或获得实盘授权。

## 1. 设计目标与边界

首版采用低频、单进程、REST 轮询的现货网格程序。程序只有一个主循环，所有交易对按顺序处理；异常重启继续执行同一主循环，不实现第二套恢复状态机。

必须保持的原则：

- 核心策略不依赖 Binance 原始字段、错误码或交易对格式。
- 所有买卖订单使用交易所原生 maker-only。
- 状态以交易所查询结果为准，本地只保存策略恢复所需的订单、批次、成交和费用事实。
- 不做事件溯源、逐笔利润结算、第三币费用估值、成本分摊、WebSocket 私有流或账户历史扫描。
- 单个请求、订单或交易对失败，只影响当前动作；主循环继续处理其他交易对。
- 凭证只在 Adapter 内存中存在，不能写入状态、日志、错误或命令行参数。

首版不实现永续、杠杆、借贷、做空、Testnet、趋势持仓、自动市价清仓、手工订单接管、配置热加载、Web UI、通知和分布式运行。

## 2. 总体架构

采用模块化单体。程序内只有一个拥有可变策略状态的主循环；Adapter 执行 REST 请求；状态存储负责单文件原子读写。

```text
配置与命令
    ↓
主循环协调器
    ├─ 读取状态文件
    ├─ 查询 Adapter
    ├─ 生成本轮动作清单
    ├─ 预算与 maker 护栏
    ├─ 持久化订单意图
    ├─ 执行撤单/下单
    └─ 持久化结果
          ↓
      统一 ExchangeAdapter
          ↓
      Binance REST
```

主循环不持有网络连接或文件锁等待；每个交易对的查询和动作按顺序完成后再处理下一个交易对。单个请求必须有超时，失败记录原因并在下一轮重试。

推荐保留统一 Adapter 边界，以便未来增加其他现货交易所；新增交易所只实现 Adapter 和注册配置，不修改网格核心。Adapter 只提供 REST 能力，不向核心暴露 Binance SDK 类型。

## 3. 工程模块

首版可以继续使用现有 workspace 的 crate 名称，但职责应收敛为：

| 模块 | 职责 |
| --- | --- |
| `grid-core` | 价格生成、选格、数量取整、批次状态、预算计算和纯策略决策 |
| `exchange-api` | 统一 REST Adapter 接口及标准订单、成交、规则、盘口和错误类型 |
| `grid-store` | 单账户 JSON 状态文件、文件锁、临时文件写入、刷盘和原子替换 |
| `grid-runtime` | 主循环、查询结果归并、动作排序、失败隔离和停止控制 |
| `adapter-binance` | Binance REST、签名、规则、订单、成交和错误映射 |
| `grid-app` | 配置解析、命令、日志、Adapter 注册和状态展示 |

`grid-core` 不依赖 Tokio、HTTP、文件 IO、Binance 或墙上时钟。策略函数接收完整状态和本轮查询结果，返回候选状态及动作清单，不直接执行外部操作。

不再需要的旧职责：

- WebSocket streams、私有流健康和事件队列；
- 追加事件日志、事件回放和独立恢复模块；
- 逐笔费用估值、成本份额分摊和利润囤币结算；
- 以事件身份驱动的多层恢复屏障。

## 4. 领域状态

状态文件按账户保存一个 JSON 文档，内部按交易对分组。所有价格、数量和金额使用十进制定点字符串序列化，不使用 `f64`。

### 4.1 账户与交易对

```text
AccountState
├─ schema_version
├─ account_id / exchange
├─ strategies[]
└─ last_saved_at
```

每个交易对策略至少包含：

- 策略标识、账户和交易对；
- 启用/停止状态；
- 启动时固定的规范化价格表；
- 网格配置指纹；
- 当前买单数量目标 `initial_buy_levels`；
- 本策略订单前缀；
- 当前订单和未完成批次；
- 资金占用；
- 最后一次错误和可观测状态。

### 4.2 网格与订单

```text
GridState
├─ price_points[]
├─ cells[]
└─ active_buy_count

GridCell
├─ price
├─ buy_order: Option<OrderState>
├─ batch: Option<BuyBatch>
└─ manual_cancelled: bool
```

`OrderState` 保存：

- client order ID；
- 方向；
- 目标价和实际挂价；
- 原计划数量和当前剩余数量；
- 已成交数量；
- 交易所订单 ID（如已知）；
- 首次挂单时间和最近重挂时间；
- 状态：`Prepared`、`Unknown`、`Open`、`PartiallyFilled`、`Filled`、`Canceled`、`Expired`、`Rejected`；
- 本轮动作原因。

`BuyBatch` 保存：

- 买入订单身份；
- 买入实际成交数量；
- 买入实际成交金额；
- 基础币手续费数量；
- 实际到账数量；
- 卖出比例；
- 目标卖价；
- 当前卖单及剩余数量；
- 已完成/未完成标记。

不保存逐笔成本分摊，也不计算利润。批次成本只用于预算占用，卖单完全成交后整批释放。

### 4.3 必须保持的不变量

1. 同一格最多存在一个买单、一个未完成批次或其对应卖单。
2. 本策略创建的订单必须能通过 client order ID 前缀归属。
3. 卖单数量不能超过该批次实际到账且尚未卖出的数量。
4. 手工订单不计入策略订单数量，也不触发策略动作。
5. 未知订单结果不能释放资金占用，不能换新 ID 重发。
6. 未卖完批次的买入实际成交金额继续计入预算。
7. 停止状态不产生新增订单；已停止策略重启后不自动恢复。
8. 精度残余保留在批次中，不自动计为利润、不挪用其他持仓。

## 5. 网格生成与启动

等差和等比价格生成使用 `Decimal`：

```text
等差：P[i] = L + i × (U - L) / N
等比：P[i] = L × (U / L)^(i/N)
```

生成 `N + 1` 个价格点后，按交易所规则规范化，并检查：

- `0 < lower_price < upper_price`；
- 价格严格递增；
- 所有价格在区间内；
- 相邻价格规范化后不能相同；
- 所有买卖动作的价格、数量和名义金额有合法取整方式。

任一交易对不满足条件则拒绝启动，不静默减少网格。

启动时查询一次盘口，选择严格低于当前买一的最近 `initial_buy_levels` 个空闲网格点。每格买入数量为：

```text
floor_to_step(grid_quote_amount / buy_price)
```

数量不足最小数量或名义金额时，启动前拒绝该交易对配置。

## 6. 单轮主循环

每个交易对一轮分为“检查与收集”和“统一执行”两段。

### 6.1 检查与收集

只查询和更新内存状态，不提交订单：

1. 查询交易所当前挂单列表，只认本策略 client order ID 前缀。
2. 对本地记录仍存在、但挂单列表没有的订单，查询最终状态。
3. 对终结订单查询成交明细，直到分页完整。
4. 归并成交、手续费、剩余数量和订单状态。
5. 查询一次盘口，作为本轮唯一盘口快照。
6. 收集以下动作：
   - 买单完全成交：生成对应卖单；
   - 卖单完全成交：生成原格买单；
   - 买单被撤销或终结：释放该格；部分成交按实际到账生成批次；
   - 卖单被撤销或终结：按剩余数量收集重挂卖单；
   - 超时且卖一更低的卖单：收集撤旧单动作；
   - 活动买单少于最低数量：从当前最低活动买点向下补空闲格。

同一格只保留一个动作意图。被人工撤销的原买单不原位恢复；到达下边界时不向区间外扩展。

### 6.2 统一执行

1. 对动作按撤旧单、确认终态、挂卖单、挂买单的安全顺序排序。
2. 使用本轮唯一盘口快照进行价格和 maker 预检查。
3. 按策略预算逐笔累加买单占用；超预算的新增买单留到下一轮。
4. 下单前把所有 client order ID、动作和参数写入状态文件并刷盘。
5. 执行撤单和下单。
6. 保存每个请求的确认、明确拒绝或未知结果。

撤单结果未知时，不创建替换卖单；下一轮先查询旧订单。只有确认旧单终结并核实成交后，才可重挂剩余数量。

## 7. 买卖规则

### 7.1 买单完全成交

从成交明细读取成交数量、手续费和手续费资产：

- 基础币手续费：`actual_received = executed_qty - base_fee`；
- 计价币或第三币手续费：`actual_received = executed_qty`。

卖单数量：

```text
sell_qty = floor_to_step(actual_received × sell_ratio)
```

卖单初始价格：

```text
ceil_to_tick(max(target_sell_price, snapshot.best_ask))
```

如果取整后数量不足最小数量或名义金额，保留该批次，不强凑数量、不动用囤币。

如果成交明细缺少手续费金额或手续费资产，不能把缺失字段当作零费用；本轮不生成对应卖单，下一轮继续查询该订单成交明细。只有成交数量和费用事实完整后，才允许计算实际到账。

买单完全成交后，最低买单数量是否不足由本轮统一缺口计算处理，不在单个成交事件中单独补单。

### 7.2 买单部分成交后终结

确认最终成交数量和成交明细后，将实际到账部分作为独立批次。满足交易规则才挂卖单，否则保留批次和网格占用。该格在批次完成前不能开启新买入。

### 7.3 卖单成交、撤销和追价

- 卖单完全成交：整批释放预算，在原买入格收集返买动作。
- 卖单部分成交后终结：只按剩余数量重挂，不重复使用已成交数量。
- 卖单超过 `reprice_wait_ms` 且本轮卖一低于当前挂价：收集撤旧动作；确认旧单终态后，按剩余数量和 `max(target_price, best_ask)` 重挂。
- 卖一同价或更高时不撤单、不抬价。
- 停止中不新增重挂卖单、补买单或返买单，只记录成交并完成撤单核实。

## 8. 预算、精度与风控

策略预算只限制新增买单，不阻断有批次来源且数量合法的卖单。

预算占用为：

```text
活动买单名义金额
+ 结果未知买单预留金额
+ 未卖完批次的买入实际成交金额
+ 本轮待提交买单名义金额
```

未卖完批次按全额买入实际成交金额占用，卖单完全成交后整批释放。不得用“买价 × 净到账数量”替代真实买入成交金额。

每次下单前检查：

- 价格步长；
- 数量步长；
- 最小/最大数量；
- 最小/最大名义金额；
- 数量不超过批次实际可卖余额；
- 原生 `LIMIT_MAKER`；
- 本轮盘口快照仍在有效期内。

预算不足、余额不足、盘口过期、区间越界和明确 maker 拒单只影响当前动作；未知结果则保留占位并等待查询。

不实现趋势判断，不依据行情预测自动停止卖出。需要长期持有时停止该交易对策略。

## 9. 统一 Adapter 契约

Adapter 只包含 REST 查询和交易动作：

```rust
pub trait ExchangeAdapter: Send + Sync {
    fn instrument_rules(&self, instrument: &InstrumentId)
        -> AdapterFuture<'_, InstrumentRules>;
    fn best_book(&self, instrument: &InstrumentId)
        -> AdapterFuture<'_, BookSnapshot>;
    fn open_orders(&self, instrument: &InstrumentId)
        -> AdapterFuture<'_, Vec<OrderSnapshot>>;
    fn query_order(&self, key: &OrderKey)
        -> AdapterFuture<'_, QueryObservation>;
    fn order_fills(&self, query: &OrderFillQuery)
        -> AdapterFuture<'_, FillPage>;
    fn place_maker(&self, request: &PreparedOrder)
        -> AdapterFuture<'_, SubmitObservation>;
    fn cancel_order(&self, key: &OrderKey)
        -> AdapterFuture<'_, CancelObservation>;
    fn balances(&self)
        -> AdapterFuture<'_, Vec<BalanceSnapshot>>;
}
```

接口不包含 WebSocket、私有流、连接健康或事件队列。

统一错误：

```text
MakerWouldTake
InsufficientFunds
RateLimited { retry_after_ms }
InvalidOrder
Unauthorized
Unavailable
OutcomeUnknown
Unsupported
```

下单和撤单必须区分：

- 明确拒绝：该动作失败，下一轮按新盘口或新状态重算；
- 结果未知：保留原 client order ID，下一轮查询；
- 查询 `NotFound`：不能直接证明下单失败；连续核实并确认成交明细无记录后才允许按同一 ID 重试。

### 9.1 Binance Adapter

使用官方 `binance-sdk` 的现货 REST 能力，SDK 类型只存在于 `adapter-binance`：

| 能力 | Binance 接口 |
| --- | --- |
| 交易规则 | `GET /api/v3/exchangeInfo` |
| 盘口 | `GET /api/v3/ticker/bookTicker` |
| 当前挂单 | `GET /api/v3/openOrders` |
| 下单 | `POST /api/v3/order`，`LIMIT_MAKER` |
| 查单 | `GET /api/v3/order` |
| 撤单 | `DELETE /api/v3/order` |
| 成交明细 | `GET /api/v3/myTrades`，按已知订单分页 |
| 余额 | `GET /api/v3/account` |

交易提交和撤单关闭 SDK 自动重试。响应超时、连接丢失、响应截断或成功响应无法解析均按 `OutcomeUnknown` 处理；只读查询的响应解析失败返回 `Unavailable`。

首次成交明细查询必须从可覆盖该订单全部成交的游标开始，后续使用明确的 `fromId` 分页；只有确认完整后才能使用成交数量和手续费生成卖单。

规则映射必须兼容 Binance 当前 `permissionSets` / `isSpotTradingAllowed` 等现货权限字段，不只检查旧 `permissions` 字段。

## 10. 持久化与异常重启

每个账户一个 JSON 状态文件：

```text
data/
  runtime.lock
  <exchange>/<account>/state.json
  <exchange>/<account>/state.json.tmp
  logs/
```

文件要求：

- 进程和账户独占锁；
- 临时文件写入并 `sync_all`；
- 原子替换；
- 保存 `schema_version`；
- 状态损坏、账户或交易对无法归属时停止该账户，不猜测订单和持仓；
- 不保存凭证、签名、认证头或完整私有响应。

下单前先保存订单意图；结果保存后再更新订单状态。异常重启时：

1. 读取并校验状态文件；
2. 查询本策略当前挂单；
3. 查询本地记录但交易所没有的订单最终状态；
4. 查询已终结订单的完整成交明细；
5. 根据同一套主循环规则生成缺失卖单、返买和最低买单；
6. 对结果未知订单继续使用原 client order ID 查询，不换 ID 重发；
7. 已停止策略不自动恢复。

不扫描账户全量历史成交，不接管手工订单。

正常启动发现状态文件中的网格配置指纹与当前配置不一致时，拒绝直接运行并保留旧状态。需要结束旧策略、确认旧订单终结后，显式创建新策略运行；不能静默覆盖旧价格表、订单关系或未完成批次。

## 11. 配置、命令与可观测性

配置启动时读取一次。核心配置包括：

- `lower_price`、`upper_price`、`grid_count`、`grid_mode`；
- `grid_quote_amount`、`initial_buy_levels`、`sell_ratio`；
- 必填 `strategy_budget`；
- `poll_interval_ms`、`reprice_wait_ms`；
- 数据目录、账户标识、交易所标识、交易对标识和 client order ID 前缀。

建议命令：

```text
grid config check --config grid.toml
grid run --config grid.toml
grid status --data-dir ./data
grid strategy stop --data-dir ./data --id <strategy>
```

状态查询只读，不触发恢复、下单或撤单。按交易对展示：

- 网格价格；
- 当前挂单方向、目标价、实际价、数量和状态；
- 未完成批次、实际到账、剩余数量；
- 结果未知请求；
- 预算占用；
- 最后查询时间和错误原因。

日志记录下单、撤单、成交、追价、未知结果、重试和交易对标识。日志、错误和状态输出全部脱敏。

## 12. 验证与实施顺序

验证只使用本地 HTTP 模拟服务和虚构凭证，不连接 Testnet 或生产账户。

重点验证：

1. 等差、等比价格生成和精度校验；
2. 启动选格及固定计价币金额换算；
3. 买单成交后按基础币手续费计算实际到账；
4. `sell_ratio`、数量步长和最小名义金额；
5. 卖单成交、部分成交、撤单、重挂和追价；
6. 预算占用按买入实际成交金额保留；
7. 结果未知、响应无法解析和原 client order ID 查询；
8. 重启使用同一主循环补齐动作；
9. 多交易对互不阻塞；
10. 手工订单不接管；
11. 状态文件损坏、原子替换和锁竞争；
12. 凭证脱敏和状态查询无副作用。

实施顺序：

1. 重新收敛 `grid-core` 状态和纯决策函数；
2. 建立 JSON 状态存储与原子写入；
3. 实现 REST Adapter 契约和 Binance 映射；
4. 实现单交易对轮询主循环；
5. 扩展多交易对、停止、状态查询和日志；
6. 通过 A01–A23 验收场景后，再考虑真实账户接入。

现有阶段 1～3 代码和计划是依据旧需求形成的实现记录，不能直接视为本设计已经实现；后续应按本设计重新评估、拆分或废弃。
