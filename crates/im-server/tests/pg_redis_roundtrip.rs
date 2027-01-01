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

use im_ports::{
    Cipher, ConversationCatalog, GroupAdmin, ImError, Message, MessageStatus, ObjectGrant,
    ObjectOp, OrgDirectory, OrgMember, OrgSnapshot, OrgUnit, ReceiptKind, Transport,
};
use im_protocol::{frame_cmd, Cmd};
use im_server::{
    self_signed_tls, serve_with_config, store::ServerStore, PgRedisStore, ServerState,
};
use im_transport::{TlsOptions, WsTransport};
use tokio::net::TcpListener;

/// 生成一次性自签 CA+叶子，返回 (服务端配置, 客户端信任该 CA 的 TLS 选项)。
fn test_tls() -> (rustls::ServerConfig, TlsOptions) {
    let bundle = self_signed_tls().unwrap();
    (bundle.config, TlsOptions::with_ca_pem(bundle.ca_pem))
}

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
    let (server_config, tls) = test_tls();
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
            serve_with_config(listener, ServerState::new(store), server_config)
                .await
                .unwrap();
        });
    });

    let user = "pg_teacher";
    let device = "desktop-pg";
    let transport =
        WsTransport::connect_with_options(format!("wss://{addr}"), user, device, None, tls)
            .unwrap();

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
    let (server_config, tls) = test_tls();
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
            serve_with_config(listener, ServerState::new(store), server_config)
                .await
                .unwrap();
        });
    });

    let owner = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        "g_owner",
        "dev-g-owner",
        None,
        tls.clone(),
    )
    .unwrap();
    let member = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        "g_member",
        "dev-g-member",
        None,
        tls.clone(),
    )
    .unwrap();
    let stranger = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        "g_stranger",
        "dev-g-stranger",
        None,
        tls,
    )
    .unwrap();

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
    // 新成员 join_seq = 当前 max_seq=1，看不到入群前历史（seq=1）。
    assert!(stranger.pull(&info.conv_id, 0, 10).unwrap().is_empty());
    let msg2 = Message {
        msg_id: format!("grp-msg-2-{suffix}"),
        conv_id: info.conv_id.clone(),
        seq: 0,
        sender_id: "g_owner".into(),
        client_msg_id: format!("grp-client-2-{suffix}"),
        msg_type: 1,
        content: vec![4, 5, 6],
        status: MessageStatus::Sending,
        send_at: 2027,
        reply_to: None,
    };
    assert_eq!(owner.send_message(&msg2).unwrap().seq, 2);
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

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// 端到端验证：开户 → 口令登录 → 令牌握手 → 会话密钥下发 → 跨用户解密，
/// 以及强制模式下未认证连接被拒绝。
#[test]
fn pg_redis_wss_auth_login_keysync_and_decryption() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run auth test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (server_config, tls) = test_tls();

    let store_for_server =
        Arc::new(block_on(PgRedisStore::connect(&database_url, &redis_url)).unwrap());
    let store_for_test = Arc::clone(&store_for_server);

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            let state = ServerState::with_auth(
                store_for_server.clone(),
                format!("auth-node-{}", unique_suffix()),
                im_server::AuthConfig {
                    secret: Some("test-secret".into()),
                    token_ttl_secs: 3600,
                },
            );
            serve_with_config(listener, state, server_config)
                .await
                .unwrap();
        });
    });

    let suffix = unique_suffix();
    let alice = format!("auth_alice_{suffix}");
    let bob = format!("auth_bob_{suffix}");

    // 学校统一开户（幂等），随后口令登录换 token。
    block_on(async {
        store_for_test
            .ensure_user(&alice, "Alice", "pw-alice", "teacher")
            .await
            .unwrap();
        store_for_test
            .ensure_user(&bob, "Bob", "pw-bob", "student")
            .await
            .unwrap();
    });

    let conn_a = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        &alice,
        "dev-auth-a",
        None,
        tls.clone(),
    )
    .unwrap();
    let token_a = conn_a.login(&alice, "pw-alice").unwrap();
    assert!(!token_a.is_empty());

    // 用 token 重新连接：握手期完成身份绑定（模拟重启后的免密会话）。
    let conn_a = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        &alice,
        "dev-auth-a2",
        Some(token_a.clone()),
        tls.clone(),
    )
    .unwrap();
    let conn_b = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        &bob,
        "dev-auth-b",
        None,
        tls.clone(),
    )
    .unwrap();
    let token_b = conn_b.login(&bob, "pw-bob").unwrap();
    let conn_b = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        &bob,
        "dev-auth-b2",
        Some(token_b),
        tls.clone(),
    )
    .unwrap();

    let conv_id = format!("s_{alice}_{bob}");
    conn_a.join(&conv_id).unwrap();
    conn_b.join(&conv_id).unwrap();

    let keys_a = conn_a.fetch_session_keys().unwrap();
    let keys_b = conn_b.fetch_session_keys().unwrap();
    let key = keys_a
        .iter()
        .find(|entry| entry.conv_id == conv_id)
        .expect("conversation key for alice")
        .key
        .clone();
    assert_eq!(
        keys_b.iter().find(|e| e.conv_id == conv_id).unwrap().key,
        key,
        "same conversation must share the same server-managed key"
    );

    // Alice 用会话密钥加密后发送；Bob 用自己的密钥副本解密成功。
    let cipher = im_crypto::Aes256GcmCipher::new(im_crypto::Aes256GcmCipher::generate_key());
    let plain = b"hi bob, this is alice";
    let msg = Message {
        msg_id: format!("auth-msg-{suffix}"),
        conv_id: conv_id.clone(),
        seq: 0,
        sender_id: alice.clone(),
        client_msg_id: format!("auth-client-{suffix}"),
        msg_type: 1,
        content: cipher.encrypt_with_key(&key, plain).unwrap(),
        status: MessageStatus::Sending,
        send_at: 2026,
        reply_to: None,
    };
    let ack = conn_a.send_message(&msg).unwrap();
    assert_eq!(ack.seq, 1);

    let pulled = conn_b.pull(&conv_id, 0, 10).unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(
        cipher.decrypt_with_key(&key, &pulled[0].content).unwrap(),
        plain
    );

    // 强制模式：未登录连接冒充 alice 发消息被拒绝。
    let stranger = WsTransport::connect_with_options(
        format!("wss://{addr}"),
        &alice,
        "dev-stranger",
        None,
        tls,
    )
    .unwrap();
    let spoof = Message {
        msg_id: format!("spoof-{suffix}"),
        conv_id: conv_id.clone(),
        seq: 0,
        sender_id: alice.clone(),
        client_msg_id: format!("spoof-client-{suffix}"),
        msg_type: 1,
        content: b"spoof".to_vec(),
        status: MessageStatus::Sending,
        send_at: 2026,
        reply_to: None,
    };
    assert_eq!(
        stranger.send_message(&spoof).unwrap_err(),
        ImError::Unauthorized
    );
}

