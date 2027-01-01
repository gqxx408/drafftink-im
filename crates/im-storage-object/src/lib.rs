//! S3 兼容对象存储适配器（MinIO / AWS S3）。
//!
//! 约束：只实现 ObjectStore 端口，不理解消息语义；对象内容是调用方已加密的密文。
//! 凭据只从环境变量读取，不写进代码、日志或前端配置。

use std::collections::HashMap;
use std::env;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use hmac::{Hmac, Mac};
use im_ports::{conv_id_from_object_key, Cipher, ImError, ObjectGrant, ObjectOp, ObjectStore};
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// AWS Signature V4 的签名材料；仅依赖标准 S3 路径风格 URL。
struct Signer {
    endpoint: String,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
}

impl Signer {
    fn host(&self) -> String {
        self.endpoint
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .to_owned()
    }

    fn canonical_uri(&self, key: &str) -> String {
        format!("/{}/{}", self.bucket, key)
    }

    fn object_url(&self, key: &str) -> String {
        format!(
            "{}/{}/{}",
            self.endpoint.trim_end_matches('/'),
            self.bucket,
            key
        )
    }

    /// 返回 Authorization 头、x-amz-date 与 payload hash。
    fn sign(&self, method: &str, canonical_uri: &str, payload: &[u8]) -> (String, String, String) {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let payload_hash = sha256_hex(payload);
        let host = self.host();

        let canonical_headers = format!(
            "host:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
            host, payload_hash, amz_date
        );
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method, canonical_uri, "", canonical_headers, signed_headers, payload_hash
        );
        let scope = format!("{}/{}/s3/aws4_request", date_stamp, self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            scope,
            sha256_hex(canonical_request.as_bytes())
        );

        let k_date = hmac_sha256(
            format!("AWS4{}", self.secret_key).as_bytes(),
            date_stamp.as_bytes(),
        );
        let k_region = hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
            self.access_key, scope, signed_headers, signature
        );
        (authorization, amz_date, payload_hash)
    }

    fn headers(&self, method: &str, key: &str, payload: &[u8]) -> (String, String, String) {
        self.sign(method, &self.canonical_uri(key), payload)
    }
}

pub struct S3ObjectStore {
    signer: Signer,
    client: Client,
}

impl S3ObjectStore {
    /// 从环境变量构造：`IM_OBJECT_ENDPOINT` / `IM_OBJECT_BUCKET` /
    /// `IM_OBJECT_ACCESS_KEY` / `IM_OBJECT_SECRET_KEY` / `IM_OBJECT_REGION`。
    pub fn from_env() -> Result<Self, ImError> {
        let endpoint = env::var("IM_OBJECT_ENDPOINT").map_err(|_| ImError::Storage)?;
        let bucket = env::var("IM_OBJECT_BUCKET").map_err(|_| ImError::Storage)?;
        let access_key = env::var("IM_OBJECT_ACCESS_KEY").map_err(|_| ImError::Storage)?;
        let secret_key = env::var("IM_OBJECT_SECRET_KEY").map_err(|_| ImError::Storage)?;
        let region = env::var("IM_OBJECT_REGION").unwrap_or_else(|_| "us-east-1".to_owned());

        Ok(Self {
            signer: Signer {
                endpoint,
                bucket,
                region,
                access_key,
                secret_key,
            },
            client: Client::new(),
        })
    }

    /// 确保 bucket 存在；409 视为已存在。用于私有化部署自检。
    pub fn ensure_bucket(&self) -> Result<(), ImError> {
        let uri = format!("/{}", self.signer.bucket);
        let (authorization, amz_date, payload_hash) = self.signer.sign("PUT", &uri, b"");
        let url = format!(
            "{}/{}",
            self.signer.endpoint.trim_end_matches('/'),
            self.signer.bucket
        );
        let response = self
            .client
            .put(url)
            .header("Authorization", authorization)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .send()
            .map_err(|_| ImError::Storage)?;
        if response.status().is_success() || response.status().as_u16() == 409 {
            Ok(())
        } else {
            Err(ImError::Storage)
        }
    }

