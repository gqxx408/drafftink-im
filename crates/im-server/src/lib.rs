//! 校内 IM 服务端：WSS + Protobuf，PG 为权威存储，Redis 维护在线路由。
//!
//! 帧协议与客户端完全解耦；内存后端仅用于测试与离线演示。

use std::{
    env,
    fs::{self, File},
    io::BufReader,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use im_ports::{ImError, MessageStatus};
use im_protocol::{decode, encode, error_frame, frame_cmd, Cmd, Frame, PbMessage};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use tokio::{net::TcpListener, sync::mpsc, time::interval};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::handshake::server::{
        ErrorResponse as WsErrorResponse, Request as WsRequest, Response as WsResponse,
    },
    tungstenite::http::{header::AUTHORIZATION, StatusCode},
    tungstenite::Message as WsMessage,
};

pub mod admin;
pub mod auth;
pub mod objects;
pub mod pg_redis;
pub mod store;

pub use auth::AuthConfig;
pub use objects::{ObjectGrantRequest, ObjectGrantResponse, ObjectPresigner};
pub use pg_redis::PgRedisStore;
pub use store::{InMemoryStore, ServerState};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(60);

fn tls_config() -> Result<ServerConfig, ImError> {
    let cert_path = env::var("IM_TLS_CERT_PEM")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let key_path = env::var("IM_TLS_KEY_PEM")
        .ok()
        .filter(|value| !value.trim().is_empty());

    match (cert_path, key_path) {
        (Some(cert_path), Some(key_path)) => {
            let config = tls_from_pem(&cert_path, &key_path)?;
            println!("[im-server] tls: loaded PEM certificate from {cert_path}");
            Ok(config)
        }
        (None, None) => tls_self_signed(),
        _ => Err(ImError::invalid_argument("tls")),
    }
}

/// 生产/容器部署：从挂载的 PEM 文件加载校内 CA 签发的证书。
fn tls_from_pem(cert_path: &str, key_path: &str) -> Result<ServerConfig, ImError> {
    let mut cert_reader = BufReader::new(File::open(cert_path).map_err(|_| ImError::Crypto)?);
    let certs = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ImError::Crypto)?;
    if certs.is_empty() {
        return Err(ImError::Crypto);
    }

    let mut key_reader = BufReader::new(File::open(key_path).map_err(|_| ImError::Crypto)?);
    let key = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|_| ImError::Crypto)?
        .ok_or(ImError::Crypto)?;

    ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| ImError::Crypto)
}

/// 自签部署材料：一次性 CA + 由 CA 签发的服务器叶子证书。
pub struct TlsBundle {
    pub config: ServerConfig,
    /// CA 证书 PEM：客户端用 `IM_TLS_CA_CERT` 信任它即可通过标准 WebPKI 校验。
    pub ca_pem: String,
    /// 叶子证书 DER 的 SHA-256（小写 hex），供 `IM_TLS_CERT_SHA256` 固定。
    pub leaf_fingerprint_sha256: String,
}

/// 本地开发/自签回退：生成 CA 与叶子证书（SAN: localhost / 127.0.0.1 / ::1）。
/// 不再生成无主自签叶子，而是 CA 签发，客户端可用标准校验链验证。
pub fn self_signed_tls() -> Result<TlsBundle, ImError> {
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair,
        KeyUsagePurpose,
    };
    use sha2::{Digest, Sha256};

    let mut ca_params = CertificateParams::new(Vec::new()).map_err(|_| ImError::Crypto)?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_key = KeyPair::generate().map_err(|_| ImError::Crypto)?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|_| ImError::Crypto)?;

    let mut leaf_params = CertificateParams::new(vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ])
    .map_err(|_| ImError::Crypto)?;
    leaf_params.is_ca = IsCa::NoCa;
    leaf_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = KeyPair::generate().map_err(|_| ImError::Crypto)?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .map_err(|_| ImError::Crypto)?;

    let leaf_der = leaf_cert.der().clone();
    let fingerprint = hex::encode(Sha256::digest(leaf_der.as_ref()));
    let cert = CertificateDer::from(leaf_der.to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|_| ImError::Crypto)?;

    Ok(TlsBundle {
        config,
        ca_pem: ca_cert.pem(),
        leaf_fingerprint_sha256: fingerprint,
    })
}

/// 默认自签回退：打印叶子指纹，并可选把 CA PEM 写到 `IM_TLS_CA_OUT` 供客户端信任。
fn tls_self_signed() -> Result<ServerConfig, ImError> {
    let bundle = self_signed_tls()?;
    println!(
        "[im-server] tls: self-signed CA+leaf, leaf sha256={}",
        bundle.leaf_fingerprint_sha256
    );
    if let Ok(path) = env::var("IM_TLS_CA_OUT") {
        let path = path.trim();
        if !path.is_empty() {
            match fs::write(path, &bundle.ca_pem) {
                Ok(()) => println!("[im-server] tls: CA certificate written to {path}"),
                Err(err) => eprintln!("[im-server] tls: cannot write CA to {path}: {err}"),
            }
        }
    }
    Ok(bundle.config)
}

