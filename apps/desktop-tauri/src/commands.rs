//! Tauri 命令：请求—响应走 invoke，服务端主动下发走 emit。
//! 这里不写业务逻辑，只做参数校验、调用 im-core、事件分发。

use std::{fs, path::PathBuf};

use im_ports::{
    AttachmentRef, Conversation, ErrorPayload, FileCardPayload, ForwardPayload, GroupInfo, ImError,
    MessageBatchEvent, MessageView, VoiceRef, WhiteboardCardPayload,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::state::AppState;

pub const EVENT_MESSAGE: &str = "im://message";
pub const EVENT_CONVERSATIONS: &str = "im://conversations";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapDto {
    pub me: String,
    pub active_conv_id: String,
    pub demo_mode: bool,
    pub conversations: Vec<Conversation>,
    pub messages: Vec<MessageView>,
}

fn emit_failure() -> ErrorPayload {
    ImError::Transport.payload()
}

fn server_url_path(app: &AppHandle) -> Result<PathBuf, ErrorPayload> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("server-url.txt"))
        .map_err(|_| ImError::Storage.into())
}

/// 返回已配置的服务器地址；None 表示首次启动需要询问用户，Some("") 表示用户选择离线演示。
#[tauri::command]
pub fn server_url(app: AppHandle) -> Result<Option<String>, ErrorPayload> {
    if let Ok(url) = std::env::var("IM_SERVER_URL") {
        if !url.trim().is_empty() {
            return Ok(Some(url.trim().to_owned()));
        }
    }

    let path = server_url_path(&app)?;
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path).map_err(|_| ImError::Storage)?;
    Ok(Some(content.trim().to_owned()))
}

/// 保存服务器地址并重启应用，使新的 transport 在 setup 阶段生效。
#[tauri::command]
pub fn set_server_url(app: AppHandle, url: String) -> Result<(), ErrorPayload> {
    let path = server_url_path(&app)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| ImError::Storage)?;
    }
    fs::write(path, url.trim()).map_err(|_| ImError::Storage)?;
    app.restart()
}

#[tauri::command]
pub fn bootstrap(state: State<'_, AppState>) -> Result<BootstrapDto, ErrorPayload> {
    let single = state
        .service
        .ensure_single_conversation("student_9", "学生 9 · 家校通知")?;
    let group = state
        .service
        .ensure_group_conversation("grade3", "三年级教研组")?;

    // WSS 模式：上报会话成员身份，服务端才能把消息扇出到本机。
    if let Some(ws) = state.ws_transport.as_ref() {
        ws.join(&single.conv_id)?;
        ws.join(&group.conv_id)?;
    }

    let conversations = state.service.list_conversations()?;
    let messages = state.service.list_messages(&single.conv_id, 200)?;
    Ok(BootstrapDto {
        me: state.service.me().to_owned(),
        active_conv_id: single.conv_id,
        demo_mode: state.demo_transport.is_some(),
        conversations,
        messages,
    })
}

#[tauri::command]
pub fn create_group(
    app: AppHandle,
    state: State<'_, AppState>,
    title: String,
    member_ids: Vec<String>,
) -> Result<GroupInfo, ErrorPayload> {
    let info = state.service.create_group(&title, &member_ids)?;
    if let Some(ws) = state.ws_transport.as_ref() {
        ws.join(&info.conv_id)?;
    }
    let conversations = state.service.list_conversations()?;
    app.emit(EVENT_CONVERSATIONS, conversations)
        .map_err(|_| emit_failure())?;
    Ok(info)
}

#[tauri::command]
pub fn invite_members(
    state: State<'_, AppState>,
    conv_id: String,
    member_ids: Vec<String>,
) -> Result<Vec<String>, ErrorPayload> {
    state
        .service
        .invite_members(&conv_id, &member_ids)
        .map_err(Into::into)
}

#[tauri::command]
pub fn leave_group(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
) -> Result<(), ErrorPayload> {
    state.service.leave_group(&conv_id)?;
    let conversations = state.service.list_conversations()?;
    app.emit(EVENT_CONVERSATIONS, conversations)
        .map_err(|_| emit_failure())?;
    Ok(())
}

#[tauri::command]
pub fn group_members(
    state: State<'_, AppState>,
    conv_id: String,
) -> Result<Vec<String>, ErrorPayload> {
    state.service.group_members(&conv_id).map_err(Into::into)
}

