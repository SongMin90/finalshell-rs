//! 服务器监控：通过 SSH exec 采集 /proc 数据，计算 CPU/内存/网络/磁盘/进程。

pub mod ipdb;
pub mod net_listen;

use crate::ssh::SessionHandle;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 一次采样快照
#[derive(Debug, Clone, Default)]
pub struct MonitorSample {
    pub time: f64,
    /// CPU 使用率 0-100
    pub cpu: f64,
    /// 各核心使用率
    pub cpu_cores: Vec<f64>,
    /// 内存使用率 0-100
    pub mem: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    /// 网络速率 bytes/s
    pub net_rx: f64,
    pub net_tx: f64,
    /// 磁盘 IO bytes/s
    pub disk_read: f64,
    pub disk_write: f64,
    /// 负载
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    /// 运行时间秒
    pub uptime: f64,
    /// 进程数
    pub proc_count: u32,
    /// TCP 连接数
    pub tcp_count: u32,
}

/// 进程信息
#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub pid: u32,
    pub user: String,
    pub cpu: f64,
    pub mem: f64,
    pub rss: u64,
    pub command: String,
    /// 可执行名（用于图标与「名称」列），由 command 推导
    pub name: String,
}

/// 从完整命令行推导可执行名：去路径、去前导 '-'、解释器取脚本名。
pub fn exe_name(command: &str) -> String {
    let mut it = command.split_whitespace();
    let Some(first) = it.next() else { return String::new() };
    let first = first.trim_start_matches('-');
    if first.starts_with('[') {
        // 内核线程 [kthreadd]
        return first.to_string();
    }
    let base = first.rsplit('/').next().unwrap_or(first);
    let base = base.trim_end_matches(':');
    let lower = base.to_lowercase();
    for p in ["python", "perl", "php", "ruby", "node"] {
        if let Some(suffix) = lower.strip_prefix(p) {
            if suffix.chars().all(|c| c.is_ascii_digit() || c == '.') {
                if let Some(arg) = it.next() {
                    if !arg.starts_with('-') {
                        return arg.rsplit('/').next().unwrap_or(arg).to_string();
                    }
                }
            }
            break;
        }
    }
    base.to_string()
}

/// 单个网络接口的速率与累计流量
#[derive(Debug, Clone, Default)]
pub struct NetInterface {
    pub name: String,
    pub rx_rate: f64,
    pub tx_rate: f64,
    pub rx_total: u64,
    pub tx_total: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_dropped: u64,
    pub tx_dropped: u64,
    pub addr: String,
}

/// 磁盘分区
#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub filesystem: String,
    pub mount: String,
    pub total: u64,
    pub used: u64,
    pub avail: u64,
    pub percent: f64,
}

/// 监控历史（环形缓冲）
pub struct MonitorHistory {
    pub samples: VecDeque<MonitorSample>,
    pub capacity: usize,
    pub processes: Vec<ProcessInfo>,
    pub disks: Vec<DiskInfo>,
    pub interfaces: Vec<NetInterface>,
    /// 网络监听表（Java 版「网络」标签）
    pub listeners: Vec<net_listen::ListenEntry>,
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub cpu_model: String,
    pub cpu_cores_count: usize,
    pub last_error: Option<String>,
    pub last_update: Option<Instant>,
}

impl MonitorHistory {
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
            processes: Vec::new(),
            disks: Vec::new(),
            interfaces: Vec::new(),
            listeners: Vec::new(),
            hostname: String::new(),
            os: String::new(),
            kernel: String::new(),
            cpu_model: String::new(),
            cpu_cores_count: 0,
            last_error: None,
            last_update: None,
        }
    }

    pub fn push(&mut self, s: MonitorSample) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    pub fn latest(&self) -> Option<&MonitorSample> {
        self.samples.back()
    }
}

