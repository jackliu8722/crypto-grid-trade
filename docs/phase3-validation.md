# 第三阶段「Binance 接入」验收与实际验证记录

> 仅登记 2026-12-02 在 `feat/phase3-binance-adapter` 分支实际执行的命令与结果。本记录不表示已连接真实账户、已使用 Testnet、已实盘下单或已部署；契约与业务规则以 [第三阶段设计补遗](superpowers/specs/2026-12-02-phase3-binance-adapter-design.md)（已批准）和 [需求 §3.5.1](superpowers/specs/2026-11-30-spot-grid-requirements.md) 为准。

## 1. 本轮对象

- 新增 `adapter-binance` crate：官方 `binance-sdk = "=80.1.0"`（`default-features = false`，`spot` + `rustls-tls`）、协议映射、本地 HTTP/WS 模拟端点测试。
- `exchange-api`：增量增加可后台写入的共享有界事件流（`AdapterEventStream::shared` / `AdapterEventSender`），trait 方法签名不变。
- `grid-core`：`FillObservation.fee` 改为 `Option<ActualFee>`；`CellBuy.base_fee_qty` 记录扣基础币的买入手续费；卖出来源按净到账。
- `grid-runtime`：`TaskRunner` 启用 IO/时间驱动；成交按扣费资产如实入账，费用缺失的份额保持待结算。
- 需求 §3.5.1 按用户 2026-12-02 决定修订：第三币费用只记录、不估值、不阻塞；盈亏与估值以交易所数据为准。

