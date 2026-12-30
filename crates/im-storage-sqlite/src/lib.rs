//! SQLite 本地存储适配器：WAL、幂等写入、单调位点、三层回执。
//! 只实现 im-ports::MessageStore，不含业务编排。

use std::{path::Path, sync::Mutex};

use im_domain::can_transition;
use im_ports::{
    Conversation, ConversationKind, ImError, Message, MessageStatus, MessageStore, Receipt,
    ReceiptKind, Seq,
};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Row, Transaction};

pub struct SqliteMessageStore {
    conn: Mutex<Connection>,
}

impl SqliteMessageStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ImError> {
        let conn = Connection::open(path).map_err(map_storage)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS conversations (
              conv_id      TEXT PRIMARY KEY,
              conv_key     TEXT NOT NULL UNIQUE,
              kind         INTEGER NOT NULL,
              title        TEXT NOT NULL,
              max_seq      INTEGER NOT NULL DEFAULT 0,
              last_msg_at  INTEGER NOT NULL DEFAULT 0,
              join_seq     INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS messages (
              msg_id        TEXT PRIMARY KEY,
              conv_id       TEXT NOT NULL REFERENCES conversations(conv_id),
              seq           INTEGER NOT NULL DEFAULT 0,
              sender_id     TEXT NOT NULL,
              client_msg_id TEXT NOT NULL,
              msg_type      INTEGER NOT NULL DEFAULT 1,
              content       BLOB NOT NULL,
              status        INTEGER NOT NULL DEFAULT 0,
              send_at       INTEGER NOT NULL,
              reply_to      TEXT,
              UNIQUE (sender_id, client_msg_id)
            );
            -- pending 消息 seq=0 不参与唯一约束；权威序号才有 (conv_id, seq) 唯一性。
            CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_conv_seq
              ON messages (conv_id, seq) WHERE seq > 0;
            CREATE INDEX IF NOT EXISTS idx_messages_pull
              ON messages (conv_id, seq, send_at);

            CREATE TABLE IF NOT EXISTS conversation_state (
              conv_id           TEXT PRIMARY KEY REFERENCES conversations(conv_id),
              delivered_cursor  INTEGER NOT NULL DEFAULT 0,
              read_seq          INTEGER NOT NULL DEFAULT 0,
              unread            INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS receipts (
              msg_id   TEXT NOT NULL REFERENCES messages(msg_id),
              conv_id  TEXT NOT NULL,
              user_id  TEXT NOT NULL,
              kind     INTEGER NOT NULL,
              at       INTEGER NOT NULL,
              PRIMARY KEY (msg_id, user_id)
            );
            CREATE INDEX IF NOT EXISTS idx_receipts_conv ON receipts (conv_id);

            CREATE TABLE IF NOT EXISTS conversation_members (
              conv_id  TEXT NOT NULL REFERENCES conversations(conv_id),
              user_id  TEXT NOT NULL,
              PRIMARY KEY (conv_id, user_id)
            );
            ",
        )
        .map_err(map_storage)?;

        // 兼容已有本地库：旧 messages 表没有 reply_to 列时补上。
        let has_reply_to = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(messages)")
                .map_err(map_storage)?;
            let columns = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(map_storage)?;
            columns
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_storage)?
                .iter()
                .any(|name| name == "reply_to")
        };
        if !has_reply_to {
            conn.execute_batch("ALTER TABLE messages ADD COLUMN reply_to TEXT;")
                .map_err(map_storage)?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

fn map_storage(_: rusqlite::Error) -> ImError {
    ImError::Storage
}

fn is_unique_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _) if e.code == ErrorCode::ConstraintViolation
    )
}

fn conversation_from_row(row: &Row<'_>) -> rusqlite::Result<Conversation> {
    let kind = row.get::<_, i64>("kind")?;
    Ok(Conversation {
        conv_id: row.get("conv_id")?,
        conv_key: row.get("conv_key")?,
        kind: ConversationKind::from_i64(kind).unwrap_or_default(),
        title: row.get("title")?,
        max_seq: row.get("max_seq")?,
        last_msg_at: row.get("last_msg_at")?,
        join_seq: row.get("join_seq")?,
        unread: row.get("unread")?,
    })
}

fn message_from_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    let status = row.get::<_, i64>("status")?;
    Ok(Message {
        msg_id: row.get("msg_id")?,
        conv_id: row.get("conv_id")?,
        seq: row.get("seq")?,
        sender_id: row.get("sender_id")?,
        client_msg_id: row.get("client_msg_id")?,
        msg_type: row.get("msg_type")?,
        content: row.get("content")?,
        status: MessageStatus::from_i64(status).unwrap_or(MessageStatus::Sending),
        send_at: row.get("send_at")?,
        reply_to: row.get("reply_to")?,
    })
}

