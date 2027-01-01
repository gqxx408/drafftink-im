//! 内嵌 HTTP 控制台：只读查看服务端状态、会话、消息与在线路由。
//! 服务端不解密消息内容，页面只展示密文字节数。

use std::{sync::Arc, time::Instant};

use axum::{
    extract::{Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use im_ports::ConversationKind;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

use crate::{auth, store::ServerState, AuthConfig, ImError};

const INDEX_HTML: &str = include_str!("../admin/index.html");

#[derive(Clone)]
struct AdminState {
    state: ServerState,
    token: Arc<String>,
    backend: Arc<str>,
    started: Arc<Instant>,
    auth: Arc<AuthConfig>,
}

#[derive(Serialize)]
struct Overview {
    backend: String,
    node_id: String,
    uptime_secs: u64,
    conversations: usize,
    messages: usize,
    users: usize,
    online_devices: usize,
}

#[derive(Serialize)]
struct ConversationView {
    conv_id: String,
    title: String,
    kind: &'static str,
    max_seq: i64,
    last_msg_at: i64,
    members: usize,
}

#[derive(Serialize)]
struct MessageView {
    msg_id: String,
    conv_id: String,
    seq: i64,
    sender_id: String,
    msg_type: i32,
    status: String,
    send_at: i64,
    content_bytes: usize,
    reply_to: Option<String>,
}

#[derive(Serialize)]
struct RouteView {
    user_id: String,
    device_id: String,
    node_id: String,
    conn_id: String,
    last_seen: i64,
}

#[derive(Deserialize)]
struct MessagesQuery {
    conv_id: String,
    limit: Option<i64>,
}

async fn require_auth(State(admin): State<AdminState>, req: Request, next: Next) -> Response {
    let expected = format!("Bearer {}", admin.token);
    let authorized = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == expected);
    if !authorized {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    next.run(req).await
}

fn api_error(_: ImError) -> (StatusCode, String) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal error".to_owned(),
    )
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn overview(State(admin): State<AdminState>) -> Result<Json<Overview>, (StatusCode, String)> {
    let conversations = admin
        .state
        .store()
        .list_conversations()
        .await
        .map_err(api_error)?;
    let users = admin.state.store().list_users().await.map_err(api_error)?;
    let mut messages = 0usize;
    let mut online_devices = 0usize;
    for conv in &conversations {
        messages += admin
            .state
            .store()
            .list_messages(&conv.conv_id, 1000)
            .await
            .map_err(api_error)?
            .len();
    }
    for user in &users {
        online_devices += admin
            .state
            .store()
            .route_targets(user)
            .await
            .map_err(api_error)?
            .len();
    }
    Ok(Json(Overview {
        backend: admin.backend.to_string(),
        node_id: admin.state.node_id.clone(),
        uptime_secs: admin.started.elapsed().as_secs(),
        conversations: conversations.len(),
        messages,
        users: users.len(),
        online_devices,
    }))
}

async fn conversations(
    State(admin): State<AdminState>,
) -> Result<Json<Vec<ConversationView>>, (StatusCode, String)> {
    let conversations = admin
        .state
        .store()
        .list_conversations()
        .await
        .map_err(api_error)?;
    let mut result = Vec::with_capacity(conversations.len());
    for conv in conversations {
        let members = admin
            .state
            .store()
            .conversation_members(&conv.conv_id)
            .await
            .map_err(api_error)?
            .len();
        result.push(ConversationView {
            conv_id: conv.conv_id.clone(),
            title: conv.title,
            kind: match conv.kind {
                ConversationKind::Single => "single",
                ConversationKind::Group => "group",
            },
            max_seq: conv.max_seq,
            last_msg_at: conv.last_msg_at,
            members,
        });
    }
    Ok(Json(result))
}

async fn messages(
    State(admin): State<AdminState>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<Vec<MessageView>>, (StatusCode, String)> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let messages = admin
        .state
        .store()
        .list_messages(&query.conv_id, limit)
        .await
        .map_err(api_error)?;
    Ok(Json(
        messages
            .into_iter()
            .map(|msg| MessageView {
                msg_id: msg.msg_id,
                conv_id: msg.conv_id,
                seq: msg.seq,
                sender_id: msg.sender_id,
                msg_type: msg.msg_type,
                status: format!("{:?}", msg.status).to_lowercase(),
                send_at: msg.send_at,
                content_bytes: msg.content.len(),
                reply_to: msg.reply_to,
            })
            .collect(),
    ))
}

async fn routes(
    State(admin): State<AdminState>,
) -> Result<Json<Vec<RouteView>>, (StatusCode, String)> {
    let users = admin.state.store().list_users().await.map_err(api_error)?;
    let mut result = Vec::new();
    for user in users {
        for target in admin
            .state
            .store()
            .route_targets(&user)
            .await
            .map_err(api_error)?
        {
            result.push(RouteView {
                user_id: target.user_id,
                device_id: target.device_id,
                node_id: target.node_id,
                conn_id: target.conn_id,
                last_seen: target.last_seen,
            });
        }
    }
    result.sort_by_key(|route| std::cmp::Reverse(route.last_seen));
    Ok(Json(result))
}

/// 启动控制台 HTTP 服务；与 WSS 共用同一个 ServerState。
pub async fn serve(
    listener: TcpListener,
    state: ServerState,
    token: String,
    backend: &'static str,
    auth: AuthConfig,
) -> Result<(), ImError> {
    let admin = AdminState {
        state,
        token: Arc::new(token),
        backend: Arc::from(backend),
        started: Arc::new(Instant::now()),
        auth: Arc::new(auth),
    };
    // 登录端点必须公开：客户端用账号口令换取 token，其余接口仍需 Bearer。
    let public = Router::new()
        .route("/auth/login", post(auth_login))
        .with_state(admin.clone());
    let protected = Router::new()
        .route("/", get(index))
        .route("/api/overview", get(overview))
        .route("/api/conversations", get(conversations))
        .route("/api/messages", get(messages))
        .route("/api/routes", get(routes))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/org", get(get_org))
        .with_state(admin.clone())
        .layer(middleware::from_fn_with_state(admin, require_auth));

    axum::serve(listener, public.merge(protected))
        .await
        .map_err(|_| ImError::Transport)
}

#[derive(Deserialize)]
struct LoginBody {
    user_id: String,
    password: String,
}

#[derive(Serialize)]
struct LoginResponse {
    token: String,
    user_id: String,
}

async fn auth_login(
    State(admin): State<AdminState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<LoginResponse>, (StatusCode, String)> {
    let Some(secret) = admin.auth.secret.as_deref() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "auth disabled: set IM_AUTH_SECRET".to_owned(),
        ));
    };
    admin
        .state
        .store()
        .verify_login(&body.user_id, &body.password)
        .await
        .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid credentials".to_owned()))?;
    let token =
        auth::issue_token(secret, &body.user_id, admin.auth.token_ttl_secs).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "token issue failed".to_owned(),
            )
        })?;
    Ok(Json(LoginResponse {
        token,
        user_id: body.user_id,
    }))
}

#[derive(Deserialize)]
struct CreateUserBody {
    user_id: String,
    display_name: Option<String>,
    password: String,
    role: Option<String>,
}

async fn create_user(
    State(admin): State<AdminState>,
    Json(body): Json<CreateUserBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    admin
        .state
        .store()
        .ensure_user(
            &body.user_id,
            body.display_name.as_deref().unwrap_or(""),
            &body.password,
            body.role.as_deref().unwrap_or("teacher"),
        )
        .await
        .map_err(|err| (StatusCode::BAD_REQUEST, err.code().to_owned()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn list_users(
    State(admin): State<AdminState>,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let users = admin.state.store().list_users().await.map_err(api_error)?;
    Ok(Json(
        users
            .into_iter()
            .map(|user| serde_json::json!({ "userId": user }))
            .collect(),
    ))
}

async fn get_org(
    State(admin): State<AdminState>,
) -> Result<Json<im_ports::OrgSnapshot>, (StatusCode, String)> {
    let snapshot = admin
        .state
        .store()
        .org_snapshot()
        .await
        .map_err(api_error)?;
    Ok(Json(snapshot))
}