    /// SigV4 查询串预签名（path-style）：返回带短期有效期的 PUT/GET/DELETE URL。
    /// 服务端持有长期凭据，客户端只拿短期 URL，不再接触 access/secret key。
    pub fn presign(&self, method: &str, key: &str, expires_secs: u64) -> Result<String, ImError> {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let host = self.signer.host();
        let canonical_uri = format!("/{}/{}", self.signer.bucket, key);
        let scope = format!("{}/{}/s3/aws4_request", date_stamp, self.signer.region);
        let credential = format!("{}/{}", self.signer.access_key, scope);
        let expires = expires_secs.clamp(1, 604_800);

        let mut params = [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
            ("X-Amz-Credential", credential),
            ("X-Amz-Date", amz_date.clone()),
            ("X-Amz-Expires", expires.to_string()),
            ("X-Amz-SignedHeaders", "host".to_owned()),
        ];
        params.sort_by(|a, b| a.0.cmp(b.0));
        let canonical_query = params
            .iter()
            .map(|(name, value)| format!("{}={}", uri_encode(name), uri_encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let canonical_headers = format!("host:{host}\n");
        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\nhost\nUNSIGNED-PAYLOAD"
        );
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );

        let k_date = hmac_sha256(
            format!("AWS4{}", self.signer.secret_key).as_bytes(),
            date_stamp.as_bytes(),
        );
        let k_region = hmac_sha256(&k_date, self.signer.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        Ok(format!(
            "{}/{}/{}?{canonical_query}&X-Amz-Signature={signature}",
            self.signer.endpoint.trim_end_matches('/'),
            self.signer.bucket,
            key,
        ))
    }
}

/// SigV4 查询参数编码：保留 RFC3986 unreserved 字符，其余（含 `/`）百分号编码。
fn uri_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 客户端对象存储：不持有任何 S3 凭据，仅通过服务端签发的短期 URL 读写。
/// 对象字节用服务端托管的**对象级独立密钥**加密（与会话密钥解耦），
/// 因此转发到其它会话后，目标成员仍可用同一对象密钥解密。
/// 对象键必须带会话命名空间（`conv/{conv_id}/...`），会话 id 从键前缀解析。
pub struct PresignedObjectStore {
    grant: Arc<dyn ObjectGrant>,
    cipher: Arc<dyn Cipher>,
    http: Client,
}

impl PresignedObjectStore {
    pub fn new(grant: Arc<dyn ObjectGrant>, cipher: Arc<dyn Cipher>) -> Self {
        Self {
            grant,
            cipher,
            http: Client::new(),
        }
    }

    fn conv_for_key(key: &str) -> Result<&str, ImError> {
        conv_id_from_object_key(key).ok_or(ImError::invalid_argument("object_key"))
    }

    fn grant_reply(&self, op: ObjectOp, key: &str) -> Result<im_ports::ObjectGrantReply, ImError> {
        let conv_id = Self::conv_for_key(key)?;
        let reply = self.grant.grant(op, conv_id, key)?;
        if reply.url.is_empty() {
            return Err(ImError::Storage);
        }
        if reply.object_key_material.len() != 32 {
            return Err(ImError::Crypto);
        }
        Ok(reply)
    }
}

impl ObjectStore for PresignedObjectStore {
    fn put(&self, key: &str, plain: &[u8]) -> Result<(), ImError> {
        let reply = self.grant_reply(ObjectOp::Put, key)?;
        let cipher_text = self
            .cipher
            .encrypt_with_key(&reply.object_key_material, plain)?;
        let response = self
            .http
            .put(reply.url)
            .body(cipher_text)
            .send()
            .map_err(|_| ImError::Storage)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(ImError::Storage)
        }
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, ImError> {
        let reply = self.grant_reply(ObjectOp::Get, key)?;
        let response = self
            .http
            .get(reply.url)
            .send()
            .map_err(|_| ImError::Storage)?;
        if !response.status().is_success() {
            return Err(ImError::Storage);
        }
        let cipher_text = response
            .bytes()
            .map(|bytes| bytes.to_vec())
            .map_err(|_| ImError::Storage)?;
        self.cipher
            .decrypt_with_key(&reply.object_key_material, &cipher_text)
    }

