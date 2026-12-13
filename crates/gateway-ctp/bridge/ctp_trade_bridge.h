/**
 * CTP 交易 API（TraderApi）的 C 语言桥接层。
 *
 * 与行情桥接同样的理由：CTP 官方 SDK 只导出 C++ 类（符号是 mangled 的），
 * Rust 无法直接 extern "C" 调用，因此这里用一个薄的 C++ shim 把
 * TraderApi/TraderSpi 包装成 C 函数 + 回调，再由 Rust 侧 FFI 调用。
 *
 * 交易流程（SimNow/实盘一致）：
 *   FrontConnected → ReqAuthenticate → ReqUserLogin → ReqSettlementInfoConfirm
 *   → 查询资金/持仓/委托/成交 → 可以报单
 * 报单/撤单的结果通过 OnRtnOrder / OnRtnTrade 推送回来。
 *
 * 依赖：上期技术 CTP 交易 API（6.7 及以上）。
 */
#ifndef CTP_TRADE_BRIDGE_H
#define CTP_TRADE_BRIDGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/** `StatusMsg` / `ErrorMsg` 的定长（CTP 里是 81 字节，含结尾 NUL）。 */
#define CTP_TRADE_TEXT_LEN 81

/**
 * 委托回报（与 Rust 侧 `CtpTradeOrder` 一一对应）。
 *
 * `direction` / `offset` / `price_type` / `status` 直接透传 CTP 的 ASCII 常量
 * （`'0'`、`'1'`…），由 Rust 侧映射成领域枚举 —— 桥接层保持"只管搬运"。
 */
typedef struct CtpTradeOrder {
    char order_ref[13];
    char order_sys_id[21];
    char exchange_id[16];
    char instrument_id[32];
    char insert_time[16];
    char update_time[16];
    char cancel_time[16];
    char status_msg[CTP_TRADE_TEXT_LEN];

    int8_t direction;    /**< THOST_FTDC_D_* */
    int8_t offset;       /**< THOST_FTDC_OF_*（取 CombOffsetFlag[0]） */
    int8_t price_type;   /**< THOST_FTDC_OPT_* */
    int8_t status;       /**< THOST_FTDC_OST_* */

    int32_t volume;      /**< VolumeTotalOriginal：委托手数 */
    int32_t traded;      /**< VolumeTraded：已成交手数 */
    int32_t front_id;
    int32_t session_id;

    double price;        /**< LimitPrice：委托价（市价单为 0） */
} CtpTradeOrder;

/** 成交回报。 */
typedef struct CtpTradeFill {
    char trade_id[21];
    char order_sys_id[21];
    char order_ref[13];
    char exchange_id[16];
    char instrument_id[32];
    char trade_date[9];
    char trade_time[9];

    int8_t direction;
    int8_t offset;

    int32_t volume;
    double price;
} CtpTradeFill;

/** 资金账户。 */
typedef struct CtpTradeAccount {
    char trading_day[9];
    /** 资金账号：同一投资者可能挂多个资金账户（主账户/附属账户）。 */
    char account_id[16];
    /** 币种：多币种柜台每个币种一条记录，人民币为 "CNY"。 */
    char currency_id[4];

    double balance;
    double available;
    double curr_margin;
    double frozen_margin;
    double frozen_cash;
    double frozen_commission;
    double commission;
    double close_profit;
    double position_profit;
    double pre_balance;
    double deposit;
    double withdraw;
} CtpTradeAccount;

/** 持仓（同一合约的今昨仓会分成多条，Rust 侧再合并）。 */
typedef struct CtpTradePosition {
    char instrument_id[32];
    char exchange_id[16];

    int8_t posi_direction; /**< '1' 净 / '2' 多头 / '3' 空头 */
    int8_t reserve;

    int32_t position;       /**< 总持仓 */
    int32_t yd_position;    /**< 昨仓 */
    int32_t today_position; /**< 今仓 */

    double position_cost;
    double open_cost;
    double position_profit;
    double use_margin;
} CtpTradePosition;

