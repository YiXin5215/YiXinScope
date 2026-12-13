// CTP 交易 API -> C ABI 的桥接实现。
//
// 编译方式见 build.rs：由 cc crate 使用 C++11 编译为静态库，与官方
// thosttraderapi 一起链接进最终二进制。
//
// 设计上刻意保持"只搬运、不判断"：
//   * C 结构里 direction/offset/status 等直接透传 CTP 的 ASCII 常量，
//     由 Rust 侧映射成领域枚举（那边有单测）；
//   * 这里只负责把 CTP 结构体字段拷进扁平结构，并做 GBK→UTF-8 转换
//     （CTP 的报错信息是 GBK，直接当 UTF-8 读会变乱码，用户看不懂拒单原因）。

#include "ctp_trade_bridge.h"

#include "ThostFtdcTraderApi.h"

#include <atomic>
#include <cstring>
#include <cstdio>
#include <deque>
#include <string>

#ifdef _WIN32
#include <windows.h>
#endif

namespace {

/// 安全拷贝：始终保证 '\0' 结尾。
template <size_t N>
void copy_str(char (&dst)[N], const char* src) {
    if (src == nullptr) {
        dst[0] = '\0';
        return;
    }
    std::snprintf(dst, N, "%s", src);
}

void copy_str(char* dst, size_t n, const char* src) {
    if (dst == nullptr || n == 0) return;
    if (src == nullptr) {
        dst[0] = '\0';
        return;
    }
    std::snprintf(dst, n, "%s", src);
}

/// CTP 的报错信息是 GBK；Windows 上转成 UTF-8 再交给 Rust，其余平台原样返回。
std::string to_utf8(const char* gbk) {
    if (gbk == nullptr) return std::string();
#ifdef _WIN32
    int wide_len = MultiByteToWideChar(936, 0, gbk, -1, nullptr, 0);
    if (wide_len <= 0) return std::string(gbk);
    std::wstring wide(static_cast<size_t>(wide_len - 1), L'\0');
    MultiByteToWideChar(936, 0, gbk, -1, &wide[0], wide_len);
    int utf8_len = WideCharToMultiByte(CP_UTF8, 0, wide.c_str(), -1, nullptr, 0, nullptr, nullptr);
    if (utf8_len <= 0) return std::string(gbk);
    std::string utf8(static_cast<size_t>(utf8_len - 1), '\0');
    WideCharToMultiByte(CP_UTF8, 0, wide.c_str(), -1, &utf8[0], utf8_len, nullptr, nullptr);
    return utf8;
#else
    return std::string(gbk);
#endif
}

/// 应答里的错误码；无错误返回 0。
int rsp_error_id(const CThostFtdcRspInfoField* info) {
    return info == nullptr ? 0 : info->ErrorID;
}

void fill_order(CtpTradeOrder* out, const CThostFtdcOrderField* in) {
    std::memset(out, 0, sizeof(*out));
    copy_str(out->order_ref, in->OrderRef);
    copy_str(out->order_sys_id, in->OrderSysID);
    copy_str(out->exchange_id, in->ExchangeID);
    copy_str(out->instrument_id, in->InstrumentID);
    copy_str(out->insert_time, in->InsertTime);
    copy_str(out->update_time, in->UpdateTime);
    copy_str(out->cancel_time, in->CancelTime);
    // StatusMsg 是柜台/交易所返回的中文原因（GBK），不转换会在界面上显示成乱码。
    copy_str(out->status_msg, to_utf8(in->StatusMsg).c_str());

    out->direction = static_cast<int8_t>(in->Direction);
    out->offset = static_cast<int8_t>(in->CombOffsetFlag[0]);
    out->price_type = static_cast<int8_t>(in->OrderPriceType);
    out->status = static_cast<int8_t>(in->OrderStatus);

    out->volume = in->VolumeTotalOriginal;
    out->traded = in->VolumeTraded;
    out->front_id = in->FrontID;
    out->session_id = in->SessionID;
    out->price = in->LimitPrice;
}

void fill_fill(CtpTradeFill* out, const CThostFtdcTradeField* in) {
    std::memset(out, 0, sizeof(*out));
    copy_str(out->trade_id, in->TradeID);
    copy_str(out->order_sys_id, in->OrderSysID);
    copy_str(out->order_ref, in->OrderRef);
    copy_str(out->exchange_id, in->ExchangeID);
    copy_str(out->instrument_id, in->InstrumentID);
    copy_str(out->trade_date, in->TradeDate);
    copy_str(out->trade_time, in->TradeTime);

    out->direction = static_cast<int8_t>(in->Direction);
    out->offset = static_cast<int8_t>(in->OffsetFlag);
    out->volume = in->Volume;
    out->price = in->Price;
}

void fill_account(CtpTradeAccount* out, const CThostFtdcTradingAccountField* in) {
    std::memset(out, 0, sizeof(*out));
    copy_str(out->trading_day, in->TradingDay);
    copy_str(out->account_id, in->AccountID);
    copy_str(out->currency_id, in->CurrencyID);
    out->balance = in->Balance;
    out->available = in->Available;
    out->curr_margin = in->CurrMargin;
    out->frozen_margin = in->FrozenMargin;
    out->frozen_cash = in->FrozenCash;
    out->frozen_commission = in->FrozenCommission;
    out->commission = in->Commission;
    out->close_profit = in->CloseProfit;
    out->position_profit = in->PositionProfit;
    out->pre_balance = in->PreBalance;
    out->deposit = in->Deposit;
    out->withdraw = in->Withdraw;
}

void fill_position(CtpTradePosition* out, const CThostFtdcInvestorPositionField* in) {
    std::memset(out, 0, sizeof(*out));
    copy_str(out->instrument_id, in->InstrumentID);
    copy_str(out->exchange_id, in->ExchangeID);
    out->posi_direction = static_cast<int8_t>(in->PosiDirection);
    out->position = in->Position;
    out->yd_position = in->YdPosition;
    out->today_position = in->TodayPosition;
    out->position_cost = in->PositionCost;
    out->open_cost = in->OpenCost;
    out->position_profit = in->PositionProfit;
    out->use_margin = in->UseMargin;
}

void fill_instrument(CtpTradeInstrument* out, const CThostFtdcInstrumentField* in) {
    std::memset(out, 0, sizeof(*out));
    copy_str(out->instrument_id, in->InstrumentID);
    copy_str(out->exchange_id, in->ExchangeID);
    copy_str(out->underlying_instr_id, in->UnderlyingInstrID);
    copy_str(out->expire_date, in->ExpireDate);
    out->product_class = static_cast<int8_t>(in->ProductClass);
    out->options_type = static_cast<int8_t>(in->OptionsType);
    out->is_trading = in->IsTrading ? 1 : 0;
    out->volume_multiple = in->VolumeMultiple;
    out->price_tick = in->PriceTick;
    out->strike_price = in->StrikePrice;
}

}  // namespace