/// 采集脚本：一次性输出所有原始数据，用分隔符标记各段。
const COLLECT_SCRIPT: &str = r#"
echo '===CPU==='
cat /proc/stat | grep '^cpu'
echo '===MEM==='
cat /proc/meminfo | grep -E '^(MemTotal|MemFree|MemAvailable|Buffers|Cached|SwapTotal|SwapFree):'
echo '===NET==='
cat /proc/net/dev
echo '===DISKIO==='
cat /proc/diskstats
echo '===LOAD==='
cat /proc/loadavg
echo '===UPTIME==='
cat /proc/uptime
echo '===PROC==='
ls -d /proc/[0-9]* 2>/dev/null | wc -l
echo '===TCP==='
cat /proc/net/tcp /proc/net/tcp6 2>/dev/null | grep -c ' 01 '
echo '===END==='
"#;

const INFO_SCRIPT: &str = r#"
echo '===HOST==='
hostname
echo '===OS==='
cat /etc/os-release 2>/dev/null | grep '^PRETTY_NAME=' | cut -d'"' -f2
echo '===KERNEL==='
uname -r
echo '===CPUMODEL==='
grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //'
echo '===CORES==='
grep -c '^processor' /proc/cpuinfo
echo '===IPADDR==='
ip -o -4 addr show 2>/dev/null | awk '{print $2, $4}'
echo '===END==='
"#;

const PROC_SCRIPT: &str = r#"
ps -eo pid,user,pcpu,pmem,rss,args --sort=-pcpu 2>/dev/null | head -40
"#;

const DISK_SCRIPT: &str = r#"
df -P -B1 2>/dev/null | grep -vE '^(tmpfs|devtmpfs|udev|overlay|shm)'
"#;

/// 解析 /proc/stat CPU 行 → (total, idle)
fn parse_cpu_line(line: &str) -> Option<(u64, u64)> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let vals: Vec<u64> = parts[1..].iter().filter_map(|s| s.parse().ok()).collect();
    if vals.len() < 4 {
        return None;
    }
    let total: u64 = vals.iter().sum();
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    Some((total, idle))
}

/// 监控采集器（持有上一次的原始计数用于差分）
pub struct MonitorCollector {
    prev_cpu: Option<(u64, u64)>,
    prev_cores: Vec<(u64, u64)>,
    prev_net: Option<(u64, u64)>,
    prev_ifaces: std::collections::HashMap<String, (u64, u64)>,
    iface_addrs: std::collections::HashMap<String, String>,
    prev_disk: Option<(u64, u64)>,
    prev_time: Option<Instant>,
    /// 上次每连接的 TCP 字节累计（用于监听表速率差分）
    prev_conn_bytes: std::collections::HashMap<(u32, u16, String, u16), (u64, u64)>,
    prev_listen_time: Option<Instant>,
    /// socket inode → pid（仅无 ss/netstat 的回退路径需要，缓存复用）
    inode_map: std::collections::HashMap<u64, u32>,
    inode_map_tick: u64,
    pub history: MonitorHistory,
    info_loaded: bool,
}

impl MonitorCollector {
    pub fn new(capacity: usize) -> Self {
        Self {
            prev_cpu: None,
            prev_cores: Vec::new(),
            prev_net: None,
            prev_ifaces: std::collections::HashMap::new(),
            iface_addrs: std::collections::HashMap::new(),
            prev_disk: None,
            prev_time: None,
            prev_conn_bytes: std::collections::HashMap::new(),
            prev_listen_time: None,
            inode_map: std::collections::HashMap::new(),
            inode_map_tick: 0,
            history: MonitorHistory::new(capacity),
            info_loaded: false,
        }
    }

