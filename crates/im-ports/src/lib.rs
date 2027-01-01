//! 跨层端口：零 I/O 的 DTO、trait 与稳定错误码。
//!
//! 约束（沿用 drafftink 验收规范）：
//! - 只定义契约，不依赖任何存储 / 网络 / FFI 实现；
//! - 错误码稳定，前端按 code 分支，不解析自然语言；
//! - 错误信息中绝不出现密钥、凭据或消息明文。

use std::sync::Arc;

use drafftink_contracts::FileRef;
use serde::{Deserialize, Serialize};

pub use drafftink_contracts::FileRef as CrossProductFileRef;
pub use drafftink_contracts::{whiteboard_card_deep_link, WhiteboardCardPayload};

pub type UserId = String;
pub type ConvId = String;
pub type MsgId = String;
pub type ClientMsgId = String;
pub type Seq = i64;

/// msg_type=1 文本，2 图片，3 文件，4/5 转发，6 语音，7 撤回；
/// 8 留给跨产品文件卡（校本网盘 FileRef + 能力卡券）；
/// 9 为白板快照卡（`.drn` 快照的 FileRef + 文档哈希 + 能力卡券）。
pub const MSG_TYPE_FILE_CARD: i32 = 8;
pub const MSG_TYPE_WHITEBOARD_CARD: i32 = 9;

/// 白板快照卡载荷/视图：复用 contracts 的跨产品定义（drn 出卡、IM 传卡同一份口径）。
pub type WhiteboardCardView = WhiteboardCardPayload;

/// 文件卡载荷：只含网盘引用与能力卡券 ID，不含文件字节或密钥。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileCardPayload {
    pub title: String,
    pub file: FileRef,
    pub capability_jti: String,
}

/// 解密后交给前端的文件卡视图。
pub type FileCardView = FileCardPayload;

/// 前端点击卡片使用的深链。file_id 与 jti 都是不透明 ID，不含文件名。
pub fn file_card_deep_link(file_id: &str, capability_jti: &str) -> String {
    format!(
        "drafftink://drive/open?file={}&cap={}",
        urlencode(file_id),
        urlencode(capability_jti)
    )
}

fn urlencode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    #[default]
    Single,
    Group,
}

impl ConversationKind {
    pub fn as_i64(self) -> i64 {
        match self {
            Self::Single => 1,
            Self::Group => 2,
        }
    }

    pub fn from_i64(value: i64) -> Result<Self, ImError> {
        match value {
            1 => Ok(Self::Single),
            2 => Ok(Self::Group),
            _ => Err(ImError::invalid_argument("conversation_kind")),
        }
    }
}

/// 消息状态机：sending -> sent / failed；failed -> sending；sent 为终态。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    #[default]
    Sending,
    Sent,
    Failed,
}

impl MessageStatus {
    pub fn as_i64(self) -> i64 {
        match self {
            Self::Sending => 0,
            Self::Sent => 1,
            Self::Failed => 2,
        }
    }

    pub fn from_i64(value: i64) -> Result<Self, ImError> {
        match value {
            0 => Ok(Self::Sending),
            1 => Ok(Self::Sent),
            2 => Ok(Self::Failed),
            _ => Err(ImError::invalid_argument("message_status")),
        }
    }
}

/// 三层回执：送达 / 阅读 / 确认。确认隐含阅读，阅读隐含送达。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    Delivered,
    Read,
    Confirmed,
}

impl ReceiptKind {
    pub fn as_i64(self) -> i64 {
        match self {
            Self::Delivered => 1,
            Self::Read => 2,
            Self::Confirmed => 3,
        }
    }

