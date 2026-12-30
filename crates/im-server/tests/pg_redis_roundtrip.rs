//! PG + Redis 后端端到端测试。
//!
//! 默认跳过（本机没有 Docker/PG/Redis 时仍可跑完整 release 验证）。
//! 启动 docker compose 后设置两个环境变量即可启用：
//!   IM_TEST_DATABASE_URL=postgres://im:im_dev_password@127.0.0.1:5432/im
//!   IM_TEST_REDIS_URL=redis://127.0.0.1:6379

use std::{
    net::TcpListener as StdTcpListener,
    sync::Arc,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use im_ports::{GroupAdmin, ImError, Message, MessageStatus, ReceiptKind, Transport};
use im_server::{serve, PgRedisStore, ServerState};
use im_transport::WsTransport;
use tokio::net::TcpListener;

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

#[test]
fn pg_redis_wss_send_pull_receipt_and_route() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run PG/Redis test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let db_for_server = database_url.clone();
    let rd_for_server = redis_url.clone();

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let store = Arc::new(
                PgRedisStore::connect(&db_for_server, &rd_for_server)
                    .await
                    .expect("connect PG/Redis"),
            );
            let listener = TcpListener::from_std(listener).unwrap();
            serve(listener, ServerState::new(store)).await.unwrap();
        });
    });

    let user = "pg_teacher";
    let device = "desktop-pg";
    let transport = WsTransport::connect(format!("wss://{addr}"), user, device).unwrap();

    let suffix = unique_suffix();
    let msg = Message {
        msg_id: format!("pg-msg-{suffix}"),
        conv_id: format!("pg_conv_{suffix}"),
        seq: 0,
        sender_id: user.to_owned(),
        client_msg_id: format!("pg-client-{suffix}"),
        msg_type: 1,
        content: vec![9, 8, 7],
        status: MessageStatus::Sending,
        send_at: 2026,
        reply_to: None,
    };

    let ack = transport.send_message(&msg).unwrap();
    assert_eq!(ack.seq, 1);
    assert_eq!(ack.at, 2026);

    // PG 幂等：重试返回同一序号。
    let retry = transport.send_message(&msg).unwrap();
    assert_eq!(retry.seq, 1);

    let pulled = transport.pull(&msg.conv_id, 0, 10).unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].content, msg.content);

    transport
        .send_receipt(&msg.conv_id, &msg.msg_id, user, ReceiptKind::Confirmed, 1)
        .unwrap();

    // Redis 路由：用户 -> 设备集合应包含当前连接。
    let redis_check = redis_url.clone();
    let user_check = user.to_owned();
    let device_check = device.to_owned();
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let client = redis::Client::open(redis_check).unwrap();
            let mut conn = client.get_multiplexed_async_connection().await.unwrap();
            let entries: Vec<(String, String)> = redis::cmd("HGETALL")
                .arg(format!("im:route:{user_check}"))
                .query_async(&mut conn)
                .await
                .unwrap();
            assert!(entries.iter().any(|(device, _)| device == &device_check));
        });
    })
    .join()
    .unwrap();
}

#[test]
fn pg_redis_wss_group_create_invite_and_membership() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run group test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let db_for_server = database_url.clone();
    let rd_for_server = redis_url.clone();

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let store = Arc::new(
                PgRedisStore::connect(&db_for_server, &rd_for_server)
                    .await
                    .expect("connect PG/Redis"),
            );
            let listener = TcpListener::from_std(listener).unwrap();
            serve(listener, ServerState::new(store)).await.unwrap();
        });
    });

    let owner = WsTransport::connect(format!("wss://{addr}"), "g_owner", "dev-g-owner").unwrap();
    let member = WsTransport::connect(format!("wss://{addr}"), "g_member", "dev-g-member").unwrap();
    let stranger =
        WsTransport::connect(format!("wss://{addr}"), "g_stranger", "dev-g-stranger").unwrap();

    let suffix = unique_suffix();
    let info = owner
        .create_group("三年级教研组", &["g_member".into()])
        .unwrap();
    assert_eq!(info.title, "三年级教研组");
    assert_eq!(info.owner_id, "g_owner");
    assert!(info.conv_id.starts_with("g_"));
    assert_eq!(
        info.members,
        vec!["g_member".to_owned(), "g_owner".to_owned()]
    );

    let msg = Message {
        msg_id: format!("grp-msg-{suffix}"),
        conv_id: info.conv_id.clone(),
        seq: 0,
        sender_id: "g_owner".into(),
        client_msg_id: format!("grp-client-{suffix}"),
        msg_type: 1,
        content: vec![1, 2, 3],
        status: MessageStatus::Sending,
        send_at: 2026,
        reply_to: None,
    };
    assert_eq!(owner.send_message(&msg).unwrap().seq, 1);
    assert_eq!(member.pull(&info.conv_id, 0, 10).unwrap().len(), 1);
    assert_eq!(
        stranger.pull(&info.conv_id, 0, 10).unwrap_err(),
        ImError::Unauthorized
    );

    let members = owner
        .invite_members(&info.conv_id, &["g_stranger".into()])
        .unwrap();
    assert_eq!(members.len(), 3);
    assert_eq!(stranger.pull(&info.conv_id, 0, 10).unwrap().len(), 1);

    assert_eq!(
        owner.leave_group(&info.conv_id).unwrap_err(),
        ImError::Conflict
    );
    member.leave_group(&info.conv_id).unwrap();
    assert_eq!(
        member.pull(&info.conv_id, 0, 10).unwrap_err(),
        ImError::Unauthorized
    );
}
