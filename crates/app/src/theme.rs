use std::sync::atomic::{AtomicBool, Ordering};

use egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, epaint,
};

/// Colours of the dark and the light theme. Accents are a bit darker in light mode
/// so coloured text keeps its contrast on white.
struct Pal {
    bg0: Color32,
    bg1: Color32,
    bg2: Color32,
    bg3: Color32,
    border: Color32,
    text: Color32,
    weak: Color32,
    hover: Color32,
    active: Color32,
    faint: Color32,
    tree_text: Color32,
    doc: Color32,
    violet: Color32,
    cyan: Color32,
    green: Color32,
    amber: Color32,
    red: Color32,
    folder: Color32,
}

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

const DARK: Pal = Pal {
    bg0: rgb(0x0A0D14),
    bg1: rgb(0x10141E),
    bg2: rgb(0x161B27),
    bg3: rgb(0x1E2433),
    border: rgb(0x272E40),
    text: rgb(0xE6E9F2),
    weak: rgb(0x8A93A8),
    hover: rgb(0x2A3145),
    active: rgb(0x333B52),
    faint: rgb(0x131823),
    tree_text: rgb(0xC5CBD8),
    doc: rgb(0xA5B4FC),
    violet: rgb(0x8B5CF6),
    cyan: rgb(0x22D3EE),
    green: rgb(0x34D399),
    amber: rgb(0xFBBF24),
    red: rgb(0xF87171),
    folder: rgb(0xF5C25B),
};

const LIGHT: Pal = Pal {
    bg0: rgb(0xEEF1F7),
    bg1: rgb(0xF8F9FC),
    bg2: rgb(0xFFFFFF),
    bg3: rgb(0xE5E9F1),
    border: rgb(0xD4DAE6),
    text: rgb(0x1A1F2B),
    weak: rgb(0x5D687C),
    hover: rgb(0xDAE0EC),
    active: rgb(0xCBD3E3),
    faint: rgb(0xF2F4F8),
    tree_text: rgb(0x2B3242),
    doc: rgb(0x6366F1),
    violet: rgb(0x7C3AED),
    cyan: rgb(0x0891B2),
    green: rgb(0x059669),
    amber: rgb(0xD97706),
    red: rgb(0xDC2626),
    folder: rgb(0xE0A526),
};

static LIGHT_MODE: AtomicBool = AtomicBool::new(false);

fn pal() -> &'static Pal {
    if is_light() { &LIGHT } else { &DARK }
}

pub fn is_light() -> bool {
    LIGHT_MODE.load(Ordering::Relaxed)
}

macro_rules! colors {
    ($($name:ident),*) => {$(
        #[inline]
        pub fn $name() -> Color32 {
            pal().$name
        }
    )*};
}
colors!(
    bg0, bg1, bg2, bg3, border, text, weak, tree_text, doc, violet, cyan, green, amber, red, folder
);

/// Switch between light and dark, restyle egui and remember the choice.
pub fn set_light(ctx: &egui::Context, light: bool) {
    LIGHT_MODE.store(light, Ordering::Relaxed);
    visuals(ctx);
    if let Some(f) = crate::i18n::config_file("theme") {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let _ = std::fs::write(f, if light { "light" } else { "dark" });
    }
}

pub fn apply(ctx: &egui::Context) {
    // Embedded fonts are subsets (Latin/Greek/Cyrillic text, hex digits, the icons and
    // the Japanese characters we use): ~170 KB instead of several MB. Other scripts come
    // from installed system fonts.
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
    add(
        "japanese",
        include_bytes!("../assets/fonts/NotoSansJP-Light.subset.ttf"),
        0.0,
    );
    let fam = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    fonts.families.insert(
        FontFamily::Proportional,
        fam(&["ubuntu", "icons", "phosphor", "japanese"]),
    );
    fonts.families.insert(
        FontFamily::Monospace,
        fam(&["hack", "ubuntu", "icons", "phosphor", "japanese"]),
    );
    // Tests check the embedded fonts alone.
    if !cfg!(test) {
        add_system_fallbacks(&mut fonts);
    }
    ctx.set_fonts(fonts);
    let saved = crate::i18n::config_file("theme").and_then(|f| std::fs::read_to_string(f).ok());
    LIGHT_MODE.store(
        saved.as_deref().map(str::trim) == Some("light"),
        Ordering::Relaxed,
    );
    visuals(ctx);
    style(ctx);
}