struct CtpTradeClient {
    CThostFtdcTraderApi* api = nullptr;
    CThostFtdcTraderSpi* spi = nullptr;
    void* ud = nullptr;
    CtpTradeCallbacks cbs {};
    std::atomic<int> request_id {0};

    /// 前置地址副本：`RegisterFront` 只收 `char*`，SDK 断线重连时会再次解析，
    /// 而 Rust 侧传进来的 CString 在 `start()` 返回后就释放了，必须自留一份。
    /// 用 deque 保证 push_back 不会让已有元素的地址失效。
    std::deque<std::string> fronts;

    /// 递增请求号，并在发送成功后作为返回值给 Rust（便于对照日志）。
    int next_request() { return ++request_id; }
};

namespace {

class BridgeSpi : public CThostFtdcTraderSpi {
public:
    explicit BridgeSpi(CtpTradeClient* owner) : owner_(owner) {}

    void OnFrontConnected() override {
        if (owner_->cbs.on_connected != nullptr) {
            owner_->cbs.on_connected(owner_, owner_->ud);
        }
    }

    void OnFrontDisconnected(int nReason) override {
        if (owner_->cbs.on_disconnected != nullptr) {
            owner_->cbs.on_disconnected(owner_, owner_->ud, nReason);
        }
    }