/// 并发首次 KeySync 不得因 conversation_keys 主键冲突而失败，且返回同一把密钥。
#[test]
fn pg_redis_concurrent_session_keys_are_idempotent() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!(
            "[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run concurrent keysync test"
        );
        return;
    };

    let store = block_on(PgRedisStore::connect(&database_url, &redis_url)).unwrap();
    let suffix = unique_suffix();
    let conv_id = format!("s_keysync_{suffix}_a_b");
    let user = format!("keysync_user_{suffix}");

    block_on(async {
        store
            .on_join(im_protocol::Frame {
                cmd: im_protocol::Cmd::Join as i32,
                conv_id: conv_id.clone(),
                sender_id: user.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        let (a, b) = tokio::join!(store.session_keys(&user), store.session_keys(&user));
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a, b);
        assert_eq!(a[0].conv_id, conv_id);
        assert_eq!(a[0].key.len(), 32);
    });
}

struct TestPresigner;

impl im_server::ObjectPresigner for TestPresigner {
    fn presign(&self, op: ObjectOp, object_key: &str, expires_in: i64) -> Result<String, ImError> {
        Ok(format!(
            "https://objects.test/{op:?}/{object_key}?exp={expires_in}"
        ))
    }
}

/// 端到端验证对象授权：成员可读写本会话前缀，非成员拒绝；
/// 转发登记（refer）后目标会话成员可读，非成员仍拒绝。凭据只在服务端。
#[test]
fn pg_redis_wss_object_grant_enforces_membership_and_refer() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run object grant test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (server_config, tls) = test_tls();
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
            let state = ServerState::new(store).with_object_presigner(
                Arc::new(TestPresigner) as Arc<dyn im_server::ObjectPresigner>
            );
            let listener = TcpListener::from_std(listener).unwrap();
            serve_with_config(listener, state, server_config)
                .await
                .unwrap();
        });
    });

    let suffix = unique_suffix();
    let conv_ab = format!("s_og_{suffix}_a_b");
    let conv_ac = format!("s_og_{suffix}_a_c");
    let connect = |user: &str, device: &str| {
        WsTransport::connect_with_options(format!("wss://{addr}"), user, device, None, tls.clone())
            .unwrap()
    };
    let alice = connect("og_alice", "dev-og-a");
    let bob = connect("og_bob", "dev-og-b");
    let charlie = connect("og_charlie", "dev-og-c");
    let mallory = connect("og_mallory", "dev-og-m");

    // 单聊成员：alice+bob 在 conv_ab；alice+charlie 在 conv_ac；mallory 不在其中。
    alice.join(&conv_ab).unwrap();
    bob.join(&conv_ab).unwrap();
    alice.join(&conv_ac).unwrap();
    charlie.join(&conv_ac).unwrap();

    let key = format!("conv/{conv_ab}/attachments/obj-{suffix}.bin");

    // 成员可申请本会话写入 URL；非成员与越权前缀被拒。
    let put = alice.grant(ObjectOp::Put, &conv_ab, &key).unwrap();
    assert!(put
        .url
        .contains(&format!("Put/conv/{conv_ab}/attachments/")));
    assert_eq!(put.expires_in, 300);
    assert_eq!(
        put.object_key_material.len(),
        32,
        "object-level DEK issued on put"
    );
    assert_eq!(
        mallory.grant(ObjectOp::Put, &conv_ab, &key).unwrap_err(),
        ImError::Unauthorized
    );
    assert_eq!(
        alice.grant(ObjectOp::Put, &conv_ac, &key).unwrap_err(),
        ImError::Unauthorized
    );

    // 同会话成员可读，且拿到与写入时一致的对象级 DEK；非成员拒绝。
    let bob_get = bob.grant(ObjectOp::Get, &conv_ab, &key).unwrap();
    assert!(bob_get.url.contains("Get/"));
    assert_eq!(bob_get.object_key_material, put.object_key_material);
    assert_eq!(
        mallory.grant(ObjectOp::Get, &conv_ab, &key).unwrap_err(),
        ImError::Unauthorized
    );

    // 转发登记：alice 把对象登记到 conv_ac 后，charlie 可读并拿到同一对象级 DEK，
    // 从而跨会话解密转发附件；mallory 仍拒绝。
    let refer = alice.grant(ObjectOp::Refer, &conv_ac, &key).unwrap();
    assert!(refer.url.is_empty());
    assert!(refer.object_key_material.is_empty());
    let charlie_get = charlie.grant(ObjectOp::Get, &conv_ab, &key).unwrap();
    assert!(charlie_get.url.contains("Get/"));
    assert_eq!(charlie_get.object_key_material, put.object_key_material);
    assert_eq!(
        mallory.grant(ObjectOp::Get, &conv_ab, &key).unwrap_err(),
        ImError::Unauthorized
    );
    // 非成员不能把对象登记到别的会话。
    assert_eq!(
        mallory.grant(ObjectOp::Refer, &conv_ac, &key).unwrap_err(),
        ImError::Unauthorized
    );
}

