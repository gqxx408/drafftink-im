//! Tauri 组装层：唯一允许知道具体 adapter、路径和事件的地方。

use std::{error::Error, fs, path::Path, sync::Arc, time::Duration};

use im_core::ImService;
use im_crypto::Aes256GcmCipher;
use im_ports::{ImError, KeyStore, MessageBatchEvent, ObjectStore, ReceiptKind, Transport};
use im_protocol::{frame_cmd, Cmd};
use im_storage_object::{LocalCipherObjectStore, PresignedObjectStore};
use im_storage_sqlite::SqliteMessageStore;
use im_transport::{ConnectionState, LoopbackTransport, TlsOptions, WsTransport};
use tauri::{AppHandle, Builder, Emitter, Manager};

mod commands;
mod keystore;
mod state;

type TransportBundle = (
    Arc<dyn Transport>,
    Option<Arc<LoopbackTransport>>,
    Option<Arc<WsTransport>>,
);

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    Builder::default()
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            fs::create_dir_all(&data_dir)?;

            // 演示阶段把密钥放在应用私有目录；生产应替换成系统 Keychain / Credential Store。
            // 密钥不写日志、不进错误、不随 DTO 传给前端。
            let key = load_or_create_key(&data_dir.join("im.key"))?;
            let cipher = Arc::new(Aes256GcmCipher::new(key));
            let store = Arc::new(SqliteMessageStore::open(data_dir.join("im.sqlite3"))?);

            // 登录会话（user_id + token）以 KEK 加密落盘；身份不再写死。
            let auth = commands::load_auth_session(&data_dir, &cipher);
            let identity = auth
                .as_ref()
                .map(|session| session.user_id.clone())
                .or_else(|| {
                    std::env::var("IM_USER_ID")
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                })
                .unwrap_or_else(|| "teacher_1".to_owned());

            // 优先级：环境变量 > 用户在启动弹窗保存的配置 > loopback 离线演示。
            let server_url = std::env::var("IM_SERVER_URL")
                .ok()
                .filter(|url| !url.trim().is_empty())
                .or_else(|| {
                    fs::read_to_string(data_dir.join("server-url.txt"))
                        .ok()
                        .map(|url| url.trim().to_owned())
                        .filter(|url| !url.is_empty())
                });
            let (transport, demo_transport, ws_transport): TransportBundle = match server_url {
                Some(url) => {
                    let device_id = std::env::var("IM_DEVICE_ID")
                        .unwrap_or_else(|_| format!("desktop-{}", std::process::id()));
                    let token = auth.as_ref().map(|session| session.token.clone());
                    let ws = Arc::new(WsTransport::connect_with_options(
                        url,
                        &identity,
                        &device_id,
                        token,
                        tls_options_for(&data_dir),
                    )?);
                    (ws.clone(), None, Some(ws))
                }
                None => {
                    let loopback = Arc::new(LoopbackTransport::new(cipher.clone()));
                    (loopback.clone(), Some(loopback), None)
                }
            };

            // WSS 模式启用会话密钥仓（服务端托管密钥经 TLS 下发后加密落盘）；
            // 离线演示保持全局密钥，兼容旧数据回放。
            let key_store: Option<Arc<dyn KeyStore>> = if ws_transport.is_some() {
                Some(Arc::new(keystore::open(
                    data_dir.join("im.keys.sqlite3"),
                    cipher.clone(),
                )?))
            } else {
                None
            };

            // WSS 模式：对象存储凭据只留在服务端，客户端用短期预签名 URL + 对象级密钥读写；
            // 离线演示用设备密钥加密的内存存储。客户端不再读取 IM_OBJECT_* 凭据。
            let object_store: Arc<dyn ObjectStore> = match ws_transport.clone() {
                Some(ws) => Arc::new(PresignedObjectStore::new(ws, cipher.clone())),
                None => Arc::new(LocalCipherObjectStore::new(cipher.clone())),
            };

            let mut service = ImService::new(store, Arc::new(transport), cipher.clone(), identity);
            if let Some(ws) = ws_transport.clone() {
                service = service
                    .with_group_admin(ws.clone())
                    .with_conversation_catalog(ws.clone())
                    .with_org_directory(ws);
            }
            if let Some(ks) = key_store.clone() {
                service = service.with_key_store(ks);
            }
            let service = Arc::new(service);

            if let Some(ws) = ws_transport.clone() {
                spawn_push_worker(app.handle().clone(), service.clone(), ws);
            }

            app.manage(state::AppState {
                service,
                key_store,
                object_store,
                demo_transport,
                ws_transport,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::server_url,
            commands::set_server_url,
            commands::auth_state,
            commands::login,
            commands::logout,
            commands::bootstrap,
            commands::create_group,
            commands::invite_members,
            commands::leave_group,
            commands::group_members,
            commands::list_users,
            commands::org_directory,
            commands::open_single_chat,
            commands::list_conversations,
            commands::list_messages,
            commands::sync_conversation,
            commands::send_text,
            commands::send_attachment,
            commands::get_attachment,
            commands::send_forward,
            commands::send_file_card,
            commands::send_whiteboard_card,
            commands::send_voice,
            commands::get_voice,
            commands::recall_message,
            commands::mark_read,
            commands::confirm_message,
            commands::demo_peer_reply,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run tauri application");
}

/// 连接恢复后的离线补拉：同步会话目录与会话密钥，并逐会话按 cursor 拉增量。
/// 拉取到的消息按 silent=true 落库并 emit，避免离线期间堆积消息重复提醒。
fn catch_up_after_reconnect(app: &AppHandle, service: &Arc<state::AppService>) {
    if service.sync_conversations().is_ok() {
        if let Some(app_state) = app.try_state::<state::AppState>() {
            let _ = commands::sync_session_keys(&app_state);
        }
        if let Ok(conversations) = service.list_conversations() {
            for conv in conversations {
                if let Ok(fresh) = service.sync(&conv.conv_id, 100) {
                    if !fresh.is_empty() {
                        let _ = app.emit(
                            commands::EVENT_MESSAGE,
                            MessageBatchEvent {
                                conv_id: conv.conv_id.clone(),
                                messages: fresh,
                                silent: true,
                            },
                        );
                    }
                }
            }
            if let Ok(conversations) = service.list_conversations() {
                let _ = app.emit(commands::EVENT_CONVERSATIONS, conversations);
            }
        }
    }
}

/// 服务端推送帧与连接状态 -> 本地落库 -> emit 给 Vue 的桥接线程。
fn spawn_push_worker(app: AppHandle, service: Arc<state::AppService>, ws: Arc<WsTransport>) {
    std::thread::Builder::new()
        .name("im-push-worker".to_owned())
        .spawn(move || loop {
            match ws.try_recv_connection() {
                Some(ConnectionState::Connected) => {
                    let _ = app.emit(
                        commands::EVENT_CONNECTION,
                        commands::ConnectionStateDto { connected: true },
                    );
                    catch_up_after_reconnect(&app, &service);
                }
                Some(ConnectionState::Disconnected) => {
                    let _ = app.emit(
                        commands::EVENT_CONNECTION,
                        commands::ConnectionStateDto { connected: false },
                    );
                }
                None => {}
            }
            match ws.try_recv_push() {
                Some(frame) => match frame_cmd(&frame) {
                    Cmd::PushMessage => {
                        let conv_id = frame.conv_id.clone();
                        if let Ok(fresh) = service.sync(&conv_id, 100) {
                            // 若因密钥刚轮换而出现占位消息，立即 KeySync 后重新解密展示。
                            let fresh = if fresh.iter().any(|m| m.undecryptable) {
                                if let Some(app_state) = app.try_state::<state::AppState>() {
                                    let _ = commands::sync_session_keys(&app_state);
                                }
                                service.list_messages(&conv_id, 100).unwrap_or(fresh)
                            } else {
                                fresh
                            };
                            if !fresh.is_empty() {
                                let _ = app.emit(
                                    commands::EVENT_MESSAGE,
                                    MessageBatchEvent {
                                        conv_id: conv_id.clone(),
                                        messages: fresh,
                                        silent: frame.silent,
                                    },
                                );
                            }
                            if let Ok(conversations) = service.list_conversations() {
                                let _ = app.emit(commands::EVENT_CONVERSATIONS, conversations);
                            }
                        }
                    }
                    Cmd::PushReceipt => {
                        if let Ok(kind) = ReceiptKind::from_i64(frame.receipt_kind as i64) {
                            if let Ok(view) = service.apply_receipt(
                                &frame.conv_id,
                                &frame.msg_id,
                                &frame.sender_id,
                                kind,
                                frame.timestamp,
                            ) {
                                let _ = app.emit(
                                    commands::EVENT_MESSAGE,
                                    MessageBatchEvent {
                                        conv_id: frame.conv_id.clone(),
                                        messages: vec![view],
                                        silent: frame.silent,
                                    },
                                );
                            }
                        }
                    }
                    Cmd::PushConversations => {
                        // 建群/邀请/退群后：同步会话目录（含 join）、轮换后的会话密钥，再刷新界面。
                        if let Ok(conversations) = service
                            .sync_conversations()
                            .and_then(|_| service.list_conversations())
                        {
                            let _ = app.emit(commands::EVENT_CONVERSATIONS, conversations);
                        }
                        if let Some(app_state) = app.try_state::<state::AppState>() {
                            let _ = commands::sync_session_keys(&app_state);
                        }
                    }
                    _ => {}
                },
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        })
        .expect("failed to spawn push worker");
}

/// 客户端 TLS 策略：环境变量优先（IM_TLS_CA_CERT / IM_TLS_CERT_SHA256 / IM_TLS_INSECURE），
/// 否则尝试应用数据目录下的 tls-ca.pem（学校 CA 或服务端导出的自签 CA）。
pub(crate) fn tls_options_for(data_dir: &Path) -> TlsOptions {
    let mut options = TlsOptions::from_env();
    if options.ca_pem.is_none() && !options.insecure {
        if let Ok(pem) = fs::read(data_dir.join("tls-ca.pem")) {
            if !pem.is_empty() {
                options.ca_pem = Some(pem);
            }
        }
    }
    options
}

pub(crate) fn load_or_create_key(path: &Path) -> Result<[u8; 32], Box<dyn Error>> {
    if path.exists() {
        let bytes = fs::read(path)?;
        if bytes.len() != 32 {
            return Err(Box::new(ImError::Crypto));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        return Ok(key);
    }

    let key = Aes256GcmCipher::generate_key();
    fs::write(path, key)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
}
