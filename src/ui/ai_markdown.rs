//! 轻量 Markdown 渲染（不引入额外依赖）：标题、列表、引用、代码块、粗体/斜体/行内代码/链接。

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText, Stroke, Ui};

pub fn render_markdown(ui: &mut Ui, text: &str) {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    let mut in_code = false;
    let mut fence = String::new();
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut code_block_idx: usize = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();

        if in_code {
            if !fence.is_empty() && trimmed.starts_with(&fence) {
                render_code_block(ui, &code_lang, &code_lines.join("\n"), code_block_idx);
                code_block_idx += 1;
                in_code = false;
                fence.clear();
                code_lang.clear();
                code_lines.clear();
            } else {
                code_lines.push(line.to_string());
            }
            i += 1;
            continue;
        }

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            flush_paragraph(ui, &mut para);
            fence = trimmed.chars().take(3).collect();
            code_lang = trimmed[3..].trim().to_string();
            in_code = true;
            code_lines.clear();
            i += 1;
            continue;
        }

        if line.trim().is_empty() {
            flush_paragraph(ui, &mut para);
            i += 1;
            continue;
        }

        if let Some((level, content)) = parse_heading(trimmed) {
            flush_paragraph(ui, &mut para);
            let size = match level {
                1 => 20.0,
                2 => 18.0,
                3 => 16.0,
                _ => 14.5,
            };
            render_inline_job(ui, content, size);
            ui.add_space(3.0);
            i += 1;
            continue;
        }

        if is_horizontal_rule(trimmed) {
            flush_paragraph(ui, &mut para);
            ui.separator();
            i += 1;
            continue;
        }

        if let Some(quote) = trimmed.strip_prefix('>') {
            flush_paragraph(ui, &mut para);
            let mut quote_lines = vec![quote.trim_start().to_string()];
            while i + 1 < lines.len() {
                let next = lines[i + 1].trim_start();
                if let Some(q) = next.strip_prefix('>') {
                    quote_lines.push(q.trim_start().to_string());
                    i += 1;
                } else {
                    break;
                }
            }
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("▎").color(Color32::from_rgb(0x3b, 0x8e, 0xea)));
                ui.vertical(|ui| {
                    for q in quote_lines {
                        render_inline_job(ui, &q, 13.5);
                    }
                });
            });
            i += 1;
            continue;
        }

        if let Some((marker, content)) = parse_list_item(trimmed) {
            flush_paragraph(ui, &mut para);
            let indent = ((line.len() - trimmed.len()) / 2).min(4);
            ui.horizontal(|ui| {
                ui.add_space(6.0 + indent as f32 * 12.0);
                ui.label(RichText::new(marker).color(Color32::from_rgb(0x3b, 0x8e, 0xea)));
                ui.vertical(|ui| {
                    render_inline_job(ui, content, 14.0);
                });
            });
            i += 1;
            continue;
        }

        // 表格行：按等宽文本显示，至少保持对齐可读
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            flush_paragraph(ui, &mut para);
            let is_sep = trimmed
                .chars()
                .all(|c| matches!(c, '|' | '-' | ':' | ' '));
            if !is_sep {
                ui.add(
                    egui::Label::new(RichText::new(trimmed).monospace().size(12.5))
                        .selectable(true),
                );
            }
            i += 1;
            continue;
        }

        para.push(line.to_string());
        i += 1;
    }

    if in_code {
        render_code_block(ui, &code_lang, &code_lines.join("\n"), code_block_idx);
    }
    flush_paragraph(ui, &mut para);
}

fn render_code_block(ui: &mut Ui, lang: &str, code: &str, idx: usize) {
    ui.add_space(3.0);
    egui::Frame::new()
        .fill(Color32::from_rgb(0x1b, 0x1b, 0x1f))
        .stroke(Stroke::new(1.0, Color32::from_rgb(0x3a, 0x3a, 0x40)))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let title = if lang.is_empty() { "代码" } else { lang };
                ui.label(RichText::new(title).small().color(Color32::from_gray(140)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("⧉ 复制").clicked() {
                        ui.ctx().copy_text(code.to_string());
                    }
                });
            });
            ui.add(
                egui::Label::new(
                    RichText::new(code)
                        .monospace()
                        .size(12.5)
                        .color(Color32::from_rgb(0xdc, 0xdc, 0xdc)),
                )
                .selectable(true)
                .wrap_mode(egui::TextWrapMode::Wrap),
            );
        });
    let _ = idx;
    ui.add_space(3.0);
}

fn flush_paragraph(ui: &mut Ui, para: &mut Vec<String>) {
    if para.is_empty() {
        return;
    }
    let joined = join_paragraph_lines(para);
    para.clear();
    render_inline_job(ui, &joined, 14.0);
    ui.add_space(3.0);
}

fn join_paragraph_lines(lines: &[String]) -> String {
    let mut out = String::new();
    for line in lines {
        if out.is_empty() {
            out.push_str(line);
            continue;
        }
        let prev = out.chars().last();
        let next = line.chars().next();
        let need_space = match (prev, next) {
            (Some(a), Some(b)) => a.is_ascii() && b.is_ascii() && !a.is_ascii_punctuation() && !b.is_ascii_punctuation(),
            _ => false,
        };
        if need_space {
            out.push(' ');
        }
        out.push_str(line);
    }
    out
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.is_empty() {
        return None;
    }
    Some((hashes, rest.trim()))
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let t = trimmed.trim();
    t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_'))
}