#[tauri::command]
pub fn list_users(state: State<'_, AppState>) -> Result<Vec<String>, ErrorPayload> {
    state.service.list_users().map_err(Into::into)
}

#[tauri::command]
pub fn list_conversations(state: State<'_, AppState>) -> Result<Vec<Conversation>, ErrorPayload> {
    state.service.list_conversations().map_err(Into::into)
}

#[tauri::command]
pub fn list_messages(
    state: State<'_, AppState>,
    conv_id: String,
    limit: Option<i64>,
) -> Result<Vec<MessageView>, ErrorPayload> {
    state
        .service
        .list_messages(&conv_id, limit.unwrap_or(200))
        .map_err(Into::into)
}

#[tauri::command]
pub fn sync_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    limit: Option<i64>,
) -> Result<Vec<MessageView>, ErrorPayload> {
    if let Some(ws) = state.ws_transport.as_ref() {
        ws.join(&conv_id)?;
    }
    let fresh = state.service.sync(&conv_id, limit.unwrap_or(100))?;
    if !fresh.is_empty() {
        app.emit(
            EVENT_MESSAGE,
            MessageBatchEvent {
                conv_id: conv_id.clone(),
                messages: fresh.clone(),
                silent: false,
            },
        )
        .map_err(|_| emit_failure())?;
    }
    let conversations = state.service.list_conversations()?;
    app.emit(EVENT_CONVERSATIONS, conversations)
        .map_err(|_| emit_failure())?;
    Ok(fresh)
}

