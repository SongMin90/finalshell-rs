//! 网络监听（对齐 Java 版「网络」标签页）。
//!
//! 行语义与 Java 版一致：
//! - 每个监听套接字一行，取其首个持有进程；列 = PID/名称/监听IP/端口/IP数/连接数/上传/下载
//! - 进程剩余的已建立连接（未计入其监听行的部分）汇总成一行，监听IP/端口显示 "-"
//! - 选中某行 → 下方列出该行的连接明细（位置/IP/端口/上传/下载）
//!
//! 数据来自 `ss -ltnp` + `ss -tinp state established`（内核 tcp_info 字节数），
//! 无 ss 时回退 netstat，再无则读 /proc/net/tcp 并用 fd inode 反查 PID。

use super::parse_sections;
use std::collections::{HashMap, HashSet};

/// 一条连接明细
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnDetail {
    pub peer_ip: String,
    pub peer_port: u16,
    pub local_port: u16,
    /// 上传 bytes/s
    pub tx_rate: f64,
    /// 下载 bytes/s
    pub rx_rate: f64,
}

/// 一条监听/连接汇总行
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListenEntry {
    pub pid: u32,
    pub name: String,
    /// 监听地址；无监听的行为 "-"
    pub listen_ip: String,
    /// 监听端口；0 表示无监听（显示 "-"）
    pub port: u16,
    pub peer_ips: u32,
    pub connections: u32,
    pub tx_rate: f64,
    pub rx_rate: f64,
    pub ipv6: bool,
    /// 该行包含的连接明细
    pub conns: Vec<ConnDetail>,
}

impl ListenEntry {
    /// 行的唯一键（用于保持选中态）
    pub fn key(&self) -> (u32, u16) {
        (self.pid, self.port)
    }
}

/// 采集脚本：监听表 + 紧凑连接明细（含每连接字节数）+ 进程名。
pub const LISTEN_SCRIPT: &str = r#"
export LC_ALL=C
echo '===LISTEN==='
if command -v ss >/dev/null 2>&1; then
  ss -ltnpH 2>/dev/null || ss -ltnp 2>/dev/null | tail -n +2
elif command -v netstat >/dev/null 2>&1; then
  netstat -tlnp 2>/dev/null | tail -n +3
else
  awk 'FNR>1 && $4=="0A" {print "P", $10, $2, "00000000:0000"}' /proc/net/tcp /proc/net/tcp6 2>/dev/null
fi
echo '===CONNS==='
if command -v ss >/dev/null 2>&1; then
ss -tinpH state established 2>/dev/null | awk '
/pid=/ { lp=$3; pp=$4; pid=""; if (match($0,/pid=[0-9]+/)) pid=substr($0,RSTART+4,RLENGTH-4); have=1; next }
have && /bytes_acked/ { a=0; r=0; if (match($0,/bytes_acked:[0-9]+/)) a=substr($0,RSTART+12,RLENGTH-12); if (match($0,/bytes_received:[0-9]+/)) r=substr($0,RSTART+15,RLENGTH-15); print pid, lp, pp, a, r; have=0 }'
elif command -v netstat >/dev/null 2>&1; then
  netstat -tnp 2>/dev/null | awk '/ESTABLISHED/ {split($7,x,"/"); print x[1], $4, $5, 0, 0}'
else
  awk 'FNR>1 && $4=="01" {print "P", $10, $2, $3}' /proc/net/tcp /proc/net/tcp6 2>/dev/null
fi
echo '===NAMES==='
ps -eo pid,args 2>/dev/null | tail -n +2 | awk '{a=$2; sub(/^-/,"",a); if (a ~ /^\[/) {print $1 "\t" a; next} n=split(a,q,"/"); b=q[n]; sub(/:$/,"",b); if (b ~ /^(python|perl|php|ruby|node)[0-9.]*$/) { c=$3; if (c!="" && c !~ /^-/) {m=split(c,z,"/"); b=z[m]} } print $1 "\t" b}'
echo '===END==='
"#;

