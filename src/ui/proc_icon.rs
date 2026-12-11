//! 进程图标：按可执行名匹配品牌色，绘制 16×16 小图标（对齐 Java 版任务管理器观感）。
//!
//! 图标为「窗口」造型：浅灰外框 + 左侧品牌色块 + 右侧浅灰内容区，
//! 与 FinalShell 的进程图标风格一致，且在深色背景下清晰可辨。

use egui::{Color32, Pos2, Rect, Ui};

/// 图标尺寸
pub const ICON_SIZE: f32 = 13.0;

/// 进程名 → (品牌色, 单字母标记)
fn brand(name: &str) -> (Color32, &'static str) {
    let n = name.to_lowercase();
    let has = |k: &str| n.contains(k);
    // 数据库
    if has("mysql") || has("mariadb") {
        return (Color32::from_rgb(0x00, 0x75, 0x8f), "M");
    }
    if has("redis") {
        return (Color32::from_rgb(0xd8, 0x2c, 0x20), "R");
    }
    if has("postgres") || n == "postmaster" {
        return (Color32::from_rgb(0x33, 0x67, 0x91), "P");
    }
    if has("mongo") {
        return (Color32::from_rgb(0x4d, 0xb3, 0x3d), "M");
    }
    if has("oracle") || has("tnslsnr") {
        return (Color32::from_rgb(0xf8, 0x00, 0x00), "O");
    }
    if has("sqlite") {
        return (Color32::from_rgb(0x0f, 0x80, 0xcc), "S");
    }
    if has("clickhouse") {
        return (Color32::from_rgb(0xff, 0xcc, 0x00), "C");
    }
    if has("etcd") {
        return (Color32::from_rgb(0x41, 0x9e, 0xda), "E");
    }
    // JVM / 语言运行时
    if n == "java" || has("javaw") || has("tomcat") || has("jetty") || has("jenkins") {
        return (Color32::from_rgb(0xe7, 0x6f, 0x00), "J");
    }
    if has("python") || has("gunicorn") || has("uwsgi") || has("celery") {
        return (Color32::from_rgb(0x37, 0x76, 0xab), "P");
    }
    if n == "node" || has("nodejs") || has("npm") || has("pm2") {
        return (Color32::from_rgb(0x6c, 0xc0, 0x4a), "N");
    }
    if has("php") {
        return (Color32::from_rgb(0x77, 0x7b, 0xb3), "P");
    }
    if has("ruby") || has("puma") || has("unicorn") {
        return (Color32::from_rgb(0xcc, 0x34, 0x2d), "R");
    }
    if has("perl") {
        return (Color32::from_rgb(0x39, 0x45, 0x7e), "P");
    }
    if n == "go" || has("golang") {
        return (Color32::from_rgb(0x00, 0xad, 0xd8), "G");
    }
    if has("dotnet") || has("mono") {
        return (Color32::from_rgb(0x51, 0x2b, 0xd4), "D");
    }
    // Web / 代理
    if has("nginx") || has("openresty") || has("tengine") {
        return (Color32::from_rgb(0x00, 0x96, 0x39), "N");
    }
    if has("httpd") || has("apache") {
        return (Color32::from_rgb(0xd2, 0x21, 0x28), "A");
    }
    if has("caddy") {
        return (Color32::from_rgb(0x1f, 0x88, 0xc0), "C");
    }
    if has("haproxy") {
        return (Color32::from_rgb(0x1a, 0x73, 0x9e), "H");
    }
    if has("traefik") {
        return (Color32::from_rgb(0x24, 0xa1, 0xc1), "T");
    }
    if has("envoy") {
        return (Color32::from_rgb(0xac, 0x61, 0x99), "E");
    }
    // 容器 / 编排
    if has("docker") || has("containerd") || has("podman") {
        return (Color32::from_rgb(0x24, 0x96, 0xed), "D");
    }
    if has("kube") || has("etcd") || has("k3s") {
        return (Color32::from_rgb(0x32, 0x6c, 0xe5), "K");
    }
    // 消息队列
    if has("rabbitmq") || has("beam.smp") || has("epmd") || has("erlang") {
        return (Color32::from_rgb(0xff, 0x66, 0x00), "R");
    }
    if has("kafka") || has("zookeeper") {
        return (Color32::from_rgb(0x23, 0x1f, 0x20), "K");
    }
    if has("rocketmq") || has("namesrv") {
        return (Color32::from_rgb(0xd7, 0x73, 0x1a), "Q");
    }
    if has("nats") {
        return (Color32::from_rgb(0x27, 0xaa, 0xe1), "N");
    }
    if has("mosquitto") || has("mqtt") {
        return (Color32::from_rgb(0x3c, 0x52, 0x80), "M");
    }
    // 系统 / 运维
    if has("sshd") || has("ssh-agent") {
        return (Color32::from_rgb(0x2f, 0x8b, 0x57), "S");
    }
    if has("systemd") || n == "init" {
        return (Color32::from_rgb(0x7d, 0x7d, 0x7d), "S");
    }
    if has("cron") {
        return (Color32::from_rgb(0x8e, 0x7c, 0xc3), "C");
    }
    if has("rsyslog") || has("syslog") || has("journald") {
        return (Color32::from_rgb(0x6b, 0x8e, 0x23), "L");
    }
    if has("firewalld") || has("iptables") || has("nftables") {
        return (Color32::from_rgb(0xe0, 0x5a, 0x2b), "F");
    }
    if has("frps") || has("frpc") || has("ngrok") {
        return (Color32::from_rgb(0x4c, 0x8b, 0xf5), "F");
    }
    if has("pure-ftpd") || has("vsftpd") || has("proftpd") || has("ftpd") {
        return (Color32::from_rgb(0x9c, 0x6a, 0xde), "F");
    }
    if has("master") || has("postfix") || has("sendmail") || has("dovecot") {
        return (Color32::from_rgb(0x33, 0x99, 0xcc), "M");
    }
    if has("named") || has("dnsmasq") || has("unbound") {
        return (Color32::from_rgb(0x00, 0x8b, 0x8b), "D");
    }
    if has("smbd") || has("nmbd") || has("samba") {
        return (Color32::from_rgb(0xd0, 0x6a, 0x1f), "S");
    }
    if has("nfsd") || has("rpcbind") || has("rpc.") {
        return (Color32::from_rgb(0x5a, 0x7d, 0x9a), "N");
    }
    if has("zabbix") || has("prometheus") || has("grafana") || has("node_exporter") {
        return (Color32::from_rgb(0xe6, 0x52, 0x2c), "Z");
    }
    if has("elasticsearch") || has("opensearch") || has("kibana") || has("logstash") {
        return (Color32::from_rgb(0x00, 0xbf, 0xb3), "E");
    }
    if has("consul") || has("vault") || has("nomad") {
        return (Color32::from_rgb(0xca, 0x21, 0x71), "C");
    }
    if has("git") {
        return (Color32::from_rgb(0xf0, 0x50, 0x33), "G");
    }
    if has("bash") || has("zsh") || has("sh") && n.len() <= 4 || has("fish") {
        return (Color32::from_rgb(0x4e, 0x9a, 0x06), ">");
    }
    if has("powershell") || has("pwsh") || has("cmd.exe") {
        return (Color32::from_rgb(0x01, 0x78, 0xd7), ">");
    }
    if has("finalshell") {
        return (Color32::from_rgb(0x00, 0x78, 0xd7), "F");
    }
    if n.starts_with('[') {
        // 内核线程
        return (Color32::from_rgb(0x5c, 0x63, 0x70), "K");
    }
    // 未知：按名字哈希取稳定色
    (hash_color(&n), "")
}

