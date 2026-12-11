//! SSH 核心集成测试：本地 russh 服务端 + 应用 spawn_session 客户端。
//! 验证：密码认证、主机密钥 TOFU 确认、shell 输入/输出、exec 命令执行。
//!
//! bin crate 无法被集成测试直接 use，这里用 #[path] 引入源码模块。
//! ssh 模块仅依赖 config 模块。

#[path = "../src/config/mod.rs"]
mod config;
#[path = "../src/ssh/mod.rs"]
mod ssh;

use config::{AuthMethod, ConnectionProfile, KnownHost};
use russh::server::Server as _;
use ssh::{SessionCmd, SessionEvent, SessionState};
use std::sync::Arc;
use std::time::Duration;

/// 测试用 SSH 服务端：密码认证 + shell 回显 + exec 返回固定输出。
#[derive(Clone)]
struct TestServer {
    host_key: russh::keys::PrivateKey,
}

impl russh::server::Server for TestServer {
    type Handler = TestHandler;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> TestHandler {
        TestHandler { _host_key: self.host_key.clone() }
    }
}

struct TestHandler {
    _host_key: russh::keys::PrivateKey,
}

impl russh::server::Handler for TestHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<russh::server::Auth, Self::Error> {
        if user == "testuser" && password == "testpass" {
            Ok(russh::server::Auth::Accept)
        } else {
            Ok(russh::server::Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: russh::ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let handle = session.handle();
        tokio::spawn(async move {
            let _ = handle.data(channel, &b"Welcome to TestShell\r\n$ "[..]).await;
        });
        Ok(())
    }

    async fn data(
        &mut self,
        channel: russh::ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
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
        channel: russh::ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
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
}

/// 测试专用 ed25519 主机密钥（仅供本地回环集成测试启动 SSH 服务端使用）。
/// 不是任何真实环境的凭据，公开在仓库中不影响安全。
const TEST_HOST_KEY_OPENSSH: &str = r#"-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACA+X+Vvo9vY3GhSvpD+aefMD10PtWFoTuk2D9bVXhcRYgAAALj84Vok/OFa
JAAAAAtzc2gtZWQyNTUxOQAAACA+X+Vvo9vY3GhSvpD+aefMD10PtWFoTuk2D9bVXhcRYg
AAAECZ5PExrb7XSe0+n73Hkpn7Nwxv9/8tnmq8gfwDbH+99T5f5W+j29jcaFK+kP5p58wP
XQ+1YWhO6TYP1tVeFxFiAAAAMmZpbmFsc2hlbGwtcnMgdGVzdCBmaXh0dXJlIChub3QgYS
ByZWFsIGNyZWRlbnRpYWwpAQID
-----END OPENSSH PRIVATE KEY-----
"#;

/// 启动测试服务端，返回监听端口、主机密钥 blob（base64）与指纹。
async fn start_server() -> (u16, String, String) {
    // 用内嵌的测试密钥：不依赖开发者本机的 ~/.ssh，
    // 否则在 CI 等没有该文件的机器上会 panic（OS error 3 NotFound）。
    let host_key = russh::keys::PrivateKey::from_openssh(TEST_HOST_KEY_OPENSSH)
        .expect("解析测试主机密钥");
    let blob = russh::keys::PublicKeyBase64::public_key_bytes(&host_key);
    use base64::Engine;
    let blob_b64 = base64::engine::general_purpose::STANDARD.encode(&blob);
    let fp = {
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(&blob);
        format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(hash))
    };

    let config = russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        auth_rejection_time: Duration::from_millis(100),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        keys: vec![host_key.clone()],
        ..Default::default()
    };
    let config = Arc::new(config);
    let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let mut server = TestServer { host_key };
    // server/socket move 进 async block，run_on_socket 的借用在 block 内部满足 'static
    tokio::spawn(async move {
        let running = server.run_on_socket(config, &socket);
        let _ = running.await;
    });
    (port, blob_b64, fp)
}

fn make_profile(port: u16) -> ConnectionProfile {
    ConnectionProfile {
        id: "test-conn".into(),
        name: "测试连接".into(),
        host: "127.0.0.1".into(),
        port,
        username: "testuser".into(),
        auth: AuthMethod::Password,
        sftp_enabled: false,
        monitor_enabled: false,
        auto_reconnect: false,
        keepalive_secs: 0,
        ..Default::default()
    }
}