    pub fn from_i64(value: i64) -> Result<Self, ImError> {
        match value {
            1 => Ok(Self::Delivered),
            2 => Ok(Self::Read),
            3 => Ok(Self::Confirmed),
            _ => Err(ImError::invalid_argument("receipt_kind")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub conv_id: ConvId,
    pub conv_key: String,
    pub kind: ConversationKind,
    pub title: String,
    /// 会话内权威最大序号；序号由服务端 / transport ACK 分配，非时间戳。
    pub max_seq: Seq,
    pub last_msg_at: i64,
    /// 新成员从此序号之后开始看，屏蔽历史。
    pub join_seq: Seq,
    pub unread: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MemberState {
    pub user_id: UserId,
    pub read_seq: Seq,
    pub recv_seq: Seq,
    pub join_seq: Seq,
    pub unread: i64,
}

/// 存储中的消息：content 为已加密密文，只有 im-core 会解密成 MessageView。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub msg_id: MsgId,
    pub conv_id: ConvId,
    /// 0 表示尚未拿到权威序号的本地 pending 消息。
    pub seq: Seq,
    pub sender_id: UserId,
    pub client_msg_id: ClientMsgId,
    pub msg_type: i32,
    pub content: Vec<u8>,
    pub status: MessageStatus,
    pub send_at: i64,
    /// 被回复消息的 msg_id；None 表示普通消息。随密文一起持久化，服务端不解读内容。
    pub reply_to: Option<MsgId>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub msg_id: MsgId,
    pub conv_id: ConvId,
    pub user_id: UserId,
    pub kind: ReceiptKind,
    pub at: i64,
}

/// 图片/文件消息的载荷：序列化为 JSON 后再加密，服务端只转发密文。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentPayload {
    pub name: String,
    pub mime: String,
    #[serde(default)]
    pub size: i64,
    /// 旧版消息：完整 Data URL 存在加密载荷里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
    /// 新版消息：只存对象存储 key，文件密文在对象存储里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_key: Option<String>,
}

/// 解密后交给前端的附件视图。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentView {
    pub name: String,
    pub mime: String,
    pub size: i64,
    /// 旧版消息内联的 Data URL。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
    /// 新版消息引用的对象存储 key。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_key: Option<String>,
}

/// 发送对象存储附件时的引用描述；不含文件字节。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRef {
    pub msg_type: i32,
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub object_key: String,
}

/// 转发快照：只保留展示所需文本与附件引用，不复制密钥或原始密文。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForwardItem {
    pub sender_id: UserId,
    pub send_at: i64,
    pub msg_type: i32,
    pub content_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<AttachmentView>,
}

/// 单条 / 合并转发的加密载荷。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForwardPayload {
    pub title: String,
    pub items: Vec<ForwardItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_msg_id: Option<MsgId>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ForwardView {
    pub title: String,
    pub items: Vec<ForwardItem>,
}

/// 语音消息的加密载荷：音频密文在对象存储，消息只存引用。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VoicePayload {
    pub duration_ms: i64,
    pub mime: String,
    pub size: i64,
    pub object_key: String,
}

pub type VoiceView = VoicePayload;

/// 发送语音时的引用描述；不含音频字节。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VoiceRef {
    pub duration_ms: i64,
    pub mime: String,
    pub size: i64,
    pub object_key: String,
}

/// 交给前端的视图：密文已解密，且不暴露任何密钥材料。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    pub msg_id: MsgId,
    pub conv_id: ConvId,
    pub seq: Seq,
    pub sender_id: UserId,
    pub client_msg_id: ClientMsgId,
    pub msg_type: i32,
    pub content_text: String,
    pub status: MessageStatus,
    pub send_at: i64,
    pub reply_to: Option<MsgId>,
    pub attachment: Option<AttachmentView>,
    pub forward: Option<ForwardView>,
    pub voice: Option<VoiceView>,
    /// msg_type=8 的文件卡视图；其余消息为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_card: Option<FileCardView>,
    /// msg_type=9 的白板快照卡视图；其余消息为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whiteboard_card: Option<WhiteboardCardView>,
    pub receipts: Vec<Receipt>,
    /// 会话密钥尚未同步时仅展示占位文本；密文仍保留在本地，拿到密钥后自动恢复。
    #[serde(default)]
    pub undecryptable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub msg_id: MsgId,
    pub seq: Seq,
    pub at: i64,
}

