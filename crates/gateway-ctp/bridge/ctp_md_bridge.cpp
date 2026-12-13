// CTP 行情 API -> C ABI 的桥接实现。
//
// 编译方式见 build.rs：由 cc crate 使用 C++11 编译为静态库 libctp_md_bridge.a，
// 与官方 thostmduserapi 一起链接进最终二进制。

#include "ctp_md_bridge.h"

#include "ThostFtdcMdApi.h"

#include <atomic>
#include <cstring>
#include <cstdio>
#include <deque>
#include <string>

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
    if (src == nullptr) {
        if (n > 0) dst[0] = '\0';
        return;
    }
    std::snprintf(dst, n, "%s", src);
}

void fill_tick(CtpMdTick* out, const CThostFtdcDepthMarketDataField* in) {
    std::memset(out, 0, sizeof(*out));
    copy_str(out->trading_day, in->TradingDay);
    copy_str(out->action_day, in->ActionDay);
    copy_str(out->instrument_id, in->InstrumentID);
    copy_str(out->exchange_id, in->ExchangeID);
    copy_str(out->update_time, in->UpdateTime);

    out->update_millisec = in->UpdateMillisec;
    out->volume = in->Volume;

    out->last_price = in->LastPrice;
    out->open_price = in->OpenPrice;
    out->highest_price = in->HighestPrice;
    out->lowest_price = in->LowestPrice;
    out->pre_close_price = in->PreClosePrice;
    out->pre_settlement_price = in->PreSettlementPrice;
    out->pre_open_interest = in->PreOpenInterest;
    out->close_price = in->ClosePrice;
    out->settlement_price = in->SettlementPrice;
    out->upper_limit_price = in->UpperLimitPrice;
    out->lower_limit_price = in->LowerLimitPrice;
    out->average_price = in->AveragePrice;
    out->turnover = in->Turnover;
    out->open_interest = in->OpenInterest;
    out->banding_upper_price = in->BandingUpperPrice;
    out->banding_lower_price = in->BandingLowerPrice;

    const double* src_bid_price[] = {&in->BidPrice1, &in->BidPrice2, &in->BidPrice3,
                                     &in->BidPrice4, &in->BidPrice5};
    const int* src_bid_volume[] = {&in->BidVolume1, &in->BidVolume2, &in->BidVolume3,
                                   &in->BidVolume4, &in->BidVolume5};
    const double* src_ask_price[] = {&in->AskPrice1, &in->AskPrice2, &in->AskPrice3,
                                     &in->AskPrice4, &in->AskPrice5};
    const int* src_ask_volume[] = {&in->AskVolume1, &in->AskVolume2, &in->AskVolume3,
                                   &in->AskVolume4, &in->AskVolume5};

    for (int i = 0; i < CTP_MD_DEPTH; ++i) {
        out->bid_price[i] = *src_bid_price[i];
        out->bid_volume[i] = *src_bid_volume[i];
        out->ask_price[i] = *src_ask_price[i];
        out->ask_volume[i] = *src_ask_volume[i];
    }
}

}  // namespace

struct CtpMdClient {
    CThostFtdcMdApi* api = nullptr;
    CThostFtdcMdSpi* spi = nullptr;
    void* ud = nullptr;
    CtpMdCallbacks cbs {};
    std::atomic<int> request_id {0};

    /// 前置地址副本。
    ///
    /// `RegisterFront` 只收 `char*`，SDK 不承诺内部拷贝 —— 断线重连时它会再次
    /// 解析这个地址。调用方（Rust）传进来的 CString 在 `start()` 返回后就释放了，
    /// 所以这里必须自己留一份，且保证地址在客户端存活期内不变。
    /// 用 deque 而不是 vector：push_back 不会让已有元素的地址失效。
    std::deque<std::string> fronts;
};

namespace {

class BridgeSpi : public CThostFtdcMdSpi {
public:
    explicit BridgeSpi(CtpMdClient* owner) : owner_(owner) {}

    void OnFrontConnected() override {
        if (owner_->cbs.on_connected) {
            owner_->cbs.on_connected(owner_, owner_->ud);
        }
    }

