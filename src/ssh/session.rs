//! SSH 会话核心：连接、认证、shell、exec、SFTP、隧道、保活、重连。

use super::proxy::connect_tcp;
use super::types::*;
use crate::config::{AuthMethod, ConnectionProfile, KnownHost, TunnelKind, TunnelSpec};
use anyhow::{Context, Result, bail};
use base64::Engine;
use russh::client::{AuthResult, Config, Handle, Handler, KeyboardInteractiveAuthResponse, Msg};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, ssh_encoding::Encode};
use russh::{Channel, ChannelId, ChannelMsg, ChannelWriteHalf, Disconnect, Pty};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, oneshot};

type ShellWriter = Arc<Mutex<Option<ChannelWriteHalf<Msg>>>>;
type HandleSlot = Arc<Mutex<Option<Handle<SshHandler>>>>;
type RemoteTargets = Arc<Mutex<HashMap<String, (String, u16)>>>;

/// russh Handler：转发数据/事件到 UI，处理主机密钥校验与远程转发。
struct SshHandler {
    event_tx: crossbeam_channel::Sender<SessionEvent>,
    host_key: String,
    known: Option<KnownHost>,
    hostkey_reply: Arc<Mutex<Option<oneshot::Receiver<bool>>>>,
    shell_channel: Arc<Mutex<Option<ChannelId>>>,
    remote_targets: RemoteTargets,
}

impl Handler for SshHandler {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> Result<bool> {
        let (key_type, blob) = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                (key.algorithm().to_string(), key.key_data().encode_vec().unwrap_or_default())
            }
            PublicKeyOrCertificate::Certificate(cert) => {
                (cert.public_key().algorithm().to_string(), cert.public_key().encode_vec().unwrap_or_default())
            }
        };
        let blob_b64 = base64::engine::general_purpose::STANDARD.encode(&blob);
        let fp = sha256_fingerprint(&blob);
        let info = HostKeyInfo { key_type: key_type.clone(), key_blob_b64: blob_b64.clone(), fingerprint: fp.clone() };

        if let Some(k) = &self.known {
            if k.key_blob == blob_b64 {
                return Ok(true);
            }
        }
        let (tx, rx) = oneshot::channel();
        *self.hostkey_reply.lock().await = Some(rx);
        let _ = self.event_tx.send(SessionEvent::HostKeyVerify {
            info,
            known: self.known.as_ref().map(|k| HostKeyInfo {
                key_type: k.key_type.clone(),
                key_blob_b64: k.key_blob.clone(),
                fingerprint: k.fingerprint.clone(),
            }),
            reply: tx,
        });
        let rx = self.hostkey_reply.lock().await.take();
        if let Some(rx) = rx {
            match tokio::time::timeout(Duration::from_secs(300), rx).await {
                Ok(Ok(accept)) => {
                    if accept {
                        let _ = self.event_tx.send(SessionEvent::HostKeyAccepted {
                            host: self.host_key.clone(),
                            key_type,
                            key_blob: blob_b64,
                            fingerprint: fp,
                        });
                    }
                    Ok(accept)
                }
                _ => Ok(false),
            }
        } else {
            Ok(false)
        }
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], _session: &mut russh::client::Session) -> Result<()> {
        if *self.shell_channel.lock().await == Some(channel) {
            let _ = self.event_tx.send(SessionEvent::Output(data.to_vec()));
        }
        Ok(())
    }

    async fn extended_data(&mut self, channel: ChannelId, _ext: u32, data: &[u8], _session: &mut russh::client::Session) -> Result<()> {
        if *self.shell_channel.lock().await == Some(channel) {
            let _ = self.event_tx.send(SessionEvent::Output(data.to_vec()));
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, _session: &mut russh::client::Session) -> Result<()> {
        if *self.shell_channel.lock().await == Some(channel) {
            let _ = self.event_tx.send(SessionEvent::State(SessionState::Disconnected("远端关闭".into())));
        }
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _session: &mut russh::client::Session) -> Result<()> {
        if *self.shell_channel.lock().await == Some(channel) {
            let _ = self.event_tx.send(SessionEvent::State(SessionState::Disconnected("通道关闭".into())));
        }
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<()> {
        reply.accept().await;
        let key = format!("{connected_address}:{connected_port}");
        let target = self.remote_targets.lock().await.get(&key).cloned();
        if let Some((host, port)) = target {
            tokio::spawn(async move {
                if let Ok(local) = tokio::net::TcpStream::connect((host.as_str(), port)).await {
                    let _ = pump_channel_tcp(channel, local).await;
                }
            });
        }
        Ok(())
    }

    async fn disconnected(&mut self, reason: russh::client::DisconnectReason<Self::Error>) -> Result<()> {
        let msg = match reason {
            russh::client::DisconnectReason::ReceivedDisconnect(info) => format!("远端断开: {}", info.message),
            russh::client::DisconnectReason::Error(e) => format!("连接错误: {e}"),
        };
        let _ = self.event_tx.send(SessionEvent::State(SessionState::Disconnected(msg)));
        Ok(())
    }
}

fn sha256_fingerprint(blob: &[u8]) -> String {
    let hash = Sha256::digest(blob);
    format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(hash))
}

