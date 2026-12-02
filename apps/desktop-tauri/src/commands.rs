//! Tauri 命令：请求—响应走 invoke，服务端主动下发走 emit。
//! 这里不写业务逻辑，只做参数校验、调用 im-core、事件分发。

use im_ports::{
    Conversation, ErrorPayload, ImError, MessageBatchEvent, MessageView,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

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
) -> Result<MessageView, ErrorPayload> {
    // im-core 保证返回时已完成落库与 ACK；emit 严格排在 ACK 之后。
    let view = state.service.send_text(&conv_id, &text)?;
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
