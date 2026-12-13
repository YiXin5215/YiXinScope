# 第三方 SDK（不入库）

本目录用于放置自行获取的第三方 SDK，仓库不随源码分发任何 SDK 二进制、库或头文件（授权限制）。

## CTP SDK

CTP 头文件与库不放在本目录，由环境变量指定（见 `crates/gateway-ctp/build.rs` 与 `README.md` 的「CTP 实盘」一节）：

- `CTP_SDK_INCLUDE` / `CTP_SDK_LIB_DIR`
- `CTP_TRADE_SDK_INCLUDE` / `CTP_TRADE_SDK_LIB_DIR`

默认构建不启用 `ctp` feature，因此未安装 CTP SDK 也可完整编译。