struct SessionRuntime {
    profile: ConnectionProfile,
    password: Option<String>,
    key_passphrase: Option<String>,
    known: Option<KnownHost>,
    event_tx: crossbeam_channel::Sender<SessionEvent>,
    exec_waiters: Arc<Mutex<HashMap<u64, oneshot::Sender<ExecOutcome>>>>,
    shell_channel: Arc<Mutex<Option<ChannelId>>>,
    shell_writer: ShellWriter,
    hostkey_reply: Arc<Mutex<Option<oneshot::Receiver<bool>>>>,
    handle: HandleSlot,
    tunnels: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    remote_targets: RemoteTargets,
    term_size: Arc<Mutex<(u32, u32)>>,
    shutdown: Arc<AtomicBool>,
    /// 是否曾成功连接（用于区分首次失败与断线重连）
    ever_connected: Arc<AtomicBool>,
}

pub fn spawn_session(
    profile: ConnectionProfile,
    password: Option<String>,
    key_passphrase: Option<String>,
    known: Option<KnownHost>,
) -> SessionHandle {
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<SessionCmd>();
    let (event_tx, event_rx) = crossbeam_channel::unbounded::<SessionEvent>();
    let exec_waiters = Arc::new(Mutex::new(HashMap::new()));
    let next_exec_id = Arc::new(AtomicU64::new(1));

    let rt = SessionRuntime {
        profile,
        password,
        key_passphrase,
        known,
        event_tx: event_tx.clone(),
        exec_waiters: exec_waiters.clone(),
        shell_channel: Arc::new(Mutex::new(None)),
        shell_writer: Arc::new(Mutex::new(None)),
        hostkey_reply: Arc::new(Mutex::new(None)),
        handle: Arc::new(Mutex::new(None)),
        tunnels: Arc::new(Mutex::new(HashMap::new())),
        remote_targets: Arc::new(Mutex::new(HashMap::new())),
        term_size: Arc::new(Mutex::new((80, 24))),
        shutdown: Arc::new(AtomicBool::new(false)),
        ever_connected: Arc::new(AtomicBool::new(false)),
    };

    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        runtime.block_on(session_main(rt, cmd_rx));
    });

    SessionHandle { cmd_tx, event_rx, exec_waiters, next_exec_id }
}

