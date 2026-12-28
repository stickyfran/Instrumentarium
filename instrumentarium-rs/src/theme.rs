use eframe::egui;

pub const BG: egui::Color32 = egui::Color32::from_rgb(20, 20, 21); // #141415
pub const SURFACE: egui::Color32 = egui::Color32::from_rgb(25, 25, 27); // #19191b
pub const SURFACE_ALT: egui::Color32 = egui::Color32::from_rgb(35, 35, 37); // #232325
pub const BORDER: egui::Color32 = egui::Color32::from_rgb(52, 52, 56);
pub const TEXT: egui::Color32 = egui::Color32::from_rgb(237, 237, 237);
pub const MUTED: egui::Color32 = egui::Color32::from_rgb(161, 161, 170);

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(59, 130, 246); // blue-500
pub const ACCENT_SOFT: egui::Color32 = egui::Color32::from_rgb(147, 197, 253); // blue-300
pub const SUCCESS: egui::Color32 = egui::Color32::from_rgb(74, 222, 128); // green-400
pub const WARNING: egui::Color32 = egui::Color32::from_rgb(251, 191, 36); // amber-400
pub const DANGER: egui::Color32 = egui::Color32::from_rgb(239, 68, 68); // red-500
pub const DANGER_BG: egui::Color32 = egui::Color32::from_rgb(69, 24, 26);

pub fn apply_theme(ctx: &egui::Context, mode: u8) {
    match mode {
        1 => {
            let mut visuals = egui::Visuals::light();
            visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(59, 130, 246, 80);
            visuals.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
            ctx.set_visuals(visuals);
        }
        2 => {
            let mut visuals = egui::Visuals::dark();
            visuals.window_fill = egui::Color32::BLACK;
            visuals.panel_fill = egui::Color32::BLACK;
            visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(10, 10, 12);
            visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(20, 20, 24);
            visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(40, 40, 48);
            visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.5_f32, egui::Color32::WHITE);
            visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.5_f32, egui::Color32::WHITE);
            visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(59, 130, 246, 130);
            visuals.selection.stroke = egui::Stroke::new(1.5_f32, ACCENT_SOFT);
            ctx.set_visuals(visuals);
        }
        _ => apply_graphite_theme(ctx),
    }
}

pub fn apply_graphite_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG;
    visuals.panel_fill = BG;
    visuals.widgets.noninteractive.bg_fill = SURFACE;
    visuals.widgets.inactive.bg_fill = SURFACE_ALT;
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(45, 45, 48);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, TEXT);
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(59, 130, 246, 70);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT);
    ctx.set_visuals(visuals);
}

pub fn primary_button(label: impl Into<egui::WidgetText>) -> egui::Button<'static> {
    let text = label.into();
    egui::Button::new(text.color(egui::Color32::WHITE))
        .fill(ACCENT)
        .stroke(egui::Stroke::new(1.0_f32, ACCENT_SOFT))
}

pub fn danger_button(label: impl Into<egui::WidgetText>) -> egui::Button<'static> {
    let text = label.into();
    egui::Button::new(text.color(egui::Color32::from_rgb(254, 202, 202)))
        .fill(DANGER_BG)
        .stroke(egui::Stroke::new(1.0_f32, DANGER))
}

pub fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) -> egui::Response {
    let bg = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32);
    let border = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110);
    egui::Frame::new()
        .fill(bg)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(color).small().strong());
        })
        .response
}

pub fn format_badge_color(fmt: &str) -> egui::Color32 {
    match fmt.to_uppercase().as_str() {
        "VST3" => ACCENT_SOFT,
        "VST2" => egui::Color32::from_rgb(196, 181, 253), // violet-300
        "CLAP" => SUCCESS,
        "STANDALONE" => WARNING,
        _ => MUTED,
    }
}

pub fn queue_status_color(status: &str) -> egui::Color32 {
    if status.starts_with("Error") {
        DANGER
    } else if status.starts_with("✓ Completado") || status.starts_with("✓ Stack") || status.contains("Instalado") {
        SUCCESS
    } else if status == "Instalando..." {
        WARNING
    } else if status == "Omitido" {
        MUTED
    } else {
        TEXT
    }
}
