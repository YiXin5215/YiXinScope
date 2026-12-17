# YiXinScope

[![CI](https://github.com/YiXin5215/YiXinScope/actions/workflows/ci.yml/badge.svg)](https://github.com/YiXin5215/YiXinScope/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey.svg)](#环境要求)
[![CLA](https://img.shields.io/badge/CLA-required-blueviolet.svg)](CLA.md)

一个用 Rust 写的期货 CTA 系统。行情、策略、回测、参数优化、模拟盘、CTP 实盘走同一条链路，共用同一个撮合器、同一本账户簿、同一套风控和交易日历。命令行能跑，Tauri 桌面端也能跑。多账户可以拆到多台机器上，每台一个 `yixin-scope-node` 代理进程、一条独立公网出口，策略、风控、账本仍在主控。

*An open-source Rust futures CTA system for Chinese commodity and financial futures. One matching engine serves backtesting, paper trading and CTP live trading, plus a Tauri desktop workbench.*

> **免责声明**：本项目用于技术研究与学习，不构成投资建议。回测和模拟盘的数字不代表未来收益。期货交易风险很高，实盘的盈亏和后果由使用者自己承担。请勿拿它做代客理财，也别拿它对外提供投资建议。

> **和上游的关系**：YiXinScope 是 [YiXinTrader](https://github.com/YiXin5215/YiXinTrader) 的多账户产品化分支。撮合、账本、回测、交易日历、数据层跟上游保持一致，多账户和一带多的能力加在服务边界与界面层。

> **当前版本 v0.1.0-alpha.1**：多账户会话和一带多（群组下单 + 全局风控）已经能跑通。范围、验收命令和已知缺口都在 [alpha 发布说明](docs/alpha.md) 里，写得比这里细。

![YiXinScope 桌面端](docs/images/desk.png)

## 它想解决什么问题

做期货策略的人多半都遇到过这种事。研究阶段用 Python 写一套回测，上线时再写一套实盘。跑着跑着，两边的成交假设、手续费口径、交易日历就分叉了。回测里年化三十几个点，实盘三个月一看，连开仓时间点都对不上。

这个项目把三件事压到一份代码上。撮合器、`AccountBook`、`RiskEngine`、`TradingCalendar` 各只有一个实现，回测和实盘都调它。模拟盘跑通了，等于验证了回测那套成交假设；要转实盘，把 `OrderRouter` 从 `SimRouter` 换成 `TdGateway`，策略一行不用改。

另外两件事也花了不少功夫。一是账目，柜台只回报成交量和成交价，手续费、平今、保证金、浮动盈亏全在引擎里算，全程整数，不做浮点累加。二是数据，重复时间戳、OHLC 非法、涨跌停越界、缺工作日这类脏数据会直接拦住回测，不会静默跑完给你一条好看的曲线。

## 一套代码，三种跑法

| 环节 | 回测 | 模拟盘 | CTP 实盘 |
| --- | --- | --- | --- |
| 行情来源 | Parquet 历史 Bar | Bar / Tick 回放（`feed_bar`） | CTP 行情前置 |
| 下单出口 | 内部撮合 `matcher` | 同一个 `matcher`（`SimRouter`） | 柜台回报 `OrderUpdate` |
| 撮合规则 | T+1 开盘 + 滑点 + 涨跌停钳制 | 完全一致 | 期货公司撮合 |
| 账户入账 | `AccountBook::apply_fill` | 同左 | 同左 |
| 手续费 / 保证金 | 引擎按合约规格计算 | 同左 | 同左（不采信柜台数字） |
| 事前风控 | `RiskEngine` | 同左 | 同左 |
| 交易日历 | `TradingCalendar` | 同左 | 同左 |
| 策略代码 | Rust 内置 / Rhai 脚本 | 同左 | 同左 |

表里每一行都是同一份实现，不是各写一套近似逻辑。`matcher`、`AccountBook`、`RiskEngine`、`TradingCalendar` 在 [`backtest`](crates/engine/src/backtest) 和 [`live`](crates/engine/src/live) 两个模块里被直接复用。

## 多机部署：主控 + 节点

柜台和监管会把「一台机器上开十几个账户」看成同一伙人。要多账户、又不想被这么归类，只能让账户从不同机器、不同公网出口连柜台。做法是把交易拆成两层：

| 层 | 跑什么 | 部署位置 |
| --- | --- | --- |
| 主控（桌面端 + CLI） | 策略、回测、风控、账本、下单调度、群组拆单、全局风控 L2 | 一台 |
| 节点 `yixin-scope-node` | 只做柜台代理：登录、报单、撤单、回报转发、行情订阅 | 每台机器一个 |

两边走一条自定义帧协议：4 字节大端长度 + UTF-8 JSON。握手时校验协议版本、共享口令和两端时钟，偏差超过 5 秒直接拒绝；报单去重窗口、断线期间的回报补发都落在节点侧，主控重连不会重复下单，也不会丢活动单的状态。

- **账户归属**：`[[accounts]] node = "n1"`。不写就留在主控本机直连柜台，行为和旧版本完全一致。
- **主控失联**：节点默认拒绝开仓并撤掉活动单（`disconnected_action = "block_open"`），不替你平仓；想更保守可设 `halt`。
- **通道加密**：跨公网必须开 `tls = true`。`yixin-scope-node certs` 生成一套自签 CA + 节点证书 + 主控证书，全公司共用这套 CA：节点出示服务器证书，主控出示客户端证书，双方互验。
- **职责边界**：策略、账本、风控只有一份，都在主控。节点挂了只是那台机器的柜台断了，其他节点和主控照常。

## 工程约定

| 主题 | 约定 |
| --- | --- |
| 价格 | `Price(i64)`，单位是一跳，价格运算全在整数域完成 |
| 金额 | `Money(i64)`，单位是分，前后端传输也用分 |
| 撮合 | T 根收盘出信号，T+1 开盘成交；市价单加滑点，限价单按可成交价；成交价钳制在涨跌停之内 |
| 交易日 | 夜盘归属下一个交易日；绩效按交易日聚合，夏普按 252 个交易日年化 |
| 合约代码 | 全项目统一写「交易所.合约」，如 `SHFE.rb2601`、`CZCE.MA605`、`CFFEX.IF2611`；主力连续省略月份（`SHFE.rb`）。解析仍兼容 CTP 原生写法 `rb2601`，输出和落盘一律带交易所前缀 |
| 账户 | `AccountBook` 是唯一入账点，网关只报增量，费用由引擎统一算 |
| 风控 | 管手数、持仓、日亏损、报撤单次数（含报撤合计上限、每秒流控、分合约统计）、限价偏离、交易时段；熔断只禁开仓，平仓照放 |
| 优化 | 支持 walk-forward，样本内调参、样本外验证，按样本外表现排序 |
| 排序 | 卡玛 → 夏普 → 年化，不给漂亮的假排名 |

## 技术栈

| 层 | 选型 |
| --- | --- |
| 核心与引擎 | Rust，edition 2024，无 GC，命令行可单二进制分发 |
| 策略 | Rust 内置策略 + Rhai 脚本，保存即编译校验，参数表单可视化 |
| 桌面端 | Tauri 2 + React + TypeScript + Vite |
| 行情存储 | 本地 Parquet Bar 库，按合约和周期分目录，支持 CSV 导入与 CTP 行情录制 |
| 交易通道 | CTP（期货公司柜台 / SimNow 仿真），默认构建不编译 C++ |
| 多机通道 | 主控 + `yixin-scope-node` 节点代理，自有帧协议（长度前缀 + JSON），rustls 双向 TLS + 自签 CA |
| 测试 | 单元测试 + 集成测试，撮合、账户、风控、日历、绩效、多账户各有覆盖 |

## 目录结构

```
crates/
  core/                 价格/金额/合约规格/订单/持仓/账户/交易日历/事件与路由 trait
  data/                 Parquet BarStore、合约规格表、连续合约、行情录制、数据质量检查
  strategy/             Strategy trait、策略上下文、指标库、Rhai 宿主、双均线与通道突破
  risk/                 风控引擎与阈值
  engine/               撮合、账户簿、回测、绩效指标、HTML 报告、参数优化、实盘事件循环
  gateway-ctp/          CTP 行情/交易网关（默认纯 Rust，开了 ctp feature 才编译 C++ bridge）
  wire/                 主控与节点之间的帧编解码和协议消息
  tls/                  控制通道 mTLS：rustls 封装、自签证书生成与校验
  node/                 yixin-scope-node 节点代理：只做柜台连接、回报转发与行情推送
  app/                  应用框架：配置、DTO、路径、数据服务，以及模块注册框架
  mod-strategy-trading/ 策略交易模块：策略管理、回测、优化、实盘交易与合规
  mod-multi-account/    多账户模块：会话注册表、共享行情枢纽、群组拆单、全局风控 L2
  cli/                  命令行入口（yixin-scope）
src-tauri/              桌面壳，Tauri 2 应用，独立 workspace
ui/                     React + TypeScript 前端，构建到 ui/dist
config/                 app.toml、products.toml、trading_calendar.toml
strategies/             Rhai 策略脚本
```

## 环境要求

- Rust **1.85+**，核心工作区用 `edition = "2024"`，桌面壳是 `2021`
- Node.js **18+**，只有桌面端前端需要
- 可选：CTP 实盘要 C++ 工具链和 CTP API 库，见下文

CI 跑在 `windows-latest`。Linux 和 macOS 可以构建核心与 CLI、跑回测，CTP 实盘目前只有 Windows 能用。

CTP SDK 受授权限制，不随仓库分发。需要的话自己准备，按 [3rdparty/README.md](3rdparty/README.md) 里的环境变量指路径。没有 SDK 也不耽误回测、优化和模拟盘。

## 快速开始

三条命令能跑通一条完整链路，没有真实数据也行，第一个命令会先生成一份模拟日线。

```powershell
cargo build --workspace

# 生成 500 根确定性模拟日线
cargo run -p yixin-scope-cli -- synth --instrument rb --bars 500

# 双均线回测，结果直接打在终端
cargo run -p yixin-scope-cli -- backtest --instrument rb --strategy sma --fast 5 --slow 20 --lots 1
```

其余常用命令，按需要用。

```powershell
# 完整结果：逐 bar 权益 + 成交明细（JSON）
cargo run -p yixin-scope-cli -- backtest --instrument rb --full

# 把撮合成本算进去：滑点、参与率、保证金优惠、策略参数
cargo run -p yixin-scope-cli -- backtest --instrument rb --slippage-ticks 2 --max-fill-participation 0.1 --margin-discount 0.5 --param fast=3
# tick 级回测 + 蒙特卡洛鲁棒性检验
cargo run -p yixin-scope-cli -- backtest --instrument rb --tick --monte-carlo

# 网格 / 随机 / 遗传三种优化方式
cargo run -p yixin-scope-cli -- optimize --instrument rb --fast 3,5,8,13 --slow 20,40,60 --top 10
cargo run -p yixin-scope-cli -- optimize --mode random --samples 200 --seed 7 --grid fast=3,5,8 --grid slow=20,60
cargo run -p yixin-scope-cli -- optimize --mode ga --population-size 40 --generations 20 --split 0.7
cargo run -p yixin-scope-cli -- optimize --strategy script:donchian_breakout --grid entry=10,20,30 --grid exit=5,10 --json

# walk-forward：前 70% 调参，后 30% 验证
cargo run -p yixin-scope-cli -- optimize --instrument rb --strategy sma --fast 3,5,8 --slow 20,40 --split 0.7

# 通道突破和脚本策略
cargo run -p yixin-scope-cli -- backtest --instrument rb --strategy breakout --entry 20 --exit 10
cargo run -p yixin-scope-cli -- backtest --instrument rb --strategy script:donchian_breakout

# 导出自包含 HTML 报告，默认写进 output/
cargo run -p yixin-scope-cli -- backtest --instrument rb --strategy breakout --report
cargo run -p yixin-scope-cli -- report --instrument rb --strategy sma --out output\rb.html

# 数据管理
cargo run -p yixin-scope-cli -- data
cargo run -p yixin-scope-cli -- data info
cargo run -p yixin-scope-cli -- data fetch --instrument rb --period 1m --source sina --from 2024-01-01
cargo run -p yixin-scope-cli -- data update --all
cargo run -p yixin-scope-cli -- data contracts --exchange SHFE --product rb
cargo run -p yixin-scope-cli -- data readiness --instrument rb --period 1m --from 2024-01-01
cargo run -p yixin-scope-cli -- data export --instrument rb --format parquet
cargo run -p yixin-scope-cli -- data delete --instrument rb --from 2024-03-01 --to 2024-03-31          # 只预览
cargo run -p yixin-scope-cli -- data delete --instrument rb --from 2024-03-01 --to 2024-03-31 --yes    # 真删
cargo run -p yixin-scope-cli -- data validate

# 策略脚本：查看、默认参数、保存、版本、回滚
cargo run -p yixin-scope-cli -- strategies
cargo run -p yixin-scope-cli -- strategies show donchian_breakout
cargo run -p yixin-scope-cli -- strategies save my_strategy --file .\my_strategy.rhai
cargo run -p yixin-scope-cli -- strategies rollback my_strategy --version 1

# 单独体检一批数据
cargo run -p yixin-scope-cli -- quality --instrument rb
```

要跑多机，再补两个命令：主控或任意一台机器生成一套证书，然后每台机器起自己的节点。

```powershell
# 生成控制通道证书，写到 <数据根>/config/tls；--san 补节点机的公网 IP 或域名
cargo run -p yixin-scope-node -- certs --root D:\YiXinScope --san 203.0.113.7

# 在节点机上起代理，id 要和 config/app.toml 里 [[nodes]] 的 id 对上
cargo run -p yixin-scope-node -- --node-id n1 --root D:\YiXinScope
```

把证书目录复制到每台节点与主控，在 `[[nodes]]` 里打开 `tls = true`，账户写 `node = "n1"`，主控就会通过那台机器的出口报单。

导入 CSV，列顺序是 `date[,time],open,high,low,close,volume[,open_interest]`。

```powershell
cargo run -p yixin-scope-cli -- import --instrument rb --csv D:\data\rb_1d.csv
```

报告是一个内嵌 SVG 的 HTML 文件，双击就能看，不用装 Python。

## 桌面端

```powershell
# 第一次准备
npm install
npm --prefix ui install

# 开发：一条命令同时起 vite 和桌面窗口
npm run dev

# 打包
npm run build

# Windows 一键 release，自动装依赖，产出桌面端 + CLI（需要 CTP SDK）
.\build.bat
```

左侧导航分四组，十个页面。默认进总览，顶栏下面常驻一条全局风险带，翻到哪个页面都能看到账户在线数、全账户权益、保证金占用、当日亏损、净持仓和 L2 闸状态，点一下格子就跳到对应的工作面。

| 分组 | 页面 | 快捷键 | 里面有什么 |
| --- | --- | --- | --- |
| 交易台 | 总览 | Alt+1 | 组合层 KPI、账户矩阵、L2 闸门、父单执行进度 |
| 交易台 | 交易执行 | Alt+2 | 自选合约、K 线 + 成交量 + MA、盘口、手工下单、算法单、策略实例 |
| 交易台 | 账户矩阵 | Alt+3 | 逐账户资金与净值归因、交易记录、对账与持仓、会话与行情组、群组下单 |
| 交易台 | 组合风控 | Alt+4 | 四项指标、全局风控 L2、交易监测、VaR 与希腊字母、告警流水 |
| 研究 | 策略库 | Alt+5 | Rhai 脚本编辑与编译校验 |
| 研究 | 回测 | Alt+6 | 绩效、权益曲线、月度收益、成交明细，带进度条与取消 |
| 研究 | 参数优化 | Alt+7 | 网格扫描和样本内外 walk-forward，后台跑，显示已耗时 |
| 数据 | 数据中心 | Alt+8 | 生成、导入、覆盖度、质量体检 |
| 数据 | 品种规格 | Alt+9 | 合约规格、基本面、交易费率 |
| 系统 | 系统设置 | Alt+0 | 资金、风控与监控阈值、CTP 账户、交易节点与 TLS、自检、日志与取证 |

`Ctrl + K` 搜合约或跳页面。交易执行页上 `B` 买开、`S` 卖开、`M` 市价、`L` 限价，回车提交。`?` 随时翻快捷键。

| 总览 | 回测 |
| :---: | :---: |
| ![总览](docs/images/overview.png) | ![回测](docs/images/backtest.png) |

| 数据中心 | 品种规格 |
| :---: | :---: |
| ![数据中心](docs/images/data.png) | ![品种规格](docs/images/product.png) |

| 系统设置：交易节点 |
| :---: |
| ![系统设置](docs/images/settings.png) |

这几张都是本地真跑起来的界面，数据是一份 500 根的模拟日线。系统设置页里的交易节点卡片就是多机部署的配置入口：填节点地址、口令，选「控制通道加密」再给个证书目录。账户矩阵和组合风控没截，因为截图这台机器没连过账户，那两个页面是空的，看个框架没意义，等接上 CTP 账户自己看更准。

## CTP 实盘

默认构建不编译 C++。`MdGateway::start` 和 `TdGateway::start` 会返回 `FeatureDisabled`，没有 C++ 工具链的机器照样能构建、回测、跑模拟盘。

要开实盘，两个办法。

```powershell
# 手动指定 feature，需要 MSVC（或 MinGW）和 CTP API 头文件与库
cargo build -p yixin-scope-gateway-ctp --features ctp
cd src-tauri; cargo build --features ctp

# 或者直接跑脚本，会自动检测 CTP SDK，编译桌面端和 CLI
.\build.bat
```

账户写在 `config/app.toml` 的 `[[accounts]]` 里。密码建议走环境变量，别写进配置文件。

```powershell
$env:YIXIN_CTP_PASSWORD = "******"
```

登录在回调线程里自动走完。连接、认证（配了 AppID 和 AuthCode 才做）、登录、结算单确认、查账户与持仓，最后进就绪。报单引用按交易日存到 `data/orders/`，跨日自动重置，重启不会撞号。

## 配置

- `config/app.toml` 管初始资金、滑点、默认合约与周期、风控阈值、CTP 账户。首次可以从 `config/app.example.toml` 复制一份
- `config/app.toml` 的 `[[nodes]]` 管交易节点：`id`、`endpoint`（主控拨号地址）、`listen`（节点监听地址）、`token`（共享口令）、`egress_ip`（只用于界面核对）、`disconnected_action`、`tls`、`tls_dir`；账户用 `node = "n1"` 归属到节点，不写就在主控本机直连
- 证书默认放 `<数据根>/config/tls`，`tls_dir` 可指向别的目录：绝对路径原样用，相对路径按数据根解析。节点取 `server.pem` / `server-key.pem`，主控取 `client.pem` / `client-key.pem`，两边都认 `ca.pem`
- `config/instruments.toml` 管合约规格，tick、乘数、保证金率、手续费、平今费率、交易小节。没配的用 `YiXinShared/crates/data/src/specs.rs` 里的内置表兜底
- `config/products.toml` 管品种基本面，板块、报价单位、合约月份、最后交易日、交割方式、品种简介，在「品种规格」页维护
- `YIXIN_ROOT` 指定工作区根目录，找不到就按「当前目录 → 可执行文件目录」的顺序探测

多账户和全局风控的配置节在 [alpha 发布说明](docs/alpha.md) 第 5 节，`[multi_account]` 和 `[multi_account.global_risk]`。风控阈值也能在「组合风控」页直接改，改完只影响后面的请求，不用重启。

## 测试

```powershell
cargo fmt --all
cargo test --workspace
cargo clippy --workspace --all-targets

# 多账户专项：会话隔离、群组等价性、全局闸、审计
cargo test -p yixin-scope-mod-multi-account

# 节点与控制通道：mTLS 互认、时钟偏差、帧协议
cargo test -p yixin-scope-tls -p yixin-scope-wire

# 桌面壳
cargo test --manifest-path src-tauri/Cargo.toml --lib

# 前端类型检查、构建和指标库单测
npm --prefix ui run build
npm --prefix ui test
```

重构引擎最容易悄悄改错账，所以撮合、账户、风控、交易日历、绩效口径这几块都留了单测和集成测试。多账户单独一个 crate，群组等价性那边有个用例是拿「群组等手数 6 手拆 3 户」和「逐户手动市价 2 手」对账，持仓、成交手数、委托终态要完全一致。

## 文档

- [alpha 发布说明](docs/alpha.md)：版本口径、验收命令与结果、合规与审计落点、已知缺口

## 常见问题

**支持哪些交易所和品种？**
上期所、上海国际能源交易中心、大商所、郑商所、中金所的期货合约。规格在「品种规格」页或 `config/instruments.toml` 里改，没配的用内置表兜底。

**行情数据从哪来？**
回测读本地 Parquet Bar 库，按合约和周期分目录，比如 `data/bars/rb/1d`、`data/bars/sc2701/1m`。也可以用 CSV 导入历史数据，或者从 CTP 行情源录制。手上没数据的时候，`synth` 生成一份确定性模拟日线，先把链路跑通。

**能直接做实盘吗？SimNow 怎么接？**
能。在 `config/app.toml` 的 `[[accounts]]` 配好账户，桌面端右上角选行情源就连上了。`config/app.example.toml` 里有 SimNow 仿真账户的例子。默认构建不带 C++，要实盘得自备 CTP API 库，用 `--features ctp` 编译，目前只有 Windows 支持。

**多台机器怎么部署？账户怎么分散到不同出口？**
一台做主控，跑桌面端或 CLI，策略、风控、账本都在这里；其余每台机器跑一个 `yixin-scope-node --node-id nX`，只代理柜台连接。`config/app.toml` 里给每台机器写一条 `[[nodes]]`，账户加 `node = "n1"` 就归到那台机器，报单从它的公网出口出去。跨公网记得 `tls = true`，证书用 `yixin-scope-node certs` 生成后整套复制过去。

**和 vn.py、backtrader 这些比呢？**
Python 那边胜在策略库和社区。这个项目押的是 Rust 单栈，回测、模拟盘、实盘同一套撮合、账户、风控、日历，账目全程整数计价，交付物是原生可执行文件加桌面端，不依赖 Python 运行时。两边不冲突，哪个顺手用哪个。你也可以把它当成「回测和实盘同一本账」的参考实现。

**为什么用 Rust，不用 Python 或 C++？**
行情回放、撮合、风控都在同一个进程里跑，Rust 兼顾内存安全和单二进制部署，没有解释器启动开销，回测和实盘的事件循环就是同一份代码。策略仍然可以写 Rhai 脚本，调参不用重编 Rust。

**有现成策略能直接跑吗？**
有。内置双均线（SMA 交叉）和通道突破（Donchian 通道），`strategies/` 下还有 Rhai 示例脚本。参数可以在命令行给、在桌面端表单填，或者被脚本参数覆盖，支持网格搜索和样本内外的 walk-forward。

**项目给投资建议吗，包赚吗？**
不给，也不包。这是个技术研究和学习工具，回测和模拟盘的数字不代表未来收益。

## 贡献

Issue 和 PR 都欢迎。第一次提 PR 需要签[贡献者许可协议（CLA）](CLA.md)，签法就是回一句话，机器人会引导你。你保留自己代码的版权，只是授权维护者按 AGPL 或商业许可再授权。

- 开发环境、提交流程、代码风格看 [CONTRIBUTING.md](CONTRIBUTING.md)
- 想找切入点，翻 `good first issue` 标签
- 改文档、补示例、提最小复现，同样算贡献，微小改动不用签 CLA

## 许可证

[GNU Affero General Public License v3.0](LICENSE)，也就是 AGPL-3.0-or-later。

- 自己学习、研究、拿来做实盘，免费，随便改
- 改完分发，或者改成网络服务对外提供（云端部署、SaaS、代运营），得按 AGPL 公开对应源码
- 需要闭源集成、私有部署，或者不想套 AGPL 的场景，可以联系作者买商业授权

---

如果你只是想要一个轻量的 Python 回测脚本，这个项目大概率偏重了。等你开始在意「回测和实盘是不是同一本账」，再回来看看。

*关键词：Rust 量化交易框架 · 期货 CTA · 程序化交易 · 策略回测 · 参数优化 · walk-forward · CTP 实盘 · SimNow · 多账户 · 多机部署 · mTLS · Tauri 桌面端 · Parquet 行情 · Rhai 脚本*
