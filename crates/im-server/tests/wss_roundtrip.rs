use std::{net::TcpListener as StdTcpListener, thread};

use im_ports::{Message, MessageStatus, ReceiptKind, Transport};
use im_server::{self_signed_tls, serve_with_config, ServerState};
use im_transport::{TlsOptions, WsTransport};
use tokio::net::TcpListener;

fn start_server(state: ServerState) -> (String, TlsOptions) {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    // 测试同样走真实 CA 校验：服务端生成自签 CA + 叶子，客户端信任该 CA。
    let bundle = self_signed_tls().unwrap();
    let ca_pem = bundle.ca_pem;
    let config = bundle.config;

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            // from_std 必须在 Tokio runtime 上下文内调用。
            let listener = TcpListener::from_std(listener).unwrap();
            serve_with_config(listener, state, config).await.unwrap();
        });
    });

    (format!("wss://{addr}"), TlsOptions::with_ca_pem(ca_pem))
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
    let (url, tls) = start_server(ServerState::default());
    let transport =
        WsTransport::connect_with_options(url, "teacher", "desktop-test", None, tls).unwrap();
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

fn try_connect(url: &str, tls: TlsOptions) -> bool {
    let config = im_transport::tls::build_client_config(&tls).unwrap();
    let connector = tokio_tungstenite::Connector::Rustls(config);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector))
                .await
                .is_ok()
        })
}

#[test]
fn tls_policy_requires_trusted_ca_and_matching_pin() {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let bundle = self_signed_tls().unwrap();
    let ca_pem = bundle.ca_pem.clone();
    let fingerprint = bundle.leaf_fingerprint_sha256.clone();
    let config = bundle.config;

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            serve_with_config(listener, ServerState::default(), config)
                .await
                .unwrap();
        });
    });
    let url = format!("wss://{addr}");

    // 默认公共根不信任自签 CA：握手必须失败（不再默认跳过校验）。
    assert!(!try_connect(&url, TlsOptions::default()));
    // 信任自签 CA：标准 WebPKI 校验通过。
    assert!(try_connect(&url, TlsOptions::with_ca_pem(ca_pem.clone())));
    // 指纹固定：正确指纹通过，错误指纹拒绝。
    let pinned = TlsOptions {
        ca_pem: Some(ca_pem.clone().into_bytes()),
        pin_sha256: Some(fingerprint.clone()),
        insecure: false,
    };
    assert!(try_connect(&url, pinned));
    let wrong_pin = TlsOptions {
        ca_pem: Some(ca_pem.into_bytes()),
        pin_sha256: Some("00".repeat(32)),
        insecure: false,
    };
    assert!(!try_connect(&url, wrong_pin));
}