async fn session_main(rt: SessionRuntime, cmd_rx: crossbeam_channel::Receiver<SessionCmd>) {
    let rt = Arc::new(rt);
    let _ = rt.event_tx.send(SessionEvent::State(SessionState::Connecting));

    if let Err(e) = connect_and_setup(&rt).await {
        let _ = rt.event_tx.send(SessionEvent::State(SessionState::Failed(format!("{e:#}"))));
    }

    let (async_cmd_tx, mut async_cmd_rx) = tokio::sync::mpsc::unbounded_channel::<SessionCmd>();
    {
        let tx = async_cmd_tx.clone();
        std::thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                if tx.send(cmd).is_err() {
                    break;
                }
            }
        });
    }

    let mut reconnect_attempt = 0u32;
    loop {
        if rt.shutdown.load(Ordering::SeqCst) {
            break;
        }
        tokio::select! {
            cmd = async_cmd_rx.recv() => {
                match cmd {
                    Some(cmd) => handle_cmd(&rt, cmd).await,
                    None => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(300)) => {
                let closed = {
                    let h = rt.handle.lock().await;
                    h.as_ref().map(|h| h.is_closed()).unwrap_or(true)
                };
                if closed && rt.profile.auto_reconnect && rt.ever_connected.load(Ordering::SeqCst) && !rt.shutdown.load(Ordering::SeqCst) {
                    reconnect_attempt += 1;
                    if reconnect_attempt <= 10 {
                        let _ = rt.event_tx.send(SessionEvent::State(SessionState::Reconnecting));
                        let _ = rt.event_tx.send(SessionEvent::Log(format!("连接断开，第 {reconnect_attempt} 次重连…")));
                        tokio::time::sleep(Duration::from_secs(2u64.min(reconnect_attempt as u64))).await;
                        if connect_and_setup(&rt).await.is_ok() {
                            reconnect_attempt = 0;
                        }
                    } else {
                        let _ = rt.event_tx.send(SessionEvent::State(SessionState::Failed("重连次数超限".into())));
                        reconnect_attempt = 0;
                    }
                }
            }
        }
    }

    rt.shutdown.store(true, Ordering::SeqCst);
    {
        let mut tunnels = rt.tunnels.lock().await;
        for (_, h) in tunnels.drain() {
            h.abort();
        }
    }
    if let Some(h) = rt.handle.lock().await.take() {
        let _ = h.disconnect(Disconnect::ByApplication, "client exit", "").await;
    }
    let _ = rt.event_tx.send(SessionEvent::Closed);
}

async fn handle_cmd(rt: &Arc<SessionRuntime>, cmd: SessionCmd) {
    match cmd {
        SessionCmd::Input(data) => {
            let w = rt.shell_writer.lock().await;
            if let Some(w) = w.as_ref() {
                let _ = w.data_bytes(data).await;
            }
        }
        SessionCmd::Resize { cols, rows } => {
            *rt.term_size.lock().await = (cols, rows);
            let w = rt.shell_writer.lock().await;
            if let Some(w) = w.as_ref() {
                let _ = w.window_change(cols, rows, 0, 0).await;
            }
        }
        SessionCmd::Exec { id, command, timeout_secs } => {
            let rt = rt.clone();
            tokio::spawn(async move {
                let outcome = exec_command(&rt, &command, timeout_secs).await;
                let result = match outcome {
                    Ok(o) => o,
                    Err(e) => ExecOutcome { stdout: String::new(), stderr: format!("{e:#}"), exit_code: None },
                };
                if let Some(tx) = rt.exec_waiters.lock().await.remove(&id) {
                    let _ = tx.send(result.clone());
                }
                let _ = rt.event_tx.send(SessionEvent::ExecResult {
                    id, stdout: result.stdout, stderr: result.stderr, exit_code: result.exit_code,
                });
            });
        }
        SessionCmd::OpenSftp => {
            let rt = rt.clone();
            tokio::spawn(async move {
                match open_sftp(&rt).await {
                    Ok(sftp) => { let _ = rt.event_tx.send(SessionEvent::SftpReady(Arc::new(sftp))); }
                    Err(e) => { let _ = rt.event_tx.send(SessionEvent::SftpError(format!("{e:#}"))); }
                }
            });
        }
        SessionCmd::StartTunnel(spec) => start_tunnel(rt, spec).await,
        SessionCmd::StopTunnel(id) => {
            if let Some(h) = rt.tunnels.lock().await.remove(&id) {
                h.abort();
            }
            let _ = rt.event_tx.send(SessionEvent::TunnelState { id, running: false, error: None, actual_port: None });
        }
        SessionCmd::Disconnect => {
            rt.shutdown.store(true, Ordering::SeqCst);
            if let Some(h) = rt.handle.lock().await.take() {
                let _ = h.disconnect(Disconnect::ByApplication, "user disconnect", "").await;
            }
            let _ = rt.event_tx.send(SessionEvent::State(SessionState::Disconnected("用户断开".into())));
        }
        SessionCmd::Reconnect => {
            rt.shutdown.store(false, Ordering::SeqCst);
            let _ = rt.event_tx.send(SessionEvent::State(SessionState::Connecting));
            if let Err(e) = connect_and_setup(rt).await {
                let _ = rt.event_tx.send(SessionEvent::State(SessionState::Failed(format!("{e:#}"))));
            }
        }
        SessionCmd::HostKeyReply(_) | SessionCmd::AuthReply { .. } | SessionCmd::KeyboardInteractiveReply(_) | SessionCmd::AuthCancel => {}
    }
}

