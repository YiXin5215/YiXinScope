//! 网关统一调用面：本地 CTP 实现与远程节点代理实现共用。
//!
//! 交易服务只依赖本 trait，不关心网关跑在本进程还是另一台机器上；
//! 引擎侧仍只依赖 [`OrderRouter`]，由 [`GatewayRouter`] 做一层薄适配，
//! 避免为「同一对象既是网关又是路由器」引入 trait 上转型。

use std::sync::Arc;

use yixin_core::{OrderId, OrderRequest, OrderRouter, RouterError};

use crate::error::GatewayResult;
use crate::td::{TdGateway, TdInstrument, TdSnapshot};

/// 交易网关的统一调用面。
///
/// 方法语义与 [`TdGateway`] 的同名方法完全一致：本地实现直接委托，
/// 远程实现把调用翻译成一条控制通道请求。
pub trait TdGatewayApi: Send + Sync {
    /// 发起认证/登录（本地实现异步完成，远程实现由节点侧执行）。
    fn start(&self) -> GatewayResult<()>;
    /// 停止网关。
    fn stop(&self);
    /// 主动查询资金与持仓（也用于驱动网关心跳）。
    fn refresh(&self) -> GatewayResult<()>;
    /// 当前快照。远程实现返回上次推送的缓存，不做网络等待。
    fn snapshot(&self) -> TdSnapshot;
    /// 柜台可交易合约；尚未查询完成时为空。
    fn instruments(&self) -> Vec<TdInstrument>;
    /// 合约查询是否已完成。
    fn instruments_ready(&self) -> bool;
    /// 是否已发起启动。
    fn is_started(&self) -> bool;
    /// 下单。
    fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError>;
    /// 撤单。
    fn cancel_order(&self, id: OrderId) -> Result<(), RouterError>;
}

impl TdGatewayApi for TdGateway {
    fn start(&self) -> GatewayResult<()> {
        TdGateway::start(self)
    }

    fn stop(&self) {
        TdGateway::stop(self);
    }

    fn refresh(&self) -> GatewayResult<()> {
        TdGateway::refresh(self)
    }

    fn snapshot(&self) -> TdSnapshot {
        TdGateway::snapshot(self)
    }

    fn instruments(&self) -> Vec<TdInstrument> {
        TdGateway::instruments(self)
    }

    fn instruments_ready(&self) -> bool {
        TdGateway::instruments_ready(self)
    }

    fn is_started(&self) -> bool {
        TdGateway::is_started(self)
    }

    fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError> {
        <TdGateway as OrderRouter>::place_order(self, req)
    }

    fn cancel_order(&self, id: OrderId) -> Result<(), RouterError> {
        <TdGateway as OrderRouter>::cancel_order(self, id)
    }
}

/// 把任意 [`TdGatewayApi`] 适配成引擎需要的 [`OrderRouter`]。
struct GatewayRouter(Arc<dyn TdGatewayApi>);

impl OrderRouter for GatewayRouter {
    fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError> {
        self.0.place_order(req)
    }

    fn cancel_order(&self, id: OrderId) -> Result<(), RouterError> {
        self.0.cancel_order(id)
    }
}

/// 构造交给引擎的路由器：本地与远程走同一条路径。
pub fn gateway_router(gateway: Arc<dyn TdGatewayApi>) -> Arc<dyn OrderRouter> {
    Arc::new(GatewayRouter(gateway))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use yixin_core::{Direction, InstrumentId, Offset, OrderType, Price};

    /// 极简假网关：只记录调用，验证适配层转发而不再包一层业务逻辑。
    #[derive(Default)]
    struct FakeGateway {
        placed: Mutex<Vec<OrderRequest>>,
        cancelled: Mutex<Vec<OrderId>>,
        next: Mutex<OrderId>,
    }

    impl TdGatewayApi for FakeGateway {
        fn start(&self) -> GatewayResult<()> {
            Ok(())
        }
        fn stop(&self) {}
        fn refresh(&self) -> GatewayResult<()> {
            Ok(())
        }
        fn snapshot(&self) -> TdSnapshot {
            TdSnapshot::empty()
        }
        fn instruments(&self) -> Vec<TdInstrument> {
            Vec::new()
        }
        fn instruments_ready(&self) -> bool {
            true
        }
        fn is_started(&self) -> bool {
            true
        }
        fn place_order(&self, req: OrderRequest) -> Result<OrderId, RouterError> {
            self.placed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(req);
            let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
            *next += 1;
            Ok(*next)
        }
        fn cancel_order(&self, id: OrderId) -> Result<(), RouterError> {
            self.cancelled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(id);
            Ok(())
        }
    }

    fn request() -> OrderRequest {
        OrderRequest {
            instrument: "SHFE.rb2601".parse::<InstrumentId>().expect("合约合法"),
            direction: Direction::Buy,
            offset: Offset::Open,
            price: Some(Price(3000)),
            stop_price: None,
            trailing_ticks: None,
            valid_until: None,
            qty: 1,
            order_type: OrderType::Limit,
            combo: None,
            algo: None,
            display_qty: None,
        }
    }

    #[test]
    fn 适配层把下单撤单原样转给网关() {
        let fake = Arc::new(FakeGateway::default());
        let router = gateway_router(fake.clone());
        let id = router.place_order(request()).expect("下单成功");
        assert_eq!(id, 1);
        router.cancel_order(id).expect("撤单成功");
        assert_eq!(fake.placed.lock().unwrap().len(), 1);
        assert_eq!(fake.cancelled.lock().unwrap().as_slice(), &[1]);
    }
}
