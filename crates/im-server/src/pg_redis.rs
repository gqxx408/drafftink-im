//! PostgreSQL + Redis 存储后端。
//!
//! PG 是权威：会话序号、消息、幂等键、回执都走事务。
//! Redis 只做在线路由 / 在线状态，不参与消息正确性，避免双写不一致。

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use im_ports::{
    Conversation, ConversationKind, ImError, Message, MessageStatus, OrgMember, OrgSnapshot,
    OrgUnit, ReceiptKind, SessionKey,
};
use im_protocol::{decode, encode, error_frame, Cmd, Frame, PbMessage};
use redis::Client;
use sqlx::{postgres::PgPoolOptions, PgConnection, PgPool};
use uuid::Uuid;

use crate::auth;
use crate::store::{ack_frame, now_millis, ConnectionRegistry, RouteTarget, ServerStore};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS conversations (
  conv_id      TEXT PRIMARY KEY,
  max_seq      BIGINT NOT NULL DEFAULT 0,
  last_msg_at  BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS messages (
  msg_id        TEXT PRIMARY KEY,
  conv_id       TEXT NOT NULL REFERENCES conversations(conv_id),
  seq           BIGINT NOT NULL,
  sender_id     TEXT NOT NULL,
  client_msg_id TEXT NOT NULL,
  msg_type      INTEGER NOT NULL,
  content       BYTEA NOT NULL,
  status        INTEGER NOT NULL,
  send_at       BIGINT NOT NULL,
  reply_to_msg_id TEXT,
  CONSTRAINT uq_messages_conv_seq UNIQUE (conv_id, seq),
  CONSTRAINT uq_messages_client UNIQUE (sender_id, client_msg_id)
);
ALTER TABLE messages ADD COLUMN IF NOT EXISTS reply_to_msg_id TEXT;
CREATE INDEX IF NOT EXISTS idx_messages_pull ON messages (conv_id, seq);

CREATE TABLE IF NOT EXISTS receipts (
  msg_id   TEXT NOT NULL REFERENCES messages(msg_id),
  conv_id  TEXT NOT NULL,
  user_id  TEXT NOT NULL,
  kind     INTEGER NOT NULL,
  at       BIGINT NOT NULL,
  PRIMARY KEY (msg_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_receipts_conv ON receipts (conv_id);

CREATE TABLE IF NOT EXISTS conversation_members (
  conv_id  TEXT NOT NULL,
  user_id  TEXT NOT NULL,
  join_seq BIGINT NOT NULL DEFAULT 0,
  PRIMARY KEY (conv_id, user_id)
);

CREATE TABLE IF NOT EXISTS groups (
  conv_id    TEXT PRIMARY KEY REFERENCES conversations(conv_id),
  title      TEXT NOT NULL,
  owner_id   TEXT NOT NULL,
  created_at BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS users (
  user_id       TEXT PRIMARY KEY,
  display_name  TEXT NOT NULL DEFAULT '',
  password_salt BYTEA NOT NULL,
  password_hash BYTEA NOT NULL,
  role          TEXT NOT NULL DEFAULT 'teacher',
  created_at    BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS conversation_keys (
  conv_id    TEXT NOT NULL REFERENCES conversations(conv_id),
  epoch      BIGINT NOT NULL DEFAULT 1,
  key        BYTEA NOT NULL,
  from_seq   BIGINT NOT NULL DEFAULT 0,
  until_seq  BIGINT,
  created_at BIGINT NOT NULL,
  PRIMARY KEY (conv_id, epoch)
);
-- 兼容早期单版本表：补列并迁移主键为 (conv_id, epoch)。
ALTER TABLE conversation_keys ADD COLUMN IF NOT EXISTS epoch BIGINT NOT NULL DEFAULT 1;
ALTER TABLE conversation_keys ADD COLUMN IF NOT EXISTS from_seq BIGINT NOT NULL DEFAULT 0;
ALTER TABLE conversation_keys ADD COLUMN IF NOT EXISTS until_seq BIGINT;
DO $$
BEGIN
  IF EXISTS (
    SELECT 1 FROM pg_constraint
    WHERE conname = 'conversation_keys_pkey'
      AND conrelid = 'conversation_keys'::regclass
      AND array_length(conkey, 1) = 1
  ) THEN
    ALTER TABLE conversation_keys DROP CONSTRAINT conversation_keys_pkey;
    ALTER TABLE conversation_keys ADD PRIMARY KEY (conv_id, epoch);
  END IF;
END $$;

CREATE TABLE IF NOT EXISTS object_refs (
  object_key TEXT NOT NULL,
  conv_id    TEXT NOT NULL,
  PRIMARY KEY (object_key, conv_id)
);

CREATE TABLE IF NOT EXISTS object_keys (
  object_key TEXT PRIMARY KEY,
  key        BYTEA NOT NULL,
  created_at BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS org_units (
  unit_id    TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  parent_id  TEXT,
  kind       TEXT NOT NULL DEFAULT 'unit',
  created_at BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS org_memberships (
  unit_id  TEXT NOT NULL REFERENCES org_units(unit_id),
  user_id  TEXT NOT NULL,
  role     TEXT NOT NULL DEFAULT 'member',
  PRIMARY KEY (unit_id, user_id)
);
";

const ROUTE_TTL_SECS: i64 = 24 * 3600;
const PRESENCE_TTL_SECS: i64 = 3600;

#[derive(Debug)]
pub struct PgRedisStore {
    pool: PgPool,
    redis: Client,
}

impl PgRedisStore {
    pub async fn connect(database_url: &str, redis_url: &str) -> Result<Self, ImError> {
        let pool = PgPoolOptions::new()
            // 并发测试/多实例共享同一 PG 时避免连接数打满；异步短事务 4 条足够。
            .max_connections(4)
            .connect(database_url)
            .await
            .map_err(|err| {
                eprintln!("[pg] connect failed: {err}");
                ImError::Storage
            })?;
        // 多实例/并发测试同时启动时，CREATE TABLE IF NOT EXISTS 仍可能竞争
        // pg_type_typname_nsp_index；用事务级 advisory lock 串行化建表。
        let mut tx = pool.begin().await.map_err(|err| {
            eprintln!("[pg] schema tx failed: {err}");
            ImError::Storage
        })?;
        sqlx::query("SELECT pg_advisory_xact_lock(884201)")
            .execute(&mut *tx)
            .await
            .map_err(|err| {
                eprintln!("[pg] schema lock failed: {err}");
                ImError::Storage
            })?;
        sqlx::raw_sql(SCHEMA)
            .execute(&mut *tx)
            .await
            .map_err(|err| {
                eprintln!("[pg] schema failed: {err}");
                ImError::Storage
            })?;
        tx.commit().await.map_err(|err| {
            eprintln!("[pg] schema commit failed: {err}");
            ImError::Storage
        })?;

        let redis = Client::open(redis_url).map_err(|_| ImError::Transport)?;
        let mut conn = redis
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| ImError::Transport)?;
        let _: String = redis::cmd("PING")
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;

        Ok(Self { pool, redis })
    }

    async fn redis_conn(&self) -> Result<redis::aio::MultiplexedConnection, ImError> {
        self.redis
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| ImError::Transport)
    }

    async fn existing_ack(
        &self,
        sender_id: &str,
        client_msg_id: &str,
        conv_id: &str,
    ) -> Result<Frame, ImError> {
        let row: Option<(String, i64, i64)> = sqlx::query_as(
            "SELECT msg_id, seq, send_at FROM messages WHERE sender_id = $1 AND client_msg_id = $2",
        )
        .bind(sender_id)
        .bind(client_msg_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        row.map(|(msg_id, seq, at)| ack_frame(&msg_id, conv_id, seq, at))
            .ok_or(ImError::NotFound)
    }

    /// 服务端创建的群严格校验成员身份；未登记的旧会话保持兼容。
    async fn ensure_group_member(&self, conv_id: &str, user_id: &str) -> Result<(), ImError> {
        let owner: Option<String> =
            sqlx::query_scalar("SELECT owner_id FROM groups WHERE conv_id = $1")
                .bind(conv_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| ImError::Storage)?;
        if owner.is_none() {
            return Ok(());
        }
        let member: Option<String> = sqlx::query_scalar(
            "SELECT user_id FROM conversation_members WHERE conv_id = $1 AND user_id = $2",
        )
        .bind(conv_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        if member.is_none() {
            return Err(ImError::Unauthorized);
        }
        Ok(())
    }

    /// 学校统一开户；重复调用重置展示名/角色/口令，适合容器 bootstrap。
    pub async fn ensure_user(
        &self,
        user_id: &str,
        display_name: &str,
        password: &str,
        role: &str,
    ) -> Result<(), ImError> {
        if user_id.trim().is_empty() || password.is_empty() {
            return Err(ImError::invalid_argument("user"));
        }
        let salt = auth::new_salt();
        let hash = auth::hash_password(password, &salt);
        sqlx::query(
            "INSERT INTO users (user_id, display_name, password_salt, password_hash, role, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (user_id) DO UPDATE SET
               display_name  = excluded.display_name,
               password_salt = excluded.password_salt,
               password_hash = excluded.password_hash,
               role          = excluded.role",
        )
        .bind(user_id)
        .bind(display_name)
        .bind(salt.as_slice())
        .bind(hash.as_slice())
        .bind(role)
        .bind(now_millis())
        .execute(&self.pool)
        .await
        .map_err(|err| {
            eprintln!("[pg] ensure_user failed: {err}");
            ImError::Storage
        })?;
        Ok(())
    }

    /// 在事务内轮换会话密钥：把当前密钥退役于 `at_seq`，生成从 `at_seq+1` 生效的新版本。
    /// 成员变更后调用，使离群者/加入前历史无法被新密钥解开。
    async fn rotate_key(tx: &mut PgConnection, conv_id: &str, at_seq: i64) -> Result<(), ImError> {
        let current: Option<(i64,)> = sqlx::query_as(
            "SELECT epoch FROM conversation_keys
              WHERE conv_id = $1 AND until_seq IS NULL
              ORDER BY epoch DESC LIMIT 1",
        )
        .bind(conv_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;
        let new_epoch = current.map(|(epoch,)| epoch + 1).unwrap_or(1);

        sqlx::query(
            "UPDATE conversation_keys SET until_seq = GREATEST(COALESCE(until_seq, 0), $2)
              WHERE conv_id = $1 AND until_seq IS NULL",
        )
        .bind(conv_id)
        .bind(at_seq)
        .execute(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;

        let key = auth::random_key();
        sqlx::query(
            "INSERT INTO conversation_keys (conv_id, epoch, key, from_seq, until_seq, created_at)
             VALUES ($1, $2, $3, $4, NULL, $5)",
        )
        .bind(conv_id)
        .bind(new_epoch)
        .bind(key.as_slice())
        .bind(at_seq + 1)
        .bind(now_millis())
        .execute(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(())
    }
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

#[async_trait]
impl ServerStore for PgRedisStore {
    async fn on_join(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("join").code()));
        }
        if let Err(err) = self
            .ensure_group_member(&frame.conv_id, &frame.sender_id)
            .await
        {
            return Ok(error_frame(err.code()));
        }
        sqlx::query(
            "INSERT INTO conversation_members (conv_id, user_id, join_seq)
             VALUES ($1, $2, 0)
             ON CONFLICT (conv_id, user_id) DO NOTHING",
        )
        .bind(&frame.conv_id)
        .bind(&frame.sender_id)
        .execute(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(Frame {
            cmd: Cmd::JoinAck as i32,
            conv_id: frame.conv_id,
            sender_id: frame.sender_id,
            ..Default::default()
        })
    }

    async fn on_send_message(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() || frame.client_msg_id.is_empty()
        {
            return Ok(error_frame(
                ImError::invalid_argument("send_message").code(),
            ));
        }

        if let Err(err) = self
            .ensure_group_member(&frame.conv_id, &frame.sender_id)
            .await
        {
            return Ok(error_frame(err.code()));
        }
        let mut tx = self.pool.begin().await.map_err(|_| ImError::Storage)?;
        let existing: Option<(i64, i64)> = sqlx::query_as(
            "SELECT seq, send_at FROM messages WHERE sender_id = $1 AND client_msg_id = $2",
        )
        .bind(&frame.sender_id)
        .bind(&frame.client_msg_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;
        if let Some((seq, at)) = existing {
            tx.commit().await.map_err(|_| ImError::Storage)?;
            return Ok(ack_frame(&frame.msg_id, &frame.conv_id, seq, at));
        }

        let at = if frame.timestamp > 0 {
            frame.timestamp
        } else {
            now_millis()
        };
        // 会话级序号在 PG 事务内原子分配；并发下唯一索引兜底，不依赖 Redis。
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO conversations (conv_id, max_seq, last_msg_at)
             VALUES ($1, 1, $2)
             ON CONFLICT (conv_id) DO UPDATE SET
               max_seq = conversations.max_seq + 1,
               last_msg_at = GREATEST(conversations.last_msg_at, EXCLUDED.last_msg_at)
             RETURNING max_seq",
        )
        .bind(&frame.conv_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;

        sqlx::query(
            "INSERT INTO conversation_members (conv_id, user_id, join_seq)
             VALUES ($1, $2, 0)
             ON CONFLICT (conv_id, user_id) DO NOTHING",
        )
        .bind(&frame.conv_id)
        .bind(&frame.sender_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;

        let msg_id = if frame.msg_id.is_empty() {
            format!("srv:{}:{}", frame.conv_id, seq)
        } else {
            frame.msg_id.clone()
        };
        let msg_type = if frame.msg_type == 0 {
            1
        } else {
            frame.msg_type
        };

        let inserted = sqlx::query(
            "INSERT INTO messages
               (msg_id, conv_id, seq, sender_id, client_msg_id, msg_type, content, status, send_at,
                reply_to_msg_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(&msg_id)
        .bind(&frame.conv_id)
        .bind(seq)
        .bind(&frame.sender_id)
        .bind(&frame.client_msg_id)
        .bind(msg_type)
        .bind(&frame.payload)
        .bind(MessageStatus::Sent.as_i64())
        .bind(at)
        .bind(if frame.reply_to_msg_id.is_empty() {
            None::<&str>
        } else {
            Some(frame.reply_to_msg_id.as_str())
        })
        .execute(&mut *tx)
        .await;

        match inserted {
            Ok(_) => {
                tx.commit().await.map_err(|_| ImError::Storage)?;
                Ok(ack_frame(&msg_id, &frame.conv_id, seq, at))
            }
            Err(err) if is_unique_violation(&err) => {
                // 并发重试：权威版本以 PG 中已落库的行为准。
                drop(tx);
                self.existing_ack(&frame.sender_id, &frame.client_msg_id, &frame.conv_id)
                    .await
            }
            Err(_) => Err(ImError::Storage),
        }
    }

    async fn on_pull(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("conv_id").code()));
        }
        if let Err(err) = self
            .ensure_group_member(&frame.conv_id, &frame.sender_id)
            .await
        {
            return Ok(error_frame(err.code()));
        }
        let limit = frame.limit.max(0) as i64;
        let rows: Vec<(
            String,
            String,
            i64,
            String,
            String,
            i32,
            Vec<u8>,
            i32,
            i64,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT msg_id, conv_id, seq, sender_id, client_msg_id,
                        msg_type, content, status, send_at, reply_to_msg_id
                   FROM messages
                  WHERE conv_id = $1 AND seq > $2
                    AND seq > COALESCE(
                      (SELECT cm.join_seq FROM conversation_members cm
                        WHERE cm.conv_id = $1 AND cm.user_id = $4), 0)
                  ORDER BY seq ASC
                  LIMIT $3",
        )
        .bind(&frame.conv_id)
        .bind(frame.seq)
        .bind(limit)
        .bind(&frame.sender_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;

        let messages = rows
            .into_iter()
            .map(
                |(
                    msg_id,
                    conv_id,
                    seq,
                    sender_id,
                    client_msg_id,
                    msg_type,
                    content,
                    status,
                    send_at,
                    reply_to,
                )| {
                    PbMessage {
                        msg_id,
                        conv_id,
                        seq,
                        sender_id,
                        client_msg_id,
                        msg_type,
                        content,
                        status,
                        timestamp: send_at,
                        reply_to_msg_id: reply_to.unwrap_or_default(),
                    }
                },
            )
            .collect();

        Ok(Frame {
            cmd: Cmd::PullResult as i32,
            seq: frame.seq,
            conv_id: frame.conv_id,
            messages,
            ..Default::default()
        })
    }

    async fn on_receipt(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.msg_id.is_empty() || frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("receipt").code()));
        }
        if ReceiptKind::from_i64(frame.receipt_kind as i64).is_err() {
            return Ok(error_frame(
                ImError::invalid_argument("receipt_kind").code(),
            ));
        }
        if let Err(err) = self
            .ensure_group_member(&frame.conv_id, &frame.sender_id)
            .await
        {
            return Ok(error_frame(err.code()));
        }

        sqlx::query(
            "INSERT INTO conversation_members (conv_id, user_id, join_seq)
             VALUES ($1, $2, 0)
             ON CONFLICT (conv_id, user_id) DO NOTHING",
        )
        .bind(&frame.conv_id)
        .bind(&frame.sender_id)
        .execute(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;

        sqlx::query(
            "INSERT INTO receipts (msg_id, conv_id, user_id, kind, at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (msg_id, user_id) DO UPDATE SET
               kind = GREATEST(receipts.kind, EXCLUDED.kind),
               at = GREATEST(receipts.at, EXCLUDED.at)",
        )
        .bind(&frame.msg_id)
        .bind(&frame.conv_id)
        .bind(&frame.sender_id)
        .bind(frame.receipt_kind)
        .bind(frame.timestamp.max(now_millis()))
        .execute(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;

        Ok(Frame {
            cmd: Cmd::ReceiptAck as i32,
            msg_id: frame.msg_id,
            conv_id: frame.conv_id,
            seq: frame.seq,
            ..Default::default()
        })
    }

    async fn on_create_group(&self, frame: Frame) -> Result<Frame, ImError> {
        let title = frame.group_name.trim();
        if title.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(
                ImError::invalid_argument("create_group").code(),
            ));
        }
        // conv_id 由服务端生成，避免客户端猜 ID 造成跨租户冲突。
        let conv_id = format!("g_{}", Uuid::new_v4().simple());
        let at = now_millis();
        let mut members = std::collections::BTreeSet::new();
        members.insert(frame.sender_id.clone());
        for id in &frame.member_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                members.insert(trimmed.to_owned());
            }
        }

        let mut tx = self.pool.begin().await.map_err(|_| ImError::Storage)?;
        sqlx::query("INSERT INTO conversations (conv_id, max_seq, last_msg_at) VALUES ($1, 0, $2)")
            .bind(&conv_id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        sqlx::query(
            "INSERT INTO groups (conv_id, title, owner_id, created_at) VALUES ($1, $2, $3, $4)",
        )
        .bind(&conv_id)
        .bind(title)
        .bind(&frame.sender_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;
        for user_id in &members {
            sqlx::query(
                "INSERT INTO conversation_members (conv_id, user_id, join_seq)
                 VALUES ($1, $2, 0)
                 ON CONFLICT (conv_id, user_id) DO NOTHING",
            )
            .bind(&conv_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        }
        Self::rotate_key(&mut tx, &conv_id, 0).await?;
        tx.commit().await.map_err(|_| ImError::Storage)?;

        Ok(Frame {
            cmd: Cmd::CreateGroupAck as i32,
            conv_id,
            sender_id: frame.sender_id,
            group_name: title.to_owned(),
            member_ids: members.into_iter().collect(),
            ..Default::default()
        })
    }

    async fn on_invite_members(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(
                ImError::invalid_argument("invite_members").code(),
            ));
        }
        if let Err(err) = self
            .ensure_group_member(&frame.conv_id, &frame.sender_id)
            .await
        {
            return Ok(error_frame(err.code()));
        }
        let mut tx = self.pool.begin().await.map_err(|_| ImError::Storage)?;
        let max_seq: i64 =
            sqlx::query_scalar("SELECT max_seq FROM conversations WHERE conv_id = $1")
                .bind(&frame.conv_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| ImError::Storage)?;
        for id in &frame.member_ids {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 新成员从当前 max_seq 之后开始可见；已有成员 join_seq 不变。
            sqlx::query(
                "INSERT INTO conversation_members (conv_id, user_id, join_seq)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (conv_id, user_id) DO NOTHING",
            )
            .bind(&frame.conv_id)
            .bind(trimmed)
            .bind(max_seq)
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        }
        // 邀请可能引入新成员：轮换密钥，使新成员拿不到入群前密钥。
        Self::rotate_key(&mut tx, &frame.conv_id, max_seq).await?;
        tx.commit().await.map_err(|_| ImError::Storage)?;

        let members = self.conversation_members(&frame.conv_id).await?;
        Ok(Frame {
            cmd: Cmd::InviteMembersAck as i32,
            conv_id: frame.conv_id,
            member_ids: members,
            ..Default::default()
        })
    }

    async fn on_leave_group(&self, frame: Frame) -> Result<Frame, ImError> {
        if frame.conv_id.is_empty() || frame.sender_id.is_empty() {
            return Ok(error_frame(ImError::invalid_argument("leave_group").code()));
        }
        let owner: Option<String> =
            sqlx::query_scalar("SELECT owner_id FROM groups WHERE conv_id = $1")
                .bind(&frame.conv_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| ImError::Storage)?;
        if owner.as_deref() == Some(frame.sender_id.as_str()) {
            return Ok(error_frame(ImError::Conflict.code()));
        }
        let mut tx = self.pool.begin().await.map_err(|_| ImError::Storage)?;
        sqlx::query("DELETE FROM conversation_members WHERE conv_id = $1 AND user_id = $2")
            .bind(&frame.conv_id)
            .bind(&frame.sender_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        let max_seq: i64 =
            sqlx::query_scalar("SELECT max_seq FROM conversations WHERE conv_id = $1")
                .bind(&frame.conv_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| ImError::Storage)?;
        // 成员退出必须轮换密钥，旧密钥持有者无法解密后续消息。
        Self::rotate_key(&mut tx, &frame.conv_id, max_seq).await?;
        tx.commit().await.map_err(|_| ImError::Storage)?;
        Ok(Frame {
            cmd: Cmd::LeaveGroupAck as i32,
            conv_id: frame.conv_id,
            sender_id: frame.sender_id,
            ..Default::default()
        })
    }

    async fn register_route(
        &self,
        user_id: &str,
        device_id: &str,
        node_id: &str,
        conn_id: &str,
    ) -> Result<(), ImError> {
        let mut conn = self.redis_conn().await?;
        let key = format!("im:route:{user_id}");
        // HASH: field=device_id, value=node_id|conn_id|last_seen，支持跨节点路由扩展。
        let value = format!("{node_id}|{conn_id}|{}", now_millis());
        let _: usize = redis::cmd("HSET")
            .arg(&key)
            .arg(device_id)
            .arg(value)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;
        let _: () = redis::cmd("EXPIRE")
            .arg(&key)
            .arg(ROUTE_TTL_SECS)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;

        let presence = format!("im:presence:{user_id}:{device_id}");
        let _: () = redis::cmd("SET")
            .arg(presence)
            .arg(now_millis())
            .arg("EX")
            .arg(PRESENCE_TTL_SECS)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;
        Ok(())
    }

    async fn unregister_route(&self, user_id: &str, device_id: &str) -> Result<(), ImError> {
        let mut conn = self.redis_conn().await?;
        let key = format!("im:route:{user_id}");
        let _: usize = redis::cmd("HDEL")
            .arg(&key)
            .arg(device_id)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;
        let presence = format!("im:presence:{user_id}:{device_id}");
        let _: usize = redis::cmd("DEL")
            .arg(presence)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;
        Ok(())
    }

    async fn route_targets(&self, user_id: &str) -> Result<Vec<RouteTarget>, ImError> {
        let mut conn = self.redis_conn().await?;
        let key = format!("im:route:{user_id}");
        let entries: Vec<(String, String)> = redis::cmd("HGETALL")
            .arg(key)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;

        let mut targets = Vec::with_capacity(entries.len());
        for (device_id, value) in entries {
            let parts: Vec<&str> = value.split('|').collect();
            if parts.len() != 3 {
                continue;
            }
            targets.push(RouteTarget {
                user_id: user_id.to_owned(),
                device_id,
                node_id: parts[0].to_owned(),
                conn_id: parts[1].to_owned(),
                last_seen: parts[2].parse().unwrap_or(0),
            });
        }
        Ok(targets)
    }

    async fn conversation_members(&self, conv_id: &str) -> Result<Vec<String>, ImError> {
        let members: Vec<(String,)> = sqlx::query_as(
            "SELECT user_id FROM conversation_members WHERE conv_id = $1 ORDER BY user_id ASC",
        )
        .bind(conv_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(members.into_iter().map(|row| row.0).collect())
    }

    async fn publish_push(&self, node_id: &str, frame: &Frame) -> Result<(), ImError> {
        let bytes = encode(frame)?;
        let mut conn = self.redis_conn().await?;
        let _: usize = redis::cmd("PUBLISH")
            .arg(format!("im:push:{node_id}"))
            .arg(bytes)
            .query_async(&mut conn)
            .await
            .map_err(|_| ImError::Transport)?;
        Ok(())
    }

    #[allow(deprecated)] // redis 0.27 的 PubSub 仍需要独立 Connection。
    async fn subscribe_push(
        &self,
        node_id: &str,
        registry: Arc<ConnectionRegistry>,
    ) -> Result<(), ImError> {
        let conn = self
            .redis
            .get_async_connection()
            .await
            .map_err(|_| ImError::Transport)?;
        let mut pubsub = conn.into_pubsub();
        pubsub
            .subscribe(format!("im:push:{node_id}"))
            .await
            .map_err(|_| ImError::Transport)?;

        let mut messages = pubsub.on_message();
        while let Some(message) = messages.next().await {
            let bytes: Vec<u8> = message.get_payload().map_err(|_| ImError::Transport)?;
            if let Ok(frame) = decode(&bytes) {
                // 帧里已带 target_conn_id，目标节点只需按本机注册表投递。
                let target_conn_id = frame.target_conn_id.clone();
                let _ = registry.send(&target_conn_id, frame);
            }
        }
        Ok(())
    }

    async fn list_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        let rows: Vec<(String, i64, i64, Option<String>)> = sqlx::query_as(
            "SELECT c.conv_id, c.max_seq, c.last_msg_at, g.title
               FROM conversations c
               LEFT JOIN groups g ON g.conv_id = c.conv_id
              ORDER BY c.last_msg_at DESC LIMIT 200",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;

        Ok(rows
            .into_iter()
            .map(
                |(conv_id, max_seq, last_msg_at, group_title)| Conversation {
                    conv_id: conv_id.clone(),
                    conv_key: conv_id.clone(),
                    kind: if conv_id.starts_with("g_") {
                        ConversationKind::Group
                    } else {
                        ConversationKind::Single
                    },
                    title: group_title.unwrap_or_else(|| conv_id.clone()),
                    max_seq,
                    last_msg_at,
                    join_seq: 0,
                    unread: 0,
                },
            )
            .collect())
    }

    async fn list_conversations_for(&self, user_id: &str) -> Result<Vec<Conversation>, ImError> {
        let rows: Vec<(String, i64, i64, Option<String>, i64)> = sqlx::query_as(
            "SELECT c.conv_id, c.max_seq, c.last_msg_at, g.title, cm.join_seq
               FROM conversations c
               JOIN conversation_members cm ON cm.conv_id = c.conv_id AND cm.user_id = $1
               LEFT JOIN groups g ON g.conv_id = c.conv_id
              ORDER BY c.last_msg_at DESC LIMIT 200",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;

        Ok(rows
            .into_iter()
            .map(
                |(conv_id, max_seq, last_msg_at, group_title, join_seq)| Conversation {
                    conv_id: conv_id.clone(),
                    conv_key: conv_id.clone(),
                    kind: if conv_id.starts_with("g_") {
                        ConversationKind::Group
                    } else {
                        ConversationKind::Single
                    },
                    title: group_title.unwrap_or_else(|| conv_id.clone()),
                    max_seq,
                    last_msg_at,
                    join_seq,
                    unread: 0,
                },
            )
            .collect())
    }

    async fn list_messages(&self, conv_id: &str, limit: i64) -> Result<Vec<Message>, ImError> {
        let rows: Vec<(
            String,
            String,
            i64,
            String,
            String,
            i32,
            Vec<u8>,
            i32,
            i64,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT msg_id, conv_id, seq, sender_id, client_msg_id,
                        msg_type, content, status, send_at, reply_to_msg_id
                   FROM messages
                  WHERE conv_id = $1
                  ORDER BY seq DESC
                  LIMIT $2",
        )
        .bind(conv_id)
        .bind(limit.max(0))
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;

        Ok(rows
            .into_iter()
            .rev()
            .map(
                |(
                    msg_id,
                    conv_id,
                    seq,
                    sender_id,
                    client_msg_id,
                    msg_type,
                    content,
                    status,
                    send_at,
                    reply_to,
                )| {
                    Message {
                        msg_id,
                        conv_id,
                        seq,
                        sender_id,
                        client_msg_id,
                        msg_type,
                        content,
                        status: MessageStatus::from_i64(status as i64)
                            .unwrap_or(MessageStatus::Sent),
                        send_at,
                        reply_to: reply_to.filter(|id| !id.is_empty()),
                    }
                },
            )
            .collect())
    }

    async fn list_users(&self) -> Result<Vec<String>, ImError> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT user_id FROM users \
             UNION SELECT DISTINCT user_id FROM conversation_members \
             UNION SELECT DISTINCT sender_id FROM messages ORDER BY 1",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(rows.into_iter().map(|(user,)| user).collect())
    }

    async fn verify_login(&self, user_id: &str, password: &str) -> Result<(), ImError> {
        let row: Option<(Vec<u8>, Vec<u8>)> =
            sqlx::query_as("SELECT password_salt, password_hash FROM users WHERE user_id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| ImError::Storage)?;
        let Some((salt, hash)) = row else {
            return Err(ImError::Unauthorized);
        };
        if auth::verify_password(password, &salt, &hash) {
            Ok(())
        } else {
            Err(ImError::Unauthorized)
        }
    }

    async fn ensure_user(
        &self,
        user_id: &str,
        display_name: &str,
        password: &str,
        role: &str,
    ) -> Result<(), ImError> {
        PgRedisStore::ensure_user(self, user_id, display_name, password, role).await
    }

    async fn session_keys(&self, user_id: &str) -> Result<Vec<SessionKey>, ImError> {
        let mut tx = self.pool.begin().await.map_err(|_| ImError::Storage)?;
        // 与 schema 初始化共用同一事务级 advisory lock，避免多实例/并发测试
        // 在 DDL 与首次密钥生成之间产生锁竞争；配合 ON CONFLICT 兜底。
        sqlx::query("SELECT pg_advisory_xact_lock(884201)")
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        // 单聊会话在首次消息前可能没有 conversations 行；成员会话统一补齐。
        sqlx::query(
            "INSERT INTO conversations (conv_id, max_seq, last_msg_at)
             SELECT cm.conv_id, 0, 0 FROM conversation_members cm
             WHERE cm.user_id = $1
             ON CONFLICT (conv_id) DO NOTHING",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;

        // 为每个缺少“当前有效密钥”的成员会话补齐：旧会话补 epoch=1，
        // 已有退役版本则取 max(epoch)+1，避免覆盖历史版本。
        let missing: Vec<(String, i64)> = sqlx::query_as(
            "SELECT cm.conv_id, COALESCE(MAX(k.epoch), 0) + 1 AS next_epoch
               FROM conversation_members cm
               LEFT JOIN conversation_keys k ON k.conv_id = cm.conv_id
              WHERE cm.user_id = $1
                AND NOT EXISTS (
                  SELECT 1 FROM conversation_keys kc
                   WHERE kc.conv_id = cm.conv_id AND kc.until_seq IS NULL
                )
              GROUP BY cm.conv_id
              ORDER BY cm.conv_id",
        )
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| ImError::Storage)?;
        for (conv_id, next_epoch) in missing {
            let key = auth::random_key();
            sqlx::query(
                "INSERT INTO conversation_keys (conv_id, epoch, key, from_seq, until_seq, created_at)
                 VALUES ($1, $2, $3, 0, NULL, $4)
                 ON CONFLICT (conv_id, epoch) DO NOTHING",
            )
            .bind(&conv_id)
            .bind(next_epoch)
            .bind(key.as_slice())
            .bind(now_millis())
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        }
        tx.commit().await.map_err(|_| ImError::Storage)?;

        // 只下发该成员可见范围内的版本：当前有效密钥，或退役时间晚于其 join_seq 的旧版本
        // （用于解密在途旧密钥消息）。加入前已退役的旧密钥不下发，从而解不开入群前历史。
        let rows: Vec<(String, i64, Vec<u8>, bool)> = sqlx::query_as(
            "SELECT k.conv_id, k.epoch, k.key, (k.until_seq IS NULL) AS is_current
               FROM conversation_keys k
               JOIN conversation_members cm ON cm.conv_id = k.conv_id AND cm.user_id = $1
              WHERE k.until_seq IS NULL OR k.until_seq > cm.join_seq
              ORDER BY k.conv_id, k.epoch ASC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(rows
            .into_iter()
            .map(|(conv_id, epoch, key, is_current)| SessionKey {
                conv_id,
                epoch,
                key,
                is_current,
            })
            .collect())
    }

    async fn add_object_ref(&self, object_key: &str, conv_id: &str) -> Result<(), ImError> {
        sqlx::query(
            "INSERT INTO object_refs (object_key, conv_id) VALUES ($1, $2)
             ON CONFLICT (object_key, conv_id) DO NOTHING",
        )
        .bind(object_key)
        .bind(conv_id)
        .execute(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(())
    }

    async fn object_ref_allows(&self, object_key: &str, user_id: &str) -> Result<bool, ImError> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS (
               SELECT 1 FROM object_refs r
               JOIN conversation_members m ON m.conv_id = r.conv_id AND m.user_id = $2
               WHERE r.object_key = $1
             )",
        )
        .bind(object_key)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(allowed)
    }

    async fn ensure_object_key(&self, object_key: &str) -> Result<Vec<u8>, ImError> {
        let key = auth::random_key();
        let row: (Vec<u8>,) = sqlx::query_as(
            "INSERT INTO object_keys (object_key, key, created_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (object_key) DO UPDATE SET object_key = excluded.object_key
             RETURNING key",
        )
        .bind(object_key)
        .bind(key.as_slice())
        .bind(now_millis())
        .fetch_one(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(row.0)
    }

    async fn object_key(&self, object_key: &str) -> Result<Option<Vec<u8>>, ImError> {
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("SELECT key FROM object_keys WHERE object_key = $1")
                .bind(object_key)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| ImError::Storage)?;
        Ok(row.map(|(key,)| key))
    }

    async fn org_snapshot(&self) -> Result<OrgSnapshot, ImError> {
        let unit_rows: Vec<(String, String, Option<String>, String)> =
            sqlx::query_as("SELECT unit_id, name, parent_id, kind FROM org_units ORDER BY unit_id")
                .fetch_all(&self.pool)
                .await
                .map_err(|_| ImError::Storage)?;
        let member_rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT m.unit_id, m.user_id, COALESCE(u.display_name, m.user_id), m.role
               FROM org_memberships m
               LEFT JOIN users u ON u.user_id = m.user_id
              ORDER BY m.unit_id, m.user_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|_| ImError::Storage)?;
        Ok(OrgSnapshot {
            units: unit_rows
                .into_iter()
                .map(|(unit_id, name, parent_id, kind)| OrgUnit {
                    unit_id,
                    name,
                    parent_id,
                    kind,
                })
                .collect(),
            members: member_rows
                .into_iter()
                .map(|(unit_id, user_id, display_name, role)| OrgMember {
                    unit_id,
                    user_id,
                    display_name,
                    role,
                })
                .collect(),
        })
    }

    async fn ensure_org(&self, snapshot: &OrgSnapshot) -> Result<(), ImError> {
        let mut tx = self.pool.begin().await.map_err(|_| ImError::Storage)?;
        for unit in &snapshot.units {
            sqlx::query(
                "INSERT INTO org_units (unit_id, name, parent_id, kind, created_at)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (unit_id) DO UPDATE SET
                   name = excluded.name, parent_id = excluded.parent_id, kind = excluded.kind",
            )
            .bind(&unit.unit_id)
            .bind(&unit.name)
            .bind(&unit.parent_id)
            .bind(&unit.kind)
            .bind(now_millis())
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        }
        for member in &snapshot.members {
            // 目录导入只建立档案与展示名；口令由 IM_BOOTSTRAP_USER 或管理台单独设置。
            // 空 salt/hash 使得无法用空口令登录（verify_login 必然返回 Unauthorized）。
            sqlx::query(
                "INSERT INTO users (user_id, display_name, password_salt, password_hash, role, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (user_id) DO UPDATE SET display_name = excluded.display_name",
            )
            .bind(&member.user_id)
            .bind(&member.display_name)
            .bind(Vec::<u8>::new())
            .bind(Vec::<u8>::new())
            .bind(&member.role)
            .bind(now_millis())
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
            sqlx::query(
                "INSERT INTO org_memberships (unit_id, user_id, role) VALUES ($1, $2, $3)
                 ON CONFLICT (unit_id, user_id) DO UPDATE SET role = excluded.role",
            )
            .bind(&member.unit_id)
            .bind(&member.user_id)
            .bind(&member.role)
            .execute(&mut *tx)
            .await
            .map_err(|_| ImError::Storage)?;
        }
        tx.commit().await.map_err(|_| ImError::Storage)?;
        Ok(())
    }
}