/// 无 ss/netstat 时的 socket inode → pid 映射
pub const FDMAP_SCRIPT: &str = r#"
export LC_ALL=C
for d in /proc/[0-9]*; do
  p=${d#/proc/}
  for f in "$d"/fd/*; do
    t=$(readlink "$f" 2>/dev/null)
    case "$t" in socket:\[*\]) i=${t#socket:[}; echo "${i%]} $p";; esac
  done
done 2>/dev/null
"#;

/// Windows 采集脚本：netstat 一次给出监听与已建立连接，tasklist 提供 pid→进程名。
///
/// cmd.exe 下多行脚本只跑第一行，所以用 ` & ` 串成单行。
pub const LISTEN_SCRIPT_WIN: &str = "\
 echo ===WINNETSTAT=== & \
 netstat -ano -p tcp & \
 echo ===WINTASK=== & \
 tasklist /fo csv /nh & \
 echo ===END===";

/// 拆 "addr:port"，兼容 `[::]:80`、`[::ffff:1.2.3.4]:443`、`*:6379`
fn split_addr(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.trim_start_matches(':').parse().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port) = s.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    Some((host.trim_matches(|c| c == '[' || c == ']').to_string(), port))
}

/// 通配地址规范化 + IPv6 判定；IPv4-mapped IPv6 还原为 IPv4
fn normalize_ip(ip: &str) -> (String, bool) {
    if let Some(v4) = ip.strip_prefix("::ffff:") {
        if v4.contains('.') {
            return (v4.to_string(), false);
        }
    }
    let v6 = ip.contains(':');
    let out = match ip {
        "*" | "0.0.0.0" => "0.0.0.0".to_string(),
        "::" | "[::]" => "::".to_string(),
        other => other.to_string(),
    };
    (out, v6)
}

/// ss 的 users:(("name",pid=1,fd=4),("name",pid=2,fd=4)) → 全部 pid + 首个名称
fn parse_users(s: &str) -> (Vec<u32>, String) {
    let mut pids = Vec::new();
    let mut rest = s;
    while let Some(pos) = rest.find("pid=") {
        rest = &rest[pos + 4..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(p) = digits.parse::<u32>() {
            if !pids.contains(&p) {
                pids.push(p);
            }
        }
    }
    let name = s.split("((\"").nth(1).and_then(|t| t.split('"').next()).unwrap_or("").to_string();
    (pids, name)
}

fn parse_netstat_pid(s: &str) -> Option<(u32, String)> {
    let (pid, name) = s.split_once('/')?;
    Some((pid.trim().parse().ok()?, name.trim().to_string()))
}

/// /proc/net/tcp 十六进制地址 → 可读 IP
fn proc_hex_ip(hex: &str) -> String {
    match hex.len() {
        8 => {
            let v = u32::from_str_radix(hex, 16).unwrap_or(0);
            let b = v.to_le_bytes();
            format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
        }
        32 => {
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                let w = u32::from_str_radix(&hex[i * 8..i * 8 + 8], 16).unwrap_or(0);
                bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            if bytes.iter().all(|&b| b == 0) {
                return "::".into();
            }
            (0..8)
                .map(|i| format!("{:x}", u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]])))
                .collect::<Vec<_>>()
                .join(":")
        }
        _ => hex.to_string(),
    }
}

/// 原始连接（含累计字节，用于差分）
#[derive(Debug, Clone)]
struct RawConn {
    pid: u32,
    local_port: u16,
    peer_ip: String,
    peer_port: u16,
    acked: u64,
    received: u64,
}

impl RawConn {
    /// 连接身份：进程 + 本端端口 + 对端地址端口
    fn id(&self) -> (u32, u16, String, u16) {
        (self.pid, self.local_port, self.peer_ip.clone(), self.peer_port)
    }
}

/// 解析结果
pub struct ListenSnapshot {
    pub rows: Vec<ListenEntry>,
    /// 本次每连接累计字节，供下次差分
    pub counters: HashMap<(u32, u16, String, u16), (u64, u64)>,
}

/// 解析监听 + 连接。
/// `prev` 上次每连接累计字节；`elapsed` 距上次采样秒数；`inode_pid` 仅 /proc 回退需要。
pub fn parse_listen(
    stdout: &str,
    elapsed: f64,
    prev: &HashMap<(u32, u16, String, u16), (u64, u64)>,
    inode_pid: &HashMap<u64, u32>,
) -> ListenSnapshot {
    let sec = parse_sections(stdout);
    let names = parse_names(sec.get("NAMES").map(|s| s.as_str()).unwrap_or(""));
    let dt = elapsed.max(0.001);

    // ── 监听套接字：每行取首个持有进程；同时记录端口的全部持有者（多 worker 共享 socket）
    let mut listeners: Vec<(u32, String, String, u16, bool)> = Vec::new();
    let mut port_holders: HashMap<u16, HashSet<u32>> = HashMap::new();
    for line in sec.get("LISTEN").map(|s| s.as_str()).unwrap_or("").lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("State") || line.starts_with("Proto") || line.starts_with("Active") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("P ") {
            let mut it = rest.split_whitespace();
            let (Some(inode), Some(addr)) = (it.next(), it.next()) else { continue };
            let (h, p) = match addr.rsplit_once(':') { Some(x) => x, None => continue };
            let port = u16::from_str_radix(p, 16).unwrap_or(0);
            let pid = inode_pid.get(&inode.parse::<u64>().unwrap_or(0)).copied().unwrap_or(0);
            let (ip, ipv6) = normalize_ip(&proc_hex_ip(h));
            listeners.push((pid, names.get(&pid).cloned().unwrap_or_default(), ip, port, ipv6));
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        let (local, owner) = if parts[0] == "LISTEN" || parts[0] == "UNCONN" {
            (parts[3], parts.get(5).copied().unwrap_or(""))
        } else if parts[0].starts_with("tcp") {
            let Some(idx) = parts.iter().position(|p| *p == "LISTEN") else { continue };
            (parts[3], parts.get(idx + 1).copied().unwrap_or(""))
        } else {
            continue;
        };
        let Some((ip, port)) = split_addr(local) else { continue };
        let (pids, mut name) = if owner.contains("pid=") {
            parse_users(owner)
        } else if owner.contains('/') {
            match parse_netstat_pid(owner) {
                Some((p, n)) => (vec![p], n),
                None => (Vec::new(), String::new()),
            }
        } else {
            (Vec::new(), String::new())
        };
        let pid = pids.first().copied().unwrap_or(0);
        if name.is_empty() {
            name = names.get(&pid).cloned().unwrap_or_default();
        }
        let holders = port_holders.entry(port).or_default();
        for p in &pids {
            holders.insert(*p);
        }
        let (ip, ipv6) = normalize_ip(&ip);
        listeners.push((pid, name, ip, port, ipv6));
    }

    // ── 已建立连接
    let mut conns: Vec<RawConn> = Vec::new();
    for line in sec.get("CONNS").map(|s| s.as_str()).unwrap_or("").lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Recv-Q") || line.starts_with("Proto") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("P ") {
            // /proc 回退: P <inode> <hexlocal:hexport> <hexpeer:hexport>
            let mut it = rest.split_whitespace();
            let (Some(inode), Some(la), Some(ra)) = (it.next(), it.next(), it.next()) else { continue };
            let (_, lp) = match la.rsplit_once(':') { Some(x) => x, None => continue };
            let (rh, rp) = match ra.rsplit_once(':') { Some(x) => x, None => continue };
            let pid = inode_pid.get(&inode.parse::<u64>().unwrap_or(0)).copied().unwrap_or(0);
            conns.push(RawConn {
                pid,
                local_port: u16::from_str_radix(lp, 16).unwrap_or(0),
                peer_ip: proc_hex_ip(rh),
                peer_port: u16::from_str_radix(rp, 16).unwrap_or(0),
                acked: 0,
                received: 0,
            });
            continue;
        }
        // 紧凑格式: pid local peer acked received
        let mut it = line.split_whitespace();
        let (Some(p), Some(la), Some(ra)) = (it.next(), it.next(), it.next()) else { continue };
        let Ok(pid) = p.parse::<u32>() else { continue };
        let acked = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let received = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let Some((_, local_port)) = split_addr(la) else { continue };
        let Some((pip, peer_port)) = split_addr(ra) else { continue };
        let (pip, _) = normalize_ip(&pip);
        conns.push(RawConn { pid, local_port, peer_ip: pip, peer_port, acked, received });
    }

    // ── 每连接速率（只算正增量，连接重建/计数回退记 0）
    let mut counters = HashMap::with_capacity(conns.len());
    let mut rates: Vec<(f64, f64)> = Vec::with_capacity(conns.len());
    for c in &conns {
        let id = c.id();
        let (tx, rx) = match prev.get(&id) {
            Some(&(pa, pr)) => (
                c.acked.saturating_sub(pa) as f64 / dt,
                c.received.saturating_sub(pr) as f64 / dt,
            ),
            None => (0.0, 0.0),
        };
        rates.push((tx, rx));
        counters.insert(id, (c.acked, c.received));
    }

    // ── 监听行：合并同 (pid,port) 的 v4/v6
    let mut rows: Vec<ListenEntry> = Vec::new();
    let mut index: HashMap<(u32, u16), usize> = HashMap::new();
    let mut by_port: HashMap<u16, usize> = HashMap::new();
    for (pid, name, ip, port, ipv6) in listeners {
        let key = (pid, port);
        if let Some(&i) = index.get(&key) {
            let cur = &mut rows[i];
            if cur.ipv6 && !ipv6 {
                cur.listen_ip = ip;
                cur.ipv6 = false;
            }
            if cur.name.is_empty() && !name.is_empty() {
                cur.name = name;
            }
            continue;
        }
        index.insert(key, rows.len());
        by_port.entry(port).or_insert(rows.len());
        rows.push(ListenEntry {
            pid,
            name,
            listen_ip: ip,
            port,
            ipv6,
            ..Default::default()
        });
    }

    // ── 归属连接：本端端口命中该进程监听端口 → 计入监听行；其余归 "-" 行
    let mut leftover: HashMap<u32, Vec<usize>> = HashMap::new();
    for (ci, c) in conns.iter().enumerate() {
        let (tx, rx) = rates[ci];
        let detail = ConnDetail {
            peer_ip: c.peer_ip.clone(),
            peer_port: c.peer_port,
            local_port: c.local_port,
            tx_rate: tx,
            rx_rate: rx,
        };
        // 共享监听（httpd 多 worker）：任一持有者的连接都归到该端口行
        let shared = port_holders.get(&c.local_port).map(|h| h.contains(&c.pid)).unwrap_or(false);
        match index.get(&(c.pid, c.local_port)) {
            Some(&ri) => {
                let row = &mut rows[ri];
                row.connections += 1;
                row.tx_rate += tx;
                row.rx_rate += rx;
                row.conns.push(detail);
            }
            None if shared => {
                if let Some(&ri) = by_port.get(&c.local_port) {
                    let row = &mut rows[ri];
                    row.connections += 1;
                    row.tx_rate += tx;
                    row.rx_rate += rx;
                    row.conns.push(detail);
                } else {
                    leftover.entry(c.pid).or_default().push(ci);
                }
            }
            None => leftover.entry(c.pid).or_default().push(ci),
        }
    }

    // 监听行的对端 IP 数
    for row in &mut rows {
        let set: HashSet<&str> = row.conns.iter().map(|c| c.peer_ip.as_str()).collect();
        row.peer_ips = set.len() as u32;
    }

    // ── "-" 行：进程剩余连接
    let mut extra: Vec<ListenEntry> = Vec::new();
    for (pid, idxs) in leftover {
        let mut e = ListenEntry {
            pid,
            name: names.get(&pid).cloned().unwrap_or_default(),
            listen_ip: "-".into(),
            port: 0,
            ..Default::default()
        };
        for ci in idxs {
            let c = &conns[ci];
            let (tx, rx) = rates[ci];
            e.connections += 1;
            e.tx_rate += tx;
            e.rx_rate += rx;
            e.conns.push(ConnDetail {
                peer_ip: c.peer_ip.clone(),
                peer_port: c.peer_port,
                local_port: c.local_port,
                tx_rate: tx,
                rx_rate: rx,
            });
        }
        let set: HashSet<&str> = e.conns.iter().map(|c| c.peer_ip.as_str()).collect();
        e.peer_ips = set.len() as u32;
        extra.push(e);
    }
    // "-" 行按连接数降序，便于看到大户
    extra.sort_by(|a, b| b.connections.cmp(&a.connections).then(a.pid.cmp(&b.pid)));

    // 监听行按端口升序（与 Java 版一致），再追加 "-" 行
    rows.sort_by(|a, b| a.port.cmp(&b.port).then(a.pid.cmp(&b.pid)));
    rows.extend(extra);
    ListenSnapshot { rows, counters }
}

/// NAMES 段: pid \t 名称
fn parse_names(text: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut it = line.splitn(2, '\t');
        let (Some(pid), Some(name)) = (it.next(), it.next()) else { continue };
        let Ok(pid) = pid.trim().parse::<u32>() else { continue };
        let name = name.trim();
        if !name.is_empty() {
            map.insert(pid, name.to_string());
        }
    }
    map
}

/// macOS 采集脚本：lsof 一次列出所有 TCP 连接（监听 + 已建立），自带 PID 与进程名。
pub const LISTEN_SCRIPT_DARWIN: &str = "echo ===DLSOF===; lsof -iTCP -nP 2>/dev/null; echo ===END===";

/// 解析 macOS `lsof -iTCP -nP` 输出。
///
/// 行格式：
///   COMMAND  PID  USER  FD TYPE DEVICE SIZE/OFF NODE NAME
///   nginx    464 songm  9u IPv4 0x...  0t0      TCP *:8080 (LISTEN)
///   nginx    464 songm 11u IPv4 0x...  0t0      TCP 127.0.0.1:8080->127.0.0.1:52273 (ESTABLISHED)
pub fn parse_listen_darwin(stdout: &str) -> Vec<ListenEntry> {
    let sec = parse_sections(stdout);
    let text = sec.get("DLSOF").map(|s| s.as_str()).unwrap_or("");

    let mut listeners: Vec<(u32, String, String, u16, bool)> = Vec::new();
    let mut conns: Vec<(u32, u16, String, u16)> = Vec::new();
    // pid → 进程名（lsof 每行都带 COMMAND，用于 "-" 行显示名字）
    let mut names: HashMap<u32, String> = HashMap::new();

    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 9 {
            continue;
        }
        // 找 "TCP" 那一列，后面就是 NAME 和 (STATE)
        let Some(tcp_i) = f.iter().position(|x| *x == "TCP") else { continue };
        let Some(name) = f.get(tcp_i + 1) else { continue };
        let state = f.get(tcp_i + 2).copied().unwrap_or("");
        let Ok(pid) = f[1].parse::<u32>() else { continue };
        let proc_name = f[0].to_string();
        names.entry(pid).or_insert_with(|| proc_name.clone());

        if state.starts_with("(LISTEN)") {
            if let Some((host, port)) = split_lsof_addr(name) {
                let (ip, ipv6) = normalize_ip(&host);
                listeners.push((pid, proc_name, ip, port, ipv6));
            }
        } else if state.starts_with("(ESTABLISHED)") {
            if let Some((local, peer)) = name.split_once("->") {
                if let (Some((_, lport)), Some((phost, pport))) =
                    (split_lsof_addr(local), split_lsof_addr(peer))
                {
                    let (pip, _) = normalize_ip(&phost);
                    conns.push((pid, lport, pip, pport));
                }
            }
        }
    }

    // 同一端口多进程持有（nginx master+worker 共享 socket）时只保留第一行，
    // 与 Linux `ss -ltnp` 取首个持有者的行为一致
    let mut rows: Vec<ListenEntry> = Vec::new();
    let mut by_port: HashMap<u16, usize> = HashMap::new();
    for (pid, name, ip, port, ipv6) in listeners {
        if let Some(&i) = by_port.get(&port) {
            let cur = &mut rows[i];
            if cur.ipv6 && !ipv6 {
                cur.listen_ip = ip;
                cur.ipv6 = false;
            }
            continue;
        }
        by_port.insert(port, rows.len());
        rows.push(ListenEntry {
            pid,
            name,
            listen_ip: ip,
            port,
            ipv6,
            ..Default::default()
        });
    }

    let mut leftover: HashMap<u32, Vec<(u16, String, u16)>> = HashMap::new();
    for (pid, local_port, peer_ip, peer_port) in conns {
        match by_port.get(&local_port).copied() {
            Some(ri) => {
                let row = &mut rows[ri];
                row.connections += 1;
                row.conns.push(ConnDetail { peer_ip, peer_port, local_port, tx_rate: 0.0, rx_rate: 0.0 });
            }
            None => leftover.entry(pid).or_default().push((local_port, peer_ip, peer_port)),
        }
    }
    for row in &mut rows {
        let set: HashSet<&str> = row.conns.iter().map(|c| c.peer_ip.as_str()).collect();
        row.peer_ips = set.len() as u32;
    }

    let mut extra: Vec<ListenEntry> = Vec::new();
    for (pid, list) in leftover {
        let name = rows
            .iter()
            .find(|r| r.pid == pid)
            .map(|r| r.name.clone())
            .or_else(|| names.get(&pid).cloned())
            .unwrap_or_default();
        let mut e = ListenEntry {
            pid,
            name,
            listen_ip: "-".into(),
            port: 0,
            ..Default::default()
        };
        for (local_port, peer_ip, peer_port) in list {
            e.connections += 1;
            e.conns.push(ConnDetail { peer_ip, peer_port, local_port, tx_rate: 0.0, rx_rate: 0.0 });
        }
        let set: HashSet<&str> = e.conns.iter().map(|c| c.peer_ip.as_str()).collect();
        e.peer_ips = set.len() as u32;
        extra.push(e);
    }
    extra.sort_by(|a, b| b.connections.cmp(&a.connections).then(a.pid.cmp(&b.pid)));
    rows.sort_by(|a, b| a.port.cmp(&b.port).then(a.pid.cmp(&b.pid)));
    rows.extend(extra);
    rows
}

/// lsof 的地址格式：`*:8080` / `127.0.0.1:22` / `[::1]:8080` / `localhost:22`
fn split_lsof_addr(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.trim_start_matches(':').parse().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port) = s.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let host = if host == "*" || host.is_empty() { "0.0.0.0".to_string() } else { host.to_string() };
    Some((host, port))
}

/// 解析 Windows 监听表（`netstat -ano -p tcp` + `tasklist /fo csv /nh`）。
///
/// Windows 的 netstat 不提供每连接字节数，所以上传/下载恒为 0。
/// 行语义与 POSIX 版一致：每个监听套接字一行，未归属到监听端口的已建立连接汇成 "-" 行。
pub fn parse_listen_windows(stdout: &str) -> Vec<ListenEntry> {
    let sec = parse_sections(stdout);

    // tasklist CSV（带引号）："Image Name","PID",...
    let mut names: HashMap<u32, String> = HashMap::new();
    if let Some(task) = sec.get("WINTASK") {
        for line in task.lines() {
            let line = line.trim();
            if !line.starts_with('"') {
                continue;
            }
            let cols: Vec<&str> = line.split("\",\"").collect();
            if cols.len() < 2 {
                continue;
            }
            let name = cols[0].trim_matches('"').to_string();
            let pid = cols[1].trim_matches('"').parse::<u32>().ok().unwrap_or(0);
            if pid > 0 {
                names.insert(pid, name);
            }
        }
    }

    // netstat 行：Proto Local Foreign State PID
    let mut listeners: Vec<(u32, String, u16, bool)> = Vec::new();
    let mut conns: Vec<(u32, u16, String, u16)> = Vec::new();
    if let Some(ns) = sec.get("WINNETSTAT") {
        for line in ns.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 5 || parts[0] != "TCP" {
                continue;
            }
            let Some((local_ip, local_port)) = split_addr(parts[1]) else { continue };
            let Some((peer_ip, peer_port)) = split_addr(parts[2]) else { continue };
            let pid: u32 = parts[4].parse().unwrap_or(0);
            let (lip, ipv6) = normalize_ip(&local_ip);
            match parts[3] {
                "LISTENING" => listeners.push((pid, lip, local_port, ipv6)),
                "ESTABLISHED" => {
                    let (pip, _) = normalize_ip(&peer_ip);
                    conns.push((pid, local_port, pip, peer_port));
                }
                _ => {}
            }
        }
    }

    // 监听行：按 (pid, port) 去重（同端口可能 v4/v6 各一行）
    let mut rows: Vec<ListenEntry> = Vec::new();
    let mut index: HashMap<(u32, u16), usize> = HashMap::new();
    for (pid, ip, port, ipv6) in listeners {
        let key = (pid, port);
        if let Some(&i) = index.get(&key) {
            let cur = &mut rows[i];
            if cur.ipv6 && !ipv6 {
                cur.listen_ip = ip;
                cur.ipv6 = false;
            }
            continue;
        }
        index.insert(key, rows.len());
        rows.push(ListenEntry {
            pid,
            name: names.get(&pid).cloned().unwrap_or_default(),
            listen_ip: ip,
            port,
            ipv6,
            ..Default::default()
        });
    }

    // 归属连接：本端端口命中该进程监听端口 → 计入监听行；其余归 "-" 行
    let mut leftover: HashMap<u32, Vec<(u16, String, u16)>> = HashMap::new();
    for (pid, local_port, peer_ip, peer_port) in conns {
        match index.get(&(pid, local_port)) {
            Some(&ri) => {
                let row = &mut rows[ri];
                row.connections += 1;
                row.conns.push(ConnDetail {
                    peer_ip,
                    peer_port,
                    local_port,
                    tx_rate: 0.0,
                    rx_rate: 0.0,
                });
            }
            None => leftover.entry(pid).or_default().push((local_port, peer_ip, peer_port)),
        }
    }

    for row in &mut rows {
        let set: HashSet<&str> = row.conns.iter().map(|c| c.peer_ip.as_str()).collect();
        row.peer_ips = set.len() as u32;
    }

    // "-" 行：进程剩余连接
    let mut extra: Vec<ListenEntry> = Vec::new();
    for (pid, list) in leftover {
        let mut e = ListenEntry {
            pid,
            name: names.get(&pid).cloned().unwrap_or_default(),
            listen_ip: "-".into(),
            port: 0,
            ..Default::default()
        };
        for (local_port, peer_ip, peer_port) in list {
            e.connections += 1;
            e.conns.push(ConnDetail { peer_ip, peer_port, local_port, tx_rate: 0.0, rx_rate: 0.0 });
        }
        let set: HashSet<&str> = e.conns.iter().map(|c| c.peer_ip.as_str()).collect();
        e.peer_ips = set.len() as u32;
        extra.push(e);
    }
    extra.sort_by(|a, b| b.connections.cmp(&a.connections).then(a.pid.cmp(&b.pid)));

    rows.sort_by(|a, b| a.port.cmp(&b.port).then(a.pid.cmp(&b.pid)));
    rows.extend(extra);
    rows
}

/// 解析 inode → pid 映射
pub fn parse_inode_map(text: &str) -> HashMap<u64, u32> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(i), Some(p)) = (it.next(), it.next()) else { continue };
        if let (Ok(i), Ok(p)) = (i.parse::<u64>(), p.parse::<u32>()) {
            map.entry(i).or_insert(p);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = include_str!("../../tests/fixtures/net_listen_centos7.txt");

    /// 真实 macOS `lsof -iTCP -nP` 输出（已脱敏）
    const REAL_MAC: &str = include_str!("../../tests/fixtures/mac_lsof_darwin.txt");

    #[test]
    fn test_parse_darwin_listeners() {
        let rows = parse_listen_darwin(REAL_MAC);
        assert!(!rows.is_empty());
        // nginx master 监听 8080-8083（worker 共享同一 socket，应去重）
        let nginx: Vec<_> = rows.iter().filter(|r| r.port >= 8080 && r.port <= 8083).collect();
        assert_eq!(nginx.len(), 4, "8080-8083 应各一行: {:?}", nginx.iter().map(|r| r.port).collect::<Vec<_>>());
        assert!(nginx.iter().all(|r| r.name == "nginx" && r.pid == 464));
        assert!(nginx.iter().all(|r| r.listen_ip == "0.0.0.0"));
        // " *:8080 " 解析成 0.0.0.0:8080
        assert!(rows.iter().any(|r| r.port == 20241 && r.listen_ip == "127.0.0.1"));
        // ESTABLISHED 的行应被归到 "-" 行，并带上 lsof 给出的进程名
        let dash: Vec<_> = rows.iter().filter(|r| r.port == 0).collect();
        assert!(!dash.is_empty(), "应有 '-' 行");
        assert!(dash.iter().any(|r| !r.name.is_empty()), "应带进程名");
    }

    /// 真实 Windows Server 2008 R2 监听表（已脱敏）
    const REAL_WIN: &str = include_str!("../../tests/fixtures/win_listen_server2008.txt");

    #[test]
    fn test_parse_windows_listeners() {
        let rows = parse_listen_windows(REAL_WIN);
        assert!(!rows.is_empty(), "应解析出监听行");

        // 22 端口：Bitvise，PID 49248，进程名来自 tasklist
        let ssh = rows.iter().find(|r| r.port == 22).expect("缺少 22 端口");
        assert_eq!(ssh.pid, 49248);
        assert!(ssh.name.to_lowercase().contains("bvssh"), "进程名: {}", ssh.name);
        assert_eq!(ssh.listen_ip, "0.0.0.0");

        // 每个监听行 PID 应非 0（_ano 带了 PID 列）
        assert!(rows.iter().filter(|r| r.port > 0).all(|r| r.pid > 0), "监听行应有 PID");

        // 行不得重复（同端口 v4/v6 应合并）
        let mut keys: Vec<(u32, u16)> = rows.iter().map(|r| r.key()).collect();
        let n = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), n, "行不应重复");

        // 无监听端口的进程应有 "-" 行
        let dash: Vec<&ListenEntry> = rows.iter().filter(|r| r.port == 0).collect();
        assert!(!dash.is_empty(), "应有 '-' 行（无监听端口的已建立连接）");
        assert!(dash.iter().all(|r| r.listen_ip == "-" && r.connections > 0));

        // Windows netstat 无每连接字节数 → 速率恒为 0（不 panic 即可）
        assert!(rows.iter().all(|r| r.tx_rate == 0.0 && r.rx_rate == 0.0));

        // 监听行在前（按端口升序），"-" 行沉底
        let first_dash = rows.iter().position(|r| r.port == 0).unwrap_or(rows.len());
        assert!(rows[..first_dash].iter().all(|r| r.port > 0), "'-' 行应在最后");
    }

    #[test]
    fn test_parse_windows_listeners_empty() {
        assert!(parse_listen_windows("").is_empty());
        // 只有段头没有数据
        assert!(parse_listen_windows("===WINNETSTAT===\n===WINTASK===\n===END===\n").is_empty());
    }

    #[test]
    fn test_parse_real_centos7() {
        let snap = parse_listen(REAL, 2.0, &HashMap::new(), &HashMap::new());
        let rows = &snap.rows;
        assert!(!rows.is_empty());

        let redis = rows.iter().find(|r| r.port == 6379).expect("缺少 6379");
        assert_eq!(redis.pid, 1797);
        assert_eq!(redis.name, "redis-server");
        assert_eq!(redis.listen_ip, "0.0.0.0");
        assert!(redis.connections > 0);
        assert!(redis.peer_ips > 0);
        assert_eq!(redis.conns.len() as u32, redis.connections);

        let sshd = rows.iter().find(|r| r.port == 22).expect("缺少 22");
        assert_eq!(sshd.name, "sshd");

        let mysql = rows.iter().find(|r| r.port == 3306).expect("缺少 3306");
        assert_eq!(mysql.pid, 8959);
        assert_eq!(mysql.listen_ip, "::");

        let master = rows.iter().find(|r| r.port == 25).expect("缺少 25");
        assert_eq!(master.listen_ip, "127.0.0.1");
        assert_eq!(master.pid, 1105);

        // httpd 监听行只归属首个持有进程
        let httpd443 = rows.iter().find(|r| r.port == 443).expect("缺少 443");
        assert_eq!(httpd443.name, "httpd");
        assert!(httpd443.connections > 0, "443 应有连接");
        assert!(httpd443.conns.iter().all(|c| c.local_port == 443));

        // "-" 行存在且不带端口
        let dash: Vec<&ListenEntry> = rows.iter().filter(|r| r.port == 0).collect();
        assert!(!dash.is_empty(), "应有无监听端口的连接汇总行");
        assert!(dash.iter().all(|r| r.listen_ip == "-" && r.connections > 0));
        assert!(dash.iter().any(|r| r.name == "httpd"), "httpd worker 应出现 '-' 行");

        // (pid,port) 唯一
        let mut keys: Vec<(u32, u16)> = rows.iter().map(|r| r.key()).collect();
        let n = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), n, "行不应重复");

        // 首次采样无速率
        assert!(rows.iter().all(|r| r.tx_rate == 0.0 && r.rx_rate == 0.0));
        assert!(!snap.counters.is_empty());
    }

    #[test]
    fn test_rate_diff_per_connection() {
        let first = parse_listen(REAL, 2.0, &HashMap::new(), &HashMap::new());
        // 把上次累计值调小 200 字节，模拟 2 秒内新增 200
        let mut prev = first.counters.clone();
        for v in prev.values_mut() {
            v.0 = v.0.saturating_sub(200);
            v.1 = v.1.saturating_sub(400);
        }
        let second = parse_listen(REAL, 2.0, &prev, &HashMap::new());
        let redis = second.rows.iter().find(|r| r.pid == 1797 && r.port == 6379).unwrap();
        assert!(redis.tx_rate > 0.0, "应有上传速率");
        assert!(redis.rx_rate > redis.tx_rate, "下载增量更大");
        assert!(redis.conns.iter().all(|c| c.tx_rate > 0.0));
        // 明细速率之和 = 行速率
        let sum: f64 = redis.conns.iter().map(|c| c.tx_rate).sum();
        assert!((sum - redis.tx_rate).abs() < 0.01);
    }

    #[test]
    fn test_split_addr() {
        assert_eq!(split_addr("0.0.0.0:22"), Some(("0.0.0.0".into(), 22)));
        assert_eq!(split_addr("[::]:80"), Some(("::".into(), 80)));
        assert_eq!(split_addr("*:6379"), Some(("*".into(), 6379)));
        assert_eq!(split_addr("[::ffff:1.2.3.4]:443"), Some(("::ffff:1.2.3.4".into(), 443)));
        assert_eq!(split_addr("[::1]:25"), Some(("::1".into(), 25)));
    }

    #[test]
    fn test_normalize_ip_v4mapped() {
        assert_eq!(normalize_ip("::ffff:111.162.175.174"), ("111.162.175.174".into(), false));
        assert_eq!(normalize_ip("*"), ("0.0.0.0".into(), false));
        assert_eq!(normalize_ip("::"), ("::".into(), true));
    }

    #[test]
    fn test_proc_hex_ip() {
        assert_eq!(proc_hex_ip("0100007F"), "127.0.0.1");
        assert_eq!(proc_hex_ip("00000000"), "0.0.0.0");
        assert_eq!(proc_hex_ip("00000000000000000000000000000000"), "::");
    }

    #[test]
    fn test_parse_users_multi_pid() {
        let s = r#"users:(("httpd",pid=29937,fd=4),("httpd",pid=24770,fd=4))"#;
        let (pids, name) = parse_users(s);
        assert_eq!(pids, vec![29937, 24770]);
        assert_eq!(name, "httpd");
        assert_eq!(parse_netstat_pid("1797/redis-server"), Some((1797, "redis-server".into())));
    }

    #[test]
    fn test_procfs_fallback() {
        let text = "===LISTEN===\nP 10950 0100007F:0019 00000000:0000\n\
                    ===CONNS===\nP 10951 0100007F:0019 0100007F:C000\n\
                    ===NAMES===\n1105\tmaster\n===END===\n";
        let mut im = HashMap::new();
        im.insert(10950u64, 1105u32);
        im.insert(10951u64, 1105u32);
        let snap = parse_listen(text, 1.0, &HashMap::new(), &im);
        assert_eq!(snap.rows.len(), 1);
        let r = &snap.rows[0];
        assert_eq!(r.pid, 1105);
        assert_eq!(r.name, "master");
        assert_eq!(r.listen_ip, "127.0.0.1");
        assert_eq!(r.port, 25);
        assert_eq!(r.connections, 1);
        assert_eq!(r.peer_ips, 1);
        assert_eq!(r.conns[0].peer_port, 0xC000);
    }

    #[test]
    fn test_empty_input() {
        let snap = parse_listen("", 1.0, &HashMap::new(), &HashMap::new());
        assert!(snap.rows.is_empty());
        assert!(snap.counters.is_empty());
    }
}