/// Rust 后端主动下发给前端的负载；前端只监听事件，不自己发网络请求。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MessageBatchEvent {
    pub conv_id: ConvId,
    pub messages: Vec<MessageView>,
    /// 同一用户多端推送时，非最活跃端为 true；前端据此抑制提醒但仍更新消息。
    pub silent: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum OutboundFrame {
    Message {
        msg: Message,
    },
    Receipt {
        conv_id: ConvId,
        msg_id: MsgId,
        kind: ReceiptKind,
        upto_seq: Seq,
    },
}

/// 本地存储端口。所有序号推进都必须是单调且幂等的。
pub trait MessageStore: Send + Sync {
    fn ensure_conversation(&self, conv: &Conversation) -> Result<(), ImError>;
    fn get_conversation(&self, conv_id: &str) -> Result<Option<Conversation>, ImError>;
    fn list_conversations(&self) -> Result<Vec<Conversation>, ImError>;

    /// 幂等写入：按 (sender_id, client_msg_id) 与 (conv_id, seq>0) 去重。
    fn insert_message(&self, msg: &Message) -> Result<(), ImError>;
    fn get_message(&self, msg_id: &str) -> Result<Option<Message>, ImError>;
    /// 将 pending 消息提升为权威序号；重复 ACK 返回已落库版本。
    fn ack_message(&self, msg_id: &str, seq: Seq, at: i64) -> Result<Message, ImError>;
    fn mark_failed(&self, msg_id: &str) -> Result<(), ImError>;
    fn list_messages(
        &self,
        conv_id: &str,
        after_seq: Seq,
        limit: i64,
    ) -> Result<Vec<Message>, ImError>;
    fn advance_max_seq(&self, conv_id: &str, seq: Seq, at: i64) -> Result<(), ImError>;

    fn get_cursor(&self, conv_id: &str) -> Result<Seq, ImError>;
    fn set_cursor(&self, conv_id: &str, cursor: Seq) -> Result<(), ImError>;
    fn get_read_seq(&self, conv_id: &str) -> Result<Seq, ImError>;
    fn set_read_seq(&self, conv_id: &str, read_seq: Seq) -> Result<(), ImError>;
    fn set_unread(&self, conv_id: &str, unread: i64) -> Result<(), ImError>;

    fn add_receipt(&self, receipt: &Receipt) -> Result<(), ImError>;
    fn list_receipts(&self, conv_id: &str) -> Result<Vec<Receipt>, ImError>;

    /// 群成员快照（服务端权威结果回写本地缓存，用于离线展示与 @ 候选）。
    fn replace_conversation_members(
        &self,
        conv_id: &str,
        members: &[UserId],
    ) -> Result<(), ImError>;
    fn conversation_members(&self, conv_id: &str) -> Result<Vec<UserId>, ImError>;
    fn list_known_users(&self) -> Result<Vec<UserId>, ImError>;
}

/// 群管理结果：conv_id 由服务端生成，避免客户端自行猜 ID 造成冲突。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GroupInfo {
    pub conv_id: ConvId,
    pub title: String,
    pub owner_id: UserId,
    pub members: Vec<UserId>,
}

/// 群管理端口；由 WSS 传输实现，离线演示时由 im-core 本地兜底。
pub trait GroupAdmin: Send + Sync {
    fn create_group(&self, title: &str, member_ids: &[UserId]) -> Result<GroupInfo, ImError>;
    fn invite_members(&self, conv_id: &str, member_ids: &[UserId]) -> Result<Vec<UserId>, ImError>;
    fn leave_group(&self, conv_id: &str) -> Result<(), ImError>;
    fn list_users(&self) -> Result<Vec<UserId>, ImError>;
}

impl<T: GroupAdmin + ?Sized> GroupAdmin for Arc<T> {
    fn create_group(&self, title: &str, member_ids: &[UserId]) -> Result<GroupInfo, ImError> {
        (**self).create_group(title, member_ids)
    }

    fn invite_members(&self, conv_id: &str, member_ids: &[UserId]) -> Result<Vec<UserId>, ImError> {
        (**self).invite_members(conv_id, member_ids)
    }

