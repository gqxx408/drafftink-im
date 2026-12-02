use std::{env, error::Error, net::SocketAddr, sync::Arc};

use im_server::{serve, PgRedisStore, ServerState};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let addr = env::var("IM_SERVER_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:9443".to_owned())
        .parse::<SocketAddr>()?;
    let listener = TcpListener::bind(addr).await?;

    let database_url = env::var("DATABASE_URL").ok();
    let redis_url = env::var("REDIS_URL").ok();
    let state = match (database_url, redis_url) {
        (Some(database_url), Some(redis_url)) => {
            println!("[im-server] backend: PostgreSQL + Redis");
            ServerState::new(Arc::new(PgRedisStore::connect(&database_url, &redis_url).await?))
        }
        (None, None) => {
            println!("[im-server] backend: in-memory (set DATABASE_URL + REDIS_URL for persistence)");
            ServerState::default()
        }
        _ => return Err("DATABASE_URL and REDIS_URL must be set together".into()),
    };

    println!("[im-server] WSS listening on wss://{}", listener.local_addr()?);
    serve(listener, state).await?;
    Ok(())
}
