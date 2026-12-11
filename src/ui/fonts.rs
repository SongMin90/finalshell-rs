//! 字体加载：中文 UI 字体 + 等宽终端字体。

use egui::{FontData, FontDefinitions, FontFamily, FontTweak};
use std::sync::Arc;

/// 加载字体定义。mono_path/cjk_path 为空则自动探测系统字体。
pub fn load_fonts(mono_path: &str, cjk_path: &str) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();

    // 1. 中文 UI 字体（插入到 Proportional 与 Monospace 的 fallback 首位之后）
    let cjk_data = load_cjk_font(cjk_path);
    if let Some((name, data)) = cjk_data {
        fonts.font_data.insert(name.clone(), Arc::new(data));
        // Proportional：默认字体在前，中文 fallback
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.push(name.clone());
        }
        // Monospace：等宽在前，中文 fallback（用于终端里的中文）
        if let Some(list) = fonts.families.get_mut(&FontFamily::Monospace) {
            list.push(name.clone());
        }
    }

    // 2. 等宽终端字体（替换 Monospace 首位）
    let mono_data = load_mono_font(mono_path);
    if let Some((name, data)) = mono_data {
        fonts.font_data.insert(name.clone(), Arc::new(data));
        if let Some(list) = fonts.families.get_mut(&FontFamily::Monospace) {
            list.insert(0, name.clone());
        }
    }

    // 3. 符号字体（Segoe UI Symbol 等）：覆盖 ✓✕▲▼⚙⚡⌂⬆⬇⧉✎⟳⏏ 等 UI 图标
    if let Some((name, data)) = load_symbol_font() {
        fonts.font_data.insert(name.clone(), Arc::new(data));
        for fam in [FontFamily::Proportional, FontFamily::Monospace] {
            if let Some(list) = fonts.families.get_mut(&fam) {
                list.push(name.clone());
            }
        }
    }

    fonts
}

fn load_symbol_font() -> Option<(String, FontData)> {
    let candidates = [
        r"C:\Windows\Fonts\seguisym.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
        "/System/Library/Fonts/Apple Symbols.ttf",
    ];
    for p in candidates {
        if let Ok(bytes) = std::fs::read(p) {
            return Some(("symbols".into(), FontData::from_owned(bytes)));
        }
    }
    None
}

fn load_cjk_font(path: &str) -> Option<(String, FontData)> {
    let candidates: Vec<String> = if !path.is_empty() {
        vec![path.to_string()]
    } else {
        vec![
            // Windows
            r"C:\Windows\Fonts\msyh.ttc".into(),
            r"C:\Windows\Fonts\msyh.ttf".into(),
            r"C:\Windows\Fonts\simhei.ttf".into(),
            r"C:\Windows\Fonts\Deng.ttf".into(),
            r"C:\Windows\Fonts\simsun.ttc".into(),
            // Linux
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc".into(),
            "/usr/share/fonts/wqy-microhei/wqy-microhei.ttc".into(),
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf".into(),
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into(),
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc".into(),
            // macOS
            "/System/Library/Fonts/PingFang.ttc".into(),
            "/System/Library/Fonts/STHeiti Light.ttc".into(),
        ]
    };
    for p in candidates {
        if let Ok(bytes) = std::fs::read(&p) {
            let mut data = FontData::from_owned(bytes);
            // ttc 默认取第一个 face
            data.tweak = FontTweak { scale: 1.0, ..Default::default() };
            return Some(("cjk".into(), data));
        }
    }
    None
}

fn load_mono_font(path: &str) -> Option<(String, FontData)> {
    let candidates: Vec<String> = if !path.is_empty() {
        vec![path.to_string()]
    } else {
        vec![
            // Windows：Consolas 不含中文，但终端中文走 fallback
            r"C:\Windows\Fonts\consola.ttf".into(),
            r"C:\Windows\Fonts\lucon.ttf".into(),
            r"C:\Windows\Fonts\cour.ttf".into(),
            // Linux
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf".into(),
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf".into(),
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf".into(),
            // macOS
            "/System/Library/Fonts/Menlo.ttc".into(),
            "/System/Library/Fonts/Monaco.ttf".into(),
        ]
    };
    for p in candidates {
        if let Ok(bytes) = std::fs::read(&p) {
            let data = FontData::from_owned(bytes);
            return Some(("term_mono".into(), data));
        }
    }
    None
}