    /// 采集一次（异步）。返回是否成功。
    pub async fn collect(&mut self, session: &Arc<SessionHandle>) -> bool {
        let result = session.exec_async(COLLECT_SCRIPT, 8).await;
        let outcome = match result {
            Ok(o) => o,
            Err(e) => {
                self.history.last_error = Some(format!("{e:#}"));
                return false;
            }
        };
        if outcome.exit_code != Some(0) && outcome.stdout.is_empty() {
            self.history.last_error = Some(outcome.stderr.clone());
            return false;
        }
        let now = Instant::now();
        let elapsed = self.prev_time.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(1.0).max(0.001);
        let sections = parse_sections(&outcome.stdout);

        let mut sample = MonitorSample { time: now.elapsed().as_secs_f64(), ..Default::default() };
        sample.time = chrono::Local::now().timestamp_millis() as f64 / 1000.0;

        // CPU
        if let Some(cpu_sec) = sections.get("CPU") {
            let mut cores = Vec::new();
            for line in cpu_sec.lines() {
                if line.starts_with("cpu ") {
                    if let Some((total, idle)) = parse_cpu_line(line) {
                        if let Some((pt, pi)) = self.prev_cpu {
                            let dt = total.saturating_sub(pt);
                            let di = idle.saturating_sub(pi);
                            sample.cpu = if dt > 0 { (1.0 - di as f64 / dt as f64) * 100.0 } else { 0.0 };
                        }
                        self.prev_cpu = Some((total, idle));
                    }
                } else if line.starts_with("cpu") {
                    if let Some((total, idle)) = parse_cpu_line(line) {
                        cores.push((total, idle));
                    }
                }
            }
            if cores.len() == self.prev_cores.len() && !cores.is_empty() {
                sample.cpu_cores = cores.iter().zip(&self.prev_cores).map(|((t, i), (pt, pi))| {
                    let dt = t.saturating_sub(*pt);
                    let di = i.saturating_sub(*pi);
                    if dt > 0 { (1.0 - di as f64 / dt as f64) * 100.0 } else { 0.0 }
                }).collect();
            }
            self.prev_cores = cores;
        }

        // 内存
        if let Some(mem_sec) = sections.get("MEM") {
            let mut total = 0u64;
            let mut available = 0u64;
            let mut free = 0u64;
            let mut buffers = 0u64;
            let mut cached = 0u64;
            for line in mem_sec.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 {
                    let val: u64 = parts[1].parse().unwrap_or(0) * 1024;
                    match parts[0] {
                        "MemTotal:" => total = val,
                        "MemAvailable:" => available = val,
                        "MemFree:" => free = val,
                        "Buffers:" => buffers = val,
                        "Cached:" => cached = val,
                        _ => {}
                    }
                }
            }
            if total > 0 {
                let used = if available > 0 { total - available } else { total - free - buffers - cached };
                sample.mem_total = total;
                sample.mem_used = used;
                sample.mem = used as f64 / total as f64 * 100.0;
            }
        }

        // 网络（累加所有非 lo 接口）
        if let Some(net_sec) = sections.get("NET") {
            let mut rx = 0u64;
            let mut tx = 0u64;
            let mut ifaces = Vec::new();
            let mut cur_map = std::collections::HashMap::new();
            for line in net_sec.lines() {
                if let Some((iface, rest)) = line.split_once(':') {
                    let iface = iface.trim();
                    if iface == "lo" || iface.is_empty() {
                        continue;
                    }
                    let vals: Vec<u64> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                    // rx: bytes packets errs drop fifo frame compressed multicast
                    // tx: bytes packets errs drop fifo colls carrier compressed
                    if vals.len() >= 16 {
                        rx += vals[0];
                        tx += vals[8];
                        let (prx, ptx) = self.prev_ifaces.get(iface).copied().unwrap_or((vals[0], vals[8]));
                        ifaces.push(NetInterface {
                            name: iface.to_string(),
                            rx_rate: vals[0].saturating_sub(prx) as f64 / elapsed,
                            tx_rate: vals[8].saturating_sub(ptx) as f64 / elapsed,
                            rx_total: vals[0],
                            tx_total: vals[8],
                            rx_packets: vals[1],
                            tx_packets: vals[9],
                            rx_errors: vals[2],
                            tx_errors: vals[10],
                            rx_dropped: vals[3],
                            tx_dropped: vals[11],
                            addr: self.iface_addrs.get(iface).cloned().unwrap_or_default(),
                        });
                        cur_map.insert(iface.to_string(), (vals[0], vals[8]));
                    }
                }
            }
            if let Some((prx, ptx)) = self.prev_net {
                sample.net_rx = rx.saturating_sub(prx) as f64 / elapsed;
                sample.net_tx = tx.saturating_sub(ptx) as f64 / elapsed;
            }
            self.prev_net = Some((rx, tx));
            self.prev_ifaces = cur_map;
            ifaces.sort_by(|a, b| b.rx_rate.partial_cmp(&a.rx_rate).unwrap_or(std::cmp::Ordering::Equal));
            self.history.interfaces = ifaces;
        }

