//! 对象存储访问授权：客户端不再持有 S3 凭据，只向服务端申请短期预签名 URL。
//!
//! 授权规则（全部基于服务端权威数据，不信任客户端自报）：
//! - put / delete：请求者必须是对象键前缀所属会话的成员，且键前缀必须等于请求会话；
//! - get：请求者是对象所属会话成员，或该对象已通过转发登记授权给请求者所在会话；
//! - refer（转发登记）：请求者能读该对象且是目标会话成员，登记后目标会话成员可读。
//!
//! 对象键统一为 `conv/{conv_id}/{kind}/{name}`，写入隔离由前缀强制。

use std::sync::Arc;

use im_ports::{conv_id_from_object_key, is_valid_object_key, ImError, ObjectOp};
use serde::{Deserialize, Serialize};

use crate::store::ServerStore;

/// 预签名 URL 默认有效期（秒）。
pub const GRANT_TTL_SECS: i64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectGrantRequest {
    pub op: ObjectOp,
    pub conv_id: String,
    pub object_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectGrantResponse {
    pub url: String,
    pub expires_in: i64,
    /// 对象级 32 字节密钥的 hex；put/get 时下发，refer 时为空（旧对象兼容为空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_key_material: Option<String>,
}

/// 预签名器抽象：生产由 `S3ObjectStore` 实现（凭据仅在服务端）；测试可注入假实现。
pub trait ObjectPresigner: Send + Sync {
    fn presign(&self, op: ObjectOp, object_key: &str, expires_in: i64) -> Result<String, ImError>;
}

async fn is_member(store: &dyn ServerStore, conv_id: &str, user_id: &str) -> Result<bool, ImError> {
    Ok(store
        .conversation_members(conv_id)
        .await?
        .iter()
        .any(|member| member == user_id))
}

/// 校验成员身份并签发授权；`presigner` 为 None 表示服务端未配置对象存储。
pub async fn authorize_grant(
    store: &dyn ServerStore,
    user_id: &str,
    request: &ObjectGrantRequest,
    presigner: Option<&Arc<dyn ObjectPresigner>>,
) -> Result<ObjectGrantResponse, ImError> {
    if user_id.is_empty() {
        return Err(ImError::Unauthorized);
    }
    if !is_valid_object_key(&request.object_key) {
        return Err(ImError::invalid_argument("object_key"));
    }
    let key_conv = conv_id_from_object_key(&request.object_key)
        .ok_or(ImError::invalid_argument("object_key"))?;

    // 对象级独立密钥：写入时生成并持久化，读取时按对象 key 返回同一把密钥，
    // 与会话密钥解耦，从而转发到其它会话后仍能解密同一对象。
    let object_key_material = match request.op {
        ObjectOp::Put => {
            if request.conv_id != key_conv || !is_member(store, key_conv, user_id).await? {
                return Err(ImError::Unauthorized);
            }
            Some(hex::encode(
                store.ensure_object_key(&request.object_key).await?,
            ))
        }
        ObjectOp::Delete => {
            if request.conv_id != key_conv || !is_member(store, key_conv, user_id).await? {
                return Err(ImError::Unauthorized);
            }
            None
        }
        ObjectOp::Get => {
            let direct = is_member(store, key_conv, user_id).await?;
            if !direct
                && !store
                    .object_ref_allows(&request.object_key, user_id)
                    .await?
            {
                return Err(ImError::Unauthorized);
            }
            store
                .object_key(&request.object_key)
                .await?
                .map(hex::encode)
        }
        ObjectOp::Refer => {
            let can_read = is_member(store, key_conv, user_id).await?
                || store
                    .object_ref_allows(&request.object_key, user_id)
                    .await?;
            if !can_read || !is_member(store, &request.conv_id, user_id).await? {
                return Err(ImError::Unauthorized);
            }
            // 只登记授权，不签发 URL；幂等。
            store
                .add_object_ref(&request.object_key, &request.conv_id)
                .await?;
            return Ok(ObjectGrantResponse {
                url: String::new(),
                expires_in: 0,
                object_key_material: None,
            });
        }
    };

    let presigner = presigner.ok_or(ImError::Storage)?;
    let url = presigner.presign(request.op, &request.object_key, GRANT_TTL_SECS)?;
    Ok(ObjectGrantResponse {
        url,
        expires_in: GRANT_TTL_SECS,
        object_key_material,
    })
}

/// 生产预签名实现：把对象操作映射到 S3 方法，凭据只在服务端内存中。
impl ObjectPresigner for im_storage_object::S3ObjectStore {
    fn presign(&self, op: ObjectOp, object_key: &str, expires_in: i64) -> Result<String, ImError> {
        let method = match op {
            ObjectOp::Put => "PUT",
            ObjectOp::Get => "GET",
            ObjectOp::Delete => "DELETE",
            ObjectOp::Refer => return Err(ImError::invalid_argument("object_op")),
        };
        self.presign(method, object_key, expires_in.max(1) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InMemoryStore;
    use im_protocol::{Cmd, Frame};

    struct FakePresigner;

    impl ObjectPresigner for FakePresigner {
        fn presign(&self, op: ObjectOp, key: &str, expires_in: i64) -> Result<String, ImError> {
            Ok(format!(
                "https://objects.test/{op:?}/{key}?exp={expires_in}"
            ))
        }
    }

    async fn join(store: &InMemoryStore, conv_id: &str, user: &str) {
        store
            .on_join(Frame {
                cmd: Cmd::Join as i32,
                conv_id: conv_id.to_owned(),
                sender_id: user.to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    fn request(op: ObjectOp, conv_id: &str, object_key: &str) -> ObjectGrantRequest {
        ObjectGrantRequest {
            op,
            conv_id: conv_id.to_owned(),
            object_key: object_key.to_owned(),
        }
    }

    #[tokio::test]
    async fn put_and_get_require_membership_and_key_namespace() {
        let store = InMemoryStore::default();
        join(&store, "g_class", "alice").await;
        join(&store, "g_class", "bob").await;
        join(&store, "g_other", "mallory").await;
        let presigner: Arc<dyn ObjectPresigner> = Arc::new(FakePresigner);
        let key = "conv/g_class/attachments/a.bin";

        // 成员可写本会话前缀。
        let put = authorize_grant(
            &store,
            "alice",
            &request(ObjectOp::Put, "g_class", key),
            Some(&presigner),
        )
        .await
        .unwrap();
        assert!(put.url.contains("Put/conv/g_class/attachments/a.bin"));
        assert_eq!(put.expires_in, GRANT_TTL_SECS);
        let dek = hex::decode(put.object_key_material.as_deref().unwrap()).unwrap();
        assert_eq!(dek.len(), 32);

        // 非成员读写均拒绝。
        assert_eq!(
            authorize_grant(
                &store,
                "mallory",
                &request(ObjectOp::Put, "g_class", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
        assert_eq!(
            authorize_grant(
                &store,
                "mallory",
                &request(ObjectOp::Get, "g_class", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
        // 越权写：请求会话与键前缀不一致。
        assert_eq!(
            authorize_grant(
                &store,
                "alice",
                &request(ObjectOp::Put, "g_other", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
        // 成员可读本会话对象。
        let get = authorize_grant(
            &store,
            "bob",
            &request(ObjectOp::Get, "g_class", key),
            Some(&presigner),
        )
        .await
        .unwrap();
        assert!(get.url.contains("Get/conv/g_class/attachments/a.bin"));
        assert_eq!(get.object_key_material, put.object_key_material);
    }

    #[tokio::test]
    async fn refer_grants_target_conversation_members_read_access() {
        let store = InMemoryStore::default();
        join(&store, "g_src", "alice").await;
        join(&store, "g_dst", "alice").await;
        join(&store, "g_dst", "charlie").await;
        join(&store, "g_dst", "bob").await;
        let presigner: Arc<dyn ObjectPresigner> = Arc::new(FakePresigner);
        let key = "conv/g_src/attachments/a.bin";

        // 转发前：目标会话成员 charlie 无法读取。
        assert_eq!(
            authorize_grant(
                &store,
                "charlie",
                &request(ObjectOp::Get, "g_src", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
        // refer 只允许能读该对象且属于目标会话的成员发起：
        // mallory 两者都不是；bob 属于目标会话但不是源会话成员（读不到对象）。
        assert_eq!(
            authorize_grant(
                &store,
                "bob",
                &request(ObjectOp::Refer, "g_dst", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
        assert_eq!(
            authorize_grant(
                &store,
                "mallory",
                &request(ObjectOp::Refer, "g_dst", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
        let refer = authorize_grant(
            &store,
            "alice",
            &request(ObjectOp::Refer, "g_dst", key),
            Some(&presigner),
        )
        .await
        .unwrap();
        assert!(refer.url.is_empty());
        assert_eq!(refer.expires_in, 0);

        // 登记后：目标会话成员 charlie 可读；非成员仍拒绝。
        let get = authorize_grant(
            &store,
            "charlie",
            &request(ObjectOp::Get, "g_src", key),
            Some(&presigner),
        )
        .await
        .unwrap();
        assert!(get.url.contains("Get/conv/g_src/attachments/a.bin"));
        assert_eq!(
            authorize_grant(
                &store,
                "mallory",
                &request(ObjectOp::Get, "g_src", key),
                Some(&presigner)
            )
            .await,
            Err(ImError::Unauthorized)
        );
    }

    #[tokio::test]
    async fn invalid_keys_and_missing_presigner_fail_closed() {
        let store = InMemoryStore::default();
        join(&store, "g_class", "alice").await;

        let presigner: Arc<dyn ObjectPresigner> = Arc::new(FakePresigner);
        for key in [
            "attachments/legacy.bin",
            "conv/g_class/../../etc/passwd",
            "conv/g_class/x",
        ] {
            let err = authorize_grant(
                &store,
                "alice",
                &request(ObjectOp::Put, "g_class", key),
                Some(&presigner),
            )
            .await
            .unwrap_err();
            assert_eq!(
                err,
                ImError::InvalidArgument,
                "key {key} should be rejected"
            );
        }

        // 服务端未配置对象存储：授权校验通过后签名为 None → Storage 错误（失败关闭）。
        let err = authorize_grant(
            &store,
            "alice",
            &request(ObjectOp::Put, "g_class", "conv/g_class/attachments/a.bin"),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(err, ImError::Storage);
    }
}