    void OnFrontDisconnected(int nReason) override {
        if (owner_->cbs.on_disconnected) {
            owner_->cbs.on_disconnected(owner_, owner_->ud, nReason);
        }
    }

    void OnHeartBeatWarning(int nTimeLapse) override {
        if (owner_->cbs.on_heartbeat_warning) {
            owner_->cbs.on_heartbeat_warning(owner_, owner_->ud, nTimeLapse);
        }
    }

    void OnRspUserLogin(CThostFtdcRspUserLoginField* pRspUserLogin,
                        CThostFtdcRspInfoField* pRspInfo,
                        int nRequestID,
                        bool bIsLast) override {
        if (!owner_->cbs.on_login) return;
        const int err_id = pRspInfo ? pRspInfo->ErrorID : -1;
        const char* err_msg = (pRspInfo && pRspInfo->ErrorMsg) ? pRspInfo->ErrorMsg : "";
        const char* day = (pRspUserLogin && pRspUserLogin->TradingDay)
                              ? pRspUserLogin->TradingDay
                              : "";
        const int front_id = pRspUserLogin ? pRspUserLogin->FrontID : 0;
        const int session_id = pRspUserLogin ? pRspUserLogin->SessionID : 0;
        owner_->cbs.on_login(owner_, owner_->ud, err_id, err_msg, day, front_id, session_id);
    }

    void OnRspUserLogout(CThostFtdcUserLogoutField* /*pUserLogout*/,
                         CThostFtdcRspInfoField* /*pRspInfo*/,
                         int /*nRequestID*/,
                         bool /*bIsLast*/) override {}

    void OnRspError(CThostFtdcRspInfoField* pRspInfo, int /*nRequestID*/, bool /*bIsLast*/) override {
        if (!owner_->cbs.on_error) return;
        const int err_id = pRspInfo ? pRspInfo->ErrorID : -1;
        const char* err_msg = (pRspInfo && pRspInfo->ErrorMsg) ? pRspInfo->ErrorMsg : "";
        owner_->cbs.on_error(owner_, owner_->ud, err_id, err_msg);
    }

    void OnRspSubMarketData(CThostFtdcSpecificInstrumentField* pSpecificInstrument,
                            CThostFtdcRspInfoField* pRspInfo,
                            int /*nRequestID*/,
                            bool bIsLast) override {
        emit_sub_result(pSpecificInstrument, pRspInfo, bIsLast, 0);
    }

    void OnRspUnSubMarketData(CThostFtdcSpecificInstrumentField* pSpecificInstrument,
                              CThostFtdcRspInfoField* pRspInfo,
                              int /*nRequestID*/,
                              bool bIsLast) override {
        emit_sub_result(pSpecificInstrument, pRspInfo, bIsLast, 1);
    }

    void OnRtnDepthMarketData(CThostFtdcDepthMarketDataField* pDepthMarketData) override {
        if (!owner_->cbs.on_tick || pDepthMarketData == nullptr) return;
        CtpMdTick tick;
        fill_tick(&tick, pDepthMarketData);
        owner_->cbs.on_tick(owner_, owner_->ud, &tick);
    }

private:
    void emit_sub_result(CThostFtdcSpecificInstrumentField* inst,
                         CThostFtdcRspInfoField* pRspInfo,
                         bool is_last,
                         int is_unsub) {
        if (!owner_->cbs.on_sub_result) return;
        const char* id = (inst && inst->InstrumentID) ? inst->InstrumentID : "";
        const int err_id = pRspInfo ? pRspInfo->ErrorID : 0;
        const char* err_msg = (pRspInfo && pRspInfo->ErrorMsg) ? pRspInfo->ErrorMsg : "";
        owner_->cbs.on_sub_result(owner_, owner_->ud, id, err_id, err_msg, is_last ? 1 : 0,
                                  is_unsub);
    }

    CtpMdClient* owner_;
};

}  // namespace

