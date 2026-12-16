//! egui 按键事件 → 终端字节序列编码。

use alacritty_terminal::term::TermMode;
use egui::{Event, Key, Modifiers};

/// 将按键事件编码为要写入 PTY 的字节。返回 None 表示不处理。
pub fn encode_key(event: &Event, mode: TermMode) -> Option<Vec<u8>> {
    let Event::Key { key, pressed: true, modifiers, .. } = event else {
        return None;
    };
    let mods = *modifiers;
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let _app_keypad = mode.contains(TermMode::APP_KEYPAD);

    // Ctrl+字母 / 符号
    if mods.ctrl && !mods.alt {
        if let Some(b) = ctrl_byte(*key, mods.shift) {
            return Some(vec![b]);
        }
    }

    let base: Option<Vec<u8>> = match key {
        Key::Enter => Some(vec![b'\r']),
        Key::Tab => {
            if mods.shift {
                Some(b"\x1b[Z".to_vec())
            } else {
                Some(vec![b'\t'])
            }
        }
        Key::Backspace => {
            if mods.ctrl {
                Some(vec![0x08])
            } else if mods.alt {
                Some(b"\x1b\x7f".to_vec())
            } else {
                Some(vec![0x7f])
            }
        }
        Key::Escape => Some(vec![0x1b]),
        // 普通空格由 egui 的 Event::Text(" ") 处理；这里再发一次就会变成两个空格
        Key::Space => {
            if mods.ctrl {
                Some(vec![0x00])
            } else {
                None
            }
        }
        Key::ArrowUp => Some(cursor_seq(b'A', app_cursor)),
        Key::ArrowDown => Some(cursor_seq(b'B', app_cursor)),
        Key::ArrowRight => Some(cursor_seq(b'C', app_cursor)),
        Key::ArrowLeft => Some(cursor_seq(b'D', app_cursor)),
        Key::Home => Some(if app_cursor { b"\x1bOH".to_vec() } else { b"\x1b[H".to_vec() }),
        Key::End => Some(if app_cursor { b"\x1bOF".to_vec() } else { b"\x1b[F".to_vec() }),
        Key::Insert => Some(b"\x1b[2~".to_vec()),
        Key::Delete => Some(b"\x1b[3~".to_vec()),
        Key::PageUp => Some(b"\x1b[5~".to_vec()),
        Key::PageDown => Some(b"\x1b[6~".to_vec()),
        Key::F1 => Some(b"\x1bOP".to_vec()),
        Key::F2 => Some(b"\x1bOQ".to_vec()),
        Key::F3 => Some(b"\x1bOR".to_vec()),
        Key::F4 => Some(b"\x1bOS".to_vec()),
        Key::F5 => Some(b"\x1b[15~".to_vec()),
        Key::F6 => Some(b"\x1b[17~".to_vec()),
        Key::F7 => Some(b"\x1b[18~".to_vec()),
        Key::F8 => Some(b"\x1b[19~".to_vec()),
        Key::F9 => Some(b"\x1b[20~".to_vec()),
        Key::F10 => Some(b"\x1b[21~".to_vec()),
        Key::F11 => Some(b"\x1b[23~".to_vec()),
        Key::F12 => Some(b"\x1b[24~".to_vec()),
        _ => None,
    };

    if let Some(mut seq) = base {
        // Alt 前缀
        if mods.alt && !mods.ctrl {
            let mut out = vec![0x1b];
            out.extend(seq);
            seq = out;
        }
        // 修饰键参数化（方向/功能键 xterm 风格）
        if (mods.ctrl || mods.shift || mods.alt) && seq.starts_with(b"\x1b[") {
            if let Some(modified) = apply_modifier(&seq, mods) {
                seq = modified;
            }
        }
        return Some(seq);
    }

    // Alt+字母 → ESC 前缀
    if mods.alt && !mods.ctrl {
        if let Some(ch) = key_char(*key, mods.shift) {
            let mut out = vec![0x1b];
            out.extend(ch.to_string().as_bytes());
            return Some(out);
        }
    }
    None
}

