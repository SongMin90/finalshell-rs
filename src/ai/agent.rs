//! AI Agent：多轮工具调用循环（SSE 对话 + 远程执行/文件操作）。

use super::client::{stream_chat, tool_definitions};
use super::types::{AiConfig, AiEvent, ChatMessage};
use crate::sftp::{self, SftpRef};
use crate::ssh::SessionHandle;
use anyhow::{Context, anyhow, bail};
use crossbeam_channel::Sender;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;

/// 启动一个完整的对话/工具调用任务；事件通过 tx 发回 UI
pub async fn run_agent(
    cfg: AiConfig,
    session: Arc<SessionHandle>,
    sftp: Option<SftpRef>,
    connection_info: String,
    history: Vec<ChatMessage>,
    tx: Sender<AiEvent>,
    cancel: Arc<AtomicBool>,
) {
    let result = run_agent_inner(&cfg, &session, &sftp, &connection_info, history, &tx, &cancel).await;
    match result {
        Ok(()) => {
            let _ = tx.send(AiEvent::Done);
        }
        Err(e) => {
            if !cancel.load(Ordering::SeqCst) {
                let _ = tx.send(AiEvent::Error(format!("{e:#}")));
            }
        }
    }
}

async fn run_agent_inner(
    cfg: &AiConfig,
    session: &Arc<SessionHandle>,
    sftp: &Option<SftpRef>,
    connection_info: &str,
    history: Vec<ChatMessage>,
    tx: &Sender<AiEvent>,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .context("初始化 HTTP 客户端失败")?;
    let tools = tool_definitions();
    let mut messages = history;
    let max_rounds = cfg.max_tool_rounds.max(1);

    for _round in 0..max_rounds {
        if cancel.load(Ordering::SeqCst) {
            bail!("已取消");
        }
        let _ = tx.send(AiEvent::RoundStart);
        let api_messages = build_api_messages(cfg, connection_info, &messages);
        let use_tools = if cfg.enable_tools { Some(&tools) } else { None };
        let turn = stream_chat(&client, cfg, &api_messages, use_tools, tx, cancel).await?;
        if let Some(fr) = &turn.finish_reason {
            log::debug!("AI finish_reason: {fr}");
        }

        let assistant_msg = ChatMessage::Assistant {
            content: turn.content,
            reasoning: turn.reasoning,
            tool_calls: turn.tool_calls.clone(),
        };
        let _ = tx.send(AiEvent::RoundMessage(assistant_msg.clone()));
        messages.push(assistant_msg);

        if turn.tool_calls.is_empty() || !cfg.enable_tools {
            return Ok(());
        }

        for tc in &turn.tool_calls {
            if cancel.load(Ordering::SeqCst) {
                bail!("已取消");
            }
            let need_confirm = cfg.confirm_tools && requires_confirm(&tc.name);
            if need_confirm {
                let (reply_tx, reply_rx) = oneshot::channel();
                let _ = tx.send(AiEvent::ConfirmTool {
                    tool_call_id: tc.id.clone(),
                    name: tc.name.clone(),
                    arguments: tc.arguments.clone(),
                    reply: reply_tx,
                });
                let allowed = tokio::time::timeout(Duration::from_secs(300), reply_rx)
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or(false);
                if !allowed {
                    let content = "用户拒绝执行该操作。".to_string();
                    let _ = tx.send(AiEvent::ToolResult {
                        tool_call_id: tc.id.clone(),
                        name: tc.name.clone(),
                        arguments: tc.arguments.clone(),
                        content: content.clone(),
                        success: false,
                    });
                    messages.push(ChatMessage::Tool {
                        tool_call_id: tc.id.clone(),
                        name: tc.name.clone(),
                        arguments: tc.arguments.clone(),
                        content,
                        success: false,
                    });
                    continue;
                }
            }
            let (content, success) = execute_tool(&tc.name, &tc.arguments, session, sftp).await;
            let _ = tx.send(AiEvent::ToolResult {
                tool_call_id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
                content: content.clone(),
                success,
            });
            messages.push(ChatMessage::Tool {
                tool_call_id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
                content,
                success,
            });
        }
    }

    bail!("已达到最大工具调用轮数（{max_rounds}），已停止")
}