/// 服务端会话目录：建群/邀请后通知被邀请端，成员可见、非成员不可见；
/// 被邀请端可 join 并拿到同一把会话密钥。
#[test]
fn pg_redis_wss_conversation_catalog_and_invite_push() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run catalog test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (server_config, tls) = test_tls();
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
            serve_with_config(listener, ServerState::new(store), server_config)
                .await
                .unwrap();
        });
    });

    let suffix = unique_suffix();
    let connect = |user: &str, device: &str| {
        WsTransport::connect_with_options(format!("wss://{addr}"), user, device, None, tls.clone())
            .unwrap()
    };
    let alice = connect("cat_alice", "dev-cat-a");
    let bob = connect("cat_bob", "dev-cat-b");
    let stranger = connect("cat_stranger", "dev-cat-s");

    // 注册在线路由（建群后服务端据此推送 PushConversations）。
    alice.join(&format!("s_cat_{suffix}_alice")).unwrap();
    bob.join(&format!("s_cat_{suffix}_bob")).unwrap();

    let info = alice
        .create_group("邀请同步群", &["cat_bob".into()])
        .unwrap();
    let conv_id = info.conv_id;

    // 被邀请端收到 PushConversations 推送帧。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut pushed = false;
    while std::time::Instant::now() < deadline {
        if let Some(frame) = bob.try_recv_push() {
            if frame_cmd(&frame) == Cmd::PushConversations {
                pushed = true;
                break;
            }
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(pushed, "invited member should receive PushConversations");

    // 会话目录按成员过滤：bob 可见群与真实标题，stranger 不可见。
    let bob_convs = bob.list_server_conversations().unwrap();
    let invited = bob_convs
        .iter()
        .find(|conv| conv.conv_id == conv_id)
        .expect("invited conversation in bob catalog");
    assert_eq!(invited.title, "邀请同步群");
    assert!(!stranger
        .list_server_conversations()
        .unwrap()
        .iter()
        .any(|conv| conv.conv_id == conv_id));

    // 被邀请端 join 后可拿到与创建者相同的会话密钥。
    bob.join(&conv_id).unwrap();
    let alice_key = alice
        .fetch_session_keys()
        .unwrap()
        .into_iter()
        .find(|entry| entry.conv_id == conv_id)
        .unwrap()
        .key;
    let bob_key = bob
        .fetch_session_keys()
        .unwrap()
        .into_iter()
        .find(|entry| entry.conv_id == conv_id)
        .unwrap()
        .key;
    assert_eq!(alice_key, bob_key);
}

/// 端到端验证 join_seq 历史过滤与成员变更密钥轮换：
/// 新成员看不到入群前历史且拿不到旧密钥；成员退出后旧密钥失效。
#[test]
fn pg_redis_wss_join_seq_and_key_rotation() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run rotation test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (server_config, tls) = test_tls();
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
            serve_with_config(listener, ServerState::new(store), server_config)
                .await
                .unwrap();
        });
    });

    let suffix = unique_suffix();
    let connect = |user: &str, device: &str| {
        WsTransport::connect_with_options(format!("wss://{addr}"), user, device, None, tls.clone())
            .unwrap()
    };
    let alice = connect("rot_alice", "dev-rot-a");
    let bob = connect("rot_bob", "dev-rot-b");
    let cipher = im_crypto::Aes256GcmCipher::new(im_crypto::Aes256GcmCipher::generate_key());

    let info = alice.create_group("轮换测试群", &[] as &[String]).unwrap();
    let conv_id = info.conv_id;
    let owner_keys = alice.fetch_session_keys().unwrap();
    let epoch1 = owner_keys
        .iter()
        .find(|entry| entry.conv_id == conv_id)
        .expect("epoch 1 key")
        .clone();
    assert_eq!(epoch1.epoch, 1);
    assert!(epoch1.is_current);

    // 入群前消息 seq=1，用 epoch=1 密钥加密。
    let msg1 = Message {
        msg_id: format!("rot-msg-1-{suffix}"),
        conv_id: conv_id.clone(),
        seq: 0,
        sender_id: "rot_alice".into(),
        client_msg_id: format!("rot-c1-{suffix}"),
        msg_type: 1,
        content: cipher
            .encrypt_with_key(&epoch1.key, "入群前秘密".as_bytes())
            .unwrap(),
        status: MessageStatus::Sending,
        send_at: 100,
        reply_to: None,
    };
    assert_eq!(alice.send_message(&msg1).unwrap().seq, 1);

    // 邀请 bob：join_seq=1，密钥轮换为 epoch=2。
    alice.invite_members(&conv_id, &["rot_bob".into()]).unwrap();

    // bob 拉不到入群前历史，且拿不到 epoch=1 密钥。
    assert!(bob.pull(&conv_id, 0, 10).unwrap().is_empty());
    let bob_keys = bob.fetch_session_keys().unwrap();
    let bob_key = bob_keys
        .iter()
        .find(|entry| entry.conv_id == conv_id)
        .expect("epoch 2 key for bob");
    assert_eq!(bob_key.epoch, 2);
    assert!(bob_key.is_current);
    assert_ne!(bob_key.key, epoch1.key);

    // alice 同时保留 epoch=1（历史）与 epoch=2（当前）。
    let alice_keys = alice.fetch_session_keys().unwrap();
    let alice_epoch1 = alice_keys
        .iter()
        .find(|e| e.conv_id == conv_id && e.epoch == 1)
        .unwrap();
    let alice_epoch2 = alice_keys
        .iter()
        .find(|e| e.conv_id == conv_id && e.epoch == 2)
        .unwrap();
    assert!(!alice_epoch1.is_current);
    assert!(alice_epoch2.is_current);
    assert_eq!(alice_epoch2.key, bob_key.key);
    assert_ne!(alice_epoch1.key, alice_epoch2.key);

    // 入群后消息 seq=2 用 epoch=2 加密，bob 可读且可解密。
    let msg2 = Message {
        msg_id: format!("rot-msg-2-{suffix}"),
        conv_id: conv_id.clone(),
        seq: 0,
        sender_id: "rot_alice".into(),
        client_msg_id: format!("rot-c2-{suffix}"),
        msg_type: 1,
        content: cipher
            .encrypt_with_key(&alice_epoch2.key, "入群后通知".as_bytes())
            .unwrap(),
        status: MessageStatus::Sending,
        send_at: 200,
        reply_to: None,
    };
    assert_eq!(alice.send_message(&msg2).unwrap().seq, 2);
    let pulled = bob.pull(&conv_id, 0, 10).unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].seq, 2);
    assert_eq!(
        cipher
            .decrypt_with_key(&bob_key.key, &pulled[0].content)
            .unwrap(),
        "入群后通知".as_bytes()
    );

    // bob 退群：轮换为 epoch=3；bob 不再有密钥，也无法拉取。
    bob.leave_group(&conv_id).unwrap();
    assert!(!bob
        .fetch_session_keys()
        .unwrap()
        .iter()
        .any(|entry| entry.conv_id == conv_id));
    assert_eq!(
        bob.pull(&conv_id, 0, 10).unwrap_err(),
        ImError::Unauthorized
    );
    let alice_keys_after = alice.fetch_session_keys().unwrap();
    let epoch3 = alice_keys_after
        .iter()
        .find(|e| e.conv_id == conv_id && e.is_current)
        .expect("epoch 3 current");
    assert_eq!(epoch3.epoch, 3);
    assert_ne!(epoch3.key, alice_epoch2.key);
}