    void OnRspAuthenticate(CThostFtdcRspAuthenticateField* /*field*/,
                           CThostFtdcRspInfoField* info,
                           int /*req_id*/,
                           bool /*is_last*/) override {
        if (owner_->cbs.on_authenticate == nullptr) return;
        const std::string msg = to_utf8(info ? info->ErrorMsg : nullptr);
        owner_->cbs.on_authenticate(owner_, owner_->ud, rsp_error_id(info), msg.c_str());
    }

    void OnRspUserLogin(CThostFtdcRspUserLoginField* login,
                        CThostFtdcRspInfoField* info,
                        int /*req_id*/,
                        bool /*is_last*/) override {
        if (owner_->cbs.on_login == nullptr) return;
        const std::string msg = to_utf8(info ? info->ErrorMsg : nullptr);
        const char* day = (login != nullptr) ? login->TradingDay : "";
        const int front_id = (login != nullptr) ? login->FrontID : 0;
        const int session_id = (login != nullptr) ? login->SessionID : 0;
        owner_->cbs.on_login(owner_, owner_->ud, rsp_error_id(info), msg.c_str(), day, front_id,
                             session_id);
    }

    void OnRspSettlementInfoConfirm(CThostFtdcSettlementInfoConfirmField* /*field*/,
                                    CThostFtdcRspInfoField* info,
                                    int /*req_id*/,
                                    bool /*is_last*/) override {
        if (owner_->cbs.on_settle_confirm == nullptr) return;
        const std::string msg = to_utf8(info ? info->ErrorMsg : nullptr);
        owner_->cbs.on_settle_confirm(owner_, owner_->ud, rsp_error_id(info), msg.c_str());
    }

    // 报单应答：只有出错时 ErrorID 才非 0（受理成功后续走 OnRtnOrder）。
    void OnRspOrderInsert(CThostFtdcInputOrderField* order,
                          CThostFtdcRspInfoField* info,
                          int /*req_id*/,
                          bool /*is_last*/) override {
        emit_order_err(order ? order->OrderRef : "", info, owner_->cbs.on_order_insert_err);
    }

    void OnErrRtnOrderInsert(CThostFtdcInputOrderField* order,
                             CThostFtdcRspInfoField* info) override {
        emit_order_err(order ? order->OrderRef : "", info, owner_->cbs.on_order_insert_err);
    }

    void OnRspOrderAction(CThostFtdcInputOrderActionField* action,
                          CThostFtdcRspInfoField* info,
                          int /*req_id*/,
                          bool /*is_last*/) override {
        emit_order_err(action ? action->OrderRef : "", info, owner_->cbs.on_order_action_err);
    }

    void OnErrRtnOrderAction(CThostFtdcOrderActionField* action,
                             CThostFtdcRspInfoField* info) override {
        emit_order_err(action ? action->OrderRef : "", info, owner_->cbs.on_order_action_err);
    }

    void OnRtnOrder(CThostFtdcOrderField* order) override {
        if (owner_->cbs.on_order == nullptr || order == nullptr) return;
        CtpTradeOrder out;
        fill_order(&out, order);
        owner_->cbs.on_order(owner_, owner_->ud, &out, 1);
    }

    void OnRtnTrade(CThostFtdcTradeField* trade) override {
        if (owner_->cbs.on_fill == nullptr || trade == nullptr) return;
        CtpTradeFill out;
        fill_fill(&out, trade);
        owner_->cbs.on_fill(owner_, owner_->ud, &out, 1);
    }

    void OnRspQryTradingAccount(CThostFtdcTradingAccountField* account,
                                CThostFtdcRspInfoField* /*info*/,
                                int /*req_id*/,
                                bool is_last) override {
        if (owner_->cbs.on_account == nullptr) return;
        // 同一投资者可能挂多个资金账户/币种，柜台逐条回报；Rust 侧攒到
        // is_last 再择优。查询无结果时给一个空结构收尾（与持仓查询一致）。
        CtpTradeAccount out;
        if (account != nullptr) {
            fill_account(&out, account);
        } else {
            std::memset(&out, 0, sizeof(out));
        }
        owner_->cbs.on_account(owner_, owner_->ud, &out, is_last ? 1 : 0);
    }

