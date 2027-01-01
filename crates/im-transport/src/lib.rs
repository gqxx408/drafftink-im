//! 传输适配器。
//!
//! - `LoopbackTransport`：进程内仿真，离线演示与测试用。
//! - `WsTransport`：WSS + Protobuf 真实链路；同步 trait 通过后台 tokio 线程桥接，
//!   core 完全不感知异步与 TLS。

use std::{
    collections::HashMap,
    sync::{mpsc as std_mpsc, Arc, Mutex},
    time::Duration,
};

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use im_ports::{
    Ack, Cipher, ConvId, Conversation, ConversationCatalog, GroupAdmin, GroupInfo, ImError,
    Message, MessageStatus, ObjectGrant, ObjectGrantReply, ObjectOp, OrgDirectory, OrgSnapshot,
    ReceiptKind, Seq, SessionKey, Transport, UserId,
};
use im_protocol::{decode, encode, frame_cmd, im_error_from_code, Cmd, Frame};
use rustls::ClientConfig;
use tokio::{net::TcpStream, sync::mpsc, time::interval};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{client::IntoClientRequest, http::header::AUTHORIZATION, Message as WsMessage},
    MaybeTlsStream, WebSocketStream,
};
use uuid::Uuid;

pub mod tls;
pub use tls::TlsOptions;

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(60);
const RECONNECT_DELAY: Duration = Duration::from_millis(500);

#[derive(serde::Serialize)]
struct LoginRequest {
    user_id: String,
    password: String,
}

#[derive(serde::Deserialize)]
struct LoginResponse {
    token: String,
}

#[derive(serde::Deserialize)]
struct KeySyncPayload {
    #[serde(default)]
    keys: Vec<KeyEntry>,
}

