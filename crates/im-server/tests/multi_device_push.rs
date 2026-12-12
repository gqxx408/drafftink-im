use std::{
    net::TcpListener as StdTcpListener,
    thread,
    time::{Duration, Instant},
};

use im_ports::{Message, MessageStatus, ReceiptKind, Transport};
use im_protocol::{frame_cmd, Cmd};
use im_server::{serve, ServerState};
use im_transport::WsTransport;
use tokio::net::TcpListener;

fn start_server() -> String {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            serve(listener, ServerState::default()).await.unwrap();
        });
    });

    format!("wss://{addr}")
}

fn wait_for_push(transport: &WsTransport, expected: Cmd) -> im_protocol::Frame {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(frame) = transport.try_recv_push() {
            if frame_cmd(&frame) == expected {
                return frame;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("expected push frame {expected:?} within 3s");
}

#[test]
fn message_and_receipt_fanout_to_online_devices() {
    let url = start_server();
    let teacher = WsTransport::connect(url.clone(), "teacher", "teacher-desktop").unwrap();
    let student = WsTransport::connect(url, "student", "student-phone").unwrap();
    let conv_id = "s_student_teacher";

    teacher.join(conv_id).unwrap();
    student.join(conv_id).unwrap();

    let msg = Message {
        msg_id: "multi-msg-1".to_owned(),
        conv_id: conv_id.to_owned(),
        seq: 0,
        sender_id: "teacher".to_owned(),
        client_msg_id: "multi-client-1".to_owned(),
        msg_type: 1,
        content: vec![4, 5, 6],
        status: MessageStatus::Sending,
        send_at: 42,
        reply_to: None,
    };

    let ack = teacher.send_message(&msg).unwrap();
    assert_eq!(ack.seq, 1);

    // ACK 之后，接收方设备收到 PushMessage；发送方自己不收到。
    let pushed = wait_for_push(&student, Cmd::PushMessage);
    assert_eq!(pushed.conv_id, conv_id);
    assert_eq!(pushed.sender_id, "teacher");
    assert_eq!(pushed.messages.len(), 1);
    assert_eq!(pushed.messages[0].msg_id, msg.msg_id);
    assert_eq!(pushed.messages[0].content, msg.content);
    assert!(!pushed.silent, "唯一在线端应为活跃端");

    assert!(teacher.try_recv_push().is_none());

    // 接收方确认后，回执扇出给发送方。
    student
        .send_receipt(conv_id, &msg.msg_id, "student", ReceiptKind::Confirmed, 1)
        .unwrap();
    let receipt_push = wait_for_push(&teacher, Cmd::PushReceipt);
    assert_eq!(receipt_push.msg_id, msg.msg_id);
    assert_eq!(receipt_push.sender_id, "student");
    assert_eq!(
        receipt_push.receipt_kind,
        ReceiptKind::Confirmed.as_i64() as i32
    );
    assert!(!receipt_push.silent);
}
