//! AI 设置窗口：OpenAI 兼容接口（自定义模型）参数。

use crate::config::{Settings, Vault};
use egui::RichText;

pub struct AiSettingsDraft {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f32,
    pub top_p: f32,
    pub max_tokens: u32,
    pub timeout_secs: u64,
    pub max_tool_rounds: usize,
    pub system_prompt: String,
    pub confirm_tools: bool,
    pub enable_tools: bool,
    show_key: bool,
}

impl AiSettingsDraft {
    pub fn from_settings(s: &Settings, vault: &Vault) -> Self {
        Self {
            base_url: s.ai_base_url.clone(),
            api_key: vault.decrypt_opt(&s.ai_api_key_enc).unwrap_or_default(),
            model: s.ai_model.clone(),
            temperature: s.ai_temperature,
            top_p: s.ai_top_p,
            max_tokens: s.ai_max_tokens,
            timeout_secs: s.ai_timeout_secs,
            max_tool_rounds: s.ai_max_tool_rounds,
            system_prompt: s.ai_system_prompt.clone(),
            confirm_tools: s.ai_confirm_tools,
            enable_tools: s.ai_enable_tools,
            show_key: false,
        }
    }

    pub fn apply(&self, s: &mut Settings, vault: &Vault) {
        s.ai_base_url = self.base_url.trim().to_string();
        let key = self.api_key.trim();
        s.ai_api_key_enc = if key.is_empty() {
            None
        } else {
            Some(vault.encrypt(key))
        };
        s.ai_model = self.model.trim().to_string();
        s.ai_temperature = self.temperature.clamp(0.0, 2.0);
        s.ai_top_p = self.top_p.clamp(0.0, 1.0);
        s.ai_max_tokens = self.max_tokens.clamp(1, 2_000_000);
        s.ai_timeout_secs = self.timeout_secs.clamp(10, 1200);
        s.ai_max_tool_rounds = self.max_tool_rounds.clamp(1, 500);
        s.ai_system_prompt = self.system_prompt.clone();
        s.ai_confirm_tools = self.confirm_tools;
        s.ai_enable_tools = self.enable_tools;
    }
}

/// 渲染 AI 设置窗口。返回 true 表示点击了保存。
pub fn show(ctx: &egui::Context, draft: &mut AiSettingsDraft, open: &mut bool) -> bool {
    let mut saved = false;
    let mut cancel = false;
    let mut window_open = true;
    egui::Window::new("AI 设置")
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .open(&mut window_open)
        .collapsible(false)
        .resizable(true)
        .default_width(560.0)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(560.0).show(ui, |ui| {
                ui.label(RichText::new("OpenAI 兼容接口（自定义模型）").strong());
                ui.label(
                    RichText::new("请求 {API 地址}/chat/completions，地址填到 /v1 即可自动补全。")
                        .small()
                        .color(egui::Color32::GRAY),
                );
                ui.add_space(6.0);

                egui::Grid::new("ai_set_basic")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("API 地址:");
                        ui.add(
                            egui::TextEdit::singleline(&mut draft.base_url)
                                .desired_width(380.0)
                                .hint_text("https://api.openai.com/v1"),
                        );
                        ui.end_row();

                        ui.label("API Key:");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.api_key)
                                    .password(!draft.show_key)
                                    .desired_width(300.0)
                                    .hint_text("sk-...（本地接口可留空）"),
                            );
                            ui.checkbox(&mut draft.show_key, "显示");
                        });
                        ui.end_row();

                        ui.label("模型:");
                        ui.add(
                            egui::TextEdit::singleline(&mut draft.model)
                                .desired_width(380.0)
                                .hint_text("自定义模型名称"),
                        );
                        ui.end_row();

                        ui.label("最大输出 tokens:");
                        ui.add(
                            egui::DragValue::new(&mut draft.max_tokens)
                                .range(1..=2_000_000)
                                .speed(1024),
                        );
                        ui.end_row();
                    });
                ui.label(
                    RichText::new("API Key 使用本机 Vault 加密后保存在 settings.json，不会上传到其它地方。")
                        .small()
                        .color(egui::Color32::GRAY),
                );

                ui.separator();
                egui::CollapsingHeader::new("高级参数")
                    .default_open(false)
                    .show(ui, |ui| {
                        egui::Grid::new("ai_set_adv")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("温度:");
                                ui.add(
                                    egui::Slider::new(&mut draft.temperature, 0.0..=2.0)
                                        .fixed_decimals(2),
                                );
                                ui.end_row();

                                ui.label("Top P:");
                                ui.add(
                                    egui::Slider::new(&mut draft.top_p, 0.0..=1.0)
                                        .fixed_decimals(2),
                                );
                                ui.end_row();

                                ui.label("响应超时(秒):");
                                ui.add(
                                    egui::DragValue::new(&mut draft.timeout_secs)
                                        .range(10..=1200),
                                );
                                ui.end_row();

                                ui.label("最大工具轮数:");
                                ui.add(
                                    egui::DragValue::new(&mut draft.max_tool_rounds)
                                        .range(1..=500),
                                );
                                ui.end_row();
                            });
                    });

                ui.separator();
                ui.heading("工具调用");
                ui.checkbox(
                    &mut draft.enable_tools,
                    "允许 AI 调用工具控制当前服务器（SSH 命令 / SFTP 文件读写）",
                );
                ui.checkbox(
                    &mut draft.confirm_tools,
                    "执行命令与写入文件前需要我确认",
                );
                ui.label(
                    RichText::new("关闭确认后 AI 会自动执行命令，请仅在可信环境使用。")
                        .small()
                        .color(egui::Color32::from_rgb(0xe5, 0xc0, 0x7b)),
                );

                ui.separator();
                ui.label("系统提示词:");
                ui.add(
                    egui::TextEdit::multiline(&mut draft.system_prompt)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY)
                        .font(egui::FontId::proportional(13.0)),
                );

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("⎙ 保存").clicked() {
                        saved = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });
        });
    if saved || cancel || !window_open {
        *open = false;
    }
    saved
}
