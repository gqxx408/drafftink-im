//! 容器冒烟测试：默认跳过，设置 IM_SMOKE_SERVER_URL 后验证真实 WSS 收发。
//! 例如：IM_SMOKE_SERVER_URL=wss://127.0.0.1:19443 cargo test --release -p im-server --test container_smoke

use std::time::{SystemTime, UNIX_EPOCH};

use im_ports::{Message, MessageStatus, Transport};
use im_transport::{TlsOptions, WsTransport};

#[test]
fn container_wss_send_pull() {
    let Some(url) = std::env::var("IM_SMOKE_SERVER_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        eprintln!("[skip] set IM_SMOKE_SERVER_URL for container smoke test");
        return;
    };

    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let conv_id = format!("smoke_conv_{suffix}");
    // TLS 策略取自环境：默认严格校验；自签容器可设 IM_TLS_CA_CERT 信任导出的 CA，
    // 或显式 IM_TLS_INSECURE=1（仅限本地冒烟）。
    let transport = WsTransport::connect_with_options(
        url,
        "smoke_teacher",
        "smoke_device",
        None,
        TlsOptions::from_env(),
    )
    .unwrap();
    let msg = Message {
        msg_id: format!("smoke-msg-{suffix}"),
        conv_id: conv_id.clone(),
        seq: 0,
        sender_id: "smoke_teacher".into(),
        client_msg_id: format!("smoke-client-{suffix}"),
        msg_type: 1,
        content: b"container smoke".to_vec(),
        status: MessageStatus::Sending,
        send_at: 1234,
        reply_to: None,
    };

    let ack = transport.send_message(&msg).unwrap();
    assert_eq!(ack.seq, 1);
    assert_eq!(ack.at, 1234);

    let pulled = transport.pull(&conv_id, 0, 10).unwrap();
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0].content, msg.content);
    eprintln!("[ok] container WSS send/pull");
}
