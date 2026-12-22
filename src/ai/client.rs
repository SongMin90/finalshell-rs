//! OpenAI 兼容 Chat Completions 客户端（SSE 流式解析）。

use super::types::{AiConfig, AiEvent, ToolCall};
use anyhow::{Context, bail};
use crossbeam_channel::Sender;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 默认工具定义（OpenAI function calling 格式）
pub fn tool_definitions() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "ssh_exec",
                "description": "在当前 SSH 会话连接的远程服务器上执行一条 shell 命令，返回退出码、stdout 和 stderr。适合查看状态、查询日志、管理服务等。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "要执行的 shell 命令（非交互式）"
                        },
                        "timeout_secs": {
                            "type": "integer",
                            "description": "命令超时秒数，默认 30，最大 300"
                        }
                    },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_remote_file",
                "description": "通过 SFTP 读取远程服务器上的文本文件内容。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "远程文件的绝对路径"
                        },
                        "max_bytes": {
                            "type": "integer",
                            "description": "最多读取的字节数，默认 262144，最大 1048576"
                        }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "write_remote_file",
                "description": "通过 SFTP 覆盖写入远程服务器上的文件（不存在则创建）。修改关键配置前请先备份并确认。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "远程文件的绝对路径"
                        },
                        "content": {
                            "type": "string",
                            "description": "要写入的完整文本内容"
                        }
                    },
                    "required": ["path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_remote_dir",
                "description": "通过 SFTP 列出远程目录下的文件与子目录（含权限和大小）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "远程目录路径，默认当前用户 home 目录"
                        }
                    }
                }
            }
        }
    ])
}

/// 规范化 chat/completions 地址：
/// - 已以 /chat/completions 结尾则原样使用
/// - 只有主机部分时补 /v1/chat/completions
/// - 已有路径（如 .../v1 或 .../compatible-mode/v1）时补 /chat/completions
pub fn chat_completions_url(base: &str) -> String {
    let mut url = base.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        url = "https://api.openai.com/v1".into();
    }
    if url.ends_with("/chat/completions") {
        return url;
    }
    // 判断 host 后面是否已有路径
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url.as_str());
    let has_path = after_scheme
        .split_once('/')
        .map(|(_, p)| !p.trim().is_empty())
        .unwrap_or(false);
    if has_path {
        format!("{url}/chat/completions")
    } else {
        format!("{url}/v1/chat/completions")
    }
}

#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
}

#[derive(Default)]
struct StreamAccum {
    content: String,
    reasoning: String,
    tool_calls: Vec<ToolCall>,
    finish_reason: Option<String>,
    saw_any: bool,
    parse_errors: usize,
}