fn requires_confirm(name: &str) -> bool {
    matches!(name, "ssh_exec" | "write_remote_file")
}

fn system_prompt(cfg: &AiConfig, connection_info: &str) -> String {
    let mut sys = cfg.system_prompt.trim().to_string();
    if sys.is_empty() {
        sys = "你是一名专业的服务器运维助手，请使用工具检查并操作用户当前连接的服务器，回答使用简洁的中文和 Markdown。".into();
    }
    sys.push_str(&format!(
        "\n\n当前 SSH 会话：{connection_info}。\n你可以通过工具在该服务器上执行命令、读写文件。执行命令后必须基于真实输出作答，不要编造结果。"
    ));
    sys
}

fn build_api_messages(cfg: &AiConfig, connection_info: &str, history: &[ChatMessage]) -> Vec<Value> {
    let mut out = vec![json!({
        "role": "system",
        "content": system_prompt(cfg, connection_info),
    })];
    let mut i = 0;
    while i < history.len() {
        match &history[i] {
            ChatMessage::User { content } => {
                out.push(json!({ "role": "user", "content": content }));
                i += 1;
            }
            ChatMessage::Assistant { content, tool_calls, .. } => {
                if tool_calls.is_empty() {
                    if !content.trim().is_empty() {
                        out.push(json!({ "role": "assistant", "content": content }));
                    }
                    i += 1;
                } else {
                    // 只保留工具调用与结果完整配对的记录，避免历史中被取消的半截调用导致 API 报错
                    let mut j = i + 1;
                    let mut complete = true;
                    for tc in tool_calls {
                        if j < history.len() {
                            if let ChatMessage::Tool { tool_call_id, .. } = &history[j] {
                                if tool_call_id == &tc.id {
                                    j += 1;
                                    continue;
                                }
                            }
                        }
                        complete = false;
                        break;
                    }
                    if complete {
                        let tcs: Vec<Value> = tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments,
                                    }
                                })
                            })
                            .collect();
                        let c = if content.trim().is_empty() {
                            Value::Null
                        } else {
                            json!(content)
                        };
                        out.push(json!({
                            "role": "assistant",
                            "content": c,
                            "tool_calls": tcs,
                        }));
                        for k in (i + 1)..j {
                            if let ChatMessage::Tool { tool_call_id, content, .. } = &history[k] {
                                out.push(json!({
                                    "role": "tool",
                                    "tool_call_id": tool_call_id,
                                    "content": content,
                                }));
                            }
                        }
                        i = j;
                    } else {
                        // 跳过不完整的 assistant tool_calls 及其后的零散 tool 消息
                        i += 1;
                        while i < history.len() && matches!(history[i], ChatMessage::Tool { .. }) {
                            i += 1;
                        }
                    }
                }
            }
            ChatMessage::Tool { .. } => {
                // 孤立的 tool 消息，跳过
                i += 1;
            }
        }
    }
    out
}