fn parse_list_item(trimmed: &str) -> Option<(String, &str)> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return Some(("•".into(), rest.trim_start()));
        }
    }
    // 有序列表 1. / 1)
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits <= 3 {
        let rest = &trimmed[digits..];
        if let Some(content) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((format!("{}.", &trimmed[..digits]), content.trim_start()));
        }
    }
    None
}

#[derive(Clone)]
struct Segment {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    link: bool,
}

fn parse_inline(s: &str) -> (Vec<Segment>, Vec<String>) {
    let mut segs: Vec<Segment> = Vec::new();
    let mut urls: Vec<String> = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut bold = false;
    let mut italic = false;
    let mut strike = false;
    let mut buf = String::new();

    let flush = |buf: &mut String, segs: &mut Vec<Segment>, bold: bool, italic: bool, strike: bool, code: bool, link: bool| {
        if buf.is_empty() {
            return;
        }
        segs.push(Segment {
            text: std::mem::take(buf),
            bold,
            italic,
            code,
            strike,
            link,
        });
    };

    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            flush(&mut buf, &mut segs, bold, italic, strike, false, false);
            buf.push(chars[i + 1]);
            flush(&mut buf, &mut segs, bold, italic, strike, false, false);
            i += 2;
            continue;
        }
        if c == '`' {
            if let Some(rel) = chars[i + 1..].iter().position(|&x| x == '`') {
                let end = i + 1 + rel;
                flush(&mut buf, &mut segs, bold, italic, strike, false, false);
                let code: String = chars[i + 1..end].iter().collect();
                if !code.is_empty() {
                    segs.push(Segment {
                        text: code,
                        bold: false,
                        italic: false,
                        code: true,
                        strike: false,
                        link: false,
                    });
                }
                i = end + 1;
                continue;
            }
        }
        if c == '[' {
            // 尝试解析 [text](url)
            if let Some(close) = chars[i + 1..].iter().position(|&x| x == ']') {
                let close = i + 1 + close;
                if close + 1 < chars.len() && chars[close + 1] == '(' {
                    if let Some(rel) = chars[close + 2..].iter().position(|&x| x == ')') {
                        let end = close + 2 + rel;
                        let label: String = chars[i + 1..close].iter().collect();
                        let url: String = chars[close + 2..end].iter().collect();
                        flush(&mut buf, &mut segs, bold, italic, strike, false, false);
                        if !url.is_empty() {
                            urls.push(url.clone());
                        }
                        if !label.is_empty() {
                            segs.push(Segment {
                                text: label,
                                bold,
                                italic,
                                code: false,
                                strike,
                                link: true,
                            });
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            flush(&mut buf, &mut segs, bold, italic, strike, false, false);
            bold = !bold;
            i += 2;
            continue;
        }
        if c == '_' && i + 1 < chars.len() && chars[i + 1] == '_' {
            flush(&mut buf, &mut segs, bold, italic, strike, false, false);
            bold = !bold;
            i += 2;
            continue;
        }
        if c == '~' && i + 1 < chars.len() && chars[i + 1] == '~' {
            flush(&mut buf, &mut segs, bold, italic, strike, false, false);
            strike = !strike;
            i += 2;
            continue;
        }
        if c == '*' {
            let prev_space = i == 0 || chars[i - 1].is_whitespace();
            let next_space = i + 1 >= chars.len() || chars[i + 1].is_whitespace();
            if !prev_space || !next_space {
                flush(&mut buf, &mut segs, bold, italic, strike, false, false);
                italic = !italic;
                i += 1;
                continue;
            }
        }
        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut segs, bold, italic, strike, false, false);
    (segs, urls)
}

fn render_inline_job(ui: &mut Ui, text: &str, font_size: f32) {
    let (segs, urls) = parse_inline(text);
    if segs.is_empty() {
        return;
    }
    let base_color = ui.visuals().text_color();
    let mut job = LayoutJob::default();
    job.wrap.max_width = ui.available_width().max(60.0);
    for seg in &segs {
        let color = if seg.code {
            Color32::from_rgb(0xe6, 0xb4, 0x50)
        } else if seg.link {
            Color32::from_rgb(0x5b, 0xa8, 0xf0)
        } else if seg.bold {
            Color32::from_rgb(0xf2, 0xf2, 0xf2)
        } else {
            base_color
        };
        let font_id = if seg.code {
            FontId::monospace((font_size - 1.0).max(10.0))
        } else {
            FontId::proportional(font_size)
        };
        let fmt = TextFormat {
            font_id,
            color,
            background: if seg.code {
                Color32::from_rgb(0x1e, 0x1e, 0x22)
            } else {
                Color32::TRANSPARENT
            },
            background_margin: egui::Margin::symmetric(2, 1),
            background_corner_radius: egui::CornerRadius::same(2),
            italics: seg.italic,
            underline: if seg.link {
                Stroke::new(1.0, color)
            } else {
                Stroke::NONE
            },
            strikethrough: if seg.strike {
                Stroke::new(1.0, color)
            } else {
                Stroke::NONE
            },
            ..Default::default()
        };
        job.append(&seg.text, 0.0, fmt);
    }
    ui.add(egui::Label::new(job).selectable(true));
    for url in urls {
        ui.hyperlink_to(RichText::new(format!("🔗 {url}")).small().color(Color32::from_rgb(0x5b, 0xa8, 0xf0)), &url);
    }
}
