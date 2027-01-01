//! AES-256-GCM 字段级加密。
//!
//! 密文布局：12 字节随机 nonce + AEAD 密文（含 tag）。
//! 元数据（seq / sender / 时间）保持明文以支持高速检索，符合设计文档 §5.5。

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use im_ports::{Cipher, ImError};
use rand::RngCore;

const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

pub struct Aes256GcmCipher {
    cipher: Aes256Gcm,
}

impl Aes256GcmCipher {
    /// 密钥必须由组装层从安全存储加载；本 crate 不持久化、不记录密钥。
    pub fn new(key: [u8; KEY_LEN]) -> Self {
        let cipher =
            Aes256Gcm::new_from_slice(&key).expect("AES-256-GCM key length is fixed at 32 bytes");
        Self { cipher }
    }

    /// 仅用于生成首次启动的本地演示密钥；生产应由系统凭据库托管。
    pub fn generate_key() -> [u8; KEY_LEN] {
        let mut key = [0u8; KEY_LEN];
        rand::thread_rng().fill_bytes(&mut key);
        key
    }
}

impl Cipher for Aes256GcmCipher {
    fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>, ImError> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let sealed = self
            .cipher
            .encrypt(nonce, plain)
            .map_err(|_| ImError::Crypto)?;

        let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn decrypt(&self, cipher_text: &[u8]) -> Result<Vec<u8>, ImError> {
        if cipher_text.len() <= NONCE_LEN {
            return Err(ImError::Crypto);
        }
        let (nonce_bytes, sealed) = cipher_text.split_at(NONCE_LEN);
        let nonce = Nonce::from_slice(nonce_bytes);
        self.cipher
            .decrypt(nonce, sealed)
            .map_err(|_| ImError::Crypto)
    }

    fn encrypt_with_key(&self, key: &[u8], plain: &[u8]) -> Result<Vec<u8>, ImError> {
        let keyed = Aes256Gcm::new_from_slice(key).map_err(|_| ImError::Crypto)?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let sealed = keyed.encrypt(nonce, plain).map_err(|_| ImError::Crypto)?;
        let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn decrypt_with_key(&self, key: &[u8], cipher_text: &[u8]) -> Result<Vec<u8>, ImError> {
        if cipher_text.len() <= NONCE_LEN || key.len() != KEY_LEN {
            return Err(ImError::Crypto);
        }
        let keyed = Aes256Gcm::new_from_slice(key).map_err(|_| ImError::Crypto)?;
        let (nonce_bytes, sealed) = cipher_text.split_at(NONCE_LEN);
        let nonce = Nonce::from_slice(nonce_bytes);
        keyed.decrypt(nonce, sealed).map_err(|_| ImError::Crypto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_plain_text() {
        let cipher = Aes256GcmCipher::new(Aes256GcmCipher::generate_key());
        let plain = "明天 17:00 前提交".as_bytes();
        let encrypted = cipher.encrypt(plain).unwrap();
        assert_ne!(encrypted, plain);
        assert_eq!(cipher.decrypt(&encrypted).unwrap(), plain);
    }

    #[test]
    fn fresh_nonce_means_same_plain_has_different_cipher() {
        let cipher = Aes256GcmCipher::new(Aes256GcmCipher::generate_key());
        let a = cipher.encrypt(b"same").unwrap();
        let b = cipher.encrypt(b"same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn tampered_cipher_is_rejected() {
        let cipher = Aes256GcmCipher::new(Aes256GcmCipher::generate_key());
        let mut encrypted = cipher.encrypt(b"payload").unwrap();
        let last = encrypted.len() - 1;
        encrypted[last] ^= 0x01;
        assert_eq!(cipher.decrypt(&encrypted).unwrap_err(), ImError::Crypto);
    }

    #[test]
    fn wrong_key_cannot_decrypt() {
        let a = Aes256GcmCipher::new(Aes256GcmCipher::generate_key());
        let b = Aes256GcmCipher::new(Aes256GcmCipher::generate_key());
        let encrypted = a.encrypt(b"secret").unwrap();
        assert_eq!(b.decrypt(&encrypted).unwrap_err(), ImError::Crypto);
    }

    #[test]
    fn per_conversation_key_round_trip() {
        let cipher = Aes256GcmCipher::new(Aes256GcmCipher::generate_key());
        let conv_key = Aes256GcmCipher::generate_key();
        let encrypted = cipher
            .encrypt_with_key(&conv_key, "教研组通知".as_bytes())
            .unwrap();
        assert_eq!(
            cipher.decrypt_with_key(&conv_key, &encrypted).unwrap(),
            "教研组通知".as_bytes()
        );
        assert_eq!(
            cipher.decrypt_with_key(&Aes256GcmCipher::generate_key(), &encrypted),
            Err(ImError::Crypto)
        );
    }
}
