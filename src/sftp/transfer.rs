//! 传输队列：上传/下载，进度、速度、取消。

use super::human_size;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransferStatus {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}

/// 一个传输任务的共享状态（UI 读取）
pub struct TransferTask {
    pub id: u64,
    pub name: String,
    pub direction: TransferDirection,
    pub remote_path: String,
    pub local_path: PathBuf,
    pub total: u64,
    pub transferred: Arc<AtomicU64>,
    pub status: Arc<std::sync::Mutex<TransferStatus>>,
    pub error: Arc<std::sync::Mutex<Option<String>>>,
    pub cancel: Arc<AtomicBool>,
    pub started: Instant,
    /// 速度采样
    pub speed: Arc<std::sync::Mutex<f64>>,
}

impl TransferTask {
    pub fn status(&self) -> TransferStatus {
        *self.status.lock().unwrap()
    }
    pub fn transferred(&self) -> u64 {
        self.transferred.load(Ordering::Relaxed)
    }
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.transferred() as f64 / self.total as f64).min(1.0) as f32
    }
    pub fn speed_human(&self) -> String {
        let s = *self.speed.lock().unwrap();
        if s <= 0.0 {
            return "--".into();
        }
        format!("{}/s", human_size(s as u64))
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}

/// 传输管理器
pub struct TransferManager {
    pub tasks: Arc<std::sync::Mutex<Vec<Arc<TransferTask>>>>,
    next_id: AtomicU64,
    runtime: tokio::runtime::Handle,
}

impl TransferManager {
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self {
            tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            next_id: AtomicU64::new(1),
            runtime,
        }
    }

    /// 提交下载任务
    pub fn download(
        &self,
        sftp: Arc<SftpSession>,
        remote_path: String,
        local_path: PathBuf,
        total: u64,
    ) -> Arc<TransferTask> {
        let name = PathBuf::from(&remote_path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| remote_path.clone());
        let task = Arc::new(TransferTask {
            id: self.next_id.fetch_add(1, Ordering::SeqCst),
            name,
            direction: TransferDirection::Download,
            remote_path: remote_path.clone(),
            local_path: local_path.clone(),
            total,
            transferred: Arc::new(AtomicU64::new(0)),
            status: Arc::new(std::sync::Mutex::new(TransferStatus::Pending)),
            error: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            speed: Arc::new(std::sync::Mutex::new(0.0)),
        });
        self.tasks.lock().unwrap().push(task.clone());
        let t = task.clone();
        self.runtime.spawn(async move {
            *t.status.lock().unwrap() = TransferStatus::Running;
            let result = do_download(&sftp, &remote_path, &local_path, &t).await;
            finish_task(&t, result);
        });
        task
    }

    /// 提交上传任务
    pub fn upload(
        &self,
        sftp: Arc<SftpSession>,
        local_path: PathBuf,
        remote_path: String,
        total: u64,
    ) -> Arc<TransferTask> {
        let name = local_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let task = Arc::new(TransferTask {
            id: self.next_id.fetch_add(1, Ordering::SeqCst),
            name,
            direction: TransferDirection::Upload,
            remote_path: remote_path.clone(),
            local_path: local_path.clone(),
            total,
            transferred: Arc::new(AtomicU64::new(0)),
            status: Arc::new(std::sync::Mutex::new(TransferStatus::Pending)),
            error: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            speed: Arc::new(std::sync::Mutex::new(0.0)),
        });
        self.tasks.lock().unwrap().push(task.clone());
        let t = task.clone();
        self.runtime.spawn(async move {
            *t.status.lock().unwrap() = TransferStatus::Running;
            let result = do_upload(&sftp, &local_path, &remote_path, &t).await;
            finish_task(&t, result);
        });
        task
    }

    pub fn cancel(&self, id: u64) {
        let tasks = self.tasks.lock().unwrap();
        if let Some(t) = tasks.iter().find(|t| t.id == id) {
            t.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn clear_finished(&self) {
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|t| matches!(t.status(), TransferStatus::Pending | TransferStatus::Running));
    }

    pub fn active_count(&self) -> usize {
        self.tasks.lock().unwrap().iter().filter(|t| matches!(t.status(), TransferStatus::Running | TransferStatus::Pending)).count()
    }
}