    fn delete(&self, key: &str) -> Result<(), ImError> {
        let conv_id = Self::conv_for_key(key)?;
        let reply = self.grant.grant(ObjectOp::Delete, conv_id, key)?;
        if reply.url.is_empty() {
            return Err(ImError::Storage);
        }
        let response = self
            .http
            .delete(reply.url)
            .send()
            .map_err(|_| ImError::Storage)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(ImError::Storage)
        }
    }
}

/// 离线演示对象存储：以设备密钥加密后存内存，接口与预签名版本一致（调用方传明文）。
pub struct LocalCipherObjectStore {
    inner: InMemoryObjectStore,
    cipher: Arc<dyn Cipher>,
}

impl LocalCipherObjectStore {
    pub fn new(cipher: Arc<dyn Cipher>) -> Self {
        Self {
            inner: InMemoryObjectStore::default(),
            cipher,
        }
    }
}

impl ObjectStore for LocalCipherObjectStore {
    fn put(&self, key: &str, plain: &[u8]) -> Result<(), ImError> {
        let cipher_text = self.cipher.encrypt(plain)?;
        self.inner.put(key, &cipher_text)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, ImError> {
        let cipher_text = self.inner.get(key)?;
        self.cipher.decrypt(&cipher_text)
    }

    fn delete(&self, key: &str) -> Result<(), ImError> {
        self.inner.delete(key)
    }
}

impl ObjectStore for S3ObjectStore {
    fn put(&self, key: &str, bytes: &[u8]) -> Result<(), ImError> {
        let (authorization, amz_date, payload_hash) = self.signer.headers("PUT", key, bytes);
        let response = self
            .client
            .put(self.signer.object_url(key))
            .header("Authorization", authorization)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .body(bytes.to_vec())
            .send()
            .map_err(|_| ImError::Storage)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(ImError::Storage)
        }
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, ImError> {
        let (authorization, amz_date, payload_hash) = self.signer.headers("GET", key, b"");
        let response = self
            .client
            .get(self.signer.object_url(key))
            .header("Authorization", authorization)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .send()
            .map_err(|_| ImError::Storage)?;
        if !response.status().is_success() {
            return Err(ImError::Storage);
        }
        response
            .bytes()
            .map(|b| b.to_vec())
            .map_err(|_| ImError::Storage)
    }

    fn delete(&self, key: &str) -> Result<(), ImError> {
        let (authorization, amz_date, payload_hash) = self.signer.headers("DELETE", key, b"");
        let response = self
            .client
            .delete(self.signer.object_url(key))
            .header("Authorization", authorization)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .send()
            .map_err(|_| ImError::Storage)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(ImError::Storage)
        }
    }
}

/// 测试与离线演示用的内存对象存储；不在磁盘持久化。
#[derive(Default)]
pub struct InMemoryObjectStore {
    objects: Mutex<HashMap<String, Vec<u8>>>,
}

