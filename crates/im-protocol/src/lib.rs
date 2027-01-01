//! Protobuf 线协议。用 prost derive 手写消息结构，不引入 protoc 构建依赖。
//!
//! 帧字段对应设计文档 §5.4：cmd / seq / msg_id / client_msg_id / conv_id /
//! sender_id / timestamp / payload。payload 在客户端已是密文，服务端不解密。

use im_ports::{ImError, Message, MessageStatus};
use prost::{Enumeration, Message as ProstMessage};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Enumeration)]
#[repr(i32)]
pub enum Cmd {
    Unspecified = 0,
    SendMessage = 1,
    MessageAck = 2,
    Pull = 3,
    PullResult = 4,
    Receipt = 5,
    ReceiptAck = 6,
    Ping = 7,
    Pong = 8,
    Error = 9,
    Join = 10,
    JoinAck = 11,
    PushMessage = 12,
    PushReceipt = 13,
    CreateGroup = 14,
    CreateGroupAck = 15,
    InviteMembers = 16,
    InviteMembersAck = 17,
    LeaveGroup = 18,
    LeaveGroupAck = 19,
    ListUsers = 20,
    ListUsersAck = 21,
    KeySync = 24,
    KeySyncAck = 25,
    Login = 26,
    LoginAck = 27,
    ObjectGrant = 28,
    ObjectGrantAck = 29,
    ListConversations = 30,
    ListConversationsAck = 31,
    PushConversations = 32,
    ListOrg = 33,
    ListOrgAck = 34,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PbMessage {
    #[prost(string, tag = "1")]
    pub msg_id: String,
    #[prost(string, tag = "2")]
    pub conv_id: String,
    #[prost(int64, tag = "3")]
    pub seq: i64,
    #[prost(string, tag = "4")]
    pub sender_id: String,
    #[prost(string, tag = "5")]
    pub client_msg_id: String,
    #[prost(int32, tag = "6")]
    pub msg_type: i32,
    /// 字段级加密后的密文；服务端只转发与持久化，不解密。
    #[prost(bytes = "vec", tag = "7")]
    pub content: Vec<u8>,
    #[prost(int32, tag = "8")]
    pub status: i32,
    #[prost(int64, tag = "9")]
    pub timestamp: i64,
    /// 被回复消息的 msg_id；空串表示普通消息。
    #[prost(string, tag = "10")]
    pub reply_to_msg_id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Frame {
    #[prost(enumeration = "Cmd", tag = "1")]
    pub cmd: i32,
    #[prost(int64, tag = "2")]
    pub seq: i64,
    #[prost(string, tag = "3")]
    pub msg_id: String,
    #[prost(string, tag = "4")]
    pub client_msg_id: String,
    #[prost(string, tag = "5")]
    pub conv_id: String,
    #[prost(string, tag = "6")]
    pub sender_id: String,
    #[prost(int64, tag = "7")]
    pub timestamp: i64,
    #[prost(bytes = "vec", tag = "8")]
    pub payload: Vec<u8>,
    #[prost(string, tag = "9")]
    pub error_code: String,
    #[prost(message, repeated, tag = "10")]
    pub messages: Vec<PbMessage>,
    #[prost(int32, tag = "11")]
    pub msg_type: i32,
    #[prost(int32, tag = "12")]
    pub receipt_kind: i32,
    #[prost(int32, tag = "13")]
    pub limit: i32,
    /// 设备标识：服务端据此在 Redis 维护用户 → 设备路由。
    #[prost(string, tag = "14")]
    pub device_id: String,
    /// 推送目标连接；服务端多端扇出时按此投递到具体 WebSocket。
    #[prost(string, tag = "15")]
    pub target_conn_id: String,
    /// 非最活跃端静默推送，避免同一用户多端重复提醒。
    #[prost(bool, tag = "16")]
    pub silent: bool,
    /// 回复引用；与普通消息正文分离，服务端只转发该 msg_id。
    #[prost(string, tag = "17")]
    pub reply_to_msg_id: String,
    /// 建群/邀请时的成员列表；服务端只接受已登记的会话成员。
    #[prost(string, repeated, tag = "18")]
    pub member_ids: Vec<String>,
    /// 群名称；仅建群/群信息帧使用。
    #[prost(string, tag = "19")]
    pub group_name: String,
    /// 服务端已知用户列表，供建群时选择成员。
    #[prost(string, repeated, tag = "20")]
    pub users: Vec<String>,
}

pub fn encode(frame: &Frame) -> Result<Vec<u8>, ImError> {
    let mut buf = Vec::with_capacity(frame.encoded_len());
    frame.encode(&mut buf).map_err(|_| ImError::Transport)?;
    Ok(buf)
}

pub fn decode(bytes: &[u8]) -> Result<Frame, ImError> {
    Frame::decode(bytes).map_err(|_| ImError::Transport)
}

pub fn frame_cmd(frame: &Frame) -> Cmd {
    Cmd::try_from(frame.cmd).unwrap_or(Cmd::Unspecified)
}

pub fn error_frame(code: &str) -> Frame {
    Frame {
        cmd: Cmd::Error as i32,
        error_code: code.to_owned(),
        ..Default::default()
    }
}

pub fn push_message_frame(
    conv_id: &str,
    sender_id: &str,
    messages: Vec<PbMessage>,
    target_conn_id: &str,
    silent: bool,
) -> Frame {
    Frame {
        cmd: Cmd::PushMessage as i32,
        conv_id: conv_id.to_owned(),
        sender_id: sender_id.to_owned(),
        messages,
        target_conn_id: target_conn_id.to_owned(),
        silent,
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)] // 一一对应线协议字段，拆结构体反而增加映射成本。
pub fn push_receipt_frame(
    conv_id: &str,
    msg_id: &str,
    user_id: &str,
    kind: i32,
    at: i64,
    seq: i64,
    target_conn_id: &str,
    silent: bool,
) -> Frame {
    Frame {
        cmd: Cmd::PushReceipt as i32,
        conv_id: conv_id.to_owned(),
        msg_id: msg_id.to_owned(),
        sender_id: user_id.to_owned(),
        receipt_kind: kind,
        timestamp: at,
        seq,
        target_conn_id: target_conn_id.to_owned(),
        silent,
        ..Default::default()
    }
}

pub fn im_error_from_code(code: &str) -> ImError {
    match code {
        "E_IM_INVALID_ARGUMENT" => ImError::InvalidArgument,
        "E_IM_NOT_FOUND" => ImError::NotFound,
        "E_IM_CONFLICT" => ImError::Conflict,
        "E_IM_STORAGE" => ImError::Storage,
        "E_IM_CRYPTO" => ImError::Crypto,
        "E_IM_TRANSPORT" => ImError::Transport,
        "E_IM_UNAUTHORIZED" => ImError::Unauthorized,
        _ => ImError::Transport,
    }
}

pub fn to_proto(msg: &Message) -> PbMessage {
    PbMessage {
        msg_id: msg.msg_id.clone(),
        conv_id: msg.conv_id.clone(),
        seq: msg.seq,
        sender_id: msg.sender_id.clone(),
        client_msg_id: msg.client_msg_id.clone(),
        msg_type: msg.msg_type,
        content: msg.content.clone(),
        status: msg.status.as_i64() as i32,
        timestamp: msg.send_at,
        reply_to_msg_id: msg.reply_to.clone().unwrap_or_default(),
    }
}

pub fn from_proto(pb: &PbMessage) -> Message {
    Message {
        msg_id: pb.msg_id.clone(),
        conv_id: pb.conv_id.clone(),
        seq: pb.seq,
        sender_id: pb.sender_id.clone(),
        client_msg_id: pb.client_msg_id.clone(),
        msg_type: pb.msg_type,
        content: pb.content.clone(),
        status: MessageStatus::from_i64(pb.status as i64).unwrap_or(MessageStatus::Sent),
        send_at: pb.timestamp,
        reply_to: if pb.reply_to_msg_id.is_empty() {
            None
        } else {
            Some(pb.reply_to_msg_id.clone())
        },
    }
}

pub fn from_pb_batch(messages: &[PbMessage]) -> Vec<Message> {
    messages.iter().map(from_proto).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip_keeps_binary_payload() {
        let frame = Frame {
            cmd: Cmd::SendMessage as i32,
            seq: 7,
            msg_id: "m1".into(),
            client_msg_id: "c1".into(),
            conv_id: "s_a_b".into(),
            sender_id: "a".into(),
            timestamp: 1234,
            payload: vec![0, 1, 2, 255],
            ..Default::default()
        };
        let bytes = encode(&frame).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded, frame);
        assert_eq!(frame_cmd(&decoded), Cmd::SendMessage);
    }

    #[test]
    fn message_conversion_is_lossless() {
        let msg = Message {
            msg_id: "m1".into(),
            conv_id: "s_a_b".into(),
            seq: 3,
            sender_id: "a".into(),
            client_msg_id: "c1".into(),
            msg_type: 1,
            content: vec![9, 8, 7],
            status: MessageStatus::Sent,
            send_at: 99,
            reply_to: Some("parent-msg".into()),
        };
        let roundtrip = from_proto(&to_proto(&msg));
        assert_eq!(roundtrip, msg);
        assert_eq!(roundtrip.reply_to.as_deref(), Some("parent-msg"));
    }

    #[test]
    fn push_frames_carry_route_and_silent_flags() {
        let message = push_message_frame(
            "s_a_b",
            "a",
            vec![PbMessage {
                msg_id: "m1".into(),
                ..Default::default()
            }],
            "conn-7",
            true,
        );
        let decoded = decode(&encode(&message).unwrap()).unwrap();
        assert_eq!(frame_cmd(&decoded), Cmd::PushMessage);
        assert_eq!(decoded.target_conn_id, "conn-7");
        assert!(decoded.silent);
        assert_eq!(decoded.messages[0].msg_id, "m1");
    }

    #[test]
    fn group_frames_carry_members_and_name() {
        let frame = Frame {
            cmd: Cmd::CreateGroup as i32,
            sender_id: "teacher_1".into(),
            group_name: "三年级教研组".into(),
            member_ids: vec!["teacher_1".into(), "student_9".into()],
            users: vec!["teacher_1".into(), "student_9".into()],
            ..Default::default()
        };
        let decoded = decode(&encode(&frame).unwrap()).unwrap();
        assert_eq!(frame_cmd(&decoded), Cmd::CreateGroup);
        assert_eq!(decoded.group_name, "三年级教研组");
        assert_eq!(decoded.member_ids, frame.member_ids);
        assert_eq!(decoded.users, frame.users);
        assert_eq!(Cmd::try_from(21).unwrap(), Cmd::ListUsersAck);
        assert_eq!(Cmd::try_from(25).unwrap(), Cmd::KeySyncAck);
        assert_eq!(Cmd::try_from(27).unwrap(), Cmd::LoginAck);
        assert_eq!(Cmd::try_from(29).unwrap(), Cmd::ObjectGrantAck);
        assert_eq!(Cmd::try_from(31).unwrap(), Cmd::ListConversationsAck);
        assert_eq!(Cmd::try_from(32).unwrap(), Cmd::PushConversations);
        assert_eq!(Cmd::try_from(34).unwrap(), Cmd::ListOrgAck);
    }

    #[test]
    fn error_codes_map_back_to_stable_errors() {
        assert_eq!(im_error_from_code("E_IM_NOT_FOUND"), ImError::NotFound);
        assert_eq!(im_error_from_code("unknown"), ImError::Transport);
        assert_eq!(frame_cmd(&error_frame("E_IM_CONFLICT")), Cmd::Error);
    }
}