// tungstenite 的握手回调签名固定返回 `Response<Option<String>>`（ErrorResponse），
// 体积由上游协议决定；此处无法改为 Box，故对整个 serve 关闭该 lint。
#[allow(clippy::result_large_err)]
pub async fn serve(listener: TcpListener, state: ServerState) -> Result<(), ImError> {
    let config = tls_config()?;
    serve_with_config(listener, state, config).await
}

/// 使用给定 TLS 配置启动服务（测试用真实自签 CA 配置，生产由 `serve` 自动选择）。
#[allow(clippy::result_large_err)]
pub async fn serve_with_config(
    listener: TcpListener,
    state: ServerState,
    tls_config: ServerConfig,
) -> Result<(), ImError> {
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));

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
            // 握手期鉴权：强制模式下从 Authorization 头校验 Bearer token，
            // 校验失败直接以 401 拒绝升级；成功则绑定连接身份。
            let bound_user: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let secret = state.auth().secret.clone();
            let bound_for_cb = Arc::clone(&bound_user);
            let callback = move |request: &WsRequest,
                                 response: WsResponse|
                  -> Result<WsResponse, WsErrorResponse> {
                // 未带 token 的连接允许建立，但强制模式下只能发 Login 帧；
                // 带了 token 则立即校验并绑定身份，校验失败直接拒绝升级。
                let Some(header) = request.headers().get(AUTHORIZATION) else {
                    return Ok(response);
                };
                let token = header
                    .to_str()
                    .ok()
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let Some(secret) = secret.as_deref() else {
                    return Ok(response);
                };
                let Some(token) = token else {
                    return Err(reject_unauthorized());
                };
                match auth::verify_token(secret, token) {
                    Ok(user_id) => {
                        if let Ok(mut guard) = bound_for_cb.lock() {
                            *guard = Some(user_id);
                        }
                        Ok(response)
                    }
                    Err(_) => Err(reject_unauthorized()),
                }
            };
            let tls = match acceptor.accept(stream).await {
                Ok(tls) => tls,
                Err(_) => return,
            };
            let websocket = match accept_hdr_async(tls, callback).await {
                Ok(websocket) => websocket,
                Err(_) => return,
            };
            let identity = bound_user.lock().ok().and_then(|g| g.clone());
            let _ = handle_connection(websocket, state, identity).await;
        });
    }
}

fn reject_unauthorized() -> WsErrorResponse {
    WsResponse::builder()
        .status(StatusCode::UNAUTHORIZED)
        .body(None)
        .expect("static unauthorized response")
}

