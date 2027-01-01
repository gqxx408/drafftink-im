//! Tauri 命令：请求—响应走 invoke，服务端主动下发走 emit。
//! 这里不写业务逻辑，只做参数校验、调用 im-core、事件分发。

use std::{fs, path::PathBuf, sync::Arc};

use im_crypto::Aes256GcmCipher;
use im_ports::{
    conv_id_from_object_key, object_key_for, AttachmentRef, Cipher, Conversation, ErrorPayload,
    FileCardPayload, ForwardPayload, GroupInfo, ImError, KeyStore, MessageBatchEvent, MessageView,
    ObjectGrant, ObjectOp, SessionKey, VoiceRef, WhiteboardCardPayload,
};
use im_transport::WsTransport;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::{load_or_create_key, state::AppState};

pub const EVENT_MESSAGE: &str = "im://message";
pub const EVENT_CONVERSATIONS: &str = "im://conversations";
pub const EVENT_CONNECTION: &str = "im://connection";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStateDto {
    pub connected: bool,
}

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

/// 解析生效的服务器地址：环境变量 > 配置文件；None 表示尚未配置。
pub fn resolved_server_url(app: &AppHandle) -> Result<Option<String>, ErrorPayload> {
    if let Ok(url) = std::env::var("IM_SERVER_URL") {
        if !url.trim().is_empty() {
            return Ok(Some(url.trim().to_owned()));
        }
    }
    let path = server_url_path(app)?;
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path).map_err(|_| ImError::Storage)?;
    let url = content.trim().to_owned();
    Ok((!url.is_empty()).then_some(url))
}

// ---------------------------------------------------------------------------
// 登录会话：user_id + token 以设备 KEK 加密落盘；重启后免密连接。
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub struct AuthSession {
    pub user_id: String,
    pub token: String,
}

fn auth_session_path(app: &AppHandle) -> Result<PathBuf, ErrorPayload> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("auth.json.enc"))
        .map_err(|_| ImError::Storage.into())
}

pub fn load_auth_session(
    data_dir: &std::path::Path,
    cipher: &Aes256GcmCipher,
) -> Option<AuthSession> {
    let bytes = fs::read(data_dir.join("auth.json.enc")).ok()?;
    let plain = cipher.decrypt(&bytes).ok()?;
    serde_json::from_slice(&plain).ok()
}

fn save_auth_session(
    data_dir: &std::path::Path,
    cipher: &Aes256GcmCipher,
    session: &AuthSession,
) -> Result<(), ErrorPayload> {
    let plain = serde_json::to_vec(session).map_err(|_| ImError::Storage)?;
    let sealed = cipher.encrypt(&plain)?;
    fs::write(data_dir.join("auth.json.enc"), sealed).map_err(|_| ImError::Storage)?;
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStateDto {
    pub logged_in: bool,
    pub user_id: Option<String>,
    pub server_url: Option<String>,
}

#[tauri::command]
pub fn auth_state(app: AppHandle) -> Result<AuthStateDto, ErrorPayload> {
    let session = auth_session(&app)?;
    let server_url = resolved_server_url(&app)?;
    Ok(AuthStateDto {
        logged_in: session.is_some(),
        user_id: session.map(|session| session.user_id),
        server_url,
    })
}

fn auth_session(app: &AppHandle) -> Result<Option<AuthSession>, ErrorPayload> {
    let cipher = auth_kek(app)?;
    let path = auth_session_path(app)?;
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|_| ImError::Storage)?;
    let plain = cipher.decrypt(&bytes)?;
    serde_json::from_slice(&plain)
        .map(Some)
        .map_err(|_| ImError::Storage.into())
}

/// 登录会话与密钥仓共用设备 KEK（im.key 派生的 cipher）。
fn auth_kek(app: &AppHandle) -> Result<Arc<Aes256GcmCipher>, ErrorPayload> {
    let data_dir = app.path().app_data_dir().map_err(|_| ImError::Storage)?;
    let key = load_or_create_key(&data_dir.join("im.key")).map_err(|_| ImError::Storage)?;
    Ok(Arc::new(Aes256GcmCipher::new(key)))
}

/// 口令登录：换取 token 并同步会话密钥，保存后重启以带身份重连。
#[tauri::command]
pub fn login(app: AppHandle, user_id: String, password: String) -> Result<(), ErrorPayload> {
    let user_id = user_id.trim().to_owned();
    if user_id.is_empty() || password.is_empty() {
        return Err(ImError::invalid_argument("credentials").into());
    }
    let url = resolved_server_url(&app)?.ok_or(ImError::NotFound)?;
    let data_dir = app.path().app_data_dir().map_err(|_| ImError::Storage)?;
    let tls = crate::tls_options_for(&data_dir);

    // 临时连接仅用于 Login 握手；成功后另起连接做 KeySync。
    let handshake = WsTransport::connect_with_options(
        &url,
        &user_id,
        format!("login-{}", std::process::id()),
        None,
        tls.clone(),
    )?;
    let token = handshake.login(&user_id, &password)?;

    save_auth_session(
        &data_dir,
        auth_kek(&app)?.as_ref(),
        &AuthSession {
            user_id: user_id.clone(),
            token: token.clone(),
        },
    )?;

    let keyed = WsTransport::connect_with_options(
        &url,
        &user_id,
        format!("keysync-{}", std::process::id()),
        Some(token),
        tls,
    )?;
    for entry in keyed.fetch_session_keys()? {
        store_session_key(&app, &entry)?;
    }
    app.restart()
}

