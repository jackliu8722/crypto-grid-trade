# 第一阶段验收与实际验证记录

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
