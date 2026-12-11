//! IP 归属地离线查询（兼容 FinalShell 的 ipdata.dat 格式）。
//!
//! 文件结构（实测逆向）：
//! - `[0..4]`  u32 LE：索引区起始偏移（= 数据区结束）
//! - 数据区：记录链，节点标签
//!   - `0xFF` + 3 字节大端 IP 高位 + 1 字节类型 + 3 字节 LE 引用（共 8 字节）
//!     结束 IP = (b3<<24)|(b2<<16)|(b1<<8)|0xFF；命中则跳转到引用
//!   - `0x02` + 3 字节 LE 引用：指向「国家字符串引用 + 地区链」块
//!   - `0x01` + 3 字节 LE 引用：间接跳转
//!   - 其它：GBK 字符串，NUL 结尾
//! - 索引区：每条 7 字节 = 4 字节反序 IP（b3.b2.b1.b0 → b0.b1.b2.b3）+ 3 字节 LE 数据偏移
//!
//! 未提供数据库时回退到内置的私网/保留网段判定，不影响其它功能。

use std::path::Path;
use std::sync::OnceLock;

/// 查询结果
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IpLocation {
    /// 国家/地区中文名（如「中国」「美国」），未知为空
    pub country: String,
    /// 省市（如「天津市 天津市」）
    pub region: String,
    /// 运营商（如「中国联通」）
    pub isp: String,
}

impl IpLocation {
    /// 对齐 Java 版「位置」列：国家 省市 运营商
    pub fn display(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if !self.country.is_empty() {
            parts.push(&self.country);
        }
        if !self.region.is_empty() {
            parts.push(&self.region);
        }
        if !self.isp.is_empty() {
            parts.push(&self.isp);
        }
        parts.join(" ")
    }
}

pub struct IpDb {
    data: Vec<u8>,
    index_off: usize,
    index_len: usize,
}

/// 全局库（懒加载一次）
static DB: OnceLock<Option<IpDb>> = OnceLock::new();

/// 候选路径：配置目录 → 程序目录 → FinalShell 安装目录
fn candidate_paths() -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    if let Some(cfg) = dirs::config_dir() {
        v.push(cfg.join("finalshell-rs").join("ipdata.dat"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join("ipdata.dat"));
        }
    }
    for p in ["E:/finalshell/ipdata.dat", "C:/finalshell/ipdata.dat", "D:/finalshell/ipdata.dat"] {
        v.push(std::path::PathBuf::from(p));
    }
    v
}

/// 初始化（后台调用，避免阻塞 UI）
pub fn warm_up() {
    std::thread::spawn(|| {
        let _ = DB.get_or_init(|| {
            for p in candidate_paths() {
                if p.exists() {
                    if let Ok(db) = IpDb::open(&p) {
                        log::info!("IP 归属地库已加载: {}", p.display());
                        return Some(db);
                    }
                }
            }
            None
        });
    });
}

/// 是否已加载真实库
pub fn is_loaded() -> bool {
    DB.get().map(|o| o.is_some()).unwrap_or(false)
}

/// 查询 IP 归属地。无库时给出私网/保留地址的内置判定。
pub fn lookup(ip: &str) -> IpLocation {
    if let Some(Some(db)) = DB.get() {
        if let Some(loc) = db.lookup(ip) {
            return loc;
        }
    }
    builtin(ip)
}

/// 内置判定：私网 / 回环 / 保留
fn builtin(ip: &str) -> IpLocation {
    let oct: Vec<u8> = ip.split('.').filter_map(|s| s.parse().ok()).collect();
    if oct.len() != 4 {
        return IpLocation { country: "IPv6".into(), ..Default::default() };
    }
    let (a, b) = (oct[0], oct[1]);
    let region = match (a, b) {
        (127, _) => "回环地址",
        (10, _) | (192, 168) | (172, 16..=31) => "本地局域网",
        (169, 254) => "链路本地",
        (100, 64..=127) => "运营商级 NAT",
        (0, _) | (255, _) => "保留地址",
        (224..=239, _) => "组播地址",
        _ => "",
    };
    if region.is_empty() {
        IpLocation::default()
    } else {
        IpLocation { country: region.to_string(), ..Default::default() }
    }
}

