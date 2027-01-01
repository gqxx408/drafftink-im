//! 业务编排层：只依赖 im-ports / im-domain，零 FFI、零具体 adapter。
//!
//! 发送链路铁律（设计文档 §5.4）：先落库 → 再 ACK → 推送由组装层排在 ACK 之后。

use std::sync::Arc;

use chrono::Utc;
use im_domain::{group_conv_id, implied_receipts, single_conv_id, unread_count};
use im_ports::{
    AttachmentPayload, AttachmentRef, AttachmentView, Cipher, Conversation, ConversationCatalog,
    ConversationKind, FileCardPayload, ForwardPayload, ForwardView, GroupAdmin, GroupInfo, ImError,
    KeyStore, Message, MessageStatus, MessageStore, MessageView, OrgDirectory, OrgSnapshot,
    Receipt, ReceiptKind, Transport, UserId, VoicePayload, VoiceRef, WhiteboardCardPayload,
    MSG_TYPE_FILE_CARD, MSG_TYPE_WHITEBOARD_CARD,
};
use uuid::Uuid;

pub struct ImService<S, T: ?Sized, C>
where
    S: MessageStore,
    T: Transport,
    C: Cipher,
{
    store: Arc<S>,
    transport: Arc<T>,
    cipher: Arc<C>,
    me: UserId,
    group_admin: Option<Arc<dyn GroupAdmin>>,
    key_store: Option<Arc<dyn KeyStore>>,
    conversation_catalog: Option<Arc<dyn ConversationCatalog>>,
    org_directory: Option<Arc<dyn OrgDirectory>>,
    joined_convs: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl<S, T: ?Sized, C> ImService<S, T, C>
where
    S: MessageStore,
    T: Transport,
    C: Cipher,
{
    pub fn new(store: Arc<S>, transport: Arc<T>, cipher: Arc<C>, me: UserId) -> Self {
        Self {
            store,
            transport,
            cipher,
            me,
            group_admin: None,
            key_store: None,
            conversation_catalog: None,
            org_directory: None,
            joined_convs: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// 接入 WSS 群管理；未接入时 create_group 走本地离线演示兜底。
    pub fn with_group_admin(mut self, admin: Arc<dyn GroupAdmin>) -> Self {
        self.group_admin = Some(admin);
        self
    }

    /// 接入会话密钥仓：配置后按会话密钥加解密，未同步密钥的消息展示占位。
    pub fn with_key_store(mut self, key_store: Arc<dyn KeyStore>) -> Self {
        self.key_store = Some(key_store);
        self
    }

    /// 接入服务端会话目录：支持发现他人建群/单聊，并自动 join 与同步本地会话。
    pub fn with_conversation_catalog(mut self, catalog: Arc<dyn ConversationCatalog>) -> Self {
        self.conversation_catalog = Some(catalog);
        self
    }

    /// 接入组织架构目录（通讯录与按组织选人）。
    pub fn with_org_directory(mut self, directory: Arc<dyn OrgDirectory>) -> Self {
        self.org_directory = Some(directory);
        self
    }

    pub fn org_snapshot(&self) -> Result<OrgSnapshot, ImError> {
        match self.org_directory.as_ref() {
            Some(directory) => directory.org_snapshot(),
            None => Ok(OrgSnapshot::default()),
        }
    }

    /// 从服务端会话目录同步本账号可见会话：写本地库并按需 join，
    /// 使被邀请端无需重启即可发现新群并参与扇出。
    pub fn sync_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        let Some(catalog) = self.conversation_catalog.as_ref() else {
            return self.store.list_conversations();
        };
        let remote = catalog.list_server_conversations()?;
        for conv in &remote {
            self.upsert_conversation(conv)?;
            let mut joined = self.joined_convs.lock().map_err(|_| ImError::Storage)?;
            if joined.insert(conv.conv_id.clone()) {
                catalog.join(&conv.conv_id)?;
            }
        }
        self.store.list_conversations()
    }

    /// 配置了 KeyStore 时必须有会话密钥才加密；绝不静默回退全局密钥，
    /// 避免发出对端用其设备密钥无法解密的消息。离线演示（无 KeyStore）仍用全局密钥。
    fn encrypt_payload(&self, conv_id: &str, plain: &[u8]) -> Result<Vec<u8>, ImError> {
        match self.key_store.as_ref() {
            Some(store) => {
                let key = store.key_for(conv_id)?.ok_or(ImError::Crypto)?;
                self.cipher.encrypt_with_key(&key, plain)
            }
            None => self.cipher.encrypt(plain),
        }
    }

    pub fn me(&self) -> &str {
        &self.me
    }

    /// 建群：conv_id 由服务端生成时以服务端为准，避免跨端冲突。
    pub fn create_group(&self, title: &str, member_ids: &[UserId]) -> Result<GroupInfo, ImError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(ImError::invalid_argument("title"));
        }
        let mut members = std::collections::BTreeSet::new();
        for id in member_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() && trimmed != self.me {
                members.insert(trimmed.to_owned());
            }
        }
        let candidates: Vec<UserId> = members.into_iter().collect();
        let info = match self.group_admin.as_ref() {
            Some(admin) => admin.create_group(title, &candidates)?,
            None => {
                let mut all = vec![self.me.clone()];
                all.extend(candidates);
                all.sort();
                GroupInfo {
                    conv_id: group_conv_id(&Uuid::new_v4().simple().to_string())?,
                    title: title.to_owned(),
                    owner_id: self.me.clone(),
                    members: all,
                }
            }
        };
        let group_id = info
            .conv_id
            .strip_prefix("g_")
            .unwrap_or(info.conv_id.as_str());
        self.ensure_group_conversation(group_id, &info.title)?;
        self.store
            .replace_conversation_members(&info.conv_id, &info.members)?;
        Ok(info)
    }

    pub fn invite_members(
        &self,
        conv_id: &str,
        member_ids: &[UserId],
    ) -> Result<Vec<UserId>, ImError> {
        let members = match self.group_admin.as_ref() {
            Some(admin) => admin.invite_members(conv_id, member_ids)?,
            None => {
                let mut all: std::collections::BTreeSet<UserId> = self
                    .store
                    .conversation_members(conv_id)?
                    .into_iter()
                    .collect();
                for id in member_ids {
                    let trimmed = id.trim();
                    if !trimmed.is_empty() {
                        all.insert(trimmed.to_owned());
                    }
                }
                all.into_iter().collect()
            }
        };
        self.store.replace_conversation_members(conv_id, &members)?;
        Ok(members)
    }

    pub fn leave_group(&self, conv_id: &str) -> Result<(), ImError> {
        if let Some(admin) = self.group_admin.as_ref() {
            admin.leave_group(conv_id)?;
        }
        let members: Vec<UserId> = self
            .store
            .conversation_members(conv_id)?
            .into_iter()
            .filter(|id| id != &self.me)
            .collect();
        self.store.replace_conversation_members(conv_id, &members)
    }

    pub fn group_members(&self, conv_id: &str) -> Result<Vec<UserId>, ImError> {
        self.store.conversation_members(conv_id)
    }

    pub fn list_users(&self) -> Result<Vec<UserId>, ImError> {
        match self.group_admin.as_ref() {
            Some(admin) => admin.list_users(),
            None => self.store.list_known_users(),
        }
    }

    pub fn ensure_single_conversation(
        &self,
        peer_id: &str,
        title: &str,
    ) -> Result<Conversation, ImError> {
        let conv_id = single_conv_id(&self.me, peer_id)?;
        self.ensure_conversation(&conv_id, &conv_id, ConversationKind::Single, title)
    }

    pub fn ensure_group_conversation(
        &self,
        group_id: &str,
        title: &str,
    ) -> Result<Conversation, ImError> {
        let conv_id = group_conv_id(group_id)?;
        self.ensure_conversation(&conv_id, &conv_id, ConversationKind::Group, title)
    }

    fn ensure_conversation(
        &self,
        conv_id: &str,
        conv_key: &str,
        kind: ConversationKind,
        title: &str,
    ) -> Result<Conversation, ImError> {
        let conv = Conversation {
            conv_id: conv_id.to_owned(),
            conv_key: conv_key.to_owned(),
            kind,
            title: title.to_owned(),
            max_seq: 0,
            last_msg_at: Utc::now().timestamp_millis(),
            join_seq: 0,
            unread: 0,
        };
        self.upsert_conversation(&conv)
    }

    /// 以服务端权威元数据写入本地会话，保留 max_seq / last_msg_at / join_seq。
    fn upsert_conversation(&self, conv: &Conversation) -> Result<Conversation, ImError> {
        self.store.ensure_conversation(conv)?;
        self.store
            .get_conversation(&conv.conv_id)?
            .ok_or(ImError::NotFound)
    }

    pub fn list_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        self.store.list_conversations()
    }

    /// 发送一条文本消息。返回时已完成 ACK，组装层随后 emit 事件。
    pub fn send_text(&self, conv_id: &str, text: &str) -> Result<MessageView, ImError> {
        self.send_reply(conv_id, text, None)
    }

    /// 发送一条带回复引用的文本消息；reply_to 为被引用的 msg_id。
    pub fn send_reply(
        &self,
        conv_id: &str,
        text: &str,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if text.trim().is_empty() {
            return Err(ImError::invalid_argument("text"));
        }
        self.send_encrypted(conv_id, 1, text.as_bytes().to_vec(), reply_to)
    }

    /// 发送图片(msg_type=2)或文件(msg_type=3)。载荷 JSON 加密后才落库/传输。
    pub fn send_attachment(
        &self,
        conv_id: &str,
        msg_type: i32,
        name: &str,
        mime: &str,
        data_url: &str,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if !matches!(msg_type, 2 | 3) {
            return Err(ImError::invalid_argument("msgType"));
        }
        if name.trim().is_empty() || data_url.is_empty() {
            return Err(ImError::invalid_argument("attachment"));
        }
        // 防止超大 Data URL 把 SQLite 与 WSS 打满；8 MiB 足够课堂图片/文档。
        if data_url.len() > 8 * 1024 * 1024 {
            return Err(ImError::invalid_argument("attachment"));
        }
        let size = ((data_url.len() as f64) * 3.0 / 4.0) as i64;
        let payload = AttachmentPayload {
            name: name.to_owned(),
            mime: mime.to_owned(),
            size,
            data_url: Some(data_url.to_owned()),
            object_key: None,
        };
        let json = serde_json::to_vec(&payload).map_err(|_| ImError::Storage)?;
        self.send_encrypted(conv_id, msg_type, json, reply_to)
    }

    /// 对象存储版：消息载荷只保留 key，密文由调用方先上传到对象存储。
    pub fn send_attachment_ref(
        &self,
        conv_id: &str,
        attachment: &AttachmentRef,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if !matches!(attachment.msg_type, 2 | 3) {
            return Err(ImError::invalid_argument("msgType"));
        }
        if attachment.name.trim().is_empty()
            || attachment.object_key.is_empty()
            || attachment.size < 0
        {
            return Err(ImError::invalid_argument("attachment"));
        }
        let payload = AttachmentPayload {
            name: attachment.name.clone(),
            mime: attachment.mime.clone(),
            size: attachment.size,
            data_url: None,
            object_key: Some(attachment.object_key.clone()),
        };
        let json = serde_json::to_vec(&payload).map_err(|_| ImError::Storage)?;
        self.send_encrypted(conv_id, attachment.msg_type, json, reply_to)
    }

    /// 文件卡（msgType=8）：载荷只含网盘 FileRef 与能力卡券 ID，不含文件字节。
    pub fn send_file_card(
        &self,
        conv_id: &str,
        card: &FileCardPayload,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if card.title.trim().is_empty()
            || card.capability_jti.is_empty()
            || !card.file.is_well_formed()
        {
            return Err(ImError::invalid_argument("fileCard"));
        }
        let json = serde_json::to_vec(card).map_err(|_| ImError::Storage)?;
        self.send_encrypted(conv_id, MSG_TYPE_FILE_CARD, json, reply_to)
    }

    /// 白板快照卡（msgType=9）：载荷为 `.drn` 快照的网盘 FileRef + 文档哈希 + 能力卡券 ID，
    /// 不传文件字节；点击经深链在 drn 中打开只读快照（默认分享快照而非实时协作）。
    pub fn send_whiteboard_card(
        &self,
        conv_id: &str,
        card: &WhiteboardCardPayload,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if !card.is_well_formed() {
            return Err(ImError::invalid_argument("whiteboardCard"));
        }
        let json = serde_json::to_vec(card).map_err(|_| ImError::Storage)?;
        self.send_encrypted(conv_id, MSG_TYPE_WHITEBOARD_CARD, json, reply_to)
    }

    /// 转发消息：单条 msgType=4，合并转发 msgType=5；载荷只含展示快照。
    pub fn send_forward(
        &self,
        conv_id: &str,
        payload: &ForwardPayload,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if payload.items.is_empty() {
            return Err(ImError::invalid_argument("forward"));
        }
        let msg_type = if payload.items.len() == 1 { 4 } else { 5 };
        let json = serde_json::to_vec(payload).map_err(|_| ImError::Storage)?;
        self.send_encrypted(conv_id, msg_type, json, reply_to)
    }

    /// 语音消息：音频密文已上传对象存储，消息只存引用。
    pub fn send_voice_ref(
        &self,
        conv_id: &str,
        voice: &VoiceRef,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        if voice.object_key.is_empty() || voice.duration_ms < 0 || voice.size < 0 {
            return Err(ImError::invalid_argument("voice"));
        }
        let payload = VoicePayload {
            duration_ms: voice.duration_ms,
            mime: voice.mime.clone(),
            size: voice.size,
            object_key: voice.object_key.clone(),
        };
        let json = serde_json::to_vec(&payload).map_err(|_| ImError::Storage)?;
        self.send_encrypted(conv_id, 6, json, reply_to)
    }

    /// 撤回：发送 tombstone 消息（msgType=7），reply_to 指向被撤回消息。
    /// 前端按 tombstone 派生撤回状态，不改既有消息行，避免破坏序号与回执。
    pub fn recall_message(
        &self,
        conv_id: &str,
        target_msg_id: &str,
    ) -> Result<MessageView, ImError> {
        let target = self
            .store
            .get_message(target_msg_id)?
            .ok_or(ImError::NotFound)?;
        if target.conv_id != conv_id || target.sender_id != self.me {
            return Err(ImError::invalid_argument("recall"));
        }
        let already = self
            .store
            .list_messages(conv_id, 0, 500)?
            .iter()
            .any(|msg| msg.msg_type == 7 && msg.reply_to.as_deref() == Some(target_msg_id));
        if already {
            return Err(ImError::Conflict);
        }
        self.send_encrypted(conv_id, 7, b"recalled".to_vec(), Some(target_msg_id))
    }

    fn send_encrypted(
        &self,
        conv_id: &str,
        msg_type: i32,
        plain: Vec<u8>,
        reply_to: Option<&str>,
    ) -> Result<MessageView, ImError> {
        // 确认会话存在，避免向孤立会话写消息。
        self.store
            .get_conversation(conv_id)?
            .ok_or(ImError::NotFound)?;

        let now = Utc::now().timestamp_millis();
        let msg_id = Uuid::new_v4().to_string();
        let client_msg_id = Uuid::new_v4().to_string();
        let content = self.encrypt_payload(conv_id, &plain)?;
        let msg = Message {
            msg_id: msg_id.clone(),
            conv_id: conv_id.to_owned(),
            seq: 0,
            sender_id: self.me.clone(),
            client_msg_id,
            msg_type,
            content,
            status: MessageStatus::Sending,
            send_at: now,
            reply_to: reply_to.map(str::to_owned),
        };

        // 1) 先落库（含幂等键），失败时不进入网络。
        self.store.insert_message(&msg)?;
        self.store.add_receipt(&Receipt {
            msg_id: msg_id.clone(),
            conv_id: conv_id.to_owned(),
            user_id: self.me.clone(),
            kind: ReceiptKind::Delivered,
            at: now,
        })?;

        // 2) 再 ACK；传输失败只把本地状态标 failed，不丢消息。
        let ack = match self.transport.send_message(&msg) {
            Ok(ack) => ack,
            Err(err) => {
                self.store.mark_failed(&msg_id)?;
                return Err(err);
            }
        };
        let acked = self.store.ack_message(&msg_id, ack.seq, ack.at)?;
        self.refresh_unread(conv_id)?;

        // 3) 返回给组装层 emit，推送不改变消息本身。
        self.to_view(&acked)
    }

    /// 按设备位点拉取增量消息；idempotent，重复拉取不会产生新消息。
    pub fn sync(&self, conv_id: &str, limit: i64) -> Result<Vec<MessageView>, ImError> {
        let mut cursor = self.store.get_cursor(conv_id)?;
        let incoming = self.transport.pull(conv_id, cursor, limit)?;
        let mut fresh = Vec::with_capacity(incoming.len());

        for msg in &incoming {
            self.store.insert_message(msg)?;
            self.store.advance_max_seq(conv_id, msg.seq, msg.send_at)?;
            self.store.add_receipt(&Receipt {
                msg_id: msg.msg_id.clone(),
                conv_id: conv_id.to_owned(),
                user_id: self.me.clone(),
                kind: ReceiptKind::Delivered,
                at: Utc::now().timestamp_millis(),
            })?;
            if msg.seq > cursor {
                cursor = msg.seq;
            }
            fresh.push(self.to_view(msg)?);
        }

        self.store.set_cursor(conv_id, cursor)?;
        self.refresh_unread(conv_id)?;
        Ok(fresh)
    }

    pub fn list_messages(&self, conv_id: &str, limit: i64) -> Result<Vec<MessageView>, ImError> {
        let messages = self.store.list_messages(conv_id, 0, limit)?;
        messages.iter().map(|m| self.to_view(m)).collect()
    }

    /// 已读位点挂用户：手机读了，PC 也算已读。
    pub fn mark_read(&self, conv_id: &str) -> Result<(), ImError> {
        let conv = self
            .store
            .get_conversation(conv_id)?
            .ok_or(ImError::NotFound)?;
        let now = Utc::now().timestamp_millis();
        self.store.set_read_seq(conv_id, conv.max_seq)?;
        self.refresh_unread(conv_id)?;

        let messages = self.store.list_messages(conv_id, 0, 10_000)?;
        let mut last_foreign: Option<Message> = None;
        for msg in messages {
            if msg.seq > 0 && msg.sender_id != self.me {
                for kind in implied_receipts(ReceiptKind::Read) {
                    self.store.add_receipt(&Receipt {
                        msg_id: msg.msg_id.clone(),
                        conv_id: conv_id.to_owned(),
                        user_id: self.me.clone(),
                        kind: *kind,
                        at: now,
                    })?;
                }
                last_foreign = Some(msg);
            }
        }
        if let Some(msg) = last_foreign {
            self.transport.send_receipt(
                conv_id,
                &msg.msg_id,
                &self.me,
                ReceiptKind::Read,
                conv.max_seq,
            )?;
        }
        Ok(())
    }

    pub fn confirm_message(&self, conv_id: &str, msg_id: &str) -> Result<(), ImError> {
        let msg = self.store.get_message(msg_id)?.ok_or(ImError::NotFound)?;
        if msg.conv_id != conv_id || msg.seq <= 0 {
            return Err(ImError::invalid_argument("message"));
        }
        let now = Utc::now().timestamp_millis();
        for kind in implied_receipts(ReceiptKind::Confirmed) {
            self.store.add_receipt(&Receipt {
                msg_id: msg_id.to_owned(),
                conv_id: conv_id.to_owned(),
                user_id: self.me.clone(),
                kind: *kind,
                at: now,
            })?;
        }
        self.transport
            .send_receipt(conv_id, msg_id, &self.me, ReceiptKind::Confirmed, msg.seq)
    }

    /// 应用服务端推送来的远端回执；补齐弱回执后返回更新后的消息视图。
    pub fn apply_receipt(
        &self,
        conv_id: &str,
        msg_id: &str,
        user_id: &str,
        kind: ReceiptKind,
        at: i64,
    ) -> Result<MessageView, ImError> {
        let msg = self.store.get_message(msg_id)?.ok_or(ImError::NotFound)?;
        if msg.conv_id != conv_id {
            return Err(ImError::invalid_argument("message"));
        }
        for implied in implied_receipts(kind) {
            self.store.add_receipt(&Receipt {
                msg_id: msg_id.to_owned(),
                conv_id: conv_id.to_owned(),
                user_id: user_id.to_owned(),
                kind: *implied,
                at,
            })?;
        }
        self.to_view(&msg)
    }

    fn refresh_unread(&self, conv_id: &str) -> Result<(), ImError> {
        let conv = self
            .store
            .get_conversation(conv_id)?
            .ok_or(ImError::NotFound)?;
        let read_seq = self.store.get_read_seq(conv_id)?;
        let unread = unread_count(read_seq, conv.max_seq, conv.join_seq);
        self.store.set_unread(conv_id, unread)
    }

    /// 解密链：会话密钥优先，失败回退全局密钥（兼容旧本地数据）。
    /// `None` 表示配置了密钥仓但会话密钥尚未同步：展示占位，避免 sync 卡死。
    fn decrypt_message(&self, msg: &Message) -> Result<Option<Vec<u8>>, ImError> {
        // 按 epoch 从新到旧尝试全部已知会话密钥版本（兼容成员变更后的在途旧密钥消息）。
        if let Some(store) = self.key_store.as_ref() {
            let versions = store.keys_for(&msg.conv_id)?;
            for key in &versions {
                if let Ok(plain) = self.cipher.decrypt_with_key(key, &msg.content) {
                    return Ok(Some(plain));
                }
            }
            if versions.is_empty() {
                // 会话密钥尚未同步：仅回退全局密钥以兼容旧本地密文，否则返回占位。
                if let Ok(plain) = self.cipher.decrypt(&msg.content) {
                    return Ok(Some(plain));
                }
                return Ok(None);
            }
            return Err(ImError::Crypto);
        }
        self.cipher.decrypt(&msg.content).map(Some)
    }

    fn to_view(&self, msg: &Message) -> Result<MessageView, ImError> {
        let plain = match self.decrypt_message(msg)? {
            Some(plain) => plain,
            None => {
                // 占位：密钥未同步。密文保留在本地，KeySync 后重新 list 即可解密。
                let receipts = self
                    .store
                    .list_receipts(&msg.conv_id)?
                    .into_iter()
                    .filter(|r| r.msg_id == msg.msg_id)
                    .collect();
                return Ok(MessageView {
                    msg_id: msg.msg_id.clone(),
                    conv_id: msg.conv_id.clone(),
                    seq: msg.seq,
                    sender_id: msg.sender_id.clone(),
                    client_msg_id: msg.client_msg_id.clone(),
                    msg_type: msg.msg_type,
                    content_text: "[尚未获取会话密钥，暂无法显示]".to_owned(),
                    status: msg.status,
                    send_at: msg.send_at,
                    reply_to: msg.reply_to.clone(),
                    attachment: None,
                    forward: None,
                    voice: None,
                    file_card: None,
                    whiteboard_card: None,
                    receipts,
                    undecryptable: true,
                });
            }
        };
        let (content_text, attachment, forward, voice, file_card, whiteboard_card) =
            match msg.msg_type {
                2 | 3 => {
                    let payload: AttachmentPayload = serde_json::from_slice(&plain)
                        .map_err(|_| ImError::invalid_argument("attachment"))?;
                    let label = if msg.msg_type == 2 {
                        "[图片]"
                    } else {
                        "[文件]"
                    };
                    (
                        format!("{} {}", label, payload.name),
                        Some(AttachmentView {
                            name: payload.name,
                            mime: payload.mime,
                            size: payload.size,
                            data_url: payload.data_url,
                            object_key: payload.object_key,
                        }),
                        None,
                        None,
                        None,
                        None,
                    )
                }
                MSG_TYPE_FILE_CARD => {
                    let payload: FileCardPayload = serde_json::from_slice(&plain)
                        .map_err(|_| ImError::invalid_argument("fileCard"))?;
                    (
                        format!("[文件] {}", payload.title),
                        None,
                        None,
                        None,
                        Some(payload),
                        None,
                    )
                }
                MSG_TYPE_WHITEBOARD_CARD => {
                    let payload: WhiteboardCardPayload = serde_json::from_slice(&plain)
                        .map_err(|_| ImError::invalid_argument("whiteboardCard"))?;
                    (
                        format!("[白板] {}", payload.title),
                        None,
                        None,
                        None,
                        None,
                        Some(payload),
                    )
                }
                4 | 5 => {
                    let payload: ForwardPayload = serde_json::from_slice(&plain)
                        .map_err(|_| ImError::invalid_argument("forward"))?;
                    let count = payload.items.len();
                    let text = format!("[{}]（{} 条）", payload.title, count);
                    (
                        text,
                        None,
                        Some(ForwardView {
                            title: payload.title,
                            items: payload.items,
                        }),
                        None,
                        None,
                        None,
                    )
                }
                6 => {
                    let payload: VoicePayload = serde_json::from_slice(&plain)
                        .map_err(|_| ImError::invalid_argument("voice"))?;
                    let seconds = payload.duration_ms / 1000;
                    (
                        format!("[语音] {} 秒", seconds),
                        None,
                        None,
                        Some(payload),
                        None,
                        None,
                    )
                }
                7 => ("[消息已撤回]".to_owned(), None, None, None, None, None),
                _ => (
                    String::from_utf8_lossy(&plain).into_owned(),
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
            };
        let receipts = self
            .store
            .list_receipts(&msg.conv_id)?
            .into_iter()
            .filter(|r| r.msg_id == msg.msg_id)
            .collect();

        Ok(MessageView {
            msg_id: msg.msg_id.clone(),
            conv_id: msg.conv_id.clone(),
            seq: msg.seq,
            sender_id: msg.sender_id.clone(),
            client_msg_id: msg.client_msg_id.clone(),
            msg_type: msg.msg_type,
            content_text,
            status: msg.status,
            send_at: msg.send_at,
            reply_to: msg.reply_to.clone(),
            attachment,
            forward,
            voice,
            file_card,
            whiteboard_card,
            receipts,
            undecryptable: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use im_crypto::Aes256GcmCipher;
    use im_ports::ForwardItem;
    use im_storage_sqlite::SqliteMessageStore;
    use im_transport::LoopbackTransport;

    type TestService = ImService<SqliteMessageStore, LoopbackTransport, Aes256GcmCipher>;

    type MemoryKeyVersions = std::collections::HashMap<String, Vec<(i64, Vec<u8>, bool)>>;

    #[derive(Default)]
    struct MemoryKeyStore {
        keys: std::sync::Mutex<MemoryKeyVersions>,
    }

    impl KeyStore for MemoryKeyStore {
        fn key_for(&self, conv_id: &str) -> Result<Option<Vec<u8>>, ImError> {
            let guard = self.keys.lock().map_err(|_| ImError::Storage)?;
            let versions = guard.get(conv_id).cloned().unwrap_or_default();
            Ok(versions
                .into_iter()
                .find(|(_, _, current)| *current)
                .or_else(|| {
                    let mut sorted = guard.get(conv_id).cloned().unwrap_or_default();
                    sorted.sort_by_key(|(epoch, _, _)| std::cmp::Reverse(*epoch));
                    sorted.into_iter().next()
                })
                .map(|(_, key, _)| key))
        }

        fn keys_for(&self, conv_id: &str) -> Result<Vec<Vec<u8>>, ImError> {
            let guard = self.keys.lock().map_err(|_| ImError::Storage)?;
            let mut versions = guard.get(conv_id).cloned().unwrap_or_default();
            versions.sort_by_key(|(epoch, _, _)| std::cmp::Reverse(*epoch));
            Ok(versions.into_iter().map(|(_, key, _)| key).collect())
        }

        fn set_key(
            &self,
            conv_id: &str,
            epoch: i64,
            key: &[u8],
            is_current: bool,
        ) -> Result<(), ImError> {
            let mut guard = self.keys.lock().map_err(|_| ImError::Storage)?;
            let versions = guard.entry(conv_id.to_owned()).or_default();
            if is_current {
                for entry in versions.iter_mut() {
                    entry.2 = false;
                }
            }
            if let Some(entry) = versions.iter_mut().find(|(e, _, _)| *e == epoch) {
                entry.1 = key.to_vec();
                entry.2 = is_current;
            } else {
                versions.push((epoch, key.to_vec(), is_current));
            }
            Ok(())
        }
    }

    fn service() -> (TestService, Arc<LoopbackTransport>) {
        let cipher = Arc::new(Aes256GcmCipher::new(Aes256GcmCipher::generate_key()));
        let store = Arc::new(SqliteMessageStore::open(":memory:").unwrap());
        let transport = Arc::new(LoopbackTransport::new(cipher.clone()));
        let svc = ImService::new(store, transport.clone(), cipher, "teacher_1".into());
        (svc, transport)
    }

    #[test]
    fn send_text_persists_then_acks() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();

        let view = svc.send_text(&conv.conv_id, "明天 17:00 前提交").unwrap();
        assert_eq!(view.seq, 1);
        assert_eq!(view.status, MessageStatus::Sent);
        assert_eq!(view.content_text, "明天 17:00 前提交");
        assert_eq!(view.receipts.len(), 1);

        let persisted = svc.list_messages(&conv.conv_id, 10).unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].msg_id, view.msg_id);
    }

    #[test]
    fn file_card_round_trip_carries_reference_not_bytes() {
        use im_ports::{CrossProductFileRef, MSG_TYPE_FILE_CARD};

        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();
        let card = FileCardPayload {
            title: "期末试卷".into(),
            file: CrossProductFileRef {
                file_id: "file-1".into(),
                object_key: "d/school-1/ab/cd/abcdef".into(),
                content_hash: "a".repeat(64),
                size_bytes: 1024,
                mime: "application/pdf".into(),
                version_id: None,
                capability_jti: None,
            },
            capability_jti: "jti-1".into(),
        };

        let view = svc.send_file_card(&conv.conv_id, &card, None).unwrap();
        assert_eq!(view.msg_type, MSG_TYPE_FILE_CARD);
        assert_eq!(view.content_text, "[文件] 期末试卷");
        let saved = svc.list_messages(&conv.conv_id, 10).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].msg_type, MSG_TYPE_FILE_CARD);
        assert_eq!(view.file_card.unwrap().file.file_id, "file-1");
    }

    #[test]
    fn whiteboard_card_round_trip_carries_snapshot_reference_only() {
        use im_ports::CrossProductFileRef;

        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();
        let card = WhiteboardCardPayload {
            title: "一次函数板书".into(),
            doc_hash: "c".repeat(64),
            node_id: Some("node-1".into()),
            file: CrossProductFileRef {
                file_id: "file-9".into(),
                object_key: "d/school-1/ab/cd/board.drn".into(),
                content_hash: "d".repeat(64),
                size_bytes: 4096,
                mime: "application/x-drn".into(),
                version_id: None,
                capability_jti: None,
            },
            capability_jti: "jti-9".into(),
        };
        let view = svc
            .send_whiteboard_card(&conv.conv_id, &card, None)
            .unwrap();
        assert_eq!(view.msg_type, MSG_TYPE_WHITEBOARD_CARD);
        assert_eq!(view.content_text, "[白板] 一次函数板书");
        let got = view.whiteboard_card.unwrap();
        assert_eq!(got.doc_hash, "c".repeat(64));
        assert_eq!(got.file.file_id, "file-9");
        assert_eq!(got.capability_jti, "jti-9");

        // 重新读出（解密 → to_view）仍还原同一张白板快照卡。
        let saved = svc.list_messages(&conv.conv_id, 10).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].msg_type, MSG_TYPE_WHITEBOARD_CARD);
        assert_eq!(saved[0].whiteboard_card.as_ref(), Some(&card));

        // 非法卡（doc_hash 非 sha256）拒绝发送。
        let mut bad = card;
        bad.doc_hash = "bad".into();
        assert!(svc.send_whiteboard_card(&conv.conv_id, &bad, None).is_err());
    }

    #[test]
    fn sync_is_cursor_based_and_idempotent() {
        let (svc, transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();

        transport
            .inject_text(&conv.conv_id, "student_9", "老师好")
            .unwrap();
        let fresh = svc.sync(&conv.conv_id, 50).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].content_text, "老师好");
        assert!(svc.sync(&conv.conv_id, 50).unwrap().is_empty());

        let updated = svc
            .list_conversations()
            .unwrap()
            .into_iter()
            .find(|c| c.conv_id == conv.conv_id)
            .unwrap();
        assert_eq!(updated.max_seq, 1);
        assert_eq!(updated.unread, 1);
    }

    #[test]
    fn mark_read_and_confirm_close_the_loop() {
        let (svc, transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();
        transport
            .inject_text(&conv.conv_id, "student_9", "收到")
            .unwrap();
        let fresh = svc.sync(&conv.conv_id, 50).unwrap();
        let msg_id = fresh[0].msg_id.clone();

        svc.mark_read(&conv.conv_id).unwrap();
        let after_read = svc.list_messages(&conv.conv_id, 10).unwrap();
        assert!(after_read[0]
            .receipts
            .iter()
            .any(|r| r.kind == ReceiptKind::Read));
        assert_eq!(svc.list_conversations().unwrap()[0].unread, 0);

        svc.confirm_message(&conv.conv_id, &msg_id).unwrap();
        let after_confirm = svc.list_messages(&conv.conv_id, 10).unwrap();
        assert!(after_confirm[0]
            .receipts
            .iter()
            .any(|r| r.kind == ReceiptKind::Confirmed));
    }

    #[test]
    fn remote_receipt_from_push_is_applied_locally() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();
        let view = svc.send_text(&conv.conv_id, "通知").unwrap();
        assert!(
            view.receipts.is_empty()
                || view
                    .receipts
                    .iter()
                    .all(|r| r.kind != ReceiptKind::Confirmed)
        );

        let updated = svc
            .apply_receipt(
                &conv.conv_id,
                &view.msg_id,
                "student_9",
                ReceiptKind::Confirmed,
                999,
            )
            .unwrap();
        assert!(updated
            .receipts
            .iter()
            .any(|r| r.kind == ReceiptKind::Confirmed && r.user_id == "student_9"));
    }

    #[test]
    fn reply_to_survives_local_send_and_list() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_reply", "学生 回复")
            .unwrap();
        let first = svc.send_text(&conv.conv_id, "作业什么时候交？").unwrap();

        let reply = svc
            .send_reply(&conv.conv_id, "明天交", Some(&first.msg_id))
            .unwrap();
        assert_eq!(reply.reply_to.as_deref(), Some(first.msg_id.as_str()));

        let list = svc.list_messages(&conv.conv_id, 10).unwrap();
        let stored = list.iter().find(|m| m.msg_id == reply.msg_id).unwrap();
        assert_eq!(stored.reply_to.as_deref(), Some(first.msg_id.as_str()));
    }

    #[test]
    fn attachment_round_trip_is_encrypted_and_summarized() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_file", "学生 文件")
            .unwrap();
        let view = svc
            .send_attachment(
                &conv.conv_id,
                3,
                "作业.docx",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "data:application/octet-stream;base64,aGVsbG8=",
                None,
            )
            .unwrap();

        assert_eq!(view.msg_type, 3);
        assert_eq!(view.content_text, "[文件] 作业.docx");
        let attachment = view.attachment.as_ref().unwrap();
        assert_eq!(attachment.name, "作业.docx");
        assert!(attachment.size > 0);

        let list = svc.list_messages(&conv.conv_id, 10).unwrap();
        let stored = list.iter().find(|m| m.msg_id == view.msg_id).unwrap();
        assert_eq!(stored.msg_type, 3);
        assert_eq!(stored.content_text, "[文件] 作业.docx");
    }

    #[test]
    fn attachment_ref_stores_key_instead_of_bytes() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_object", "学生 对象存储")
            .unwrap();
        let reference = AttachmentRef {
            msg_type: 2,
            name: "课堂.png".into(),
            mime: "image/png".into(),
            size: 2048,
            object_key: "attachments/test.bin".into(),
        };
        let view = svc
            .send_attachment_ref(&conv.conv_id, &reference, None)
            .unwrap();

        assert_eq!(view.content_text, "[图片] 课堂.png");
        let attachment = view.attachment.as_ref().unwrap();
        assert_eq!(
            attachment.object_key.as_deref(),
            Some("attachments/test.bin")
        );
        assert_eq!(attachment.data_url, None);
        assert_eq!(attachment.size, 2048);
    }

    #[test]
    fn forward_voice_and_recall_round_trip() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_forward", "学生 转发")
            .unwrap();
        let original = svc.send_text(&conv.conv_id, "原文").unwrap();

        let item = ForwardItem {
            sender_id: original.sender_id.clone(),
            send_at: original.send_at,
            msg_type: 1,
            content_text: original.content_text.clone(),
            attachment: None,
        };
        let forwarded = svc
            .send_forward(
                &conv.conv_id,
                &ForwardPayload {
                    title: "合并转发".into(),
                    items: vec![item],
                    source_msg_id: None,
                },
                None,
            )
            .unwrap();
        assert_eq!(forwarded.msg_type, 4);
        assert_eq!(forwarded.forward.as_ref().unwrap().items.len(), 1);

        let voice = svc
            .send_voice_ref(
                &conv.conv_id,
                &VoiceRef {
                    duration_ms: 3200,
                    mime: "audio/webm".into(),
                    size: 1024,
                    object_key: "voices/test.bin".into(),
                },
                None,
            )
            .unwrap();
        assert_eq!(voice.msg_type, 6);
        assert_eq!(voice.voice.as_ref().unwrap().duration_ms, 3200);

        let recalled = svc.recall_message(&conv.conv_id, &original.msg_id).unwrap();
        assert_eq!(recalled.msg_type, 7);
        assert_eq!(recalled.reply_to.as_deref(), Some(original.msg_id.as_str()));
        assert!(svc.recall_message(&conv.conv_id, &original.msg_id).is_err());
    }

    #[test]
    fn empty_text_is_rejected_without_writing() {
        let (svc, _transport) = service();
        let conv = svc
            .ensure_single_conversation("student_9", "学生 9")
            .unwrap();
        assert_eq!(
            svc.send_text(&conv.conv_id, "   ").unwrap_err(),
            ImError::InvalidArgument
        );
        assert!(svc.list_messages(&conv.conv_id, 10).unwrap().is_empty());
    }

    #[test]
    fn create_group_persists_members_and_supports_invite() {
        let (svc, _transport) = service();
        let info = svc
            .create_group("三年级教研组", &["student_9".into(), "teacher_1".into()])
            .unwrap();
        assert!(info.conv_id.starts_with("g_"));
        assert_eq!(info.title, "三年级教研组");
        assert_eq!(info.owner_id, "teacher_1");
        assert_eq!(info.members, vec!["student_9", "teacher_1"]);
        assert_eq!(svc.group_members(&info.conv_id).unwrap(), info.members);
        let conv = svc
            .list_conversations()
            .unwrap()
            .into_iter()
            .find(|c| c.conv_id == info.conv_id)
            .unwrap();
        assert_eq!(conv.title, "三年级教研组");

        let members = svc
            .invite_members(&info.conv_id, &["student_8".into()])
            .unwrap();
        assert_eq!(members, vec!["student_8", "student_9", "teacher_1"]);
        svc.leave_group(&info.conv_id).unwrap();
        assert_eq!(
            svc.group_members(&info.conv_id).unwrap(),
            vec!["student_8", "student_9"]
        );
    }

    fn keyed_service(
        keys: Arc<MemoryKeyStore>,
    ) -> (
        ImService<SqliteMessageStore, LoopbackTransport, Aes256GcmCipher>,
        Arc<SqliteMessageStore>,
        Arc<Aes256GcmCipher>,
    ) {
        let cipher = Arc::new(Aes256GcmCipher::new(Aes256GcmCipher::generate_key()));
        let store = Arc::new(SqliteMessageStore::open(":memory:").unwrap());
        let transport = Arc::new(LoopbackTransport::new(cipher.clone()));
        let svc = ImService::new(store.clone(), transport, cipher.clone(), "teacher_1".into())
            .with_key_store(keys);
        (svc, store, cipher)
    }

    #[test]
    fn per_conversation_key_scopes_encryption() {
        let keys = Arc::new(MemoryKeyStore::default());
        let (svc, store, cipher) = keyed_service(keys.clone());
        let conv = svc.ensure_group_conversation("scoped", "密钥群").unwrap();
        keys.set_key(&conv.conv_id, 1, &[9u8; 32], true).unwrap();

        let view = svc.send_text(&conv.conv_id, "按会话密钥加密").unwrap();
        assert_eq!(view.content_text, "按会话密钥加密");
        let stored = store.get_message(&view.msg_id).unwrap().unwrap();
        // 全局密钥解不开、会话密钥才能解开：密钥确实按会话隔离。
        assert_eq!(cipher.decrypt(&stored.content), Err(ImError::Crypto));
        assert_eq!(
            cipher
                .decrypt_with_key(&[9u8; 32], &stored.content)
                .unwrap(),
            "按会话密钥加密".as_bytes()
        );
    }

    #[test]
    fn missing_key_shows_placeholder_then_recovers() {
        let keys = Arc::new(MemoryKeyStore::default());
        let (svc, store, cipher) = keyed_service(keys.clone());
        let conv = svc
            .ensure_group_conversation("latekey", "晚到的密钥")
            .unwrap();

        // 模拟他人用会话密钥加密的消息先到达，本端尚未 KeySync。
        let peer_msg = Message {
            msg_id: "peer-1".into(),
            conv_id: conv.conv_id.clone(),
            seq: 1,
            sender_id: "someone".into(),
            client_msg_id: "peer-c1".into(),
            msg_type: 1,
            content: cipher
                .encrypt_with_key(&[5u8; 32], "同事你好".as_bytes())
                .unwrap(),
            status: MessageStatus::Sent,
            send_at: 100,
            reply_to: None,
        };
        store.insert_message(&peer_msg).unwrap();

        let placeholder = svc.list_messages(&conv.conv_id, 10).unwrap()[0].clone();
        assert!(placeholder.undecryptable);
        assert!(placeholder.content_text.contains("会话密钥"));

        // KeySync 后本地密钥到位，重新展示即可解密，无需重新拉取。
        keys.set_key(&conv.conv_id, 1, &[5u8; 32], true).unwrap();
        let recovered = svc.list_messages(&conv.conv_id, 10).unwrap()[0].clone();
        assert!(!recovered.undecryptable);
        assert_eq!(recovered.content_text, "同事你好");
    }

    #[derive(Default)]
    struct FakeCatalog {
        joins: std::sync::Mutex<Vec<String>>,
    }

    impl ConversationCatalog for FakeCatalog {
        fn list_server_conversations(&self) -> Result<Vec<Conversation>, ImError> {
            Ok(vec![Conversation {
                conv_id: "g_invited".into(),
                conv_key: "g_invited".into(),
                kind: ConversationKind::Group,
                title: "受邀教研组".into(),
                max_seq: 3,
                last_msg_at: 100,
                join_seq: 0,
                unread: 0,
            }])
        }

        fn join(&self, conv_id: &str) -> Result<(), ImError> {
            self.joins.lock().unwrap().push(conv_id.to_owned());
            Ok(())
        }
    }

    #[test]
    fn sync_conversations_discovers_server_catalog_and_joins_once() {
        let (svc, _transport) = service();
        let catalog = Arc::new(FakeCatalog::default());
        let svc = svc.with_conversation_catalog(catalog.clone());

        let list = svc.sync_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].conv_id, "g_invited");
        assert_eq!(list[0].title, "受邀教研组");
        assert_eq!(list[0].max_seq, 3);
        // 重复同步不应重复 join，但本地会话保持权威元数据。
        let again = svc.sync_conversations().unwrap();
        assert_eq!(again, list);
        assert_eq!(*catalog.joins.lock().unwrap(), vec!["g_invited".to_owned()]);
    }

    #[test]
    fn rotated_key_still_decrypts_in_flight_messages_but_encrypts_with_current() {
        let keys = Arc::new(MemoryKeyStore::default());
        let (svc, store, cipher) = keyed_service(keys.clone());
        let conv = svc.ensure_group_conversation("rotated", "轮换群").unwrap();
        keys.set_key(&conv.conv_id, 1, &[1u8; 32], true).unwrap();

        // 轮换前用 epoch=1 加密的在途消息。
        let in_flight = Message {
            msg_id: "in-flight".into(),
            conv_id: conv.conv_id.clone(),
            seq: 0,
            sender_id: "peer".into(),
            client_msg_id: "in-flight-c".into(),
            msg_type: 1,
            content: cipher
                .encrypt_with_key(&[1u8; 32], "轮换前消息".as_bytes())
                .unwrap(),
            status: MessageStatus::Sent,
            send_at: 100,
            reply_to: None,
        };
        store.insert_message(&in_flight).unwrap();

        // 成员变更触发轮换：epoch=2 成为当前加密密钥。
        keys.set_key(&conv.conv_id, 1, &[1u8; 32], false).unwrap();
        keys.set_key(&conv.conv_id, 2, &[2u8; 32], true).unwrap();

        // 在途消息仍可解（多版本解密链）。
        assert_eq!(
            svc.list_messages(&conv.conv_id, 10).unwrap()[0].content_text,
            "轮换前消息"
        );
        // 新消息用 epoch=2 加密，epoch=1 无法解开。
        let view = svc.send_text(&conv.conv_id, "轮换后消息").unwrap();
        assert_eq!(view.content_text, "轮换后消息");
        let stored = store.get_message(&view.msg_id).unwrap().unwrap();
        assert_eq!(
            cipher.decrypt_with_key(&[1u8; 32], &stored.content),
            Err(ImError::Crypto)
        );
        assert_eq!(
            cipher
                .decrypt_with_key(&[2u8; 32], &stored.content)
                .unwrap(),
            "轮换后消息".as_bytes()
        );
    }

    #[test]
    fn keyed_service_refuses_to_send_without_conversation_key() {
        let keys = Arc::new(MemoryKeyStore::default());
        let (svc, store, _cipher) = keyed_service(keys);
        let conv = svc
            .ensure_group_conversation("nokey", "未同步密钥群")
            .unwrap();
        // WSS 模式缺会话密钥时必须拒绝，而不是用设备全局密钥发出对端不可读的消息。
        assert_eq!(svc.send_text(&conv.conv_id, "hello"), Err(ImError::Crypto));
        assert!(store
            .list_messages(&conv.conv_id, 0, 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn legacy_global_cipher_messages_still_readable() {
        let keys = Arc::new(MemoryKeyStore::default());
        let (svc, store, cipher) = keyed_service(keys);
        let conv = svc.ensure_group_conversation("legacy", "旧数据群").unwrap();

        let legacy = Message {
            msg_id: "legacy-1".into(),
            conv_id: conv.conv_id.clone(),
            seq: 1,
            sender_id: "someone".into(),
            client_msg_id: "legacy-c1".into(),
            msg_type: 1,
            content: cipher.encrypt("旧版密文".as_bytes()).unwrap(),
            status: MessageStatus::Sent,
            send_at: 100,
            reply_to: None,
        };
        store.insert_message(&legacy).unwrap();
        let view = svc.list_messages(&conv.conv_id, 10).unwrap()[0].clone();
        assert!(!view.undecryptable);
        assert_eq!(view.content_text, "旧版密文");
    }
}
