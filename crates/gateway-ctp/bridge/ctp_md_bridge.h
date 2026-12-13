/**
 * CTP 行情 API 的 C 语言桥接层。
 *
 * CTP 官方 SDK 只导出 C++ 类（符号是 mangled 的），Rust 无法直接 extern "C" 调用，
 * 因此这里用一个薄的 C++ shim 把 MdApi/MdSpi 包装成 C 函数 + 回调，
 * 再由 Rust 侧 FFI 调用。
 *
 * 依赖：上期技术 CTP 行情 API（6.3.15 及以上）。
 */
#ifndef CTP_MD_BRIDGE_H
#define CTP_MD_BRIDGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define CTP_MD_DEPTH 5

/** 与 Rust 侧 `CtpMdTick` 一一对应的扁平行情结构。 */
typedef struct CtpMdTick {
    char trading_day[9];
    char action_day[9];
    char instrument_id[32];
    char exchange_id[16];
    char update_time[16];

    int32_t update_millisec;
    int64_t volume;

    double last_price;
    double open_price;
    double highest_price;
    double lowest_price;
    double pre_close_price;
    double pre_settlement_price;
    double pre_open_interest;
    double close_price;
    double settlement_price;
    double upper_limit_price;
    double lower_limit_price;
    double average_price;
    double turnover;
    double open_interest;

    /** 上带价 / 下带价（CTP 6.7 新增，用于带宽保护）。 */
    double banding_upper_price;
    double banding_lower_price;

    double bid_price[CTP_MD_DEPTH];
    int64_t bid_volume[CTP_MD_DEPTH];
    double ask_price[CTP_MD_DEPTH];
    int64_t ask_volume[CTP_MD_DEPTH];
} CtpMdTick;

/** 不透明句柄。 */
typedef struct CtpMdClient CtpMdClient;

/* 回调：均带 client 指针，便于在回调内直接发起下一步请求（如连上即登录）。 */
typedef void (*CtpMdCbConnected)(CtpMdClient* client, void* ud);
typedef void (*CtpMdCbDisconnected)(CtpMdClient* client, void* ud, int32_t reason);
typedef void (*CtpMdCbHeartBeatWarning)(CtpMdClient* client, void* ud, int32_t time_lapse);
typedef void (*CtpMdCbLogin)(CtpMdClient* client,
                             void* ud,
                             int32_t error_id,
                             const char* error_msg,
                             const char* trading_day,
                             int32_t front_id,
                             int32_t session_id);
typedef void (*CtpMdCbTick)(CtpMdClient* client, void* ud, const CtpMdTick* tick);
typedef void (*CtpMdCbSubResult)(CtpMdClient* client,
                                 void* ud,
                                 const char* instrument_id,
                                 int32_t error_id,
                                 const char* error_msg,
                                 int32_t is_last,
                                 int32_t is_unsub);
typedef void (*CtpMdCbError)(CtpMdClient* client,
                             void* ud,
                             int32_t error_id,
                             const char* error_msg);

typedef struct CtpMdCallbacks {
    CtpMdCbConnected on_connected;
    CtpMdCbDisconnected on_disconnected;
    CtpMdCbHeartBeatWarning on_heartbeat_warning;
    CtpMdCbLogin on_login;
    CtpMdCbTick on_tick;
    CtpMdCbSubResult on_sub_result;
    CtpMdCbError on_error;
} CtpMdCallbacks;

/**
 * 创建行情 API 实例。
 * @param flow_path  流文件目录（存订阅信息），传 NULL 或 "" 表示当前目录
 * @param use_udp    是否走 UDP（1/0）
 * @param multicast 是否走组播（1/0）
 * @param production_mode 是否生产版本 API（1=生产 0=测评，CTP 6.7 新增参数）
 */
CtpMdClient* ctp_md_create(const char* flow_path,
                           int32_t use_udp,
                           int32_t multicast,
                           int32_t production_mode);

/** 注册回调与用户数据指针（必须在 init 之前调用）。 */
void ctp_md_set_callbacks(CtpMdClient* client, void* ud, const CtpMdCallbacks* cbs);

/** 注册前置地址，如 "tcp://180.168.146.187:10211"。 */
void ctp_md_register_front(CtpMdClient* client, const char* front_addr);

/** 初始化并启动底层网络线程。 */
void ctp_md_init(CtpMdClient* client);

/** 阻塞等待底层线程退出（建议在专用线程调用）。 */
void ctp_md_join(CtpMdClient* client);

/** 释放资源；会先让 join 返回。 */
void ctp_md_release(CtpMdClient* client);

/** 发起登录。返回本次请求号（<=0 表示 API 返回空指针）。 */
int32_t ctp_md_req_login(CtpMdClient* client,
                         const char* broker_id,
                         const char* user_id,
                         const char* password);

/** 订阅行情。返回请求号，<=0 表示失败。 */
int32_t ctp_md_subscribe(CtpMdClient* client, char** instrument_ids, int32_t count);

/** 退订行情。 */
int32_t ctp_md_unsubscribe(CtpMdClient* client, char** instrument_ids, int32_t count);

/** API 版本号字符串，静态存储，无需释放。 */
const char* ctp_md_api_version(void);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* CTP_MD_BRIDGE_H */