fn hash_color(s: &str) -> Color32 {
    let mut h: u32 = 2166136261;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    // HSV → 固定饱和度的柔和色
    let hue = (h % 360) as f32 / 360.0;
    let (r, g, b) = hsv(hue, 0.55, 0.85);
    Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

fn hsv(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match (i as i32) % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

/// 在给定矩形内绘制进程图标（窗口造型 + 品牌色块 + 字母）。
pub fn paint(ui: &Ui, rect: Rect, name: &str) {
    let (color, letter) = brand(name);
    let p = ui.painter();
    let r = rect.shrink(0.5);
    // 外框（浅灰窗口）
    p.rect_filled(r, 2.0, Color32::from_rgb(0xb9, 0xbc, 0xbe));
    let inner = r.shrink(1.2);
    // 标题栏
    let title_h = (inner.height() * 0.22).max(2.0);
    p.rect_filled(
        Rect::from_min_max(inner.min, Pos2::new(inner.max.x, inner.min.y + title_h)),
        1.0,
        Color32::from_rgb(0xe8, 0xe8, 0xe8),
    );
    // 内容区底色
    let body = Rect::from_min_max(
        Pos2::new(inner.min.x, inner.min.y + title_h),
        inner.max,
    );
    p.rect_filled(body, 0.0, Color32::from_rgb(0xd0, 0xd0, 0xd0));
    // 左侧品牌色块
    let block_w = (body.width() * 0.46).max(3.0);
    let block = Rect::from_min_max(body.min, Pos2::new(body.min.x + block_w, body.max.y));
    p.rect_filled(block, 0.0, color);
    // 字母标记（色块足够大时）
    if !letter.is_empty() && block.width() >= 5.0 && block.height() >= 6.0 {
        p.text(
            block.center(),
            egui::Align2::CENTER_CENTER,
            letter,
            egui::FontId::proportional((block.height() * 0.8).min(8.0)),
            Color32::WHITE,
        );
    }
}

/// 分配图标位置并绘制，返回占用的矩形（用于行内布局）。
pub fn show(ui: &mut Ui, name: &str) -> Rect {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ICON_SIZE, ICON_SIZE), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        paint(ui, rect, name);
    }
    rect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_brand_mapping() {
        assert_eq!(brand("java").1, "J");
        assert_eq!(brand("mysqld").1, "M");
        assert_eq!(brand("redis-server").1, "R");
        assert_eq!(brand("nginx").1, "N");
        assert_eq!(brand("BT-Panel").1, "", "未知进程走哈希色");
        assert_eq!(brand("python3").1, "P");
        assert_eq!(brand("[kthreadd]").1, "K");
        // 同名稳定同色
        assert_eq!(brand("BT-Panel").0, brand("bt-panel").0);
        assert_ne!(brand("BT-Panel").0, brand("frps").0);
    }
}