    void OnRspQryInvestorPosition(CThostFtdcInvestorPositionField* pos,
                                  CThostFtdcRspInfoField* /*info*/,
                                  int /*req_id*/,
                                  bool is_last) override {
        if (owner_->cbs.on_position == nullptr) return;
        CtpTradePosition out;
        if (pos != nullptr) {
            fill_position(&out, pos);
        } else {
            // 查询结束（可能一条都没有）：给一个空结构，Rust 侧据 is_last 收尾。
            std::memset(&out, 0, sizeof(out));
        }
        owner_->cbs.on_position(owner_, owner_->ud, &out, is_last ? 1 : 0);
    }

    // 合约查询：全量查询会逐条回报（数千条），Rust 侧只留乘数。
    void OnRspQryInstrument(CThostFtdcInstrumentField* inst,
                            CThostFtdcRspInfoField* /*info*/,
                            int /*req_id*/,
                            bool is_last) override {
        if (owner_->cbs.on_instrument == nullptr) return;
        CtpTradeInstrument out;
        if (inst != nullptr) {
            fill_instrument(&out, inst);
        } else {
            // 查询结束（或一条都没有）：给一个空结构，Rust 侧据 is_last 收尾。
            std::memset(&out, 0, sizeof(out));
        }
        owner_->cbs.on_instrument(owner_, owner_->ud, &out, is_last ? 1 : 0);
    }

    void OnRspQryOrder(CThostFtdcOrderField* order,
                       CThostFtdcRspInfoField* /*info*/,
                       int /*req_id*/,
                       bool is_last) override {
        if (owner_->cbs.on_order == nullptr) return;
        CtpTradeOrder out;
        if (order != nullptr) {
            fill_order(&out, order);
        } else {
            std::memset(&out, 0, sizeof(out));
        }
        owner_->cbs.on_order(owner_, owner_->ud, &out, is_last ? 1 : 0);
    }

    void OnRspQryTrade(CThostFtdcTradeField* trade,
                       CThostFtdcRspInfoField* /*info*/,
                       int /*req_id*/,
                       bool is_last) override {
        if (owner_->cbs.on_fill == nullptr) return;
        CtpTradeFill out;
        if (trade != nullptr) {
            fill_fill(&out, trade);
        } else {
            std::memset(&out, 0, sizeof(out));
        }
        owner_->cbs.on_fill(owner_, owner_->ud, &out, is_last ? 1 : 0);
    }

    void OnRspError(CThostFtdcRspInfoField* info, int req_id, bool /*is_last*/) override {
        if (owner_->cbs.on_error == nullptr) return;
        const std::string msg = to_utf8(info ? info->ErrorMsg : nullptr);
        owner_->cbs.on_error(owner_, owner_->ud, req_id, rsp_error_id(info), msg.c_str());
    }

private:
    void emit_order_err(const char* order_ref, CThostFtdcRspInfoField* info, CtpTradeCbOrderErr cb) {
        if (cb == nullptr) return;
        const int error_id = rsp_error_id(info);
        if (error_id == 0) return;
        const std::string msg = to_utf8(info ? info->ErrorMsg : nullptr);
        cb(owner_, owner_->ud, error_id, msg.c_str(), order_ref ? order_ref : "");
    }

    CtpTradeClient* owner_;
};

}  // namespace

