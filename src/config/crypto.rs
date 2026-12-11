//! 本地凭据加密：AES-256-GCM，密钥由机器信息 + 安装随机盐派生（PBKDF2）。
//! 密文格式: "enc:v1:" + base64(nonce[12] || ciphertext || tag[16])

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use rand::RngCore;
use sha2::Sha256;
use std::path::Path;

const PREFIX: &str = "enc:v1:";
const PBKDF2_ROUNDS: u32 = 120_000;

pub struct Vault {
    key: [u8; 32],
}

impl Vault {
    /// 从配置目录初始化（自动创建 .install_id 与 .salt）
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let id_path = dir.join(".install_id");
        let install_id = if id_path.exists() {
            std::fs::read_to_string(&id_path)?
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            std::fs::write(&id_path, &id)?;
            id
        };
        let salt_path = dir.join(".salt");
        let salt = if salt_path.exists() {
            std::fs::read(&salt_path)?
        } else {
            let mut s = vec![0u8; 16];
            rand::thread_rng().fill_bytes(&mut s);
            std::fs::write(&salt_path, &s)?;
            s
        };
        let user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "user".into());
        let host = hostname();
        let material = format!("finalshell-rs|{user}|{host}|{install_id}");
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2::<hmac::Hmac<Sha256>>(material.as_bytes(), &salt, PBKDF2_ROUNDS, &mut key)
            .map_err(|e| anyhow::anyhow!("pbkdf2: {e:?}"))?;
        Ok(Self { key })
    }

    pub fn encrypt(&self, plain: &str) -> String {
        if plain.is_empty() {
            return String::new();
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key).expect("key len");
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct = cipher
            .encrypt(nonce, Payload { msg: plain.as_bytes(), aad: PREFIX.as_bytes() })
            .expect("encrypt");
        let mut buf = Vec::with_capacity(12 + ct.len());
        buf.extend_from_slice(&nonce_bytes);
        buf.extend_from_slice(&ct);
        format!("{PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(buf))
    }

    /// 解密；失败返回 None（视为未保存）
    pub fn decrypt(&self, enc: &str) -> Option<String> {
        let b64 = enc.strip_prefix(PREFIX)?;
        let buf = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        if buf.len() < 12 + 16 {
            return None;
        }
        let (nonce_bytes, ct) = buf.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(&self.key).ok()?;
        let pt = cipher
            .decrypt(Nonce::from_slice(nonce_bytes), Payload { msg: ct, aad: PREFIX.as_bytes() })
            .ok()?;
        String::from_utf8(pt).ok()
    }

    pub fn decrypt_opt(&self, enc: &Option<String>) -> Option<String> {
        enc.as_deref().and_then(|s| self.decrypt(s))
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "localhost".into())
}