impl StreamAccum {
    fn apply_value(&mut self, v: &Value, tx: &Sender<AiEvent>) -> anyhow::Result<()> {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| err.to_string());
            bail!("API 返回错误: {msg}");
        }
        if let Some(err) = v.get("error_msg").and_then(|m| m.as_str()) {
            bail!("API 返回错误: {err}");
        }
        let Some(choices) = v.get("choices").and_then(|c| c.as_array()) else {
            return Ok(());
        };
        let Some(choice) = choices.first() else {
            return Ok(());
        };
        if let Some(fr) = choice.get("finish_reason").and_then(|x| x.as_str()) {
            self.finish_reason = Some(fr.to_string());
        }
        let delta = choice.get("delta").or_else(|| choice.get("message"));
        let Some(delta) = delta else {
            return Ok(());
        };
        self.saw_any = true;

        if let Some(content) = delta.get("content").and_then(|x| x.as_str()) {
            if !content.is_empty() {
                self.content.push_str(content);
                let _ = tx.send(AiEvent::ContentDelta(content.to_string()));
            }
        }
        if let Some(reasoning) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(|x| x.as_str())
        {
            if !reasoning.is_empty() {
                self.reasoning.push_str(reasoning);
                let _ = tx.send(AiEvent::ReasoningDelta(reasoning.to_string()));
            }
        }
        if let Some(tcs) = delta.get("tool_calls").and_then(|x| x.as_array()) {
            for (pos, tc) in tcs.iter().enumerate() {
                let index = tc
                    .get("index")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(pos as u64) as usize;
                while self.tool_calls.len() <= index {
                    self.tool_calls.push(ToolCall {
                        id: String::new(),
                        name: String::new(),
                        arguments: String::new(),
                    });
                }
                let id = tc.get("id").and_then(|x| x.as_str()).unwrap_or("");
                let mut name = "";
                let mut args_delta = "";
                if let Some(f) = tc.get("function") {
                    if let Some(n) = f.get("name").and_then(|x| x.as_str()) {
                        name = n;
                    }
                    if let Some(a) = f.get("arguments").and_then(|x| x.as_str()) {
                        args_delta = a;
                    }
                }
                let slot = &mut self.tool_calls[index];
                if !id.is_empty() && slot.id.is_empty() {
                    slot.id = id.to_string();
                }
                if !name.is_empty() {
                    if slot.name.is_empty() {
                        slot.name = name.to_string();
                    } else if slot.name != name && !slot.name.ends_with(name) {
                        slot.name.push_str(name);
                    }
                }
                if !args_delta.is_empty() {
                    slot.arguments.push_str(args_delta);
                }
                if !id.is_empty() || !name.is_empty() || !args_delta.is_empty() {
                    let _ = tx.send(AiEvent::ToolCallDelta {
                        index,
                        id: slot.id.clone(),
                        name: slot.name.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    fn finalize(mut self) -> AssistantTurn {
        // 某些代理不返回 tool_call id，补一个稳定 id 以便配对
        for tc in &mut self.tool_calls {
            if tc.id.trim().is_empty() {
                tc.id = format!("call_{}", uuid::Uuid::new_v4().simple());
            }
        }
        AssistantTurn {
            content: self.content,
            reasoning: self.reasoning,
            tool_calls: self.tool_calls,
            finish_reason: self.finish_reason,
        }
    }
}

fn handle_data(
    data: &str,
    acc: &mut StreamAccum,
    tx: &Sender<AiEvent>,
) -> anyhow::Result<()> {
    let data = data.trim();
    if data.is_empty() {
        return Ok(());
    }
    match serde_json::from_str::<Value>(data) {
        Ok(v) => acc.apply_value(&v, tx),
        Err(e) => {
            acc.parse_errors += 1;
            log::warn!("忽略无法解析的 SSE 数据: {e}: {}", truncate_for_log(data, 200));
            Ok(())
        }
    }
}

fn flush_data_buf(
    data_buf: &mut String,
    acc: &mut StreamAccum,
    tx: &Sender<AiEvent>,
) -> anyhow::Result<()> {
    let data = std::mem::take(data_buf);
    if !data.trim().is_empty() {
        handle_data(&data, acc, tx)?;
    }
    Ok(())
}

/// 处理一行 SSE，返回是否已收到 [DONE]
fn process_sse_line(
    line: &str,
    data_buf: &mut String,
    acc: &mut StreamAccum,
    tx: &Sender<AiEvent>,
) -> anyhow::Result<bool> {
    let line = line.trim_end_matches('\r');
    if line.is_empty() {
        flush_data_buf(data_buf, acc, tx)?;
        return Ok(false);
    }
    if line.starts_with(':') {
        return Ok(false);
    }
    if let Some(rest) = line.strip_prefix("data:") {
        let rest = rest.strip_prefix(' ').unwrap_or(rest).trim();
        if rest == "[DONE]" {
            flush_data_buf(data_buf, acc, tx)?;
            return Ok(true);
        }
        if data_buf.trim().is_empty() {
            // 主流 OpenAI 兼容接口每条 data 都是完整 JSON，直接解析可兼容无空行的实现
            if let Ok(v) = serde_json::from_str::<Value>(rest) {
                *data_buf = String::new();
                acc.apply_value(&v, tx)?;
            } else {
                data_buf.push_str(rest);
            }
        } else {
            data_buf.push('\n');
            data_buf.push_str(rest);
            if let Ok(v) = serde_json::from_str::<Value>(data_buf) {
                data_buf.clear();
                acc.apply_value(&v, tx)?;
            }
        }
    }
    // event:/id:/retry: 行忽略
    Ok(false)
}

/// 发起一次流式 Chat Completions 请求，边解析边通过 tx 推送增量
pub async fn stream_chat(
    client: &reqwest::Client,
    cfg: &AiConfig,
    api_messages: &[Value],
    tools: Option<&Value>,
    tx: &Sender<AiEvent>,
    cancel: &AtomicBool,
) -> anyhow::Result<AssistantTurn> {
    let url = chat_completions_url(&cfg.base_url);
    let mut body = json!({
        "model": cfg.model,
        "messages": api_messages,
        "stream": true,
        "temperature": cfg.temperature.clamp(0.0, 2.0),
        "max_tokens": cfg.max_tokens.max(1),
    });
    if cfg.top_p > 0.0 && cfg.top_p <= 1.0 {
        body["top_p"] = json!(cfg.top_p);
    }
    if cfg.enable_tools {
        if let Some(tools) = tools {
            body["tools"] = tools.clone();
            body["tool_choice"] = json!("auto");
        }
    }

    let mut req = client.post(&url).json(&body);
    if !cfg.api_key.trim().is_empty() {
        req = req.bearer_auth(cfg.api_key.trim());
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("请求 AI 接口失败: {url}"))?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        bail!(
            "AI 接口返回 {}: {}",
            status,
            truncate_for_log(text.trim(), 1200)
        );
    }

    let mut acc = StreamAccum::default();

    // 少数兼容接口忽略 stream 参数，直接返回普通 JSON
    if !content_type.contains("event-stream") && content_type.contains("json") {
        let text = resp
            .text()
            .await
            .context("读取 AI 响应失败")?;
        let v: Value = serde_json::from_str(&text).context("解析 AI 响应 JSON 失败")?;
        acc.apply_value(&v, tx)?;
        let turn = acc.finalize();
        if turn.content.trim().is_empty() && turn.tool_calls.is_empty() {
            bail!("模型未返回内容: {}", truncate_for_log(text.trim(), 500));
        }
        return Ok(turn);
    }

    let mut resp = resp;
    let mut line_buf: Vec<u8> = Vec::new();
    let mut data_buf = String::new();
    let mut done = false;
    let read_timeout = Duration::from_secs(cfg.timeout_secs.clamp(10, 600));

    while !done {
        if cancel.load(Ordering::SeqCst) {
            bail!("已取消");
        }
        let chunk = tokio::time::timeout(read_timeout, resp.chunk())
            .await
            .map_err(|_| anyhow::anyhow!("等待 AI 响应超时（{} 秒无数据）", read_timeout.as_secs()))?
            .context("读取 AI 流式响应失败")?;
        let Some(bytes) = chunk else { break };
        for &b in bytes.iter() {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&line_buf).into_owned();
                line_buf.clear();
                if process_sse_line(&line, &mut data_buf, &mut acc, tx)? {
                    done = true;
                    break;
                }
            } else {
                line_buf.push(b);
            }
        }
    }
    if !done {
        if !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf).into_owned();
            process_sse_line(&line, &mut data_buf, &mut acc, tx)?;
        }
        flush_data_buf(&mut data_buf, &mut acc, tx)?;
    }

    let turn = acc.finalize();
    if turn.content.trim().is_empty() && turn.tool_calls.is_empty() {
        bail!("模型未返回内容（请检查模型名、API 地址或接口是否兼容 OpenAI SSE 格式）");
    }
    Ok(turn)
}

