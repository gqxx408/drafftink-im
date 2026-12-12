use std::{net::TcpListener as StdTcpListener, thread};

use im_ports::{Message, MessageStatus, ReceiptKind, Transport};
use im_server::{serve, ServerState};
use im_transport::WsTransport;
use tokio::net::TcpListener;

fn start_server(state: ServerState) -> String {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            // from_std 必须在 Tokio runtime 上下文内调用。
            let listener = TcpListener::from_std(listener).unwrap();
            serve(listener, state).await.unwrap();
        });
    });

    format!("wss://{addr}")
}

fn message(client_msg_id: &str) -> Message {
    Message {
        msg_id: format!("msg-{client_msg_id}"),
        conv_id: "s_teacher_student".to_owned(),
        seq: 0,
        sender_id: "teacher".to_owned(),
        client_msg_id: client_msg_id.to_owned(),
        msg_type: 1,
        content: vec![1, 2, 3, 4],
        status: MessageStatus::Sending,
        send_at: 1234,
        reply_to: None,
    }
}

#[test]
fn wss_protobuf_send_ack_pull_receipt_round_trip() {
    let transport = WsTransport::connect(
        start_server(ServerState::default()),
        "teacher",
        "desktop-test",
    )
    .unwrap();
    let msg = message("client-1");

    let ack = transport.send_message(&msg).unwrap();
    assert_eq!(ack.msg_id, msg.msg_id);
    assert_eq!(ack.seq, 1);
    assert_eq!(ack.at, 1234);

    // 同一 client_msg_id 重试必须拿到同一权威序号。
    let retry = transport.send_message(&msg).unwrap();
    assert_eq!(retry.seq, 1);

    let pulled = transport.pull(&msg.conv_id, 0, 10).unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].seq, 1);
    assert_eq!(pulled[0].status, MessageStatus::Sent);
    assert_eq!(pulled[0].content, msg.content);

    // 位点之后没有更多消息。
    assert!(transport.pull(&msg.conv_id, 1, 10).unwrap().is_empty());

    // 回执帧能走通服务端校验并返回 ACK。
    transport
        .send_receipt(
            &msg.conv_id,
            &msg.msg_id,
            "teacher",
            ReceiptKind::Confirmed,
            1,
        )
        .unwrap();
}
