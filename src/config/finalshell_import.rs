//! FinalShell 连接导入：解密其 DES 加密密码，映射为本程序连接配置。
//!
//! FinalShell 密码算法（与 FinalShellDecodePass.java 一致）：
//! base64 解码 → 前 8 字节为 head → 余下为 DES/ECB/PKCS5 密文，
//! DES 密钥 = MD5(8 个 big-endian long)，long 序列由 java.util.Random 派生。

use super::model::*;
use base64::Engine;
use std::path::Path;

/// 精确复刻 java.util.Random（48 位 LCG）。
struct JavaRandom {
    seed: i64,
}

impl JavaRandom {
    const MULTIPLIER: i64 = 0x5DEECE66D;
    const ADDEND: i64 = 0xB;
    const MASK: i64 = (1i64 << 48) - 1;

    fn new(seed: i64) -> Self {
        Self { seed: (seed ^ Self::MULTIPLIER) & Self::MASK }
    }

    fn next(&mut self, bits: i32) -> i32 {
        self.seed = self.seed.wrapping_mul(Self::MULTIPLIER).wrapping_add(Self::ADDEND) & Self::MASK;
        // Java: (int)(seed >>> (48 - bits))，无符号右移
        ((self.seed as u64) >> (48 - bits)) as i32
    }

    fn next_int(&mut self, bound: i32) -> i32 {
        let mut r = self.next(31);
        let m = bound - 1;
        if (bound & m) == 0 {
            // bound 是 2 的幂
            return ((bound as i64).wrapping_mul(r as i64) >> 31) as i32;
        }
        let mut u = r;
        r = u % bound;
        while u.wrapping_sub(r).wrapping_add(m) < 0 {
            u = self.next(31);
            r = u % bound;
        }
        r
    }

    fn next_long(&mut self) -> i64 {
        ((self.next(32) as i64) << 32).wrapping_add(self.next(32) as i64)
    }
}

/// DES/ECB/PKCS5Padding 解密（密钥 8 字节）。
fn des_ecb_decrypt(data: &[u8], key: &[u8; 8]) -> anyhow::Result<Vec<u8>> {
    use des::cipher::{BlockCipherDecrypt, KeyInit};
    use des::Des;
    let cipher = Des::new_from_slice(key).map_err(|e| anyhow::anyhow!("DES key: {e}"))?;
    if data.len() % 8 != 0 {
        anyhow::bail!("DES 密文长度非 8 倍数: {}", data.len());
    }
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(8) {
        let mut block = des::cipher::Block::<Des>::try_from(chunk).map_err(|_| anyhow::anyhow!("block 长度错误"))?;
        cipher.decrypt_block(&mut block);
        out.extend_from_slice(&block);
    }
    // 去 PKCS5 填充
    if let Some(&pad) = out.last() {
        let pad = pad as usize;
        if pad >= 1 && pad <= 8 && out.len() >= pad && out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
            out.truncate(out.len() - pad);
        }
    }
    Ok(out)
}

/// 由 head 派生 DES 密钥（MD5 of 8 longs）。
fn random_key(head: &[u8; 8]) -> [u8; 8] {
    let ks = 3680984568597093857i64 / (JavaRandom::new(head[5] as i8 as i64).next_int(127) as i64);
    let mut random = JavaRandom::new(ks);
    let t = head[0] as i8 as i32;
    for _ in 0..t {
        random.next_long();
    }
    let n = random.next_long();
    let mut r2 = JavaRandom::new(n);
    let ld: [i64; 8] = [
        head[4] as i8 as i64,
        r2.next_long(),
        head[7] as i8 as i64,
        head[3] as i8 as i64,
        r2.next_long(),
        head[1] as i8 as i64,
        random.next_long(),
        head[2] as i8 as i64,
    ];
    let mut buf = Vec::with_capacity(64);
    for l in ld {
        buf.extend_from_slice(&l.to_be_bytes());
    }
    let hash = md5::compute(&buf);
    let mut key = [0u8; 8];
    key.copy_from_slice(&hash[..8]);
    key
}

/// 解密 FinalShell 密码字符串。
pub fn decode_pass(data: &str) -> anyhow::Result<String> {
    let buf = base64::engine::general_purpose::STANDARD.decode(data.trim())?;
    if buf.len() < 9 {
        anyhow::bail!("密文过短");
    }
    let mut head = [0u8; 8];
    head.copy_from_slice(&buf[..8]);
    let key = random_key(&head);
    let plain = des_ecb_decrypt(&buf[8..], &key)?;
    Ok(String::from_utf8_lossy(&plain).into_owned())
}