extern "C" {

CtpMdClient* ctp_md_create(const char* flow_path,
                          int32_t use_udp,
                          int32_t multicast,
                          int32_t production_mode) {
    CtpMdClient* c = new CtpMdClient();
#ifdef CTP_LEGACY_API
    // 6.7.11 之前的 SDK 没有生产/测评模式参数（SimNow 前置仍需旧版 API）。
    (void)production_mode;
    c->api = CThostFtdcMdApi::CreateFtdcMdApi(flow_path ? flow_path : "", use_udp != 0,
                                              multicast != 0);
#else
    c->api = CThostFtdcMdApi::CreateFtdcMdApi(flow_path ? flow_path : "", use_udp != 0,
                                              multicast != 0, production_mode != 0);
#endif
    if (c->api == nullptr) {
        delete c;
        return nullptr;
    }
    c->spi = new BridgeSpi(c);
    c->api->RegisterSpi(c->spi);
    return c;
}

void ctp_md_set_callbacks(CtpMdClient* client, void* ud, const CtpMdCallbacks* cbs) {
    if (client == nullptr) return;
    client->ud = ud;
    client->cbs = cbs ? *cbs : CtpMdCallbacks{};
}

void ctp_md_register_front(CtpMdClient* client, const char* front_addr) {
    if (client == nullptr || client->api == nullptr || front_addr == nullptr) return;
    // 先自留副本，再把副本的地址交给 CTP（见 CtpMdClient::fronts 的说明）。
    client->fronts.emplace_back(front_addr);
    client->api->RegisterFront(const_cast<char*>(client->fronts.back().c_str()));
}

void ctp_md_init(CtpMdClient* client) {
    if (client != nullptr && client->api != nullptr) {
        client->api->Init();
    }
}

/// 等待 CTP 接口线程结束。
///
/// ⚠️ 只能在 `ctp_md_release` **之前**调用。`Release` 会「删除接口对象本身」
/// （见 `ThostFtdcMdApi.h` 注释），之后再来 `Join` 就是对已销毁对象调虚函数：
/// CTP 网络层会先抛 `Invalid location`（`source/network/ServiceName.cpp`），
/// 紧接着进程以 `0xC0000005` 崩掉。Rust 侧已不再调用本函数。
void ctp_md_join(CtpMdClient* client) {
    if (client != nullptr && client->api != nullptr) {
        client->api->Join();
    }
}

/// 关闭并销毁客户端：先 `Release`（CTP 内部线程随之结束），再回收 SPI 与包装。
/// 返回后 `client` 不可再使用。
void ctp_md_release(CtpMdClient* client) {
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

int32_t ctp_md_req_login(CtpMdClient* client,
                         const char* broker_id,
                         const char* user_id,
                         const char* password) {
    if (client == nullptr || client->api == nullptr) return 0;
    CThostFtdcReqUserLoginField req;
    std::memset(&req, 0, sizeof(req));
    copy_str(req.BrokerID, sizeof(req.BrokerID), broker_id);
    copy_str(req.UserID, sizeof(req.UserID), user_id);
    copy_str(req.Password, sizeof(req.Password), password);
    const int req_id = ++client->request_id;
    const int ret = client->api->ReqUserLogin(&req, req_id);
    return ret == 0 ? req_id : ret;
}

int32_t ctp_md_subscribe(CtpMdClient* client, char** instrument_ids, int32_t count) {
    if (client == nullptr || client->api == nullptr || instrument_ids == nullptr || count <= 0) {
        return 0;
    }
    const int req_id = ++client->request_id;
    const int ret = client->api->SubscribeMarketData(instrument_ids, static_cast<int>(count));
    return ret == 0 ? req_id : ret;
}

int32_t ctp_md_unsubscribe(CtpMdClient* client, char** instrument_ids, int32_t count) {
    if (client == nullptr || client->api == nullptr || instrument_ids == nullptr || count <= 0) {
        return 0;
    }
    const int req_id = ++client->request_id;
    const int ret = client->api->UnSubscribeMarketData(instrument_ids, static_cast<int>(count));
    return ret == 0 ? req_id : ret;
}

const char* ctp_md_api_version(void) {
    static char buf[32] = {0};
    if (buf[0] == '\0') {
        const char* v = CThostFtdcMdApi::GetApiVersion();
        copy_str(buf, sizeof(buf), v ? v : "unknown");
    }
    return buf;
}

}  // extern "C"
