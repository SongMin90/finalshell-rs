//! 测试用 SFTP 服务端：把一个本地目录作为 SFTP 根目录提供出来，
//! 用于 FinalShell-RS 客户端的端到端 GUI 验证（目录大小计算、文件编辑搜索等）。
//!
//! 用法：
//!   set SFTP_ROOT=E:\some\dir          （可选，默认 target/sftp_test_root）
//!   set PORT=2222                       （可选）
//!   cargo run --example sftp_test_server
//!
//! 监听 127.0.0.1:2222，接受任意用户名/密码（仅本机回环测试用，勿用于真实环境）。

use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Seek as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use log::{info, LevelFilter};
use russh::server::{Auth, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, Status, StatusCode,
    Version,
};
use tokio::sync::Mutex;

/// 测试专用 ed25519 主机密钥（与 tests/ssh_integration.rs 相同的一次性测试密钥，
/// 不是任何真实环境的凭据，公开在仓库中不影响安全）。
const TEST_HOST_KEY_OPENSSH: &str = r#"-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACA+X+Vvo9vY3GhSvpD+aefMD10PtWFoTuk2D9bVXhcRYgAAALj84Vok/OFa
JAAAAAtzc2gtZWQyNTUxOQAAACA+X+Vvo9vY3GhSvpD+aefMD10PtWFoTuk2D9bVXhcRYg
AAAECZ5PExrb7XSe0+n73Hkpn7Nwxv9/8tnmq8gfwDbH+99T5f5W+j29jcaFK+kP5p58wP
XQ+1YWhO6TYP1tVeFxFiAAAAMmZpbmFsc2hlbGwtcnMgdGVzdCBmaXh0dXJlIChub3QgYS
ByZWFsIGNyZWRlbnRpYWwpAQID
-----END OPENSSH PRIVATE KEY-----
"#;

fn root_dir() -> PathBuf {
    std::env::var("SFTP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("target/sftp_test_root"))
}

/// SFTP 路径（"/" 分隔）→ 本地路径。".." 不会越出根目录。
fn to_local(remote: &str) -> PathBuf {
    let root = root_dir();
    let mut p = root.clone();
    for comp in remote.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if p.starts_with(&root) && p != root {
                    p.pop();
                }
            }
            c => p.push(c),
        }
    }
    if p.starts_with(&root) { p } else { root }
}

fn mtime_secs(path: &Path) -> u32 {
    std::fs::metadata(path)
        .ok()
        .and_then(|md| md.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

fn attrs_of(path: &Path) -> Result<FileAttributes, StatusCode> {
    let md = std::fs::metadata(path).map_err(|_| StatusCode::NoSuchFile)?;
    let is_dir = md.is_dir();
    let mut attrs = FileAttributes::default();
    attrs.size = Some(md.len());
    attrs.mtime = Some(mtime_secs(path));
    // 文件类型位：S_IFDIR=0o40000 / S_IFREG=0o100000（russh-sftp 的 FileMode::DIR/REG）
    attrs.permissions = Some(if is_dir { 0o040755 } else { 0o100644 });
    attrs.uid = Some(0);
    attrs.gid = Some(0);
    attrs.user = Some("test".into());
    attrs.group = Some("test".into());
    Ok(attrs)
}

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_string(),
        language_tag: "en-US".to_string(),
    }
}

// ---------------------------------------------------------------------------
// SSH 服务端
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Server;

impl russh::server::Server for Server {
    type Handler = SshSession;

    fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
        SshSession::default()
    }
}

#[derive(Default)]
struct SshSession {
    clients: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    /// shell 通道：只有这些通道的数据需要回显；
    /// SFTP 子系统通道的数据由 russh_sftp 自行读写，不能被回显干扰
    shell_channels: std::collections::HashSet<ChannelId>,
}

impl SshSession {
    async fn get_channel(&mut self, channel_id: ChannelId) -> Channel<Msg> {
        let mut clients = self.clients.lock().await;
        clients.remove(&channel_id).unwrap()
    }
}

impl russh::server::Handler for SshSession {
    type Error = anyhow::Error;

