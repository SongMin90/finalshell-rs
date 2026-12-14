#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! FinalShell-RS：Rust 实现的 FinalShell 风格 SSH 客户端。
//! 功能：多标签 SSH 终端、SFTP 文件管理、服务器监控、端口转发、本地终端。

mod config;
mod local_pty;
mod monitor;
mod session_log;
mod sftp;
mod ssh;
mod term;
mod ui;

fn main() -> eframe::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .format_timestamp_secs()
        .init();

    // CLI: --import-finalshell <conn目录>  导入 FinalShell 连接（解密密码）后退出
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--import-finalshell") {
        let dir = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("E:/finalshell/conn");
        match import_finalshell_cli(dir) {
            Ok(n) => {
                println!("成功导入 {n} 个 FinalShell 连接");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("导入失败: {e:#}");
                std::process::exit(1);
            }
        }
    }

    // CLI: --dump-proc <连接名或host> <pid>  打印单个进程详情（诊断用）
    if let Some(pos) = args.iter().position(|a| a == "--dump-proc") {
        let target = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        let pid: u32 = args.get(pos + 2).and_then(|s| s.parse().ok()).unwrap_or(0);
        let code = match dump_proc_cli(target, pid) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[FAIL] {e:#}");
                1
            }
        };
        std::process::exit(code);
    }

    // CLI: --dump-monitor <连接名或host>  采集监控指标并打印（诊断用）
    if let Some(pos) = args.iter().position(|a| a == "--dump-monitor") {
        let target = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        let code = match dump_monitor_cli(target) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[FAIL] {e:#}");
                1
            }
        };
        std::process::exit(code);
    }

    // CLI: --dump-listeners <连接名或host>  采集网络监听表并打印（诊断用）
    if let Some(pos) = args.iter().position(|a| a == "--dump-listeners") {
        let target = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        let code = match dump_listeners_cli(target) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[FAIL] {e:#}");
                1
            }
        };
        std::process::exit(code);
    }

    // CLI: --test-connection <连接名或host[:port]> [--exec <命令>]  真实连接端到端测试后退出
    if let Some(pos) = args.iter().position(|a| a == "--test-connection") {
        let target = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        let exec_cmd = args.iter().position(|a| a == "--exec").and_then(|p| args.get(p + 1)).cloned();
        let code = match test_connection_cli(target, exec_cmd.as_deref()) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[FAIL] {e:#}");
                1
            }
        };
        std::process::exit(code);
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0])
            .with_title("FinalShell-RS")
            .with_app_id("finalshell-rs")
            .with_icon(app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "FinalShell-RS",
        native_options,
        Box::new(|cc| Ok(Box::new(ui::App::new(cc)))),
    )
}

/// 窗口/任务栏图标。
///
/// `assets/icon_128.rgba` 是 128×128 原始 RGBA 字节（构建前由脚本生成并提交），
/// 直接 `include_bytes!` 嵌入，避免引入 PNG 解码依赖。
fn app_icon() -> egui::IconData {
    const N: usize = 128;
    const RGBA: &[u8] = include_bytes!("../assets/icon_128.rgba");
    debug_assert_eq!(RGBA.len(), N * N * 4, "图标数据尺寸不符");
    egui::IconData {
        rgba: RGBA.to_vec(),
        width: N as u32,
        height: N as u32,
    }
}

