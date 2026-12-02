//! 业务编排层：只依赖 im-ports / im-domain，零 FFI、零具体 adapter。
//!
//! 发送链路铁律（设计文档 §5.4）：先落库 → 再 ACK → 推送由组装层排在 ACK 之后。

use std::sync::Arc;

use chrono::Utc;
use im_domain::{group_conv_id, implied_receipts, single_conv_id, unread_count};
use im_ports::{
    Cipher, Conversation, ConversationKind, ImError, Message, MessageStatus, MessageStore,
    MessageView, Receipt, ReceiptKind, Transport, UserId,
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
        }
    }

    pub fn me(&self) -> &str {
        &self.me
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
        self.store.ensure_conversation(&conv)?;
        self.store
            .get_conversation(conv_id)?
            .ok_or(ImError::NotFound)
    }

    pub fn list_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        self.store.list_conversations()
    }

    /// 发送一条文本消息。返回时已完成 ACK，组装层随后 emit 事件。
    pub fn send_text(&self, conv_id: &str, text: &str) -> Result<MessageView, ImError> {
        if text.trim().is_empty() {
            return Err(ImError::invalid_argument("text"));
        }
        // 确认会话存在，避免向孤立会话写消息。
        self.store
            .get_conversation(conv_id)?
            .ok_or(ImError::NotFound)?;

        let now = Utc::now().timestamp_millis();
        let msg_id = Uuid::new_v4().to_string();
        let client_msg_id = Uuid::new_v4().to_string();
        let content = self.cipher.encrypt(text.as_bytes())?;
        let msg = Message {
            msg_id: msg_id.clone(),
            conv_id: conv_id.to_owned(),
            seq: 0,
            sender_id: self.me.clone(),
            client_msg_id,
            msg_type: 1,
            content,
            status: MessageStatus::Sending,
            send_at: now,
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
            self.store
                .advance_max_seq(conv_id, msg.seq, msg.send_at)?;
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
        let msg = self
            .store
            .get_message(msg_id)?
            .ok_or(ImError::NotFound)?;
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
        self.transport.send_receipt(
            conv_id,
            msg_id,
            &self.me,
            ReceiptKind::Confirmed,
            msg.seq,
        )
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
        let msg = self
            .store
            .get_message(msg_id)?
            .ok_or(ImError::NotFound)?;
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

    fn to_view(&self, msg: &Message) -> Result<MessageView, ImError> {
        let plain = self.cipher.decrypt(&msg.content)?;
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
            content_text: String::from_utf8_lossy(&plain).into_owned(),
            status: msg.status,
            send_at: msg.send_at,
            receipts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use im_crypto::Aes256GcmCipher;
    use im_storage_sqlite::SqliteMessageStore;
    use im_transport::LoopbackTransport;

    type TestService = ImService<
        SqliteMessageStore,
        LoopbackTransport,
        Aes256GcmCipher,
    >;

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
        assert_eq!(
            svc.list_conversations().unwrap()[0].unread,
            0
        );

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
        assert!(view.receipts.is_empty() || view.receipts.iter().all(|r| r.kind != ReceiptKind::Confirmed));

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
}
