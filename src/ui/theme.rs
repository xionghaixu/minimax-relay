// ui/theme.rs - 配色、字体、样式、程序化图标与通用界面组件
use eframe::egui;

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(14, 159, 110);
pub const TEXT: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
pub const MUTED: egui::Color32 = egui::Color32::from_rgb(100, 116, 139);
pub const BORDER: egui::Color32 = egui::Color32::from_rgb(226, 232, 240);
pub const INPUT_BG: egui::Color32 = egui::Color32::from_rgb(248, 250, 252);
pub const INPUT_BORDER: egui::Color32 = egui::Color32::from_rgb(203, 213, 225);
pub const BG: egui::Color32 = egui::Color32::from_rgb(245, 247, 249);
pub const CARD: egui::Color32 = egui::Color32::WHITE;
pub const OK_COLOR: egui::Color32 = egui::Color32::from_rgb(14, 159, 110);
pub const WARN_COLOR: egui::Color32 = egui::Color32::from_rgb(217, 119, 6);
pub const ERR_COLOR: egui::Color32 = egui::Color32::from_rgb(220, 38, 38);

pub fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if !title.is_empty() {
                ui.label(egui::RichText::new(title).size(13.5).strong().color(TEXT));
                ui.add_space(10.0);
            }
            add(ui);
        });
    ui.add_space(12.0);
}

pub fn alert_banner(
    ui: &mut egui::Ui,
    is_error: bool,
    title: &str,
    lines: &[String],
    hint_text: &str,
    buttons: impl FnOnce(&mut egui::Ui),
) {
    let (fill, stroke, title_color) = if is_error {
        (
            egui::Color32::from_rgb(253, 243, 243),
            egui::Color32::from_rgb(240, 205, 205),
            ERR_COLOR,
        )
    } else {
        (
            egui::Color32::from_rgb(255, 251, 235),
            egui::Color32::from_rgb(253, 230, 138),
            WARN_COLOR,
        )
    };
    egui::Frame::NONE
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, stroke))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(title).color(title_color).strong());
                    for line in lines {
                        ui.label(egui::RichText::new(line).size(11.5).color(TEXT));
                    }
                    if !hint_text.is_empty() {
                        ui.label(egui::RichText::new(hint_text).size(11.0).color(MUTED));
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    buttons(ui);
                });
            });
        });
    ui.add_space(12.0);
}

pub fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 22);
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.0).strong().color(color));
        });
}

pub fn model_chip(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (fill, stroke, text_color) = if selected {
        (
            egui::Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 24),
            egui::Stroke::new(1.5_f32, ACCENT),
            ACCENT,
        )
    } else {
        (CARD, egui::Stroke::new(1.0_f32, BORDER), TEXT)
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .size(12.5)
                .strong()
                .color(text_color),
        )
        .fill(fill)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(8))
        .min_size(egui::vec2(0.0, 30.0)),
    )
}

pub fn tab_button(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let font = egui::FontId::proportional(13.5);
    let measured =
        ui.painter()
            .layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::WHITE);
    let size = egui::vec2(measured.size().x + 24.0, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let color = if selected {
        TEXT
    } else if response.hovered() {
        egui::Color32::from_rgb(60, 74, 78)
    } else {
        MUTED
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, color);
    if selected {
        let underline = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 10.0, rect.bottom() - 2.0),
            egui::pos2(rect.right() - 10.0, rect.bottom()),
        );
        ui.painter()
            .rect_filled(underline, egui::CornerRadius::same(1), ACCENT);
    }
    response
}

pub fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(text)
                .size(13.0)
                .color(egui::Color32::WHITE),
        )
        .fill(ACCENT)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(6))
        .min_size(egui::vec2(0.0, 28.0)),
    )
}

pub fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(12.5).color(TEXT))
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0_f32, BORDER))
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0)),
    )
}

pub fn danger_ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(12.5).color(ERR_COLOR))
            .fill(egui::Color32::from_rgb(254, 242, 242))
            .stroke(egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgb(254, 202, 202),
            ))
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0)),
    )
}

pub fn status_pill(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(format!("● {text}"))
                    .size(12.0)
                    .strong()
                    .color(color),
            );
        });
}

pub fn page_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(title).size(23.0).strong().color(TEXT));
    if !subtitle.is_empty() {
        ui.add_space(2.0);
        ui.label(egui::RichText::new(subtitle).size(11.5).color(MUTED));
    }
    ui.add_space(14.0);
}

pub fn metric(ui: &mut egui::Ui, label: &str, value: &str, sub: &str, color: egui::Color32) {
    egui::Frame::NONE
        .fill(INPUT_BG)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(64.0);
            ui.label(egui::RichText::new(label).size(11.5).color(MUTED));
            ui.add_space(3.0);
            ui.label(egui::RichText::new(value).size(19.0).strong().color(color));
            ui.add_space(2.0);
            let sub_text = if sub.is_empty() { " " } else { sub };
            ui.label(egui::RichText::new(sub_text).size(10.5).color(MUTED));
        });
}

pub fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.add_sized(
        [68.0, 28.0],
        egui::Label::new(egui::RichText::new(text).size(12.5).color(MUTED)),
    );
}

pub fn singleline_input<'a>(
    text: &'a mut dyn egui::TextBuffer,
    width: f32,
    interactive: bool,
) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(text)
        .interactive(interactive)
        .font(egui::TextStyle::Monospace)
        .margin(egui::Margin::symmetric(10, 6))
        .desired_width(width)
}