/// CLI 采集网络监听表：连接 → 两次 collect_listeners（差分速率）→ 打印表格。
fn dump_listeners_cli(target: &str) -> anyhow::Result<()> {    use anyhow::Context;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let config_dir = dirs::config_dir().unwrap_or_else(|| std::path::PathBuf::from(".")).join("finalshell-rs");
    let store = config::ConfigStore::load(config_dir.clone());
    let vault = config::Vault::open(&config_dir)?;
    let profile = store.connections.iter().find(|c| c.name == target)
        .or_else(|| store.connections.iter().find(|c| c.name.contains(target)))
        .or_else(|| store.connections.iter().find(|c| c.host == target))
        .cloned()
        .with_context(|| format!("未找到连接: {target}"))?;

    let password = vault.decrypt_opt(&profile.password_enc);
    let passphrase = vault.decrypt_opt(&profile.key_passphrase_enc);
    let known = store.known_hosts.get(&format!("{}:{}", profile.host, profile.port)).cloned();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let session = Arc::new(ssh::spawn_session(profile.clone(), password, passphrase, known));
    let (state_tx, state_rx) = std::sync::mpsc::channel::<ssh::SessionState>();
    let sess = session.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = sess.event_rx.recv() {
            match ev {
                ssh::SessionEvent::State(s) => { let _ = state_tx.send(s); }
                ssh::SessionEvent::HostKeyVerify { reply, .. } => { let _ = reply.send(true); }
                ssh::SessionEvent::Closed => break,
                _ => {}
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ok = false;
    while Instant::now() < deadline {
        match state_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(ssh::SessionState::Connected) => { ok = true; break; }
            Ok(ssh::SessionState::Failed(e)) => anyhow::bail!("连接失败: {e}"),
            _ => continue,
        }
    }
    anyhow::ensure!(ok, "30 秒内未连接成功");
    println!("[连接] {} ({}@{}:{})", profile.name, profile.username, profile.host, profile.port);

    let mut collector = monitor::MonitorCollector::new(60);
    rt.block_on(collector.collect_listeners(&session));
    std::thread::sleep(Duration::from_secs(4));
    rt.block_on(collector.collect_listeners(&session));
    rt.block_on(collector.collect_processes(&session));

    let rows = &collector.history.listeners;
    println!("\n{:<7} {:<16} {:<16} {:<7} {:<6} {:<7} {:<10} {:<10}",
        "PID", "名称", "监听IP", "端口", "IP数", "连接数", "上传", "下载");
    for r in rows {
        println!("{:<7} {:<16} {:<16} {:<7} {:<6} {:<7} {:<10} {:<10}",
            r.pid, r.name, r.listen_ip, r.port, r.peer_ips, r.connections,
            if r.tx_rate < 1.0 { "0".into() } else { sftp::human_size(r.tx_rate as u64) },
            if r.rx_rate < 1.0 { "0".into() } else { sftp::human_size(r.rx_rate as u64) });
    }
    println!("\n共 {} 行监听", rows.len());
    println!("进程列表 {} 个，前 5 个名称: {:?}",
        collector.history.processes.len(),
        collector.history.processes.iter().take(5).map(|p| (p.pid, &p.name)).collect::<Vec<_>>());
    session.send(ssh::SessionCmd::Disconnect);
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// CLI 进程详情诊断：连接后直接调用与 GUI 同一个 collect_process_detail。
fn dump_proc_cli(target: &str, pid: u32) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    anyhow::ensure!(pid > 0, "用法: --dump-proc <连接名或host> <pid>");

    let config_dir = dirs::config_dir().unwrap_or_else(|| std::path::PathBuf::from(".")).join("finalshell-rs");
    let store = config::ConfigStore::load(config_dir.clone());
    let vault = config::Vault::open(&config_dir)?;
    let profile = store.connections.iter().find(|c| c.name == target)
        .or_else(|| store.connections.iter().find(|c| c.name.contains(target)))
        .or_else(|| store.connections.iter().find(|c| c.host == target))
        .cloned()
        .with_context(|| format!("未找到连接: {target}"))?;

    let password = vault.decrypt_opt(&profile.password_enc);
    let passphrase = vault.decrypt_opt(&profile.key_passphrase_enc);
    let known = store.known_hosts.get(&format!("{}:{}", profile.host, profile.port)).cloned();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let session = Arc::new(ssh::spawn_session(profile.clone(), password, passphrase, known));
    let (state_tx, state_rx) = std::sync::mpsc::channel::<ssh::SessionState>();
    let sess = session.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = sess.event_rx.recv() {
            match ev {
                ssh::SessionEvent::State(s) => { let _ = state_tx.send(s); }
                ssh::SessionEvent::HostKeyVerify { reply, .. } => { let _ = reply.send(true); }
                ssh::SessionEvent::Closed => break,
                _ => {}
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ok = false;
    while Instant::now() < deadline {
        match state_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(ssh::SessionState::Connected) => { ok = true; break; }
            Ok(ssh::SessionState::Failed(e)) => anyhow::bail!("连接失败: {e}"),
            _ => continue,
        }
    }
    anyhow::ensure!(ok, "30 秒内未连接成功");

    let mut c = monitor::MonitorCollector::new(8);
    rt.block_on(c.collect(&session));
    let is_win = c.os_kind() == Some(monitor::OsKind::Windows);
    println!("[连接] {} | OS 类别: {:?}", profile.name, c.os_kind());
    let text = rt.block_on(monitor::collect_process_detail(&session, pid, is_win))?;
    println!("\n{text}");
    session.send(ssh::SessionCmd::Disconnect);
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// CLI 监控诊断：连接 → 探测 OS → 两次采样 → 打印指标与进程/磁盘/监听表。
fn dump_monitor_cli(target: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let config_dir = dirs::config_dir().unwrap_or_else(|| std::path::PathBuf::from(".")).join("finalshell-rs");
    let store = config::ConfigStore::load(config_dir.clone());
    let vault = config::Vault::open(&config_dir)?;
    let profile = store.connections.iter().find(|c| c.name == target)
        .or_else(|| store.connections.iter().find(|c| c.name.contains(target)))
        .or_else(|| store.connections.iter().find(|c| c.host == target))
        .cloned()
        .with_context(|| format!("未找到连接: {target}"))?;

    let password = vault.decrypt_opt(&profile.password_enc);
    let passphrase = vault.decrypt_opt(&profile.key_passphrase_enc);
    let known = store.known_hosts.get(&format!("{}:{}", profile.host, profile.port)).cloned();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let session = Arc::new(ssh::spawn_session(profile.clone(), password, passphrase, known));
    let (state_tx, state_rx) = std::sync::mpsc::channel::<ssh::SessionState>();
    let sess = session.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = sess.event_rx.recv() {
            match ev {
                ssh::SessionEvent::State(s) => { let _ = state_tx.send(s); }
                ssh::SessionEvent::HostKeyVerify { reply, .. } => { let _ = reply.send(true); }
                ssh::SessionEvent::Closed => break,
                _ => {}
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ok = false;
    while Instant::now() < deadline {
        match state_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(ssh::SessionState::Connected) => { ok = true; break; }
            Ok(ssh::SessionState::Failed(e)) => anyhow::bail!("连接失败: {e}"),
            _ => continue,
        }
    }
    anyhow::ensure!(ok, "30 秒内未连接成功");
    println!("[连接] {} ({}@{}:{})", profile.name, profile.username, profile.host, profile.port);

    let mut c = monitor::MonitorCollector::new(60);
    let t0 = Instant::now();
    let ok1 = rt.block_on(c.collect(&session));
    println!("[采样1] {} 耗时 {:?}", if ok1 { "OK" } else { "FAIL" }, t0.elapsed());
    println!("  OS 类别: {:?}", c.os_kind());
    if let Some(e) = &c.history.last_error {
        println!("  错误: {e}");
    }
    std::thread::sleep(Duration::from_secs(3));
    let t1 = Instant::now();
    let ok2 = rt.block_on(c.collect(&session));
    println!("[采样2] {} 耗时 {:?}", if ok2 { "OK" } else { "FAIL" }, t1.elapsed());

    rt.block_on(c.collect_processes(&session));
    rt.block_on(c.collect_disks(&session));
    rt.block_on(c.collect_listeners(&session));

    let h = &c.history;
    println!("\n── 静态信息 ──");
    println!("  主机: {}", h.hostname);
    println!("  系统: {}", h.os);
    println!("  内核: {}", h.kernel);
    println!("  CPU : {} ({} 核)", h.cpu_model, h.cpu_cores_count);

    match h.latest() {
        Some(s) => {
            println!("\n── 最新采样 ──");
            println!("  CPU {:.1}% | 内存 {:.1}% ({}/{})",
                s.cpu, s.mem,
                sftp::human_size(s.mem_used), sftp::human_size(s.mem_total));
            println!("  网络 ↓{}/s ↑{}/s", sftp::human_size(s.net_rx as u64), sftp::human_size(s.net_tx as u64));
            println!("  磁盘 读{}/s 写{}/s", sftp::human_size(s.disk_read as u64), sftp::human_size(s.disk_write as u64));
            println!("  负载 {:.2}/{:.2}/{:.2} | 进程 {} | TCP {} | 运行 {:.1} 天",
                s.load1, s.load5, s.load15, s.proc_count, s.tcp_count, s.uptime / 86400.0);
        }
        None => println!("\n无采样数据"),
    }

    println!("\n── 网卡 ({}) ──", h.interfaces.len());
    for i in &h.interfaces {
        println!("  {:<40} {} ↓{}/s ↑{}/s 累计 ↓{} ↑{}",
            i.name.chars().take(40).collect::<String>(), i.addr,
            sftp::human_size(i.rx_rate as u64), sftp::human_size(i.tx_rate as u64),
            sftp::human_size(i.rx_total), sftp::human_size(i.tx_total));
    }

    println!("\n── 磁盘 ({}) ──", h.disks.len());
    for d in &h.disks {
        println!("  {:<6} {:<8} 总 {} 已用 {} ({:.1}%) 可用 {}",
            d.mount, d.filesystem, sftp::human_size(d.total),
            sftp::human_size(d.used), d.percent, sftp::human_size(d.avail));
    }

    println!("\n── 进程 ({}) 前 10 ──", h.processes.len());
    for p in h.processes.iter().take(10) {
        println!("  {:>6} {:<22} CPU {:>5.1}% MEM {:>5.1}% {}",
            p.pid, p.name.chars().take(22).collect::<String>(), p.cpu, p.mem, sftp::human_size(p.rss));
    }

    println!("\n── 监听 ({}) 前 12 ──", h.listeners.len());
    println!("  {:<7} {:<18} {:<16} {:<6} {:<5} {:<5}", "PID", "名称", "监听IP", "端口", "IP数", "连接");
    for r in h.listeners.iter().take(12) {
        println!("  {:<7} {:<18} {:<16} {:<6} {:<5} {:<5}",
            r.pid, r.name.chars().take(18).collect::<String>(), r.listen_ip,
            if r.port > 0 { r.port.to_string() } else { "-".into() },
            r.peer_ips, r.connections);
    }

    session.send(ssh::SessionCmd::Disconnect);
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// CLI 真实连接端到端测试：SSH 认证 → shell → exec → SFTP 读写 → 监控采集。
/// exec_cmd 非空时只执行该命令并打印原始 stdout/stderr/exit_code（诊断用）。
fn test_connection_cli(target: &str, exec_cmd: Option<&str>) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let config_dir = dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("finalshell-rs");
    let store = config::ConfigStore::load(config_dir.clone());
    let vault = config::Vault::open(&config_dir)?;

    // 选择连接：按名称精确/包含匹配，或 host[:port]
    let profile = store.connections.iter().find(|c| c.name == target)
        .or_else(|| store.connections.iter().find(|c| c.name.contains(target)))
        .or_else(|| {
            let (h, p) = match target.rsplit_once(':') {
                Some((h, p)) => (h, p.parse::<u16>().ok()),
                None => (target, None),
            };
            store.connections.iter().find(|c| c.host == h && p.map(|p| c.port == p).unwrap_or(true))
        })
        .cloned()
        .with_context(|| format!("未找到连接: {target}（共 {} 个）", store.connections.len()))?;

    println!("[连接] {} -> {}@{}:{}", profile.name, profile.username, profile.host, profile.port);
    let password = vault.decrypt_opt(&profile.password_enc);
    let passphrase = vault.decrypt_opt(&profile.key_passphrase_enc);
    let known_key = format!("{}:{}", profile.host, profile.port);
    let known = store.known_hosts.get(&known_key).cloned();

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let session = Arc::new(ssh::spawn_session(profile.clone(), password, passphrase, known));

    // 事件泵：后台线程持续接收，自动接受主机密钥（TOFU），记录输出
    let (out_tx, out_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let (sftp_tx, sftp_rx) = std::sync::mpsc::channel::<Arc<russh_sftp::client::SftpSession>>();
    let (state_tx, state_rx) = std::sync::mpsc::channel::<ssh::SessionState>();
    let (hk_tx, hk_rx) = std::sync::mpsc::channel::<(String, String, String, String)>();
    let sess_for_pump = session.clone();
    let pump = std::thread::spawn(move || {
        while let Ok(ev) = sess_for_pump.event_rx.recv() {
            match ev {
                ssh::SessionEvent::Output(d) => { let _ = out_tx.send(d); }
                ssh::SessionEvent::SftpReady(s) => { let _ = sftp_tx.send(s); }
                ssh::SessionEvent::State(s) => { let _ = state_tx.send(s); }
                ssh::SessionEvent::HostKeyVerify { info, reply, .. } => {
                    println!("[主机密钥] {} {} (自动接受)", info.key_type, info.fingerprint);
                    let _ = reply.send(true);
                }
                ssh::SessionEvent::HostKeyAccepted { host, key_type, key_blob, fingerprint } => {
                    let _ = hk_tx.send((host, key_type, key_blob, fingerprint));
                }
                ssh::SessionEvent::AuthPrompt(p) => {
                    eprintln!("[认证提示] {:?}: {}", p.kind, p.message);
                    if let Some(reply) = p.reply { let _ = reply.send(ssh::AuthResponse::Cancel); }
                }
                ssh::SessionEvent::Closed => break,
                _ => {}
            }
        }
    });

    // 1. 等待连接成功
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut connected = false;
    while Instant::now() < deadline {
        match state_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(ssh::SessionState::Connected) => { connected = true; break; }
            Ok(ssh::SessionState::Failed(e)) => anyhow::bail!("连接失败: {e}"),
            Ok(_) => continue,
            Err(_) => continue,
        }
    }
    anyhow::ensure!(connected, "30 秒内未连接成功");
    println!("[OK] SSH 认证成功，已连接");

    // 诊断模式：只执行指定命令，打印原始结果
    if let Some(cmd) = exec_cmd {
        let outcome = rt.block_on(session.exec_async(cmd, 20))?;
        println!("=== exit_code: {:?}", outcome.exit_code);
        println!("=== stdout ({} bytes):", outcome.stdout.len());
        print!("{}", outcome.stdout);
        println!("=== stderr ({} bytes):", outcome.stderr.len());
        print!("{}", outcome.stderr);
        session.send(ssh::SessionCmd::Disconnect);
        std::thread::sleep(Duration::from_millis(300));
        return Ok(());
    }

    // 保存新主机密钥
    if let Ok((host, key_type, key_blob, fingerprint)) = hk_rx.try_recv() {
        let mut store2 = config::ConfigStore::load(config_dir.clone());
        store2.known_hosts.insert(host, config::KnownHost {
            key_type, key_blob, fingerprint,
            added_at: chrono::Local::now().to_rfc3339(),
        });
        store2.save_known_hosts().ok();
        println!("[OK] 主机密钥已保存到 known_hosts");
    }

    // 2. shell 输出 + 输入回显
    std::thread::sleep(Duration::from_millis(800));
    session.send(ssh::SessionCmd::Input(b"echo RS_SHELL_TEST_$((6*7))\r".into()));
    let shell_deadline = Instant::now() + Duration::from_secs(10);
    let mut shell_buf = Vec::new();
    let mut shell_ok = false;
    while Instant::now() < shell_deadline {
        match out_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(d) => {
                shell_buf.extend_from_slice(&d);
                if String::from_utf8_lossy(&shell_buf).contains("RS_SHELL_TEST_42") { shell_ok = true; break; }
            }
            Err(_) => continue,
        }
    }
    anyhow::ensure!(shell_ok, "shell 输入/输出验证失败，收到: {}", String::from_utf8_lossy(&shell_buf));
    println!("[OK] 终端 shell 输入/输出正常（echo 计算结果 42 已回显）");

    // 3. exec 命令
    let outcome = rt.block_on(session.exec_async("uname -a && hostname && whoami", 15))?;
    anyhow::ensure!(outcome.exit_code == Some(0), "exec 退出码异常: {:?} stderr={}", outcome.exit_code, outcome.stderr);
    println!("[OK] exec 命令执行成功:");
    for line in outcome.stdout.lines().take(4) { println!("     {line}"); }

    // 4. SFTP：列目录 + 上传/下载/删除往返
    session.send(ssh::SessionCmd::OpenSftp);
    let sftp = sftp_rx.recv_timeout(Duration::from_secs(20)).context("SFTP 子系统 20 秒内未就绪")?;
    println!("[OK] SFTP 子系统已打开");
    let home = rt.block_on(sftp::remote_home(&sftp));
    let entries = rt.block_on(sftp::list_remote(&sftp, &home, true))?;
    println!("[OK] SFTP 列目录 {home}: {} 个条目", entries.len());
    for e in entries.iter().take(5) {
        println!("     {} {} {}", if e.is_dir { "d" } else { "-" }, e.size_human(), e.name);
    }

    // 传输往返测试
    let test_content = format!("FinalShell-RS transfer test {}\n", chrono::Local::now().to_rfc3339());
    let remote_test = format!("{}/.rs_transfer_test.txt", home.trim_end_matches('/'));
    rt.block_on(sftp::write_remote_file(&sftp, &remote_test, test_content.as_bytes()))?;
    let readback = rt.block_on(sftp::read_remote_file(&sftp, &remote_test, 1024))?;
    anyhow::ensure!(readback == test_content.as_bytes(), "SFTP 读写内容不一致");
    rt.block_on(sftp::remove_remote(&sftp, &remote_test, false))?;
    println!("[OK] SFTP 上传→下载→校验→删除 往返测试通过");

    // 5. 监控采集（两次采样计算 CPU 差分）
    let session_arc = session.clone();
    let mut collector = monitor::MonitorCollector::new(120);
    let ok1 = rt.block_on(collector.collect(&session_arc));
    std::thread::sleep(Duration::from_secs(2));
    let ok2 = rt.block_on(collector.collect(&session_arc));
    rt.block_on(collector.collect_processes(&session_arc));
    rt.block_on(collector.collect_disks(&session_arc));
    anyhow::ensure!(ok1 && ok2, "监控采集失败: {:?}", collector.history.last_error);
    let h = &collector.history;
    println!("[OK] 监控采集成功:");
    println!("     主机: {} | 系统: {} | 内核: {}", h.hostname, h.os, h.kernel);
    println!("     CPU: {} 核 {:.1}% | 内存: {:.1}% ({}/{})",
        h.cpu_cores_count,
        h.latest().map(|s| s.cpu).unwrap_or(0.0),
        h.latest().map(|s| s.mem).unwrap_or(0.0),
        sftp::human_size(h.latest().map(|s| s.mem_used).unwrap_or(0)),
        sftp::human_size(h.latest().map(|s| s.mem_total).unwrap_or(0)));
    if let Some(s) = h.latest() {
        println!("     负载: {:.2}/{:.2}/{:.2} | 进程: {} | TCP: {} | 运行: {:.0} 天",
            s.load1, s.load5, s.load15, s.proc_count, s.tcp_count, s.uptime / 86400.0);
        println!("     网络: ↓{}/s ↑{}/s | 磁盘IO: 读{}/s 写{}/s",
            sftp::human_size(s.net_rx as u64), sftp::human_size(s.net_tx as u64),
            sftp::human_size(s.disk_read as u64), sftp::human_size(s.disk_write as u64));
    }
    println!("     进程列表: {} 个 | 磁盘分区: {} 个", h.processes.len(), h.disks.len());
    for p in h.processes.iter().take(3) {
        println!("     PID {} {} CPU {:.1}% MEM {:.1}% {}", p.pid, p.user, p.cpu, p.mem, p.command.chars().take(40).collect::<String>());
    }

    // 6. 断开
    session.send(ssh::SessionCmd::Disconnect);
    std::thread::sleep(Duration::from_millis(500));
    println!("[OK] 已断开连接");
    println!("\n=== 全部测试通过：{} ===", profile.name);
    drop(pump);
    Ok(())
}

/// CLI 导入 FinalShell 连接：解密密码 → Vault 加密 → 合并写入 connections.json。
fn import_finalshell_cli(conn_dir: &str) -> anyhow::Result<usize> {
    let config_dir = dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("finalshell-rs");
    std::fs::create_dir_all(&config_dir)?;
    let mut store = config::ConfigStore::load(config_dir.clone());
    let vault = config::Vault::open(&config_dir)?;

    let imported = config::finalshell_import::import_from_finalshell(std::path::Path::new(conn_dir), &vault)?;
    let mut added = 0;
    let mut updated = 0;
    for c in imported {
        if let Some(existing) = store.find_mut(&c.id) {
            *existing = c;
            updated += 1;
        } else {
            store.connections.push(c);
            added += 1;
        }
    }
    store.save_connections()?;
    println!("配置目录: {}", config_dir.display());
    println!("新增 {added} 个，更新 {updated} 个，当前共 {} 个连接", store.connections.len());
    Ok(added + updated)
}