extern "C" {

CtpTradeClient* ctp_trade_create(const char* flow_path, int32_t production_mode) {
    CtpTradeClient* c = new CtpTradeClient();
#ifdef CTP_LEGACY_API
    // 6.7.11 之前的 SDK 没有生产/测评模式参数。
    (void)production_mode;
    c->api = CThostFtdcTraderApi::CreateFtdcTraderApi(flow_path ? flow_path : "");
#else
    c->api = CThostFtdcTraderApi::CreateFtdcTraderApi(flow_path ? flow_path : "",
                                                      production_mode != 0);
#endif
    if (c->api == nullptr) {
        delete c;
        return nullptr;
    }
    c->spi = new BridgeSpi(c);
    c->api->RegisterSpi(c->spi);
    // QUICK：只收登录后的实时流，不重放流文件里的历史（避免重复回报旧委托）。
    c->api->SubscribePrivateTopic(THOST_TERT_QUICK);
    c->api->SubscribePublicTopic(THOST_TERT_QUICK);
    return c;
}

void ctp_trade_set_callbacks(CtpTradeClient* client, void* ud, const CtpTradeCallbacks* cbs) {
    if (client == nullptr) return;
    client->ud = ud;
    client->cbs = cbs ? *cbs : CtpTradeCallbacks{};
}

void ctp_trade_register_front(CtpTradeClient* client, const char* front_addr) {
    if (client == nullptr || client->api == nullptr || front_addr == nullptr) return;
    // 先自留副本，再把副本的地址交给 CTP（见 CtpTradeClient::fronts 的说明）。
    client->fronts.emplace_back(front_addr);
    client->api->RegisterFront(const_cast<char*>(client->fronts.back().c_str()));
}

void ctp_trade_init(CtpTradeClient* client) {
    if (client != nullptr && client->api != nullptr) {
        client->api->Init();
    }
}

/// 等待 CTP 接口线程结束。
///
/// ⚠️ 只能在 `ctp_trade_release` **之前**调用。`Release` 会「删除接口对象本身」，
/// 之后再 `Join` 就是对已销毁对象调虚函数，会在 CTP 网络层崩溃
/// （`Invalid location` / `0xC0000005`）。Rust 侧已不再调用本函数。
void ctp_trade_join(CtpTradeClient* client) {
    if (client != nullptr && client->api != nullptr) {
        client->api->Join();
    }
}

/// 关闭并销毁客户端：先 `Release`（CTP 内部线程随之结束），再回收 SPI 与包装。
/// 返回后 `client` 不可再使用。
void ctp_trade_release(CtpTradeClient* client) {
    if (client == nullptr) return;
    if (client->api != nullptr) {
        client->api->RegisterSpi(nullptr);
        client->api->Release();
        client->api = nullptr;
    }
    delete client->spi;
    client->spi = nullptr;
    delete client;
}

int32_t ctp_trade_req_authenticate(CtpTradeClient* client, const char* broker_id,
                                   const char* user_id, const char* app_id, const char* auth_code,
                                   const char* product_info) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcReqAuthenticateField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.UserID, sizeof(req.UserID), user_id);
    copy_str(req.AppID, sizeof(req.AppID), app_id);
    copy_str(req.AuthCode, sizeof(req.AuthCode), auth_code);
    copy_str(req.UserProductInfo, sizeof(req.UserProductInfo), product_info);
    const int req_id = client->next_request();
    const int ret = client->api->ReqAuthenticate(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_login(CtpTradeClient* client, const char* broker_id, const char* user_id,
                            const char* password, const char* product_info) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcReqUserLoginField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.UserID, sizeof(req.UserID), user_id);
    copy_str(req.Password, sizeof(req.Password), password);
    copy_str(req.UserProductInfo, sizeof(req.UserProductInfo), product_info);
    const int req_id = client->next_request();
    const int ret = client->api->ReqUserLogin(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_settle_confirm(CtpTradeClient* client, const char* broker_id,
                                     const char* investor_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcSettlementInfoConfirmField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    const int req_id = client->next_request();
    const int ret = client->api->ReqSettlementInfoConfirm(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_order_insert(CtpTradeClient* client, const char* order_ref,
                                   const char* broker_id, const char* investor_id,
                                   const char* exchange_id, const char* instrument_id,
                                   int8_t direction, int8_t offset, int8_t price_type,
                                   double limit_price, int32_t volume,
                                   int8_t ioc, int8_t fok) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcInputOrderField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    copy_str(req.InstrumentID, sizeof(req.InstrumentID), instrument_id);
    copy_str(req.ExchangeID, sizeof(req.ExchangeID), exchange_id);
    copy_str(req.OrderRef, sizeof(req.OrderRef), order_ref);

    req.OrderPriceType = static_cast<TThostFtdcOrderPriceTypeType>(price_type);
    req.Direction = static_cast<TThostFtdcDirectionType>(direction);
    req.CombOffsetFlag[0] = static_cast<char>(offset);
    req.CombHedgeFlag[0] = THOST_FTDC_HF_Speculation;  // 投机（套保需要额度）
    req.LimitPrice = limit_price;
    req.VolumeTotalOriginal = volume;
    // FAK/FOK 在 CTP 里不是 OrderPriceType，而是「IOC + 数量条件」：
    //   FAK = IOC + AV（立即成交剩余撤销）
    //   FOK = IOC + CV（全部成交否则撤销，MinVolume 必须等于委托量）
    req.TimeCondition = ioc ? THOST_FTDC_TC_IOC : THOST_FTDC_TC_GFD;
    req.VolumeCondition = fok ? THOST_FTDC_VC_CV : THOST_FTDC_VC_AV;
    req.MinVolume = fok ? volume : 1;
    req.ContingentCondition = THOST_FTDC_CC_Immediately;
    req.StopPrice = 0;
    req.ForceCloseReason = THOST_FTDC_FCC_NotForceClose;
    req.IsAutoSuspend = 0;
    req.UserForceClose = 0;
    req.IsSwapOrder = 0;

    const int req_id = client->next_request();
    req.RequestID = req_id;
    const int ret = client->api->ReqOrderInsert(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_order_action(CtpTradeClient* client, const char* broker_id,
                                   const char* investor_id, const char* exchange_id,
                                   const char* instrument_id, const char* order_sys_id,
                                   const char* order_ref, int32_t front_id, int32_t session_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcInputOrderActionField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    copy_str(req.ExchangeID, sizeof(req.ExchangeID), exchange_id);
    copy_str(req.InstrumentID, sizeof(req.InstrumentID), instrument_id);
    copy_str(req.OrderSysID, sizeof(req.OrderSysID), order_sys_id);
    copy_str(req.OrderRef, sizeof(req.OrderRef), order_ref);
    req.ActionFlag = THOST_FTDC_AF_Delete;
    // OrderSysID 与 (FrontID, SessionID, OrderRef) 二选一：
    // 交易所已受理的用 OrderSysID，否则退回本地委托号定位。
    const bool by_sys_id = (order_sys_id != nullptr && order_sys_id[0] != '\0');
    req.FrontID = by_sys_id ? 0 : front_id;
    req.SessionID = by_sys_id ? 0 : session_id;

    const int req_id = client->next_request();
    req.RequestID = req_id;
    const int ret = client->api->ReqOrderAction(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_qry_instrument(CtpTradeClient* client, const char* exchange_id,
                                     const char* instrument_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcQryInstrumentField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.ExchangeID, sizeof(req.ExchangeID), exchange_id);
    copy_str(req.InstrumentID, sizeof(req.InstrumentID), instrument_id);
    const int req_id = client->next_request();
    const int ret = client->api->ReqQryInstrument(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_qry_account(CtpTradeClient* client, const char* broker_id,
                                  const char* investor_id, const char* account_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcQryTradingAccountField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    // 多资金账户/多币种柜台（如华鑫）必须按资金账号+人民币过滤，否则会
    // 返回投资者名下所有账户记录，附属账户可能覆盖真实主账户。
    copy_str(req.AccountID, sizeof(req.AccountID), account_id);
    copy_str(req.CurrencyID, sizeof(req.CurrencyID), "CNY");
    const int req_id = client->next_request();
    const int ret = client->api->ReqQryTradingAccount(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_qry_position(CtpTradeClient* client, const char* broker_id,
                                   const char* investor_id, const char* instrument_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcQryInvestorPositionField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    copy_str(req.InstrumentID, sizeof(req.InstrumentID), instrument_id);
    const int req_id = client->next_request();
    const int ret = client->api->ReqQryInvestorPosition(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_qry_orders(CtpTradeClient* client, const char* broker_id,
                                 const char* investor_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcQryOrderField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    const int req_id = client->next_request();
    const int ret = client->api->ReqQryOrder(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_trade_req_qry_trades(CtpTradeClient* client, const char* broker_id,
                                 const char* investor_id) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcQryTradeField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.InvestorID, sizeof(req.InvestorID), investor_id);
    const int req_id = client->next_request();
    const int ret = client->api->ReqQryTrade(&req, req_id);
    return ret == 0 ? req_id : ret;
}

const char* ctp_trade_api_version(void) {
    static char buf[32] = {0};
    if (buf[0] == '\0') {
        const char* v = CThostFtdcTraderApi::GetApiVersion();
        copy_str(buf, sizeof(buf), v ? v : "unknown");
    }
    return buf;
}

}  // extern "C"