fn receipt_from_row(row: &Row<'_>) -> rusqlite::Result<Receipt> {
    let kind = row.get::<_, i64>("kind")?;
    Ok(Receipt {
        msg_id: row.get("msg_id")?,
        conv_id: row.get("conv_id")?,
        user_id: row.get("user_id")?,
        kind: ReceiptKind::from_i64(kind).unwrap_or(ReceiptKind::Delivered),
        at: row.get("at")?,
    })
}

fn query_message(tx: &Transaction<'_>, msg_id: &str) -> rusqlite::Result<Option<Message>> {
    tx.query_row(
        "SELECT msg_id, conv_id, seq, sender_id, client_msg_id, msg_type,
                content, status, send_at, reply_to
           FROM messages WHERE msg_id = ?1",
        params![msg_id],
        message_from_row,
    )
    .optional()
}

const CONVERSATION_SELECT: &str = "
    SELECT c.conv_id, c.conv_key, c.kind, c.title, c.max_seq,
           c.last_msg_at, c.join_seq, COALESCE(s.unread, 0) AS unread
      FROM conversations c
      LEFT JOIN conversation_state s ON s.conv_id = c.conv_id
";

impl MessageStore for SqliteMessageStore {
    fn ensure_conversation(&self, conv: &Conversation) -> Result<(), ImError> {
        let mut conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let tx = conn.transaction().map_err(map_storage)?;
        tx.execute(
            "INSERT INTO conversations
               (conv_id, conv_key, kind, title, max_seq, last_msg_at, join_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(conv_id) DO UPDATE SET
               title       = excluded.title,
               max_seq     = MAX(conversations.max_seq, excluded.max_seq),
               last_msg_at = MAX(conversations.last_msg_at, excluded.last_msg_at),
               join_seq    = MAX(conversations.join_seq, excluded.join_seq)",
            params![
                conv.conv_id,
                conv.conv_key,
                conv.kind.as_i64(),
                conv.title,
                conv.max_seq,
                conv.last_msg_at,
                conv.join_seq,
            ],
        )
        .map_err(map_storage)?;
        tx.execute(
            "INSERT OR IGNORE INTO conversation_state (conv_id) VALUES (?1)",
            params![conv.conv_id],
        )
        .map_err(map_storage)?;
        tx.commit().map_err(map_storage)
    }

    fn get_conversation(&self, conv_id: &str) -> Result<Option<Conversation>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.query_row(
            &format!("{CONVERSATION_SELECT} WHERE c.conv_id = ?1"),
            params![conv_id],
            conversation_from_row,
        )
        .optional()
        .map_err(map_storage)
    }