#[derive(serde::Deserialize)]
struct KeyEntry {
    conv_id: String,
    epoch: i64,
    /// 32 字节会话密钥的 hex 编码；仅经 TLS 传输，不落日志。
    key: String,
    is_current: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ObjectGrantRequest {
    op: ObjectOp,
    conv_id: String,
    object_key: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObjectGrantResponse {
    #[serde(default)]
    url: String,
    #[serde(default)]
    expires_in: i64,
    #[serde(default)]
    object_key_material: Option<String>,
}

#[derive(Default)]
struct LoopbackState {
    next_seq: HashMap<ConvId, Seq>,
    messages: HashMap<ConvId, Vec<Message>>,
}

pub struct LoopbackTransport {
    cipher: Arc<dyn Cipher>,
    state: Mutex<LoopbackState>,
}

impl LoopbackTransport {
    pub fn new(cipher: Arc<dyn Cipher>) -> Self {
        Self {
            cipher,
            state: Mutex::new(LoopbackState::default()),
        }
    }

    fn allocate_seq(state: &mut LoopbackState, conv_id: &str) -> Seq {
        let seq = state.next_seq.entry(conv_id.to_owned()).or_insert(0);
        *seq += 1;
        *seq
    }

    /// 仅供本地演示：注入一条「对端」消息，随后由 core 按位点拉取。
    pub fn inject_text(
        &self,
        conv_id: &str,
        sender_id: &str,
        text: &str,
    ) -> Result<Message, ImError> {
        let content = self.cipher.encrypt(text.as_bytes())?;
        let mut state = self.state.lock().map_err(|_| ImError::Transport)?;
        let seq = Self::allocate_seq(&mut state, conv_id);
        let message = Message {
            msg_id: Uuid::new_v4().to_string(),
            conv_id: conv_id.to_owned(),
            seq,
            sender_id: sender_id.to_owned(),
            client_msg_id: Uuid::new_v4().to_string(),
            msg_type: 1,
            content,
            status: MessageStatus::Sent,
            send_at: Utc::now().timestamp_millis(),
            reply_to: None,
        };
        state
            .messages
            .entry(conv_id.to_owned())
            .or_default()
            .push(message.clone());
        Ok(message)
    }

    /// 演示用：对端自动确认某条消息（仍走 Transport trait 的回执通道）。
    pub fn confirm_from_peer(&self, conv_id: &str, msg_id: &str) -> Result<(), ImError> {
        self.send_receipt(conv_id, msg_id, "peer", ReceiptKind::Confirmed, 0)
    }
}

impl Transport for LoopbackTransport {
    fn send_message(&self, msg: &Message) -> Result<Ack, ImError> {
        let mut state = self.state.lock().map_err(|_| ImError::Transport)?;
        let seq = Self::allocate_seq(&mut state, &msg.conv_id);
        let mut stored = msg.clone();
        stored.seq = seq;
        stored.status = MessageStatus::Sent;
        state
            .messages
            .entry(msg.conv_id.clone())
            .or_default()
            .push(stored);

        Ok(Ack {
            msg_id: msg.msg_id.clone(),
            seq,
            at: Utc::now().timestamp_millis(),
        })
    }

    fn send_receipt(
        &self,
        _conv_id: &str,
        _msg_id: &str,
        _user_id: &str,
        _kind: ReceiptKind,
        _upto_seq: Seq,
    ) -> Result<(), ImError> {
        Ok(())
    }

    fn pull(&self, conv_id: &str, after_seq: Seq, limit: i64) -> Result<Vec<Message>, ImError> {
        let state = self.state.lock().map_err(|_| ImError::Transport)?;
        let mut result: Vec<Message> = state
            .messages
            .get(conv_id)
            .map(|msgs| {
                msgs.iter()
                    .filter(|m| m.seq > after_seq)
                    .take(limit.max(0) as usize)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        result.sort_by_key(|m| m.seq);
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// WSS + Protobuf 客户端
// ---------------------------------------------------------------------------

struct Request {
    frame: Frame,
    expected: Cmd,
    resp: std_mpsc::SyncSender<Result<Frame, ImError>>,
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Pending = (Cmd, std_mpsc::SyncSender<Result<Frame, ImError>>);

/// WSS 连接状态变化；组装层据此驱动真实连接指示与重连后离线补拉。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connected,
    Disconnected,
}

pub struct WsTransport {
    tx: mpsc::UnboundedSender<Request>,
    user_id: String,
    device_id: String,
    push_rx: Mutex<Option<std_mpsc::Receiver<Frame>>>,
    state_rx: Mutex<Option<std_mpsc::Receiver<ConnectionState>>>,
}

impl WsTransport {
    /// 连接是后台惰性完成的：调用可立即返回，首个 RPC 会等待握手成功。
    /// user_id / device_id 会随每帧上报，服务端据此在 Redis 维护在线路由。
    pub fn connect(
        url: impl Into<String>,
        user_id: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self, ImError> {
        Self::connect_with_token(url, user_id, device_id, None)
    }

    /// 带 Bearer token 连接：服务端在 TLS 握手时校验并绑定连接身份。
    /// TLS 策略取自环境变量（默认严格校验证书；本地开发可设 IM_TLS_INSECURE=1）。
    pub fn connect_with_token(
        url: impl Into<String>,
        user_id: impl Into<String>,
        device_id: impl Into<String>,
        token: Option<String>,
    ) -> Result<Self, ImError> {
        Self::connect_with_options(url, user_id, device_id, token, TlsOptions::from_env())
    }

    /// 显式指定 TLS 策略（自定义 CA / 证书 pin / insecure）。
    pub fn connect_with_options(
        url: impl Into<String>,
        user_id: impl Into<String>,
        device_id: impl Into<String>,
        token: Option<String>,
        tls: TlsOptions,
    ) -> Result<Self, ImError> {
        let url = url.into();
        let user_id = user_id.into();
        let device_id = device_id.into();
        let client_config = tls::build_client_config(&tls)?;
        let (tx, rx) = mpsc::unbounded_channel::<Request>();
        let (push_tx, push_rx) = std_mpsc::channel::<Frame>();
        let (state_tx, state_rx) = std_mpsc::channel::<ConnectionState>();
        let push_tx_for_loop = push_tx.clone();
        std::thread::Builder::new()
            .name("im-ws-client".to_owned())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build ws runtime");
                runtime.block_on(client_loop(
                    url,
                    token,
                    client_config,
                    rx,
                    push_tx_for_loop,
                    state_tx,
                ));
            })
            .map_err(|_| ImError::Transport)?;
        Ok(Self {
            tx,
            user_id,
            device_id,
            push_rx: Mutex::new(Some(push_rx)),
            state_rx: Mutex::new(Some(state_rx)),
        })
    }

    /// 上报当前会话成员身份，服务端据此做会话成员表与多端扇出。
    pub fn join(&self, conv_id: &str) -> Result<(), ImError> {
        let frame = Frame {
            cmd: Cmd::Join as i32,
            conv_id: conv_id.to_owned(),
            ..Default::default()
        };
        self.rpc(frame, Cmd::JoinAck)?;
        Ok(())
    }

    /// 非阻塞读取服务端主动推送帧；组装层负责落库与 emit。
    pub fn try_recv_push(&self) -> Option<Frame> {
        let guard = self.push_rx.lock().ok()?;
        let receiver = guard.as_ref()?;
        receiver.try_recv().ok()
    }

    /// 非阻塞读取连接状态变化（首次连接、断线、重连）。
    pub fn try_recv_connection(&self) -> Option<ConnectionState> {
        let guard = self.state_rx.lock().ok()?;
        let receiver = guard.as_ref()?;
        receiver.try_recv().ok()
    }

    /// 口令登录：服务端校验后签发 token 并在本连接上绑定身份。
    /// token 由调用方持久化，之后通过 connect_with_token 复用，避免重复输密码。
    pub fn login(&self, user_id: &str, password: &str) -> Result<String, ImError> {
        let payload = serde_json::to_vec(&LoginRequest {
            user_id: user_id.to_owned(),
            password: password.to_owned(),
        })
        .map_err(|_| ImError::Transport)?;
        let frame = Frame {
            cmd: Cmd::Login as i32,
            payload,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::LoginAck)?;
        let parsed: LoginResponse =
            serde_json::from_slice(&response.payload).map_err(|_| ImError::Transport)?;
        if parsed.token.is_empty() {
            return Err(ImError::Unauthorized);
        }
        Ok(parsed.token)
    }

    /// 拉取本账号所有会话的服务端托管密钥；服务端按成员身份过滤。
    pub fn fetch_session_keys(&self) -> Result<Vec<SessionKey>, ImError> {
        let frame = Frame {
            cmd: Cmd::KeySync as i32,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::KeySyncAck)?;
        let parsed: KeySyncPayload =
            serde_json::from_slice(&response.payload).map_err(|_| ImError::Transport)?;
        parsed
            .keys
            .into_iter()
            .map(|entry| {
                let key = hex::decode(&entry.key).map_err(|_| ImError::Transport)?;
                if key.len() != 32 {
                    return Err(ImError::Transport);
                }
                Ok(SessionKey {
                    conv_id: entry.conv_id,
                    epoch: entry.epoch,
                    key,
                    is_current: entry.is_current,
                })
            })
            .collect()
    }

    fn rpc(&self, mut frame: Frame, expected: Cmd) -> Result<Frame, ImError> {
        if frame.device_id.is_empty() {
            frame.device_id = self.device_id.clone();
        }
        if frame.sender_id.is_empty() {
            frame.sender_id = self.user_id.clone();
        }
        let (resp_tx, resp_rx) = std_mpsc::sync_channel(1);
        self.tx
            .send(Request {
                frame,
                expected,
                resp: resp_tx,
            })
            .map_err(|_| ImError::Transport)?;
        // 后台连接线程若启动失败，不能让调用方永久阻塞。
        resp_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| ImError::Transport)?
    }
}

impl GroupAdmin for WsTransport {
    fn create_group(&self, title: &str, member_ids: &[UserId]) -> Result<GroupInfo, ImError> {
        let frame = Frame {
            cmd: Cmd::CreateGroup as i32,
            group_name: title.to_owned(),
            member_ids: member_ids.to_vec(),
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::CreateGroupAck)?;
        if response.conv_id.is_empty() {
            return Err(ImError::Transport);
        }
        Ok(GroupInfo {
            conv_id: response.conv_id,
            title: if response.group_name.is_empty() {
                title.to_owned()
            } else {
                response.group_name
            },
            owner_id: response.sender_id,
            members: response.member_ids,
        })
    }

    fn invite_members(&self, conv_id: &str, member_ids: &[UserId]) -> Result<Vec<UserId>, ImError> {
        let frame = Frame {
            cmd: Cmd::InviteMembers as i32,
            conv_id: conv_id.to_owned(),
            member_ids: member_ids.to_vec(),
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::InviteMembersAck)?;
        Ok(response.member_ids)
    }

    fn leave_group(&self, conv_id: &str) -> Result<(), ImError> {
        let frame = Frame {
            cmd: Cmd::LeaveGroup as i32,
            conv_id: conv_id.to_owned(),
            ..Default::default()
        };
        self.rpc(frame, Cmd::LeaveGroupAck)?;
        Ok(())
    }

    fn list_users(&self) -> Result<Vec<UserId>, ImError> {
        let frame = Frame {
            cmd: Cmd::ListUsers as i32,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::ListUsersAck)?;
        Ok(response.users)
    }
}

impl OrgDirectory for WsTransport {
    fn org_snapshot(&self) -> Result<OrgSnapshot, ImError> {
        let frame = Frame {
            cmd: Cmd::ListOrg as i32,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::ListOrgAck)?;
        serde_json::from_slice(&response.payload).map_err(|_| ImError::Transport)
    }
}

impl ConversationCatalog for WsTransport {
    fn list_server_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        let frame = Frame {
            cmd: Cmd::ListConversations as i32,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::ListConversationsAck)?;
        serde_json::from_slice(&response.payload).map_err(|_| ImError::Transport)
    }

    fn join(&self, conv_id: &str) -> Result<(), ImError> {
        WsTransport::join(self, conv_id)
    }
}

impl ObjectGrant for WsTransport {
    fn grant(
        &self,
        op: ObjectOp,
        conv_id: &str,
        object_key: &str,
    ) -> Result<ObjectGrantReply, ImError> {
        let payload = serde_json::to_vec(&ObjectGrantRequest {
            op,
            conv_id: conv_id.to_owned(),
            object_key: object_key.to_owned(),
        })
        .map_err(|_| ImError::Transport)?;
        let frame = Frame {
            cmd: Cmd::ObjectGrant as i32,
            payload,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::ObjectGrantAck)?;
        let parsed: ObjectGrantResponse =
            serde_json::from_slice(&response.payload).map_err(|_| ImError::Transport)?;
        let object_key_material = match parsed.object_key_material {
            Some(hex_key) => {
                let key = hex::decode(&hex_key).map_err(|_| ImError::Transport)?;
                if key.len() != 32 {
                    return Err(ImError::Transport);
                }
                key
            }
            None => Vec::new(),
        };
        Ok(ObjectGrantReply {
            url: parsed.url,
            expires_in: parsed.expires_in,
            object_key_material,
        })
    }
}

impl Transport for WsTransport {
    fn send_message(&self, msg: &Message) -> Result<Ack, ImError> {
        let frame = Frame {
            cmd: Cmd::SendMessage as i32,
            msg_id: msg.msg_id.clone(),
            client_msg_id: msg.client_msg_id.clone(),
            conv_id: msg.conv_id.clone(),
            sender_id: msg.sender_id.clone(),
            timestamp: msg.send_at,
            payload: msg.content.clone(),
            msg_type: msg.msg_type,
            reply_to_msg_id: msg.reply_to.clone().unwrap_or_default(),
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::MessageAck)?;
        Ok(Ack {
            msg_id: response.msg_id,
            seq: response.seq,
            at: response.timestamp,
        })
    }

    fn send_receipt(
        &self,
        conv_id: &str,
        msg_id: &str,
        user_id: &str,
        kind: ReceiptKind,
        upto_seq: Seq,
    ) -> Result<(), ImError> {
        let frame = Frame {
            cmd: Cmd::Receipt as i32,
            conv_id: conv_id.to_owned(),
            msg_id: msg_id.to_owned(),
            sender_id: user_id.to_owned(),
            seq: upto_seq,
            receipt_kind: kind.as_i64() as i32,
            ..Default::default()
        };
        self.rpc(frame, Cmd::ReceiptAck)?;
        Ok(())
    }

    fn pull(&self, conv_id: &str, after_seq: Seq, limit: i64) -> Result<Vec<Message>, ImError> {
        let frame = Frame {
            cmd: Cmd::Pull as i32,
            conv_id: conv_id.to_owned(),
            seq: after_seq,
            limit: limit.max(0) as i32,
            ..Default::default()
        };
        let response = self.rpc(frame, Cmd::PullResult)?;
        Ok(im_protocol::from_pb_batch(&response.messages))
    }
}

async fn connect_once(
    url: &str,
    token: Option<&str>,
    config: Arc<ClientConfig>,
) -> Result<WsStream, ImError> {
    let connector = tokio_tungstenite::Connector::Rustls(config);
    // 令牌放在握手 Authorization 头：服务端在 accept 阶段完成身份校验与绑定。
    let mut request = url.into_client_request().map_err(|_| ImError::Transport)?;
    if let Some(token) = token {
        let value = format!("Bearer {token}");
        request.headers_mut().insert(
            AUTHORIZATION,
            value.parse().map_err(|_| ImError::Transport)?,
        );
    }
    let (stream, _) = connect_async_tls_with_config(request, None, false, Some(connector))
        .await
        .map_err(|_| ImError::Transport)?;
    Ok(stream)
}

async fn client_loop(
    url: String,
    token: Option<String>,
    config: Arc<ClientConfig>,
    mut rx: mpsc::UnboundedReceiver<Request>,
    push_tx: std_mpsc::Sender<Frame>,
    state_tx: std_mpsc::Sender<ConnectionState>,
) {
    loop {
        if rx.is_closed() {
            break;
        }
        match connect_once(&url, token.as_deref(), config.clone()).await {
            Ok(stream) => {
                let _ = state_tx.send(ConnectionState::Connected);
                let _ = run_session(stream, &mut rx, &push_tx).await;
                let _ = state_tx.send(ConnectionState::Disconnected);
            }
            Err(_) => {
                let _ = state_tx.send(ConnectionState::Disconnected);
                tokio::time::sleep(RECONNECT_DELAY).await;
                continue;
            }
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn run_session(
    stream: WsStream,
    rx: &mut mpsc::UnboundedReceiver<Request>,
    push_tx: &std_mpsc::Sender<Frame>,
) -> Result<(), ImError> {
    let (mut sink, mut incoming) = stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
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

    let mut pending: Option<Pending> = None;
    let mut heartbeat = interval(HEARTBEAT_INTERVAL);
    heartbeat.tick().await;
    let mut watchdog = interval(Duration::from_secs(1));
    let mut last_pong = std::time::Instant::now();

    loop {
        tokio::select! {
            request = rx.recv(), if pending.is_none() => {
                let Some(request) = request else { return Ok(()); };
                match encode(&request.frame) {
                    Ok(bytes) => {
                        let _ = out_tx.send(bytes);
                        pending = Some((request.expected, request.resp));
                    }
                    Err(err) => {
                        let _ = request.resp.send(Err(err));
                    }
                }
            }
            message = incoming.next() => {
                let Some(message) = message else { break; };
                match message {
                    Ok(WsMessage::Binary(bytes)) => {
                        let Ok(frame) = decode(&bytes) else { continue; };
                        match frame_cmd(&frame) {
                            // 服务端主动推送不占用请求-响应的 pending 槽位。
                            Cmd::PushMessage | Cmd::PushReceipt | Cmd::PushConversations => {
                                let _ = push_tx.send(frame);
                            }
                            Cmd::Pong => last_pong = std::time::Instant::now(),
                            Cmd::Ping => send_frame(Frame {
                                cmd: Cmd::Pong as i32,
                                ..Default::default()
                            }),
                            Cmd::Error => {
                                if let Some((_, resp)) = pending.take() {
                                    let _ = resp.send(Err(im_error_from_code(&frame.error_code)));
                                }
                            }
                            cmd => {
                                if let Some((expected, resp)) = pending.take() {
                                    if cmd == expected {
                                        let _ = resp.send(Ok(frame));
                                    } else {
                                        let _ = resp.send(Err(ImError::Transport));
                                    }
                                }
                            }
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

    if let Some((_, resp)) = pending.take() {
        let _ = resp.send(Err(ImError::Transport));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use im_ports::Cipher;

    struct TestCipher;
    impl Cipher for TestCipher {
        fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(plain.to_vec())
        }
        fn decrypt(&self, cipher: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(cipher.to_vec())
        }
        fn encrypt_with_key(&self, _key: &[u8], plain: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(plain.to_vec())
        }
        fn decrypt_with_key(&self, _key: &[u8], cipher: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(cipher.to_vec())
        }
    }

    fn message(conv: &str, client: &str) -> Message {
        Message {
            msg_id: Uuid::new_v4().to_string(),
            conv_id: conv.to_owned(),
            seq: 0,
            sender_id: "me".into(),
            client_msg_id: client.to_owned(),
            msg_type: 1,
            content: vec![1],
            status: MessageStatus::Sending,
            send_at: 1,
            reply_to: None,
        }
    }

    #[test]
    fn send_assigns_session_scoped_sequence() {
        let transport = LoopbackTransport::new(Arc::new(TestCipher));
        let a = message("s_a_b", "c1");
        let b = message("s_a_b", "c2");
        let other = message("g_grade3", "c3");

        assert_eq!(transport.send_message(&a).unwrap().seq, 1);
        assert_eq!(transport.send_message(&b).unwrap().seq, 2);
        assert_eq!(transport.send_message(&other).unwrap().seq, 1);
    }

    #[test]
    fn pull_uses_exclusive_cursor() {
        let transport = LoopbackTransport::new(Arc::new(TestCipher));
        for i in 0..3 {
            transport
                .send_message(&message("s_a_b", &format!("c{i}")))
                .unwrap();
        }
        assert_eq!(transport.pull("s_a_b", 0, 10).unwrap().len(), 3);
        assert_eq!(
            transport
                .pull("s_a_b", 2, 10)
                .unwrap()
                .iter()
                .map(|m| m.seq)
                .collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn inject_text_uses_peer_sender_and_next_seq() {
        let transport = LoopbackTransport::new(Arc::new(TestCipher));
        transport
            .send_message(&message("s_a_b", "local-c1"))
            .unwrap();
        let injected = transport.inject_text("s_a_b", "peer", "hello").unwrap();
        assert_eq!(injected.sender_id, "peer");
        assert_eq!(injected.seq, 2);
        assert_eq!(injected.content, b"hello");
    }
}