/// 组织架构目录下发与离线消息补拉：
/// 服务端按学籍导入组织后任何成员可查通讯录；离线期间消息由 PG 保留，
/// 重连后按 cursor 一次补拉到位。
#[test]
fn pg_redis_wss_org_directory_and_offline_catchup() {
    let (Some(database_url), Some(redis_url)) = (
        std::env::var("IM_TEST_DATABASE_URL").ok(),
        std::env::var("IM_TEST_REDIS_URL").ok(),
    ) else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL to run org/catchup test");
        return;
    };

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (server_config, tls) = test_tls();
    let store = Arc::new(block_on(PgRedisStore::connect(&database_url, &redis_url)).unwrap());
    let suffix = unique_suffix();
    let teacher = format!("org_teacher_{suffix}");
    let student = format!("org_student_{suffix}");

    let snapshot = OrgSnapshot {
        units: vec![
            OrgUnit {
                unit_id: format!("school_{suffix}"),
                name: "示例小学".into(),
                parent_id: None,
                kind: "school".into(),
            },
            OrgUnit {
                unit_id: format!("class_{suffix}"),
                name: "三年级一班".into(),
                parent_id: Some(format!("school_{suffix}")),
                kind: "class".into(),
            },
        ],
        members: vec![
            OrgMember {
                unit_id: format!("school_{suffix}"),
                user_id: teacher.clone(),
                display_name: "王老师".into(),
                role: "teacher".into(),
            },
            OrgMember {
                unit_id: format!("class_{suffix}"),
                user_id: student.clone(),
                display_name: "学生 9".into(),
                role: "student".into(),
            },
        ],
    };
    // 幂等导入两次。
    block_on(store.ensure_org(&snapshot)).unwrap();
    block_on(store.ensure_org(&snapshot)).unwrap();

    let store_for_server = store.clone();
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            serve_with_config(listener, ServerState::new(store_for_server), server_config)
                .await
                .unwrap();
        });
    });

    let connect = |user: &str, device: &str| {
        WsTransport::connect_with_options(format!("wss://{addr}"), user, device, None, tls.clone())
            .unwrap()
    };
    let client = connect(&teacher, "dev-org-t");
    // 本地 PG 可能保留历史测试导入的组织；断言本次快照完整包含于服务端目录。
    let actual = client.org_snapshot().unwrap();
    for unit in &snapshot.units {
        assert!(actual.units.contains(unit), "missing unit {unit:?}");
    }
    for member in &snapshot.members {
        assert!(actual.members.contains(member), "missing member {member:?}");
    }
    let users = client.list_users().unwrap();
    assert!(users.contains(&teacher));
    assert!(users.contains(&student));

    // student 在 teacher 离线期间发送 3 条消息（服务端持久化为权威）。
    let offline_sender = connect(&student, "dev-org-s");
    let conv_id = format!("s_{teacher}_{student}");
    offline_sender.join(&conv_id).unwrap();
    for i in 0..3i64 {
        let msg = Message {
            msg_id: format!("offline-{suffix}-{i}"),
            conv_id: conv_id.clone(),
            seq: 0,
            sender_id: student.clone(),
            client_msg_id: format!("offline-c-{suffix}-{i}"),
            msg_type: 1,
            content: vec![i as u8],
            status: MessageStatus::Sending,
            send_at: 100 + i,
            reply_to: None,
        };
        assert_eq!(offline_sender.send_message(&msg).unwrap().seq, i + 1);
    }
    drop(offline_sender);

    // teacher 重连后加入并按 cursor=0 一次补齐离线消息。
    client.join(&conv_id).unwrap();
    let pulled = client.pull(&conv_id, 0, 100).unwrap();
    assert_eq!(pulled.len(), 3);
    assert_eq!(
        pulled.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert!(client.pull(&conv_id, 3, 100).unwrap().is_empty());
}