fn finish_task(task: &Arc<TransferTask>, result: anyhow::Result<()>) {
    match result {
        Ok(()) => {
            if task.cancel.load(Ordering::SeqCst) {
                *task.status.lock().unwrap() = TransferStatus::Cancelled;
            } else {
                *task.status.lock().unwrap() = TransferStatus::Done;
                task.transferred.store(task.total, Ordering::Relaxed);
            }
        }
        Err(e) => {
            if task.cancel.load(Ordering::SeqCst) {
                *task.status.lock().unwrap() = TransferStatus::Cancelled;
            } else {
                *task.status.lock().unwrap() = TransferStatus::Failed;
                *task.error.lock().unwrap() = Some(format!("{e:#}"));
            }
        }
    }
}

const CHUNK: usize = 64 * 1024;

async fn do_download(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &PathBuf,
    task: &Arc<TransferTask>,
) -> anyhow::Result<()> {
    if let Some(parent) = local_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut remote = sftp.open(remote_path.to_string()).await?;
    let mut local = tokio::fs::File::create(local_path).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut last_sample = Instant::now();
    let mut last_bytes = 0u64;
    loop {
        if task.cancel.load(Ordering::SeqCst) {
            anyhow::bail!("已取消");
        }
        let n = remote.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        local.write_all(&buf[..n]).await?;
        let done = task.transferred.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        // 速度采样（每 0.5s）
        let elapsed = last_sample.elapsed().as_secs_f64();
        if elapsed >= 0.5 {
            let speed = (done - last_bytes) as f64 / elapsed;
            *task.speed.lock().unwrap() = speed;
            last_sample = Instant::now();
            last_bytes = done;
        }
    }
    local.flush().await?;
    Ok(())
}

async fn do_upload(
    sftp: &SftpSession,
    local_path: &PathBuf,
    remote_path: &str,
    task: &Arc<TransferTask>,
) -> anyhow::Result<()> {
    let mut local = tokio::fs::File::open(local_path).await?;
    let mut remote = sftp
        .open_with_flags(remote_path.to_string(), OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
        .await?;
    let mut buf = vec![0u8; CHUNK];
    let mut last_sample = Instant::now();
    let mut last_bytes = 0u64;
    loop {
        if task.cancel.load(Ordering::SeqCst) {
            anyhow::bail!("已取消");
        }
        let n = local.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        remote.write_all(&buf[..n]).await?;
        let done = task.transferred.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        let elapsed = last_sample.elapsed().as_secs_f64();
        if elapsed >= 0.5 {
            let speed = (done - last_bytes) as f64 / elapsed;
            *task.speed.lock().unwrap() = speed;
            last_sample = Instant::now();
            last_bytes = done;
        }
    }
    remote.shutdown().await?;
    Ok(())
}

/// 递归收集目录下的所有文件（用于目录上传/下载）
pub fn collect_local_files(dir: &PathBuf, base: &PathBuf, out: &mut Vec<(PathBuf, String, u64)>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = entry.metadata()?;
        let rel = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        if meta.is_dir() {
            collect_local_files(&path, base, out)?;
        } else {
            out.push((path, rel, meta.len()));
        }
    }
    Ok(())
}

/// 递归收集远程文件
pub async fn collect_remote_files(
    sftp: &SftpSession,
    dir: &str,
    base: &str,
    out: &mut Vec<(String, String, u64)>,
) -> anyhow::Result<()> {
    let entries = super::list_remote(sftp, dir, true).await?;
    for e in entries {
        let rel = e.path.strip_prefix(base).unwrap_or(&e.path).trim_start_matches('/').to_string();
        if e.is_dir {
            Box::pin(collect_remote_files(sftp, &e.path, base, out)).await?;
        } else {
            out.push((e.path.clone(), rel, e.size));
        }
    }
    Ok(())
}
