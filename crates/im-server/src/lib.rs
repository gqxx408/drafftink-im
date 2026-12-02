//! 校内 IM 服务端：WSS + Protobuf，PG 为权威存储，Redis 维护在线路由。
//!
//! 帧协议与客户端完全解耦；内存后端仅用于测试与离线演示。

use std::{sync::Arc, time::Duration};

use futures_util::{SinkExt, StreamExt};
use im_ports::{ImError, MessageStatus};
use im_protocol::{decode, encode, error_frame, frame_cmd, Cmd, Frame, PbMessage};
use rcgen::generate_simple_self_signed;
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::interval,
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{accept_async, tungstenite::Message as WsMessage};

pub mod pg_redis;
pub mod store;

pub use pg_redis::PgRedisStore;
pub use store::{InMemoryStore, ServerState};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(60);

fn tls_config() -> Result<ServerConfig, ImError> {
    // 开发期自签证书：仅绑定 localhost，生产应换校内 CA 签发的证书。
    let certified =
        generate_simple_self_signed(vec!["localhost".to_owned()]).map_err(|_| ImError::Crypto)?;
    let cert = CertificateDer::from(certified.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.key_pair.serialize_der(),
    ));
    ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|_| ImError::Crypto)
}

pub async fn serve(listener: TcpListener, state: ServerState) -> Result<(), ImError> {
    let acceptor = TlsAcceptor::from(Arc::new(tls_config()?));

    // 订阅本节点频道：其它节点 PUBLISH 的推送帧在这里落到本机连接注册表。
    let subscriber_state = state.clone();
    tokio::spawn(async move {
        // Redis 可能比服务端晚启动；断开后自动重订阅。
        loop {
            let _ = subscriber_state.subscribe_push().await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });

    loop {
        let (stream, _) = listener.accept().await.map_err(|_| ImError::Transport)?;
        let acceptor = acceptor.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let _ = handle_connection(stream, acceptor, state).await;
        });
    }
}

async fn handle_connection(
    stream: TcpStream,
    acceptor: TlsAcceptor,
    state: ServerState,
) -> Result<(), ImError> {
    let tls = acceptor.accept(stream).await.map_err(|_| ImError::Transport)?;
    let websocket = accept_async(tls).await.map_err(|_| ImError::Transport)?;
    let (mut sink, mut incoming) = websocket.split();
    let (conn_id, mut push_rx) = state.registry().register();

    // 写任务独立持有 sink，避免 select! 分支对同一 sink 的重复可变借用。
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let forward_out = out_tx.clone();
    tokio::spawn(async move {
        while let Some(frame) = push_rx.recv().await {
            if let Ok(bytes) = encode(&frame) {
                let _ = forward_out.send(bytes);
            }
        }
    });
    tokio::spawn(async move {
        while let Some(bytes) = out_rx.recv().await {
            if sink.send(WsMessage::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });

    let send_frame = |frame: Frame| {
        if let Ok(bytes) = encode(&frame) {
            let _ = out_tx.send(bytes);
        }
    };

    let mut heartbeat = interval(HEARTBEAT_INTERVAL);
    heartbeat.tick().await; // interval 首次立即触发，这里跳过。
    let mut watchdog = interval(Duration::from_secs(1));
    let mut last_pong = std::time::Instant::now();
    let mut route: Option<(String, String)> = None;

    loop {
        tokio::select! {
            message = incoming.next() => {
                let Some(message) = message else { break; };
                match message {
                    Ok(WsMessage::Binary(bytes)) => {
                        let Ok(frame) = decode(&bytes) else { continue; };

                        // 每帧携带 user_id/device_id，服务端只更新 Redis 路由，不参与消息正确性。
                        if !frame.sender_id.is_empty() && !frame.device_id.is_empty() {
                            let pair = (frame.sender_id.clone(), frame.device_id.clone());
                            let _ = state.register_route(&pair.0, &pair.1, &conn_id).await;
                            route = Some(pair);
                        }

                        match frame_cmd(&frame) {
                            Cmd::Join => match state.on_join(frame).await {
                                Ok(response) => send_frame(response),
                                Err(err) => send_frame(error_frame(err.code())),
                            },
                            Cmd::Ping => send_frame(Frame {
                                cmd: Cmd::Pong as i32,
                                ..Default::default()
                            }),
                            Cmd::Pong => last_pong = std::time::Instant::now(),
                            Cmd::SendMessage => {
                                let sender = frame.sender_id.clone();
                                let client_msg_id = frame.client_msg_id.clone();
                                let payload = frame.payload.clone();
                                let msg_type = if frame.msg_type == 0 { 1 } else { frame.msg_type };
                                match state.on_send_message(frame).await {
                                    Ok(response) => {
                                        let pb = PbMessage {
                                            msg_id: response.msg_id.clone(),
                                            conv_id: response.conv_id.clone(),
                                            seq: response.seq,
                                            sender_id: sender.clone(),
                                            client_msg_id,
                                            msg_type,
                                            content: payload,
                                            status: MessageStatus::Sent.as_i64() as i32,
                                            timestamp: response.timestamp,
                                        };
                                        // ACK 之后再扇出，推送失败不影响消息本身。
                                        send_frame(response);
                                        let _ = state
                                            .fanout_message(&pb.conv_id, &sender, &pb)
                                            .await;
                                    }
                                    Err(err) => send_frame(error_frame(err.code())),
                                }
                            }
                            Cmd::Pull => match state.on_pull(frame).await {
                                Ok(response) => send_frame(response),
                                Err(err) => send_frame(error_frame(err.code())),
                            },
                            Cmd::Receipt => {
                                let receipt = frame.clone();
                                match state.on_receipt(frame).await {
                                    Ok(response) => {
                                        send_frame(response);
                                        let _ = state.fanout_receipt(&receipt).await;
                                    }
                                    Err(err) => send_frame(error_frame(err.code())),
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(WsMessage::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
            _ = heartbeat.tick() => send_frame(Frame {
                cmd: Cmd::Ping as i32,
                ..Default::default()
            }),
            _ = watchdog.tick() => {
                if last_pong.elapsed() > PONG_TIMEOUT {
                    break;
                }
            }
        }
    }

    if let Some((user_id, device_id)) = route {
        let _ = state.unregister_route(&user_id, &device_id).await;
    }
    state.registry().unregister(&conn_id);
    Ok(())
}
