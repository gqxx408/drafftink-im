use std::{env, error::Error, net::SocketAddr, sync::Arc};

use im_server::{
    admin, serve, store::ServerStore, AuthConfig, ObjectPresigner, PgRedisStore, ServerState,
};
use im_storage_object::S3ObjectStore;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let addr = env::var("IM_SERVER_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:9443".to_owned())
        .parse::<SocketAddr>()?;
    let listener = TcpListener::bind(addr).await?;

    let auth = AuthConfig::from_env();
    if auth.enforced() {
        println!(
            "[im-server] auth: enforced (token ttl {}s)",
            auth.token_ttl_secs
        );
    } else {
        eprintln!(
            "[im-server] auth: DISABLED (compat mode trusts self-reported sender_id); \
             set IM_AUTH_SECRET to enforce login"
        );
    }

    // 对象存储凭据只留在服务端：客户端通过 ObjectGrant 申请短期预签名 URL。
    let object_presigner = build_object_presigner();

    let database_url = env::var("DATABASE_URL").ok();
    let redis_url = env::var("REDIS_URL").ok();
    let (state, backend) = match (database_url, redis_url) {
        (Some(database_url), Some(redis_url)) => {
            println!("[im-server] backend: PostgreSQL + Redis");
            let store = Arc::new(PgRedisStore::connect(&database_url, &redis_url).await?);
            bootstrap_user(store.as_ref()).await;
            bootstrap_org(store.as_ref()).await;
            let mut state = ServerState::with_auth(store, im_server_uuid(), auth.clone());
            if let Some(presigner) = object_presigner {
                state = state.with_object_presigner(presigner);
            }
            (state, "pg_redis")
        }
        (None, None) => {
            println!(
                "[im-server] backend: in-memory (set DATABASE_URL + REDIS_URL for persistence)"
            );
            let mut state = ServerState::with_auth(
                Arc::new(im_server::InMemoryStore::default()),
                im_server_uuid(),
                auth.clone(),
            );
            if let Some(presigner) = object_presigner {
                state = state.with_object_presigner(presigner);
            }
            (state, "memory")
        }
        _ => return Err("DATABASE_URL and REDIS_URL must be set together".into()),
    };

    let admin_addr = env::var("IM_ADMIN_ADDR")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let admin_token = env::var("IM_ADMIN_TOKEN").unwrap_or_default();
    if let Some(addr) = admin_addr {
        if admin_token.trim().is_empty() {
            eprintln!("[im-server] admin console disabled: set IM_ADMIN_TOKEN to enable");
        } else {
            let admin_listener = TcpListener::bind(addr).await?;
            let admin_url = format!("http://{}", admin_listener.local_addr()?);
            let admin_state = state.clone();
            let token = admin_token;
            tokio::spawn(async move {
                if let Err(err) =
                    admin::serve(admin_listener, admin_state, token, backend, auth).await
                {
                    eprintln!("[im-server] admin console failed: {err:?}");
                }
            });
            println!("[im-server] admin console listening on {admin_url}");
        }
    }

    println!(
        "[im-server] WSS listening on wss://{}",
        listener.local_addr()?
    );
    serve(listener, state).await?;
    Ok(())
}

fn im_server_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 组织架构幂等导入：`IM_BOOTSTRAP_ORG` 指向 OrgSnapshot JSON 文件
/// （`{ "units": [...], "members": [...] }`），便于按学籍/组织架构初始化通讯录。
async fn bootstrap_org(store: &PgRedisStore) {
    let Some(path) = env::var("IM_BOOTSTRAP_ORG")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return;
    };
    match std::fs::read_to_string(path.trim()) {
        Ok(json) => match serde_json::from_str::<im_ports::OrgSnapshot>(&json) {
            Ok(snapshot) => match store.ensure_org(&snapshot).await {
                Ok(()) => println!(
                    "[im-server] org bootstrap ready: {} units, {} members",
                    snapshot.units.len(),
                    snapshot.members.len()
                ),
                Err(_) => eprintln!("[im-server] org bootstrap failed"),
            },
            Err(_) => eprintln!("[im-server] org bootstrap: invalid OrgSnapshot JSON"),
        },
        Err(_) => eprintln!("[im-server] org bootstrap: cannot read {}", path.trim()),
    }
}

/// 服务端对象存储预签名器：仅当 `IM_OBJECT_ENDPOINT` 等变量齐全时启用。
fn build_object_presigner() -> Option<Arc<dyn ObjectPresigner>> {
    let endpoint = env::var("IM_OBJECT_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty());
    if endpoint.is_none() {
        eprintln!(
            "[im-server] object storage: disabled (set IM_OBJECT_* to enable presigned uploads/downloads)"
        );
        return None;
    }
    match S3ObjectStore::from_env() {
        Ok(store) => {
            match store.ensure_bucket() {
                Ok(()) => println!("[im-server] object storage: bucket ready"),
                Err(_) => eprintln!("[im-server] object storage: ensure bucket failed"),
            }
            println!("[im-server] object storage: presigned URL grants enabled");
            Some(Arc::new(store) as Arc<dyn ObjectPresigner>)
        }
        Err(_) => {
            eprintln!("[im-server] object storage: IM_OBJECT_* incomplete, grants disabled");
            None
        }
    }
}

/// 容器/开发部署的一键开户：IM_BOOTSTRAP_USER + IM_BOOTSTRAP_PASSWORD。
/// 重复启动幂等（重置展示名/角色/口令）。
async fn bootstrap_user(store: &PgRedisStore) {
    let Some(user_id) = env::var("IM_BOOTSTRAP_USER")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return;
    };
    let Some(password) = env::var("IM_BOOTSTRAP_PASSWORD")
        .ok()
        .filter(|value| !value.is_empty())
    else {
        eprintln!("[im-server] IM_BOOTSTRAP_USER set but IM_BOOTSTRAP_PASSWORD missing; skip");
        return;
    };
    let display_name = env::var("IM_BOOTSTRAP_NAME").unwrap_or_else(|_| user_id.clone());
    let role = env::var("IM_BOOTSTRAP_ROLE").unwrap_or_else(|_| "teacher".to_owned());
    match store
        .ensure_user(&user_id, &display_name, &password, &role)
        .await
    {
        Ok(()) => println!("[im-server] bootstrap user ready: {user_id}"),
        Err(err) => eprintln!("[im-server] bootstrap user failed: {}", err.code()),
    }
}
