//! 会话日志：原始输出落盘，按日轮转。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

pub struct SessionLog {
    file: Option<File>,
    path: PathBuf,
    date: String,
    dir: PathBuf,
    base_name: String,
}

impl SessionLog {
    pub fn new(dir: PathBuf, base_name: &str) -> Self {
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let safe: String = base_name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
            .collect();
        let path = dir.join(format!("{safe}_{date}.log"));
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        Self { file, path, date, dir, base_name: safe }
    }

    pub fn write_raw(&mut self, data: &[u8]) {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if today != self.date {
            self.date = today;
            self.path = self.dir.join(format!("{}_{}.log", self.base_name, self.date));
            self.file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }
        if let Some(f) = &mut self.file {
            let _ = f.write_all(data);
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }
}