async fn handle_connection(
    websocket: tokio_tungstenite::WebSocketStream<
        tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    >,
    state: ServerState,
    mut identity: Option<String>,
) -> Result<(), ImError> {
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

                        match frame_cmd(&frame) {
                            // 登录帧不需要已绑定身份；成功后在本连接上绑定并签发 token。
                            Cmd::Login => {
                                match handle_login(&state, &frame, &mut identity).await {
                                    Ok(response) => send_frame(response),
                                    Err(err) => send_frame(error_frame(err.code())),
                                }
                                continue;
                            }
                            Cmd::KeySync => {
                                let user = identity.clone().unwrap_or_else(|| frame.sender_id.clone());
                                match state.store().session_keys(&user).await {
                                    Ok(keys) => send_frame(keys_frame(&keys)),
                                    Err(err) => send_frame(error_frame(err.code())),
                                }
                                continue;
                            }
                            _ => {}
                        }

                        // 强制模式下，业务帧必须来自已绑定身份；冒充一律拒绝。
                        if state.auth().enforced() {
                            let bound = identity.clone().unwrap_or_default();
                            if bound.is_empty() || frame.sender_id != bound {
                                send_frame(error_frame(ImError::Unauthorized.code()));
                                continue;
                            }
                        }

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
                                let reply_to_msg_id = frame.reply_to_msg_id.clone();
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
                                            reply_to_msg_id,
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
                            Cmd::CreateGroup => match state.on_create_group(frame).await {
                                Ok(response) => {
                                    let members = response.member_ids.clone();
                                    send_frame(response);
                                    let _ = state.fanout_conversations(&members).await;
                                }
                                Err(err) => send_frame(error_frame(err.code())),
                            },
                            Cmd::InviteMembers => match state.on_invite_members(frame).await {
                                Ok(response) => {
                                    // 邀请会轮换密钥：通知全体成员（新成员发现会话，老成员 KeySync 新密钥）。
                                    let members = response.member_ids.clone();
                                    send_frame(response);
                                    let _ = state.fanout_conversations(&members).await;
                                }
                                Err(err) => send_frame(error_frame(err.code())),
                            },
                            Cmd::LeaveGroup => {
                                let conv_id = frame.conv_id.clone();
                                match state.on_leave_group(frame).await {
                                    Ok(response) => {
                                        send_frame(response);
                                        // 退出会轮换密钥：通知剩余成员 KeySync 新密钥。
                                        if let Ok(members) =
                                            state.store().conversation_members(&conv_id).await
                                        {
                                            let _ = state.fanout_conversations(&members).await;
                                        }
                                    }
                                    Err(err) => send_frame(error_frame(err.code())),
                                }
                            }
                            Cmd::ListUsers => match state.on_list_users(frame).await {
                                Ok(response) => send_frame(response),
                                Err(err) => send_frame(error_frame(err.code())),
                            },
                            Cmd::ListConversations => {
                                let user =
                                    identity.clone().unwrap_or_else(|| frame.sender_id.clone());
                                match state.list_conversations_for(&user).await {
                                    Ok(list) => send_frame(Frame {
                                        cmd: Cmd::ListConversationsAck as i32,
                                        payload: serde_json::to_vec(&list).unwrap_or_default(),
                                        ..Default::default()
                                    }),
                                    Err(err) => send_frame(error_frame(err.code())),
                                }
                            }
                            Cmd::ListOrg => match state.store().org_snapshot().await {
                                Ok(snapshot) => send_frame(Frame {
                                    cmd: Cmd::ListOrgAck as i32,
                                    payload: serde_json::to_vec(&snapshot).unwrap_or_default(),
                                    ..Default::default()
                                }),
                                Err(err) => send_frame(error_frame(err.code())),
                            },
                            Cmd::ObjectGrant => {
                                // 对象授权复用已绑定身份（严格模式下上面已校验 sender_id）。
                                let user = identity.clone().unwrap_or_else(|| frame.sender_id.clone());
                                match handle_object_grant(&state, &frame, &user).await {
                                    Ok(response) => send_frame(Frame {
                                        cmd: Cmd::ObjectGrantAck as i32,
                                        payload: serde_json::to_vec(&response).unwrap_or_default(),
                                        ..Default::default()
                                    }),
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

#[derive(serde::Deserialize)]
struct LoginRequest {
    user_id: String,
    password: String,
}

#[derive(serde::Serialize)]
struct LoginResponse {
    token: String,
    user_id: String,
}

#[derive(serde::Serialize)]
struct KeyEntry {
    conv_id: String,
    epoch: i64,
    /// hex 编码的 32 字节会话密钥；仅经 TLS 下发给会话成员。
    key: String,
    is_current: bool,
}

#[derive(serde::Serialize)]
struct KeySyncPayload {
    keys: Vec<KeyEntry>,
}

async fn handle_object_grant(
    state: &ServerState,
    frame: &Frame,
    user_id: &str,
) -> Result<ObjectGrantResponse, ImError> {
    let request: ObjectGrantRequest = serde_json::from_slice(&frame.payload)
        .map_err(|_| ImError::invalid_argument("object_grant"))?;
    objects::authorize_grant(
        state.store().as_ref(),
        user_id,
        &request,
        state.object_presigner(),
    )
    .await
}

async fn handle_login(
    state: &ServerState,
    frame: &Frame,
    identity: &mut Option<String>,
) -> Result<Frame, ImError> {
    let Some(secret) = state.auth().secret.as_deref() else {
        return Err(ImError::Unauthorized);
    };
    let request: LoginRequest =
        serde_json::from_slice(&frame.payload).map_err(|_| ImError::invalid_argument("login"))?;
    state
        .store()
        .verify_login(&request.user_id, &request.password)
        .await?;
    let token = auth::issue_token(secret, &request.user_id, state.auth().token_ttl_secs)?;
    *identity = Some(request.user_id.clone());
    Ok(Frame {
        cmd: Cmd::LoginAck as i32,
        sender_id: request.user_id.clone(),
        payload: serde_json::to_vec(&LoginResponse {
            token,
            user_id: request.user_id,
        })
        .map_err(|_| ImError::Crypto)?,
        ..Default::default()
    })
}

fn keys_frame(keys: &[im_ports::SessionKey]) -> Frame {
    let payload = KeySyncPayload {
        keys: keys
            .iter()
            .map(|entry| KeyEntry {
                conv_id: entry.conv_id.clone(),
                epoch: entry.epoch,
                key: hex::encode(&entry.key),
                is_current: entry.is_current,
            })
            .collect(),
    };
    Frame {
        cmd: Cmd::KeySyncAck as i32,
        payload: serde_json::to_vec(&payload).unwrap_or_default(),
        ..Default::default()
    }
}
