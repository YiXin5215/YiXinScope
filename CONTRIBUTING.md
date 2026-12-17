# 贡献指南

感谢你愿意参与 YiXinScope。本项目是 Rust 编写的期货量化交易框架，全部核心能力以 AGPL-3.0-or-later 永久开源。

## 目录

- [不写代码也能参与](#不写代码也能参与)
- [开发环境](#开发环境)
- [第一次贡献](#第一次贡献)
- [贡献者许可协议（CLA）](#贡献者许可协议cla)
- [提交规范](#提交规范)
- [PR 要求](#pr-要求)
- [代码风格](#代码风格)

## 不写代码也能参与

以下工作同样被认真对待，且不需要深入理解撮合引擎：

- 报告 Bug，附上系统版本、复现步骤与日志
- 补充或修正文档、示例、错误提示文案
- 提交回测结果的复现案例（策略、参数、数据区间）
- 在 Discussions 回答其他使用者的问题
- 为 Issue 提供最小复现仓库

## 开发环境

| 依赖 | 版本 | 说明 |
| --- | --- | --- |
| Rust | 1.85+ | 核心工作区使用 `edition = "2024"`，桌面壳为 `2021` |
| Node.js | 18+ | 仅桌面端前端需要 |

**不需要**安装 CTP C++ SDK：默认构建不编译 C++，相关网关返回 `FeatureDisabled`，其余功能完全可用。

```powershell
cargo build --workspace
cargo test --workspace
```

桌面端（`src-tauri` 为 Tauri 薄壳，前端在 `ui/`）：

```powershell
npm install
npm --prefix ui install
npm run dev        # 开发：同时启动 vite 与桌面窗口
npm run build      # 打包
.\build.bat        # Windows 一键 release 构建（桌面端 + CLI，需 CTP SDK）
```

## 第一次贡献

1. 在 Issue 列表筛选 `good first issue`，或在 Discussions 提出你的想法
2. Fork 仓库并创建分支：`feat/your-topic`、`fix/your-topic`、`docs/your-topic`
3. 提交改动，确保本地通过 `cargo fmt` / `cargo clippy` / `cargo test`
4. 发起 PR，按模板填写变更说明与检查项
5. 首次贡献时机器人会在 PR 中提示签署 CLA，按提示评论一句话即可

## 贡献者许可协议（CLA）

### 为什么需要

本项目采用 **AGPL-3.0-or-later + 商业许可** 双许可模式。商业客户购买授权时，需要维护者能够对仓库内**全部代码**授权。若某段代码来自未签署协议的外部贡献，维护者就无权将其纳入商业授权——这会让双许可模式在法律上失效。

所以 CLA 的作用只有一个：**让项目保留商业化能力，从而长期维护下去。**

### 你会失去什么

**版权。** 你仍然是自己代码的版权人，可以把它用在任何其他项目，也可以另行授权他人。CLA 授予的是**使用与再许可的权利**，不是著作权转让。

### 怎么签

在 PR 中评论下面这行，机器人自动记录，约 30 秒完成，无需打印、无需邮件：

```
I have read the CLA Document and I hereby sign the CLA
```

协议全文见 [CLA.md](CLA.md)。签署记录保存在 `cla-signatures` 分支，公开可查，适用于你已提交和未来提交的贡献。

### 公司贡献

若贡献属于职务成果，请让公司法务或授权代表按 [CLA.md](CLA.md) 第 8 节签署企业 CLA。签署后该公司员工在有效期内无需个人重复签署。

### 无需 CLA 的情形

以下改动属于**微小修改（de minimis）**，维护者可直接合并，不触发 CLA 检查：

- 修正错别字、标点、链接
- 调整 Markdown 排版与代码块格式
- 修正注释中的拼写错误
- 更新失效的依赖版本号（不含逻辑变更）

若你不确定自己的改动是否属于上述范围，正常提 PR 即可，维护者会判断。

## 提交规范

提交信息建议采用 `<type>(<scope>): <摘要>` 格式，便于生成 Release Notes：

```
feat(engine): 支持按交易日统计最大回撤
fix(gateway-ctp): 修复夜盘 OrderRef 未重置
docs(readme): 补充 walk-forward 使用示例
test(strategy): 覆盖指标库边界值
refactor(app): 拆分回测服务中的报告生成逻辑
```

常用 type：`feat` `fix` `docs` `test` `refactor` `perf` `chore`。

## PR 要求

- 通过 CI：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`
- 界面改动额外通过 `npm --prefix ui run build`（类型检查 + 构建）与 `npm --prefix ui test`
- 行为变更需附带测试；修复 Bug 优先补充能复现该问题的测试
- 用户可感知的变更，在 PR 描述中单独列出（将用于 Release Notes）
- 界面改动附截图或短录屏
- 避免一个 PR 混入多个无关改动，便于审查与回滚
- 新增依赖需说明必要性，且许可证需与 AGPL 兼容

## 代码风格

- 新增源文件在首行添加 SPDX 头：

```rust
// SPDX-License-Identifier: AGPL-3.0-or-later
```

- 价格与金额一律使用 `Price(i64)` / `Money(i64)`，禁止在撮合与账务路径引入浮点数
- 不做与当前任务无关的重构，保持 diff 可审查
- 新增公开 API 需在文档注释中说明口径（尤其是交易时段、涨跌停、手续费处理）
- 错误类型使用 `thiserror`，避免 `unwrap()` 出现在非测试代码中

## 命名规范（YiXin 工作区）

跨仓业务命名以同一词表为准，语言惯用大小写不互相翻译：

- **线上契约**：Tauri 参数/返回值、JSON/JSONL/TOML、Parquet/数据库列、ts-rs 生成的 DTO 字段统一 `snake_case`；TypeScript 手写局部变量、组件 props 与命令参数用 `camelCase`；枚举线上值用小写 `snake_case`。Rust 字段/函数 `snake_case`，类型 `PascalCase`。
- **实体词**：完整合约标识用 `instrument`（`交易所.合约`），`product` 为品种；账户配置身份 `account_name`、柜台账户标识 `account_id`、资金快照 `account`；订单 `order`、成交 `trade`、持仓 `position`、策略实例 `strategy_instance`、交易会话 `trading_session`/`account_session`、柜台连接 `gateway_session`。`fills`/`slot` 不作为对外业务主词，`symbol` 只表示 `InstrumentId` 内的裸代码或外部供应商字段。
- **集合与计数**：集合用复数实体名（`orders`、`trades`、`strategy_instances`），计数用单数 + `_count`（`order_count`、`trade_count`），禁止同一字段既表示列表又表示笔数。
- **动作**：`cancel_replace_order` 表示撤旧挂新；`fill` 仅用于网关/落盘适配层，如 `TdSnapshot.fills`。既有同时承载本地条件单改触发价的混合改价入口保留 `modify_order`/`modify`，新增动作不再使用该名。
- **单位**：比例 `_ratio`（0..1）、百分数 `_pct`（0..100）、基点 `_bps`、tick 数 `_ticks`、手数 `_lots`、数量 `_qty`，金额优先 `Money`，价格优先 `Price`。
- **兼容边界**：CTP/TORA/新浪等外部协议字段、旧 SQLite/JSONL/localStorage 已落盘字段、Rhai 脚本回调字段保留适配名，不得扩散到新公共 DTO；本仓 `StrategySlot` 等内核实现名属此类。
- **软件包与制品**：Cargo 包、npm 包与 Tauri 桌面包统一用 `yixin-<产品>-<模块>`（小写 kebab-case；产品为 `trader`/`arbitrage`/`scope`/`chasing`/`factor`），Rust crate 引用转 `yixin_<产品>_<模块>`；桌面端包与二进制为 `yixin-<产品>-desktop`，CLI 二进制为 `yixin-<产品>`，节点等辅助二进制为 `yixin-<产品>-<模块>`；Tauri `productName` 保持 `YiXin<产品>`，`identifier` 统一 `com.yixin.<产品>`。

## 行为准则

参与本项目即表示你同意：保持专业与友善，就技术论技术，不进行人身攻击、不发布投资建议或收益承诺、不在讨论区进行推广与荐股。
