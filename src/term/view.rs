//! 终端 egui 渲染与交互。

use super::colors::{self, ColorScheme};
use super::keymap;
use super::Terminal;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::CursorShape;
use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2};

/// 渲染配置
pub struct ViewConfig {
    pub font_size: f32,
    pub scheme: &'static ColorScheme,
    pub cursor_blink: bool,
    /// 光标形状（设置里选的；覆盖终端程序经转义序列设的形状，隐藏除外）
    pub cursor_style: crate::config::CursorStyle,
    pub copy_on_select: bool,
    pub right_click_paste: bool,
}

/// 渲染输出：需要写入 PTY 的数据 + 尺寸变化
pub struct ViewOutput {
    pub write: Vec<u8>,
    pub resize: Option<(usize, usize)>,
    pub copied: Option<String>,
    pub bell: bool,
    pub open_url: Option<String>,
}

impl Default for ViewOutput {
    fn default() -> Self {
        Self { write: Vec::new(), resize: None, copied: None, bell: false, open_url: None }
    }
}

/// 终端视图状态（每个会话一份）
pub struct TerminalView {
    pub cell_w: f32,
    pub cell_h: f32,
    pub last_cols: usize,
    pub last_lines: usize,
    /// 选择拖拽中
    selecting: bool,
    /// 双击/三击计时
    last_click_time: f64,
    last_click_pos: Pos2,
    click_count: u32,
    /// 光标闪烁相位
    blink_on: bool,
    /// 搜索栏
    pub search_open: bool,
    pub search_text: String,
    /// 滚动条拖拽
    scroll_drag: Option<f32>,
}

impl Default for TerminalView {
    fn default() -> Self {
        Self {
            cell_w: 8.0,
            cell_h: 16.0,
            last_cols: 80,
            last_lines: 24,
            selecting: false,
            last_click_time: 0.0,
            last_click_pos: Pos2::ZERO,
            click_count: 0,
            blink_on: true,
            search_open: false,
            search_text: String::new(),
            scroll_drag: None,
        }
    }
}

impl TerminalView {
    /// 测量单元格尺寸
    fn measure(&mut self, ctx: &egui::Context, font_size: f32) {
        let font_id = FontId::monospace(font_size);
        let (w, h) = ctx.fonts_mut(|f| {
            let w = f.glyph_width(&font_id, 'M');
            let h = f.row_height(&font_id);
            (w, h)
        });
        // 单元格宽度必须等于字体的真实 advance：
        // 文本是用 layout_no_wrap 按真实 advance 绘制的（比如 7.697px），
        // 若把格子宽度取整成 7.5px，每 47 字符就会漂移整整一格 ——
        // 表现为「光标位置不准确」（光标比文字末端少一格）。
        self.cell_w = if w >= 4.0 { w } else { font_size * 0.6 };
        // 行高保留一点行距（1.15x），同样不取整，避免几十行后纵向漂移
        self.cell_h = if h > 0.0 { h * 1.15 } else { font_size * 1.2 };
    }