fn visuals(ctx: &egui::Context) {
    let p = pal();
    ctx.set_theme(if is_light() {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    let mut v = if is_light() {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.panel_fill = bg1();
    v.window_fill = bg2();
    v.extreme_bg_color = bg0();
    v.faint_bg_color = p.faint;
    v.window_stroke = Stroke::new(1.0, border());
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.window_shadow = Shadow {
        offset: [0, 12],
        blur: 40,
        spread: 0,
        color: Color32::from_black_alpha(if is_light() { 40 } else { 160 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(if is_light() { 35 } else { 140 }),
    };
    v.selection.bg_fill = violet().gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0, text());
    v.hyperlink_color = cyan();
    v.override_text_color = None;
    let r = CornerRadius::same(8);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = bg2();
    w.noninteractive.weak_bg_fill = bg2();
    w.noninteractive.bg_stroke = Stroke::new(1.0, border());
    w.noninteractive.fg_stroke = Stroke::new(1.0, text());
    w.noninteractive.corner_radius = r;
    for (s, fill) in [
        (&mut w.inactive, bg3()),
        (&mut w.hovered, p.hover),
        (&mut w.active, p.active),
        (&mut w.open, bg3()),
    ] {
        s.bg_fill = fill;
        s.weak_bg_fill = fill;
        s.corner_radius = r;
        s.bg_stroke = Stroke::NONE;
        s.fg_stroke = Stroke::new(1.0, text());
        s.expansion = 0.0;
    }
    w.hovered.bg_stroke = Stroke::new(1.0, violet().gamma_multiply(0.6));
    // Both themes get the same palette; egui picks by the current theme.
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
}

fn style(ctx: &egui::Context) {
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

/// The app logo, drawn from the same artwork as the window/exe icon. The texture is
/// rendered at the exact on-screen pixel size and pixel-aligned, so the ring stays smooth.
pub fn logo(painter: &egui::Painter, c: egui::Pos2, r: f32) {
    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let n = ((2.0 * r * ppp).round() as usize).clamp(8, 512);
    let id = egui::Id::unique(("app-logo", n));
    let tex = ctx
        .data(|d| d.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &icon_rgba(n));
            let t = ctx.load_texture("app-logo", img, egui::TextureOptions::NEAREST);
            ctx.data_mut(|d| d.insert_temp(id, t.clone()));
            t
        });
    let min = ((c.to_vec2() * ppp - egui::vec2(n as f32, n as f32) / 2.0).round() / ppp).to_pos2();
    let rect = egui::Rect::from_min_size(min, egui::vec2(n as f32, n as f32) / ppp);
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    painter.image(tex.id(), rect, uv, Color32::WHITE);
}

pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    // Size from the outside so content can never widen the card.
    let w = ui.available_width() - 30.0;
    egui::Frame::new()
        .fill(bg2())
        .stroke(Stroke::new(1.0, border()))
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

/// Window icon, same artwork as the in-app logo and the exe icon.
pub fn icon() -> egui::IconData {
    let n = 128;
    egui::IconData {
        rgba: icon_rgba(n),
        width: n as u32,
        height: n as u32,
    }
}

/// The app icon: a violet-to-cyan disc ring with a centre dot, nothing else.
/// RGBA (straight alpha), `n`×`n`, 8×8 supersampled for smooth edges.
pub fn icon_rgba(n: usize) -> Vec<u8> {
    let (violet, cyan) = ([0x8Bu8, 0x5C, 0xF6], [0x22u8, 0xD3, 0xEE]);
    let mut out = vec![0u8; n * n * 4];
    let c = n as f32 / 2.0;
    for y in 0..n {
        for x in 0..n {
            let mut cover = 0.0f32;
            for sy in 0..8 {
                for sx in 0..8 {
                    let dx = x as f32 + (sx as f32 + 0.5) / 8.0 - c;
                    let dy = y as f32 + (sy as f32 + 0.5) / 8.0 - c;
                    let d = (dx * dx + dy * dy).sqrt() / c;
                    if (0.58..=0.96).contains(&d) || d <= 0.24 {
                        cover += 1.0 / 64.0;
                    }
                }
            }
            // Diagonal gradient: violet top-left, cyan bottom-right.
            let t = ((x + y) as f32 / (2 * n) as f32).clamp(0.0, 1.0);
            let px = &mut out[(y * n + x) * 4..][..4];
            for i in 0..3 {
                px[i] = (violet[i] as f32 * (1.0 - t) + cyan[i] as f32 * t) as u8;
            }
            px[3] = (cover * 255.0).round() as u8;
        }
    }
    out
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
