//! 终端仿真核心：alacritty_terminal 封装 + egui 渲染。

pub mod colors;
pub mod keymap;
pub mod view;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point};
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{Config, Term};
use crossbeam_channel::{Sender, unbounded};
use std::sync::{Arc, Mutex};

/// 终端事件接收器（共享给 alacritty EventListener）。
#[derive(Clone)]
pub struct TermEvents {
    tx: Sender<Event>,
}

impl EventListener for TermEvents {
    fn send_event(&self, event: Event) {
        let _ = self.tx.send(event);
    }
}

/// 终端尺寸（实现 Dimensions）。
#[derive(Clone, Copy)]
pub struct TermSize {
    pub cols: usize,
    pub lines: usize,
    pub history: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.lines + self.history
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// 一个终端实例。
pub struct Terminal {
    pub term: Term<TermEvents>,
    pub parser: vte::ansi::Processor,
    pub events_rx: crossbeam_channel::Receiver<Event>,
    pub size: TermSize,
    /// 待写入 PTY 的数据（由事件产生：PtyWrite / 尺寸上报等）
    pub pending_write: Vec<u8>,
    /// 窗口标题（OSC 0/2）
    pub title: Option<String>,
    /// 响铃计数
    pub bell_count: u64,
    /// 搜索状态
    pub search: Option<RegexSearch>,
    pub search_matches: Vec<std::ops::RangeInclusive<Point>>,
    pub search_active: usize,
    /// 字符编码（utf-8 / gbk）
    pub charset: String,
    /// GBK 解码残留字节
    gbk_remain: Vec<u8>,
    /// 会话日志
    pub log: Option<Arc<Mutex<crate::session_log::SessionLog>>>,
}

impl Terminal {
    pub fn new(cols: usize, lines: usize, history: usize, charset: &str) -> Self {
        let (tx, rx) = unbounded();
        let size = TermSize { cols, lines, history };
        let config = Config {
            scrolling_history: history,
            kitty_keyboard: false,
            ..Default::default()
        };
        let term = Term::new(config, &size, TermEvents { tx });
        Self {
            term,
            parser: vte::ansi::Processor::new(),
            events_rx: rx,
            size,
            pending_write: Vec::new(),
            title: None,
            bell_count: 0,
            search: None,
            search_matches: Vec::new(),
            search_active: 0,
            charset: charset.to_string(),
            gbk_remain: Vec::new(),
            log: None,
        }
    }

    /// 喂入远端原始字节（按 charset 解码后交给 ANSI 解析器）。
    pub fn feed(&mut self, data: &[u8]) {
        if let Some(log) = &self.log {
            if let Ok(mut l) = log.lock() {
                l.write_raw(data);
            }
        }
        let text = self.decode(data);
        if text.is_empty() {
            return;
        }
        self.parser.advance(&mut self.term, text.as_bytes());
        self.drain_events();
    }

    fn decode(&mut self, data: &[u8]) -> String {
        if self.charset.eq_ignore_ascii_case("gbk") {
            let mut buf = std::mem::take(&mut self.gbk_remain);
            buf.extend_from_slice(data);
            let (cow, _, had_errors) = encoding_rs::GBK.decode(&buf);
            // 保留尾部不完整字节
            if had_errors {
                // 找到最后一个完整字符边界：从尾部回退最多 2 字节
                let mut keep = 0;
                for i in (buf.len().saturating_sub(2)..buf.len()).rev() {
                    if buf[i] >= 0x81 {
                        keep = buf.len() - i;
                        break;
                    }
                }
                if keep > 0 && keep < buf.len() {
                    self.gbk_remain = buf[buf.len() - keep..].to_vec();
                    let (cow2, _, _) = encoding_rs::GBK.decode(&buf[..buf.len() - keep]);
                    return cow2.into_owned();
                }
            }
            cow.into_owned()
        } else {
            // UTF-8：保留尾部不完整序列
            let mut end = data.len();
            while end > 0 && end > data.len().saturating_sub(4) {
                match std::str::from_utf8(&data[..end]) {
                    Ok(s) => return s.to_string(),
                    Err(e) => {
                        if e.error_len().is_none() {
                            end = e.valid_up_to();
                        } else {
                            // 有非法字节，用 lossy 全量解码
                            return String::from_utf8_lossy(data).into_owned();
                        }
                    }
                }
            }
            String::from_utf8_lossy(data).into_owned()
        }
    }

