//! 设备密钥仓：会话密钥以设备 KEK（im.key）加密后落盘 SQLite。
//!
//! 服务端托管的会话密钥经 TLS 下发后存这里；明文密钥不落盘、不进日志。
//! 未同步密钥的会话回退全局密钥（兼容旧本地数据）。

use std::{path::Path, sync::Arc};

use im_crypto::Aes256GcmCipher;
use im_ports::{Cipher, ImError, KeyStore};
use rusqlite::{params, Connection};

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

        CREATE TABLE IF NOT EXISTS conversation_key_versions (
          conv_id       TEXT NOT NULL,
          epoch         BIGINT NOT NULL,
          encrypted_key BLOB NOT NULL,
          is_current    INTEGER NOT NULL DEFAULT 0,
          updated_at    INTEGER NOT NULL,
          PRIMARY KEY (conv_id, epoch)
        );
        ",
    )
    .map_err(|_| ImError::Storage)?;
    // 兼容早期单版本表：把旧会话密钥迁移为 epoch=1 当前版本。
    let legacy_exists: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='conversation_keys')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if legacy_exists {
        conn.execute_batch(
            "INSERT OR IGNORE INTO conversation_key_versions
               (conv_id, epoch, encrypted_key, is_current, updated_at)
             SELECT conv_id, 1, encrypted_key, 1, updated_at FROM conversation_keys;
             DROP TABLE conversation_keys;",
        )
        .map_err(|_| ImError::Storage)?;
    }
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

impl DeviceKeyStore {
    fn decrypt_versions(&self, rows: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, ImError> {
        let mut keys = Vec::with_capacity(rows.len());
        for encrypted in rows {
            let plain = self.kek.decrypt(&encrypted)?;
            if plain.len() != 32 {
                return Err(ImError::Storage);
            }
            keys.push(plain);
        }
        Ok(keys)
    }
}

impl KeyStore for DeviceKeyStore {
    fn key_for(&self, conv_id: &str) -> Result<Option<Vec<u8>>, ImError> {
        let rows = self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT encrypted_key FROM conversation_key_versions
                      WHERE conv_id = ?1 AND is_current = 1
                      ORDER BY epoch DESC LIMIT 1",
                )
                .map_err(|_| ImError::Storage)?;
            let rows = stmt
                .query_map(params![conv_id], |row| row.get::<_, Vec<u8>>(0))
                .map_err(|_| ImError::Storage)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| ImError::Storage)?;
            Ok(rows)
        })?;
        Ok(self.decrypt_versions(rows)?.into_iter().next())
    }

    fn keys_for(&self, conv_id: &str) -> Result<Vec<Vec<u8>>, ImError> {
        let rows = self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT encrypted_key FROM conversation_key_versions
                      WHERE conv_id = ?1 ORDER BY epoch DESC",
                )
                .map_err(|_| ImError::Storage)?;
            let rows = stmt
                .query_map(params![conv_id], |row| row.get::<_, Vec<u8>>(0))
                .map_err(|_| ImError::Storage)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| ImError::Storage)?;
            Ok(rows)
        })?;
        self.decrypt_versions(rows)
    }

    fn set_key(
        &self,
        conv_id: &str,
        epoch: i64,
        key: &[u8],
        is_current: bool,
    ) -> Result<(), ImError> {
        if key.len() != 32 {
            return Err(ImError::invalid_argument("key"));
        }
        let encrypted = self.kek.encrypt(key)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.with_conn(|conn| {
            if is_current {
                conn.execute(
                    "UPDATE conversation_key_versions SET is_current = 0 WHERE conv_id = ?1",
                    params![conv_id],
                )
                .map_err(|_| ImError::Storage)?;
            }
            conn.execute(
                "INSERT INTO conversation_key_versions
                   (conv_id, epoch, encrypted_key, is_current, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(conv_id, epoch) DO UPDATE SET
                   encrypted_key = excluded.encrypted_key,
                   is_current = excluded.is_current,
                   updated_at = excluded.updated_at",
                params![conv_id, epoch, encrypted, is_current as i64, now],
            )
            .map_err(|_| ImError::Storage)?;
            Ok(())
        })
    }
}
