use std::{env, error::Error, net::SocketAddr, sync::Arc};

use im_server::{admin, serve, PgRedisStore, ServerState};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let addr = env::var("IM_SERVER_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:9443".to_owned())
        .parse::<SocketAddr>()?;
    let listener = TcpListener::bind(addr).await?;

    let database_url = env::var("DATABASE_URL").ok();
    let redis_url = env::var("REDIS_URL").ok();
    let (state, backend) = match (database_url, redis_url) {
        (Some(database_url), Some(redis_url)) => {
            println!("[im-server] backend: PostgreSQL + Redis");
            (
                ServerState::new(Arc::new(
                    PgRedisStore::connect(&database_url, &redis_url).await?,
                )),
                "pg_redis",
            )
        }
        (None, None) => {
            println!(
                "[im-server] backend: in-memory (set DATABASE_URL + REDIS_URL for persistence)"
            );
            (ServerState::default(), "memory")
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
                if let Err(err) = admin::serve(admin_listener, admin_state, token, backend).await {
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
