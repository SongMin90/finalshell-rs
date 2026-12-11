//! 代理连接：SOCKS5 / HTTP CONNECT，返回 tokio TcpStream。

use crate::config::{ProxyConfig, ProxyKind};
use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub async fn connect_tcp(
    host: &str,
    port: u16,
    proxy: &ProxyConfig,
    timeout: std::time::Duration,
) -> Result<TcpStream> {
    match proxy.kind {
        ProxyKind::None => {
            let stream = tokio::time::timeout(timeout, TcpStream::connect((host, port)))
                .await
                .context("连接超时")?
                .with_context(|| format!("无法连接 {host}:{port}"))?;
            stream.set_nodelay(true).ok();
            Ok(stream)
        }
        ProxyKind::Socks5 => socks5_connect(host, port, proxy, timeout).await,
        ProxyKind::HttpConnect => http_connect(host, port, proxy, timeout).await,
    }
}

async fn socks5_connect(
    host: &str,
    port: u16,
    proxy: &ProxyConfig,
    timeout: std::time::Duration,
) -> Result<TcpStream> {
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect((proxy.host.as_str(), proxy.port)))
        .await
        .context("SOCKS5 代理连接超时")?
        .context("无法连接 SOCKS5 代理")?;

    // 握手：支持无认证(0x00)与用户名密码(0x02)
    let has_auth = !proxy.username.is_empty();
    let methods: &[u8] = if has_auth { &[0x00, 0x02] } else { &[0x00] };
    let mut greeting = vec![0x05, methods.len() as u8];
    greeting.extend_from_slice(methods);
    stream.write_all(&greeting).await?;
    let mut resp = [0u8; 2];
    stream.read_exact(&mut resp).await?;
    if resp[0] != 0x05 {
        bail!("SOCKS5 代理响应非法");
    }
    if resp[1] == 0x02 {
        // 用户名密码认证
        let password = proxy.password_enc.clone().unwrap_or_default();
        let mut auth = vec![0x01];
        auth.push(proxy.username.len() as u8);
        auth.extend_from_slice(proxy.username.as_bytes());
        auth.push(password.len() as u8);
        auth.extend_from_slice(password.as_bytes());
        stream.write_all(&auth).await?;
        let mut ar = [0u8; 2];
        stream.read_exact(&mut ar).await?;
        if ar[1] != 0x00 {
            bail!("SOCKS5 代理认证失败");
        }
    } else if resp[1] != 0x00 {
        bail!("SOCKS5 代理不支持的认证方式: {}", resp[1]);
    }

    // CONNECT 请求（域名方式）
    let mut req = vec![0x05, 0x01, 0x00, 0x03];
    req.push(host.len() as u8);
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&req).await?;
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).await?;
    if head[1] != 0x00 {
        bail!("SOCKS5 CONNECT 失败: code {}", head[1]);
    }
    // 跳过绑定地址
    match head[3] {
        0x01 => {
            let mut b = [0u8; 4 + 2];
            stream.read_exact(&mut b).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut b = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut b).await?;
        }
        0x04 => {
            let mut b = [0u8; 16 + 2];
            stream.read_exact(&mut b).await?;
        }
        _ => bail!("SOCKS5 未知地址类型"),
    }
    stream.set_nodelay(true).ok();
    Ok(stream)
}

async fn http_connect(
    host: &str,
    port: u16,
    proxy: &ProxyConfig,
    timeout: std::time::Duration,
) -> Result<TcpStream> {
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect((proxy.host.as_str(), proxy.port)))
        .await
        .context("HTTP 代理连接超时")?
        .context("无法连接 HTTP 代理")?;

    let mut req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
    if !proxy.username.is_empty() {
        use base64::Engine;
        let password = proxy.password_enc.clone().unwrap_or_default();
        let cred = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", proxy.username, password));
        req.push_str(&format!("Proxy-Authorization: Basic {cred}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;

    // 读取响应头
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).await?;
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if buf.len() > 8192 {
            bail!("HTTP 代理响应过大");
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let status_line = text.lines().next().unwrap_or("");
    if !status_line.contains("200") {
        bail!("HTTP CONNECT 失败: {status_line}");
    }
    stream.set_nodelay(true).ok();
    Ok(stream)
}
