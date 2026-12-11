//! 应用主题：FinalShell 风格深色/浅色。

use crate::config::AppTheme;
use egui::{Color32, CornerRadius, Stroke, Style, Visuals};

pub fn apply(ctx: &egui::Context, theme: AppTheme) {
    let mut style = Style::default();
    match theme {
        AppTheme::Dark => {
            let mut v = Visuals::dark();
            v.override_text_color = Some(Color32::from_rgb(0xd4, 0xd4, 0xd4));
            v.panel_fill = Color32::from_rgb(0x25, 0x25, 0x26);
            v.window_fill = Color32::from_rgb(0x2d, 0x2d, 0x30);
            v.extreme_bg_color = Color32::from_rgb(0x1e, 0x1e, 0x1e);
            v.faint_bg_color = Color32::from_rgb(0x2a, 0x2a, 0x2b);
            v.code.bg_color = Color32::from_rgb(0x1e, 0x1e, 0x1e);
            v.widgets.noninteractive.bg_fill = Color32::from_rgb(0x2d, 0x2d, 0x30);
            v.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(0x2d, 0x2d, 0x30);
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, Color32::from_rgb(0xc8, 0xc8, 0xc8));
            v.widgets.inactive.bg_fill = Color32::from_rgb(0x33, 0x33, 0x37);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x33, 0x33, 0x37);
            v.widgets.hovered.bg_fill = Color32::from_rgb(0x3e, 0x3e, 0x42);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x3e, 0x3e, 0x42);
            v.widgets.active.bg_fill = Color32::from_rgb(0x00, 0x7a, 0xcc);
            v.widgets.active.weak_bg_fill = Color32::from_rgb(0x00, 0x7a, 0xcc);
            v.selection.bg_fill = Color32::from_rgb(0x26, 0x4f, 0x78);
            v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(0xd4, 0xd4, 0xd4));
            v.hyperlink_color = Color32::from_rgb(0x3b, 0x8e, 0xea);
            v.warn_fg_color = Color32::from_rgb(0xe5, 0xc0, 0x7b);
            v.error_fg_color = Color32::from_rgb(0xf1, 0x4c, 0x4c);
            style.visuals = v;
        }
        AppTheme::Light => {
            let mut v = Visuals::light();
            v.panel_fill = Color32::from_rgb(0xf3, 0xf3, 0xf3);
            v.window_fill = Color32::from_rgb(0xff, 0xff, 0xff);
            v.extreme_bg_color = Color32::from_rgb(0xff, 0xff, 0xff);
            v.widgets.active.bg_fill = Color32::from_rgb(0x00, 0x7a, 0xcc);
            v.selection.bg_fill = Color32::from_rgb(0xad, 0xd6, 0xff);
            style.visuals = v;
        }
    }
    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    style.spacing.button_padding = egui::vec2(8.0, 3.0);
    style.spacing.window_margin = egui::Margin::same(8);
    style.spacing.menu_margin = egui::Margin::same(4);
    style.visuals.window_corner_radius = CornerRadius::same(6);
    style.visuals.menu_corner_radius = CornerRadius::same(6);
    style.visuals.window_shadow = egui::Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(96),
    };
    let t = match theme {
        AppTheme::Dark => egui::Theme::Dark,
        AppTheme::Light => egui::Theme::Light,
    };
    ctx.set_style_of(t, style);
    ctx.set_theme(t);
}

/// 状态颜色
pub fn status_color(state: &crate::ssh::SessionState) -> Color32 {
    use crate::ssh::SessionState::*;
    match state {
        Connected => Color32::from_rgb(0x23, 0xd1, 0x8b),
        Connecting | Authenticating | Reconnecting => Color32::from_rgb(0xe5, 0xc0, 0x7b),
        Disconnected(_) => Color32::from_rgb(0x88, 0x88, 0x88),
        Failed(_) => Color32::from_rgb(0xf1, 0x4c, 0x4c),
    }
}
