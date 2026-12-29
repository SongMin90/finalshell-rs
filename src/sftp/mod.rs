//! SFTP 文件管理：远程/本地双栏浏览、上传下载传输队列。

pub mod transfer;

use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileType, OpenFlags};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

/// 文件条目（远程或本地统一表示）
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub permissions: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub user: Option<String>,
    pub group: Option<String>,
}

impl FileEntry {
    pub fn perm_string(&self) -> String {
        let Some(p) = self.permissions else { return "---------".into() };
        let mode = p & 0o7777;
        let mut s = String::new();
        s.push(if self.is_dir { 'd' } else if self.is_symlink { 'l' } else { '-' });
        for shift in [6, 3, 0] {
            let bits = (mode >> shift) & 7;
            s.push(if bits & 4 != 0 { 'r' } else { '-' });
            s.push(if bits & 2 != 0 { 'w' } else { '-' });
            s.push(if bits & 1 != 0 { 'x' } else { '-' });
        }
        s
    }

    pub fn size_human(&self) -> String {
        if self.is_dir {
            return "<DIR>".into();
        }
        human_size(self.size)
    }

    pub fn mtime_string(&self) -> String {
        match self.mtime {
            Some(t) => {
                let dt: chrono::DateTime<chrono::Local> = t.into();
                dt.format("%Y-%m-%d %H:%M").to_string()
            }
            None => String::new(),
        }
    }
}

pub fn human_size(size: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut s = size as f64;
    let mut i = 0;
    while s >= 1024.0 && i < UNITS.len() - 1 {
        s /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{size} B")
    } else {
        format!("{s:.1} {}", UNITS[i])
    }
}

/// 列出远程目录
pub async fn list_remote(sftp: &SftpSession, path: &str, show_hidden: bool) -> anyhow::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    let dir = sftp.read_dir(path.to_string()).await?;
    for entry in dir {
        let name = String::from_utf8_lossy(entry.file_name().as_bytes()).into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let meta = entry.metadata();
        let ft = entry.file_type();
        let is_dir = ft == FileType::Dir;
        let is_symlink = ft == FileType::Symlink;
        // 符号链接指向目录时也按目录处理（尝试 stat）
        let mut real_is_dir = is_dir;
        if is_symlink {
            if let Ok(m) = sftp.metadata(entry.path()).await {
                real_is_dir = m.is_dir();
            }
        }
        entries.push(FileEntry {
            name,
            path: String::from_utf8_lossy(entry.path().as_bytes()).into_owned(),
            is_dir: real_is_dir,
            is_symlink,
            size: meta.size.unwrap_or(0),
            mtime: meta.mtime.map(|t| std::time::UNIX_EPOCH + std::time::Duration::from_secs(t as u64)),
            permissions: meta.permissions,
            uid: meta.uid,
            gid: meta.gid,
            user: meta.user.clone(),
            group: meta.group.clone(),
        });
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// 列出本地目录
pub fn list_local(path: &Path, show_hidden: bool) -> anyhow::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let meta = entry.metadata()?;
        let ft = entry.file_type()?;
        entries.push(FileEntry {
            name,
            path: entry.path().to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
            is_symlink: ft.is_symlink(),
            size: meta.len(),
            mtime: meta.modified().ok(),
            permissions: None,
            uid: None,
            gid: None,
            user: None,
            group: None,
        });
    }
    sort_entries(&mut entries);
    Ok(entries)
}

fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// 远程路径规范化（处理 .. 与 .）
pub fn normalize_remote(base: &str, name: &str) -> String {
    if name == ".." {
        let p = Path::new(base);
        return p.parent().map(|x| x.to_string_lossy().replace('\\', "/")).unwrap_or_else(|| "/".into());
    }
    if name == "." {
        return base.to_string();
    }
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        format!("/{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// 读取远程文件内容（用于编辑）
pub async fn read_remote_file(sftp: &SftpSession, path: &str, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut file = sftp.open(path.to_string()).await?;
    let meta = file.metadata().await?;
    if meta.size.unwrap_or(0) > max_bytes {
        anyhow::bail!("文件过大（> {}），不支持在线编辑", human_size(max_bytes));
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).await?;
    Ok(buf)
}

/// 写入远程文件（编辑回传）
pub async fn write_remote_file(sftp: &SftpSession, path: &str, data: &[u8]) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = sftp
        .open_with_flags(path.to_string(), OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
        .await?;
    file.write_all(data).await?;
    file.shutdown().await?;
    Ok(())
}

/// 删除远程（递归）
pub async fn remove_remote(sftp: &SftpSession, path: &str, is_dir: bool) -> anyhow::Result<()> {
    if is_dir {
        // 递归删除
        let entries = list_remote(sftp, path, true).await?;
        for e in entries {
            Box::pin(remove_remote(sftp, &e.path, e.is_dir)).await?;
        }
        sftp.remove_dir(path.to_string()).await?;
    } else {
        sftp.remove_file(path.to_string()).await?;
    }
    Ok(())
}

/// 创建远程目录
pub async fn mkdir_remote(sftp: &SftpSession, path: &str) -> anyhow::Result<()> {
    sftp.create_dir(path.to_string()).await?;
    Ok(())
}

/// 重命名/移动
pub async fn rename_remote(sftp: &SftpSession, old: &str, new: &str) -> anyhow::Result<()> {
    sftp.rename(old.to_string(), new.to_string()).await?;
    Ok(())
}

/// chmod
pub async fn chmod_remote(sftp: &SftpSession, path: &str, mode: u32) -> anyhow::Result<()> {
    let mut meta = sftp.metadata(path.to_string()).await?;
    // 保留文件类型位，替换权限位
    let old = meta.permissions.unwrap_or(0);
    meta.permissions = Some((old & !0o7777) | (mode & 0o7777));
    sftp.set_metadata(path.to_string(), meta).await?;
    Ok(())
}

/// 目录大小递归的最大深度（超深目录按 0 处理，防止无限递归）
const DIR_SIZE_MAX_DEPTH: usize = 48;

/// 递归计算远程目录总大小（字节）。
///
/// - 符号链接不跟进（避免环）；
/// - 子目录读取失败（如权限不足）跳过并记日志，不中断整体统计。
pub async fn dir_size(sftp: &SftpSession, path: &str) -> anyhow::Result<u64> {
    dir_size_recursive(sftp, path, 0).await
}

async fn dir_size_recursive(sftp: &SftpSession, path: &str, depth: usize) -> anyhow::Result<u64> {
    if depth > DIR_SIZE_MAX_DEPTH {
        return Ok(0);
    }
    let entries = list_remote(sftp, path, true).await?;
    let mut total = 0u64;
    for e in entries {
        if e.is_symlink {
            continue;
        }
        if e.is_dir {
            match Box::pin(dir_size_recursive(sftp, &e.path, depth + 1)).await {
                Ok(n) => total += n,
                Err(err) => log::warn!("统计目录大小跳过 {}: {err:#}", e.path),
            }
        } else {
            total += e.size;
        }
    }
    Ok(total)
}

/// 递归计算本地目录总大小（字节）。符号链接不跟进；子目录失败跳过。
pub fn dir_size_local(path: &Path) -> anyhow::Result<u64> {
    dir_size_local_recursive(path, 0)
}

fn dir_size_local_recursive(path: &Path, depth: usize) -> anyhow::Result<u64> {
    if depth > DIR_SIZE_MAX_DEPTH {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            match dir_size_local_recursive(&entry.path(), depth + 1) {
                Ok(n) => total += n,
                Err(err) => log::warn!("统计目录大小跳过 {}: {err:#}", entry.path().display()),
            }
        } else {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// 获取远程当前目录（canonicalize）
pub async fn remote_home(sftp: &SftpSession) -> String {
    sftp.canonicalize(".".to_string())
        .await
        .map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned())
        .unwrap_or_else(|_| "/".into())
}

pub type SftpRef = Arc<SftpSession>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_size_local_sums_files_recursive() {
        let root = std::env::temp_dir().join(format!("finalshell_rs_dirsize_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::write(root.join("a.txt"), vec![0u8; 100]).unwrap();
        std::fs::write(root.join("sub/b.txt"), vec![0u8; 250]).unwrap();
        std::fs::write(root.join("sub/deep/c.bin"), vec![0u8; 7]).unwrap();

        let total = dir_size_local(&root).unwrap();
        assert_eq!(total, 357);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn dir_size_local_empty_dir() {
        let root = std::env::temp_dir().join(format!("finalshell_rs_dirsize_empty_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(dir_size_local(&root).unwrap(), 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn dir_size_local_missing_dir_errors() {
        let root = std::env::temp_dir().join(format!("finalshell_rs_dirsize_missing_{}", uuid::Uuid::new_v4()));
        assert!(dir_size_local(&root).is_err());
    }

    #[test]
    fn normalize_remote_unchanged() {
        assert_eq!(normalize_remote("/var/log", "app.log"), "/var/log/app.log");
        assert_eq!(normalize_remote("/var/log", ".."), "/var");
        assert_eq!(normalize_remote("/", "etc"), "/etc");
    }
}
