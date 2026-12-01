# 第一阶段验收与实际验证记录

本记录只登记实际检查和本地模拟验证。历史记录保存在 Git 中；第四轮曾有 161 个测试通过，合并后审查仍复现七项缺陷；旧的完成结论不能作为当前正确性的证明。

## 1. 本轮对象

| 项目 | 实际状态 |
| --- | --- |
| 日期 | 2026-12-01 |
| 分支 | `fix/phase1-review-round5` |
| 基线 | `0c9488f`，本地 main 的第四轮修复合并提交；未向远端查询新状态 |
| 工作区 | 本轮修改和新增文件已按用户授权提交；推送、PR、合并与部署需单独授权，实际 Git 状态以提交历史为准 |
| 工具链 | cargo / rustc 1.94.1；额外检查 MSRV 1.89.0 |
| workspace | `grid-core`、`exchange-api`；无真实交易所、账户或网络访问 |

## 2. 实际验证

以下为最终检查结果，不把中途失败算作通过。

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace --locked --offline` | 退出码 0；186 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked --offline` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked --offline` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件单独空白检查 | 第五轮新增计划使用 `git diff --no-index --check /dev/null <文件>` 检查 |

修复过程：核心原症状定向回归先观察到 5 项失败、1 项对照通过；驱动器的资金等待、原 ID 查询和成交身份回归也观察到失败。独立复核及自审增加乱序、历史份额恢复、早到身份和组装原子性回归。中途恢复 fixture、格式和 lint 问题已处理，最后检查结果以上表为准，不表述为全程无失败。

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
| `grid-core/tests/review_round4.rs` | 27 |
| `grid-core/tests/risk.rs` | 7 |
| `grid-core/tests/settlement.rs` | 9 |
| `grid-core/tests/strategy.rs` | 35 |
| `exchange-api/tests/adapter_contract.rs` | 13 |
| `exchange-api/tests/closed_loop.rs` | 29 |
| **合计** | **186** |

另有两个 lib 测试和两个 doc-test，各 0 项。较基线新增 25 项回归（核心 13、跨层 12）。本轮新增回归集中在 review_round4 与 closed_loop；既有测试按具体份额事件契约同步，未增加依赖。

## 4. 第五轮修复与证据

| 问题 | 本轮处理与回归 |
| --- | --- |
| 补买 WS 成交早于 REST ACK 丢失 | 首个可信观察将 pending 转为活动买单，保留累计；覆盖早到完全/部分成交与迟到 ACK |
| 恢复屏障过滤卖单留下错误代次 | 被过滤动作不登记 reprice，恢复后只登记实际输出身份 |
| 替换单沿用旧费用/结算完成 | 具体 OrderKey + SliceId + qty 独立完成覆盖；重复、乱序、冲突份额及多代次回归 |
| 旧卖单迟到 ACK 错报资产异常 | 已知历史代次幂等合并身份，不覆盖当前代次；冲突 ID 仍拒绝 |
| driver 成交事件 ID 碰撞 | 完整 FillKey 长度编码，买卖跨订单相同 trade ID 回归，核心批次与资金来源双向逐项核对 |
| driver 资金不足丢动作 | 资金与盘口等待分别保留，余额/新鲜行情唤醒后重验；停止/人工取消不复活 |
| driver 未知买单首次 NotFound 后断链 | 持续原 ID 查询并显式时间推进；查询屏障延后保留，不释放预占、不重新提交 |

独立复核继续发现并修复：费用早于撤单终态不能推进、完成通知及早到 WS 状态的首个交易所 ID 未保存、恢复只查最新卖单而漏旧代次份额。自审修复具体部分卖出终态后的替换单活动标记，以及 driver 多观察成交组装的原子提交。

独立 agent 在分离上下文中重新读取最终差异，执行核心专项 27 项、跨层闭环 29 项及外置独立探针 4 项，均通过；最终结论为 `No issues found in the inspected scope.`。这是 agent 独立复核，不是人类审批或远端 CI；整仓 186 项及其余检查由主代理实际执行并登记在第 2 节。

原闭环测试曾把旧单 `.04` 完成后直接关闭替换单 `.06` 作为预期，已纠正为新旧代次分别费用和结算完整后才返买；依据是需求中的逐笔独立结算。没有删除有效资产断言。

### 第四轮历史处理

| 问题 | 最终处理与回归 |
| --- | --- |
| 多格共用 r-0 时归档误伤另一格 | ArchivedRound 保存运行、格、轮；结算观察显式带运行身份；测试多格和旧运行/旧轮次迟到事件 |
| 买单状态累计倒退 | 状态累计只增不减，再与逐笔累计取 max；撤单采用已确认最大值 |
| 卖单状态和逐笔成交双算 | 每个请求分别保存两种累计及完整 OrderKey 后汇总；超额返回资产异常；终结后保留进度至结算 |
| 重试未知结果查询旧单 | 初始卖单、重试和替换在输出动作前保存身份；回执及撤单绑定具体 OrderKey；旧请求回报不改变新请求 |
| 跨运行重置序号导致 ID 复用 | 本地请求 ID 加运行命名空间和序号，重建禁止复用历史 RunId |
| 从舍入后的首单名义额反推预算 | Start 显式提供原配置金额及已核实规则；重建提供新金额并保留同标的规则；去除旧基础币数量兜底 |
| 初始确认丢交易所 ID | 启动、补买与卖单保存真实身份；缺字段回报不清空已知 ID；冲突身份不能作为成交或拒单依据 |
| 驱动器没有接通资金与回灌 | 发送前预占；明确拒绝释放、未知保留并查原 ID；实际 FillRecord 连接数值结算和成本释放，连续两轮核对数量、成本、费用及现金 |

第四轮审阅结论仅代表当时范围；第五轮以本轮确定性回归和最终独立复核为准。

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

本轮已确认缺陷完成修复，适用的本地测试、lint、构建和 MSRV 检查通过。整体阶段仍以实施计划及上表实际覆盖边界为准：不能把 186 个测试通过表述为全部需求、全部跨层路径、真实交易、持久化或运行系统已经完成。

本地检查不能替代远端 CI、人类审阅或生产验收。截至本次提交，没有访问账户、真实下单、撤单、推送、合并或部署。

## 7. 复现

在包含本轮提交的分支或合并后的 `main` 上执行：

```bash
cargo test --workspace --locked --offline
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo build --workspace --locked --offline
cargo +1.89.0 check --workspace --all-targets --locked --offline
git diff --check
git diff --no-index --check /dev/null docs/superpowers/plans/2026-12-01-phase1-review-round5.md
```

`--no-index` 检查的退出码可能表示文件有差异；应结合输出判断是否存在空白错误。
