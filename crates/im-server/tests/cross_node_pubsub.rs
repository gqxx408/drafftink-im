use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use im_ports::{ImError, MessageStatus};
use im_protocol::{frame_cmd, Cmd, Frame, PbMessage};
use im_server::store::{ConnectionRegistry, InMemoryStore, RouteTarget, ServerStore};
use im_server::ServerState;

#[derive(Debug, Default)]
struct CapturingStore {
    inner: InMemoryStore,
    published: Arc<Mutex<Vec<(String, Frame)>>>,
}

#[async_trait]
impl ServerStore for CapturingStore {
    async fn on_join(&self, frame: Frame) -> Result<Frame, ImError> {
        self.inner.on_join(frame).await
    }
    async fn on_send_message(&self, frame: Frame) -> Result<Frame, ImError> {
        self.inner.on_send_message(frame).await
    }
    async fn on_pull(&self, frame: Frame) -> Result<Frame, ImError> {
        self.inner.on_pull(frame).await
    }
    async fn on_receipt(&self, frame: Frame) -> Result<Frame, ImError> {
        self.inner.on_receipt(frame).await
    }
    async fn register_route(
        &self,
        user_id: &str,
        device_id: &str,
        node_id: &str,
        conn_id: &str,
    ) -> Result<(), ImError> {
        self.inner
            .register_route(user_id, device_id, node_id, conn_id)
            .await
    }
    async fn unregister_route(&self, user_id: &str, device_id: &str) -> Result<(), ImError> {
        self.inner.unregister_route(user_id, device_id).await
    }
    async fn route_targets(&self, user_id: &str) -> Result<Vec<RouteTarget>, ImError> {
        self.inner.route_targets(user_id).await
    }
    async fn conversation_members(&self, conv_id: &str) -> Result<Vec<String>, ImError> {
        self.inner.conversation_members(conv_id).await
    }
    async fn publish_push(&self, node_id: &str, frame: &Frame) -> Result<(), ImError> {
        self.published
            .lock()
            .map_err(|_| ImError::Transport)?
            .push((node_id.to_owned(), frame.clone()));
        Ok(())
    }
    async fn subscribe_push(
        &self,
        _node_id: &str,
        _registry: Arc<ConnectionRegistry>,
    ) -> Result<(), ImError> {
        std::future::pending::<()>().await;
        Ok(())
    }
}

#[tokio::test]
async fn cross_node_message_is_published_and_delivered_by_target_node() {
    let store = Arc::new(CapturingStore::default());
    let node_a = ServerState::with_node_id(store.clone(), "node-a");
    let node_b = ServerState::with_node_id(store.clone(), "node-b");
    let conv_id = "s_student_teacher";

    let (_conn_a, _rx_a) = node_a.registry().register();
    let (conn_b, mut rx_b) = node_b.registry().register();

    store
        .register_route("teacher", "teacher-desktop", "node-a", "conn-a")
        .await
        .unwrap();
    store
        .register_route("student", "student-phone", "node-b", &conn_b)
        .await
        .unwrap();

    for user in ["teacher", "student"] {
        store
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
        msg_id: "cross-msg-1".to_owned(),
        conv_id: conv_id.to_owned(),
        seq: 1,
        sender_id: "teacher".to_owned(),
        client_msg_id: "cross-client-1".to_owned(),
        msg_type: 1,
        content: vec![7, 8, 9],
        status: MessageStatus::Sent.as_i64() as i32,
        timestamp: 2026,
        reply_to_msg_id: String::new(),
    };

    node_a
        .fanout_message(conv_id, "teacher", &pb)
        .await
        .unwrap();

    let published = store.published.lock().unwrap().clone();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].0, "node-b");
    assert_eq!(published[0].1.target_conn_id, conn_b);

    // 模拟 node-b 的 SUBSCRIBE 回调：按 target_conn_id 投递到本机注册表。
    let frame = published[0].1.clone();
    let target = frame.target_conn_id.clone();
    node_b.registry().send(&target, frame).unwrap();

    let delivered = rx_b.recv().await.unwrap();
    assert_eq!(frame_cmd(&delivered), Cmd::PushMessage);
    assert_eq!(delivered.messages[0].msg_id, "cross-msg-1");
    assert_eq!(delivered.messages[0].content, vec![7, 8, 9]);
}