#[tauri::command]
pub fn logout(app: AppHandle) -> Result<(), ErrorPayload> {
    let path = auth_session_path(&app)?;
    if path.exists() {
        fs::remove_file(path).map_err(|_| ImError::Storage)?;
    }
    app.restart()
}

/// 把服务端下发的会话密钥写入设备密钥仓。
fn store_session_key(app: &AppHandle, entry: &SessionKey) -> Result<(), ErrorPayload> {
    let data_dir = app.path().app_data_dir().map_err(|_| ImError::Storage)?;
    let kek = auth_kek(app)?;
    let store = crate::keystore::open(data_dir.join("im.keys.sqlite3"), kek)?;
    KeyStore::set_key(
        &store,
        &entry.conv_id,
        entry.epoch,
        &entry.key,
        entry.is_current,
    )?;
    Ok(())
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

    // 会话目录以服务端为准：发现他人建群/邀请的新会话，并自动 join。
    let conversations = state.service.sync_conversations()?;
    // KeySync 失败必须可见，不允许静默回退到设备全局密钥发出对端不可读的消息。
    if state.key_store.is_some() {
        sync_session_keys(&state)?;
    }
    let messages = state.service.list_messages(&single.conv_id, 200)?;
    Ok(BootstrapDto {
        me: state.service.me().to_owned(),
        active_conv_id: single.conv_id,
        demo_mode: state.demo_transport.is_some(),
        conversations,
        messages,
    })
}

/// 拉取本账号全部会话密钥并写入设备密钥仓；返回同步条数。
pub fn sync_session_keys(state: &AppState) -> Result<usize, ErrorPayload> {
    let Some(ws) = state.ws_transport.as_ref() else {
        return Ok(0);
    };
    let Some(key_store) = state.key_store.as_ref() else {
        return Ok(0);
    };
    let keys = ws.fetch_session_keys()?;
    let count = keys.len();
    for entry in keys {
        key_store.set_key(&entry.conv_id, entry.epoch, &entry.key, entry.is_current)?;
    }
    Ok(count)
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
        // 新群的会话密钥在服务端创建时生成，本端立即同步以免首条消息无法解密。
        if state.key_store.is_some() {
            sync_session_keys(&state)?;
        }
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

/// 组织架构与通讯录快照；支持按班级/教研组选人建群与发起单聊。
#[tauri::command]
pub fn org_directory(state: State<'_, AppState>) -> Result<im_ports::OrgSnapshot, ErrorPayload> {
    state.service.org_snapshot().map_err(Into::into)
}

/// 从通讯录发起单聊：先写本地会话并 join，再同步服务端会话目录。
#[tauri::command]
pub fn open_single_chat(
    app: AppHandle,
    state: State<'_, AppState>,
    peer_id: String,
    display_name: Option<String>,
) -> Result<String, ErrorPayload> {
    let peer_id = peer_id.trim();
    if peer_id.is_empty() || peer_id == state.service.me() {
        return Err(ImError::invalid_argument("peer_id").into());
    }
    let title = display_name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| peer_id.to_owned());
    let conv = state.service.ensure_single_conversation(peer_id, &title)?;
    if let Some(ws) = state.ws_transport.as_ref() {
        ws.join(&conv.conv_id)?;
    }
    let conversations = state.service.sync_conversations()?;
    app.emit(EVENT_CONVERSATIONS, conversations)
        .map_err(|_| emit_failure())?;
    Ok(conv.conv_id)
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
    // 顺带同步服务端会话目录，发现被邀请的新群与新单聊。
    let conversations = state.service.sync_conversations()?;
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

    // 对象存储适配器内部按对象级独立密钥加密后上传，服务端只见密文；
    // key 不含用户文件名，命名空间前缀 conv/{conv_id}/ 供服务端做成员授权。
    let object_key = object_key_for(&conv_id, "attachments", &format!("{}.bin", Uuid::new_v4()));
    state.object_store.put(&object_key, &input.bytes)?;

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
    // 对象存储适配器内部用对象级密钥解密，返回明文字节。
    state.object_store.get(&object_key).map_err(Into::into)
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
    // 转发携带附件/语音对象时，向服务端登记目标会话的读取授权（幂等，尽力而为）。
    if let Some(ws) = state.ws_transport.as_ref() {
        for item in &payload.items {
            if let Some(key) = item
                .attachment
                .as_ref()
                .and_then(|a| a.object_key.as_deref())
            {
                if conv_id_from_object_key(key).is_some() {
                    let _ = ws.grant(ObjectOp::Refer, &conv_id, key);
                }
            }
        }
    }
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
    let object_key = object_key_for(&conv_id, "voices", &format!("{}.bin", Uuid::new_v4()));
    state.object_store.put(&object_key, &input.bytes)?;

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
    state
        .object_store
        .get(&voice.object_key)
        .map_err(Into::into)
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
