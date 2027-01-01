//! 设备密钥仓：会话密钥以设备 KEK（im.key）加密后落盘 SQLite。
//!
//! 服务端托管的会话密钥经 TLS 下发后存这里；明文密钥不落盘、不进日志。
//! 未同步密钥的会话回退全局密钥（兼容旧本地数据）。

use std::{path::Path, sync::Arc};

use im_crypto::Aes256GcmCipher;
use im_ports::{Cipher, ImError, KeyStore};
use rusqlite::{params, Connection, OptionalExtension};

pub struct DeviceKeyStore {
    conn: Arc<std::sync::Mutex<Connection>>,
    kek: Arc<Aes256GcmCipher>,
}

pub fn open(path: impl AsRef<Path>, kek: Arc<Aes256GcmCipher>) -> Result<DeviceKeyStore, ImError> {
    let conn = Connection::open(path).map_err(|_| ImError::Storage)?;
    conn.execute_batch(
        "
        PRAGMA journal_mode = WAL;
        PRAGMA busy_timeout = 5000;

        CREATE TABLE IF NOT EXISTS conversation_keys (
          conv_id       TEXT PRIMARY KEY,
          encrypted_key BLOB NOT NULL,
          updated_at    INTEGER NOT NULL
        );
        ",
    )
    .map_err(|_| ImError::Storage)?;
    Ok(DeviceKeyStore {
        conn: Arc::new(std::sync::Mutex::new(conn)),
        kek,
    })
}

impl DeviceKeyStore {
    fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, ImError>,
    ) -> Result<T, ImError> {
        let guard = self.conn.lock().map_err(|_| ImError::Storage)?;
        f(&guard)
    }
}

impl KeyStore for DeviceKeyStore {
    fn key_for(&self, conv_id: &str) -> Result<Option<Vec<u8>>, ImError> {
        self.with_conn(|conn| {
            let row: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT encrypted_key FROM conversation_keys WHERE conv_id = ?1",
                    params![conv_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|_| ImError::Storage)?;
            let Some(encrypted) = row else {
                return Ok(None);
            };
            let plain = self.kek.decrypt(&encrypted)?;
            if plain.len() != 32 {
                return Err(ImError::Storage);
            }
            Ok(Some(plain))
        })
    }

    fn set_key(&self, conv_id: &str, key: &[u8]) -> Result<(), ImError> {
        if key.len() != 32 {
            return Err(ImError::invalid_argument("key"));
        }
        let encrypted = self.kek.encrypt(key)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO conversation_keys (conv_id, encrypted_key, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(conv_id) DO UPDATE SET
                   encrypted_key = excluded.encrypted_key,
                   updated_at = excluded.updated_at",
                params![conv_id, encrypted, now],
            )
            .map_err(|_| ImError::Storage)?;
            Ok(())
        })
    }
}