async fn connect_and_setup(rt: &Arc<SessionRuntime>) -> Result<()> {
    let profile = &rt.profile;
    let _ = rt.event_tx.send(SessionEvent::State(SessionState::Connecting));

    if profile.jump_id.is_some() {
        bail!("跳板机功能需在连接配置中指定跳板连接（当前版本直连）");
    }

    let stream = connect_tcp(&profile.host, profile.port, &profile.proxy, Duration::from_secs(15)).await?;

    let mut config = Config::default();
    config.keepalive_interval = if profile.keepalive_secs > 0 { Some(Duration::from_secs(profile.keepalive_secs)) } else { None };
    config.keepalive_max = 3;
    config.nodelay = true;
    config.inactivity_timeout = None;

    let handler = SshHandler {
        event_tx: rt.event_tx.clone(),
        host_key: format!("{}:{}", profile.host, profile.port),
        known: rt.known.clone(),
        hostkey_reply: rt.hostkey_reply.clone(),
        shell_channel: rt.shell_channel.clone(),
        remote_targets: rt.remote_targets.clone(),
    };

    let mut handle = russh::client::connect_stream(Arc::new(config), stream, handler)
        .await
        .context("SSH 握手失败")?;

    let _ = rt.event_tx.send(SessionEvent::State(SessionState::Authenticating));
    authenticate(&mut handle, rt).await?;
    let _ = rt.event_tx.send(SessionEvent::State(SessionState::Connected));
    rt.ever_connected.store(true, Ordering::SeqCst);

    let channel = handle.channel_open_session().await.context("打开会话通道失败")?;
    let (cols, rows) = *rt.term_size.lock().await;
    let modes = [
        (Pty::VINTR, 3), (Pty::VQUIT, 28), (Pty::VERASE, 127), (Pty::VKILL, 21),
        (Pty::VEOF, 4), (Pty::VSTART, 17), (Pty::VSTOP, 19), (Pty::VSUSP, 26),
        (Pty::ECHO, 1), (Pty::ECHOE, 1), (Pty::ECHOK, 1), (Pty::ECHOCTL, 1),
        (Pty::ECHOKE, 1), (Pty::ICRNL, 1), (Pty::ISIG, 1), (Pty::IXON, 1),
        (Pty::IUTF8, 1), (Pty::CS8, 1), (Pty::OPOST, 1), (Pty::ONLCR, 1),
        (Pty::TTY_OP_ISPEED, 38400), (Pty::TTY_OP_OSPEED, 38400),
    ];
    channel.request_pty(true, &profile.term_type, cols, rows, 0, 0, &modes).await.ok();
    channel.request_shell(true).await.context("请求 shell 失败")?;

    let shell_id = channel.id();
    *rt.shell_channel.lock().await = Some(shell_id);
    let (mut read_half, write_half) = channel.split();
    *rt.shell_writer.lock().await = Some(write_half);

    // 驱动 shell 通道读取（数据已由 handler.data 转发）
    tokio::spawn(async move {
        loop {
            match read_half.wait().await {
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                _ => {}
            }
        }
    });

    *rt.handle.lock().await = Some(handle);

    // 启动命令
    if !profile.startup_commands.trim().is_empty() {
        let cmds: Vec<String> = profile.startup_commands.lines().map(|l| l.to_string()).filter(|l| !l.trim().is_empty()).collect();
        let writer = rt.shell_writer.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let w = writer.lock().await;
            if let Some(w) = w.as_ref() {
                for cmd in cmds {
                    let mut data = cmd.into_bytes();
                    data.push(b'\n');
                    let _ = w.data_bytes(data).await;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }
        });
    }

    for spec in profile.tunnels.clone() {
        if spec.enabled {
            start_tunnel(rt, spec).await;
        }
    }

    if profile.sftp_enabled {
        let rt2 = rt.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            match open_sftp(&rt2).await {
                Ok(sftp) => { let _ = rt2.event_tx.send(SessionEvent::SftpReady(Arc::new(sftp))); }
                Err(e) => { let _ = rt2.event_tx.send(SessionEvent::SftpError(format!("{e:#}"))); }
            }
        });
    }

    Ok(())
}