impl ObjectStore for InMemoryObjectStore {
    fn put(&self, key: &str, bytes: &[u8]) -> Result<(), ImError> {
        self.objects
            .lock()
            .map_err(|_| ImError::Storage)?
            .insert(key.to_owned(), bytes.to_vec());
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, ImError> {
        self.objects
            .lock()
            .map_err(|_| ImError::Storage)?
            .get(key)
            .cloned()
            .ok_or(ImError::NotFound)
    }

    fn delete(&self, key: &str) -> Result<(), ImError> {
        self.objects
            .lock()
            .map_err(|_| ImError::Storage)?
            .remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_store_round_trip() {
        let store = InMemoryObjectStore::default();
        store.put("attachments/a.bin", b"cipher").unwrap();
        assert_eq!(store.get("attachments/a.bin").unwrap(), b"cipher");
        store.delete("attachments/a.bin").unwrap();
        assert_eq!(store.get("attachments/a.bin"), Err(ImError::NotFound));
    }

    #[test]
    fn sigv4_authorization_has_expected_shape() {
        let signer = Signer {
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "im-attachments".into(),
            region: "us-east-1".into(),
            access_key: "test-access".into(),
            secret_key: "test-secret".into(),
        };
        let (authorization, _, payload_hash) =
            signer.headers("PUT", "attachments/a.bin", b"payload");
        assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=test-access/"));
        assert!(authorization.contains("/us-east-1/s3/aws4_request"));
        assert_eq!(payload_hash, sha256_hex(b"payload"));
    }

    fn test_store() -> S3ObjectStore {
        S3ObjectStore {
            signer: Signer {
                endpoint: "http://127.0.0.1:9000".into(),
                bucket: "im-attachments".into(),
                region: "us-east-1".into(),
                access_key: "test-access".into(),
                secret_key: "test-secret".into(),
            },
            client: Client::new(),
        }
    }

    #[test]
    fn presigned_url_has_sorted_query_and_signature() {
        let store = test_store();
        let url = store
            .presign("PUT", "conv/g_grade3/attachments/a.bin", 300)
            .unwrap();
        assert!(url
            .starts_with("http://127.0.0.1:9000/im-attachments/conv/g_grade3/attachments/a.bin?"));
        // 查询参数按名称排序，凭据中的 `/` 必须百分号编码。
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-Credential=test-access%2F"));
        assert!(url.contains("X-Amz-Expires=300"));
        assert!(url.contains("X-Amz-SignedHeaders=host"));
        let sig = url.split("X-Amz-Signature=").nth(1).unwrap();
        assert_eq!(sig.len(), 64);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(url.find("X-Amz-Algorithm").unwrap() < url.find("X-Amz-Credential").unwrap());
        assert!(url.find("X-Amz-Credential").unwrap() < url.find("X-Amz-Date").unwrap());
    }

    struct FakeGrant {
        ops: Mutex<Vec<(ObjectOp, String, String)>>,
        url: String,
    }

    impl ObjectGrant for FakeGrant {
        fn grant(
            &self,
            op: ObjectOp,
            conv_id: &str,
            object_key: &str,
        ) -> Result<im_ports::ObjectGrantReply, ImError> {
            self.ops
                .lock()
                .unwrap()
                .push((op, conv_id.to_owned(), object_key.to_owned()));
            Ok(im_ports::ObjectGrantReply {
                url: self.url.clone(),
                expires_in: 300,
                object_key_material: vec![7u8; 32],
            })
        }
    }

    struct TestCipher;

    impl Cipher for TestCipher {
        fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(plain.to_vec())
        }
        fn decrypt(&self, cipher: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(cipher.to_vec())
        }
        fn encrypt_with_key(&self, _key: &[u8], plain: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(plain.to_vec())
        }
        fn decrypt_with_key(&self, _key: &[u8], cipher: &[u8]) -> Result<Vec<u8>, ImError> {
            Ok(cipher.to_vec())
        }
    }

    #[test]
    fn presigned_store_derives_conversation_and_rejects_legacy_keys() {
        let grant = Arc::new(FakeGrant {
            ops: Mutex::new(Vec::new()),
            url: "http://127.0.0.1:1/unreachable".into(),
        });
        let store = PresignedObjectStore::new(grant.clone(), Arc::new(TestCipher));
        // 旧格式键（无会话命名空间）直接拒绝，不发起授权请求。
        assert_eq!(
            store.get("attachments/legacy.bin"),
            Err(ImError::InvalidArgument)
        );
        assert!(grant.ops.lock().unwrap().is_empty());

        // 合法键会按会话申请授权（此处 URL 不可达，故网络阶段失败，但授权已发出）。
        assert_eq!(
            store.get("conv/g_grade3/attachments/a.bin"),
            Err(ImError::Storage)
        );
        let ops = grant.ops.lock().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].0, ObjectOp::Get);
        assert_eq!(ops[0].1, "g_grade3");
    }
}