fn cursor_seq(final_byte: u8, app_cursor: bool) -> Vec<u8> {
    if app_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

/// Ctrl 组合键字节
fn ctrl_byte(key: Key, shift: bool) -> Option<u8> {
    Some(match key {
        Key::A => 0x01,
        Key::B => 0x02,
        Key::C => 0x03,
        Key::D => 0x04,
        Key::E => 0x05,
        Key::F => 0x06,
        Key::G => 0x07,
        Key::H => 0x08,
        Key::I => 0x09,
        Key::J => 0x0a,
        Key::K => 0x0b,
        Key::L => 0x0c,
        Key::M => 0x0d,
        Key::N => 0x0e,
        Key::O => 0x0f,
        Key::P => 0x10,
        Key::Q => 0x11,
        Key::R => 0x12,
        Key::S => 0x13,
        Key::T => 0x14,
        Key::U => 0x15,
        Key::V => 0x16,
        Key::W => 0x17,
        Key::X => 0x18,
        Key::Y => 0x19,
        Key::Z => 0x1a,
        Key::OpenBracket => 0x1b,
        Key::Backslash => 0x1c,
        Key::CloseBracket => 0x1d,
        Key::Minus => 0x1f,
        Key::Space => 0x00,
        Key::Slash => {
            if shift {
                0x1f
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

fn key_char(key: Key, shift: bool) -> Option<char> {
    let lower = match key {
        Key::A => 'a',
        Key::B => 'b',
        Key::C => 'c',
        Key::D => 'd',
        Key::E => 'e',
        Key::F => 'f',
        Key::G => 'g',
        Key::H => 'h',
        Key::I => 'i',
        Key::J => 'j',
        Key::K => 'k',
        Key::L => 'l',
        Key::M => 'm',
        Key::N => 'n',
        Key::O => 'o',
        Key::P => 'p',
        Key::Q => 'q',
        Key::R => 'r',
        Key::S => 's',
        Key::T => 't',
        Key::U => 'u',
        Key::V => 'v',
        Key::W => 'w',
        Key::X => 'x',
        Key::Y => 'y',
        Key::Z => 'z',
        Key::Num0 => '0',
        Key::Num1 => '1',
        Key::Num2 => '2',
        Key::Num3 => '3',
        Key::Num4 => '4',
        Key::Num5 => '5',
        Key::Num6 => '6',
        Key::Num7 => '7',
        Key::Num8 => '8',
        Key::Num9 => '9',
        Key::Space => ' ',
        _ => return None,
    };
    Some(if shift { lower.to_ascii_uppercase() } else { lower })
}

/// 给 CSI 序列加修饰参数：\x1b[1;5A 等
fn apply_modifier(seq: &[u8], mods: Modifiers) -> Option<Vec<u8>> {
    let m = 1 + (mods.shift as u8) + 2 * (mods.alt as u8) + 4 * (mods.ctrl as u8);
    if m == 1 {
        return None;
    }
    // \x1b[X → \x1b[1;mX
    if seq.len() == 3 && seq[0] == 0x1b && seq[1] == b'[' {
        let f = seq[2];
        if matches!(f, b'A' | b'B' | b'C' | b'D' | b'H' | b'F') {
            return Some(format!("\x1b[1;{m}{}", f as char).into_bytes());
        }
    }
    // \x1b[N~ → \x1b[N;m~
    if seq.ends_with(b"~") && seq.len() >= 4 {
        let num_part = &seq[2..seq.len() - 1];
        if let Ok(s) = std::str::from_utf8(num_part) {
            if s.chars().all(|c| c.is_ascii_digit()) {
                return Some(format!("\x1b[{s};{m}~").into_bytes());
            }
        }
    }
    None
}

/// 鼠标滚轮在备用屏（vim/less）下转换为方向键
pub fn scroll_as_arrows(lines: i32, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.contains(TermMode::ALT_SCREEN) {
        return None;
    }
    let app = mode.contains(TermMode::APP_CURSOR);
    let seq = if lines > 0 { cursor_seq(b'A', app) } else { cursor_seq(b'B', app) };
    let mut out = Vec::new();
    for _ in 0..lines.unsigned_abs().min(10) {
        out.extend_from_slice(&seq);
    }
    Some(out)
}

/// 粘贴文本（bracketed paste 支持）
pub fn encode_paste(text: &str, mode: TermMode) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = b"\x1b[200~".to_vec();
        out.extend(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}
