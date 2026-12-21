# crypto-grid-trade

基于 Rust 2024 edition 实现的 **Binance 现货 REST-only 固定网格交易系统**。采用单账户原子 JSON 状态持久化、两段式 REST 轮询（先全量只读查询后收集动作、再逐笔持久意图并提交）、原生 `LIMIT_MAKER` 挂单与进程级内存限频准入。

> **安全边界提示**：本仓库不包含任何真实凭证或内置生产账户默认配置。构建与本地测试仅使用模拟 HTTP 端点与虚构凭证；接入真实 Binance 账户、实盘下单或生产部署需明确操作授权与独立风险评估。

---

## 1. 仓库结构与依据

Workspace 包含六个 crate：

| Crate | 职责 |
| --- | --- |
| `crates/grid-core` | 纯领域模型、等差/等比固定网格生成、卖量比例/预算计算、REST 轮询规划与不变量校验 |
| `crates/exchange-api` | 标准 REST-only `ExchangeAdapter` 契约、观测/回执/错误类型 |
| `crates/grid-store` | 单账户 JSON 原子状态文件（`state.json`）、共享数据根锁、账户独占文件锁、权限与旧目录兼容拒绝 |
| `crates/grid-runtime` | 单账户 REST 轮询协调器（`Poller` / `PollingRuntime`）、意图先持久化后执行、纯内存延后队列与重开屏障 |
| `crates/adapter-binance` | Binance 现货 REST 协议映射（`binance-sdk`）、规则/盘口/挂单/`myTrades` 完整分页/下单撤单、进程级共享内存限频与结构化错误分类 |
| `crates/grid-app` | TOML 配置解析与业务指纹、共享根锁启动引导、定时轮询循环、`control.sock` 停止控制、`SIGINT`/`SIGTERM` 安全退出、只读状态视图、双路脱敏业务日志与 `grid` CLI |

核心设计文档：
- [现货网格需求](docs/superpowers/specs/2026-11-30-spot-grid-requirements.md)
- [现货网格技术设计](docs/superpowers/specs/2026-11-30-spot-grid-technical-design.md)
- [开发规划](docs/development-plan.md)
- [开发契约（AGENTS.md）](AGENTS.md)

---

## 2. 构建与本地验证

工具链要求：日常使用 `rust-toolchain.toml` 指定的 `stable`，最低支持版本（MSRV）为 Rust `1.89`。

```bash
# 构建 workspace（含 grid 二进制）
cargo build --workspace --locked

# 运行全套本地自动化测试（仅使用本地模拟 HTTP 与虚构凭证）
cargo test --workspace --locked

# 代码格式、静态检查与 MSRV 验证
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo +1.89.0 check --workspace --all-targets --locked
```

---

## 3. 配置说明与环境变量

参考脱敏模板：[examples/grid.example.toml](examples/grid.example.toml)。配置仅在启动时一次性读取，**不支持热加载**；解析采用严格模式（拒绝未知字段、重复键与非法字符）。

### 3.1 顶层与账户字段（`[[accounts]]`）

| 字段 | 类型 / 约束 | 说明 |
| --- | --- | --- |
| `data_dir` | 非空路径字符串 | 状态与日志根目录；由运行者提供，可为相对路径 |
| `exchange_id` | `"binance"` | 当前只支持 Binance 现货 |
| `account_id` | `1..=64` 字节，`[A-Za-z0-9_-]` | 同配置内唯一账户标识，对应存储目录名 |
| `rest_endpoint` | `http://` 或 `https://` URL | 显式注入目标 REST 地址（禁止携带 userinfo、`?query`、`#fragment` 或控制符） |
| `api_key_env` / `api_secret_env` | 合法环境变量名 | 仅写变量名，运行前通过环境变量注入真实凭证，禁止把密钥写入 TOML |
| `request_timeout_ms` | 正整数（`> 0`） | 单次 REST 请求超时（毫秒） |
| `book_max_age_ms` | 正整数（`> 0`） | 单轮唯一盘口快照允许的最大有效期（毫秒） |

### 3.2 策略字段（`[[strategies]]`）