/**
 * 合约信息。
 *
 * 持仓查询（ReqQryInvestorPosition）不返回合约乘数，但 `PositionCost` 是
 * 「价格 × 手数 × 乘数」，要把成本反算成开仓均价必须先知道乘数，因此登录
 * 后额外拉一次合约表（ReqQryInstrument）把乘数缓存起来。
 */
typedef struct CtpTradeInstrument {
    char instrument_id[32];
    char exchange_id[16];
    char underlying_instr_id[32]; /**< 标的期货合约；期货为空 */
    char expire_date[9];          /**< 到期日 YYYYMMDD；期货为空 */

    int8_t product_class; /**< THOST_FTDC_PC_*：'1' 期货、'2' 期权 */
    int8_t options_type;  /**< THOST_FTDC_CP_*：'1' 看涨、'2' 看跌 */
    int8_t is_trading;    /**< 当前是否可交易 */
    int8_t reserve;

    int32_t volume_multiple; /**< 合约乘数；<=0 表示无效（查询结束包） */
    double price_tick;       /**< 最小变动价位 */
    double strike_price;     /**< 行权价；期货为 0 */
} CtpTradeInstrument;

#ifdef __cplusplus
static_assert(sizeof(CtpTradeInstrument) == 120,
              "CtpTradeInstrument ABI must match Rust ffi_td::CtpTradeInstrument");
#endif

/** 不透明句柄。 */
typedef struct CtpTradeClient CtpTradeClient;

typedef void (*CtpTradeCbConnected)(CtpTradeClient* client, void* ud);
typedef void (*CtpTradeCbDisconnected)(CtpTradeClient* client, void* ud, int32_t reason);
typedef void (*CtpTradeCbAuthenticate)(CtpTradeClient* client, void* ud, int32_t error_id,
                                       const char* error_msg);
typedef void (*CtpTradeCbLogin)(CtpTradeClient* client, void* ud, int32_t error_id,
                                const char* error_msg, const char* trading_day, int32_t front_id,
                                int32_t session_id);
typedef void (*CtpTradeCbSettleConfirm)(CtpTradeClient* client, void* ud, int32_t error_id,
                                        const char* error_msg);
typedef void (*CtpTradeCbOrder)(CtpTradeClient* client, void* ud, const CtpTradeOrder* order,
                                int32_t is_last);
typedef void (*CtpTradeCbFill)(CtpTradeClient* client, void* ud, const CtpTradeFill* fill,
                               int32_t is_last);
typedef void (*CtpTradeCbAccount)(CtpTradeClient* client, void* ud, const CtpTradeAccount* account,
                                  int32_t is_last);
typedef void (*CtpTradeCbPosition)(CtpTradeClient* client, void* ud, const CtpTradePosition* pos,
                                   int32_t is_last);
/** 合约信息回报（全量查询会有几千条，逐条回调，Rust 侧只留乘数）。 */
typedef void (*CtpTradeCbInstrument)(CtpTradeClient* client, void* ud,
                                     const CtpTradeInstrument* inst, int32_t is_last);
/** 报单/撤单被柜台或交易所拒绝（Rust 侧据此把委托置为已拒）。 */
typedef void (*CtpTradeCbOrderErr)(CtpTradeClient* client, void* ud, int32_t error_id,
                                   const char* error_msg, const char* order_ref);
/** 其它应答错误（OnRspError 等）。 */
typedef void (*CtpTradeCbError)(CtpTradeClient* client, void* ud, int32_t request_id,
                                int32_t error_id, const char* error_msg);

typedef struct CtpTradeCallbacks {
    CtpTradeCbConnected on_connected;
    CtpTradeCbDisconnected on_disconnected;
    CtpTradeCbAuthenticate on_authenticate;
    CtpTradeCbLogin on_login;
    CtpTradeCbSettleConfirm on_settle_confirm;
    CtpTradeCbOrder on_order;
    CtpTradeCbFill on_fill;
    CtpTradeCbAccount on_account;
    CtpTradeCbPosition on_position;
    CtpTradeCbInstrument on_instrument;
    CtpTradeCbOrderErr on_order_insert_err;
    CtpTradeCbOrderErr on_order_action_err;
    CtpTradeCbError on_error;
} CtpTradeCallbacks;

