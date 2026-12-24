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

/// 温度传感器类别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TempKind {
    Cpu,
    Gpu,
    Disk,
    Other,
}

/// 单个温度传感器读数
#[derive(Debug, Clone)]
pub struct TempSensor {
    pub kind: TempKind,
    pub name: String,
    pub temp: f64,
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
    /// CPU / GPU / 磁盘等温度传感器
    pub temps: Vec<TempSensor>,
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
            temps: Vec::new(),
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
echo '===TEMP==='
for d in /sys/class/hwmon/hwmon*; do
  [ -d "$d" ] || continue
  chip=$(cat "$d/name" 2>/dev/null)
  model=$(cat "$d/device/model" 2>/dev/null)
  for f in "$d"/temp*_input; do
    [ -r "$f" ] || continue
    val=$(cat "$f" 2>/dev/null)
    base=${f%_input}
    label=$(cat "${base}_label" 2>/dev/null)
    printf 'hwmon|%s|%s|%s|%s\n' "$chip" "$label" "$val" "$model"
  done
done
for d in /sys/class/thermal/thermal_zone*; do
  [ -d "$d" ] || continue
  typ=$(cat "$d/type" 2>/dev/null)
  val=$(cat "$d/temp" 2>/dev/null)
  printf 'thermal|%s||%s|\n' "$typ" "$val"
done
if command -v nvidia-smi >/dev/null 2>&1; then
  nvidia-smi --query-gpu=index,name,temperature.gpu --format=csv,noheader,nounits 2>/dev/null | while IFS=, read -r idx name temp; do
    printf 'nvidia|%s|%s|%s|\n' "$idx" "$name" "$temp"
  done
fi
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
ps -eo pid,user,pcpu,pmem,rss,args --sort=-pcpu 2>/dev/null
"#;

const DISK_SCRIPT: &str = r#"
df -P -B1 2>/dev/null | grep -vE '^(tmpfs|devtmpfs|udev|overlay|shm)'
"#;

// ───────────────────────── Windows ─────────────────────────
//
// SSH exec 在 Windows 上由 cmd.exe 执行，多行脚本只会跑第一行，
// 所以统一用 ` & ` 串成单行。段名加 WIN 前缀，避免与 POSIX 解析逻辑冲突。

/// 一次性采样（Windows）。网络/磁盘性能计数器是**累计值**，与 POSIX 一样由 Rust 侧做差分。
const COLLECT_SCRIPT_WIN: &str = "\
 echo ===WINCPU=== & \
 wmic cpu get loadpercentage /value & \
 echo ===WINMEM=== & \
 wmic OS get TotalVisibleMemorySize,FreePhysicalMemory,LastBootUpTime /value & \
 echo ===WINPROC=== & \
 wmic process get ProcessId /value & \
 echo ===WINTCP=== & \
 netstat -an -p tcp & \
 echo ===WINNET=== & \
 wmic path Win32_PerfRawData_Tcpip_NetworkInterface get Name,BytesReceivedPersec,BytesSentPersec /format:csv & \
 echo ===WINDISKIO=== & \
 wmic path Win32_PerfRawData_PerfDisk_LogicalDisk get Name,DiskReadBytesPersec,DiskWriteBytesPersec /format:csv & \
 echo ===WINTEMP=== & \
 wmic /namespace:\\root\\wmi path MSAcpi_ThermalZoneTemperature get InstanceName,CurrentTemperature /format:csv & \
 echo ===END===";

/// 静态信息（Windows）
const INFO_SCRIPT_WIN: &str = "\
 echo ===HOST=== & \
 hostname & \
 echo ===WINOS=== & \
 wmic os get Caption,Version /value & \
 echo ===CPUMODEL=== & \
 wmic cpu get Name /value & \
 echo ===CORES=== & \
 wmic cpu get NumberOfLogicalProcessors /value & \
 echo ===IPADDR=== & \
 ipconfig & \
 echo ===END===";

// ───────────────────────── macOS (Darwin) ─────────────────────────
//
// macOS 没有 /proc，Linux 那套脚本会全部静默失败（表现为监控全空）。
// 用 BSD 工具采集：top / vm_stat / sysctl / netstat / ps / df / lsof。

/// 一次性采样（macOS）。网络字节数是累计值，交给 Rust 侧差分。
const COLLECT_SCRIPT_DARWIN: &str = "\
 echo ===DCPU===; top -l 1 -n 0 | grep -E '^(CPU usage|Load Avg)'; \
 echo ===DMEM===; sysctl -n hw.memsize; vm_stat; \
 echo ===DUP===; sysctl -n kern.boottime; \
 echo ===DPROC===; ps -axo pid= | wc -l; \
 echo ===DTCP===; netstat -an -p tcp | grep -c ESTABLISHED; \
 echo ===DNET===; netstat -ibn; \
 echo ===END===";

/// 静态信息（macOS）
const INFO_SCRIPT_DARWIN: &str = "\
 echo ===HOST===; hostname; \
 echo ===DOS===; sw_vers; \
 echo ===KERNEL===; uname -r; \
 echo ===CPUMODEL===; sysctl -n machdep.cpu.brand_string; \
 echo ===CORES===; sysctl -n hw.ncpu; \
 echo ===IPADDR===; ifconfig; \
 echo ===END===";

/// 进程列表（macOS）：输出格式与 Linux `ps -eo` 一致，可复用 parse_processes
const PROC_SCRIPT_DARWIN: &str = "ps -axo pid,user,pcpu,pmem,rss,args -r";

/// 磁盘分区（macOS）：`df -Pk` 与 Linux 的 `df -P -B1` 列一致，只是单位 KB
const DISK_SCRIPT_DARWIN: &str = "df -Pk";

/// 进程列表（Windows）。
///
/// 两段拼起来：
/// - PROCLIST：`wmic process` 是**全量**（与 tasklist 一致的 141 个）
/// - PROCCPU：`Win32_PerfFormattedData_PerfProc_Process` 只给**有性能数据的**进程
///   （实测只有 137 个，漏掉部分系统/受保护进程），但它能给出算好的 CPU 百分比
///
/// 所以以 PROCLIST 为准，PROCCPU 仅用于按 PID 补 CPU%。
const PROC_SCRIPT_WIN: &str = "\
 echo ===PROCLIST=== & \
 wmic process get ProcessId,Name,WorkingSetSize /format:csv & \
 echo ===PROCCPU=== & \
 wmic path Win32_PerfFormattedData_PerfProc_Process get IDProcess,PercentProcessorTime /format:csv & \
 echo ===END===";

/// 逻辑盘（Windows）
const DISK_SCRIPT_WIN: &str = "\
 wmic logicaldisk get DeviceID,DriveType,FreeSpace,Size,FileSystem /format:csv";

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

/// 采集目标的操作系统类别（决定用哪套脚本）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsKind {
    /// Linux：读 /proc、ps、df
    Posix,
    /// Windows：wmic / netstat / tasklist
    Windows,
    /// macOS (Darwin)：没有 /proc，用 top / vm_stat / sysctl / netsat / ifconfig
    Darwin,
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
    /// 目标 OS 类别，首次采集时探测一次
    os_kind: Option<OsKind>,
    /// Windows 进程性能计数器是否已热身
    win_proc_warmed: bool,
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
            os_kind: None,
            win_proc_warmed: false,
            history: MonitorHistory::new(capacity),
            info_loaded: false,
        }
    }

    /// 目标 OS 类别（首次探测后缓存）
    pub fn os_kind(&self) -> Option<OsKind> {
        self.os_kind
    }

    /// 探测目标 OS：`%OS%` 在 cmd 里展开为 Windows_NT；POSIX shell 保持字面量。
    async fn detect_os(session: &Arc<SessionHandle>) -> OsKind {
        match session.exec_async("echo FSR_OS_%OS%; uname -s", 10).await {
            // Windows cmd：%OS% 展开为 Windows_NT（`;` 后面是普通文本，不影响判断）
            Ok(o) if o.stdout.contains("FSR_OS_Windows_NT") => OsKind::Windows,
            // macOS 的 uname -s 是 Darwin；Linux 是 Linux
            Ok(o) if o.stdout.contains("Darwin") => OsKind::Darwin,
            _ => OsKind::Posix,
        }
    }

    /// 解析 macOS 采样段，填充 `sample`
    fn parse_darwin_sample(
        &mut self,
        sections: &std::collections::HashMap<String, String>,
        elapsed: f64,
        sample: &mut MonitorSample,
    ) {
        // CPU：top -l 1 输出 "CPU usage: 3.90% user, 11.71% sys, 84.37% idle"
        if let Some(sec) = sections.get("DCPU") {
            let toks: Vec<&str> = sec.split_whitespace().collect();
            for i in 1..toks.len() {
                if toks[i].starts_with("idle") {
                    if let Ok(idle) = toks[i - 1].trim_end_matches('%').parse::<f64>() {
                        sample.cpu = (100.0 - idle).clamp(0.0, 100.0);
                    }
                }
            }
            // 负载：top 的 "Load Avg: 1.64, 1.87, 1.71"
            if let Some(p) = sec.find("Load Avg:") {
                let vals: Vec<f64> = sec[p + "Load Avg:".len()..]
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split(',')
                    .filter_map(|x| x.trim().parse::<f64>().ok())
                    .collect();
                if vals.len() >= 3 {
                    sample.load1 = vals[0];
                    sample.load5 = vals[1];
                    sample.load15 = vals[2];
                }
            }
        }

        // 内存：hw.memsize（总字节） + vm_stat（页统计）
        if let Some(sec) = sections.get("DMEM") {
            let mut total = 0u64;
            let mut page = 4096u64;
            let (mut active, mut wired, mut comp) = (0u64, 0u64, 0u64);
            for line in sec.lines() {
                let t = line.trim();
                if let Some(p) = t.find("page size of ") {
                    let rest = &t[p + "page size of ".len()..];
                    let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(v) = num.parse() {
                        page = v;
                    }
                } else if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
                    // sysctl -n hw.memsize 那一行
                    total = t.parse().unwrap_or(0);
                }
                let num = |prefix: &str| -> Option<u64> {
                    t.strip_prefix(prefix)?
                        .trim()
                        .trim_end_matches('.')
                        .parse::<u64>()
                        .ok()
                };
                if let Some(v) = num("Pages active:") {
                    active = v;
                } else if let Some(v) = num("Pages wired down:") {
                    wired = v;
                } else if let Some(v) = num("Pages occupied by compressor:") {
                    comp = v;
                }
            }
            if total > 0 {
                // 已用 ≈ active + wired + compressor（macOS 上 inactive 算可回收）
                let used = ((active + wired + comp) * page).min(total);
                sample.mem_total = total;
                sample.mem_used = used;
                sample.mem = used as f64 / total as f64 * 100.0;
            }
        }

        // uptime：sysctl -n kern.boottime → "{ sec = 1788166852, usec = ... }"
        if let Some(sec) = sections.get("DUP") {
            if let Some(p) = sec.find("sec = ") {
                let rest = &sec[p + 6..];
                let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(boot) = num.parse::<i64>() {
                    let now = chrono::Utc::now().timestamp();
                    sample.uptime = (now - boot).max(0) as f64;
                }
            }
        }

        if let Some(sec) = sections.get("DPROC") {
            sample.proc_count = sec.trim().parse().unwrap_or(0);
        }
        if let Some(sec) = sections.get("DTCP") {
            sample.tcp_count = sec.trim().parse().unwrap_or(0);
        }

        // 网络：netstat -ibn，取 <Link#N> 行（每个接口一行，累计字节）
        if let Some(sec) = sections.get("DNET") {
            let mut rx = 0u64;
            let mut tx = 0u64;
            let mut ifaces = Vec::new();
            let mut cur_map = std::collections::HashMap::new();
            for line in sec.lines() {
                let f: Vec<&str> = line.split_whitespace().collect();
                // 行尾固定 7 个数字：Ipkts Ierrs Ibytes Opkts Oerrs Obytes Coll
                // （en0 这类行中间还有 MAC 地址列，不能按固定下标取）
                if f.len() < 9 || !f[2].starts_with("<Link") {
                    continue;
                }
                let name = f[0].trim_end_matches('*');
                if name.starts_with("lo") {
                    continue;
                }
                let n = f.len();
                let (ipkts, ibytes) = match (f[n - 7].parse::<u64>(), f[n - 5].parse::<u64>()) {
                    (Ok(a), Ok(b)) => (a, b),
                    _ => continue,
                };
                let (opkts, obytes) = match (f[n - 4].parse::<u64>(), f[n - 2].parse::<u64>()) {
                    (Ok(a), Ok(b)) => (a, b),
                    _ => continue,
                };
                rx += ibytes;
                tx += obytes;
                let (prx, ptx) = self.prev_ifaces.get(name).copied().unwrap_or((ibytes, obytes));
                ifaces.push(NetInterface {
                    name: name.to_string(),
                    rx_rate: ibytes.saturating_sub(prx) as f64 / elapsed,
                    tx_rate: obytes.saturating_sub(ptx) as f64 / elapsed,
                    rx_total: ibytes,
                    tx_total: obytes,
                    rx_packets: ipkts,
                    tx_packets: opkts,
                    addr: self.iface_addrs.get(name).cloned().unwrap_or_default(),
                    ..Default::default()
                });
                cur_map.insert(name.to_string(), (ibytes, obytes));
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
    }

    /// 加载 macOS 静态信息
    async fn load_info_darwin(&mut self, session: &Arc<SessionHandle>) {
        let Ok(info) = session.exec_async(INFO_SCRIPT_DARWIN, 15).await else { return };
        let sec = parse_sections(&info.stdout);
        self.history.hostname = sec.get("HOST").map(|s| s.trim().to_string()).unwrap_or_default();
        // sw_vers: ProductName / ProductVersion / BuildVersion
        let mut prod = String::new();
        let mut ver = String::new();
        if let Some(os_sec) = sec.get("DOS") {
            for line in os_sec.lines() {
                if let Some(v) = line.trim().strip_prefix("ProductName:") {
                    prod = v.trim().to_string();
                } else if let Some(v) = line.trim().strip_prefix("ProductVersion:") {
                    ver = v.trim().to_string();
                }
            }
        }
        self.history.os = if prod.is_empty() {
            "macOS".to_string()
        } else if ver.is_empty() {
            prod
        } else {
            format!("{prod} {ver}")
        };
        self.history.kernel = sec.get("KERNEL").map(|s| s.trim().to_string()).unwrap_or_default();
        self.history.cpu_model = sec.get("CPUMODEL").map(|s| s.trim().to_string()).unwrap_or_default();
        self.history.cpu_cores_count = sec.get("CORES").and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        if let Some(ip_sec) = sec.get("IPADDR") {
            self.iface_addrs = parse_ifconfig(ip_sec);
            for i in &mut self.history.interfaces {
                if let Some(a) = self.iface_addrs.get(&i.name) {
                    i.addr = a.clone();
                }
            }
        }
    }

    /// 解析 Windows 采样段，填充 `sample`
    fn parse_windows_sample(
        &mut self,
        sections: &std::collections::HashMap<String, String>,
        elapsed: f64,
        sample: &mut MonitorSample,
    ) {
        // CPU：wmic 直接给百分比（多路 CPU 取平均）
        if let Some(sec) = sections.get("WINCPU") {
            let vals: Vec<f64> = wmic_values(sec, "LoadPercentage")
                .iter()
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            if !vals.is_empty() {
                sample.cpu = vals.iter().sum::<f64>() / vals.len() as f64;
            }
        }

        // 内存：单位 KB
        if let Some(sec) = sections.get("WINMEM") {
            let total_kb = wmic_first(sec, "TotalVisibleMemorySize").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            let free_kb = wmic_first(sec, "FreePhysicalMemory").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            if total_kb > 0 {
                let total = total_kb * 1024;
                let used = total.saturating_sub(free_kb * 1024);
                sample.mem_total = total;
                sample.mem_used = used;
                sample.mem = used as f64 / total as f64 * 100.0;
            }
            // 运行时长：LastBootUpTime=20241105054236.097029+480（与内存同一次 wmic 调用）
            if let Some(secs) = wmic_first(sec, "LastBootUpTime").and_then(|v| parse_wmi_datetime(&v)) {
                sample.uptime = secs;
            }
        }

        // 进程数：数 ProcessId= 行
        if let Some(sec) = sections.get("WINPROC") {
            sample.proc_count = sec.lines().filter(|l| l.trim_start().starts_with("ProcessId=")).count() as u32;
        }

        // TCP 连接数
        if let Some(sec) = sections.get("WINTCP") {
            sample.tcp_count = sec.lines().filter(|l| l.contains("ESTABLISHED")).count() as u32;
        }

        // 网络：累计字节数，差分算速率
        if let Some(sec) = sections.get("WINNET") {
            let mut rx = 0u64;
            let mut tx = 0u64;
            let mut ifaces = Vec::new();
            let mut cur_map = std::collections::HashMap::new();
            for row in parse_wmic_csv(sec) {
                let (Some(name), Some(rx_s), Some(tx_s)) =
                    (row.get("Name"), row.get("BytesReceivedPersec"), row.get("BytesSentPersec"))
                else {
                    continue;
                };
                let (Some(rxv), Some(txv)) = (rx_s.parse::<u64>().ok(), tx_s.parse::<u64>().ok()) else {
                    continue;
                };
                rx += rxv;
                tx += txv;
                let (prx, ptx) = self.prev_ifaces.get(name).copied().unwrap_or((rxv, txv));
                ifaces.push(NetInterface {
                    name: name.clone(),
                    rx_rate: rxv.saturating_sub(prx) as f64 / elapsed,
                    tx_rate: txv.saturating_sub(ptx) as f64 / elapsed,
                    rx_total: rxv,
                    tx_total: txv,
                    addr: self.iface_addrs.get(name).cloned().unwrap_or_default(),
                    ..Default::default()
                });
                cur_map.insert(name.clone(), (rxv, txv));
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

        // 温度（Windows WMI ACPI）
        if let Some(sec) = sections.get("WINTEMP") {
            self.history.temps = parse_windows_temps(sec);
        }

        // 磁盘 IO：累计字节数；_Total 与各盘重复，必须跳过
        if let Some(sec) = sections.get("WINDISKIO") {
            let mut read = 0u64;
            let mut write = 0u64;
            for row in parse_wmic_csv(sec) {
                let (Some(name), Some(r), Some(w)) = (
                    row.get("Name"),
                    row.get("DiskReadBytesPersec"),
                    row.get("DiskWriteBytesPersec"),
                ) else {
                    continue;
                };
                if name.eq_ignore_ascii_case("_Total") {
                    continue;
                }
                read += r.parse::<u64>().unwrap_or(0);
                write += w.parse::<u64>().unwrap_or(0);
            }
            if let Some((pr, pw)) = self.prev_disk {
                sample.disk_read = read.saturating_sub(pr) as f64 / elapsed;
                sample.disk_write = write.saturating_sub(pw) as f64 / elapsed;
            }
            self.prev_disk = Some((read, write));
        }
    }

    /// 加载 Windows 静态信息（主机名 / 系统版本 / CPU / 网卡 IP）
    async fn load_info_windows(&mut self, session: &Arc<SessionHandle>) {
        let Ok(info) = session.exec_async(INFO_SCRIPT_WIN, 25).await else { return };
        let sec = parse_sections(&info.stdout);
        self.history.hostname = sec
            .get("HOST")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let os_caption = sec.get("WINOS").and_then(|s| wmic_first(s, "Caption"));
        let os_ver = sec.get("WINOS").and_then(|s| wmic_first(s, "Version"));
        // 期望显示「Microsoft Windows Server 2008 R2 Enterprise (6.1.7601)」
        self.history.os = match (&os_caption, &os_ver) {
            (Some(c), Some(v)) => format!("{} ({})", c.trim(), v.trim()),
            (Some(c), None) => c.trim().to_string(),
            _ => String::new(),
        };
        self.history.kernel = os_ver.map(|v| v.trim().to_string()).unwrap_or_default();
        self.history.cpu_model = sec
            .get("CPUMODEL")
            .and_then(|s| wmic_first(s, "Name"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        self.history.cpu_cores_count = sec
            .get("CORES")
            .and_then(|s| wmic_first(s, "NumberOfLogicalProcessors"))
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);

        // ipconfig 输出：取带 IPv4 的适配器名与地址
        if let Some(ip_sec) = sec.get("IPADDR") {
            let map = parse_ipconfig(ip_sec);
            self.iface_addrs = map;
            for i in &mut self.history.interfaces {
                if let Some(a) = self.iface_addrs.get(&i.name) {
                    i.addr = a.clone();
                }
            }
        }
    }

    /// 采集一次（异步）。返回是否成功。
    pub async fn collect(&mut self, session: &Arc<SessionHandle>) -> bool {
        if self.os_kind.is_none() {
            self.os_kind = Some(Self::detect_os(session).await);
        }
        let os = self.os_kind.unwrap_or(OsKind::Posix);
        let windows = os == OsKind::Windows;
        let darwin = os == OsKind::Darwin;
        let (script, timeout) = match os {
            OsKind::Windows => (COLLECT_SCRIPT_WIN, 40),
            OsKind::Darwin => (COLLECT_SCRIPT_DARWIN, 20),
            OsKind::Posix => (COLLECT_SCRIPT, 8),
        };
        let result = session.exec_async(script, timeout).await;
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

        // 温度（Linux hwmon / thermal_zone / nvidia-smi）
        if let Some(temp_sec) = sections.get("TEMP") {
            self.history.temps = parse_temps(temp_sec);
        }

        // ── Windows 分支（段名带 WIN 前缀，上面的 POSIX 逻辑不会命中）
        if windows {
            self.parse_windows_sample(&sections, elapsed, &mut sample);
        }
        // ── macOS 分支（段名带 D 前缀）
        if darwin {
            self.parse_darwin_sample(&sections, elapsed, &mut sample);
        }

        self.prev_time = Some(now);
        self.history.push(sample);
        self.history.last_error = None;
        self.history.last_update = Some(now);

        // 首次加载静态信息
        if !self.info_loaded {
            self.info_loaded = true;
            if windows {
                self.load_info_windows(session).await;
            } else if darwin {
                self.load_info_darwin(session).await;
            } else if let Ok(info) = session.exec_async(INFO_SCRIPT, 8).await {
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
        if self.os_kind == Some(OsKind::Darwin) {
            if let Ok(o) = session.exec_async(PROC_SCRIPT_DARWIN, 15).await {
                self.history.processes = parse_processes(&o.stdout);
            }
            return;
        }
        if self.os_kind == Some(OsKind::Windows) {
            // PerfFormattedData 的性能计数器需要「上一次采样点」才给出非零百分比，
            // 首次查询几乎全是 0，所以先热身一次（结果丢弃）。
            if !self.win_proc_warmed {
                self.win_proc_warmed = true;
                let _ = session.exec_async(PROC_SCRIPT_WIN, 20).await;
            }
            if let Ok(o) = session.exec_async(PROC_SCRIPT_WIN, 20).await {
                self.history.processes = parse_processes_windows(
                    &o.stdout,
                    self.history.latest().map(|s| s.mem_total).unwrap_or(0),
                );
            }
            return;
        }
        if let Ok(o) = session.exec_async(PROC_SCRIPT, 8).await {
            self.history.processes = parse_processes(&o.stdout);
        }
    }

    /// 采集网络监听表（监听套接字 + 连接数 + 每进程 TCP 速率）
    pub async fn collect_listeners(&mut self, session: &Arc<SessionHandle>) {
        if self.os_kind == Some(OsKind::Darwin) {
            let Ok(o) = session.exec_async(net_listen::LISTEN_SCRIPT_DARWIN, 20).await else { return };
            self.history.listeners = net_listen::parse_listen_darwin(&o.stdout);
            self.prev_listen_time = Some(Instant::now());
            return;
        }
        if self.os_kind == Some(OsKind::Windows) {
            let Ok(o) = session.exec_async(net_listen::LISTEN_SCRIPT_WIN, 20).await else { return };
            self.history.listeners = net_listen::parse_listen_windows(&o.stdout);
            self.prev_listen_time = Some(Instant::now());
            return;
        }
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
        if self.os_kind == Some(OsKind::Darwin) {
            if let Ok(o) = session.exec_async(DISK_SCRIPT_DARWIN, 15).await {
                self.history.disks = parse_disks_darwin(&o.stdout);
            }
            return;
        }
        if self.os_kind == Some(OsKind::Windows) {
            if let Ok(o) = session.exec_async(DISK_SCRIPT_WIN, 15).await {
                self.history.disks = parse_disks_windows(&o.stdout);
            }
            return;
        }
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
pub async fn collect_process_detail(session: &Arc<SessionHandle>, pid: u32, os: &str) -> anyhow::Result<String> {
    if os.contains("Windows") {
        return collect_process_detail_windows(session, pid).await;
    }
    if os.contains("macOS") || os.contains("Darwin") {
        return collect_process_detail_darwin(session, pid).await;
    }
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

/// macOS 进程详情：ps 取状态 + lsof 取网络与工作目录（macOS 没有 /proc）。
async fn collect_process_detail_darwin(session: &Arc<SessionHandle>, pid: u32) -> anyhow::Result<String> {
    let script = format!(
        "echo ===PS===; ps -p {pid} -o pid,ppid,user,pcpu,pmem,rss,vsz,etime,stat,args; \
         echo ===NET===; lsof -a -p {pid} -iTCP -nP 2>/dev/null | head -20; \
         echo ===CWD===; lsof -a -p {pid} -d cwd -Fn 2>/dev/null | head -3; \
         echo ===END==="
    );
    let o = session.exec_async(&script, 20).await?;
    let sec = parse_sections(&o.stdout);

    let ps = sec.get("PS").map(|s| s.as_str()).unwrap_or("");
    let mut lines = ps.lines().filter(|l| !l.trim().is_empty());
    let Some(_header) = lines.next() else {
        anyhow::bail!("进程 {pid} 不存在（可能已退出）");
    };
    let Some(row) = lines.next() else {
        anyhow::bail!("进程 {pid} 不存在（可能已退出）");
    };
    let f: Vec<&str> = row.split_whitespace().collect();
    if f.len() < 10 {
        anyhow::bail!("进程 {pid} 不存在（可能已退出）");
    }
    let cmd = f[9..].join(" ");
    let rss_kb: u64 = f[5].parse().unwrap_or(0);

    let mut out = String::new();
    out.push_str("=== 基本信息 ===\n");
    out.push_str(&format!("PID        : {}\n", f[0]));
    out.push_str(&format!("父进程     : {}\n", f[1]));
    out.push_str(&format!("用户       : {}\n", f[2]));
    out.push_str(&format!("CPU        : {}%\n", f[3]));
    out.push_str(&format!("内存       : {}%\n", f[4]));
    out.push_str(&format!("RSS        : {}\n", crate::sftp::human_size(rss_kb * 1024)));
    out.push_str(&format!("VSZ        : {}\n", crate::sftp::human_size(f[6].parse::<u64>().unwrap_or(0))));
    out.push_str(&format!("运行时长   : {}\n", f[7]));
    out.push_str(&format!("状态       : {}\n", f[8]));

    out.push_str("\n=== 完整命令行 ===\n");
    out.push_str(&format!("{cmd}\n"));

    out.push_str("\n=== 当前目录 ===\n");
    let cwd = sec
        .get("CWD")
        .and_then(|s| s.lines().find_map(|l| l.trim().strip_prefix("n/").map(|v| format!("/{v}"))))
        .unwrap_or_else(|| "（无）".into());
    out.push_str(&format!("{cwd}\n"));

    out.push_str("\n=== 网络连接 ===\n");
    let net = sec.get("NET").map(|s| s.as_str()).unwrap_or("");
    let mut n = 0;
    for line in net.lines().skip(1) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        // 只保留带 TCP 的行
        if let Some(i) = t.find("TCP ") {
            out.push_str(t[i..].trim());
            out.push('\n');
            n += 1;
            if n >= 20 {
                break;
            }
        }
    }
    if n == 0 {
        out.push_str("（无）\n");
    }
    Ok(out)
}

/// Windows 进程详情：wmic 取属性 + GetOwner（WMI 方法调用）+ netstat 筛本 pid。
///
/// Win2008 的 wmic 不支持 `get GetOwner`（报 Invalid query），必须用 `call GetOwner`。
async fn collect_process_detail_windows(session: &Arc<SessionHandle>, pid: u32) -> anyhow::Result<String> {
    let script = format!(
        "echo ===PROC=== & \
         wmic process where ProcessId={pid} get ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,WorkingSetSize,PageFileUsage,ThreadCount,HandleCount,CreationDate,UserModeTime,KernelModeTime /value & \
         echo ===OWNER=== & \
         wmic process where ProcessId={pid} call GetOwner & \
         echo ===NET=== & \
         netstat -ano -p tcp & \
         echo ===END==="
    );
    let o = session.exec_async(&script, 25).await?;
    let sec = parse_sections(&o.stdout);

    let proc_sec = sec.get("PROC").map(|s| s.as_str()).unwrap_or("");
    if wmic_first(proc_sec, "ProcessId").is_none() {
        anyhow::bail!("进程 {pid} 不存在（可能已退出）");
    }
    let get = |k: &str| wmic_first(proc_sec, k).unwrap_or_default();
    let num = |k: &str| get(k).trim().parse::<u64>().ok();

    let name = get("Name");
    let ppid = num("ParentProcessId").unwrap_or(0);
    let threads = num("ThreadCount").unwrap_or(0);
    let handles = num("HandleCount").unwrap_or(0);
    let ws = num("WorkingSetSize").unwrap_or(0);
    let pf = num("PageFileUsage").unwrap_or(0) * 1024;
    // UserModeTime/KernelModeTime 单位 100ns
    let utime = num("UserModeTime").unwrap_or(0) as f64 / 1e7;
    let ktime = num("KernelModeTime").unwrap_or(0) as f64 / 1e7;
    let created = parse_wmi_datetime(&get("CreationDate"));

    // 所有者：`call GetOwner` 输出 instance of __PARAMETERS { Domain = "..."; User = "..."; }
    let owner = {
        let own = sec.get("OWNER").map(|s| s.as_str()).unwrap_or("");
        let pick = |key: &str| -> String {
            let pat = format!("{key} =");
            own.lines()
                .find(|l| l.trim_start().starts_with(&pat))
                .and_then(|l| l.split('"').nth(1).map(|s| s.to_string()))
                .unwrap_or_default()
        };
        let (d, u) = (pick("Domain"), pick("User"));
        if u.is_empty() {
            String::new()
        } else if d.is_empty() {
            u
        } else {
            format!("{d}\\{u}")
        }
    };

    let mut out = String::new();
    out.push_str("=== 基本信息 ===\n");
    out.push_str(&format!("PID        : {pid}\n"));
    out.push_str(&format!("父进程     : {ppid}\n"));
    out.push_str(&format!("名称       : {name}\n"));
    if !owner.is_empty() {
        out.push_str(&format!("所有者     : {owner}\n"));
    }
    out.push_str(&format!("线程数     : {threads}\n"));
    out.push_str(&format!("句柄数     : {handles}\n"));
    if let Some(secs) = created {
        let start = chrono::Local::now() - chrono::Duration::seconds(secs as i64);
        out.push_str(&format!("启动时间   : {}\n", start.format("%Y-%m-%d %H:%M:%S")));
        out.push_str(&format!("运行时长   : {}\n", human_duration(secs)));
    }
    out.push_str(&format!("CPU 时间   : 用户 {utime:.2}s / 内核 {ktime:.2}s\n"));

    out.push_str("\n=== 内存 ===\n");
    out.push_str(&format!("工作集     : {}\n", crate::sftp::human_size(ws)));
    out.push_str(&format!("页面文件   : {}\n", crate::sftp::human_size(pf)));

    out.push_str("\n=== 完整命令行 ===\n");
    let cmd = get("CommandLine");
    if cmd.is_empty() {
        out.push_str("（无：系统进程或权限不足）\n");
    } else {
        out.push_str(&cmd);
        out.push('\n');
    }

    out.push_str("\n=== 可执行文件 ===\n");
    let exe = get("ExecutablePath");
    if exe.is_empty() {
        out.push_str("（无）\n");
    } else {
        out.push_str(&exe);
        out.push('\n');
    }

    // 网络连接：netstat 行末列是 pid
    out.push_str("\n=== 网络连接 ===\n");
    let want = pid.to_string();
    let mut lines: Vec<String> = Vec::new();
    if let Some(net) = sec.get("NET") {
        for l in net.lines() {
            let t = l.trim();
            if !t.starts_with("TCP") {
                continue;
            }
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() >= 5 && parts[4] == want {
                lines.push(t.to_string());
            }
        }
    }
    if lines.is_empty() {
        out.push_str("（无）\n");
    } else {
        for l in lines.iter().take(20) {
            out.push_str(l);
            out.push('\n');
        }
        if lines.len() > 20 {
            out.push_str(&format!("… 共 {} 条，仅显示前 20 条\n", lines.len()));
        }
    }
    Ok(out)
}

/// 秒 → 「N 天 N 时」/「N 时 N 分」/「N 分」
fn human_duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (d, h, m) = (s / 86400, (s % 86400) / 3600, (s % 3600) / 60);
    if d > 0 {
        format!("{d} 天 {h} 时")
    } else if h > 0 {
        format!("{h} 时 {m} 分")
    } else {
        format!("{m} 分")
    }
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

/// 解析 Windows 进程列表（`Win32_PerfFormattedData_PerfProc_Process` CSV）。
///
/// 列：Node,IDProcess,Name,PercentProcessorTime,WorkingSet
/// - `PercentProcessorTime` 是**单核相对**百分比（与 ps 的 %CPU 同语义，多线程可超 100）
/// - `Name` 可能带 `#1` 后缀（同名进程重复），去掉后便于图标匹配
fn parse_processes_windows(stdout: &str, mem_total: u64) -> Vec<ProcessInfo> {
    let sec = parse_sections(stdout);

    // CPU%：仅 PerfFormattedData 有，按 PID 建索引
    let mut cpu_of: std::collections::HashMap<u32, f64> = std::collections::HashMap::new();
    if let Some(cpu_sec) = sec.get("PROCCPU") {
        for row in parse_wmic_csv(cpu_sec) {
            if let (Some(pid), Some(pct)) = (row.get("IDProcess"), row.get("PercentProcessorTime")) {
                if let (Ok(pid), Ok(pct)) = (pid.parse::<u32>(), pct.parse::<f64>()) {
                    cpu_of.insert(pid, pct);
                }
            }
        }
    }

    // 全量进程列表：优先 PROCLIST 段；没有段头时把整段当作 CSV（单测/兼容）
    let list_text = sec.get("PROCLIST").map(|s| s.as_str()).unwrap_or(stdout);
    let mut procs = Vec::new();
    for row in parse_wmic_csv(list_text) {
        let (Some(pid_s), Some(name)) = (row.get("ProcessId"), row.get("Name")) else { continue };
        let pid: u32 = pid_s.parse().unwrap_or(0);
        let cpu = cpu_of.get(&pid).copied().unwrap_or(0.0);
        let rss: u64 = row.get("WorkingSetSize").and_then(|s| s.parse().ok()).unwrap_or(0);
        // 跳过节道进程与 _Total 汇总
        if pid == 0 || name.eq_ignore_ascii_case("_Total") || name.eq_ignore_ascii_case("Idle") {
            continue;
        }
        // 去掉重复实例后缀 #N
        let clean = match name.rfind('#') {
            Some(i) if name[i + 1..].chars().all(|c| c.is_ascii_digit()) => name[..i].to_string(),
            _ => name.clone(),
        };
        let mem = if mem_total > 0 { rss as f64 / mem_total as f64 * 100.0 } else { 0.0 };
        procs.push(ProcessInfo {
            pid,
            // Windows 下拿用户名需要额外 WMI 查询，用量不值这个开销
            user: String::new(),
            cpu,
            mem,
            rss,
            command: name.clone(),
            name: clean,
        });
    }
    procs.sort_by(|a, b| b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal));
    // 不截断：面板自带滚动区。Windows 机器常有 140+ 进程，
    // 截到 80 会让人觉得「进程显示不全」。
    procs
}

/// 解析 Windows 逻辑盘（`wmic logicaldisk` CSV）。
/// DriveType 2=可移动 3=本地 4=网络 5=光驱；只保留 2/3/4 且有容量的。
fn parse_disks_windows(stdout: &str) -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    for row in parse_wmic_csv(stdout) {
        let (Some(id), Some(free), Some(size)) =
            (row.get("DeviceID"), row.get("FreeSpace"), row.get("Size"))
        else {
            continue;
        };
        let drive_type: u32 = row.get("DriveType").and_then(|s| s.parse().ok()).unwrap_or(0);
        if !matches!(drive_type, 2 | 3 | 4) {
            continue;
        }
        let (Ok(total), Ok(avail)) = (size.parse::<u64>(), free.parse::<u64>()) else { continue };
        if total == 0 {
            continue;
        }
        let used = total.saturating_sub(avail);
        disks.push(DiskInfo {
            filesystem: row
                .get("FileSystem")
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| "-".into()),
            // Windows 没有单独挂载点，盘符就是挂载点
            mount: format!("{}\\", id.trim_end_matches('\\')),
            total,
            used,
            avail,
            percent: used as f64 / total as f64 * 100.0,
        });
    }
    disks
}

/// 解析 macOS `df -Pk` 输出（列同 Linux `df -P -B1`，单位是 1K 块）。
fn parse_disks_darwin(stdout: &str) -> Vec<DiskInfo> {
    let mut disks = Vec::new();
    for line in stdout.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 6 {
            continue;
        }
        let fs = f[0];
        if fs.starts_with("devfs") || fs.starts_with("map ") || fs == "//" {
            continue;
        }
        let (Ok(blocks), Ok(used_k)) = (f[1].parse::<u64>(), f[2].parse::<u64>()) else { continue };
        let (Ok(avail_k), Ok(pct)) = (f[3].parse::<u64>(), f[4].trim_end_matches('%').parse::<f64>()) else { continue };
        if blocks == 0 {
            continue;
        }
        // 挂载点可能带空格（如 "/System/Volumes/Data"），从第 6 列起拼回去
        let mount = f[5..].join(" ");
        disks.push(DiskInfo {
            filesystem: fs.rsplit('/').next().unwrap_or(fs).to_string(),
            mount,
            total: blocks * 1024,
            used: used_k * 1024,
            avail: avail_k * 1024,
            percent: pct,
        });
    }
    disks
}

/// 解析 macOS `ifconfig` 输出 → { 接口名: IPv4/前缀长度 }。
/// 形如：
///   en0: flags=8863<UP,BROADCAST,...> mtu 1500
///       inet 192.168.1.5 netmask 0xffffff00 broadcast 192.168.1.255
fn parse_ifconfig(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut cur: Option<String> = None;
    for line in text.lines() {
        if !line.starts_with([' ', '\t']) {
            // 接口头行：en0: flags=...
            if let Some((name, _)) = line.split_once(':') {
                cur = Some(name.trim().to_string());
            }
            continue;
        }
        let t = line.trim();
        if let (Some(name), Some(rest)) = (&cur, t.strip_prefix("inet ")) {
            let mut it = rest.split_whitespace();
            let ip = it.next().unwrap_or("");
            let mut bits: u32 = 32;
            if let Some(idx) = rest.find("netmask ") {
                let hex = rest[idx + 8..].split_whitespace().next().unwrap_or("");
                if let Ok(v) = u32::from_str_radix(hex.trim_start_matches("0x"), 16) {
                    bits = v.count_ones();
                }
            }
            let _ = it;
            if !ip.is_empty() && !map.contains_key(name) {
                map.insert(name.clone(), format!("{ip}/{bits}"));
            }
        }
    }
    map
}

/// 解析 `ipconfig` 输出 → { 适配器名: IPv4/CIDR }。
///
/// 注意 ipconfig 里 `IPv4 Address` 在 `Subnet Mask` **之前**，
/// 所以先缓存地址，等掩码到了再拼 CIDR。
fn parse_ipconfig(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut cur: Option<String> = None;
    let mut pending_ip: Option<String> = None;
    let mut pending_mask: Option<String> = None;

    let flush = |map: &mut std::collections::HashMap<String, String>,
                 cur: &Option<String>,
                 ip: &mut Option<String>,
                 mask: &mut Option<String>| {
        if let (Some(name), Some(addr)) = (cur, ip.take()) {
            let val = match mask.take() {
                Some(m) => format!("{addr}/{}", mask_bits(&m)),
                None => addr,
            };
            map.insert(name.clone(), val);
        }
        *mask = None;
    };

    for line in text.lines() {
        let line = line.trim();
        // 适配器标题行通常是「... adapter <名字>:」
        if line.ends_with(':') && (line.contains("adapter") || line.contains("适配器")) {
            flush(&mut map, &cur, &mut pending_ip, &mut pending_mask);
            cur = Some(line.trim_end_matches(':').to_string());
            continue;
        }
        if cur.is_none() {
            continue;
        }
        let Some((key, val)) = line.split_once(':') else { continue };
        let val = val.trim();
        if val.is_empty() {
            continue;
        }
        if key.contains("IPv4") {
            pending_ip = Some(val.to_string());
        } else if key.contains("Subnet Mask") || key.contains("子网掩码") {
            pending_mask = Some(val.to_string());
            // 掩码到了，立即拼成 CIDR
            if let (Some(name), Some(addr)) = (&cur, pending_ip.take()) {
                let v = match pending_mask.take() {
                    Some(m) => format!("{addr}/{}bit", mask_bits(&m)),
                    None => addr,
                };
                map.insert(name.clone(), v);
            }
        }
    }
    flush(&mut map, &cur, &mut pending_ip, &mut pending_mask);
    map
}

/// `255.255.255.0` → `24`
fn mask_bits(mask: &str) -> u32 {
    mask.split('.')
        .filter_map(|o| o.parse::<u32>().ok())
        .map(|o| o.count_ones())
        .sum()
}

/// `wmic ... /value` 输出解析：返回某 key 的所有值
fn wmic_values(sec: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key}=");
    sec.lines()
        .filter_map(|l| l.trim().strip_prefix(&prefix))
        .map(|s| s.trim().to_string())
        .collect()
}

/// `wmic ... /value` 取第一个非空值
fn wmic_first(sec: &str, key: &str) -> Option<String> {
    wmic_values(sec, key).into_iter().find(|s| !s.is_empty())
}

/// 解析 `wmic ... /format:csv`：首行是表头，按列名索引，容忍缺列/空行。
fn parse_wmic_csv(sec: &str) -> Vec<std::collections::HashMap<String, String>> {
    let mut out = Vec::new();
    let mut header: Option<Vec<String>> = None;
    for line in sec.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let cols: Vec<String> = line.split(',').map(|s| s.trim().to_string()).collect();
        match &header {
            None => header = Some(cols),
            Some(h) => {
                if cols.len() != h.len() {
                    continue;
                }
                out.push(h.iter().cloned().zip(cols).collect());
            }
        }
    }
    out
}

/// `20241105054236.097029+480` → 距当前时刻的秒数。
///
/// WMI 的 DMTF 日期时间：前 14 位 YYYYMMDDHHMMSS，可选微秒，
/// 尾部 ±NNN 是相对 UTC 的**分钟**偏移。
fn parse_wmi_datetime(v: &str) -> Option<f64> {
    let v = v.trim();
    let base: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
    if base.len() < 14 {
        return None;
    }
    let naive = chrono::NaiveDateTime::parse_from_str(&base[..14], "%Y%m%d%H%M%S").ok()?;
    // 尾部的时区偏移（分钟）
    let rest = &v[base.len()..];
    let tz = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let sign = if tz.starts_with('-') { -1i64 } else { 1 };
    let tz_min: i64 = tz.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0) * sign;
    // naive 是「当地时刻」，减掉偏移得到 UTC
    let boot_utc = naive - chrono::Duration::minutes(tz_min);
    let secs = (chrono::Utc::now().naive_utc() - boot_utc).num_seconds();
    Some(secs.max(0) as f64)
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

/// 温度类别排序：CPU / GPU / 磁盘 / 其他
fn temp_kind_rank(kind: TempKind) -> u8 {
    match kind {
        TempKind::Cpu => 0,
        TempKind::Gpu => 1,
        TempKind::Disk => 2,
        TempKind::Other => 3,
    }
}

/// 按芯片 / 传感器标签粗略归类温度来源
fn classify_temp(chip: &str, label: &str, extra: &str) -> TempKind {
    let s = format!("{chip} {label} {extra}").to_lowercase();
    if s.contains("nvme")
        || s.contains("drivetemp")
        || s.contains("composite")
        || s.contains("disk")
        || s.contains("ssd")
        || s.contains("hdd")
        || s.contains("sata")
        || s.contains("sas")
    {
        TempKind::Disk
    } else if s.contains("amdgpu")
        || s.contains("nouveau")
        || s.contains("radeon")
        || s.contains("nvidia")
        || s.contains("gpu")
        || s.contains("junction")
        || s.contains("edge")
    {
        TempKind::Gpu
    } else if s.contains("coretemp")
        || s.contains("k10temp")
        || s.contains("zenpower")
        || s.contains("cpu")
        || s.contains("pkg")
        || s.contains("package")
        || s.contains("tctl")
        || s.contains("tdie")
        || s.contains("peci")
        || s.contains("soc_thermal")
        || s.contains("soc-thermal")
        || s.contains("cortex")
        || s.contains("core ")
    {
        TempKind::Cpu
    } else {
        TempKind::Other
    }
}

/// 解析 Linux 温度段：`source|chip|label|raw|extra`
///
/// - hwmon / thermal_zone 原始值为毫摄氏度
/// - nvidia-smi 直接为摄氏度
fn parse_temps(text: &str) -> Vec<TempSensor> {
    let mut out: Vec<TempSensor> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.splitn(5, '|').map(str::trim).collect();
        if f.len() < 4 {
            continue;
        }
        let (kind, name, temp) = match f[0] {
            "nvidia" => {
                let Ok(t) = f[3].parse::<f64>() else { continue };
                let idx = if f[1].is_empty() { "0" } else { f[1] };
                let name = if f[2].is_empty() {
                    format!("GPU {idx}")
                } else {
                    format!("GPU {idx} ({})", f[2])
                };
                (TempKind::Gpu, name, t)
            }
            "hwmon" => {
                let Ok(raw) = f[3].parse::<f64>() else { continue };
                let chip = f[1];
                let label = f[2];
                let extra = f.get(4).copied().unwrap_or("");
                let kind = classify_temp(chip, label, extra);
                let name = if !extra.is_empty() && !label.is_empty() {
                    format!("{extra} {label}")
                } else if !label.is_empty() {
                    label.to_string()
                } else if !extra.is_empty() {
                    extra.to_string()
                } else if !chip.is_empty() {
                    chip.to_string()
                } else {
                    "hwmon".to_string()
                };
                (kind, name, raw / 1000.0)
            }
            "thermal" => {
                let Ok(raw) = f[3].parse::<f64>() else { continue };
                let typ = f[1];
                let kind = classify_temp(typ, "", "");
                let name = if typ.is_empty() { "thermal".to_string() } else { typ.to_string() };
                (kind, name, raw / 1000.0)
            }
            _ => continue,
        };
        if !temp.is_finite() || temp < 0.0 || temp > 150.0 {
            continue;
        }
        out.push(TempSensor { kind, name, temp });
    }

    // 有 Package/Tctl/Tdie 等汇总温度时，去掉逐核心的 Core N 读数，避免刷屏
    let has_cpu_summary = out.iter().any(|s| {
        s.kind == TempKind::Cpu && {
            let n = s.name.to_lowercase();
            n.contains("package")
                || n.contains("tctl")
                || n.contains("tdie")
                || n.contains("cpu")
                || n.contains("soc")
        }
    });
    if has_cpu_summary {
        out.retain(|s| !(s.kind == TempKind::Cpu && s.name.to_lowercase().starts_with("core ")));
    }

    out.sort_by(|a, b| {
        temp_kind_rank(a.kind)
            .cmp(&temp_kind_rank(b.kind))
            .then_with(|| b.temp.partial_cmp(&a.temp).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.name.cmp(&b.name))
    });
    out.dedup_by(|a, b| a.kind == b.kind && a.name == b.name);
    out
}