    fn list_conversations(&self) -> Result<Vec<Conversation>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let mut stmt = conn
            .prepare(&format!(
                "{CONVERSATION_SELECT} ORDER BY c.last_msg_at DESC, c.conv_id ASC"
            ))
            .map_err(map_storage)?;
        let rows = stmt
            .query_map([], conversation_from_row)
            .map_err(map_storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_storage)
    }

    fn insert_message(&self, msg: &Message) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.execute(
            "INSERT INTO messages
               (msg_id, conv_id, seq, sender_id, client_msg_id, msg_type,
                content, status, send_at, reply_to)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT DO NOTHING",
            params![
                msg.msg_id,
                msg.conv_id,
                msg.seq,
                msg.sender_id,
                msg.client_msg_id,
                msg.msg_type,
                msg.content,
                msg.status.as_i64(),
                msg.send_at,
                msg.reply_to,
            ],
        )
        .map_err(map_storage)?;
        Ok(())
    }

    fn get_message(&self, msg_id: &str) -> Result<Option<Message>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.query_row(
            "SELECT msg_id, conv_id, seq, sender_id, client_msg_id, msg_type,
                    content, status, send_at, reply_to
               FROM messages WHERE msg_id = ?1",
            params![msg_id],
            message_from_row,
        )
        .optional()
        .map_err(map_storage)
    }

    fn ack_message(&self, msg_id: &str, seq: Seq, at: i64) -> Result<Message, ImError> {
        if seq <= 0 {
            return Err(ImError::invalid_argument("seq"));
        }
        let mut conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let tx = conn.transaction().map_err(map_storage)?;

        let mut msg = query_message(&tx, msg_id)
            .map_err(map_storage)?
            .ok_or(ImError::NotFound)?;

        // 幂等：同一权威序号重复 ACK 直接返回。
        if msg.status == MessageStatus::Sent && msg.seq == seq {
            tx.commit().map_err(map_storage)?;
            return Ok(msg);
        }
        if !can_transition(msg.status, MessageStatus::Sent) {
            return Err(ImError::Conflict);
        }

        let update = tx.execute(
            "UPDATE messages SET seq = ?1, status = ?2
              WHERE msg_id = ?3 AND (seq = 0 OR seq = ?1)",
            params![seq, MessageStatus::Sent.as_i64(), msg_id],
        );

        match update {
            Ok(1) => {
                msg.seq = seq;
                msg.status = MessageStatus::Sent;
            }
            Ok(0) => {
                // 已存在其它版本：按权威序号查重，命中则删除本地 pending，保持幂等。
                let existing = tx
                    .query_row(
                        "SELECT msg_id, conv_id, seq, sender_id, client_msg_id, msg_type,
                                content, status, send_at, reply_to
                           FROM messages WHERE conv_id = ?1 AND seq = ?2",
                        params![msg.conv_id, seq],
                        message_from_row,
                    )
                    .optional()
                    .map_err(map_storage)?;
                if let Some(existing) = existing {
                    tx.execute("DELETE FROM messages WHERE msg_id = ?1", params![msg_id])
                        .map_err(map_storage)?;
                    tx.commit().map_err(map_storage)?;
                    return Ok(existing);
                }
                return Err(ImError::Conflict);
            }
            Ok(_) => return Err(ImError::Conflict),
            Err(err) if is_unique_violation(&err) => {
                // 并发下同一 (conv_id, seq) 已被别人写入，按幂等处理。
                let existing = tx
                    .query_row(
                        "SELECT msg_id, conv_id, seq, sender_id, client_msg_id, msg_type,
                                content, status, send_at, reply_to
                           FROM messages WHERE conv_id = ?1 AND seq = ?2",
                        params![msg.conv_id, seq],
                        message_from_row,
                    )
                    .optional()
                    .map_err(map_storage)?;
                if let Some(existing) = existing {
                    tx.execute("DELETE FROM messages WHERE msg_id = ?1", params![msg_id])
                        .map_err(map_storage)?;
                    tx.commit().map_err(map_storage)?;
                    return Ok(existing);
                }
                return Err(ImError::Conflict);
            }
            Err(err) => return Err(map_storage(err)),
        }

        tx.execute(
            "UPDATE conversations
                SET max_seq = MAX(max_seq, ?1), last_msg_at = MAX(last_msg_at, ?2)
              WHERE conv_id = ?3",
            params![seq, at, msg.conv_id],
        )
        .map_err(map_storage)?;
        tx.commit().map_err(map_storage)?;
        Ok(msg)
    }

    fn mark_failed(&self, msg_id: &str) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.execute(
            "UPDATE messages SET status = ?1 WHERE msg_id = ?2 AND status != ?3",
            params![
                MessageStatus::Failed.as_i64(),
                msg_id,
                MessageStatus::Sent.as_i64()
            ],
        )
        .map_err(map_storage)?;
        Ok(())
    }

    fn list_messages(
        &self,
        conv_id: &str,
        after_seq: Seq,
        limit: i64,
    ) -> Result<Vec<Message>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT msg_id, conv_id, seq, sender_id, client_msg_id, msg_type,
                        content, status, send_at, reply_to
                   FROM messages
                  WHERE conv_id = ?1 AND (seq > ?2 OR seq = 0)
                  ORDER BY CASE WHEN seq = 0 THEN 1 ELSE 0 END, seq ASC, send_at ASC
                  LIMIT ?3",
            )
            .map_err(map_storage)?;
        let rows = stmt
            .query_map(params![conv_id, after_seq, limit], message_from_row)
            .map_err(map_storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_storage)
    }

    fn advance_max_seq(&self, conv_id: &str, seq: Seq, at: i64) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let affected = conn
            .execute(
                "UPDATE conversations
                    SET max_seq = MAX(max_seq, ?1), last_msg_at = MAX(last_msg_at, ?2)
                  WHERE conv_id = ?3",
                params![seq, at, conv_id],
            )
            .map_err(map_storage)?;
        if affected == 0 {
            return Err(ImError::NotFound);
        }
        Ok(())
    }

    fn get_cursor(&self, conv_id: &str) -> Result<Seq, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.query_row(
            "SELECT delivered_cursor FROM conversation_state WHERE conv_id = ?1",
            params![conv_id],
            |row| row.get::<_, Seq>(0),
        )
        .optional()
        .map(|v| v.unwrap_or(0))
        .map_err(map_storage)
    }

    fn set_cursor(&self, conv_id: &str, cursor: Seq) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.execute(
            "INSERT INTO conversation_state (conv_id, delivered_cursor) VALUES (?1, ?2)
             ON CONFLICT(conv_id) DO UPDATE SET
               delivered_cursor = MAX(conversation_state.delivered_cursor, excluded.delivered_cursor)",
            params![conv_id, cursor],
        )
        .map_err(map_storage)?;
        Ok(())
    }

    fn get_read_seq(&self, conv_id: &str) -> Result<Seq, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.query_row(
            "SELECT read_seq FROM conversation_state WHERE conv_id = ?1",
            params![conv_id],
            |row| row.get::<_, Seq>(0),
        )
        .optional()
        .map(|v| v.unwrap_or(0))
        .map_err(map_storage)
    }

    fn set_read_seq(&self, conv_id: &str, read_seq: Seq) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.execute(
            "INSERT INTO conversation_state (conv_id, read_seq) VALUES (?1, ?2)
             ON CONFLICT(conv_id) DO UPDATE SET
               read_seq = MAX(conversation_state.read_seq, excluded.read_seq)",
            params![conv_id, read_seq],
        )
        .map_err(map_storage)?;
        Ok(())
    }

    fn set_unread(&self, conv_id: &str, unread: i64) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.execute(
            "UPDATE conversation_state SET unread = ?1 WHERE conv_id = ?2",
            params![unread.max(0), conv_id],
        )
        .map_err(map_storage)?;
        Ok(())
    }

    fn add_receipt(&self, receipt: &Receipt) -> Result<(), ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        conn.execute(
            "INSERT INTO receipts (msg_id, conv_id, user_id, kind, at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(msg_id, user_id) DO UPDATE SET
               kind = CASE WHEN excluded.kind > receipts.kind THEN excluded.kind ELSE receipts.kind END,
               at   = CASE WHEN excluded.kind > receipts.kind THEN excluded.at ELSE receipts.at END",
            params![
                receipt.msg_id,
                receipt.conv_id,
                receipt.user_id,
                receipt.kind.as_i64(),
                receipt.at,
            ],
        )
        .map_err(map_storage)?;
        Ok(())
    }

    fn list_receipts(&self, conv_id: &str) -> Result<Vec<Receipt>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT msg_id, conv_id, user_id, kind, at
                   FROM receipts WHERE conv_id = ?1 ORDER BY at ASC",
            )
            .map_err(map_storage)?;
        let rows = stmt
            .query_map(params![conv_id], receipt_from_row)
            .map_err(map_storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_storage)
    }

    fn replace_conversation_members(
        &self,
        conv_id: &str,
        members: &[String],
    ) -> Result<(), ImError> {
        let mut conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let tx = conn.transaction().map_err(map_storage)?;
        tx.execute(
            "DELETE FROM conversation_members WHERE conv_id = ?1",
            params![conv_id],
        )
        .map_err(map_storage)?;
        for user_id in members {
            tx.execute(
                "INSERT OR IGNORE INTO conversation_members (conv_id, user_id) VALUES (?1, ?2)",
                params![conv_id, user_id],
            )
            .map_err(map_storage)?;
        }
        tx.commit().map_err(map_storage)
    }

    fn conversation_members(&self, conv_id: &str) -> Result<Vec<String>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT user_id FROM conversation_members
                  WHERE conv_id = ?1 ORDER BY user_id ASC",
            )
            .map_err(map_storage)?;
        let rows = stmt
            .query_map(params![conv_id], |row| row.get::<_, String>(0))
            .map_err(map_storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_storage)
    }

    fn list_known_users(&self) -> Result<Vec<String>, ImError> {
        let conn = self.conn.lock().map_err(|_| ImError::Storage)?;
        let mut stmt = conn
            .prepare(
                "SELECT user_id FROM conversation_members
                 UNION SELECT sender_id FROM messages
                 UNION SELECT substr(conv_key, 3, instr(substr(conv_key, 3), '_') - 1)
                   FROM conversations WHERE kind = 1
                 UNION SELECT substr(conv_key, 3 + instr(substr(conv_key, 3), '_'))
                   FROM conversations WHERE kind = 1
                 ORDER BY 1",
            )
            .map_err(map_storage)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_storage)?;
        let mut users: Vec<String> = rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_storage)?
            .into_iter()
            .filter(|id| !id.is_empty())
            .collect();
        if !users.contains(&"teacher_1".to_owned()) {
            users.push("teacher_1".to_owned());
            users.sort();
        }
        Ok(users)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use im_ports::ConvId;

    fn conv(conv_id: &str) -> Conversation {
        Conversation {
            conv_id: conv_id.to_owned(),
            conv_key: conv_id.to_owned(),
            kind: ConversationKind::Single,
            title: "测试会话".to_owned(),
            max_seq: 0,
            last_msg_at: 100,
            join_seq: 0,
            unread: 0,
        }
    }

    fn msg(msg_id: &str, conv_id: &str, client: &str, seq: Seq, sender: &str) -> Message {
        Message {
            msg_id: msg_id.to_owned(),
            conv_id: conv_id.to_owned(),
            seq,
            sender_id: sender.to_owned(),
            client_msg_id: client.to_owned(),
            msg_type: 1,
            content: vec![1, 2, 3],
            status: MessageStatus::Sending,
            send_at: 100,
            reply_to: None,
        }
    }

    fn store() -> SqliteMessageStore {
        SqliteMessageStore::open(":memory:").unwrap()
    }

    #[test]
    fn insert_is_idempotent_and_ack_is_monotonic() {
        let db = store();
        let id: ConvId = "s_a_b".to_owned();
        db.ensure_conversation(&conv(&id)).unwrap();

        let m = msg("m1", &id, "c1", 0, "me");
        db.insert_message(&m).unwrap();
        db.insert_message(&m).unwrap(); // client_msg_id 冲突应静默忽略

        let acked = db.ack_message("m1", 7, 200).unwrap();
        assert_eq!(acked.seq, 7);
        assert_eq!(acked.status, MessageStatus::Sent);
        assert_eq!(db.ack_message("m1", 7, 300).unwrap(), acked);

        let c = db.get_conversation(&id).unwrap().unwrap();
        assert_eq!(c.max_seq, 7);
        assert_eq!(c.last_msg_at, 200);
    }

    #[test]
    fn ack_conflict_returns_existing_authoritative_message() {
        let db = store();
        let id = "s_a_b";
        db.ensure_conversation(&conv(id)).unwrap();

        let incoming = msg("remote", id, "remote-c1", 5, "peer");
        db.insert_message(&incoming).unwrap();

        let pending = msg("local", id, "local-c1", 0, "me");
        db.insert_message(&pending).unwrap();

        let resolved = db.ack_message("local", 5, 210).unwrap();
        assert_eq!(resolved.msg_id, "remote");
        assert!(db.get_message("local").unwrap().is_none());
    }

    #[test]
    fn cursors_and_read_seq_only_move_forward() {
        let db = store();
        let id = "s_a_b";
        db.ensure_conversation(&conv(id)).unwrap();

        db.set_cursor(id, 10).unwrap();
        db.set_cursor(id, 4).unwrap();
        assert_eq!(db.get_cursor(id).unwrap(), 10);

        db.set_read_seq(id, 8).unwrap();
        db.set_read_seq(id, 6).unwrap();
        db.set_unread(id, im_domain::unread_count(8, 10, 0))
            .unwrap();
        assert_eq!(db.get_conversation(id).unwrap().unwrap().unread, 2);
    }

    #[test]
    fn weaker_receipt_cannot_override_stronger_one() {
        let db = store();
        let id = "s_a_b";
        db.ensure_conversation(&conv(id)).unwrap();
        let m = msg("m1", id, "c1", 1, "me");
        db.insert_message(&m).unwrap();

        db.add_receipt(&Receipt {
            msg_id: "m1".into(),
            conv_id: id.into(),
            user_id: "peer".into(),
            kind: ReceiptKind::Confirmed,
            at: 20,
        })
        .unwrap();
        db.add_receipt(&Receipt {
            msg_id: "m1".into(),
            conv_id: id.into(),
            user_id: "peer".into(),
            kind: ReceiptKind::Delivered,
            at: 30,
        })
        .unwrap();

        let receipts = db.list_receipts(id).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].kind, ReceiptKind::Confirmed);
        assert_eq!(receipts[0].at, 20);
    }

    #[test]
    fn conversation_members_are_persisted_and_replaceable() {
        let db = store();
        let id = "g_grade3";
        db.ensure_conversation(&conv(id)).unwrap();
        db.replace_conversation_members(id, &["teacher_1".into(), "student_9".into()])
            .unwrap();
        assert_eq!(
            db.conversation_members(id).unwrap(),
            vec!["student_9".to_owned(), "teacher_1".to_owned()]
        );
        db.replace_conversation_members(id, &["teacher_1".into(), "student_8".into()])
            .unwrap();
        assert_eq!(
            db.conversation_members(id).unwrap(),
            vec!["student_8".to_owned(), "teacher_1".to_owned()]
        );
        assert!(db
            .list_known_users()
            .unwrap()
            .contains(&"student_8".to_owned()));
    }
}
