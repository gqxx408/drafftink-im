use std::sync::Arc;

use im_core::ImService;
use im_crypto::Aes256GcmCipher;
use im_ports::{Cipher, KeyStore, ObjectStore, Transport};
use im_storage_sqlite::SqliteMessageStore;
use im_transport::{LoopbackTransport, WsTransport};

/// 组装层用 `Arc<dyn Transport>` 抹平 WSS / loopback 差异，im-core 不感知。
pub type AppService = ImService<SqliteMessageStore, Arc<dyn Transport>, Aes256GcmCipher>;

/// 组装层持有的运行时依赖。只有这里知道具体 adapter。
pub struct AppState {
    pub service: Arc<AppService>,
    /// 附件字节加解密；WSS 模式下附件按会话密钥加密，回退全局密钥。
    pub cipher: Arc<dyn Cipher>,
    /// 会话密钥仓（设备 KEK 加密落盘）；离线演示模式为 None。
    pub key_store: Option<Arc<dyn KeyStore>>,
    /// S3 兼容对象存储；未配置环境变量时退化为进程内存储。
    pub object_store: Arc<dyn ObjectStore>,
    /// 仅离线演示可用；WSS 模式下对端消息由服务端推送。
    pub demo_transport: Option<Arc<LoopbackTransport>>,
    /// WSS 模式下用于接收服务端主动推送帧。
    pub ws_transport: Option<Arc<WsTransport>>,
}

impl AppState {
    /// 按会话密钥加密字节；配置了密钥仓但缺密钥时拒绝发送（不静默降级）。
    pub fn encrypt_bytes(&self, conv_id: &str, plain: &[u8]) -> Result<Vec<u8>, im_ports::ImError> {
        match self.key_store.as_ref() {
            Some(store) => {
                let key = store.key_for(conv_id)?.ok_or(im_ports::ImError::Crypto)?;
                self.cipher.encrypt_with_key(&key, plain)
            }
            None => self.cipher.encrypt(plain),
        }
    }

    /// 按会话密钥版本解密字节；回退顺序与消息正文一致。
    pub fn decrypt_bytes(&self, conv_id: &str, data: &[u8]) -> Result<Vec<u8>, im_ports::ImError> {
        if let Some(store) = self.key_store.as_ref() {
            let versions = store.keys_for(conv_id)?;
            for key in &versions {
                if let Ok(plain) = self.cipher.decrypt_with_key(key, data) {
                    return Ok(plain);
                }
            }
            if versions.is_empty() {
                return self.cipher.decrypt(data);
            }
            return Err(im_ports::ImError::Crypto);
        }
        self.cipher.decrypt(data)
    }
}
