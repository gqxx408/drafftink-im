//! 客户端 TLS 策略：默认严格校验证书链与主机名。
//!
//! - 默认：使用 webpki 公共根证书校验（生产/公网 CA）。
//! - `ca_pem`：额外信任指定 CA（校内 CA 或服务端自签 CA），标准 WebPKI 校验。
//! - `pin_sha256`：可选叶子证书 SHA-256 固定（自签部署时无需 CA 体系）。
//! - `insecure`：仅本地开发显式开启（`IM_TLS_INSECURE=1`），跳过全部校验。
//!
//! 凭据与证书细节不写日志；错误统一映射为 `ImError::Transport` / `Crypto`。

use std::sync::Arc;

use im_ports::ImError;
use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        WebPkiServerVerifier,
    },
    crypto::{verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use sha2::{Digest, Sha256};

const INSECURE_ENV: &str = "IM_TLS_INSECURE";
const CA_ENV: &str = "IM_TLS_CA_CERT";
const PIN_ENV: &str = "IM_TLS_CERT_SHA256";

#[derive(Clone, Debug, Default)]
pub struct TlsOptions {
    /// 自定义信任根（PEM 字节）；同时支持校内 CA 与服务端导出的自签 CA。
    pub ca_pem: Option<Vec<u8>>,
    /// 叶子证书 DER 的 SHA-256（hex）；Some 时额外强制指纹匹配。
    pub pin_sha256: Option<String>,
    /// 仅本地开发：跳过全部证书校验。
    pub insecure: bool,
}

impl TlsOptions {
    /// 从环境变量读取：`IM_TLS_CA_CERT`（PEM 路径）、`IM_TLS_CERT_SHA256`、`IM_TLS_INSECURE`。
    pub fn from_env() -> Self {
        let ca_pem = std::env::var(CA_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .and_then(|path| std::fs::read(path.trim()).ok());
        let pin_sha256 = std::env::var(PIN_ENV)
            .ok()
            .map(|value| value.trim().replace(':', "").to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let insecure = std::env::var(INSECURE_ENV).ok().is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        });
        Self {
            ca_pem,
            pin_sha256,
            insecure,
        }
    }

    /// 测试/组装层：以指定 CA 构造严格校验选项。
    pub fn with_ca_pem(pem: impl Into<Vec<u8>>) -> Self {
        Self {
            ca_pem: Some(pem.into()),
            ..Default::default()
        }
    }
}

/// 开发期接受任意证书（仅 `insecure` 显式开启时使用）。
#[derive(Debug)]
struct NoCertVerifier;

impl ServerCertVerifier for NoCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 在标准 WebPKI 校验之外，额外要求叶子证书指纹与固定值一致。
#[derive(Debug)]
struct PinningVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    pin_sha256: Vec<u8>,
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = Sha256::digest(end_entity.as_ref());
        if actual.as_slice() != self.pin_sha256.as_slice() {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            ));
        }
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// 叶子证书 DER 的 SHA-256 指纹（小写 hex）。
pub fn cert_fingerprint_sha256(der: &[u8]) -> String {
    hex::encode(Sha256::digest(der))
}

/// 解析 PEM 字节为证书列表；空输入返回空。
fn parse_pem_certs(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, ImError> {
    let mut reader = std::io::BufReader::new(pem);
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ImError::Crypto)?;
    Ok(certs)
}

/// 依据策略构建 rustls 客户端配置（组装层/测试可直接使用）。
pub fn build_client_config(opts: &TlsOptions) -> Result<Arc<ClientConfig>, ImError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    if opts.insecure {
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| ImError::Crypto)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertVerifier))
            .with_no_client_auth();
        return Ok(Arc::new(config));
    }

    let roots = build_root_store(opts)?;
    let mut verifier: Arc<dyn ServerCertVerifier> =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|_| ImError::Crypto)?;

    if let Some(pin) = opts.pin_sha256.as_deref() {
        let pin_bytes = hex::decode(pin).map_err(|_| ImError::Crypto)?;
        if pin_bytes.len() != 32 {
            return Err(ImError::Crypto);
        }
        verifier = Arc::new(PinningVerifier {
            inner: verifier,
            pin_sha256: pin_bytes,
        });
    }

    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| ImError::Crypto)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn build_root_store(opts: &TlsOptions) -> Result<RootCertStore, ImError> {
    let mut roots = RootCertStore::empty();
    match opts.ca_pem.as_deref() {
        Some(pem) => {
            let certs = parse_pem_certs(pem)?;
            if certs.is_empty() {
                return Err(ImError::Crypto);
            }
            for cert in certs {
                roots.add(cert).map_err(|_| ImError::Crypto)?;
            }
        }
        None => {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
    }
    Ok(roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_builds_with_public_roots() {
        let config = build_client_config(&TlsOptions::default());
        assert!(config.is_ok());
        let roots = build_root_store(&TlsOptions::default()).unwrap();
        assert!(!roots.is_empty());
    }

    #[test]
    fn bad_ca_pem_is_rejected() {
        let opts = TlsOptions::with_ca_pem(b"not a pem".to_vec());
        assert_eq!(build_client_config(&opts).unwrap_err(), ImError::Crypto);
    }

    #[test]
    fn invalid_pin_hex_is_rejected() {
        let opts = TlsOptions {
            pin_sha256: Some("zz".into()),
            ..Default::default()
        };
        assert_eq!(build_client_config(&opts).unwrap_err(), ImError::Crypto);
    }

    #[test]
    fn insecure_policy_builds() {
        let opts = TlsOptions {
            insecure: true,
            ..Default::default()
        };
        assert!(build_client_config(&opts).is_ok());
    }
}