/// 从 FinalShell conn 目录导入连接。
/// conn_dir: 含 *_connect_config.json 与子目录 folder.json 的目录。
/// 返回导入的连接（密码已用 vault 加密）。
pub fn import_from_finalshell(conn_dir: &Path, vault: &super::crypto::Vault) -> anyhow::Result<Vec<ConnectionProfile>> {
    // 1. 收集文件夹 id → name
    let mut folders = std::collections::HashMap::new();
    for entry in walkdir::WalkDir::new(conn_dir).into_iter().filter_map(|e| e.ok()) {
        if entry.file_name() == "folder.json" {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&std::fs::read(entry.path())?) {
                if let (Some(id), Some(name)) = (v.get("id").and_then(|x| x.as_str()), v.get("name").and_then(|x| x.as_str())) {
                    folders.insert(id.to_string(), name.to_string());
                }
            }
        }
    }

    // 2. 读取连接
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(conn_dir).into_iter().filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with("_connect_config.json") {
            continue;
        }
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(entry.path())?)?;
        let host = v.get("host").and_then(|x| x.as_str()).unwrap_or("");
        if host.is_empty() {
            continue;
        }
        let mut c = ConnectionProfile::default();
        c.id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if c.id.is_empty() {
            c.id = uuid::Uuid::new_v4().to_string();
        }
        c.name = v.get("name").and_then(|x| x.as_str()).unwrap_or(host).to_string();
        c.host = host.to_string();
        c.port = v.get("port").and_then(|x| x.as_u64()).unwrap_or(22) as u16;
        c.username = v.get("user_name").and_then(|x| x.as_str()).unwrap_or("root").to_string();
        // 分组
        let parent = v.get("parent_id").and_then(|x| x.as_str()).unwrap_or("root");
        c.group = if parent != "root" {
            folders.get(parent).cloned().unwrap_or_else(|| parent.to_string())
        } else {
            String::new()
        };
        // 认证方式：FinalShell authentication_type 1=密码 2=公钥
        let auth_type = v.get("authentication_type").and_then(|x| x.as_u64()).unwrap_or(1);
        if auth_type == 2 {
            c.auth = AuthMethod::PublicKey;
            if let Some(k) = v.get("publickey_path").and_then(|x| x.as_str()) {
                if !k.is_empty() {
                    c.key_path = Some(k.to_string());
                }
            }
        } else {
            c.auth = AuthMethod::Password;
        }
        // 密码解密
        if let Some(pw) = v.get("password").and_then(|x| x.as_str()) {
            if !pw.is_empty() {
                match decode_pass(pw) {
                    Ok(plain) if !plain.is_empty() => {
                        c.password_enc = Some(vault.encrypt(&plain));
                    }
                    _ => {
                        c.notes = format!("密码解密失败，需手动填写（原密文: {pw}）");
                    }
                }
            }
        }
        // 编码
        if let Some(enc) = v.get("terminal_encoding").and_then(|x| x.as_str()) {
            c.charset = if enc.eq_ignore_ascii_case("gbk") { "gbk".into() } else { "utf-8".into() };
        }
        // 端口转发列表
        if let Some(list) = v.get("port_forwarding_list").and_then(|x| x.as_array()) {
            for pf in list {
                let kind = pf.get("type").and_then(|x| x.as_u64()).unwrap_or(0);
                let tk = match kind {
                    1 => TunnelKind::Remote,
                    2 => TunnelKind::Dynamic,
                    _ => TunnelKind::Local,
                };
                c.tunnels.push(TunnelSpec {
                    id: uuid::Uuid::new_v4().to_string(),
                    kind: tk,
                    bind_host: pf.get("bind_address").and_then(|x| x.as_str()).unwrap_or("127.0.0.1").to_string(),
                    bind_port: pf.get("bind_port").and_then(|x| x.as_u64()).unwrap_or(0) as u16,
                    target_host: pf.get("target_address").and_then(|x| x.as_str()).unwrap_or("127.0.0.1").to_string(),
                    target_port: pf.get("target_port").and_then(|x| x.as_u64()).unwrap_or(0) as u16,
                    enabled: true,
                });
            }
        }
        if c.notes.is_empty() {
            c.notes = "从 FinalShell 导入".into();
        }
        out.push(c);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_java_random_next_long() {
        // 与 Java new Random(0).nextLong() 对照（实测值）
        let mut r = JavaRandom::new(0);
        assert_eq!(r.next_long(), -4962768465676381896i64);
        assert_eq!(r.next_long(), 4437113781045784766i64);
        assert_eq!(r.next_long(), -6688467811848818630i64);
        // nextInt(127) 对照
        let mut r2 = JavaRandom::new(123);
        assert_eq!(r2.next_int(127), 14);
    }

    #[test]
    fn test_decode_synthetic_fixture() {
        // 合成密文：由 tools/GenFixture.java 按 FinalShell 相同算法加密假密码生成，
        // Java 端已自校验往返一致。避免在源码中嵌入真实凭据。
        let plain = decode_pass("AQIDBAUGBwjH/YyqCwr4viybBFtUkUj6TKkcgmOGhO4=").unwrap();
        assert_eq!(plain, "Test-Passw0rd!42");
    }
}