async fn authenticate(handle: &mut Handle<SshHandler>, rt: &Arc<SessionRuntime>) -> Result<()> {
    let profile = &rt.profile;
    let user = profile.username.clone();

    if let Ok(AuthResult::Success) = handle.authenticate_none(&user).await {
        return Ok(());
    }

    let try_agent = matches!(profile.auth, AuthMethod::Auto | AuthMethod::Agent);
    let try_key = matches!(profile.auth, AuthMethod::Auto | AuthMethod::PublicKey) && profile.key_path.is_some();
    let try_password = matches!(profile.auth, AuthMethod::Auto | AuthMethod::Password);

    if try_agent && try_agent_auth(handle, &user, rt).await.unwrap_or(false) {
        return Ok(());
    }

    if try_key {
        if let Some(key_path) = &profile.key_path {
            let passphrase = rt.key_passphrase.clone();
            match russh::keys::load_secret_key(key_path, passphrase.as_deref()) {
                Ok(key) => {
                    let hash_alg = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                    let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
                    if let Ok(AuthResult::Success) = handle.authenticate_publickey(&user, key_with_alg).await {
                        return Ok(());
                    }
                }
                Err(e) => {
                    let msg = format!("{e}");
                    if msg.contains("encrypt") || msg.contains("passphrase") || msg.contains("decrypt") {
                        if let Some(pass) = prompt_passphrase(rt, key_path).await? {
                            if let Ok(key) = russh::keys::load_secret_key(key_path, Some(&pass)) {
                                let hash_alg = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                                let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
                                if let Ok(AuthResult::Success) = handle.authenticate_publickey(&user, key_with_alg).await {
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if try_password {
        let password = if let Some(p) = &rt.password {
            p.clone()
        } else {
            match prompt_password(rt, &format!("{}@{} 的密码", user, profile.host)).await? {
                Some(p) => p,
                None => bail!("用户取消认证"),
            }
        };
        match handle.authenticate_password(&user, &password).await {
            Ok(AuthResult::Success) => return Ok(()),
            Ok(AuthResult::Failure { remaining_methods, .. }) => {
                // 服务器压根不支持密码/键盘交互认证时，别再弹「密码错误」让人白输一遍
                let can_password = remaining_methods.contains(&russh::MethodKind::Password)
                    || remaining_methods.contains(&russh::MethodKind::KeyboardInteractive);
                if !can_password {
                    let allowed: Vec<&str> = remaining_methods
                        .iter()
                        .map(|m| <&'static str>::from(m))
                        .collect();
                    bail!(
                        "服务器不接受密码认证（只允许: {}）—— 请改用公钥/私钥登录，或在该机上开启密码认证",
                        allowed.join(", ")
                    );
                }
            }
            Err(_) => {}
        }
        if let Some(p) = prompt_password(rt, "密码错误，请重新输入").await? {
            if let Ok(AuthResult::Success) = handle.authenticate_password(&user, &p).await {
                return Ok(());
            }
        }
    }

    match handle.authenticate_keyboard_interactive_start(&user, None).await {
        Ok(KeyboardInteractiveAuthResponse::Success) => return Ok(()),
        Ok(KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. }) => {
            let prompt_list: Vec<(String, bool)> = prompts.iter().map(|p| (p.prompt.clone(), p.echo)).collect();
            if let Some(responses) = prompt_keyboard_interactive(rt, prompt_list).await? {
                if let Ok(KeyboardInteractiveAuthResponse::Success) = handle.authenticate_keyboard_interactive_respond(responses).await {
                    return Ok(());
                }
            }
        }
        _ => {}
    }

    bail!("所有认证方式均失败")
}

async fn try_agent_auth(handle: &mut Handle<SshHandler>, user: &str, rt: &Arc<SessionRuntime>) -> Result<bool> {
    #[cfg(windows)]
    {
        let pipe = r"\\.\pipe\openssh-ssh-agent";
        if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_named_pipe(pipe).await {
            if let Some(binding) = handle.agent_session_binding() {
                let _ = agent.bind_session(binding, false).await;
            }
            if let Ok(identities) = agent.request_identities().await {
                for id in identities {
                    if let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id {
                        let hash_alg = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                        if let Ok(AuthResult::Success) = handle.authenticate_publickey_with(user, key, hash_alg, &mut agent).await {
                            let _ = rt.event_tx.send(SessionEvent::Log("通过 SSH Agent 认证成功".into()));
                            return Ok(true);
                        }
                    }
                }
            }
        }
        if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_pageant().await {
            if let Some(binding) = handle.agent_session_binding() {
                let _ = agent.bind_session(binding, false).await;
            }
            if let Ok(identities) = agent.request_identities().await {
                for id in identities {
                    if let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id {
                        let hash_alg = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                        if let Ok(AuthResult::Success) = handle.authenticate_publickey_with(user, key, hash_alg, &mut agent).await {
                            let _ = rt.event_tx.send(SessionEvent::Log("通过 Pageant 认证成功".into()));
                            return Ok(true);
                        }
                    }
                }
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_env().await {
            if let Some(binding) = handle.agent_session_binding() {
                let _ = agent.bind_session(binding, false).await;
            }
            if let Ok(identities) = agent.request_identities().await {
                for id in identities {
                    if let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id {
                        let hash_alg = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                        if let Ok(AuthResult::Success) = handle.authenticate_publickey_with(user, key, hash_alg, &mut agent).await {
                            return Ok(true);
                        }
                    }
                }
            }
        }
    }
    Ok(false)
}

async fn prompt_password(rt: &Arc<SessionRuntime>, message: &str) -> Result<Option<String>> {
    let (tx, rx) = oneshot::channel();
    let _ = rt.event_tx.send(SessionEvent::AuthPrompt(AuthPrompt {
        kind: AuthPromptKind::Password, message: message.to_string(), prompts: vec![], reply: Some(tx),
    }));
    match tokio::time::timeout(Duration::from_secs(300), rx).await {
        Ok(Ok(AuthResponse::Password(p, save))) => {
            if save { let _ = rt.event_tx.send(SessionEvent::SavePassword(p.clone())); }
            Ok(Some(p))
        }
        _ => Ok(None),
    }
}

async fn prompt_passphrase(rt: &Arc<SessionRuntime>, key_path: &str) -> Result<Option<String>> {
    let (tx, rx) = oneshot::channel();
    let _ = rt.event_tx.send(SessionEvent::AuthPrompt(AuthPrompt {
        kind: AuthPromptKind::KeyPassphrase, message: format!("密钥 {key_path} 需要口令"), prompts: vec![], reply: Some(tx),
    }));
    match tokio::time::timeout(Duration::from_secs(300), rx).await {
        Ok(Ok(AuthResponse::Password(p, _))) => Ok(Some(p)),
        _ => Ok(None),
    }
}

async fn prompt_keyboard_interactive(rt: &Arc<SessionRuntime>, prompts: Vec<(String, bool)>) -> Result<Option<Vec<String>>> {
    let (tx, rx) = oneshot::channel();
    let _ = rt.event_tx.send(SessionEvent::AuthPrompt(AuthPrompt {
        kind: AuthPromptKind::KeyboardInteractive, message: "服务器要求交互认证".into(), prompts, reply: Some(tx),
    }));
    match tokio::time::timeout(Duration::from_secs(300), rx).await {
        Ok(Ok(AuthResponse::KeyboardInteractive(responses))) => Ok(Some(responses)),
        _ => Ok(None),
    }
}

async fn exec_command(rt: &Arc<SessionRuntime>, command: &str, timeout_secs: u64) -> Result<ExecOutcome> {
    let channel = {
        let h = rt.handle.lock().await;
        let h = h.as_ref().context("未连接")?;
        h.channel_open_session().await.context("打开 exec 通道失败")?
    };
    channel.exec(true, command.as_bytes().to_vec()).await.context("exec 请求失败")?;
    let (mut read_half, _write_half) = channel.split();

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);

    loop {
        let msg = tokio::select! {
            m = read_half.wait() => m,
            _ = tokio::time::sleep_until(deadline) => bail!("exec 超时"),
        };
        match msg {
            Some(ChannelMsg::Data { data }) => stdout.extend_from_slice(&data),
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => stderr.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus { exit_status }) => exit_code = Some(exit_status),
            Some(ChannelMsg::Eof) => {}
            Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
        if stdout.len() > 16 * 1024 * 1024 {
            bail!("exec 输出过大");
        }
    }

    Ok(ExecOutcome {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code,
    })
}

async fn open_sftp(rt: &Arc<SessionRuntime>) -> Result<russh_sftp::client::SftpSession> {
    let channel = {
        let h = rt.handle.lock().await;
        let h = h.as_ref().context("未连接")?;
        h.channel_open_session().await.context("打开 SFTP 通道失败")?
    };
    channel.request_subsystem(true, "sftp").await.context("请求 sftp 子系统失败")?;
    let mut cfg = russh_sftp::client::Config::default();
    cfg.max_concurrent_reads = 32;
    cfg.max_concurrent_writes = 32;
    cfg.request_timeout_secs = 30;
    let sftp = russh_sftp::client::SftpSession::new_with_config(channel.into_stream(), cfg)
        .await
        .context("SFTP 初始化失败")?;
    Ok(sftp)
}

async fn pump_channel_tcp(channel: Channel<Msg>, tcp: tokio::net::TcpStream) -> Result<()> {
    let (mut read_half, write_half) = channel.split();
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let writer = Arc::new(write_half);

    let w2 = writer.clone();
    let to_channel = async move {
        let mut buf = vec![0u8; 32768];
        loop {
            match tcp_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => { if w2.data_bytes(buf[..n].to_vec()).await.is_err() { break; } }
            }
        }
        let _ = w2.eof().await;
    };
    let to_tcp = async move {
        loop {
            match read_half.wait().await {
                Some(ChannelMsg::Data { data }) => { if tcp_write.write_all(&data).await.is_err() { break; } }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                _ => {}
            }
        }
        let _ = tcp_write.shutdown().await;
    };
    tokio::join!(to_channel, to_tcp);
    Ok(())
}

async fn start_tunnel(rt: &Arc<SessionRuntime>, spec: TunnelSpec) {
    let id = spec.id.clone();
    if let Some(h) = rt.tunnels.lock().await.remove(&id) {
        h.abort();
    }
    let rt2 = rt.clone();
    let spec2 = spec.clone();
    let handle = tokio::spawn(async move {
        let result = match spec2.kind {
            TunnelKind::Local => run_local_tunnel(&rt2, &spec2).await,
            TunnelKind::Dynamic => run_dynamic_tunnel(&rt2, &spec2).await,
            TunnelKind::Remote => run_remote_tunnel(&rt2, &spec2).await,
        };
        if let Err(e) = result {
            let _ = rt2.event_tx.send(SessionEvent::TunnelState { id: spec2.id, running: false, error: Some(format!("{e:#}")), actual_port: None });
        } else {
            let _ = rt2.event_tx.send(SessionEvent::TunnelState { id: spec2.id, running: false, error: None, actual_port: None });
        }
    });
    rt.tunnels.lock().await.insert(id.clone(), handle);
    let _ = rt.event_tx.send(SessionEvent::TunnelState { id, running: true, error: None, actual_port: Some(spec.bind_port) });
}

async fn run_local_tunnel(rt: &Arc<SessionRuntime>, spec: &TunnelSpec) -> Result<()> {
    let listener = tokio::net::TcpListener::bind((spec.bind_host.as_str(), spec.bind_port))
        .await
        .with_context(|| format!("本地隧道绑定 {}:{} 失败", spec.bind_host, spec.bind_port))?;
    let _ = rt.event_tx.send(SessionEvent::Log(format!("本地转发 -L {}:{} → {}:{}", spec.bind_host, spec.bind_port, spec.target_host, spec.target_port)));
    loop {
        let (socket, _) = listener.accept().await?;
        let rt = rt.clone();
        let target_host = spec.target_host.clone();
        let target_port = spec.target_port;
        tokio::spawn(async move {
            let channel = {
                let h = rt.handle.lock().await;
                match h.as_ref() {
                    Some(h) => h.channel_open_direct_tcpip(&target_host, target_port as u32, "127.0.0.1", 0).await.ok(),
                    None => None,
                }
            };
            if let Some(channel) = channel {
                let _ = pump_channel_tcp(channel, socket).await;
            }
        });
    }
}

async fn run_remote_tunnel(rt: &Arc<SessionRuntime>, spec: &TunnelSpec) -> Result<()> {
    let actual_port = {
        let h = rt.handle.lock().await;
        let h = h.as_ref().context("未连接")?;
        h.tcpip_forward(&spec.bind_host, spec.bind_port as u32).await.context("远程转发请求被拒绝")?
    };
    let port = if actual_port == 0 { spec.bind_port } else { actual_port as u16 };
    rt.remote_targets.lock().await.insert(
        format!("{}:{}", spec.bind_host, port),
        (spec.target_host.clone(), spec.target_port),
    );
    let _ = rt.event_tx.send(SessionEvent::TunnelState { id: spec.id.clone(), running: true, error: None, actual_port: Some(port) });
    let _ = rt.event_tx.send(SessionEvent::Log(format!("远程转发 -R {}:{} → {}:{}", spec.bind_host, port, spec.target_host, spec.target_port)));
    loop {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

async fn run_dynamic_tunnel(rt: &Arc<SessionRuntime>, spec: &TunnelSpec) -> Result<()> {
    let listener = tokio::net::TcpListener::bind((spec.bind_host.as_str(), spec.bind_port))
        .await
        .with_context(|| format!("SOCKS5 绑定 {}:{} 失败", spec.bind_host, spec.bind_port))?;
    let _ = rt.event_tx.send(SessionEvent::Log(format!("动态转发 -D SOCKS5 {}:{}", spec.bind_host, spec.bind_port)));
    loop {
        let (socket, _) = listener.accept().await?;
        let rt = rt.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_socks5_client(&rt, socket).await {
                log::debug!("socks5 client error: {e:#}");
            }
        });
    }
}

async fn handle_socks5_client(rt: &Arc<SessionRuntime>, mut socket: tokio::net::TcpStream) -> Result<()> {
    let mut head = [0u8; 2];
    socket.read_exact(&mut head).await?;
    if head[0] != 0x05 { bail!("非 SOCKS5"); }
    let mut methods = vec![0u8; head[1] as usize];
    socket.read_exact(&mut methods).await?;
    socket.write_all(&[0x05, 0x00]).await?;

    let mut req = [0u8; 4];
    socket.read_exact(&mut req).await?;
    if req[1] != 0x01 {
        socket.write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await?;
        bail!("仅支持 CONNECT");
    }
    let host = match req[3] {
        0x01 => {
            let mut b = [0u8; 4];
            socket.read_exact(&mut b).await?;
            format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
        }
        0x03 => {
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).await?;
            let mut b = vec![0u8; len[0] as usize];
            socket.read_exact(&mut b).await?;
            String::from_utf8_lossy(&b).into_owned()
        }
        0x04 => {
            let mut b = [0u8; 16];
            socket.read_exact(&mut b).await?;
            b.chunks(2).map(|c| format!("{:x}", u16::from_be_bytes([c[0], c[1]]))).collect::<Vec<_>>().join(":")
        }
        _ => bail!("未知地址类型"),
    };
    let mut port_bytes = [0u8; 2];
    socket.read_exact(&mut port_bytes).await?;
    let port = u16::from_be_bytes(port_bytes);

    let channel = {
        let h = rt.handle.lock().await;
        match h.as_ref() {
            Some(h) => h.channel_open_direct_tcpip(&host, port as u32, "127.0.0.1", 0).await.ok(),
            None => None,
        }
    };
    match channel {
        Some(channel) => {
            socket.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await?;
            let _ = pump_channel_tcp(channel, socket).await;
            Ok(())
        }
        None => {
            socket.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await?;
            bail!("direct-tcpip 失败");
        }
    }
}