    /// 主渲染入口。返回需要写入 PTY 的数据等。
    pub fn show(
        &mut self,
        ui: &mut Ui,
        term: &mut Terminal,
        cfg: &ViewConfig,
        focused: bool,
    ) -> ViewOutput {
        let mut out = ViewOutput::default();
        let ctx = ui.ctx().clone();
        self.measure(&ctx, cfg.font_size);

        let avail = ui.available_size();
        let cols = ((avail.x / self.cell_w).floor() as usize).max(10);
        let lines = ((avail.y / self.cell_h).floor() as usize).max(3);

        // 尺寸变化 → resize
        if cols != self.last_cols || lines != self.last_lines {
            self.last_cols = cols;
            self.last_lines = lines;
            term.resize(cols, lines);
            out.resize = Some((cols, lines));
        }

        let grid_w = cols as f32 * self.cell_w;
        let grid_h = lines as f32 * self.cell_h;
        let (rect, response) = ui.allocate_exact_size(Vec2::new(grid_w, grid_h), Sense::click_and_drag());

        // 焦点
        if response.clicked() {
            response.request_focus();
        }
        // 其它控件（认证提示的密码框、输入框等）持有焦点时，终端不能再抢键盘输入，
        // 更不能把 Text/Key(pressed) 事件消费掉 —— `focused` 表示「当前标签页」，
        // 恒为 true；之前直接用 `response.has_focus() || focused`，导致密码框
        // 拿不到回车（Key::Enter 被终端吞了），也拿不到普通键入。
        let other_focused = ctx.memory(|m| m.focused().is_some());
        let has_focus = response.has_focus() || (focused && !other_focused);
        term.term.is_focused = has_focus;
        if has_focus {
            // 让 egui 的焦点真正落在终端上，并锁住 Tab / 方向键 / Esc：
            // 否则按 Tab 会被 egui 当成「焦点移动到下一个控件」，
            // 终端随即失去焦点，后面的输入全部无效。
            if !response.has_focus() {
                response.request_focus();
            } else {
                ctx.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        response.id,
                        egui::EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: true,
                        },
                    );
                });
            }
        }

        // 光标闪烁
        if cfg.cursor_blink && has_focus {
            let t = ctx.input(|i| i.time);
            self.blink_on = (t * 2.0).fract() < 0.6;
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        } else {
            self.blink_on = true;
        }

        // 处理输入
        self.handle_input(&ctx, &response, rect, term, cfg, has_focus, &mut out);

        // 渲染
        self.paint(&ctx, rect, term, cfg, &response, &mut out);

        // 滚动条
        self.paint_scrollbar(ui, rect, term, cfg);

        // 搜索栏
        if self.search_open {
            self.paint_search_bar(ui, rect, term, cfg, &mut out);
        }

        // 收集 alacritty 事件产生的待写数据
        term.drain_events();
        out.write.extend(term.take_pending_write());

        if term.bell_count > 0 {
            out.bell = true;
            term.bell_count = 0;
        }

        out
    }

    fn handle_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        rect: Rect,
        term: &mut Terminal,
        cfg: &ViewConfig,
        has_focus: bool,
        out: &mut ViewOutput,
    ) {
        let mode = *term.term.mode();

        // 标签文本（AI 消息、监控详情等）里存在选区时，Ctrl+C 必须交给 egui 的
        // 标签选区复制；否则终端会把 Copy 事件吞掉并当成 ^C 发给远程程序，
        // 表现为「AI 消息能选中，但按 Ctrl+C 复制不了」。
        let label_selection_active = ctx
            .plugin_opt::<egui::text_selection::LabelSelectionState>()
            .map(|p| p.lock().has_selection())
            .unwrap_or(false);

        // 键盘
        if has_focus {
            let events = ctx.input(|i| i.events.clone());
            for ev in &events {
                match ev {
                    egui::Event::Text(text) => {
                        // 过滤控制字符（由 Key 事件处理）
                        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
                        if !filtered.is_empty() {
                            out.write.extend(filtered.as_bytes());
                        }
                    }
                    egui::Event::Paste(text) => {
                        out.write.extend(keymap::encode_paste(text, mode));
                    }
                    // egui-winit 把 Ctrl+C / Ctrl+X 截成 Copy / Cut 事件（不再发 Key 事件），
                    // 所以终端收不到 Ctrl+C。有选区先复制，没有选区就把 ^C (0x03) 发给前台程序。
                    egui::Event::Copy => {
                        if label_selection_active {
                            // 留给本帧稍后渲染的 egui Label 选区处理
                            continue;
                        }
                        let mut copied = false;
                        if let Some(text) = term.selection_text() {
                            if text.is_empty() {
                                // 空选区视同无选区
                            } else {
                                ctx.copy_text(text.clone());
                                out.copied = Some(text);
                                copied = true;
                            }
                        }
                        if !copied {
                            out.write.push(0x03);
                        }
                    }
                    egui::Event::Cut => {
                        if label_selection_active {
                            // 标签选区按 egui 约定也响应 Cut 事件（复制选区）
                            continue;
                        }
                        out.write.push(0x18);
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. } => {
                        // 快捷键：Ctrl+Shift+C 复制 / Ctrl+Shift+V 粘贴 / Ctrl+Shift+F 搜索
                        if modifiers.ctrl && modifiers.shift {
                            match key {
                                egui::Key::C => {
                                    if let Some(text) = term.selection_text() {
                                        ctx.copy_text(text.clone());
                                        out.copied = Some(text);
                                    }
                                    continue;
                                }
                                egui::Key::V => {
                                    // 粘贴由 Event::Paste 处理；这里兜底
                                    if let Ok(mut cb) = arboard::Clipboard::new() {
                                        if let Ok(text) = cb.get_text() {
                                            out.write.extend(keymap::encode_paste(&text, mode));
                                        }
                                    }
                                    continue;
                                }
                                egui::Key::F => {
                                    self.search_open = !self.search_open;
                                    if self.search_open {
                                        self.search_text.clear();
                                        term.search_set("");
                                    }
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        // Ctrl+Insert 复制 / Shift+Insert 粘贴
                        if modifiers.ctrl && *key == egui::Key::Insert {
                            if let Some(text) = term.selection_text() {
                                ctx.copy_text(text.clone());
                                out.copied = Some(text);
                            }
                            continue;
                        }
                        if modifiers.shift && !modifiers.ctrl && *key == egui::Key::Insert {
                            if let Ok(mut cb) = arboard::Clipboard::new() {
                                if let Ok(text) = cb.get_text() {
                                    out.write.extend(keymap::encode_paste(&text, mode));
                                }
                            }
                            continue;
                        }
                        // 翻页滚动（无修饰键时）
                        if !modifiers.ctrl && !modifiers.alt {
                            match key {
                                egui::Key::PageUp if modifiers.shift => {
                                    term.scroll_page(true);
                                    continue;
                                }
                                egui::Key::PageDown if modifiers.shift => {
                                    term.scroll_page(false);
                                    continue;
                                }
                                egui::Key::Home if modifiers.shift => {
                                    term.scroll_top();
                                    continue;
                                }
                                egui::Key::End if modifiers.shift => {
                                    term.scroll_bottom();
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        if let Some(bytes) = keymap::encode_key(ev, mode) {
                            out.write.extend(bytes);
                            // 输入时回到底部
                            if term.display_offset() > 0 {
                                term.scroll_bottom();
                            }
                        }
                    }
                    _ => {}
                }
            }
            // 消费掉已处理的按键，避免 egui 其它控件重复响应；
            // 但标签选区存在时保留 Copy/Cut，交给 egui Label 选区复制。
            ctx.input_mut(|i| {
                i.events.retain(|ev| {
                    if label_selection_active
                        && matches!(ev, egui::Event::Copy | egui::Event::Cut)
                    {
                        return true;
                    }
                    !matches!(
                        ev,
                        egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Copy
                            | egui::Event::Cut
                            | egui::Event::Key { pressed: true, .. }
                    )
                });
            });
        }

        // 鼠标滚轮
        if response.hovered() {
            let scroll = ctx.input(|i| i.smooth_scroll_delta());
            if scroll.y.abs() > 0.0 {
                let lines_delta = (scroll.y / self.cell_h).round() as i32;
                if lines_delta != 0 {
                    if let Some(bytes) = keymap::scroll_as_arrows(lines_delta, mode) {
                        out.write.extend(bytes);
                    } else {
                        term.scroll(lines_delta);
                    }
                }
                ctx.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            }
        }

        // 鼠标选择
        let pointer_pos = ctx.input(|i| i.pointer.interact_pos());
        let primary_down = ctx.input(|i| i.pointer.button_down(egui::PointerButton::Primary));
        let primary_pressed = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
        let primary_released = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary));

        // 只有真正点到终端（未被 AI 弹窗等上层窗口遮挡）时才开始选择，
        // 否则拖动弹窗标题栏时会把下方终端也拖出一段选区。
        if primary_pressed && response.contains_pointer() {
            let now = ctx.input(|i| i.time);
            let pos = pointer_pos.unwrap_or(Pos2::ZERO);
            // 双击/三击判定
            if now - self.last_click_time < 0.4 && (pos - self.last_click_pos).length() < 6.0 {
                self.click_count += 1;
            } else {
                self.click_count = 1;
            }
            self.last_click_time = now;
            self.last_click_pos = pos;

            let point = self.pos_to_point(pos, rect, term);
            let side = self.pos_to_side(pos, rect);
            let ty = match self.click_count {
                2 => SelectionType::Semantic,
                3 => SelectionType::Lines,
                _ => SelectionType::Simple,
            };
            term.term.selection = Some(Selection::new(ty, point, side));
            self.selecting = true;

            // 双击语义选择：扩展到词边界
            if self.click_count == 2 {
                self.expand_semantic(term, point);
            } else if self.click_count >= 3 {
                self.expand_line(term, point);
            }
        }

        if self.selecting && primary_down {
            if let Some(pos) = pointer_pos {
                let point = self.pos_to_point(pos, rect, term);
                let side = self.pos_to_side(pos, rect);
                if let Some(sel) = &mut term.term.selection {
                    sel.update(point, side);
                }
                // 拖到边缘自动滚动
                if pos.y < rect.top() + self.cell_h {
                    term.scroll(1);
                } else if pos.y > rect.bottom() - self.cell_h {
                    term.scroll(-1);
                }
            }
        }

        if primary_released && self.selecting {
            self.selecting = false;
            if cfg.copy_on_select {
                if let Some(text) = term.selection_text() {
                    if !text.is_empty() {
                        ctx.copy_text(text.clone());
                        out.copied = Some(text);
                    }
                }
            }
        }

        // 右键粘贴
        if cfg.right_click_paste && response.secondary_clicked() {
            if let Ok(mut cb) = arboard::Clipboard::new() {
                if let Ok(text) = cb.get_text() {
                    out.write.extend(keymap::encode_paste(&text, mode));
                }
            }
        }

        // Ctrl+点击 URL
        if response.clicked() && ctx.input(|i| i.modifiers.ctrl) {
            if let Some(pos) = pointer_pos {
                let point = self.pos_to_point(pos, rect, term);
                if let Some(url) = self.url_at(term, point) {
                    out.open_url = Some(url);
                }
            }
        }
    }

    fn expand_semantic(&self, term: &mut Terminal, point: Point) {
        let grid = term.term.grid();
        let line = point.line;
        if line < grid.topmost_line() || line > grid.bottommost_line() {
            return;
        }
        let row = &grid[line];
        let cols = grid.columns();
        let escape = term.term.semantic_escape_chars();
        let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '/';
        let mut start = point.column.0;
        let mut end = point.column.0;
        while start > 0 {
            let c = row[Column(start - 1)].c;
            if !is_word(c) || escape.contains(c) {
                break;
            }
            start -= 1;
        }
        while end + 1 < cols {
            let c = row[Column(end + 1)].c;
            if !is_word(c) || escape.contains(c) {
                break;
            }
            end += 1;
        }
        if let Some(sel) = &mut term.term.selection {
            sel.update(Point::new(line, Column(start)), Side::Left);
            // 重新设置起点
            *sel = Selection::new(SelectionType::Simple, Point::new(line, Column(start)), Side::Left);
            sel.update(Point::new(line, Column(end)), Side::Right);
        }
    }

    fn expand_line(&self, term: &mut Terminal, point: Point) {
        let grid = term.term.grid();
        let cols = grid.columns();
        if let Some(sel) = &mut term.term.selection {
            *sel = Selection::new(SelectionType::Lines, Point::new(point.line, Column(0)), Side::Left);
            sel.update(Point::new(point.line, Column(cols - 1)), Side::Right);
        }
    }

    fn url_at(&self, term: &Terminal, point: Point) -> Option<String> {
        let grid = term.term.grid();
        if point.line < grid.topmost_line() || point.line > grid.bottommost_line() {
            return None;
        }
        let row = &grid[point.line];
        let cols = grid.columns();
        // 提取整行文本
        let mut text = String::new();
        for c in 0..cols {
            text.push(row[Column(c)].c);
        }
        // 查找包含 point.column 的 URL
        let re = regex::Regex::new(r#"https?://[^\s<>'"`]+"#).ok()?;
        for m in re.find_iter(&text) {
            let start = text[..m.start()].chars().count();
            let end = start + m.as_str().chars().count();
            if point.column.0 >= start && point.column.0 < end {
                return Some(m.as_str().to_string());
            }
        }
        None
    }

    fn pos_to_point(&self, pos: Pos2, rect: Rect, term: &Terminal) -> Point {
        let col = ((pos.x - rect.left()) / self.cell_w).floor().max(0.0) as usize;
        let row = ((pos.y - rect.top()) / self.cell_h).floor().max(0.0) as usize;
        let col = col.min(term.size.cols.saturating_sub(1));
        let row = row.min(term.size.lines.saturating_sub(1));
        let offset = term.display_offset() as i32;
        Point::new(Line(row as i32 - offset), Column(col))
    }

    fn pos_to_side(&self, pos: Pos2, rect: Rect) -> Side {
        let frac = ((pos.x - rect.left()) / self.cell_w).fract();
        if frac < 0.5 { Side::Left } else { Side::Right }
    }

    fn paint(
        &self,
        ctx: &egui::Context,
        rect: Rect,
        term: &mut Terminal,
        cfg: &ViewConfig,
        response: &egui::Response,
        out: &mut ViewOutput,
    ) {
        let painter = ctx.layer_painter(response.layer_id);
        let painter = painter.with_clip_rect(rect);
        let scheme = cfg.scheme;

        // 背景
        painter.rect_filled(rect, 0.0, scheme.background);

        let content = term.term.renderable_content();
        let display_offset = content.display_offset;
        let selection = content.selection;
        let mut cursor = content.cursor;
        // 用户设置优先：程序要求隐藏时保持隐藏，否则用设置里的形状
        if cursor.shape != CursorShape::Hidden {
            cursor.shape = match cfg.cursor_style {
                crate::config::CursorStyle::Block => CursorShape::Block,
                crate::config::CursorStyle::Underline => CursorShape::Underline,
                crate::config::CursorStyle::Bar => CursorShape::Beam,
            };
        }
        let colors = content.colors;
        let mode = content.mode;

        let font_id = FontId::monospace(cfg.font_size);
        let cell_w = self.cell_w;
        let cell_h = self.cell_h;

        // 搜索匹配高亮集合
        let search_matches: Vec<std::ops::RangeInclusive<Point>> = term.search_matches.clone();
        let search_active = term.search_active;

        // 按行聚合渲染
        let mut row_runs: Vec<(i32, Vec<Run>)> = Vec::new();
        let mut cur_line: Option<i32> = None;
        let mut cur_runs: Vec<Run> = Vec::new();

        for indexed in content.display_iter {
            let point = indexed.point;
            let cell = indexed.cell;
            let line = point.line.0;
            if cur_line != Some(line) {
                if let Some(l) = cur_line {
                    row_runs.push((l, std::mem::take(&mut cur_runs)));
                }
                cur_line = Some(line);
            }

            // 跳过宽字符占位
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }

            let mut fg = colors::resolve(cell.fg, scheme, colors, true);
            let mut bg = colors::resolve(cell.bg, scheme, colors, false);
            let flags = cell.flags;

            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::DIM) {
                fg = dim_color(fg);
            }
            if flags.contains(Flags::HIDDEN) {
                fg = bg;
            }

            // 选择高亮
            let selected = selection.as_ref().map(|s| s.contains(point)).unwrap_or(false);
            if selected {
                bg = scheme.selection_bg;
                fg = scheme.selection_fg;
            }

            // 搜索高亮
            let mut search_hit = false;
            let mut search_current = false;
            for (i, m) in search_matches.iter().enumerate() {
                if *m.start() <= point && point <= *m.end() {
                    search_hit = true;
                    if i == search_active {
                        search_current = true;
                    }
                    break;
                }
            }
            if search_hit {
                bg = if search_current {
                    Color32::from_rgb(0xff, 0xd7, 0x00)
                } else {
                    Color32::from_rgb(0x66, 0x55, 0x00)
                };
                fg = if search_current { Color32::BLACK } else { Color32::WHITE };
            }

            // 光标
            let is_cursor = cursor.point == point
                && cursor.shape != CursorShape::Hidden
                && mode.contains(alacritty_terminal::term::TermMode::SHOW_CURSOR);
            if is_cursor && self.blink_on {
                match cursor.shape {
                    CursorShape::Block => {
                        bg = scheme.cursor;
                        fg = scheme.background;
                    }
                    _ => {}
                }
            }

            let wide = flags.contains(Flags::WIDE_CHAR);
            let ch = cell.c;
            let bold = flags.contains(Flags::BOLD);
            let italic = flags.contains(Flags::ITALIC);
            let underline = flags.intersects(Flags::ALL_UNDERLINES);
            let strikeout = flags.contains(Flags::STRIKEOUT);

            // 合并到 run
            let run_key = RunKey { fg, bg, bold, italic, underline, strikeout, wide };
            if let Some(last) = cur_runs.last_mut() {
                if last.key == run_key && last.end_col == point.column.0 {
                    last.text.push(ch);
                    last.end_col = point.column.0 + if wide { 2 } else { 1 };
                    continue;
                }
            }
            cur_runs.push(Run {
                key: run_key,
                start_col: point.column.0,
                end_col: point.column.0 + if wide { 2 } else { 1 },
                text: ch.to_string(),
            });
        }
        if let Some(l) = cur_line {
            row_runs.push((l, cur_runs));
        }

        // 绘制
        for (line, runs) in row_runs {
            let y = rect.top() + (line + display_offset as i32) as f32 * cell_h;
            if y + cell_h < rect.top() || y > rect.bottom() {
                continue;
            }
            for run in runs {
                let x = rect.left() + run.start_col as f32 * cell_w;
                let w = (run.end_col - run.start_col) as f32 * cell_w;
                let run_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, cell_h));
                // 背景
                if run.key.bg != scheme.background {
                    painter.rect_filled(run_rect, 0.0, run.key.bg);
                }
                // 文本
                let text = &run.text;
                if text.trim().is_empty() && !run.key.underline && !run.key.strikeout {
                    continue;
                }
                let font = font_id.clone();
                let galley = painter.layout_no_wrap(text.clone(), font.clone(), run.key.fg);
                let text_pos = Pos2::new(x, y + (cell_h - galley.size().y) * 0.5);
                painter.galley(text_pos, galley.clone(), run.key.fg);
                if run.key.bold {
                    // 粗体：再画一遍偏移 0.5px
                    painter.galley(text_pos + Vec2::new(0.5, 0.0), galley, run.key.fg);
                }
                if run.key.underline {
                    let uy = y + cell_h - 2.0;
                    painter.line_segment(
                        [Pos2::new(x, uy), Pos2::new(x + w, uy)],
                        Stroke::new(1.0, run.key.fg),
                    );
                }
                if run.key.strikeout {
                    let sy = y + cell_h * 0.5;
                    painter.line_segment(
                        [Pos2::new(x, sy), Pos2::new(x + w, sy)],
                        Stroke::new(1.0, run.key.fg),
                    );
                }
            }
        }

        // 非块状光标
        if cursor.shape != CursorShape::Hidden
            && cursor.shape != CursorShape::Block
            && mode.contains(alacritty_terminal::term::TermMode::SHOW_CURSOR)
            && self.blink_on
        {
            let cx = rect.left() + cursor.point.column.0 as f32 * cell_w;
            let cy = rect.top() + (cursor.point.line.0 + display_offset as i32) as f32 * cell_h;
            match cursor.shape {
                CursorShape::Underline => {
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(cx, cy + cell_h - 2.0), Vec2::new(cell_w, 2.0)),
                        0.0,
                        scheme.cursor,
                    );
                }
                CursorShape::Beam => {
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(2.0, cell_h)),
                        0.0,
                        scheme.cursor,
                    );
                }
                CursorShape::HollowBlock => {
                    painter.rect_stroke(
                        Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(cell_w, cell_h)),
                        0.0,
                        Stroke::new(1.0, scheme.cursor),
                        egui::StrokeKind::Inside,
                    );
                }
                _ => {}
            }
        }

        let _ = out;
    }

    fn paint_scrollbar(&mut self, ui: &mut Ui, rect: Rect, term: &mut Terminal, cfg: &ViewConfig) {
        let history = term.history_size();
        if history == 0 {
            return;
        }
        let offset = term.display_offset();
        let lines = term.size.lines;
        let total = history + lines;
        let bar_w = 8.0;
        let bar_rect = Rect::from_min_size(
            Pos2::new(rect.right() - bar_w, rect.top()),
            Vec2::new(bar_w, rect.height()),
        );
        let painter = ui.painter_at(bar_rect);
        painter.rect_filled(bar_rect, 4.0, Color32::from_black_alpha(40));

        let thumb_h = (rect.height() * lines as f32 / total as f32).max(20.0);
        let max_offset = history as f32;
        let frac = if max_offset > 0.0 { offset as f32 / max_offset } else { 0.0 };
        // offset=0 在底部
        let thumb_y = bar_rect.bottom() - thumb_h - frac * (bar_rect.height() - thumb_h);
        let thumb_rect = Rect::from_min_size(Pos2::new(bar_rect.left(), thumb_y), Vec2::new(bar_w, thumb_h));

        let id = ui.scope_id().with("term_scrollbar");
        let response = ui.interact(bar_rect, id, Sense::click_and_drag());
        let hovered = response.hovered() || response.dragged();
        let color = if hovered {
            Color32::from_white_alpha(120)
        } else {
            Color32::from_white_alpha(60)
        };
        painter.rect_filled(thumb_rect, 4.0, color);

        if response.dragged() {
            if let Some(pos) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                let rel = (bar_rect.bottom() - thumb_h * 0.5 - pos.y) / (bar_rect.height() - thumb_h);
                let new_offset = (rel.clamp(0.0, 1.0) * max_offset).round() as i32;
                let delta = new_offset - offset as i32;
                if delta != 0 {
                    term.scroll(delta);
                }
            }
        } else if response.clicked() {
            if let Some(pos) = ui.ctx().input(|i| i.pointer.interact_pos()) {
                let rel = (bar_rect.bottom() - thumb_h * 0.5 - pos.y) / (bar_rect.height() - thumb_h);
                let new_offset = (rel.clamp(0.0, 1.0) * max_offset).round() as i32;
                let delta = new_offset - offset as i32;
                if delta != 0 {
                    term.scroll(delta);
                }
            }
        }
        let _ = cfg;
    }

    fn paint_search_bar(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        term: &mut Terminal,
        cfg: &ViewConfig,
        out: &mut ViewOutput,
    ) {
        let bar_h = 32.0;
        let bar_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 320.0, rect.top() + 4.0),
            Vec2::new(316.0, bar_h),
        );
        let painter = ui.painter_at(bar_rect);
        painter.rect_filled(bar_rect, 6.0, ui.visuals().window_fill);
        painter.rect_stroke(bar_rect, 6.0, Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color), egui::StrokeKind::Inside);

        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar_rect.shrink(4.0))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let edit = egui::TextEdit::singleline(&mut self.search_text)
            .hint_text("搜索…")
            .desired_width(180.0)
            .font(FontId::monospace(cfg.font_size));
        let resp = child.add(edit);
        if resp.changed() {
            term.search_set(&self.search_text);
        }
        if resp.lost_focus() && child.input(|i| i.key_pressed(egui::Key::Enter)) {
            term.search_next(!child.input(|i| i.modifiers.shift));
        }
        let count = term.search_matches.len();
        let label = if count > 0 {
            format!("{}/{}", term.search_active + 1, count)
        } else if self.search_text.is_empty() {
            String::new()
        } else {
            "无结果".into()
        };
        child.label(label);
        if child.small_button("▲").clicked() {
            term.search_next(false);
        }
        if child.small_button("▼").clicked() {
            term.search_next(true);
        }
        if child.small_button("✕").clicked() {
            self.search_open = false;
            term.search_set("");
        }
        let _ = out;
    }
}

#[derive(Clone, PartialEq)]
struct RunKey {
    fg: Color32,
    bg: Color32,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
    wide: bool,
}

struct Run {
    key: RunKey,
    start_col: usize,
    end_col: usize,
    text: String,
}

fn dim_color(c: Color32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (c.r() as f32 * 0.66) as u8,
        (c.g() as f32 * 0.66) as u8,
        (c.b() as f32 * 0.66) as u8,
        c.a(),
    )
}