| 字段 | 类型 / 约束 | 说明 |
| --- | --- | --- |
| `strategy_id` | `1..=64` 字节，`[A-Za-z0-9_-]` | 全局唯一策略标识 |
| `exchange_id` / `account_id` | 须引用已配置账户 | 归属账户 |
| `base_asset` / `quote_asset` | 大写字母/数字，且两者不可相同 | 交易对基础币与计价币 |
| `market` | `"spot"` | 仅支持现货 |
| `enabled` | `true` / `false` | 禁用策略仍参与配置/前缀冲突校验；已有未彻底停止策略不可仅靠改 `enabled = false` 遗忘订单 |
| `client_order_prefix` | 非空且同账户内互不前缀包含 | 用于生成客户订单号并区分本策略挂单与人工挂单 |
| `lower_price` / `upper_price` | 十进制字符串，`lower < upper` | 网格价格上下界（字符串精确解析，超精度不舍入） |
| `grid_count` | 正整数（`> 0`） | 网格区间数（生成 `grid_count + 1` 个网格价位） |
| `grid_mode` | `"arithmetic"` / `"geometric"` | 等差或等比网格 |
| `grid_quote_amount` | 十进制字符串（`> 0`） | 每格计划买入计价币名义金额 |
| `initial_buy_levels` | 正整数（`> 0`） | 启动及平时维护的目标活跃买单数 `N` |
| `sell_ratio` | 十进制字符串（`(0, 1]`） | 买入实际到账数量中用于挂卖单的比例 |
| `strategy_budget` | 十进制字符串（`> 0`） | 策略计价币预算上限（只限制买单与未知买单占位，不阻断合法闭环卖单） |
| `poll_interval_ms` | 正整数，默认 `3000` | 轮询间隔（毫秒） |
| `reprice_wait_ms` | 正整数，默认 `60000` | 卖单超时且卖一更低时的追价等待时间（毫秒） |

### 3.3 准备配置文件与环境变量示例

```bash
cp examples/grid.example.toml grid.toml
# 编辑 grid.toml（替换 rest_endpoint、data_dir 与策略参数），并在环境注入凭证：
export BINANCE_PRIMARY_API_KEY="your_api_key_here"
export BINANCE_PRIMARY_API_SECRET="your_api_secret_here"
```

---

## 4. `grid` CLI 运行手册

编译后可使用 `cargo run --locked -p grid-app -- ...` 或直接使用 `target/debug/grid`（或 `--release` 二进制）。

### 4.1 本地配置检查

```bash
grid config check --config grid.toml
```

- **用途**：检查 TOML 语法、字段完整性、前缀/标识冲突与配置环境变量是否存在（非空）。
- **特点**：零网络请求、不创建 `data_dir`、不持有锁、不校验交易所动态交易对步长/名义额规则。
- **输出 / 退出码**：成功返回退出码 `0` 并输出账户与策略计数；失败返回退出码 `2` 并输出脱敏错误类别。

### 4.2 启动轮询主循环

```bash
grid run --config grid.toml
```

- **启动行为**：
  1. 一次性校验配置并从环境变量读取凭证（不会写盘或打印凭证）；
  2. 获取 `<data_dir>/runtime.lock` 数据根独占锁及各账户 `account.lock`；
  3. 存量账户先本地核对配置指纹、网格价格表、订单事实与批次守恒（已初始化账户的策略集合固定，不能原地追加新的启用策略）；全新空账户的启用策略会先拉取规则并完成全网格静态合法性校验，全部通过后一次性初始化写入；
  4. 引导通过后绑定 `0600` 权限的 `<data_dir>/control.sock`，并打开终端（`stderr`）与 `<data_dir>/logs/grid.log` 双路脱敏业务日志。
- **安全停止进程（`SIGINT` / `SIGTERM` / `Ctrl-C`）**：
  - 轮询休眠期间收到信号立即退出（退出码 `0`）；
  - 正在执行 `run_once` 时等待当前步骤与原子写盘安全完成后再退出；
  - **进程信号退出不会置 `stopped = true`，也不会自动撤销活动挂单**。
- **退出码**：
  - `0`：正常退出（所有策略已停止/禁用，或收到 `SIGINT`/`SIGTERM`）
  - `1`：所有活跃账户进入 `ReopenRequired` 阻断屏障（`all active accounts require reopen`）
  - `2`：参数、配置、状态预检或控制 socket 错误

### 4.3 只读状态查询

```bash
grid status --data-dir ./data
```

- **用途**：无锁只读查看已原子提交的账户快照（价格表、挂单、剩余量、未完成批次、未知请求、预算占用、`stop_intent`）与非权威 `<data_dir>/status.json`（`last_query_at`、`last_error`）。
- **特点**：**零 HTTP 请求、不修改任何文件、不触发恢复**。若任意账户状态损坏/缺失/权限异常或 `status.json` 损坏，整条命令返回 `status unavailable`（退出码 `2`），绝不返回误导性的空挂单。

### 4.4 请求停止单个策略

```bash
grid strategy stop --data-dir ./data --id btc_usdt_grid
```

