//! 主控侧远端网关对真 socket 的端到端测试：用一个假节点验证握手、下单、
//! 断线重连与鉴权拒绝。
//!
//! 假节点不做去重（去重是节点的职责），只保证协议行为与真节点一致。

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use yixin_core::{Direction, InstrumentId, Offset, OrderRequest, Price};
use yixin_gateway_ctp::TdSnapshot;
use yixin_gateway_api::TdGatewayApi;
use yixin_scope_mod_multi_account::{NodeEndpoint, RemoteGateway};
use yixin_scope_wire::frame::{read_frame, write_frame};
use yixin_scope_wire::protocol::{
    AccountInfo, Hello, PROTOCOL_VERSION, Push, Request, Response, Role, Welcome,
};

/// 起一个假节点，返回地址与「收到过多少次下单」。
fn spawn_node(token: &'static str) -> (String, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定随机端口");
    let address = listener.local_addr().expect("取本地地址").to_string();
    let places = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&places);
    // 只在第一条控制连接上模拟一次「节点重启」：回完 Start 就断开。
    // 每次都断会让测试变成在验证竞态，而不是验证重连。
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let counter = Arc::clone(&counter);
            let first = Arc::clone(&first);
            thread::spawn(move || serve(stream, token, counter, first));
        }
    });
    (address, places)
}

fn serve(
    stream: TcpStream,
    token: &str,
    places: Arc<AtomicU64>,
    first_control: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut read = stream.try_clone().expect("克隆读端");
    let mut write = stream;
    let hello: Hello = match read_frame(&mut read) {
        Ok(hello) => hello,
        Err(_) => return,
    };
    if hello.token != token {
        // 拒绝约定：回空 node_id。
        let _ = write_frame(
            &mut write,
            &Welcome {
                node_id: String::new(),
                version: PROTOCOL_VERSION,
                accounts: Vec::new(),
                // 0 表示「未提供时间」：主控据此跳过校时检查。
                ts_ms: 0,
                clock_skew_ms: 0,
            },
        );
        return;
    }
    let _ = write_frame(
        &mut write,
        &Welcome {
            node_id: "n1".into(),
            version: PROTOCOL_VERSION,
            accounts: vec![AccountInfo {
                account: "sim".into(),
                started: false,
            }],
            ts_ms: 0,
            clock_skew_ms: 0,
        },
    );
    match hello.role {
        Role::Events => {
            let _ = write_frame(&mut write, &Push::Heartbeat { ts_ms: 1 });
            // 占住连接，模拟真节点持续推送。
            thread::sleep(Duration::from_secs(30));
        }
        Role::Control => loop {
            let req: Request = match read_frame(&mut read) {
                Ok(req) => req,
                Err(_) => return,
            };
            match req {
                Request::Start => {
                    if write_frame(&mut write, &Response::Ok).is_err() {
                        return;
                    }
                    if first_control.swap(false, Ordering::SeqCst) {
                        // 模拟节点重启：断开控制连接，逼主控重连。
                        return;
                    }
                }
                Request::Place { cmd, .. } => {
                    places.fetch_add(1, Ordering::SeqCst);
                    let resp = Response::Ack {
                        order_id: 1000 + cmd,
                        duplicate: false,
                    };
                    if write_frame(&mut write, &resp).is_err() {
                        return;
                    }
                }
                Request::Cancel { .. } => {
                    if write_frame(&mut write, &Response::Ok).is_err() {
                        return;
                    }
                }
                Request::Snapshot => {
                    if write_frame(
                        &mut write,
                        &Response::Snapshot(Box::new(TdSnapshot::empty())),
                    )
                    .is_err()
                    {
                        return;
                    }
                }
                _ => {
                    if write_frame(&mut write, &Response::Ok).is_err() {
                        return;
                    }
                }
            }
        },
        _ => {}
    }
}

fn order() -> OrderRequest {
    OrderRequest {
        instrument: "SHFE.rb2601".parse::<InstrumentId>().expect("合约合法"),
        direction: Direction::Buy,
        offset: Offset::Open,
        price: Some(Price(3000)),
        stop_price: None,
        trailing_ticks: None,
        valid_until: None,
        qty: 1,
        order_type: yixin_core::OrderType::Limit,
        combo: None,
        algo: None,
        display_qty: None,
    }
}

#[test]
fn 口令不符的握手被明确拒绝() {
    let (address, _places) = spawn_node("right");
    let endpoint = NodeEndpoint::new("n1", &address, "wrong");
    let err = match RemoteGateway::connect(&endpoint, "sim") {
        Ok(_) => panic!("错误口令不应握手成功"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("拒绝"), "错误信息应指出被拒绝：{err}");
}

#[test]
fn 控制请求在节点断线后自动重连() {
    let (address, places) = spawn_node("t0ken");
    let endpoint = NodeEndpoint::new("n1", &address, "t0ken");
    let (gateway, _events) = RemoteGateway::connect(&endpoint, "sim").expect("握手应成功");
    gateway.start().expect("启动应成功");
    assert!(gateway.is_started());

    // 假节点在回完 Start 后已断开控制连接：这笔下单必须触发一次重连。
    let id = gateway.place_order(order()).expect("下单应成功");
    assert_eq!(id, 1001, "第一笔指令号应为 1");
    assert_eq!(places.load(Ordering::SeqCst), 1, "重连后不应重复下单");

    gateway.cancel_order(id).expect("撤单应成功");
    // 快照来自事件的推送缓存，控制连接断开也不影响读。
    assert!(!gateway.snapshot().logged_in);
}
