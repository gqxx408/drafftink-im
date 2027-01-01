//! 服务端存储抽象与连接注册表。
//! 内存实现用于测试/离线；PG+Redis 实现用于私有化部署。

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use async_trait::async_trait;
use im_ports::{
    Conversation, ConversationKind, ImError, Message, MessageStatus, OrgSnapshot, ReceiptKind,
    SessionKey,
};
use im_protocol::{error_frame, push_message_frame, push_receipt_frame, Cmd, Frame, PbMessage};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::auth::{self, AuthConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteTarget {
    pub user_id: String,
    pub device_id: String,
    pub node_id: String,
    pub conn_id: String,
    pub last_seen: i64,
}

#[async_trait]
pub trait ServerStore: Send + Sync + std::fmt::Debug {
    async fn on_join(&self, frame: Frame) -> Result<Frame, ImError>;
    async fn on_send_message(&self, frame: Frame) -> Result<Frame, ImError>;
    async fn on_pull(&self, frame: Frame) -> Result<Frame, ImError>;
    async fn on_receipt(&self, frame: Frame) -> Result<Frame, ImError>;
    async fn on_create_group(&self, _frame: Frame) -> Result<Frame, ImError> {
        Ok(error_frame(ImError::NotFound.code()))
    }
    async fn on_invite_members(&self, _frame: Frame) -> Result<Frame, ImError> {
        Ok(error_frame(ImError::NotFound.code()))
    }
    async fn on_leave_group(&self, _frame: Frame) -> Result<Frame, ImError> {
        Ok(error_frame(ImError::NotFound.code()))
    }
    async fn on_list_users(&self, _frame: Frame) -> Result<Frame, ImError> {
        Ok(Frame {
            cmd: Cmd::ListUsersAck as i32,
            users: self.list_users().await?,
            ..Default::default()
        })
    }

    /// 口令校验；未实现的 store 一律拒绝，避免默认放行。
    async fn verify_login(&self, _user_id: &str, _password: &str) -> Result<(), ImError> {
        Err(ImError::Unauthorized)
    }

    /// 学校统一开户（管理端调用）；重复调用覆盖展示名/角色，不动口令之外的状态。
    async fn ensure_user(
        &self,
        _user_id: &str,
        _display_name: &str,
        _password: &str,
        _role: &str,
    ) -> Result<(), ImError> {
        Err(ImError::invalid_argument("auth"))
    }

    /// 会话密钥下发：只返回该用户是成员的会话的密钥，缺失时按需生成。
    async fn session_keys(&self, _user_id: &str) -> Result<Vec<SessionKey>, ImError> {
        Ok(Vec::new())
    }

    /// 转发登记：允许 `conv_id` 的成员读取该对象（对象授权校验用）。
    async fn add_object_ref(&self, _object_key: &str, _conv_id: &str) -> Result<(), ImError> {
        Err(ImError::invalid_argument("object_ref"))
    }

    /// 是否存在某条转发登记使 `user_id` 可读取该对象。
    async fn object_ref_allows(&self, _object_key: &str, _user_id: &str) -> Result<bool, ImError> {
        Ok(false)
    }

    /// 会话目录：按成员身份返回该用户可见的会话（服务端权威）。
    async fn list_conversations_for(&self, _user_id: &str) -> Result<Vec<Conversation>, ImError> {
        Ok(Vec::new())
    }

    /// 对象级独立密钥：首次写入时生成并持久化，重复调用返回同一把 32 字节密钥。
    async fn ensure_object_key(&self, _object_key: &str) -> Result<Vec<u8>, ImError> {
        Err(ImError::Storage)
    }

    /// 读取已登记的对象密钥；未登记（旧对象）返回 None。
    async fn object_key(&self, _object_key: &str) -> Result<Option<Vec<u8>>, ImError> {
        Ok(None)
    }

    /// 组织架构快照；默认空实现兼容自定义 store。
    async fn org_snapshot(&self) -> Result<OrgSnapshot, ImError> {
        Ok(OrgSnapshot::default())
    }

    /// 幂等导入组织架构（学校/年级/班级/成员），供容器按学籍初始化。
    async fn ensure_org(&self, _snapshot: &OrgSnapshot) -> Result<(), ImError> {
        Err(ImError::invalid_argument("org"))
    }

    /// 控制台只读查询：服务端不解密消息内容。默认空实现，兼容自定义 store。
    async fn list_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        Ok(Vec::new())
    }
    async fn list_messages(&self, _conv_id: &str, _limit: i64) -> Result<Vec<Message>, ImError> {
        Ok(Vec::new())
    }
    async fn list_users(&self) -> Result<Vec<String>, ImError> {
        Ok(Vec::new())
    }

    /// Redis 路由表：用户 -> 设备 -> 节点/连接。
    async fn register_route(
        &self,
        user_id: &str,
        device_id: &str,
        node_id: &str,
        conn_id: &str,
    ) -> Result<(), ImError>;
    async fn unregister_route(&self, user_id: &str, device_id: &str) -> Result<(), ImError>;
    async fn route_targets(&self, user_id: &str) -> Result<Vec<RouteTarget>, ImError>;

    /// 会话成员表：扇出范围由它决定，不靠猜 conv_id 格式。
    async fn conversation_members(&self, conv_id: &str) -> Result<Vec<String>, ImError>;

    /// 跨节点推送：把编码后的推送帧发到目标节点的 Redis 频道。
    async fn publish_push(&self, node_id: &str, frame: &Frame) -> Result<(), ImError>;

    /// 本节点订阅循环：收到跨节点帧后投递到 ConnectionRegistry。
    async fn subscribe_push(
        &self,
        node_id: &str,
        registry: Arc<ConnectionRegistry>,
    ) -> Result<(), ImError>;
}