async fn execute_tool(
    name: &str,
    arguments: &str,
    session: &Arc<SessionHandle>,
    sftp: &Option<SftpRef>,
) -> (String, bool) {
    let parsed: anyhow::Result<Value> = if arguments.trim().is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_str(arguments).map_err(|e| anyhow!("参数不是合法 JSON: {e}"))
    };
    let args = match parsed {
        Ok(v) => v,
        Err(e) => return (format!("工具调用失败: {e}\n原始参数: {arguments}"), false),
    };

    match name {
        "ssh_exec" => {
            let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
                return ("缺少参数 command".into(), false);
            };
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(30)
                .clamp(1, 300);
            match session.exec_async(command, timeout_secs).await {
                Ok(out) => {
                    let mut text = String::new();
                    text.push_str(&format!(
                        "exit_code: {}\n",
                        out.exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "null".into())
                    ));
                    if !out.stdout.is_empty() {
                        text.push_str("stdout:\n");
                        text.push_str(&truncate_chars(&out.stdout, 200_000));
                        if !text.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                    if !out.stderr.is_empty() {
                        text.push_str("stderr:\n");
                        text.push_str(&truncate_chars(&out.stderr, 50_000));
                        if !text.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                    if out.stdout.is_empty() && out.stderr.is_empty() && out.exit_code.is_none() {
                        text.push_str("(无输出)\n");
                    }
                    (text, out.exit_code == Some(0))
                }
                Err(e) => (format!("执行失败: {e:#}"), false),
            }
        }
        "read_remote_file" => {
            let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                return ("缺少参数 path".into(), false);
            };
            let max_bytes = args
                .get("max_bytes")
                .and_then(|v| v.as_u64())
                .unwrap_or(262_144)
                .clamp(1024, 1_048_576);
            let Some(sftp) = sftp.as_ref() else {
                return ("SFTP 尚未就绪，无法读取文件".into(), false);
            };
            match sftp::read_remote_file(sftp, path, max_bytes).await {
                Ok(bytes) => {
                    let content = String::from_utf8_lossy(&bytes).into_owned();
                    (
                        format!("文件 {path} 内容（{} 字节）:\n{}", bytes.len(), content),
                        true,
                    )
                }
                Err(e) => (format!("读取文件失败: {e:#}"), false),
            }
        }
        "write_remote_file" => {
            let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                return ("缺少参数 path".into(), false);
            };
            let Some(content) = args.get("content").and_then(|v| v.as_str()) else {
                return ("缺少参数 content".into(), false);
            };
            let Some(sftp) = sftp.as_ref() else {
                return ("SFTP 尚未就绪，无法写入文件".into(), false);
            };
            match sftp::write_remote_file(sftp, path, content.as_bytes()).await {
                Ok(()) => (format!("已写入文件 {path}（{} 字节）", content.len()), true),
                Err(e) => (format!("写入文件失败: {e:#}"), false),
            }
        }
        "list_remote_dir" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|p| !p.trim().is_empty())
                .unwrap_or(".");
            let Some(sftp) = sftp.as_ref() else {
                return ("SFTP 尚未就绪，无法列出目录".into(), false);
            };
            match sftp::list_remote(sftp, path, false).await {
                Ok(entries) => {
                    let mut text = format!("目录 {path} 共 {} 项:\n", entries.len());
                    for (idx, e) in entries.iter().take(500).enumerate() {
                        let kind = if e.is_dir {
                            "d"
                        } else if e.is_symlink {
                            "l"
                        } else {
                            "-"
                        };
                        text.push_str(&format!(
                            "{:>3}. {} {} {:>10} {}{}\n",
                            idx + 1,
                            e.perm_string(),
                            kind,
                            e.size_human(),
                            e.name,
                            if e.is_dir { "/" } else { "" }
                        ));
                    }
                    if entries.len() > 500 {
                        text.push_str("...(条目过多，仅显示前 500 项)\n");
                    }
                    (text, true)
                }
                Err(e) => (format!("列目录失败: {e:#}"), false),
            }
        }
        other => (format!("未知工具: {other}"), false),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut it = s.chars();
    let mut out = String::new();
    let mut truncated = false;
    for _ in 0..max_chars {
        match it.next() {
            Some(c) => out.push(c),
            None => break,
        }
    }
    if it.next().is_some() {
        truncated = true;
    }
    if truncated {
        out.push_str("\n...(输出过长，已截断)");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::ToolCall;

    #[test]
    fn sanitize_incomplete_tool_history() {
        let cfg = AiConfig::default();
        let history = vec![
            ChatMessage::User { content: "hi".into() },
            ChatMessage::Assistant {
                content: String::new(),
                reasoning: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "ssh_exec".into(),
                    arguments: "{}".into(),
                }],
            },
            // 缺少对应的 Tool 结果
            ChatMessage::User { content: "算了".into() },
        ];
        let msgs = build_api_messages(&cfg, "root@127.0.0.1", &history);
        assert_eq!(msgs.len(), 3); // system + 两条 user
        assert_eq!(msgs[1]["content"], "hi");
        assert_eq!(msgs[2]["content"], "算了");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_executes_tool_and_continues_conversation() {
        use crate::ai::AiEvent;
        use crate::ssh::{ExecOutcome, SessionCmd, SessionHandle};
        use std::collections::HashMap;
        use std::sync::atomic::AtomicU64;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
            let mut buf = [0u8; 4096];
            let mut req = Vec::new();
            let header_end;
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "连接提前关闭");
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
            String::from_utf8_lossy(&req).to_string()
        }

        let server = tokio::spawn(async move {
            // 第一轮：返回工具调用
            let (mut s1, _) = listener.accept().await.unwrap();
            let _req1 = read_request(&mut s1).await;
            let body1 = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"先看看磁盘\\n\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"ssh_exec\",\"arguments\":\"{\\\"command\\\":\\\"df -h\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body1.len(),
                body1
            );
            s1.write_all(resp1.as_bytes()).await.unwrap();
            s1.shutdown().await.ok();

            // 第二轮：校验工具结果已回传，再返回最终回答
            let (mut s2, _) = listener.accept().await.unwrap();
            let req2 = read_request(&mut s2).await;
            assert!(req2.contains("mocked output for df -h"), "第二轮请求应包含工具输出");
            assert!(req2.contains("\"role\":\"tool\"") || req2.contains("\"role\": \"tool\""));
            let body2 = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"磁盘使用正常。\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body2.len(),
                body2
            );
            s2.write_all(resp2.as_bytes()).await.unwrap();
            s2.shutdown().await.ok();
        });

        // 构造一个假的 SessionHandle：exec 直接返回固定输出
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<SessionCmd>();
        let (_event_tx, event_rx) = crossbeam_channel::unbounded();
        let exec_waiters: Arc<tokio::sync::Mutex<HashMap<u64, oneshot::Sender<ExecOutcome>>>> =
            Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let waiters2 = exec_waiters.clone();
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                if let SessionCmd::Exec { id, command, .. } = cmd {
                    let waiters = waiters2.clone();
                    rt_handle.block_on(async move {
                        if let Some(tx) = waiters.lock().await.remove(&id) {
                            let _ = tx.send(ExecOutcome {
                                stdout: format!("mocked output for {command}\n"),
                                stderr: String::new(),
                                exit_code: Some(0),
                            });
                        }
                    });
                }
            }
        });
        let session = Arc::new(SessionHandle {
            cmd_tx,
            event_rx,
            exec_waiters,
            next_exec_id: Arc::new(AtomicU64::new(1)),
        });

        let cfg = AiConfig {
            base_url: format!("http://{addr}/v1"),
            api_key: "k".into(),
            model: "mock".into(),
            confirm_tools: false,
            enable_tools: true,
            max_tool_rounds: 4,
            ..Default::default()
        };
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        run_agent(
            cfg,
            session,
            None,
            "root@127.0.0.1:22".into(),
            vec![ChatMessage::User {
                content: "看看磁盘".into(),
            }],
            tx,
            cancel,
        )
        .await;

        let mut saw_tool_result = false;
        let mut saw_final = false;
        let mut saw_done = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AiEvent::ToolResult {
                    name,
                    content,
                    success,
                    ..
                } => {
                    assert_eq!(name, "ssh_exec");
                    assert!(success);
                    assert!(content.contains("mocked output for df -h"));
                    saw_tool_result = true;
                }
                AiEvent::RoundMessage(ChatMessage::Assistant { content, .. }) => {
                    if content.contains("磁盘使用正常") {
                        saw_final = true;
                    }
                }
                AiEvent::Done => saw_done = true,
                AiEvent::Error(e) => panic!("agent 出错: {e}"),
                _ => {}
            }
        }
        assert!(saw_tool_result && saw_final && saw_done);
        server.await.unwrap();
    }

    #[test]
    fn parse_pair_complete_tool_history() {
        let cfg = AiConfig::default();
        let history = vec![
            ChatMessage::User { content: "看看磁盘".into() },
            ChatMessage::Assistant {
                content: String::new(),
                reasoning: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "ssh_exec".into(),
                    arguments: r#"{"command":"df -h"}"#.into(),
                }],
            },
            ChatMessage::Tool {
                tool_call_id: "c1".into(),
                name: "ssh_exec".into(),
                arguments: "{}".into(),
                content: "exit_code: 0\nstdout:\n...".into(),
                success: true,
            },
        ];
        let msgs = build_api_messages(&cfg, "root@127.0.0.1", &history);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[2]["role"], "assistant");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "ssh_exec");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "c1");
    }
}