        // 磁盘 IO（累加所有物理设备，跳过分区/loop/ram）
        if let Some(disk_sec) = sections.get("DISKIO") {
            let mut read = 0u64;
            let mut write = 0u64;
            for line in disk_sec.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 14 {
                    let name = parts[2];
                    if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("dm-") {
                        continue;
                    }
                    // 跳过分区（简单判断：以数字结尾且前面有同名设备）
                    let sectors_read: u64 = parts[5].parse().unwrap_or(0);
                    let sectors_write: u64 = parts[9].parse().unwrap_or(0);
                    read += sectors_read * 512;
                    write += sectors_write * 512;
                }
            }
            if let Some((pr, pw)) = self.prev_disk {
                sample.disk_read = read.saturating_sub(pr) as f64 / elapsed;
                sample.disk_write = write.saturating_sub(pw) as f64 / elapsed;
            }
            self.prev_disk = Some((read, write));
        }

        // 负载
        if let Some(load_sec) = sections.get("LOAD") {
            let parts: Vec<&str> = load_sec.split_whitespace().collect();
            if parts.len() >= 3 {
                sample.load1 = parts[0].parse().unwrap_or(0.0);
                sample.load5 = parts[1].parse().unwrap_or(0.0);
                sample.load15 = parts[2].parse().unwrap_or(0.0);
            }
        }

        // uptime
        if let Some(up_sec) = sections.get("UPTIME") {
            sample.uptime = up_sec.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        }

        // 进程数
        if let Some(proc_sec) = sections.get("PROC") {
            sample.proc_count = proc_sec.trim().parse().unwrap_or(0);
        }

        // TCP
        if let Some(tcp_sec) = sections.get("TCP") {
            sample.tcp_count = tcp_sec.trim().parse().unwrap_or(0);
        }

        self.prev_time = Some(now);
        self.history.push(sample);
        self.history.last_error = None;
        self.history.last_update = Some(now);

        // 首次加载静态信息
        if !self.info_loaded {
            self.info_loaded = true;
            if let Ok(info) = session.exec_async(INFO_SCRIPT, 8).await {
                let sec = parse_sections(&info.stdout);
                self.history.hostname = sec.get("HOST").map(|s| s.trim().to_string()).unwrap_or_default();
                self.history.os = sec.get("OS").map(|s| s.trim().to_string()).unwrap_or_default();
                self.history.kernel = sec.get("KERNEL").map(|s| s.trim().to_string()).unwrap_or_default();
                self.history.cpu_model = sec.get("CPUMODEL").map(|s| s.trim().to_string()).unwrap_or_default();
                self.history.cpu_cores_count = sec.get("CORES").and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                if let Some(ip_sec) = sec.get("IPADDR") {
                    let mut map = std::collections::HashMap::new();
                    for line in ip_sec.lines() {
                        let mut it = line.split_whitespace();
                        if let (Some(name), Some(cidr)) = (it.next(), it.next()) {
                            map.insert(name.to_string(), cidr.to_string());
                        }
                    }
                    self.iface_addrs = map;
                    for i in &mut self.history.interfaces {
                        if let Some(a) = self.iface_addrs.get(&i.name) {
                            i.addr = a.clone();
                        }
                    }
                }
            }
        }

        true
    }

    /// 采集进程列表
    pub async fn collect_processes(&mut self, session: &Arc<SessionHandle>) {
        if let Ok(o) = session.exec_async(PROC_SCRIPT, 8).await {
            self.history.processes = parse_processes(&o.stdout);
        }
    }

    /// 采集网络监听表（监听套接字 + 连接数 + 每进程 TCP 速率）
    pub async fn collect_listeners(&mut self, session: &Arc<SessionHandle>) {
        let Ok(o) = session.exec_async(net_listen::LISTEN_SCRIPT, 12).await else { return };
        let now = Instant::now();
        let elapsed = self
            .prev_listen_time
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        // 回退路径（无 ss/netstat）才需要 inode→pid 映射，且每 6 次刷新一次
        let needs_map = o.stdout.contains("\nP ");
        if needs_map && (self.inode_map.is_empty() || self.inode_map_tick % 6 == 0) {
            if let Ok(m) = session.exec_async(net_listen::FDMAP_SCRIPT, 20).await {
                self.inode_map = net_listen::parse_inode_map(&m.stdout);
            }
        }
        self.inode_map_tick = self.inode_map_tick.wrapping_add(1);
        let snap = net_listen::parse_listen(&o.stdout, elapsed, &self.prev_conn_bytes, &self.inode_map);
        self.prev_conn_bytes = snap.counters;
        self.prev_listen_time = Some(now);
        self.history.listeners = snap.rows;
    }

    /// 采集磁盘分区
    pub async fn collect_disks(&mut self, session: &Arc<SessionHandle>) {
        if let Ok(o) = session.exec_async(DISK_SCRIPT, 8).await {
            let mut disks = Vec::new();
            for line in o.stdout.lines().skip(1) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 6 {
                    let total: u64 = parts[1].parse().unwrap_or(0);
                    let used: u64 = parts[2].parse().unwrap_or(0);
                    let avail: u64 = parts[3].parse().unwrap_or(0);
                    let percent: f64 = parts[4].trim_end_matches('%').parse().unwrap_or(0.0);
                    disks.push(DiskInfo {
                        filesystem: parts[0].to_string(),
                        mount: parts[5].to_string(),
                        total,
                        used,
                        avail,
                        percent,
                    });
                }
            }
            self.history.disks = disks;
        }
    }
}

