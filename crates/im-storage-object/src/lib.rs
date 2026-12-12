//! S3 兼容对象存储适配器（MinIO / AWS S3）。
//!
//! 约束：只实现 ObjectStore 端口，不理解消息语义；对象内容是调用方已加密的密文。
//! 凭据只从环境变量读取，不写进代码、日志或前端配置。

use std::collections::HashMap;
use std::env;
use std::sync::Mutex;

use chrono::Utc;
use hmac::{Hmac, Mac};
use im_ports::{ImError, ObjectStore};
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
}