    /// 处理 alacritty 事件，收集待写数据。
    pub fn drain_events(&mut self) {
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                Event::PtyWrite(s) => self.pending_write.extend(s.as_bytes()),
                Event::Title(t) => self.title = Some(t),
                Event::ResetTitle => self.title = None,
                Event::Bell => self.bell_count += 1,
                Event::TextAreaSizeRequest(f) => {
                    let ws = alacritty_terminal::event::WindowSize {
                        num_lines: self.size.lines as u16,
                        num_cols: self.size.cols as u16,
                        cell_width: 8,
                        cell_height: 16,
                    };
                    let s = f(ws);
                    self.pending_write.extend(s.as_bytes());
                }
                Event::ClipboardStore(_, text) => {
                    // OSC52 复制：写入系统剪贴板
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(text);
                    }
                }
                Event::ClipboardLoad(_, f) => {
                    let text = arboard::Clipboard::new()
                        .ok()
                        .and_then(|mut cb| cb.get_text().ok())
                        .unwrap_or_default();
                    let s = f(&text);
                    self.pending_write.extend(s.as_bytes());
                }
                Event::ColorRequest(idx, f) => {
                    let rgb = self
                        .term
                        .colors()[idx]
                        .unwrap_or(alacritty_terminal::vte::ansi::Rgb { r: 0, g: 0, b: 0 });
                    let s = f(rgb);
                    self.pending_write.extend(s.as_bytes());
                }
                Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {}
                Event::Exit | Event::ChildExit(_) => {}
            }
        }
    }

    pub fn take_pending_write(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending_write)
    }

    pub fn resize(&mut self, cols: usize, lines: usize) {
        if cols == self.size.cols && lines == self.size.lines {
            return;
        }
        self.size.cols = cols;
        self.size.lines = lines;
        self.term.resize(self.size);
        self.drain_events();
    }

    pub fn scroll(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }
    pub fn scroll_page(&mut self, up: bool) {
        self.term.scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
    }
    pub fn scroll_top(&mut self) {
        self.term.scroll_display(Scroll::Top);
    }
    pub fn scroll_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }
    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }

    /// 当前选中文本
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// 全选
    pub fn select_all(&mut self) {
        use alacritty_terminal::index::Side;
        use alacritty_terminal::selection::{Selection, SelectionType};
        let top = Point::new(self.term.topmost_line(), Column(0));
        let bottom = Point::new(self.term.bottommost_line(), self.term.last_column());
        let mut sel = Selection::new(SelectionType::Simple, top, Side::Left);
        sel.update(bottom, Side::Right);
        self.term.selection = Some(sel);
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// 搜索：重新计算所有匹配
    pub fn search_set(&mut self, pattern: &str) {
        if pattern.is_empty() {
            self.search = None;
            self.search_matches.clear();
            return;
        }
        match RegexSearch::new(&regex::escape(pattern)) {
            Ok(mut rs) => {
                let mut matches = Vec::new();
                let top = Point::new(self.term.topmost_line(), Column(0));
                let bottom = Point::new(self.term.bottommost_line(), self.term.last_column());
                let mut origin = top;
                // 向下搜索全部匹配
                loop {
                    match self.term.regex_search_right(&mut rs, origin, bottom) {
                        Some(m) => {
                            let end = *m.end();
                            matches.push(m);
                            if end >= bottom {
                                break;
                            }
                            // 前进一格避免死循环
                            origin = if end.column.0 < self.term.columns() - 1 {
                                Point::new(end.line, end.column + 1)
                            } else {
                                Point::new(end.line + 1, Column(0))
                            };
                            if origin > bottom {
                                break;
                            }
                        }
                        None => break,
                    }
                    if matches.len() > 5000 {
                        break;
                    }
                }
                self.search_matches = matches;
                self.search_active = 0;
                self.search = Some(rs);
                self.search_jump_current();
            }
            Err(_) => {
                self.search = None;
                self.search_matches.clear();
            }
        }
    }

    pub fn search_next(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        let n = self.search_matches.len();
        if forward {
            self.search_active = (self.search_active + 1) % n;
        } else {
            self.search_active = (self.search_active + n - 1) % n;
        }
        self.search_jump_current();
    }

    fn search_jump_current(&mut self) {
        if let Some(m) = self.search_matches.get(self.search_active) {
            let start = *m.start();
            self.term.scroll_to_point(start);
        }
    }

    /// 提取全部可见+历史文本（用于导出/复制全部）
    pub fn all_text(&self) -> String {
        let top = Point::new(self.term.topmost_line(), Column(0));
        let bottom = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term.bounds_to_string(top, bottom)
    }
}
