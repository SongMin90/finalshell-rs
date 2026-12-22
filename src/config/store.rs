//! 配置持久化：config/connections.json、settings.json、snippets.json、known_hosts.json
//! 原子写入（临时文件 + rename），导入导出 FinalShell 兼容 JSON。

use super::model::*;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ConfigStore {
    pub dir: PathBuf,
    pub settings: Settings,
    pub connections: Vec<ConnectionProfile>,
    pub snippets: Vec<Snippet>,
    /// key: "host:port"
    pub known_hosts: HashMap<String, KnownHost>,
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => T::default(),
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(value)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &data).with_context(|| format!("写入 {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("重命名到 {}", path.display()))?;
    Ok(())
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("."),
            settings: Settings::default(),
            connections: Vec::new(),
            snippets: default_snippets(),
            known_hosts: HashMap::new(),
        }
    }
}

impl ConfigStore {
    pub fn load(dir: PathBuf) -> Self {
        let mut store = Self {
            settings: read_json(&dir.join("settings.json")),
            connections: read_json::<Vec<ConnectionProfile>>(&dir.join("connections.json")),
            snippets: {
                let p = dir.join("snippets.json");
                if p.exists() {
                    read_json(&p)
                } else {
                    default_snippets()
                }
            },
            known_hosts: read_json(&dir.join("known_hosts.json")),
            dir,
        };
        if store.snippets.is_empty() {
            store.snippets = default_snippets();
        }
        // 旧版 AI 默认值迁移：模型普遍支持 128k 输出 / 100 轮工具调用
        if store.settings.ai_max_tokens == 4096
            && store.settings.ai_timeout_secs == 120
            && store.settings.ai_max_tool_rounds == 8
        {
            store.settings.ai_max_tokens = 128_000;
            store.settings.ai_timeout_secs = 300;
            store.settings.ai_max_tool_rounds = 100;
        }
        store
    }

    pub fn save_settings(&self) -> anyhow::Result<()> {
        write_json(&self.dir.join("settings.json"), &self.settings)
    }
    pub fn save_connections(&self) -> anyhow::Result<()> {
        write_json(&self.dir.join("connections.json"), &self.connections)
    }
    pub fn save_snippets(&self) -> anyhow::Result<()> {
        write_json(&self.dir.join("snippets.json"), &self.snippets)
    }
    pub fn save_known_hosts(&self) -> anyhow::Result<()> {
        write_json(&self.dir.join("known_hosts.json"), &self.known_hosts)
    }
    pub fn save_all(&self) -> anyhow::Result<()> {
        self.save_settings()?;
        self.save_connections()?;
        self.save_snippets()?;
        self.save_known_hosts()
    }

    pub fn find(&self, id: &str) -> Option<&ConnectionProfile> {
        self.connections.iter().find(|c| c.id == id)
    }
    pub fn find_mut(&mut self, id: &str) -> Option<&mut ConnectionProfile> {
        self.connections.iter_mut().find(|c| c.id == id)
    }

    /// 所有分组（含从连接 group 字段推导的），排序
    pub fn groups(&self) -> Vec<String> {
        let mut set: Vec<String> = self
            .connections
            .iter()
            .map(|c| c.group.clone())
            .filter(|g| !g.is_empty())
            .collect();
        set.sort();
        set.dedup();
        set
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.dir.join("logs")
    }

    /// 导出连接（FinalShell 兼容格式 + 自有格式）
    pub fn export_connections(&self, path: &Path, ids: &[String]) -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct Export {
            version: u32,
            app: String,
            connections: Vec<ConnectionProfile>,
        }
        let conns: Vec<ConnectionProfile> = self
            .connections
            .iter()
            .filter(|c| ids.is_empty() || ids.contains(&c.id))
            .cloned()
            .collect();
        write_json(
            path,
            &Export { version: 1, app: "finalshell-rs".into(), connections: conns },
        )
    }

    /// 导入：识别自有格式与 FinalShell 的 conn 格式
    pub fn import_connections(&mut self, path: &Path) -> anyhow::Result<usize> {
        let bytes = std::fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        let value: serde_json::Value = serde_json::from_str(&text).context("不是合法 JSON")?;
        let mut added = 0usize;
        // 自有格式
        if let Some(arr) = value.get("connections").and_then(|v| v.as_array()) {
            for item in arr {
                if let Ok(c) = serde_json::from_value::<ConnectionProfile>(item.clone()) {
                    if !self.connections.iter().any(|x| x.id == c.id) {
                        self.connections.push(c);
                        added += 1;
                    }
                }
            }
            if added > 0 {
                self.save_connections()?;
                return Ok(added);
            }
        }
        // FinalShell 格式: [{"id","name","host","port","user_name","authentication_type","password","publickey_path",...}]
        let arr = value.as_array().cloned().unwrap_or_else(|| vec![value.clone()]);
        for item in arr {
            let host = item.get("host").and_then(|v| v.as_str()).unwrap_or("");
            if host.is_empty() {
                continue;
            }
            let mut c = ConnectionProfile::default();
            c.name = item.get("name").and_then(|v| v.as_str()).unwrap_or(host).into();
            c.host = host.into();
            c.port = item.get("port").and_then(|v| v.as_u64()).unwrap_or(22) as u16;
            c.username = item
                .get("user_name")
                .or_else(|| item.get("username"))
                .and_then(|v| v.as_str())
                .unwrap_or("root")
                .into();
            c.group = item
                .get("parent_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| format!("导入/{s}"))
                .unwrap_or_else(|| "导入".into());
            // FinalShell 密码为 DES 加密，这里无法解，留空由用户补填；明文 password 字段则接受
            if let Some(pw) = item.get("password").and_then(|v| v.as_str()) {
                if !pw.is_empty() && !pw.contains('=') {
                    c.password_enc = Some(pw.to_string()); // 调用方负责加密
                }
            }
            if let Some(k) = item.get("publickey_path").and_then(|v| v.as_str()) {
                if !k.is_empty() {
                    c.key_path = Some(k.into());
                    c.auth = AuthMethod::PublicKey;
                }
            }
            c.notes = "从 FinalShell 导入（密码若为加密格式需重新填写）".into();
            self.connections.push(c);
            added += 1;
        }
        if added > 0 {
            self.save_connections()?;
        }
        Ok(added)
    }
}

fn default_snippets() -> Vec<Snippet> {
    let defs = [
        ("系统信息", "uname -a && cat /etc/os-release && uptime", "系统"),
        ("CPU/内存", "top -bn1 | head -20", "系统"),
        ("磁盘使用", "df -h", "系统"),
        ("目录大小", "du -sh * 2>/dev/null | sort -rh | head -20", "系统"),
        ("端口监听", "ss -tlnp", "网络"),
        ("网络连接", "ss -ant | awk '{print $1}' | sort | uniq -c", "网络"),
        ("防火墙状态", "systemctl status firewalld --no-pager || iptables -L -n | head -30", "网络"),
        ("最近登录", "last -n 20", "安全"),
        ("失败登录", "lastb -n 20 2>/dev/null || grep 'Failed password' /var/log/secure | tail -20", "安全"),
        ("Java 进程", "ps -ef | grep java | grep -v grep", "应用"),
        ("查看大文件", "find / -xdev -type f -size +500M -exec ls -lh {} \\; 2>/dev/null | head", "系统"),
        ("时间同步", "date && chronyc tracking 2>/dev/null || ntpstat 2>/dev/null", "系统"),
    ];
    defs.iter()
        .map(|(name, content, group)| Snippet {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            content: content.to_string(),
            group: group.to_string(),
        })
        .collect()
}
