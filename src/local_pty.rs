//! 本地终端：Windows ConPTY / Unix PTY，复用终端渲染组件。

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 本地 PTY 会话句柄
pub struct LocalPty {
    pub output_rx: crossbeam_channel::Receiver<Vec<u8>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    child_killer: Arc<Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>>,
    pub shutdown: Arc<AtomicBool>,
    pub title: String,
    pub exited: Arc<AtomicBool>,
}

impl LocalPty {
    /// 启动一个本地 shell。shell_cmd 为空则用系统默认。
    pub fn spawn(shell_cmd: Option<&str>, cols: u16, rows: u16, cwd: Option<&str>) -> anyhow::Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let mut cmd = if let Some(shell) = shell_cmd {
            // 支持 "powershell -NoLogo" 这类带参数的命令
            let parts: Vec<&str> = shell.split_whitespace().collect();
            if parts.is_empty() {
                CommandBuilder::new_default_prog()
            } else {
                let mut c = CommandBuilder::new(parts[0]);
                for arg in &parts[1..] {
                    c.arg(arg);
                }
                c
            }
        } else {
            CommandBuilder::new_default_prog()
        };
        if let Some(dir) = cwd {
            cmd.cwd(dir);
        }
        // 让终端类型正确
        cmd.env("TERM", "xterm-256color");

        let child = pair.slave.spawn_command(cmd)?;
        let killer = child.clone_killer();
        drop(pair.slave);

        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let (out_tx, out_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));

        // 读取线程
        {
            let shutdown = shutdown.clone();
            let exited = exited.clone();
            let mut reader = reader;
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if out_tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                exited.store(true, Ordering::SeqCst);
            });
        }

        // 子进程退出检测线程
        {
            let exited = exited.clone();
            let shutdown = shutdown.clone();
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
                exited.store(true, Ordering::SeqCst);
                let _ = shutdown;
            });
        }

        let title = shell_cmd.unwrap_or("本地终端").to_string();

        Ok(Self {
            output_rx: out_rx,
            writer: Arc::new(Mutex::new(writer)),
            master: Arc::new(Mutex::new(pair.master)),
            child_killer: Arc::new(Mutex::new(killer)),
            shutdown,
            title,
            exited,
        })
    }

    pub fn write(&self, data: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(data);
            let _ = w.flush();
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Ok(m) = self.master.lock() {
            let _ = m.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
    }

    pub fn kill(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Ok(mut k) = self.child_killer.lock() {
            let _ = k.kill();
        }
    }

    pub fn is_exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }
}

impl Drop for LocalPty {
    fn drop(&mut self) {
        self.kill();
    }
}

/// 检测可用的 shell 列表
pub fn available_shells() -> Vec<(&'static str, &'static str)> {
    let mut shells = Vec::new();
    #[cfg(windows)]
    {
        shells.push(("PowerShell", "powershell.exe -NoLogo"));
        shells.push(("CMD", "cmd.exe"));
        if std::path::Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe").exists() {
            shells.push(("PowerShell 7", r"C:\Program Files\PowerShell\7\pwsh.exe -NoLogo"));
        }
        if std::path::Path::new(r"C:\Program Files\Git\bin\bash.exe").exists() {
            shells.push(("Git Bash", r"C:\Program Files\Git\bin\bash.exe -i -l"));
        }
        // WSL
        if std::process::Command::new("wsl.exe").arg("--status").output().map(|o| o.status.success()).unwrap_or(false) {
            shells.push(("WSL", "wsl.exe"));
        }
    }
    #[cfg(unix)]
    {
        shells.push(("Bash", "bash"));
        if std::path::Path::new("/bin/zsh").exists() {
            shells.push(("Zsh", "zsh"));
        }
        if std::path::Path::new("/bin/sh").exists() {
            shells.push(("Sh", "sh"));
        }
    }
    shells
}