/// 本机 WebSocket 连接注册表：conn_id -> 推送帧发送端。
#[derive(Debug, Default)]
pub struct ConnectionRegistry {
    inner: Mutex<HashMap<String, mpsc::UnboundedSender<Frame>>>,
}

impl ConnectionRegistry {
    pub fn register(&self) -> (String, mpsc::UnboundedReceiver<Frame>) {
        let conn_id = Uuid::new_v4().to_string();
        let (tx, rx) = mpsc::unbounded_channel::<Frame>();
        if let Ok(mut inner) = self.inner.lock() {
            inner.insert(conn_id.clone(), tx);
        }
        (conn_id, rx)
    }

    pub fn send(&self, conn_id: &str, frame: Frame) -> Result<(), ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Transport)?;
        match inner.get(conn_id) {
            Some(tx) => tx.send(frame).map_err(|_| ImError::Transport),
            None => Err(ImError::NotFound),
        }
    }

    pub fn unregister(&self, conn_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.remove(conn_id);
        }
    }
}

#[derive(Clone)]
pub struct ServerState {
    store: Arc<dyn ServerStore>,
    pub node_id: String,
    pub registry: Arc<ConnectionRegistry>,
    auth: Arc<AuthConfig>,
    object_presigner: Option<Arc<dyn crate::objects::ObjectPresigner>>,
}

impl ServerState {
    pub fn new(store: Arc<dyn ServerStore>) -> Self {
        Self::with_node_id(store, Uuid::new_v4().to_string())
    }

    pub fn with_node_id(store: Arc<dyn ServerStore>, node_id: impl Into<String>) -> Self {
        Self {
            store,
            node_id: node_id.into(),
            registry: Arc::new(ConnectionRegistry::default()),
            auth: Arc::new(AuthConfig::default()),
            object_presigner: None,
        }
    }

    pub fn with_auth(
        store: Arc<dyn ServerStore>,
        node_id: impl Into<String>,
        auth: AuthConfig,
    ) -> Self {
        Self {
            store,
            node_id: node_id.into(),
            registry: Arc::new(ConnectionRegistry::default()),
            auth: Arc::new(auth),
            object_presigner: None,
        }
    }

    /// 注入对象存储预签名器（服务端持有 S3 凭据，客户端只拿短期 URL）。
    pub fn with_object_presigner(
        mut self,
        presigner: Arc<dyn crate::objects::ObjectPresigner>,
    ) -> Self {
        self.object_presigner = Some(presigner);
        self
    }

    pub fn object_presigner(&self) -> Option<&Arc<dyn crate::objects::ObjectPresigner>> {
        self.object_presigner.as_ref()
    }

    pub async fn list_conversations_for(
        &self,
        user_id: &str,
    ) -> Result<Vec<Conversation>, ImError> {
        self.store.list_conversations_for(user_id).await
    }

    /// 建群/邀请后通知新成员的在线设备拉取会话目录与会话密钥。
    pub async fn fanout_conversations(&self, user_ids: &[String]) -> Result<(), ImError> {
        let base = Frame {
            cmd: Cmd::PushConversations as i32,
            ..Default::default()
        };
        for user in user_ids {
            let mut targets = self.store.route_targets(user).await?;
            targets.sort_by_key(|target| Reverse(target.last_seen));
            let mut primary = true;
            for target in targets {
                let mut push = base.clone();
                push.target_conn_id = target.conn_id.clone();
                push.silent = !primary;
                if target.node_id == self.node_id {
                    let _ = self.registry.send(&target.conn_id, push);
                } else {
                    let _ = self.store.publish_push(&target.node_id, &push).await;
                }
                primary = false;
            }
        }
        Ok(())
    }

    pub fn in_memory() -> Self {
        Self::new(Arc::new(InMemoryStore::default()))
    }

    pub fn store(&self) -> &Arc<dyn ServerStore> {
        &self.store
    }

    pub fn auth(&self) -> &AuthConfig {
        &self.auth
    }

    pub fn registry(&self) -> &Arc<ConnectionRegistry> {
        &self.registry
    }

    pub async fn on_join(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_join(frame).await
    }

    pub async fn on_send_message(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_send_message(frame).await
    }

    pub async fn on_pull(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_pull(frame).await
    }

    pub async fn on_receipt(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_receipt(frame).await
    }

    pub async fn on_create_group(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_create_group(frame).await
    }

    pub async fn on_invite_members(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_invite_members(frame).await
    }

    pub async fn on_leave_group(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_leave_group(frame).await
    }

    pub async fn on_list_users(&self, frame: Frame) -> Result<Frame, ImError> {
        self.store.on_list_users(frame).await
    }

    pub async fn subscribe_push(&self) -> Result<(), ImError> {
        self.store
            .subscribe_push(&self.node_id, self.registry.clone())
            .await
    }

    pub async fn register_route(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: &str,
    ) -> Result<(), ImError> {
        self.store
            .register_route(user_id, device_id, &self.node_id, conn_id)
            .await
    }