    fn leave_group(&self, conv_id: &str) -> Result<(), ImError> {
        (**self).leave_group(conv_id)
    }

    fn list_users(&self) -> Result<Vec<UserId>, ImError> {
        (**self).list_users()
    }
}

/// 传输端口。MVP 有 loopback 实现，WSS 实现后续接入；core 不感知差异。
pub trait Transport: Send + Sync {
    fn send_message(&self, msg: &Message) -> Result<Ack, ImError>;
    fn send_receipt(
        &self,
        conv_id: &str,
        msg_id: &str,
        user_id: &str,
        kind: ReceiptKind,
        upto_seq: Seq,
    ) -> Result<(), ImError>;
    fn pull(&self, conv_id: &str, after_seq: Seq, limit: i64) -> Result<Vec<Message>, ImError>;
}

/// Arc<dyn Transport> 本身也是 Transport，便于组装层在 WSS / loopback 间切换。
impl<T: Transport + ?Sized> Transport for Arc<T> {
    fn send_message(&self, msg: &Message) -> Result<Ack, ImError> {
        (**self).send_message(msg)
    }

    fn send_receipt(
        &self,
        conv_id: &str,
        msg_id: &str,
        user_id: &str,
        kind: ReceiptKind,
        upto_seq: Seq,
    ) -> Result<(), ImError> {
        (**self).send_receipt(conv_id, msg_id, user_id, kind, upto_seq)
    }

    fn pull(&self, conv_id: &str, after_seq: Seq, limit: i64) -> Result<Vec<Message>, ImError> {
        (**self).pull(conv_id, after_seq, limit)
    }
}

/// 字段级加密端口。密钥不进入任何 DTO、日志或错误。
pub trait Cipher: Send + Sync {
    fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>, ImError>;
    fn decrypt(&self, cipher_text: &[u8]) -> Result<Vec<u8>, ImError>;
    /// 按会话密钥加解密；与全局密钥共存，支撑学校托管的会话密钥模型。
    fn encrypt_with_key(&self, key: &[u8], plain: &[u8]) -> Result<Vec<u8>, ImError>;
    fn decrypt_with_key(&self, key: &[u8], cipher_text: &[u8]) -> Result<Vec<u8>, ImError>;
}

/// 对象存储端口：只传字节，不理解消息语义；密钥与凭据由 adapter 持有。
pub trait ObjectStore: Send + Sync {
    fn put(&self, key: &str, bytes: &[u8]) -> Result<(), ImError>;
    fn get(&self, key: &str) -> Result<Vec<u8>, ImError>;
    fn delete(&self, key: &str) -> Result<(), ImError>;
}

/// 服务端按成员身份分发的会话密钥版本。
/// `epoch` 单调递增；`is_current` 标记当前加密密钥，旧版本仅用于解密在途密文。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionKey {
    pub conv_id: ConvId,
    pub epoch: i64,
    pub key: Vec<u8>,
    pub is_current: bool,
}

/// 本地多版本会话密钥仓：key 以设备 KEK 加密落盘，明文不进日志与 DTO。
pub trait KeyStore: Send + Sync {
    /// 当前用于加密的会话密钥（最大 epoch）。
    fn key_for(&self, conv_id: &str) -> Result<Option<Vec<u8>>, ImError>;
    /// 该会话全部已知版本（解密在途旧密钥消息用），按 epoch 降序。
    fn keys_for(&self, conv_id: &str) -> Result<Vec<Vec<u8>>, ImError>;
    fn set_key(
        &self,
        conv_id: &str,
        epoch: i64,
        key: &[u8],
        is_current: bool,
    ) -> Result<(), ImError>;
}

impl<T: KeyStore + ?Sized> KeyStore for Arc<T> {
    fn key_for(&self, conv_id: &str) -> Result<Option<Vec<u8>>, ImError> {
        (**self).key_for(conv_id)
    }

    fn keys_for(&self, conv_id: &str) -> Result<Vec<Vec<u8>>, ImError> {
        (**self).keys_for(conv_id)
    }