## 2. 实际验证

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo test --workspace --locked` | 退出码 0；361 passed / 0 failed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件空白检查 | `git diff --no-index --check /dev/null <文件>` 逐个检查，均无空白问题 |

`Cargo.lock` 已锁定 SDK 及其传递依赖；workspace 从四个 crate 增至五个，锁文件包数由 66 增至约 315（含 dev-dependency）。`tokio` 由 1.53.1 解析为 1.54.1，本仓库各 crate 的 feature 声明不变。

## 3. 测试清单与证据分层

| 测试文件（crates/ 下） | 数量 | 证据类型 |
| --- | --- | --- |
| `adapter-binance/tests/skeleton.rs` | 4 | 显式端点、凭证脱敏、能力声明 |
| `adapter-binance/tests/mapping.rs` | 7 | 标识、订单状态、扣费资产、错误分类 fixture |
| `adapter-binance/tests/rules.rs` | 4 | `exchangeInfo` 过滤器映射与本地校验 |
| `adapter-binance/tests/rest.rs` | 11 | 本地 HTTP 模拟端点的 REST 行为 |
| `adapter-binance/tests/streams.rs` | 6 | 事件映射、健康门控、本地 WS 模拟端点 |
| `adapter-binance/tests/e2e.rs` | 2 | Binance Adapter + 本地模拟交易所 + `grid-runtime` 端到端闭环 |
| `exchange-api/tests/shared_stream.rs` | 3 | 共享有界事件流与溢出不健康标记 |
| `grid-runtime/tests/phase3_fees.rs` | 3 | 净到账、第三币费用不阻塞、恢复结算 |
| `grid-runtime/tests/recovery_gate_regressions.rs` 等既有回归 | — | 既有 321 项行为不回归（按实际输出计入 361） |

### 映射表 G1–G17 的证据

| 契约 | 回归证据 |
| --- | --- |
| G1 标识 | `identifiers_are_mapped_both_ways`、`place_maker_uses_native_limit_maker_and_decimal_strings` |
| G2 客户端订单 ID | `client_order_id_is_conservatively_validated`、`invalid_client_order_id_is_rejected_without_sending` |
| G3 下单 | `place_maker_uses_native_limit_maker_and_decimal_strings`（断言 `type=LIMIT_MAKER`、`Decimal` 字符串、不经 `f64`） |
| G4 明确拒单 | `submit_rejections_and_unknown_results_are_not_confused`、`numeric_error_codes_are_classified_before_message_text` |
| G5 结果未知 | 同上（503 → `OutcomeUnknown`）；`cancel_confirms_only_terminal_responses` |
| G6 限频/时间窗 | `rate_limit_is_surfaced_as_structured_error`；`-1021` 分类由 `matching_engine_rejects_use_only_documented_fixed_text` 旁证 |
| G7–G8 查单 | `query_order_found_not_found_and_unknown_status` |
| G9 撤单 | `cancel_confirms_only_terminal_responses`、`sdk_auto_retry_is_disabled_for_get_and_delete` |
| G10 成交明细 | `my_trades_records_all_fee_assets_and_filters_other_orders`、`missing_fee_is_reported_as_none_not_zero` |
| G11 静态规则 | `exchange_info_filters_map_to_domain_rules`、`unsupported_symbols_are_rejected_before_startup` |
| G12 动态校验 | `local_validation_checks_steps_bounds_and_notional`、`local_maker_precheck_is_advisory_and_uses_received_book` |
| G13 余额 | `balances_commission_and_book_are_mapped_with_injected_time` |
| G14 费率 | 同上（standard + tax 保守费率） |
| G15 盘口 | 同上（`received_at` 为注入时钟） |
| G16 私有流 | `execution_report_produces_order_and_fill_with_real_fee_asset`、`local_ws_mock_drives_logon_subscribe_and_event_delivery`、`failed_private_connection_reports_unhealthy` |
| G17 账户级事件 | `account_balance_termination_and_foreign_symbol`（按订阅交易对过滤，不做策略归属） |

## 4. 端到端与故障场景证据

- `end_to_end_buy_sell_settlement_over_local_mock_exchange`：买单 POST → 成交扣 BTC → 净到账 0.0999 作为卖单来源 → 卖单 POST 断言 `quantity=0.0999` 且 `type=LIMIT_MAKER` → 恢复查单（按真实客户端 ID）→ 卖单成交扣 USDT → 结算关闭。脚本化响应全部来自本地 HTTP/WS 模拟端点。
- `maker_rejection_and_unknown_result_are_not_confused`：A35 明确 maker 拒单不降级为 taker；A14 结果未知不换 ID 重发，按原客户端 ID 查单。
- `local_ws_mock_drives_logon_subscribe_and_event_delivery`：SDK `session.logon` → `userDataStream.subscribe.signature` 成功后才报 `Health{connected:true}`；断连/失败报不健康。
- `q7_sell_fill_without_recovered_fee_blocks_release`（既有回归，本轮调整断言）：费用缺失时份额保持待结算、不放行。
- 重启恢复、停止撤单与成交并发、多策略隔离等场景沿用第二阶段 `crash_windows.rs` / `recovery_gate_regressions.rs` 的既有证据；本轮未用 Binance Adapter 重跑这些场景，见 §6 边界。

## 5. 契约 H 的证据

- `buy_fee_in_base_uses_net_received_quantity_as_source`：买入成交毛量 0.100、扣 BTC 0.0001，轮次 `batch_qty = 0.0999`。
- `quote_and_third_asset_fees_do_not_change_received_base`：扣 USDT / BNB 时基础币到账不变。
- `recovery_settles_third_asset_fee_without_valuation`：扣 BNB 的卖单份额照常结算、不做本地估值。
- `recovery_gate_regressions.rs` 中费用缺失场景：不放行。

## 6. 未验证边界与生产边界

- **真实账户、Testnet、实盘下单/撤改单、部署、启停服务、生产凭证与生产配置修改均未授权、未执行**。实现交易能力、通过测试或本地模拟端点运行不替代授权。
- SDK 接入验收只对本地 HTTP/WS 模拟端点完成；未连接 Binance 生产或 Testnet 端点，未核验真实签名响应、私有流事件覆盖、24 小时连接续期与限频行为。
- 进程级崩溃、断电、磁盘故障、跨平台 TLS/锁语义未做实验；本轮崩溃证据沿用第二阶段文件 IO 场景。
- `newClientOrderId` 的官方字符集与 36 字符上限出处未在官方页面核验到，`client_order_id_valid` 为保守校验（补遗 §2 标 `Unverified`；官方说明只确认「在未成交订单中唯一」）。
- SDK 重连后是否自动恢复用户数据订阅未验证；实现禁用 `auto_session_relogon`，断开后必须重新订阅成功才报健康。
- `PERCENT_PRICE` 族过滤器不在本地评估，依赖交易所原生 `LIMIT_MAKER` 与拒单反馈。
- 账户级共享余额协调未实现；按用户确认的方案 A，`strategy_budget` 是每策略上限，多策略合计可能超过账户实际可用余额，真实场景下由交易所以余额不足明确拒单。
- 第三币费用不折算到计价币，净盈亏不含该金额；按用户 2026-12-02 决定，以交易所数据为准。
- 费用缺失的**买入**成交按毛量记账（核心不猜测净额）；恢复路径下费用缺失份额不结算、不放行。运行事件循环中该情形仍需阶段 4 入口把关。
- 公共接口变更：`FillObservation.fee` 改为 `Option<ActualFee>`、`CellBuy` 增加带 `#[serde(default)]` 的 `base_fee_qty`。旧阶段 2 快照缺字段按 0 处理；阶段 3 无迁移工具，`schema_version` 未知版本仍拒绝写入、不自动迁移或跳过。
- 阶段 4 内容（TOML/CLI、控制 socket、状态视图、日志轮转、退出信号、真实请求退避计时执行、运行事件循环中的归属过滤）未实现。

## 7. 与计划/设计的偏差

| 项 | 说明 |
| --- | --- |
| REST 调用方式 | 通过 SDK 的 `RestApi::send_request` / `send_signed_request`（SDK 负责签名、时间戳、超时与结构化错误），响应按本项目最小模型反序列化；未逐端点调用 SDK 生成的参数结构体 |
| `QueryFillDetails` 缺交易所订单 ID | 标准 `FillKey` 不带 `exchange_order_id`，Adapter 在 `myTrades` 前先按客户端 ID 查单换取订单 ID；不改 `exchange-api` 公共接口 |
| WS 回调编排 | SDK `on_message` 会阻塞调用线程，Adapter 为每条流起一个线程；`auto_session_relogon(false)`，健康只在 logon 与订阅都成功后上报 |
| 需求 §3.5.1 | 按用户决定把「第三币费用另行估值」改为「只记录、不估值」，已同步修改需求文档 |
| 验证方式 | 交付前用 `adapter-binance/tests/e2e.rs` 作为独立端到端探针（不进入生产代码、按验收场景写），未按实现内部形状写断言 |

## 8. Git / PR 状态

Task 1–7 均以本地提交位于 `feat/phase3-binance-adapter`；阶段 3 设计补遗（已批准）、实施计划与验收记录已纳入版本控制。无 push、无 PR、无合并、无部署。合并须按 AGENTS.md §7 单独授权并满足目标仓库检查。