    pub async fn unregister_route(&self, user_id: &str, device_id: &str) -> Result<(), ImError> {
        self.store.unregister_route(user_id, device_id).await
    }

    /// ACK 之后调用：把新消息扇出给会话成员的所有在线设备。
    /// 同一用户多端只有最活跃端 `silent=false`，避免重复提醒。
    pub async fn fanout_message(
        &self,
        conv_id: &str,
        sender_id: &str,
        pb: &PbMessage,
    ) -> Result<(), ImError> {
        let members = self.store.conversation_members(conv_id).await?;
        for user in members {
            if user == sender_id {
                continue;
            }
            let mut targets = self.store.route_targets(&user).await?;
            targets.sort_by_key(|target| Reverse(target.last_seen));
            let mut primary = true;
            for target in targets {
                let frame = push_message_frame(
                    conv_id,
                    sender_id,
                    vec![pb.clone()],
                    &target.conn_id,
                    !primary,
                );
                if target.node_id == self.node_id {
                    let _ = self.registry.send(&target.conn_id, frame);
                } else {
                    // 跨节点走 Redis Pub/Sub，由目标节点投递到自己的连接注册表。
                    let _ = self.store.publish_push(&target.node_id, &frame).await;
                }
                primary = false;
            }
        }
        Ok(())
    }

    pub async fn fanout_receipt(&self, frame: &Frame) -> Result<(), ImError> {
        let members = self.store.conversation_members(&frame.conv_id).await?;
        for user in members {
            if user == frame.sender_id {
                continue;
            }
            let mut targets = self.store.route_targets(&user).await?;
            targets.sort_by_key(|target| Reverse(target.last_seen));
            let mut primary = true;
            for target in targets {
                let push = push_receipt_frame(
                    &frame.conv_id,
                    &frame.msg_id,
                    &frame.sender_id,
                    frame.receipt_kind,
                    frame.timestamp,
                    frame.seq,
                    &target.conn_id,
                    !primary,
                );
                if target.node_id == self.node_id {
                    let _ = self.registry.send(&target.conn_id, push);
                } else {
                    let _ = self.store.publish_push(&target.node_id, &push).await;
                }
                primary = false;
            }
        }
        Ok(())
    }
}

impl Default for ServerState {
    fn default() -> Self {
        Self::in_memory()
    }
}

#[derive(Debug, Default)]
pub struct InMemoryStore {
    inner: Mutex<InMemoryInner>,
}

#[derive(Debug, Default)]
struct InMemoryInner {
    seq: HashMap<String, i64>,
    messages: HashMap<String, Vec<PbMessage>>,
    seen: HashMap<(String, String), (i64, i64)>,
    receipt_count: usize,
    routes: HashMap<String, HashMap<String, RouteTarget>>,
    members: HashMap<String, HashSet<String>>,
    groups: HashMap<String, (String, String)>,
    users: HashMap<String, InMemoryUser>,
    keys: HashMap<String, Vec<KeyVersion>>,
    join_seqs: HashMap<(String, String), i64>,
    object_refs: HashSet<(String, String)>,
    object_keys: HashMap<String, Vec<u8>>,
    org_units: Vec<im_ports::OrgUnit>,
    org_members: Vec<im_ports::OrgMember>,
}

#[derive(Debug, Clone)]
struct KeyVersion {
    epoch: i64,
    until_seq: Option<i64>,
    key: Vec<u8>,
}

fn rotate_key_inner(inner: &mut InMemoryInner, conv_id: &str, at_seq: i64) {
    let versions = inner.keys.entry(conv_id.to_owned()).or_default();
    let new_epoch = versions
        .iter()
        .filter(|v| v.until_seq.is_none())
        .map(|v| v.epoch)
        .max()
        .map(|epoch| epoch + 1)
        .unwrap_or(1);
    for version in versions.iter_mut() {
        if version.until_seq.is_none() {
            version.until_seq = Some(version.until_seq.unwrap_or(0).max(at_seq));
        }
    }
    versions.push(KeyVersion {
        epoch: new_epoch,
        until_seq: None,
        key: auth::random_key().to_vec(),
    });
}

/// 内存实现的用户记录；display_name/role 暂只存储，控制台与协议暂不下发。
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct InMemoryUser {
    display_name: String,
    role: String,
    salt: [u8; 16],
    password_hash: [u8; 32],
}

fn ensure_group_member(inner: &InMemoryInner, conv_id: &str, user_id: &str) -> Result<(), ImError> {
    if inner.groups.contains_key(conv_id) {
        let is_member = inner
            .members
            .get(conv_id)
            .is_some_and(|set| set.contains(user_id));
        if !is_member {
            return Err(ImError::Unauthorized);
        }
    }
    Ok(())
}

