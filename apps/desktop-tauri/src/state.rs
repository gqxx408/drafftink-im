use std::sync::Arc;

use im_core::ImService;
use im_crypto::Aes256GcmCipher;
use im_ports::Transport;
use im_storage_sqlite::SqliteMessageStore;
use im_transport::{LoopbackTransport, WsTransport};

/// 组装层用 `Arc<dyn Transport>` 抹平 WSS / loopback 差异，im-core 不感知。
pub type AppService = ImService<SqliteMessageStore, Arc<dyn Transport>, Aes256GcmCipher>;

/// 组装层持有的运行时依赖。只有这里知道具体 adapter。
pub struct AppState {
    pub service: Arc<AppService>,
    /// 仅离线演示可用；WSS 模式下对端消息由服务端推送。
    pub demo_transport: Option<Arc<LoopbackTransport>>,
    /// WSS 模式下用于接收服务端主动推送帧。
    pub ws_transport: Option<Arc<WsTransport>>,
}
