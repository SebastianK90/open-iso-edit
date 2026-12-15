use egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, epaint,
};

pub const BG0: Color32 = Color32::from_rgb(0x0A, 0x0D, 0x14);
pub const BG1: Color32 = Color32::from_rgb(0x10, 0x14, 0x1E);
pub const BG2: Color32 = Color32::from_rgb(0x16, 0x1B, 0x27);
pub const BG3: Color32 = Color32::from_rgb(0x1E, 0x24, 0x33);
pub const BORDER: Color32 = Color32::from_rgb(0x27, 0x2E, 0x40);
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xE9, 0xF2);
pub const WEAK: Color32 = Color32::from_rgb(0x8A, 0x93, 0xA8);
pub const VIOLET: Color32 = Color32::from_rgb(0x8B, 0x5C, 0xF6);
pub const CYAN: Color32 = Color32::from_rgb(0x22, 0xD3, 0xEE);
pub const GREEN: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
pub const AMBER: Color32 = Color32::from_rgb(0xFB, 0xBF, 0x24);
pub const RED: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);
pub const FOLDER: Color32 = Color32::from_rgb(0xF5, 0xC2, 0x5B);

pub fn apply(ctx: &egui::Context) {
    // Embedded fonts are subsets (Latin/Greek/Cyrillic text, hex digits, the icons we
    // use): ~100 KB instead of ~2 MB. Other scripts come from installed system fonts.
    let mut fonts = egui::FontDefinitions::empty();
    let mut add = |name: &str, bytes: &'static [u8], y: f32| {
        let data = egui::FontData::from_static(bytes).tweak(egui::FontTweak {
            y_offset_factor: y,
            ..Default::default()
        });
        fonts
            .font_data
            .insert(name.into(), std::sync::Arc::new(data));
    };
    add(
        "ubuntu",
        include_bytes!("../assets/fonts/Ubuntu-Light.subset.ttf"),
        0.0,
    );
    add(
        "hack",
        include_bytes!("../assets/fonts/Hack-Regular.subset.ttf"),
        0.0,
    );
    add(
        "icons",
        include_bytes!("../assets/fonts/egui-icons.ttf"),
        0.0,
    );
    add(
        "phosphor",
        include_bytes!("../assets/fonts/Phosphor.subset.ttf"),
        0.1,
    );
    let fam = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    fonts.families.insert(
        FontFamily::Proportional,
        fam(&["ubuntu", "icons", "phosphor"]),
    );
    fonts.families.insert(
        FontFamily::Monospace,
        fam(&["hack", "ubuntu", "icons", "phosphor"]),
    );
    add_system_fallbacks(&mut fonts);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG1;
    v.window_fill = BG2;
    v.extreme_bg_color = BG0;
    v.faint_bg_color = Color32::from_rgb(0x13, 0x18, 0x23);
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.window_shadow = Shadow {
        offset: [0, 12],
        blur: 40,
        spread: 0,
        color: Color32::from_black_alpha(160),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    v.selection.bg_fill = VIOLET.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0, TEXT);
    v.hyperlink_color = CYAN;
    v.override_text_color = None;
    let r = CornerRadius::same(8);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = BG2;
    w.noninteractive.weak_bg_fill = BG2;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;
    for (s, fill) in [
        (&mut w.inactive, BG3),
        (&mut w.hovered, Color32::from_rgb(0x2A, 0x31, 0x45)),
        (&mut w.active, Color32::from_rgb(0x33, 0x3B, 0x52)),
        (&mut w.open, BG3),
    ] {
        s.bg_fill = fill;
        s.weak_bg_fill = fill;
        s.corner_radius = r;
        s.bg_stroke = Stroke::NONE;
        s.fg_stroke = Stroke::new(1.0, TEXT);
        s.expansion = 0.0;
    }
    w.hovered.bg_stroke = Stroke::new(1.0, VIOLET.gamma_multiply(0.6));
    ctx.set_visuals(v);

    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(20.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(11.5, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.window_margin = Margin::same(18);
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = true;
    });
}

/// Horizontal two-color gradient in `rect`.
pub fn gradient(painter: &egui::Painter, rect: egui::Rect, a: Color32, b: Color32) {
    let mut m = epaint::Mesh::default();
    m.colored_vertex(rect.left_top(), a);
    m.colored_vertex(rect.right_top(), b);
    m.colored_vertex(rect.right_bottom(), b);
    m.colored_vertex(rect.left_bottom(), a);
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    painter.add(m);
}

/// The app logo: a stylised disc.
pub fn logo(painter: &egui::Painter, c: egui::Pos2, r: f32) {
    painter.circle_filled(c, r, VIOLET);
    painter.circle_filled(
        c + egui::vec2(r * 0.18, -r * 0.18),
        r * 0.78,
        Color32::from_rgb(0x6D, 0x4A, 0xE8),
    );
    painter.circle_stroke(c, r * 0.62, Stroke::new(r * 0.12, CYAN));
    painter.circle_filled(c, r * 0.26, BG1);
    painter.circle_stroke(c, r * 0.26, Stroke::new(1.0, CYAN.gamma_multiply(0.7)));
}

pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    // Size from the outside so content can never widen the card.
    let w = ui.available_width() - 30.0;
    egui::Frame::new()
        .fill(BG2)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(w);
            ui.set_max_width(w);
            add(ui)
        });
}

pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    // A button is one atomic widget, so chips wrap cleanly in wrapped layouts.
    let b = egui::Button::new(egui::RichText::new(text).size(12.0).color(color))
        .fill(color.gamma_multiply(0.16))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(255))
        .min_size(egui::vec2(0.0, 22.0))
        .wrap_mode(egui::TextWrapMode::Extend);
    ui.add(b.sense(egui::Sense::hover()));
}

/// Window icon (64×64) matching the in-app logo.
pub fn icon() -> egui::IconData {
    let n = 64usize;
    let mut rgba = vec![0u8; n * n * 4];
    let c = n as f32 / 2.0;
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let d = (dx * dx + dy * dy).sqrt() / c;
            let px = &mut rgba[(y * n + x) * 4..][..4];
            let col: Option<[u8; 3]> = if !(0.26..=0.97).contains(&d) {
                None
            } else if (0.55..0.69).contains(&d) {
                Some([0x22, 0xD3, 0xEE])
            } else {
                let t = (dx - dy) / (2.0 * c) + 0.5;
                Some([
                    (0x8B as f32 * (1.0 - t * 0.3)) as u8,
                    (0x5C as f32 * (1.0 - t * 0.3)) as u8,
                    0xF6,
                ])
            };
            if let Some([r, g, b]) = col {
                px.copy_from_slice(&[r, g, b, 255]);
            }
        }
    }
    egui::IconData {
        rgba,
        width: n as u32,
        height: n as u32,
    }
}

/// File names in images can be in any script: append an installed CJK font
/// (if one exists) as a fallback so names never render as boxes.
fn add_system_fallbacks(fonts: &mut egui::FontDefinitions) {
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
        "C:\\Windows\\Fonts\\msyh.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
    ];
    if let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) {
        fonts.font_data.insert(
            "cjk".into(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        for fam in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(fam).or_default().push("cjk".into());
        }
    }
}