#[async_trait]
impl ServerStore for InMemoryStore {
    async fn on_join(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("join").code()));
        }
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if let Err(err) = ensure_group_member(&inner, &frame.conv_id, &frame.sender_id) {
            return Ok(error_frame(err.code()));
        }
        inner
            .members
            .entry(frame.conv_id.clone())
            .or_default()
            .insert(frame.sender_id.clone());
        inner
            .join_seqs
            .entry((frame.conv_id.clone(), frame.sender_id.clone()))
            .or_insert(0);
        Ok(Frame {
            cmd: Cmd::JoinAck as i32,
            conv_id: frame.conv_id,
            sender_id: frame.sender_id,
            ..Default::default()
        })
    }

    async fn on_send_message(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() || frame.client_msg_id.is_empty()
        {
            return Ok(error_frame(
                ImError::invalid_argument("send_message").code(),
            ));
        }

        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if let Err(err) = ensure_group_member(&inner, &frame.conv_id, &frame.sender_id) {
            return Ok(error_frame(err.code()));
        }
        inner
            .members
            .entry(frame.conv_id.clone())
            .or_default()
            .insert(frame.sender_id.clone());

        let key = (frame.sender_id.clone(), frame.client_msg_id.clone());
        if let Some(&(seq, at)) = inner.seen.get(&key) {
            return Ok(ack_frame(&frame.msg_id, &frame.conv_id, seq, at));
        }

        let seq = inner.seq.entry(frame.conv_id.clone()).or_insert(0);
        *seq += 1;
        let seq = *seq;
        let at = if frame.timestamp > 0 {
            frame.timestamp
        } else {
            now_millis()
        };
        let msg_id = if frame.msg_id.is_empty() {
            format!("srv:{}:{}", frame.conv_id, seq)
        } else {
            frame.msg_id.clone()
        };
        let msg_type = if frame.msg_type == 0 {
            1
        } else {
            frame.msg_type
        };
        let pb = PbMessage {
            msg_id: msg_id.clone(),
            conv_id: frame.conv_id.clone(),
            seq,
            sender_id: frame.sender_id.clone(),
            client_msg_id: frame.client_msg_id.clone(),
            msg_type,
            content: frame.payload,
            status: MessageStatus::Sent.as_i64() as i32,
            timestamp: at,
            reply_to_msg_id: frame.reply_to_msg_id.clone(),
        };

        inner
            .messages
            .entry(frame.conv_id.clone())
            .or_default()
            .push(pb);
        inner.seen.insert(key, (seq, at));
        Ok(ack_frame(&msg_id, &frame.conv_id, seq, at))
    }

    async fn on_pull(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("conv_id").code()));
        }
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if let Err(err) = ensure_group_member(&inner, &frame.conv_id, &frame.sender_id) {
            return Ok(error_frame(err.code()));
        }
        let join_seq = inner
            .join_seqs
            .get(&(frame.conv_id.clone(), frame.sender_id.clone()))
            .copied()
            .unwrap_or(0);
        let after_seq = frame.seq;
        let limit = frame.limit.max(0) as usize;
        let messages = inner
            .messages
            .get(&frame.conv_id)
            .map(|items| {
                items
                    .iter()
                    .filter(|m| m.seq > after_seq.max(join_seq))
                    .take(limit)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        Ok(Frame {
            cmd: Cmd::PullResult as i32,
            seq: after_seq,
            conv_id: frame.conv_id,
            messages,
            ..Default::default()
        })
    }

    async fn on_receipt(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.msg_id.is_empty() || frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("receipt").code()));
        }
        if ReceiptKind::from_i64(frame.receipt_kind as i64).is_err() {
            return Ok(error_frame(
                ImError::invalid_argument("receipt_kind").code(),
            ));
        }
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if let Err(err) = ensure_group_member(&inner, &frame.conv_id, &frame.sender_id) {
            return Ok(error_frame(err.code()));
        }
        inner
            .members
            .entry(frame.conv_id.clone())
            .or_default()
            .insert(frame.sender_id.clone());
        inner.receipt_count += 1;
        Ok(Frame {
            cmd: Cmd::ReceiptAck as i32,
            msg_id: frame.msg_id,
            conv_id: frame.conv_id,
            seq: frame.seq,
            ..Default::default()
        })
    }

    async fn on_create_group(&self, frame: Frame) -> Result<Frame, ImError> {
        let title = frame.group_name.trim();
        if title.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(
                ImError::invalid_argument("create_group").code(),
            ));
        }
        let conv_id = format!("g_{}", Uuid::new_v4().simple());
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let mut members = HashSet::new();
        members.insert(frame.sender_id.clone());
        for id in &frame.member_ids {
            if !id.trim().is_empty() {
                members.insert(id.trim().to_owned());
            }
        }
        inner.members.insert(conv_id.clone(), members.clone());
        for user_id in &members {
            inner
                .join_seqs
                .insert((conv_id.clone(), user_id.clone()), 0);
        }
        inner
            .groups
            .insert(conv_id.clone(), (title.to_owned(), frame.sender_id.clone()));
        rotate_key_inner(&mut inner, &conv_id, 0);
        Ok(Frame {
            cmd: Cmd::CreateGroupAck as i32,
            conv_id,
            sender_id: frame.sender_id,
            group_name: title.to_owned(),
            member_ids: members.into_iter().collect(),
            ..Default::default()
        })
    }

    async fn on_invite_members(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(
                ImError::invalid_argument("invite_members").code(),
            ));
        }
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if inner.groups.contains_key(&frame.conv_id) {
            let members = inner.members.get(&frame.conv_id).ok_or(ImError::NotFound)?;
            if !members.contains(&frame.sender_id) {
                return Ok(error_frame(ImError::Unauthorized.code()));
            }
        }
        let max_seq = inner.seq.get(&frame.conv_id).copied().unwrap_or(0);
        let mut newly_added = Vec::new();
        {
            let members = inner.members.entry(frame.conv_id.clone()).or_default();
            for id in &frame.member_ids {
                let trimmed = id.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if members.insert(trimmed.to_owned()) {
                    newly_added.push(trimmed.to_owned());
                }
            }
        }
        for user_id in newly_added {
            inner
                .join_seqs
                .insert((frame.conv_id.clone(), user_id), max_seq);
        }
        rotate_key_inner(&mut inner, &frame.conv_id, max_seq);
        let mut all: Vec<String> = inner
            .members
            .get(&frame.conv_id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        all.sort();
        Ok(Frame {
            cmd: Cmd::InviteMembersAck as i32,
            conv_id: frame.conv_id,
            member_ids: all,
            ..Default::default()
        })
    }

    async fn on_leave_group(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("leave_group").code()));
        }
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if inner.groups.contains_key(&frame.conv_id) {
            if let Some((_, owner)) = inner.groups.get(&frame.conv_id) {
                if owner == &frame.sender_id {
                    return Ok(error_frame(ImError::Conflict.code()));
                }
            }
        }
        if let Some(members) = inner.members.get_mut(&frame.conv_id) {
            members.remove(&frame.sender_id);
        }
        inner
            .join_seqs
            .remove(&(frame.conv_id.clone(), frame.sender_id.clone()));
        let max_seq = inner.seq.get(&frame.conv_id).copied().unwrap_or(0);
        rotate_key_inner(&mut inner, &frame.conv_id, max_seq);
        Ok(Frame {
            cmd: Cmd::LeaveGroupAck as i32,
            conv_id: frame.conv_id,
            sender_id: frame.sender_id,
            ..Default::default()
        })
    }

    async fn register_route(
        &self,
        user_id: &str,
        device_id: &str,
        node_id: &str,
        conn_id: &str,
    ) -> Result<(), ImError> {
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let devices = inner.routes.entry(user_id.to_owned()).or_default();
        devices.insert(
            device_id.to_owned(),
            RouteTarget {
                user_id: user_id.to_owned(),
                device_id: device_id.to_owned(),
                node_id: node_id.to_owned(),
                conn_id: conn_id.to_owned(),
                last_seen: now_millis(),
            },
        );
        Ok(())
    }

    async fn verify_login(&self, user_id: &str, password: &str) -> Result<(), ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let Some(user) = inner.users.get(user_id) else {
            return Err(ImError::Unauthorized);
        };
        if auth::verify_password(password, &user.salt, &user.password_hash) {
            Ok(())
        } else {
            Err(ImError::Unauthorized)
        }
    }

    async fn ensure_user(
        &self,
        user_id: &str,
        display_name: &str,
        password: &str,
        role: &str,
    ) -> Result<(), ImError> {
        if user_id.trim().is_empty() || password.is_empty() {
            return Err(ImError::invalid_argument("user"));
        }
        let salt = auth::new_salt();
        let hash = auth::hash_password(password, &salt);
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        inner.users.insert(
            user_id.to_owned(),
            InMemoryUser {
                display_name: display_name.to_owned(),
                role: role.to_owned(),
                salt,
                password_hash: hash,
            },
        );
        Ok(())
    }

    async fn session_keys(&self, user_id: &str) -> Result<Vec<SessionKey>, ImError> {
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let mut conv_ids: Vec<String> = inner
            .members
            .iter()
            .filter(|(_, members)| members.contains(user_id))
            .map(|(conv_id, _)| conv_id.clone())
            .collect();
        conv_ids.sort();
        let mut keys = Vec::with_capacity(conv_ids.len());
        for conv_id in conv_ids {
            let join_seq = inner
                .join_seqs
                .get(&(conv_id.clone(), user_id.to_owned()))
                .copied()
                .unwrap_or(0);
            // 兼容缺失密钥版本的旧内存会话。
            let versions = inner.keys.entry(conv_id.clone()).or_insert_with(|| {
                vec![KeyVersion {
                    epoch: 1,
                    until_seq: None,
                    key: auth::random_key().to_vec(),
                }]
            });
            for version in versions {
                if version.until_seq.is_none()
                    || version.until_seq.is_some_and(|until| until > join_seq)
                {
                    keys.push(SessionKey {
                        conv_id: conv_id.clone(),
                        epoch: version.epoch,
                        key: version.key.clone(),
                        is_current: version.until_seq.is_none(),
                    });
                }
            }
        }
        Ok(keys)
    }

    async fn add_object_ref(&self, object_key: &str, conv_id: &str) -> Result<(), ImError> {
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        inner
            .object_refs
            .insert((object_key.to_owned(), conv_id.to_owned()));
        Ok(())
    }

    async fn object_ref_allows(&self, object_key: &str, user_id: &str) -> Result<bool, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        Ok(inner.object_refs.iter().any(|(key, conv_id)| {
            key == object_key
                && inner
                    .members
                    .get(conv_id)
                    .is_some_and(|members| members.contains(user_id))
        }))
    }

    async fn ensure_object_key(&self, object_key: &str) -> Result<Vec<u8>, ImError> {
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        Ok(inner
            .object_keys
            .entry(object_key.to_owned())
            .or_insert_with(|| auth::random_key().to_vec())
            .clone())
    }

    async fn object_key(&self, object_key: &str) -> Result<Option<Vec<u8>>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        Ok(inner.object_keys.get(object_key).cloned())
    }

    async fn org_snapshot(&self) -> Result<OrgSnapshot, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        Ok(OrgSnapshot {
            units: inner.org_units.clone(),
            members: inner.org_members.clone(),
        })
    }

    async fn ensure_org(&self, snapshot: &OrgSnapshot) -> Result<(), ImError> {
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        for unit in &snapshot.units {
            if !inner
                .org_units
                .iter()
                .any(|existing| existing.unit_id == unit.unit_id)
            {
                inner.org_units.push(unit.clone());
            }
        }
        for member in &snapshot.members {
            if !inner.org_members.iter().any(|existing| {
                existing.unit_id == member.unit_id && existing.user_id == member.user_id
            }) {
                inner.org_members.push(member.clone());
            }
        }
        Ok(())
    }

    async fn unregister_route(&self, user_id: &str, device_id: &str) -> Result<(), ImError> {
        let mut inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        if let Some(devices) = inner.routes.get_mut(user_id) {
            devices.remove(device_id);
            if devices.is_empty() {
                inner.routes.remove(user_id);
            }
        }
        Ok(())
    }

    async fn route_targets(&self, user_id: &str) -> Result<Vec<RouteTarget>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        Ok(inner
            .routes
            .get(user_id)
            .map(|devices| devices.values().cloned().collect())
            .unwrap_or_default())
    }

    async fn conversation_members(&self, conv_id: &str) -> Result<Vec<String>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let mut members: Vec<String> = inner
            .members
            .get(conv_id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        members.sort();
        Ok(members)
    }

    async fn publish_push(&self, _node_id: &str, _frame: &Frame) -> Result<(), ImError> {
        // 内存后端只用于单节点测试，跨节点发布无意义。
        Ok(())
    }

    async fn subscribe_push(
        &self,
        _node_id: &str,
        _registry: Arc<ConnectionRegistry>,
    ) -> Result<(), ImError> {
        // 单节点无需订阅；挂起直到运行时取消任务。
        std::future::pending::<()>().await;
        Ok(())
    }

    async fn list_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let mut list: Vec<Conversation> = inner
            .messages
            .iter()
            .map(|(conv_id, messages)| {
                let max_seq = inner.seq.get(conv_id).copied().unwrap_or(0);
                let last_msg_at = messages.last().map(|m| m.timestamp).unwrap_or(0);
                let title = inner
                    .groups
                    .get(conv_id)
                    .map(|(title, _)| title.clone())
                    .unwrap_or_else(|| conv_id.clone());
                Conversation {
                    conv_id: conv_id.clone(),
                    conv_key: conv_id.clone(),
                    kind: if conv_id.starts_with("g_") {
                        ConversationKind::Group
                    } else {
                        ConversationKind::Single
                    },
                    title,
                    max_seq,
                    last_msg_at,
                    join_seq: 0,
                    unread: 0,
                }
            })
            .collect();
        list.sort_by_key(|conv| std::cmp::Reverse(conv.last_msg_at));
        Ok(list)
    }

    async fn list_messages(&self, conv_id: &str, limit: i64) -> Result<Vec<Message>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let take = limit.max(0) as usize;
        Ok(inner
            .messages
            .get(conv_id)
            .map(|messages| {
                messages
                    .iter()
                    .rev()
                    .take(take)
                    .rev()
                    .map(|m| Message {
                        msg_id: m.msg_id.clone(),
                        conv_id: m.conv_id.clone(),
                        seq: m.seq,
                        sender_id: m.sender_id.clone(),
                        client_msg_id: m.client_msg_id.clone(),
                        msg_type: m.msg_type,
                        content: m.content.clone(),
                        status: MessageStatus::from_i64(m.status as i64)
                            .unwrap_or(MessageStatus::Sent),
                        send_at: m.timestamp,
                        reply_to: (!m.reply_to_msg_id.is_empty())
                            .then(|| m.reply_to_msg_id.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn list_users(&self) -> Result<Vec<String>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let mut users = std::collections::BTreeSet::new();
        for members in inner.members.values() {
            users.extend(members.iter().cloned());
        }
        for routes in inner.routes.values() {
            users.extend(routes.keys().cloned());
        }
        Ok(users.into_iter().collect())
    }

    async fn list_conversations_for(&self, user_id: &str) -> Result<Vec<Conversation>, ImError> {
        let inner = self.inner.lock().map_err(|_| ImError::Storage)?;
        let mut list: Vec<Conversation> = inner
            .members
            .iter()
            .filter(|(_, members)| members.contains(user_id))
            .map(|(conv_id, _)| {
                let title = inner
                    .groups
                    .get(conv_id)
                    .map(|(title, _)| title.clone())
                    .unwrap_or_else(|| conv_id.clone());
                let max_seq = inner.seq.get(conv_id).copied().unwrap_or(0);
                let last_msg_at = inner
                    .messages
                    .get(conv_id)
                    .and_then(|messages| messages.last())
                    .map(|m| m.timestamp)
                    .unwrap_or(0);
                Conversation {
                    conv_id: conv_id.clone(),
                    conv_key: conv_id.clone(),
                    kind: if conv_id.starts_with("g_") {
                        ConversationKind::Group
                    } else {
                        ConversationKind::Single
                    },
                    title,
                    max_seq,
                    last_msg_at,
                    join_seq: 0,
                    unread: 0,
                }
            })
            .collect();
        list.sort_by_key(|conv| std::cmp::Reverse(conv.last_msg_at));
        Ok(list)
    }
}

pub fn ack_frame(msg_id: &str, conv_id: &str, seq: i64, at: i64) -> Frame {
    Frame {
        cmd: Cmd::MessageAck as i32,
        seq,
        msg_id: msg_id.to_owned(),
        conv_id: conv_id.to_owned(),
        timestamp: at,
        ..Default::default()
    }
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use im_protocol::frame_cmd;

    fn send_frame(sender: &str, client_msg_id: &str, conv: &str) -> Frame {
        Frame {
            cmd: Cmd::SendMessage as i32,
            msg_id: format!("msg-{client_msg_id}"),
            client_msg_id: client_msg_id.to_owned(),
            conv_id: conv.to_owned(),
            sender_id: sender.to_owned(),
            timestamp: 1000,
            payload: vec![1, 2, 3],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn sequence_is_session_scoped() {
        let store = InMemoryStore::default();
        let a = store
            .on_send_message(send_frame("teacher", "c1", "s_a_b"))
            .await
            .unwrap();
        let b = store
            .on_send_message(send_frame("teacher", "c2", "s_a_b"))
            .await
            .unwrap();
        let other = store
            .on_send_message(send_frame("teacher", "c3", "g_grade3"))
            .await
            .unwrap();
        assert_eq!(a.seq, 1);
        assert_eq!(b.seq, 2);
        assert_eq!(other.seq, 1);
    }

    #[tokio::test]
    async fn client_msg_id_is_idempotent() {
        let store = InMemoryStore::default();
        let first = store
            .on_send_message(send_frame("teacher", "c1", "s_a_b"))
            .await
            .unwrap();
        let retry = store
            .on_send_message(send_frame("teacher", "c1", "s_a_b"))
            .await
            .unwrap();
        assert_eq!(first.seq, retry.seq);
        assert_eq!(store.inner.lock().unwrap().messages["s_a_b"].len(), 1);
    }

    #[tokio::test]
    async fn pull_uses_exclusive_cursor() {
        let store = InMemoryStore::default();
        for i in 0..3 {
            store
                .on_send_message(send_frame("teacher", &format!("c{i}"), "s_a_b"))
                .await
                .unwrap();
        }
        let result = store
            .on_pull(Frame {
                cmd: Cmd::Pull as i32,
                conv_id: "s_a_b".into(),
                seq: 1,
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(frame_cmd(&result), Cmd::PullResult);
        assert_eq!(
            result.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![2, 3]
        );
    }

    #[tokio::test]
    async fn route_table_tracks_node_and_connection() {
        let store = InMemoryStore::default();
        store
            .register_route("teacher", "desktop-1", "node-a", "conn-1")
            .await
            .unwrap();
        store
            .register_route("teacher", "phone-1", "node-a", "conn-2")
            .await
            .unwrap();
        let mut targets = store.route_targets("teacher").await.unwrap();
        targets.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        assert_eq!(targets[0].conn_id, "conn-1");
        assert_eq!(targets[0].node_id, "node-a");

        store
            .unregister_route("teacher", "desktop-1")
            .await
            .unwrap();
        assert_eq!(store.route_targets("teacher").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn join_builds_conversation_members() {
        let store = InMemoryStore::default();
        for user in ["teacher", "student"] {
            store
                .on_join(Frame {
                    cmd: Cmd::Join as i32,
                    conv_id: "s_teacher_student".into(),
                    sender_id: user.into(),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        assert_eq!(
            store
                .conversation_members("s_teacher_student")
                .await
                .unwrap(),
            vec!["student".to_owned(), "teacher".to_owned()]
        );
    }

    #[tokio::test]
    async fn created_group_enforces_membership() {
        let store = InMemoryStore::default();
        let created = store
            .on_create_group(Frame {
                cmd: Cmd::CreateGroup as i32,
                sender_id: "teacher".into(),
                group_name: "三年级教研组".into(),
                member_ids: vec!["student".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(frame_cmd(&created), Cmd::CreateGroupAck);
        let conv_id = created.conv_id.clone();
        assert!(conv_id.starts_with("g_"));
        assert_eq!(created.member_ids.len(), 2);
        assert_eq!(
            store.conversation_members(&conv_id).await.unwrap(),
            vec!["student".to_owned(), "teacher".to_owned()]
        );
        let outsider = store
            .on_send_message(send_frame("outsider", "c1", &conv_id))
            .await
            .unwrap();
        assert_eq!(frame_cmd(&outsider), Cmd::Error);
        assert_eq!(outsider.error_code, ImError::Unauthorized.code());
        let member = store
            .on_send_message(send_frame("student", "c2", &conv_id))
            .await
            .unwrap();
        assert_eq!(frame_cmd(&member), Cmd::MessageAck);
        assert_eq!(member.seq, 1);

        let invited = store
            .on_invite_members(Frame {
                cmd: Cmd::InviteMembers as i32,
                conv_id: conv_id.clone(),
                sender_id: "teacher".into(),
                member_ids: vec!["parent".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(frame_cmd(&invited), Cmd::InviteMembersAck);
        assert!(invited.member_ids.contains(&"parent".to_owned()));

        let left = store
            .on_leave_group(Frame {
                cmd: Cmd::LeaveGroup as i32,
                conv_id: conv_id.clone(),
                sender_id: "student".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(frame_cmd(&left), Cmd::LeaveGroupAck);
        assert!(!store
            .conversation_members(&conv_id)
            .await
            .unwrap()
            .contains(&"student".to_owned()));
    }

    #[tokio::test]
    async fn keysync_requires_membership_and_login() {
        let store = InMemoryStore::default();
        store
            .ensure_user("alice", "Alice", "pw-alice", "teacher")
            .await
            .unwrap();
        store
            .ensure_user("bob", "Bob", "pw-bob", "student")
            .await
            .unwrap();
        store.verify_login("alice", "pw-alice").await.unwrap();
        assert_eq!(
            store.verify_login("alice", "bad").await.unwrap_err(),
            ImError::Unauthorized
        );

        let created = store
            .on_create_group(Frame {
                cmd: Cmd::CreateGroup as i32,
                sender_id: "alice".into(),
                group_name: "密钥组".into(),
                member_ids: vec!["bob".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        let conv_id = created.conv_id;

        let alice_keys = store.session_keys("alice").await.unwrap();
        let bob_keys = store.session_keys("bob").await.unwrap();
        assert_eq!(alice_keys.len(), 1);
        assert_eq!(alice_keys[0].conv_id, conv_id);
        assert_eq!(alice_keys[0].key, bob_keys[0].key);
        assert_eq!(alice_keys[0].key.len(), 32);
        assert!(store.session_keys("stranger").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn conversation_catalog_is_scoped_to_members() {
        let store = InMemoryStore::default();
        let created = store
            .on_create_group(Frame {
                cmd: Cmd::CreateGroup as i32,
                sender_id: "alice".into(),
                group_name: "邀请同步群".into(),
                member_ids: vec!["bob".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        let conv_id = created.conv_id;

        let alice_list = store.list_conversations_for("alice").await.unwrap();
        let bob_list = store.list_conversations_for("bob").await.unwrap();
        let stranger_list = store.list_conversations_for("stranger").await.unwrap();
        assert_eq!(alice_list.len(), 1);
        assert_eq!(alice_list[0].conv_id, conv_id);
        assert_eq!(alice_list[0].title, "邀请同步群");
        assert_eq!(bob_list.len(), 1);
        assert_eq!(bob_list[0].conv_id, conv_id);
        assert!(stranger_list.is_empty());
    }

    #[tokio::test]
    async fn join_seq_filters_history_and_membership_changes_rotate_keys() {
        let store = InMemoryStore::default();
        let created = store
            .on_create_group(Frame {
                cmd: Cmd::CreateGroup as i32,
                sender_id: "alice".into(),
                group_name: "轮换组".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let conv_id = created.conv_id;
        let epoch1 = store
            .session_keys("alice")
            .await
            .unwrap()
            .into_iter()
            .find(|entry| entry.conv_id == conv_id)
            .unwrap();
        assert_eq!(epoch1.epoch, 1);
        assert!(epoch1.is_current);

        let ack = store
            .on_send_message(Frame {
                cmd: Cmd::SendMessage as i32,
                conv_id: conv_id.clone(),
                sender_id: "alice".into(),
                client_msg_id: "c1".into(),
                payload: vec![1, 2],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(ack.seq, 1);

        store
            .on_invite_members(Frame {
                cmd: Cmd::InviteMembers as i32,
                conv_id: conv_id.clone(),
                sender_id: "alice".into(),
                member_ids: vec!["bob".into()],
                ..Default::default()
            })
            .await
            .unwrap();

        // 新成员 join_seq=1，看不到入群前历史，且只拿到 epoch=2 密钥。
        let pull = store
            .on_pull(Frame {
                cmd: Cmd::Pull as i32,
                conv_id: conv_id.clone(),
                sender_id: "bob".into(),
                seq: 0,
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(pull.messages.is_empty());
        let bob_keys = store.session_keys("bob").await.unwrap();
        assert_eq!(bob_keys.len(), 1);
        assert_eq!(bob_keys[0].epoch, 2);
        assert_ne!(bob_keys[0].key, epoch1.key);

        // 老成员保留 epoch=1 解历史，epoch=2 为当前加密密钥。
        let alice_keys = store.session_keys("alice").await.unwrap();
        assert_eq!(alice_keys.len(), 2);
        assert!(!alice_keys[0].is_current);
        assert!(alice_keys[1].is_current);
        assert_eq!(alice_keys[1].key, bob_keys[0].key);

        // 退出后轮换为 epoch=3；退出者不再有密钥。
        store
            .on_leave_group(Frame {
                cmd: Cmd::LeaveGroup as i32,
                conv_id: conv_id.clone(),
                sender_id: "bob".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(store.session_keys("bob").await.unwrap().is_empty());
        let alice_keys = store.session_keys("alice").await.unwrap();
        assert_eq!(alice_keys.last().unwrap().epoch, 3);
        assert!(alice_keys.last().unwrap().is_current);
    }

    #[tokio::test]
    async fn org_snapshot_is_idempotent() {
        let store = InMemoryStore::default();
        let snapshot = OrgSnapshot {
            units: vec![im_ports::OrgUnit {
                unit_id: "class_31".into(),
                name: "三年级一班".into(),
                parent_id: Some("grade_3".into()),
                kind: "class".into(),
            }],
            members: vec![im_ports::OrgMember {
                unit_id: "class_31".into(),
                user_id: "teacher_1".into(),
                display_name: "王老师".into(),
                role: "teacher".into(),
            }],
        };
        store.ensure_org(&snapshot).await.unwrap();
        store.ensure_org(&snapshot).await.unwrap();
        assert_eq!(store.org_snapshot().await.unwrap(), snapshot);
    }
}