- **用途**：通过 `<data_dir>/control.sock` 向运行中的唯一 `grid run` 所有者发送停止指令。
- **行为**：所有者原子持久化 `stopped = true` 并立即唤醒该策略执行普通轮询撤单，确认订单终结并查清成交事实后进入 `Stopped`。仅该策略不再下新买单/卖单，不影响同账户其他策略。
- **常见返回**：
  - 退出码 `0`：`strategy stop requested: stopping (orders pending)` 或 `strategy stop complete: stopped`
  - 退出码 `1`：`runtime not running`（`grid run` 未启动时不会另起协调器或修改磁盘）或 `account requires reopen`
  - 退出码 `2`：`unknown strategy` / `invalid strategy id` / `strategy stop failed` / `control channel unavailable`

---

## 5. 数据目录结构与权限

```text
data/
  runtime.lock                     # 进程级数据根独占锁（0600，不通过删文件解锁）
  control.sock                     # 本地停止控制 Unix socket（0600，退出时清理）
  status.json                      # 非权威只读查询/错误元数据（0600，仅存静态错误码与时间戳）
  logs/                            # 业务日志目录（0700）
    grid.log                       # 单行脱敏业务日志（0600）
  <exchange>/<account>/
    account.lock                   # 账户独占文件锁（0600）
    initialized                    # 账户显式初始化身份标记（0600）
    state.json                     # 唯一权威账户交易状态（0600，temp+sync_all+rename 原子替换）
    state.json.tmp                 # 原子替换临时文件（不允许手工提正）
```

> 禁止使用符号链接指向数据目录、状态文件、控制 socket 或日志文件；拒绝权限非私有的状态/元数据文件，也不自动删除或迁移旧版本遗留目录。

---

## 6. 运维注意事项与常见处置

1. **停进程 vs 停策略**：
   - 要维护/重启服务且保留盘口挂单，用 `SIGINT`/`SIGTERM`；
   - 要让系统彻底撤销策略挂单并不再恢复，必须先在运行中执行 `grid strategy stop --data-dir <path> --id <strategy>`，并通过日志或 `grid status` 确认挂单全部终结、`stop_intent=true`。
2. **重启与遗留卖单人工处理**：
   - 重新启动 `grid run` 时，仍活动且核实一致的旧买单会继续保留并跟踪，按最低买点规则向下补缺口；
   - 停机期间已终结的旧买单、旧卖单以及重启前遗留的待卖/待返买闭环**不会自动追价或自动补挂**，交由人工核查处理（原有订单记录与预算占用保守保留）。
3. **修改策略参数（配置指纹校验）**：
   - 策略网格边界、网格数/模式、单格金额、买单数、`sell_ratio`、预算、`poll_interval_ms`、`reprice_wait_ms` 等任一业务参数变更都会改变配置指纹。
   - 若直接修改已初始化策略参数或在已有账户中原地追加新的启用策略，启动预检会拒绝（防止破坏已有价格表与批次）；请先停止旧策略并结清人工处理项，再使用新的独立 `data_dir` 或新 `account_id`（搭配新 `strategy_id` 与不重叠的 `client_order_prefix`）启动新参数策略，不要直接删改未结清的旧状态目录。
4. **遇 `ReopenRequired` / `all active accounts require reopen`**：
   - 发生于原子保存失败、存储结构损坏或运行被异常中断；程序故意阻断后续交易，防止重复下单。
   - 请先用 `grid status --data-dir <path>` 与 `logs/grid.log` 核对 `last_error`（例如 `account_store_error`）和磁盘空间/目录权限；必要时对照交易所实盘订单/成交状态确认无误后，再重新启动 `grid run`。
5. **`status.json` 常见脱敏 `last_error` 分类**：
   - `query_rate_limited`：收到交易所 429/418 冷却限制；
   - `query_local_deferred` / `action_local_deferred`：本地内存限频准入延后（未发送请求，下个窗口或到期自动恢复）；
   - `query_unauthorized`：凭证无效或无权限；
   - `query_timeout_*` / `query_unavailable`：网络超时或响应异常；
   - `account_store_error` / `account_reopen_required`：存储持久化失败或阻断。
6. **已知边界**：
   - 未知结果的下单请求在连续多轮查询返回 `NotFound` 后，当前仍保持保守待核实（不自动用同 ID 重发），需人工结合交易所成交记录核查；
   - 只读查询成本若持续高于窗口限额，当前不跨轮续传；
   - 交易所若触发极少数截断错误响应体，`binance-sdk` 可能丢失 `Retry-After` 头，此时限频器默认保守冷却 1 秒；
   - 同交易对上人工手工下的订单不会被接管、统计或因 `strategy stop` 撤销。