/// 采集单个进程详情：基本信息 + 状态 + 完整命令行 + IO + 连接。
pub async fn collect_process_detail(session: &Arc<SessionHandle>, pid: u32) -> anyhow::Result<String> {
    let script = format!(
        r#"P={pid}
if [ ! -d /proc/$P ]; then echo "进程 $P 不存在"; exit 1; fi
echo '=== 基本信息 ==='
ps -p $P -o pid,ppid,user,group,pcpu,pmem,rss,vsz,etime,stat,nlwp --no-headers 2>/dev/null
echo '=== 完整命令行 ==='
xargs -0 < /proc/$P/cmdline 2>/dev/null; echo
echo '=== 路径 ==='
echo "cwd: $(readlink /proc/$P/cwd 2>/dev/null)"
echo "exe: $(readlink /proc/$P/exe 2>/dev/null)"
echo '=== 状态 ==='
grep -E '^(Name|State|PPid|Threads|VmPeak|VmSize|VmRSS|VmSwap):' /proc/$P/status 2>/dev/null
echo '=== IO ==='
grep -E '^(rchar|wchar|read_bytes|write_bytes):' /proc/$P/io 2>/dev/null
echo '=== 打开文件数 ==='
ls /proc/$P/fd 2>/dev/null | wc -l
echo '=== 网络连接(前20) ==='
(command -v ss >/dev/null 2>&1 && ss -tanp 2>/dev/null | grep "pid=$P," | head -20) || (command -v netstat >/dev/null 2>&1 && netstat -tanp 2>/dev/null | grep "^tcp.*$P/" | head -20)
"#
    );
    let o = session.exec_async(&script, 10).await?;
    if o.stdout.trim().is_empty() {
        anyhow::bail!("{}", if o.stderr.trim().is_empty() { "无输出（进程可能已退出或权限不足）" } else { o.stderr.trim() });
    }
    Ok(o.stdout)
}