impl IpDb {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let data = std::fs::read(path)?;
        anyhow::ensure!(data.len() > 16, "IP 库过小");
        let index_off = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
        anyhow::ensure!(index_off < data.len(), "IP 库索引偏移非法");
        let index_len = (data.len() - index_off) / 7;
        anyhow::ensure!(index_len > 0, "IP 库索引为空");
        Ok(Self { data, index_off, index_len })
    }

    /// 索引键：4 字节按反序解释为 IP 整数
    #[inline]
    fn key(&self, i: usize) -> u32 {
        let o = self.index_off + i * 7;
        let b = &self.data[o..o + 4];
        ((b[3] as u32) << 24) | ((b[2] as u32) << 16) | ((b[1] as u32) << 8) | b[0] as u32
    }

    #[inline]
    fn ref24(&self, q: usize) -> usize {
        let b = &self.data[q..q + 3];
        b[0] as usize | ((b[1] as usize) << 8) | ((b[2] as usize) << 16)
    }

    fn cstr(&self, p: usize) -> String {
        if p >= self.data.len() {
            return String::new();
        }
        let end = self.data[p..].iter().position(|&b| b == 0).map(|i| p + i).unwrap_or(self.data.len());
        let bytes = &self.data[p..end];
        // GBK → String
        let (cow, _, _) = encoding_rs::GBK.decode(bytes);
        cow.into_owned()
    }

    /// 地区链：命中即返回字符串
    fn region_chain(&self, mut q: usize, ip: u32) -> String {
        for _ in 0..4096 {
            if q >= self.data.len() {
                return String::new();
            }
            match self.data[q] {
                0xFF => {
                    if q + 8 > self.data.len() {
                        return String::new();
                    }
                    let end = ((self.data[q + 3] as u32) << 24)
                        | ((self.data[q + 2] as u32) << 16)
                        | ((self.data[q + 1] as u32) << 8)
                        | 0xFF;
                    let typ = self.data[q + 4];
                    let r = self.ref24(q + 5);
                    if ip <= end {
                        if typ == 1 {
                            return self.cstr(r);
                        }
                        q = r;
                        continue;
                    }
                    q += 8;
                }
                0x01 | 0x02 => {
                    if q + 4 > self.data.len() {
                        return String::new();
                    }
                    q = self.ref24(q + 1);
                }
                _ => return self.cstr(q),
            }
        }
        String::new()
    }

    pub fn lookup(&self, ip: &str) -> Option<IpLocation> {
        let oct: Vec<u32> = ip.split('.').filter_map(|s| s.parse().ok()).collect();
        if oct.len() != 4 {
            return None;
        }
        let ipn = (oct[0] << 24) | (oct[1] << 16) | (oct[2] << 8) | oct[3];
        // 二分：最大的 key <= ip
        let (mut lo, mut hi) = (0usize, self.index_len - 1);
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            if self.key(mid) <= ipn {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let off = self.index_off + lo * 7;
        let mut q = self.ref24(off + 4);
        for _ in 0..4096 {
            if q >= self.data.len() {
                return None;
            }
            match self.data[q] {
                0xFF => {
                    if q + 8 > self.data.len() {
                        return None;
                    }
                    let end = ((self.data[q + 3] as u32) << 24)
                        | ((self.data[q + 2] as u32) << 16)
                        | ((self.data[q + 1] as u32) << 8)
                        | 0xFF;
                    let typ = self.data[q + 4];
                    let r = self.ref24(q + 5);
                    if ipn <= end {
                        if typ == 2 {
                            return Some(self.pair(r, ipn));
                        }
                        q = r;
                        continue;
                    }
                    q += 8;
                }
                0x02 => return Some(self.pair(q, ipn)),
                0x01 => {
                    if q + 4 > self.data.len() {
                        return None;
                    }
                    q = self.ref24(q + 1);
                }
                _ => {
                    // 直接是国家字符串
                    let s = self.cstr(q);
                    return Some(parse_country(&s));
                }
            }
        }
        None
    }

    /// `[02 countryRef][地区链…]`
    fn pair(&self, p: usize, ip: u32) -> IpLocation {
        if p + 4 >= self.data.len() || self.data[p] != 0x02 {
            return IpLocation::default();
        }
        let cref = self.ref24(p + 1);
        let country_raw = self.cstr(cref);
        let region_raw = self.region_chain(p + 4, ip);
        let mut loc = parse_country(&country_raw);
        loc.region = parse_region(&region_raw);
        loc
    }
}