/// 等待满足条件的事件，超时返回 None。
/// 不匹配的事件缓存到 buffer（不丢弃），后续 wait_event 先查 buffer。
fn wait_event(
    rx: &crossbeam_channel::Receiver<SessionEvent>,
    buffer: &mut Vec<SessionEvent>,
    pred: impl Fn(&SessionEvent) -> bool,
    timeout: Duration,
) -> Option<SessionEvent> {
    // 先查已缓存事件
    if let Some(pos) = buffer.iter().position(|ev| pred(ev)) {
        return Some(buffer.remove(pos));
    }
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => {
                if pred(&ev) {
                    return Some(ev);
                }
                buffer.push(ev);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(_) => return None,
        }
    }
    None
}

#[test]
fn test_ssh_full_flow() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (port, blob_b64, fp) = rt.block_on(start_server());

    // 预置 known_host，跳过交互确认（模拟已信任主机）
    let known = KnownHost {
        key_type: "ssh-ed25519".into(),
        key_blob: blob_b64,
        fingerprint: fp,
        added_at: "test".into(),
    };

    let profile = make_profile(port);
    let session = ssh::spawn_session(profile, Some("testpass".into()), None, Some(known));
    let mut buffer = Vec::new();

    // 1. 等待连接成功
    let connected = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::State(SessionState::Connected)), Duration::from_secs(15));
    assert!(connected.is_some(), "应连接成功");

    // 2. 等待 shell 欢迎输出
    let welcome = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::Output(d) if String::from_utf8_lossy(d).contains("Welcome to TestShell")), Duration::from_secs(10));
    assert!(welcome.is_some(), "应收到 shell 欢迎输出");

    // 3. 发送输入，验证回显
    session.send(SessionCmd::Input(b"hello\r".into()));
    let echo = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::Output(d) if String::from_utf8_lossy(d).contains("hello")), Duration::from_secs(10));
    assert!(echo.is_some(), "应收到输入回显");

    // 4. exec 命令
    let outcome = rt.block_on(session.exec_async("uname -a", 10)).expect("exec 应成功");
    assert!(outcome.stdout.contains("executed: uname -a"), "exec 输出应包含命令回显，实际: {}", outcome.stdout);
    assert_eq!(outcome.exit_code, Some(0), "exec 退出码应为 0");

    // 5. 断开
    session.send(SessionCmd::Disconnect);
    let closed = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::State(SessionState::Disconnected(_)) | SessionEvent::Closed), Duration::from_secs(10));
    assert!(closed.is_some(), "应收到断开事件");
}

#[test]
fn test_ssh_hostkey_tofu() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (port, _blob, _fp) = rt.block_on(start_server());

    // 不提供 known_host → 应触发 HostKeyVerify
    let profile = make_profile(port);
    let session = ssh::spawn_session(profile, Some("testpass".into()), None, None);
    let mut buffer = Vec::new();

    let verify = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::HostKeyVerify { .. }), Duration::from_secs(15));
    assert!(verify.is_some(), "首次连接应触发主机密钥确认");

    if let Some(SessionEvent::HostKeyVerify { reply, .. }) = verify {
        let _ = reply.send(true); // 接受
    }

    // 接受后应连接成功
    let connected = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::State(SessionState::Connected)), Duration::from_secs(15));
    assert!(connected.is_some(), "接受主机密钥后应连接成功");

    // 应收到 HostKeyAccepted 事件（用于保存 known_hosts）
    let accepted = wait_event(&session.event_rx, &mut buffer, |ev| matches!(ev, SessionEvent::HostKeyAccepted { .. }), Duration::from_secs(5));
    assert!(accepted.is_some(), "应收到主机密钥已接受事件");

    session.send(SessionCmd::Disconnect);
}

#[test]
fn test_ssh_wrong_password() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (port, blob_b64, fp) = rt.block_on(start_server());
    let known = KnownHost { key_type: "ssh-ed25519".into(), key_blob: blob_b64, fingerprint: fp, added_at: "test".into() };

    let profile = make_profile(port);
    // 错误密码，AuthPrompt 出现时取消
    let session = ssh::spawn_session(profile, Some("wrongpass".into()), None, Some(known));

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut failed = false;
    while std::time::Instant::now() < deadline {
        match session.event_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(SessionEvent::AuthPrompt(p)) => {
                if let Some(reply) = p.reply {
                    let _ = reply.send(ssh::AuthResponse::Cancel);
                }
            }
            Ok(SessionEvent::State(SessionState::Failed(_))) => { failed = true; break; }
            Ok(_) => continue,
            Err(_) => continue,
        }
    }
    assert!(failed, "错误密码最终应认证失败");
    session.send(SessionCmd::Disconnect);
}