/// 解析 ps -eo pid,user,pcpu,pmem,rss,args 输出（跳过表头）。
/// 前 5 列固定，第 6 列起为完整命令（含空格）。
fn parse_processes(stdout: &str) -> Vec<ProcessInfo> {
    let mut procs = Vec::new();
    for line in stdout.lines().skip(1) {
        // split_whitespace 正确处理连续空格（splitn 按单字符分割会被空串占满名额）
        let mut it = line.split_whitespace();
        let (Some(pid), Some(user), Some(cpu), Some(mem), Some(rss)) =
            (it.next(), it.next(), it.next(), it.next(), it.next()) else { continue };
        let command = it.collect::<Vec<&str>>().join(" ");
        if command.is_empty() { continue; }
        let name = exe_name(&command);
        procs.push(ProcessInfo {
            pid: pid.parse().unwrap_or(0),
            user: user.to_string(),
            cpu: cpu.parse().unwrap_or(0.0),
            mem: mem.parse().unwrap_or(0.0),
            rss: rss.parse::<u64>().unwrap_or(0) * 1024,
            command,
            name,
        });
    }
    procs
}

/// 解析 ===NAME=== 分段
fn parse_sections(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut current: Option<String> = None;
    let mut buf = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("===") && trimmed.ends_with("===") && trimmed.len() > 6 {
            if let Some(name) = current.take() {
                map.insert(name, buf.clone());
                buf.clear();
            }
            let name = trimmed.trim_matches('=').to_string();
            if name == "END" {
                current = None;
            } else {
                current = Some(name);
            }
        } else if current.is_some() {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    if let Some(name) = current {
        map.insert(name, buf);
    }
    map
}

/// 启动后台监控任务。
/// 须传入运行时 Handle（UI 线程不在 tokio 上下文内，不能直接用 tokio::spawn）。
pub fn spawn_monitor(
    rt: &tokio::runtime::Handle,
    session: Arc<SessionHandle>,
    collector: Arc<tokio::sync::Mutex<MonitorCollector>>,
    interval_secs: u64,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    rt.spawn(async move {
        let mut tick = 0u64;
        loop {
            if stop.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            {
                let mut c = collector.lock().await;
                c.collect(&session).await;
                // 每 5 个周期采集一次进程和磁盘
                if tick % 5 == 0 {
                    c.collect_processes(&session).await;
                    c.collect_disks(&session).await;
                }
                // 每 2 个周期采集一次网络监听表
                if tick % 2 == 0 {
                    c.collect_listeners(&session).await;
                }
            }
            tick += 1;
            tokio::time::sleep(Duration::from_secs(interval_secs.max(1))).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_processes_real_ps_output() {
        // 真实 CentOS 7 ps 输出格式（连续空格对齐 + 长命令含空格）
        let stdout = "  PID USER     %CPU %MEM   RSS COMMAND\n\
 4168 root      5.7  9.1 1441008 java -jar -Xms1g -Xmx3g sucheng-server-1.0.jar --task.enable=true\n\
 8959 mysql     1.6 32.8 5173368 /www/server/mysql/bin/mysqld --basedir=/www/server/mysql\n\
 1797 redis     1.2  0.2 46040 /www/server/redis/src/redis-server 0.0.0.0:6379\n\
10960 root      2.0  0.0  5760 sshd: root@pts/3\n";
        let procs = parse_processes(stdout);
        assert_eq!(procs.len(), 4, "应解析出 4 个进程");
        assert_eq!(procs[0].pid, 4168);
        assert_eq!(procs[0].user, "root");
        assert!((procs[0].cpu - 5.7).abs() < 0.01);
        assert!((procs[0].mem - 9.1).abs() < 0.01);
        assert_eq!(procs[0].rss, 1441008 * 1024);
        assert!(procs[0].command.contains("sucheng-server-1.0.jar --task.enable=true"), "命令应完整保留空格: {}", procs[0].command);
        assert_eq!(procs[1].user, "mysql");
        assert_eq!(procs[3].command, "sshd: root@pts/3");
    }

    #[test]
    fn test_parse_processes_empty_and_short_lines() {
        assert!(parse_processes("").is_empty());
        assert!(parse_processes("  PID USER     %CPU %MEM   RSS COMMAND\n").is_empty());
        // 列数不足的行应跳过
        assert!(parse_processes("header\n1 root 0.0\n").is_empty());
    }
}