    fn set_key(
        &self,
        conv_id: &str,
        epoch: i64,
        key: &[u8],
        is_current: bool,
    ) -> Result<(), ImError> {
        (**self).set_key(conv_id, epoch, key, is_current)
    }
}

/// 对象存储操作类型：凭据由服务端持有，客户端只申请短期授权。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObjectOp {
    Put,
    Get,
    Delete,
    /// 转发登记：把已有对象授权给目标会话成员读取。
    Refer,
}

/// 服务端签发的短期对象访问授权；`refer` 时 `url` 为空、`expires_in` 为 0。
/// `object_key_material` 为该对象独立的 32 字节加密密钥（put/get 时返回），
/// 与会话密钥解耦，使转发附件在目标会话也能解密；不返回给前端。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectGrantReply {
    pub url: String,
    pub expires_in: i64,
    pub object_key_material: Vec<u8>,
}

/// 对象授权端口：客户端据此拿到预签名 URL，不再持有任何对象存储凭据。
pub trait ObjectGrant: Send + Sync {
    /// `conv_id` 对 put/get/delete 为对象所属会话，对 refer 为转发目标会话。
    fn grant(
        &self,
        op: ObjectOp,
        conv_id: &str,
        object_key: &str,
    ) -> Result<ObjectGrantReply, ImError>;
}

impl<T: ObjectGrant + ?Sized> ObjectGrant for Arc<T> {
    fn grant(
        &self,
        op: ObjectOp,
        conv_id: &str,
        object_key: &str,
    ) -> Result<ObjectGrantReply, ImError> {
        (**self).grant(op, conv_id, object_key)
    }
}

/// 校本组织架构节点（学校 / 年级 / 班级 / 教研组）。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrgUnit {
    pub unit_id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub kind: String,
}

/// 组织成员：显示名与角色来自服务端用户目录。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrgMember {
    pub unit_id: String,
    pub user_id: String,
    pub display_name: String,
    pub role: String,
}

/// 组织快照：通讯录与按组织选人的权威数据源。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrgSnapshot {
    #[serde(default)]
    pub units: Vec<OrgUnit>,
    #[serde(default)]
    pub members: Vec<OrgMember>,
}

/// 组织架构目录端口；服务端按身份下发，供通讯录与群成员选择。
pub trait OrgDirectory: Send + Sync {
    fn org_snapshot(&self) -> Result<OrgSnapshot, ImError>;
}

impl<T: OrgDirectory + ?Sized> OrgDirectory for Arc<T> {
    fn org_snapshot(&self) -> Result<OrgSnapshot, ImError> {
        (**self).org_snapshot()
    }
}

/// 服务端会话目录端口：按登录身份列出该用户可见的会话，并上报会话成员身份。
pub trait ConversationCatalog: Send + Sync {
    fn list_server_conversations(&self) -> Result<Vec<Conversation>, ImError>;
    fn join(&self, conv_id: &str) -> Result<(), ImError>;
}

impl<T: ConversationCatalog + ?Sized> ConversationCatalog for Arc<T> {
    fn list_server_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        (**self).list_server_conversations()
    }

    fn join(&self, conv_id: &str) -> Result<(), ImError> {
        (**self).join(conv_id)
    }
}

/// 会话命名空间对象键：`conv/{conv_id}/{kind}/{name}`。
/// 前缀承载归属会话，服务端据此做成员校验与写入隔离。
pub fn object_key_for(conv_id: &str, kind: &str, name: &str) -> String {
    format!("conv/{conv_id}/{kind}/{name}")
}

/// 从对象键解析归属会话；格式不合法返回 None。
pub fn conv_id_from_object_key(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("conv/")?;
    let (conv, tail) = rest.split_once('/')?;
    if conv.is_empty() || tail.is_empty() {
        return None;
    }
    Some(conv)
}