/**
 * 创建交易 API 实例。
 * @param flow_path       流文件目录（存私有流/公有流），NULL 或 "" 表示当前目录
 * @param production_mode 是否生产版本 API（1=生产 0=测评，CTP 6.7 新增参数）
 */
CtpTradeClient* ctp_trade_create(const char* flow_path, int32_t production_mode);

/** 注册回调与用户数据指针（必须在 init 之前调用）。 */
void ctp_trade_set_callbacks(CtpTradeClient* client, void* ud, const CtpTradeCallbacks* cbs);

/** 注册前置地址，如 "tcp://180.168.146.187:10130"。 */
void ctp_trade_register_front(CtpTradeClient* client, const char* front_addr);

/** 初始化并启动底层网络线程。 */
void ctp_trade_init(CtpTradeClient* client);

/** 阻塞等待底层线程退出（建议在专用线程调用）。 */
void ctp_trade_join(CtpTradeClient* client);

/** 释放资源；会先让 join 返回。 */
void ctp_trade_release(CtpTradeClient* client);

/** 客户端认证（6.7 起必须，否则登录会被拒）。 */
int32_t ctp_trade_req_authenticate(CtpTradeClient* client, const char* broker_id,
                                   const char* user_id, const char* app_id, const char* auth_code,
                                   const char* product_info);

/** 用户登录。 */
int32_t ctp_trade_req_login(CtpTradeClient* client, const char* broker_id, const char* user_id,
                            const char* password, const char* product_info);

/** 结算单确认（不确认无法报单）。 */
int32_t ctp_trade_req_settle_confirm(CtpTradeClient* client, const char* broker_id,
                                     const char* investor_id);

/**
 * 报单。
 * @param direction  '0' 买 / '1' 卖
 * @param offset     '0' 开 / '1' 平 / '3' 平今 / '4' 平昨
 * @param price_type '1' 市价 / '2' 限价
 * @return 请求号；<=0 表示发送失败
 */
int32_t ctp_trade_req_order_insert(CtpTradeClient* client, const char* order_ref,
                                   const char* broker_id, const char* investor_id,
                                   const char* exchange_id, const char* instrument_id,
                                   int8_t direction, int8_t offset, int8_t price_type,
                                   double limit_price, int32_t volume,
                                   int8_t ioc, int8_t fok);

/**
 * 撤单。
 *
 * 交易所已受理的委托用 `order_sys_id` 撤；尚未收到委托号时退回
 * `order_ref` + `front_id` + `session_id`。
 */
int32_t ctp_trade_req_order_action(CtpTradeClient* client, const char* broker_id,
                                   const char* investor_id, const char* exchange_id,
                                   const char* instrument_id, const char* order_sys_id,
                                   const char* order_ref, int32_t front_id, int32_t session_id);

/**
 * 查询合约信息（ReqQryInstrument），用于取合约乘数。
 *
 * @param exchange_id   交易所代码，NULL 表示不限
 * @param instrument_id 合约代码，NULL 表示查全部（全市场合约，数千条；只在登录后查一次）
 * @return 请求号；<=0 表示发送失败
 */
int32_t ctp_trade_req_qry_instrument(CtpTradeClient* client, const char* exchange_id,
                                     const char* instrument_id);

/** 查询资金账户；`account_id` 传 NULL/空串表示不按资金账号过滤。 */
int32_t ctp_trade_req_qry_account(CtpTradeClient* client, const char* broker_id,
                                  const char* investor_id, const char* account_id);

/** 查询持仓；`instrument_id` 传 NULL 表示查全部。 */
int32_t ctp_trade_req_qry_position(CtpTradeClient* client, const char* broker_id,
                                   const char* investor_id, const char* instrument_id);

/** 查询当日委托。 */
int32_t ctp_trade_req_qry_orders(CtpTradeClient* client, const char* broker_id,
                                 const char* investor_id);

/** 查询当日成交。 */
int32_t ctp_trade_req_qry_trades(CtpTradeClient* client, const char* broker_id,
                                 const char* investor_id);

/** API 版本号字符串，静态存储，无需释放。 */
const char* ctp_trade_api_version(void);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* CTP_TRADE_BRIDGE_H */