    async fn auth_password(&mut self, user: &str, _password: &str) -> Result<Auth, Self::Error> {
        info!("password auth: {user}");
        Ok(Auth::Accept)
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        _key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        info!("publickey auth: {user}");
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.clients.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shell_channels.insert(channel);
        session.channel_success(channel)?;
        let handle = session.handle();
        tokio::spawn(async move {
            let _ = handle.data(channel, &b"Welcome to TestShell\r\n$ "[..]).await;
        });
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // 非 shell 通道（如 SFTP 子系统）的数据不能回显，否则会破坏协议
        if !self.shell_channels.contains(&channel) {
            return Ok(());
        }
        // 回显输入，模拟终端
        let out = if data == b"\r" || data == b"\n" {
            b"\r\n$ ".to_vec()
        } else {
            data.to_vec()
        };
        session.data(channel, out)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let cmd = String::from_utf8_lossy(data).to_string();
        let handle = session.handle();
        tokio::spawn(async move {
            let output = format!("executed: {cmd}\n");
            let _ = handle.data(channel, output.into_bytes()).await;
            let _ = handle.exit_status_request(channel, 0).await;
            let _ = handle.eof(channel).await;
            let _ = handle.close(channel).await;
        });
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        info!("subsystem: {name}");
        if name == "sftp" {
            let channel = self.get_channel(channel_id).await;
            session.channel_success(channel_id)?;
            russh_sftp::server::run(channel.into_stream(), SftpFs::default()).await;
        } else {
            session.channel_failure(channel_id)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// SFTP 服务端：把本地目录映射为 SFTP 根
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SftpFs {
    next_handle: u64,
    /// 目录句柄 → (路径, 未读条目)
    dirs: HashMap<String, (PathBuf, VecDeque<String>)>,
    /// 文件句柄 → 路径
    files: HashMap<String, PathBuf>,
}

const READDIR_BATCH: usize = 64;

impl SftpFs {
    fn new_handle(&mut self) -> String {
        self.next_handle += 1;
        self.next_handle.to_string()
    }
}

impl russh_sftp::server::Handler for SftpFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _extensions: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let dir = to_local(&path);
        if !dir.is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        let mut queue = VecDeque::new();
        for entry in std::fs::read_dir(&dir).map_err(|_| StatusCode::NoSuchFile)? {
            if let Ok(e) = entry {
                queue.push_back(e.file_name().to_string_lossy().into_owned());
            }
        }
        let handle = self.new_handle();
        self.dirs.insert(handle.clone(), (dir, queue));
        Ok(Handle { id, handle: handle.into() })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let mut files = Vec::new();
        // 先取一批名字（可变借用在此结束），再查目录路径，避免双重借用
        let batch: Vec<String> = {
            let Some((_, queue)) = self.dirs.get_mut(&key) else {
                return Err(StatusCode::NoSuchFile);
            };
            let mut v = Vec::new();
            for _ in 0..READDIR_BATCH {
                match queue.pop_front() {
                    Some(name) => v.push(name),
                    None => break,
                }
            }
            v
        };
        if batch.is_empty() {
            return Err(StatusCode::Eof);
        }
        let dir = self.dirs.get(&key).map(|(d, _)| d.clone()).unwrap_or_default();
        for name in batch {
            let attrs = match attrs_of(&dir.join(&name)) {
                Ok(a) => a,
                Err(_) => continue,
            };
            files.push(File::new(name, attrs));
        }
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Name { id, files })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        Ok(Attrs { id, attrs: attrs_of(&to_local(&path))? })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let path = self.files.get(&key).cloned().ok_or(StatusCode::NoSuchFile)?;
        Ok(Attrs { id, attrs: attrs_of(&path)? })
    }

    async fn realpath(&mut self, id: u32, _path: String) -> Result<Name, Self::Error> {
        // SFTP 根目录对客户端呈现为 "/"
        Ok(Name { id, files: vec![File::dummy("/")] })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = to_local(&filename);
        let read = pflags.contains(OpenFlags::READ);
        let write = pflags.contains(OpenFlags::WRITE);
        std::fs::OpenOptions::new()
            .read(read || !(write || pflags.contains(OpenFlags::CREATE)))
            .write(write)
            .create(pflags.contains(OpenFlags::CREATE))
            .truncate(pflags.contains(OpenFlags::TRUNCATE))
            .append(pflags.contains(OpenFlags::APPEND))
            .open(&path)
            .map_err(|_| StatusCode::NoSuchFile)?;
        let handle = self.new_handle();
        self.files.insert(handle.clone(), path);
        Ok(Handle { id, handle: handle.into() })
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let path = self.files.get(&key).cloned().ok_or(StatusCode::NoSuchFile)?;
        let mut f = std::fs::File::open(&path).map_err(|_| StatusCode::NoSuchFile)?;
        f.seek(std::io::SeekFrom::Start(offset)).map_err(|_| StatusCode::Failure)?;
        let mut buf = vec![0u8; len as usize];
        let n = f.read(&mut buf).map_err(|_| StatusCode::Failure)?;
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let path = self.files.get(&key).cloned().ok_or(StatusCode::NoSuchFile)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(&path)
            .map_err(|_| StatusCode::Failure)?;
        f.seek(std::io::SeekFrom::Start(offset)).map_err(|_| StatusCode::Failure)?;
        f.write_all(&data).map_err(|_| StatusCode::Failure)?;
        f.flush().ok();
        Ok(ok_status(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        self.dirs.remove(&key);
        self.files.remove(&key);
        Ok(ok_status(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let path = to_local(&filename);
        let r = if path.is_dir() {
            std::fs::remove_dir(&path)
        } else {
            std::fs::remove_file(&path)
        };
        r.map_err(|_| StatusCode::NoSuchFile)?;
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        std::fs::remove_dir(to_local(&filename)).map_err(|_| StatusCode::NoSuchFile)?;
        Ok(ok_status(id))
    }

    async fn mkdir(&mut self, id: u32, filename: String, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        std::fs::create_dir(to_local(&filename)).map_err(|_| StatusCode::Failure)?;
        Ok(ok_status(id))
    }

    async fn rename(&mut self, id: u32, oldpath: String, newpath: String) -> Result<Status, Self::Error> {
        std::fs::rename(to_local(&oldpath), to_local(&newpath)).map_err(|_| StatusCode::Failure)?;
        Ok(ok_status(id))
    }
}

#[tokio::main]
async fn main() {
    env_logger::builder().filter_level(LevelFilter::Info).init();

    let root = root_dir();
    std::fs::create_dir_all(&root).expect("创建 SFTP 根目录");
    info!("serving {} at /", root.display());

    let host_key = russh::keys::PrivateKey::from_openssh(TEST_HOST_KEY_OPENSSH)
        .expect("解析测试主机密钥");
    let config = russh::server::Config {
        auth_rejection_time: Duration::from_secs(3),
        auth_rejection_time_initial: Some(Duration::from_secs(0)),
        keys: vec![host_key],
        ..Default::default()
    };

    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(2222);
    let mut server = Server;
    server
        .run_on_address(Arc::new(config), ("127.0.0.1", port))
        .await
        .expect("SSH 服务端启动失败");
}