# 第一阶段验收与实际验证记录

本记录只登记实际检查和本地模拟验证。历史记录保存在 Git 中；第三轮曾有 132 个测试通过，但第四轮继续复现了缺陷，旧的完成结论不能作为当前正确性的证明。

## 1. 本轮对象

| 项目 | 实际状态 |
| --- | --- |
| 日期 | 2026-12-01 |
| 分支 | `fix/phase1-review-round4` |
| 基线 | `862f903`，本地 `main` / `origin/main` 引用相同；未向远端查询新状态 |
| 工作区 | 本轮修改和新增文件已提交（`539aab8`）；推送、PR、合并与部署均需单独授权，实际 Git 状态以提交历史为准 |
| 工具链 | cargo / rustc 1.94.1；额外检查 MSRV 1.89.0 |
| workspace | `grid-core`、`exchange-api`；无真实交易所、账户或网络访问 |

## 2. 实际验证

以下为最终检查结果，不把中途失败算作通过。

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace --locked` | 退出码 0；161 passed / 0 failed |
| `cargo fmt --all -- --check` | 退出码 0，无差异 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 退出码 0，无 warning / error |
| `cargo build --workspace --locked` | 退出码 0 |
| `cargo +1.89.0 check --workspace --all-targets --locked` | 退出码 0 |
| `git diff --check` | 无空白错误 |
| 新增文件单独空白检查 | 回归文件与第四轮计划使用 `git diff --no-index --check /dev/null <文件>` 检查 |

修复过程：原 9 个定向回归先观察到失败；独立复核另补 14 个边界用例，其中错误交易所 ID 拒单也观察到修复前失败、修复后通过。最后一次格式检查发现末次编辑未格式化，执行 `cargo fmt --all` 后复查通过。早先中途失败保留为修复证据，不表述为全程无失败。

## 3. 测试清单

数量来自实际测试输出及 `cargo test --workspace --locked -- --list`。所有时间、标识和成交事实显式注入，不依赖 sleep、真实凭证或交易所。

| 测试文件（均位于 crates/ 下） | 数量 |
| --- | --- |
| `grid-core/tests/amounts.rs` | 9 |
| `grid-core/tests/funds.rs` | 12 |
| `grid-core/tests/grid.rs` | 4 |
| `grid-core/tests/lifecycle.rs` | 11 |
| `grid-core/tests/orders.rs` | 7 |
| `grid-core/tests/repricing.rs` | 23 |
| `grid-core/tests/review_round4.rs` | 14 |
| `grid-core/tests/risk.rs` | 7 |
| `grid-core/tests/settlement.rs` | 9 |
| `grid-core/tests/strategy.rs` | 35 |
| `exchange-api/tests/adapter_contract.rs` | 13 |
| `exchange-api/tests/closed_loop.rs` | 17 |
| **合计** | **161** |

另有两个 lib 测试和两个 doc-test，各 0 项。较本轮基线增加 29 项：strategy 5、repricing 2、closed_loop 8、review_round4 14。

## 4. 第四轮修复与证据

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

独立 agent 在分离上下文中审阅核心，发现并复现了旧回报、交易所 ID 冲突/降级、撤单代次和重建预算问题，修复后新增 14 项回归并重新阅读最终差异，结论为 `No issues found in the inspected scope.`。这是 agent 独立上下文复核，不是人类第三方审批。驱动器另外自审了错误分类、队列归属、预占及结算路径。

旧测试修正依据：最终累计 0.04 已包含的迟到 0.01 明细不能再加一次；替换挂单确认必须使用实际输出的新 ID；FILLED 只证明成交终结，不能代替费用齐全和结算完成。以上均保留外部行为断言，没有通过删断言掩盖问题。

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

本轮已确认缺陷完成修复，适用的本地测试、lint、构建和 MSRV 检查通过。整体阶段仍以实施计划及上表实际覆盖边界为准：不能把 161 个测试通过表述为全部需求、全部跨层路径、真实交易、持久化或运行系统已经完成。

本地检查不能替代远端 CI、人类审阅或生产验收。本轮没有访问账户、真实下单、撤单、推送、合并或部署。

## 7. 复现

在包含本轮提交的分支或合并后的 `main` 上执行：

```bash
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo +1.89.0 check --workspace --all-targets --locked
git diff --check
git diff --no-index --check /dev/null crates/grid-core/tests/review_round4.rs
git diff --no-index --check /dev/null docs/superpowers/plans/2026-12-01-phase1-review-round4.md
```

`--no-index` 检查的退出码可能表示文件有差异；应结合输出判断是否存在空白错误。