/// "亚洲|中国|China|CN|+86|中国联通" → 国家 + 运营商
fn parse_country(s: &str) -> IpLocation {
    let f: Vec<&str> = s.split('|').collect();
    let pick = |i: usize| -> String {
        f.get(i).map(|x| x.trim()).filter(|x| !x.is_empty() && *x != "*").unwrap_or("").to_string()
    };
    IpLocation { country: pick(1), isp: pick(5), region: String::new() }
}

/// "天津市|天津市|*|120000|…" → "天津市 天津市"（省市相同则只留一个）
fn parse_region(s: &str) -> String {
    let f: Vec<&str> = s.split('|').collect();
    let prov = f.first().map(|x| x.trim()).filter(|x| !x.is_empty() && *x != "*").unwrap_or("");
    let city = f.get(1).map(|x| x.trim()).filter(|x| !x.is_empty() && *x != "*").unwrap_or("");
    let dist = f.get(2).map(|x| x.trim()).filter(|x| !x.is_empty() && *x != "*").unwrap_or("");
    let mut parts: Vec<&str> = Vec::new();
    if !prov.is_empty() {
        parts.push(prov);
    }
    if !city.is_empty() && city != prov {
        parts.push(city);
    }
    if !dist.is_empty() && dist != city && dist != prov {
        parts.push(dist);
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_country_region() {
        let c = parse_country("亚洲|中国|China|CN|+86|中国联通");
        assert_eq!(c.country, "中国");
        assert_eq!(c.isp, "中国联通");
        assert_eq!(parse_region("天津市|天津市|*|120000|120000|*|49.4|127.3"), "天津市");
        assert_eq!(parse_region("湖南省|长沙市|*|430000"), "湖南省 长沙市");
        assert_eq!(parse_region("天津市|天津市|滨海新区|120000"), "天津市 滨海新区");
        assert_eq!(parse_region("*|*|*|*"), "");
        let loc = IpLocation { country: "中国".into(), region: "天津市".into(), isp: "中国联通".into() };
        assert_eq!(loc.display(), "中国 天津市 中国联通");
    }

    #[test]
    fn test_builtin_private() {
        assert_eq!(builtin("127.0.0.1").country, "回环地址");
        assert_eq!(builtin("172.27.39.157").country, "本地局域网");
        assert_eq!(builtin("10.0.1.2").country, "本地局域网");
        assert_eq!(builtin("192.168.1.1").country, "本地局域网");
        assert_eq!(builtin("8.8.8.8").country, "");
    }

    /// 本机存在 FinalShell IP 库时做真实校验（无库则跳过）
    #[test]
    fn test_real_db_if_present() {
        let path = Path::new("E:/finalshell/ipdata.dat");
        if !path.exists() {
            eprintln!("跳过：本机无 ipdata.dat");
            return;
        }
        let db = IpDb::open(path).expect("打开 IP 库");
        let cases = [
            ("111.162.175.174", "中国", "天津市", "中国联通"),
            ("114.114.114.114", "中国", "江苏省 南京市", "中国电信"),
            ("8.8.8.8", "美国", "", ""),
        ];
        for (ip, country, region, isp) in cases {
            let loc = db.lookup(ip).unwrap_or_default();
            assert_eq!(loc.country, country, "{ip} 国家");
            assert_eq!(loc.region, region, "{ip} 地区");
            assert_eq!(loc.isp, isp, "{ip} 运营商");
        }
        // 私网走库内标注
        let lan = db.lookup("172.27.39.157").unwrap_or_default();
        assert!(lan.country.contains("局域网"), "私网应标注局域网: {lan:?}");
    }
}