/// 解析 Windows `MSAcpi_ThermalZoneTemperature`（单位 0.1K）
fn parse_windows_temps(text: &str) -> Vec<TempSensor> {
    let mut out = Vec::new();
    for row in parse_wmic_csv(text) {
        let Some(raw) = row
            .get("CurrentTemperature")
            .and_then(|s| s.trim().parse::<f64>().ok())
        else {
            continue;
        };
        if !(1.0..=5000.0).contains(&raw) {
            continue;
        }
        let temp = raw / 10.0 - 273.15;
        if !temp.is_finite() || !(0.0..=150.0).contains(&temp) {
            continue;
        }
        let inst = row.get("InstanceName").map(|s| s.trim()).unwrap_or("");
        let short = inst
            .rsplit(|c| c == '\\' || c == '/')
            .next()
            .unwrap_or(inst);
        let kind = classify_temp(inst, "", "");
        let name = if short.is_empty() {
            "ACPI 温度".to_string()
        } else {
            format!("ACPI {short}")
        };
        out.push(TempSensor { kind, name, temp });
    }
    out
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

    /// 真实 macOS 12 采集输出（已脱敏）
    const MAC_COLLECT: &str = include_str!("../../tests/fixtures/mac_collect_darwin.txt");

    #[test]
    fn test_parse_darwin_sample() {
        let sec = parse_sections(MAC_COLLECT);
        for k in ["DCPU", "DMEM", "DUP", "DPROC", "DTCP", "DNET"] {
            assert!(sec.contains_key(k), "缺少段 {k}");
        }

        // 用真实的 collect 结果跑一遍解析（构造一个 Collector）
        let mut c = MonitorCollector::new(4);
        let mut sample = MonitorSample::default();
        c.parse_darwin_sample(&sec, 1.0, &mut sample);
        assert!(sample.cpu > 0.0 && sample.cpu <= 100.0, "CPU 应在 0-100: {}", sample.cpu);
        assert_eq!(sample.mem_total, 17179869184, "16 GB");
        assert!(sample.mem_used > 0 && sample.mem_used < sample.mem_total);
        assert!(sample.load1 > 0.0 || sample.load5 > 0.0, "应解析出负载");
        assert!(sample.proc_count > 100, "进程数: {}", sample.proc_count);
        // en0 必须出现且有字节数（不能被 lo0 那种空 Address 行格式带偏）
        let en0 = c.history.interfaces.iter().find(|i| i.name == "en0").expect("应有 en0");
        assert!(en0.rx_total > 0 && en0.tx_total > 0, "en0 字节数应非零");
        assert!(en0.rx_packets > 0);
        assert!(c.history.interfaces.iter().all(|i| !i.name.starts_with("lo")));
    }

    #[test]
    fn test_parse_disks_darwin() {
        let out = "Filesystem     1024-blocks     Used Available Capacity  Mounted on\n\
/dev/disk1s5s1   244912536 15056848 137724364    10%    /\n\
devfs                  189      189         0   100%    /dev\n\
/dev/disk1s1     244912536 89500000 137724364    40%    /System/Volumes/Data\n";
        let disks = parse_disks_darwin(out);
        assert_eq!(disks.len(), 2, "devfs 应被过滤: {disks:?}");
        assert_eq!(disks[0].mount, "/");
        assert_eq!(disks[0].filesystem, "disk1s5s1");
        assert_eq!(disks[0].total, 244912536 * 1024);
        assert_eq!(disks[0].avail, 137724364 * 1024);
        assert!((disks[0].percent - 10.0).abs() < 0.01);
        assert_eq!(disks[1].mount, "/System/Volumes/Data");
    }

    #[test]
    fn test_parse_ifconfig_darwin() {
        let text = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384\n\
\tinet 127.0.0.1 netmask 0xff000000 \n\
\tinet6 ::1 prefixlen 128 \n\
en0: flags=8863<UP,BROADCAST,SMART,RUNNING> mtu 1500\n\
\toptions=400<CHANNEL_IO>\n\
\tinet 192.168.50.107 netmask 0xffffff00 broadcast 192.168.50.255\n";
        let map = parse_ifconfig(text);
        assert_eq!(map.get("lo0").map(|s| s.as_str()), Some("127.0.0.1/8"));
        assert_eq!(map.get("en0").map(|s| s.as_str()), Some("192.168.50.107/24"));
    }

    /// 真实 Windows Server 2008 R2 采集输出（已脱敏：公网 IP → RFC5737）
    const WIN_COLLECT: &str = include_str!("../../tests/fixtures/win_collect_server2008.txt");

    #[test]
    fn test_parse_windows_sample() {
        let sec = parse_sections(WIN_COLLECT);
        // 各段都解析出来了
        for k in ["WINCPU", "WINMEM", "WINPROC", "WINTCP", "WINNET", "WINDISKIO"] {
            assert!(sec.contains_key(k), "缺少段 {k}");
        }

        // CPU 百分比
        let load = wmic_values(sec.get("WINCPU").unwrap(), "LoadPercentage");
        assert!(!load.is_empty(), "应能读到 LoadPercentage");
        let v: f64 = load[0].parse().unwrap();
        assert!((0.0..=100.0).contains(&v), "CPU 负载应在 0-100: {v}");

        // 内存：KB → bytes；uptime 与内存同一次 wmic 调用
        let mem_sec = sec.get("WINMEM").unwrap();
        let total: u64 = wmic_first(mem_sec, "TotalVisibleMemorySize").unwrap().parse().unwrap();
        let free: u64 = wmic_first(mem_sec, "FreePhysicalMemory").unwrap().parse().unwrap();
        assert!(total > free && free > 0, "总内存应大于空闲");
        assert_eq!(total, 16776696, "16GB 机器（KB）");

        // 运行时长：LastBootUpTime → 秒
        let boot = wmic_first(mem_sec, "LastBootUpTime").expect("WINMEM 段应有 LastBootUpTime");
        let up = parse_wmi_datetime(&boot).expect("应能解析 WMI 时间");
        assert!(up > 0.0, "运行时长应为正: {up}");

        // 进程数 / TCP 连接数
        let procs = sec.get("WINPROC").unwrap()
            .lines().filter(|l| l.trim_start().starts_with("ProcessId=")).count();
        assert!(procs > 20, "进程数偏少: {procs}");
        let tcp = sec.get("WINTCP").unwrap()
            .lines().filter(|l| l.contains("ESTABLISHED")).count();
        assert!(tcp > 0, "应有已建立连接");

        // 网络：累计字节数，能按列名取到
        let nics = parse_wmic_csv(sec.get("WINNET").unwrap());
        assert!(!nics.is_empty(), "应至少有一块网卡");
        let first = &nics[0];
        assert!(first.contains_key("Name"), "网络 CSV 应有 Name 列");
        let rx: u64 = first["BytesReceivedPersec"].parse().unwrap();
        assert!(rx > 0, "累计接收字节应为正: {rx}");

        // 磁盘 IO：_Total 与各盘重复，解析时需跳过
        let disks = parse_wmic_csv(sec.get("WINDISKIO").unwrap());
        assert!(disks.iter().any(|d| d["Name"] == "_Total"), "原始数据应含 _Total");
        assert!(disks.iter().any(|d| d["Name"] == "C:"), "应含 C: 盘");
    }

    #[test]
    fn test_parse_wmi_datetime() {
        // 20241105054236.097029+480 = 2024-11-05 05:42:36 在 UTC+8
        let secs = parse_wmi_datetime("20241105054236.097029+480").expect("应能解析");
        assert!(secs > 0.0, "过去的时间点应得到正的秒数");
        // 解析结果应与「当前时间 - 该时刻」一致（容差 60 秒）
        let expect = chrono::Utc::now().naive_utc()
            - (chrono::NaiveDateTime::parse_from_str("20241105054236", "%Y%m%d%H%M%S").unwrap()
                - chrono::Duration::minutes(480));
        let diff = (secs - expect.num_seconds() as f64).abs();
        assert!(diff < 60.0, "运行时长偏差过大: {secs} vs {}", expect.num_seconds());
        // 非法输入不 panic
        assert!(parse_wmi_datetime("").is_none());
        assert!(parse_wmi_datetime("abc").is_none());
    }

    #[test]
    fn test_parse_disks_windows() {
        let csv = "\nNode,DeviceID,DriveType,FileSystem,FreeSpace,Size\n\
HOST,C:,3,NTFS,95924269056,322119397376\n\
HOST,D:,5,,,\n\
HOST,E:,2,FAT32,1000,2000\n";
        let disks = parse_disks_windows(csv);
        // 光驱 DriveType=5 且无容量 → 跳过
        assert_eq!(disks.len(), 2, "应只保留本地盘和可移动盘: {disks:?}");
        assert_eq!(disks[0].mount, "C:\\", "盘符就是挂载点，补一个反斜杠");
        assert_eq!(disks[0].filesystem, "NTFS");
        assert_eq!(disks[0].total, 322119397376);
        assert_eq!(disks[0].avail, 95924269056);
        assert_eq!(disks[0].used, 322119397376 - 95924269056);
    }

    #[test]
    fn test_parse_processes_windows() {
        // 全量列表来自 wmic process；CPU% 来自 PerfFormattedData（只覆盖部分进程）
        let raw = "===PROCLIST===\n\n\
Node,Name,ProcessId,WorkingSetSize\n\
HOST,System,4,188416\n\
HOST,Idle,0,24576\n\
HOST,BvSshServer.exe,49248,5000000\n\
HOST,wps,1234,1312313344\n\
HOST,Alien.exe,7777,8192\n\
===PROCCPU===\n\n\
Node,IDProcess,PercentProcessorTime\n\
HOST,4,0\n\
HOST,49248,12\n\
HOST,1234,3\n\
===END===\n";
        let procs = parse_processes_windows(raw, 16 * 1024 * 1024 * 1024);
        // Idle(pid 0) 跳过
        assert!(procs.iter().all(|p| p.pid != 0), "不应包含 Idle");
        let ssh = procs.iter().find(|p| p.name == "BvSshServer.exe").expect("应有 BvSshServer");
        assert_eq!(ssh.cpu, 12.0, "CPU% 应来自 PROCCPU 段");
        assert_eq!(ssh.rss, 5000000, "内存应来自 PROCLIST 段");
        assert!(ssh.mem > 0.0 && ssh.mem < 1.0, "5MB/16GB 应远小于 1%: {}", ssh.mem);

        // 关键：PerfFormattedData 没覆盖到的进程也必须出现在列表里（CPU 记 0）
        let alien = procs.iter().find(|p| p.pid == 7777).expect("Perf 未覆盖的进程也应列出");
        assert_eq!(alien.cpu, 0.0);
        assert_eq!(alien.name, "Alien.exe");

        // 按 CPU 降序
        assert!(procs[0].cpu >= procs[procs.len() - 1].cpu);
    }

    #[test]
    fn test_parse_processes_windows_strips_suffix() {
        // Perf 数据里同名进程带 #N；PROCLIST 里不带，这里校验 #N 去后缀仍然生效
        let raw = "===PROCLIST===\nNode,Name,ProcessId,WorkingSetSize\nHOST,wps#1,1234,100\n===END===\n";
        let procs = parse_processes_windows(raw, 1024);
        assert_eq!(procs[0].name, "wps", "应去掉 #1 后缀");
    }

    #[test]
    fn test_mask_bits() {
        assert_eq!(mask_bits("255.255.255.0"), 24);
        assert_eq!(mask_bits("255.255.0.0"), 16);
        assert_eq!(mask_bits("255.255.255.255"), 32);
        assert_eq!(mask_bits("0.0.0.0"), 0);
    }

    #[test]
    fn test_parse_ipconfig() {
        let text = "\r\nWindows IP Configuration\r\n\r\n\
Ethernet adapter \u{672c}\u{5730}\u{8fde}\u{63a5}:\r\n\r\n\
   Connection-specific DNS Suffix  . : \r\n\
   IPv4 Address. . . . . . . . . . . : 10.0.1.5\r\n\
   Subnet Mask . . . . . . . . . . . : 255.255.255.0\r\n\
   Default Gateway . . . . . . . . . : 10.0.1.1\r\n";
        let map = parse_ipconfig(text);
        assert_eq!(map.len(), 1);
        let (name, cidr) = map.iter().next().unwrap();
        assert!(name.contains("adapter"), "适配器名: {name}");
        assert_eq!(cidr, "10.0.1.5/24bit");
    }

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
    fn test_proc_script_not_truncated() {
        // 必须输出全量进程：按 CPU 排序后再 head 会截掉低 CPU 服务（如 canal）
        assert!(!PROC_SCRIPT.contains("head"), "PROC_SCRIPT 不应截断进程列表");
        assert!(PROC_SCRIPT.contains("ps -eo pid,user,pcpu,pmem,rss,args"));
    }

    #[test]
    fn test_parse_processes_empty_and_short_lines() {
        assert!(parse_processes("").is_empty());
        assert!(parse_processes("  PID USER     %CPU %MEM   RSS COMMAND\n").is_empty());
        // 列数不足的行应跳过
        assert!(parse_processes("header\n1 root 0.0\n").is_empty());
    }
    #[test]
    fn test_parse_temps() {
        let text = "hwmon|coretemp|Package id 0|52000|\n\
hwmon|coretemp|Core 0|48000|\n\
hwmon|nvme|Composite|39000|Samsung SSD 980\n\
hwmon|amdgpu|edge|61000|\n\
thermal|x86_pkg_temp||52000|\n\
nvidia|0|NVIDIA A100|45|\n";
        let temps = parse_temps(text);
        assert!(temps.iter().any(|t| t.kind == TempKind::Cpu && (t.temp - 52.0).abs() < 0.01));
        assert!(temps.iter().any(|t| t.kind == TempKind::Gpu && (t.temp - 45.0).abs() < 0.01));
        assert!(temps.iter().any(|t| t.kind == TempKind::Disk && (t.temp - 39.0).abs() < 0.01));
        // 有 Package 汇总时不应保留 Core 0
        assert!(!temps.iter().any(|t| t.name == "Core 0"));
    }

}
