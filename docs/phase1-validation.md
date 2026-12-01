# 第一阶段验收与实际验证记录

本记录只登记实际检查和本地模拟验证。历史记录保存在 Git 中；第六轮曾有 197 个测试通过，合并后审查仍复现四项停止恢复与查询退避缺陷；旧的完成结论不能作为当前正确性的证明。

## 1. 本轮对象

| 项目 | 实际状态 |
| --- | --- |
| 日期 | 2026-12-01 |
| 分支 | `fix/phase1-review-round7` |
| 基线 | `bb69204`，本地 main 的第六轮修复合并提交；未向远端查询新状态 |
| 工作区 | 本轮修改和新增文件已按用户授权提交；推送、PR、合并与部署需单独授权，实际 Git 状态以提交历史为准 |
| 工具链 | cargo / rustc 1.94.1；额外检查 MSRV 1.89.0 |
| workspace | `grid-core`、`exchange-api`；无真实交易所、账户或网络访问 |

## 2. 实际验证

以下为最终检查结果，不把中途失败算作通过。

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace --locked --offline` | 退出码 0；203 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件单独空白检查 | 第七轮新增计划使用 `git diff --no-index --check /dev/null <文件>` 检查 |

修复过程：三项正式核心原症状回归先观察到 0 passed / 3 failed；驱动器原症状回归先观察到双查询链失败。旧状态兼容回归也先因缺少新增字段失败，补上 serde 默认值后通过。随后扩展同价/涨价/低于底价盘口、部分买入终结、重复恢复、新代次清除例外及普通追价不抬价检查。最终整仓检查以上表为准。

## 3. 测试清单

数量来自最终整仓测试的实际输出。所有时间、标识和成交事实显式注入，不依赖 sleep、真实凭证或交易所。

| 测试文件（均位于 crates/ 下） | 数量 |
| --- | --- |
| `grid-core/tests/amounts.rs` | 9 |
| `grid-core/tests/funds.rs` | 12 |
| `grid-core/tests/grid.rs` | 4 |
| `grid-core/tests/lifecycle.rs` | 11 |
| `grid-core/tests/orders.rs` | 7 |
| `grid-core/tests/repricing.rs` | 23 |
| `grid-core/tests/review_round4.rs` | 41 |
| `grid-core/tests/risk.rs` | 7 |
| `grid-core/tests/settlement.rs` | 9 |
| `grid-core/tests/strategy.rs` | 35 |
| `exchange-api/tests/adapter_contract.rs` | 13 |
| `exchange-api/tests/closed_loop.rs` | 32 |
| **合计** | **203** |

另有两个 lib 测试和两个 doc-test，各 0 项。较基线新增 6 项回归（核心 5、跨层 1），未删除或放宽既有断言，未增加依赖或事件字段。增加一个追价上下文布尔字段，缺字段反序列化默认为 false。

## 4. 第七轮修复与证据

| 问题 | 本轮处理与回归 |
| --- | --- |
| Stop 回退已确认卖单终态 | 保留 TerminalConfirmed / ReadyToReplace，不再次撤销已知终态卖单；停止后补齐费用及结算，恢复只卖剩余 .06，不重卖已成 .04 |
| 已在目标价的卖单停止撤销后无法恢复 | 保存停止恢复标记；终态与费用核实后按当前合法候选重挂，覆盖同价、更高价及目标底价；新代次清除标记，普通追价仍不抬价 |
| 停止期间买入成交后 Resume 缺首次卖单 | 显式恢复与 RecoverComplete 共用缺失卖单检查；覆盖全成与部分成交后终结，后续行情、最低维护及再次恢复不重复卖出 |
| 卖单未知结果产生重复查询，绕过限频 | 查询统一按策略和完整 OrderKey 入队去重，保留已有延后期限；覆盖真实卖单提交 Err(Unavailable)、连续查询临时错误、重复 SentUnknown、NotFound 和 Found |

驱动器正式回归检查到期前不调用 Adapter、只提交一次卖单、持续查询同一身份、资金预占不提前释放及来源守恒。兼容测试移除序列化追价上下文中的新增字段，确认仍可读取且例外默认关闭。独立 agent 阅读最终源码、回归测试与设计差异，实际重跑核心 158 项和闭环 32 项全部通过，结论为 `No issues found in the inspected scope.`。这是独立上下文的 agent 审阅，不是人类审批或远端 CI。

第六轮及更早修复证据保留在 Git 历史；旧的通过结论不替代本轮检查。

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

本轮已确认缺陷完成修复，适用的本地测试、lint、构建和 MSRV 检查通过。整体阶段仍以实施计划及上表实际覆盖边界为准：不能把 203 个测试通过表述为全部需求、全部跨层路径、真实交易、持久化或运行系统已经完成。

本地检查不能替代远端 CI、人类审阅或生产验收。截至本次提交，没有访问账户、真实下单、撤单、推送、创建 PR、合并或部署。

## 7. 复现

在包含本轮提交的分支或合并后的 `main` 上执行：

```bash
cargo test --workspace --locked --offline
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo build --workspace --locked --offline
cargo +1.89.0 check --workspace --all-targets --locked --offline
git diff --check
git diff --no-index --check /dev/null docs/superpowers/plans/2026-12-01-phase1-review-round7.md
```

`--no-index` 检查的退出码可能表示文件有差异；应结合输出判断是否存在空白错误。