/// 校验对象键：仅允许安全字符、`conv/{conv}/{kind}/{name}` 四段且无路径穿越。
pub fn is_valid_object_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 200 || key.contains("..") || key.starts_with('/') {
        return false;
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return false;
    }
    let mut segments = key.split('/');
    let (Some("conv"), Some(conv), Some(kind), Some(name), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return false;
    };
    !conv.is_empty() && !kind.is_empty() && !name.is_empty()
}

/// 稳定错误码：前端按 code 分支，message 仅用于展示。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImError {
    #[error("E_IM_INVALID_ARGUMENT: 参数无效")]
    InvalidArgument,
    #[error("E_IM_NOT_FOUND: 资源不存在")]
    NotFound,
    #[error("E_IM_CONFLICT: 状态冲突")]
    Conflict,
    #[error("E_IM_STORAGE: 本地存储失败")]
    Storage,
    #[error("E_IM_CRYPTO: 加密操作失败")]
    Crypto,
    #[error("E_IM_TRANSPORT: 传输失败")]
    Transport,
    #[error("E_IM_UNAUTHORIZED: 无权限")]
    Unauthorized,
}

impl ImError {
    pub fn invalid_argument(_field: &'static str) -> Self {
        Self::InvalidArgument
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument => "E_IM_INVALID_ARGUMENT",
            Self::NotFound => "E_IM_NOT_FOUND",
            Self::Conflict => "E_IM_CONFLICT",
            Self::Storage => "E_IM_STORAGE",
            Self::Crypto => "E_IM_CRYPTO",
            Self::Transport => "E_IM_TRANSPORT",
            Self::Unauthorized => "E_IM_UNAUTHORIZED",
        }
    }

    pub fn payload(&self) -> ErrorPayload {
        ErrorPayload {
            code: self.code().to_owned(),
            message: self.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
}

impl From<ImError> for ErrorPayload {
    fn from(value: ImError) -> Self {
        value.payload()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_are_stable_and_do_not_leak_secrets() {
        let err = ImError::Crypto;
        let payload = err.payload();
        assert_eq!(payload.code, "E_IM_CRYPTO");
        assert!(!payload.message.contains('k'));
        assert!(!payload.message.contains("secret"));
    }

    #[test]
    fn file_card_deep_link_encodes_ids_and_never_carries_secrets() {
        let link = file_card_deep_link("file 1", "jti/1");
        assert_eq!(link, "drafftink://drive/open?file=file%201&cap=jti%2F1");
        assert!(!link.contains("secret"));
        assert!(!link.contains("password"));
    }

    #[test]
    fn file_card_payload_wire_shape() {
        let payload = FileCardPayload {
            title: "期末试卷".into(),
            file: FileRef {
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
        let json = serde_json::to_string(&payload).unwrap();
        assert!(json.contains("\"capabilityJti\""));
        let back: FileCardPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(back, payload);
    }

    #[test]
    fn enum_round_trip() {
        assert_eq!(MessageStatus::from_i64(0).unwrap(), MessageStatus::Sending);
        assert_eq!(MessageStatus::from_i64(1).unwrap(), MessageStatus::Sent);
        assert_eq!(MessageStatus::from_i64(2).unwrap(), MessageStatus::Failed);
        assert_eq!(ReceiptKind::from_i64(3).unwrap(), ReceiptKind::Confirmed);
        assert!(ConversationKind::from_i64(9).is_err());
    }

    #[test]
    fn object_key_namespace_helpers() {
        let key = object_key_for("g_grade3", "attachments", "abc.bin");
        assert_eq!(key, "conv/g_grade3/attachments/abc.bin");
        assert_eq!(conv_id_from_object_key(&key), Some("g_grade3"));
        assert!(is_valid_object_key(&key));
        // 旧的无命名空间键、路径穿越、非法字符一律拒绝。
        assert!(!is_valid_object_key("attachments/abc.bin"));
        assert!(!is_valid_object_key("conv/g/attachments/../x"));
        assert!(!is_valid_object_key("conv/g/attachments/a b.bin"));
        assert!(!is_valid_object_key("conv/g/attachments/"));
        assert_eq!(conv_id_from_object_key("s_a_b"), None);
    }
}
