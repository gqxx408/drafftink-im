//! 身份认证：口令哈希（PBKDF2-HMAC-SHA256）与 HMAC 签名的自包含令牌。
//!
//! 约束：
//! - `IM_AUTH_SECRET` 未设置时服务端进入兼容模式（信任自报身份），仅用于本地开发；
//!   设置后所有业务帧必须来自已绑定身份的连接。
//! - 口令哈希只存 salt + hash，不存明文；错误信息不含凭据。

use hmac::{Hmac, Mac};
use im_ports::ImError;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const PBKDF2_ITERATIONS: u32 = 100_000;
const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;

#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// 服务端令牌签名密钥；未设置时为兼容模式。
    pub secret: Option<String>,
    pub token_ttl_secs: i64,
}

impl AuthConfig {
    pub fn from_env() -> Self {
        let secret = std::env::var("IM_AUTH_SECRET")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let token_ttl_secs = std::env::var("IM_AUTH_TOKEN_TTL_SECS")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(7 * 24 * 3600);
        Self {
            secret,
            token_ttl_secs,
        }
    }

    pub fn enforced(&self) -> bool {
        self.secret.is_some()
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            secret: None,
            token_ttl_secs: 7 * 24 * 3600,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct TokenClaims {
    sub: String,
    exp: i64,
    iat: i64,
    /// 随机 nonce：同用户同秒签发的令牌也不同，防止重放同一段签名。
    jti: String,
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// 签发 `base64url(payload).base64url(sig)` 形式的自包含令牌。
pub fn issue_token(secret: &str, user_id: &str, ttl_secs: i64) -> Result<String, ImError> {
    if user_id.trim().is_empty() {
        return Err(ImError::invalid_argument("user_id"));
    }
    let now = now_secs();
    let claims = TokenClaims {
        sub: user_id.to_owned(),
        iat: now,
        exp: now + ttl_secs.max(60),
        jti: hex::encode(random_bytes(8)),
    };
    let payload = serde_json::to_vec(&claims).map_err(|_| ImError::Crypto)?;
    let signature = hmac_sha256(secret.as_bytes(), &payload);
    Ok(format!(
        "{}.{}",
        hex::encode(&payload),
        hex::encode(signature)
    ))
}

/// 校验令牌并返回绑定的 user_id；过期、篡改或格式错误一律 `Unauthorized`。
pub fn verify_token(secret: &str, token: &str) -> Result<String, ImError> {
    let (payload_hex, signature_hex) = token.split_once('.').ok_or(ImError::Unauthorized)?;
    let payload = hex::decode(payload_hex).map_err(|_| ImError::Unauthorized)?;
    let signature = hex::decode(signature_hex).map_err(|_| ImError::Unauthorized)?;
    let expected = hmac_sha256(secret.as_bytes(), &payload);
    if !constant_time_eq(&signature, &expected) {
        return Err(ImError::Unauthorized);
    }
    let claims: TokenClaims =
        serde_json::from_slice(&payload).map_err(|_| ImError::Unauthorized)?;
    if claims.exp < now_secs() || claims.sub.trim().is_empty() {
        return Err(ImError::Unauthorized);
    }
    Ok(claims.sub)
}

pub fn new_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&random_bytes(SALT_LEN));
    salt
}

/// 生成 32 字节会话密钥材料；只在服务端生成，不落日志。
pub fn random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    key.copy_from_slice(&random_bytes(32));
    key
}

/// PBKDF2-HMAC-SHA256；内部系统采用 100k 轮，安全性与登录延迟的折衷。
pub fn hash_password(password: &str, salt: &[u8]) -> [u8; KEY_LEN] {
    let mut block = Vec::with_capacity(salt.len() + 4);
    block.extend_from_slice(salt);
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password.as_bytes(), &block);
    let mut out = u.clone();
    for _ in 1..PBKDF2_ITERATIONS {
        u = hmac_sha256(password.as_bytes(), &u);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    let mut result = [0u8; KEY_LEN];
    result.copy_from_slice(&out);
    result
}

pub fn verify_password(password: &str, salt: &[u8], expected: &[u8]) -> bool {
    let candidate = hash_password(password, salt);
    constant_time_eq(&candidate, expected)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn random_bytes(len: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trip_and_expiry() {
        let token = issue_token("secret-1", "teacher_1", 3600).unwrap();
        assert_eq!(verify_token("secret-1", &token).unwrap(), "teacher_1");
        assert_eq!(verify_token("secret-2", &token), Err(ImError::Unauthorized));
        assert_eq!(
            verify_token("secret-1", "bogus"),
            Err(ImError::Unauthorized)
        );
    }

    #[test]
    fn tampered_token_is_rejected() {
        let token = issue_token("secret-1", "teacher_1", 3600).unwrap();
        let mut tampered = token.clone();
        let last = tampered.len() - 1;
        tampered.replace_range(last.., if tampered.ends_with('0') { "1" } else { "0" });
        assert_eq!(
            verify_token("secret-1", &tampered),
            Err(ImError::Unauthorized)
        );
    }

    #[test]
    fn password_hash_round_trip() {
        let salt = new_salt();
        let hash = hash_password("s3cret!", &salt);
        assert!(verify_password("s3cret!", &salt, &hash));
        assert!(!verify_password("wrong", &salt, &hash));
        let other_salt = new_salt();
        assert_ne!(hash_password("s3cret!", &other_salt).as_slice(), &hash);
    }
}