pub fn grid_label(ui: &mut egui::Ui, text: &str) {
    ui.add_sized(
        [110.0, 28.0],
        egui::Label::new(egui::RichText::new(text).size(12.5).color(MUTED)),
    );
}

pub fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(13.0).strong().color(TEXT));
    ui.add_space(8.0);
}

pub fn section_divider(ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(12.0);
}

pub fn mini_tab(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (fill, stroke, text_color) = if selected {
        (
            egui::Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 24),
            egui::Stroke::new(1.0_f32, ACCENT),
            ACCENT,
        )
    } else {
        (INPUT_BG, egui::Stroke::new(1.0_f32, BORDER), MUTED)
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .size(11.5)
                .strong()
                .color(text_color),
        )
        .fill(fill)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(6))
        .min_size(egui::vec2(0.0, 28.0)),
    )
}

pub fn anthropic_snippet(base: &str, key: &str, model: &str) -> String {
    format!(
        "$env:ANTHROPIC_BASE_URL=\"{base}\"\n$env:ANTHROPIC_AUTH_TOKEN=\"{key}\"\n$env:ANTHROPIC_MODEL=\"{model}\""
    )
}

pub fn openai_chat_snippet(base: &str, key: &str, model: &str) -> String {
    format!(
        "$env:OPENAI_BASE_URL=\"{base}/v1\"\n$env:OPENAI_API_KEY=\"{key}\"\n$env:OPENAI_MODEL=\"{model}\""
    )
}

pub fn openai_responses_snippet(base: &str, key: &str, model: &str) -> String {
    format!(
        "POST {base}/v1/responses\nAuthorization: Bearer {key}\n{{\"model\":\"{model}\",\"input\":\"hello\"}}"
    )
}

pub fn fmt_remaining(sec: i64) -> String {
    if sec <= 0 {
        return "已过期".to_string();
    }
    let days = sec / 86400;
    let hours = (sec % 86400) / 3600;
    let mins = (sec % 3600) / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时")
    } else if hours > 0 {
        format!("{hours} 小时 {mins} 分")
    } else {
        format!("{mins} 分")
    }
}

pub fn first_line(text: &str) -> String {
    let line: String = text.lines().next().unwrap_or("").chars().take(46).collect();
    if text.lines().next().unwrap_or("").chars().count() > 46 {
        format!("{line}…")
    } else {
        line
    }
}

pub fn install_fonts(ctx: &egui::Context) {
    let candidates = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    ];
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded = false;
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes).into());
            loaded = true;
            break;
        }
    }
    if !loaded {
        tracing::warn!("未找到中文字体（msyh.ttc / simhei.ttf），中文可能显示为方块");
        return;
    }
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "cjk".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("cjk".to_owned());
    ctx.set_fonts(fonts);
}

pub fn install_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::light();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = INPUT_BG;
    v.faint_bg_color = INPUT_BG;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_fill = INPUT_BG;
    v.widgets.inactive.weak_bg_fill = INPUT_BG;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, INPUT_BORDER);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(242, 247, 245);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(242, 247, 245);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    v.widgets.active.bg_fill = egui::Color32::from_rgb(232, 244, 240);
    v.widgets.active.weak_bg_fill = egui::Color32::from_rgb(232, 244, 240);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, ACCENT);
    v.widgets.open.bg_fill = CARD;
    v.widgets.open.weak_bg_fill = CARD;
    v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 5.0);
    style.spacing.interact_size.y = 26.0;
    ctx.set_style(style);
}

pub fn make_icon(size: u32) -> egui::IconData {
    egui::IconData {
        rgba: make_icon_rgba(size),
        width: size,
        height: size,
    }
}

/// 程序化生成图标：绿色渐变圆角方块 + 白色 “M”
pub fn make_icon_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    for y in 0..size {
        for x in 0..size {
            let fx = (x as f32 + 0.5) / s;
            let fy = (y as f32 + 0.5) / s;

            let r = 0.24f32;
            let qx = (fx - 0.5).abs() - (0.5 - r);
            let qy = (fy - 0.5).abs() - (0.5 - r);
            let dist = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            if dist > 0.0 {
                continue;
            }

            let t = fy.clamp(0.0, 1.0);
            let mut cr = (31.0 + (10.0 - 31.0) * t) as u8;
            let mut cg = (186.0 + (125.0 - 186.0) * t) as u8;
            let mut cb = (134.0 + (88.0 - 134.0) * t) as u8;

            if dist_to_m(fx, fy) < 0.062 {
                cr = 255;
                cg = 255;
                cb = 255;
            }

            let i = ((y * size + x) * 4) as usize;
            rgba[i] = cr;
            rgba[i + 1] = cg;
            rgba[i + 2] = cb;
            rgba[i + 3] = 255;
        }
    }
    rgba
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let c1 = vx * wx + vy * wy;
    let c2 = vx * vx + vy * vy;
    let t = if c2 <= f32::EPSILON {
        0.0
    } else {
        (c1 / c2).clamp(0.0, 1.0)
    };
    let dx = px - (ax + vx * t);
    let dy = py - (ay + vy * t);
    (dx * dx + dy * dy).sqrt()
}

fn dist_to_m(x: f32, y: f32) -> f32 {
    let pts = [
        (0.32f32, 0.70f32),
        (0.32, 0.33),
        (0.50, 0.55),
        (0.68, 0.33),
        (0.68, 0.70),
    ];
    let mut d = f32::MAX;
    for w in pts.windows(2) {
        d = d.min(seg_dist(x, y, w[0].0, w[0].1, w[1].0, w[1].1));
    }
    d
}