fn truncate_for_log(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i >= max_chars {
            out.push_str("…");
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_normalization() {
        assert_eq!(
            chat_completions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.openai.com"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.deepseek.com/v1/"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://127.0.0.1:11434/v1/chat/completions"),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
    }

    #[test]
    fn stream_accumulates_content_and_tool_calls() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut acc = StreamAccum::default();
        let v1: Value = serde_json::from_str(
            r#"{"choices":[{"delta":{"content":"你好","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"ssh_exec","arguments":"{\"command\":"}}]}}]}"#,
        )
        .unwrap();
        let v2: Value = serde_json::from_str(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"uname -a\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        )
        .unwrap();
        acc.apply_value(&v1, &tx).unwrap();
        acc.apply_value(&v2, &tx).unwrap();
        let turn = acc.finalize();
        assert_eq!(turn.content, "你好");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call_1");
        assert_eq!(turn.tool_calls[0].name, "ssh_exec");
        assert_eq!(turn.tool_calls[0].arguments, r#"{"command":"uname -a"}"#);
        assert_eq!(turn.finish_reason.as_deref(), Some("tool_calls"));
        let mut events = 0;
        while rx.try_recv().is_ok() {
            events += 1;
        }
        assert!(events >= 3);
    }

    #[tokio::test]
    async fn stream_chat_reads_sse_over_http() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let mut req = Vec::new();
            let header_end;
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    panic!("连接提前关闭");
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            let headers = String::from_utf8_lossy(&req[..header_end]).to_string();
            let content_len = headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while req.len() < header_end + content_len {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cfg = AiConfig {
            base_url: format!("http://{addr}/v1"),
            api_key: "test-key".into(),
            model: "mock".into(),
            enable_tools: false,
            ..Default::default()
        };
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = AtomicBool::new(false);
        let msgs = vec![json!({"role": "user", "content": "hi"})];
        let turn = stream_chat(&client, &cfg, &msgs, None, &tx, &cancel)
            .await
            .unwrap();
        assert_eq!(turn.content, "Hello world");
        let mut delta = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AiEvent::ContentDelta(s) = ev {
                delta.push_str(&s);
            }
        }
        assert_eq!(delta, "Hello world");
        server.await.unwrap();
    }
}
