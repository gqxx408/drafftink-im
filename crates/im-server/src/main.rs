use std::{env, error::Error, net::SocketAddr, sync::Arc};

use im_server::{admin, serve, AuthConfig, PgRedisStore, ServerState};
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

    let database_url = env::var("DATABASE_URL").ok();
    let redis_url = env::var("REDIS_URL").ok();
    let (state, backend) = match (database_url, redis_url) {
        (Some(database_url), Some(redis_url)) => {
            println!("[im-server] backend: PostgreSQL + Redis");
            let store = Arc::new(PgRedisStore::connect(&database_url, &redis_url).await?);
            bootstrap_user(store.as_ref()).await;
            (
                ServerState::with_auth(store, im_server_uuid(), auth.clone()),
                "pg_redis",
            )
        }
        (None, None) => {
            println!(
                "[im-server] backend: in-memory (set DATABASE_URL + REDIS_URL for persistence)"
            );
            (
                ServerState::with_auth(
                    Arc::new(im_server::InMemoryStore::default()),
                    im_server_uuid(),
                    auth.clone(),
                ),
                "memory",
            )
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
