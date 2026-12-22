//! AI 历史会话持久化：config/ai_sessions.json

use super::types::AiSession;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AiStore {
    #[serde(default)]
    pub sessions: Vec<AiSession>,
}

impl AiStore {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("ai_sessions.json");
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                log::warn!("解析 {} 失败: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir).ok();
        let path = dir.join("ai_sessions.json");
        let data = serde_json::to_vec_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &data).with_context(|| format!("写入 {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("重命名到 {}", path.display()))?;
        Ok(())
    }

    pub fn create_session(&mut self, connection_id: &str, connection_name: &str) -> String {
        let now = chrono::Local::now().to_rfc3339();
        let s = AiSession {
            id: uuid::Uuid::new_v4().to_string(),
            connection_id: connection_id.to_string(),
            connection_name: connection_name.to_string(),
            title: "新会话".into(),
            created_at: now.clone(),
            updated_at: now,
            messages: Vec::new(),
        };
        let id = s.id.clone();
        self.sessions.push(s);
        id
    }

    pub fn get(&self, id: &str) -> Option<&AiSession> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut AiSession> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    pub fn delete(&mut self, id: &str) {
        self.sessions.retain(|s| s.id != id);
    }

    /// 某连接的历史会话，按最后更新时间倒序
    pub fn sessions_for(&self, connection_id: &str) -> Vec<&AiSession> {
        let mut v: Vec<&AiSession> = self
            .sessions
            .iter()
            .filter(|s| s.connection_id == connection_id)
            .collect();
        v.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        v
    }
}
