//! 真实 Redis Pub/Sub 双节点测试。
//!
//! 默认跳过；设置 IM_TEST_DATABASE_URL / IM_TEST_REDIS_URL 后运行。
//! 两个 PgRedisStore 实例模拟两个服务进程，各自订阅 im:push:{node_id}。

use std::{sync::Arc, time::Duration};

use im_ports::{MessageStatus, ReceiptKind};
use im_protocol::{frame_cmd, Cmd, Frame, PbMessage};
use im_server::store::ServerStore;
use im_server::{PgRedisStore, ServerState};
use tokio::time::timeout;

fn env_pair() -> Option<(String, String)> {
    let database_url = std::env::var("IM_TEST_DATABASE_URL").ok()?;
    let redis_url = std::env::var("IM_TEST_REDIS_URL").ok()?;
    Some((database_url, redis_url))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_redis_pubsub_delivers_between_two_nodes() {
    let Some((database_url, redis_url)) = env_pair() else {
        eprintln!("[skip] set IM_TEST_DATABASE_URL and IM_TEST_REDIS_URL for live pub/sub test");
        return;
    };

    let store_a = Arc::new(
        PgRedisStore::connect(&database_url, &redis_url)
            .await
            .unwrap(),
    );
    let store_b = Arc::new(
        PgRedisStore::connect(&database_url, &redis_url)
            .await
            .unwrap(),
    );
    let node_a = ServerState::with_node_id(store_a.clone(), "live-node-a");
    let node_b = ServerState::with_node_id(store_b.clone(), "live-node-b");

    let (conn_a, mut rx_a) = node_a.registry().register();
    let (conn_b, mut rx_b) = node_b.registry().register();

    // 两个节点分别订阅自己的频道。
    let subscriber_a = node_a.clone();
    let subscriber_b = node_b.clone();
    tokio::spawn(async move {
        loop {
            let _ = subscriber_a.subscribe_push().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    tokio::spawn(async move {
        loop {
            let _ = subscriber_b.subscribe_push().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(700)).await;

    let conv_id = "s_live_student_teacher";
    store_a
        .register_route("teacher", "teacher-desktop", "live-node-a", &conn_a)
        .await
        .unwrap();
    store_b
        .register_route("student", "student-phone", "live-node-b", &conn_b)
        .await
        .unwrap();
    for user in ["teacher", "student"] {
        store_a
            .on_join(Frame {
                cmd: Cmd::Join as i32,
                conv_id: conv_id.to_owned(),
                sender_id: user.to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    let pb = PbMessage {
        msg_id: "live-cross-msg".to_owned(),
        conv_id: conv_id.to_owned(),
        seq: 1,
        sender_id: "teacher".to_owned(),
        client_msg_id: "live-cross-client".to_owned(),
        msg_type: 1,
        content: vec![1, 2, 3],
        status: MessageStatus::Sent.as_i64() as i32,
        timestamp: 1001,
        reply_to_msg_id: String::new(),
    };
    node_a
        .fanout_message(conv_id, "teacher", &pb)
        .await
        .unwrap();

    let pushed = timeout(Duration::from_secs(5), rx_b.recv())
        .await
        .expect("node-b should receive cross-node message via Redis Pub/Sub")
        .expect("push channel closed");
    assert_eq!(frame_cmd(&pushed), Cmd::PushMessage);
    assert_eq!(pushed.messages[0].msg_id, "live-cross-msg");

    // 反向：node-b 上确认回执，node-a 应通过 Pub/Sub 收到 PushReceipt。
    let receipt = Frame {
        cmd: Cmd::Receipt as i32,
        conv_id: conv_id.to_owned(),
        msg_id: "live-cross-msg".to_owned(),
        sender_id: "student".to_owned(),
        seq: 1,
        receipt_kind: ReceiptKind::Confirmed.as_i64() as i32,
        timestamp: 1002,
        ..Default::default()
    };
    node_b.fanout_receipt(&receipt).await.unwrap();

    let receipt_push = timeout(Duration::from_secs(5), rx_a.recv())
        .await
        .expect("node-a should receive cross-node receipt via Redis Pub/Sub")
        .expect("push channel closed");
    assert_eq!(frame_cmd(&receipt_push), Cmd::PushReceipt);
    assert_eq!(receipt_push.msg_id, "live-cross-msg");
    assert_eq!(receipt_push.sender_id, "student");
}