#[tauri::command]
pub fn send_text(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    text: String,
    reply_to: Option<String>,
) -> Result<MessageView, ErrorPayload> {
    // im-core 保证返回时已完成落库与 ACK；emit 严格排在 ACK 之后。
    let view = state
        .service
        .send_reply(&conv_id, &text, reply_to.as_deref())?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInput {
    pub msg_type: i32,
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub reply_to: Option<String>,
}

#[tauri::command]
pub fn send_attachment(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    input: AttachmentInput,
) -> Result<MessageView, ErrorPayload> {
    if input.bytes.is_empty() || input.bytes.len() > 8 * 1024 * 1024 {
        return Err(ImError::invalid_argument("attachment").into());
    }

    // 客户端密钥加密后才上传；对象存储与服务端只看到密文。
    let cipher_text = state.cipher.encrypt(&input.bytes)?;
    // key 不含用户文件名，避免路径注入；扩展名对 S3 无语义。
    let object_key = format!("attachments/{}.bin", Uuid::new_v4());
    state.object_store.put(&object_key, &cipher_text)?;

    let reference = AttachmentRef {
        msg_type: input.msg_type,
        name: input.name.clone(),
        mime: input.mime.clone(),
        size: input.bytes.len() as i64,
        object_key: object_key.clone(),
    };
    let view =
        match state
            .service
            .send_attachment_ref(&conv_id, &reference, input.reply_to.as_deref())
        {
            Ok(view) => view,
            Err(err) => {
                // 消息没写成就清理孤儿对象；清理失败也不覆盖原始错误。
                let _ = state.object_store.delete(&object_key);
                return Err(err.into());
            }
        };
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

/// 按消息 id 取回附件明文字节；key 来自本地已解密的消息载荷，前端不能指定任意 key。
#[tauri::command]
pub fn get_attachment(
    state: State<'_, AppState>,
    conv_id: String,
    msg_id: String,
) -> Result<Vec<u8>, ErrorPayload> {
    let view = state
        .service
        .list_messages(&conv_id, 200)?
        .into_iter()
        .find(|message| message.msg_id == msg_id)
        .ok_or(ImError::NotFound)?;
    let attachment = view.attachment.ok_or(ImError::NotFound)?;
    let object_key = attachment.object_key.ok_or(ImError::NotFound)?;
    let cipher_text = state.object_store.get(&object_key)?;
    state.cipher.decrypt(&cipher_text).map_err(Into::into)
}

#[tauri::command]
pub fn send_forward(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    payload: ForwardPayload,
    reply_to: Option<String>,
) -> Result<MessageView, ErrorPayload> {
    let view = state
        .service
        .send_forward(&conv_id, &payload, reply_to.as_deref())?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

/// 文件卡（msgType=8）：前端传入网盘 FileRef 与能力卡券 ID，消息只存引用。
#[tauri::command]
pub fn send_file_card(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    card: FileCardPayload,
    reply_to: Option<String>,
) -> Result<MessageView, ErrorPayload> {
    let view = state
        .service
        .send_file_card(&conv_id, &card, reply_to.as_deref())?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

/// 白板快照卡（msgType=9）：前端传入 `.drn` 快照的网盘 FileRef、文档哈希与能力卡券 ID。
#[tauri::command]
pub fn send_whiteboard_card(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    card: WhiteboardCardPayload,
    reply_to: Option<String>,
) -> Result<MessageView, ErrorPayload> {
    let view = state
        .service
        .send_whiteboard_card(&conv_id, &card, reply_to.as_deref())?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceInput {
    pub bytes: Vec<u8>,
    pub duration_ms: i64,
    pub mime: String,
    pub reply_to: Option<String>,
}

#[tauri::command]
pub fn send_voice(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    input: VoiceInput,
) -> Result<MessageView, ErrorPayload> {
    if input.bytes.is_empty() || input.bytes.len() > 8 * 1024 * 1024 {
        return Err(ImError::invalid_argument("voice").into());
    }
    let cipher_text = state.cipher.encrypt(&input.bytes)?;
    let object_key = format!("voices/{}.bin", Uuid::new_v4());
    state.object_store.put(&object_key, &cipher_text)?;

    let reference = VoiceRef {
        duration_ms: input.duration_ms,
        mime: input.mime.clone(),
        size: input.bytes.len() as i64,
        object_key: object_key.clone(),
    };
    let view = match state
        .service
        .send_voice_ref(&conv_id, &reference, input.reply_to.as_deref())
    {
        Ok(view) => view,
        Err(err) => {
            let _ = state.object_store.delete(&object_key);
            return Err(err.into());
        }
    };
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

#[tauri::command]
pub fn get_voice(
    state: State<'_, AppState>,
    conv_id: String,
    msg_id: String,
) -> Result<Vec<u8>, ErrorPayload> {
    let view = state
        .service
        .list_messages(&conv_id, 200)?
        .into_iter()
        .find(|message| message.msg_id == msg_id)
        .ok_or(ImError::NotFound)?;
    let voice = view.voice.ok_or(ImError::NotFound)?;
    let cipher_text = state.object_store.get(&voice.object_key)?;
    state.cipher.decrypt(&cipher_text).map_err(Into::into)
}

#[tauri::command]
pub fn recall_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    msg_id: String,
) -> Result<MessageView, ErrorPayload> {
    let view = state.service.recall_message(&conv_id, &msg_id)?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

#[tauri::command]
pub fn mark_read(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
) -> Result<Vec<Conversation>, ErrorPayload> {
    state.service.mark_read(&conv_id)?;
    let conversations = state.service.list_conversations()?;
    app.emit(EVENT_CONVERSATIONS, conversations.clone())
        .map_err(|_| emit_failure())?;
    Ok(conversations)
}

#[tauri::command]
pub fn confirm_message(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    msg_id: String,
) -> Result<MessageView, ErrorPayload> {
    state.service.confirm_message(&conv_id, &msg_id)?;
    let messages = state.service.list_messages(&conv_id, 200)?;
    let view = messages
        .into_iter()
        .find(|m| m.msg_id == msg_id)
        .ok_or_else(|| ErrorPayload::from(ImError::NotFound))?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id,
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;
    Ok(view)
}

/// 本地演示：模拟对端发来一条消息并触发同步。生产版本由 WSS 推送替代。
#[tauri::command]
pub fn demo_peer_reply(
    app: AppHandle,
    state: State<'_, AppState>,
    conv_id: String,
    text: String,
) -> Result<MessageView, ErrorPayload> {
    let demo = state
        .demo_transport
        .as_ref()
        .ok_or_else(|| ErrorPayload::from(ImError::Unauthorized))?;
    demo.inject_text(&conv_id, "student_9", &text)?;
    let fresh = state.service.sync(&conv_id, 100)?;
    let view = fresh
        .into_iter()
        .last()
        .ok_or_else(|| ErrorPayload::from(ImError::NotFound))?;
    app.emit(
        EVENT_MESSAGE,
        MessageBatchEvent {
            conv_id: conv_id.clone(),
            messages: vec![view.clone()],
            silent: false,
        },
    )
    .map_err(|_| emit_failure())?;

    let conversations = state.service.list_conversations()?;
    app.emit(EVENT_CONVERSATIONS, conversations)
        .map_err(|_| emit_failure())?;
    Ok(view)
}
