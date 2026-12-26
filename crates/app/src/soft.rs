//! Small egui host: a winit window, egui-winit for input, and our own CPU
//! rasteriser presented with softbuffer (GDI on Windows, SHM on X11/Wayland).
//! No GPU driver is needed, so it runs on VMs and over RDP, and it is far
//! smaller than a wgpu or OpenGL backend.

use std::{collections::HashMap, num::NonZeroU32, rc::Rc, sync::Mutex, time::Instant};

use egui::{
    ClippedPrimitive, Color32, ImageData, TextureId, TexturesDelta, ViewportBuilder,
    ViewportCommand, ViewportEvent, ViewportId, ViewportInfo,
    epaint::{Primitive, Vertex},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};

pub fn run(
    ctx: egui::Context,
    builder: ViewportBuilder,
    ui: impl FnMut(&mut egui::Ui) + 'static,
) -> Result<(), winit::error::EventLoopError> {
    let mut el = EventLoop::<Instant>::with_user_event();
    // winit has no file drag & drop on Wayland, so prefer X11 (XWayland) when it is there.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some() {
        use winit::platform::x11::EventLoopBuilderExtX11;
        el.with_x11();
    }
    let event_loop = el.build()?;
    let proxy = Mutex::new(event_loop.create_proxy());
    ctx.set_request_repaint_callback(move |info| {
        let _ = proxy
            .lock()
            .unwrap()
            .send_event(Instant::now() + info.delay);
    });
    let mut host = Host {
        ctx,
        builder,
        ui,
        win: None,
        painter: Painter::default(),
        next: None,
    };
    event_loop.run_app(&mut host)
}

struct Win {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    state: egui_winit::State,
    info: ViewportInfo,
    init: bool,
    /// Theme the title bar was last styled for.
    light: Option<bool>,
}

struct Host<F> {
    ctx: egui::Context,
    builder: ViewportBuilder,
    ui: F,
    win: Option<Win>,
    painter: Painter,
    next: Option<Instant>,
}

impl<F: FnMut(&mut egui::Ui)> ApplicationHandler<Instant> for Host<F> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.win.is_some() {
            return;
        }
        let mut builder = self.builder.clone();
        // Open centred in the primary monitor's usable area. The position is the outer
        // window, so add the frame: ~16 (Windows 11 resize borders) in width, and
        // title bar + borders (~40) plus taskbar (~40) in height.
        // shortcut: fixed frame estimates; query the work area (GetMonitorInfo) if it looks off.
        if let (Some(m), Some(size)) = (el.primary_monitor(), builder.inner_size) {
            let s = m.scale_factor() as f32;
            let (p, ms) = (m.position(), m.size());
            builder = builder.with_position([
                (p.x as f32 + (ms.width as f32 - (size.x + 16.0) * s) / 2.0).max(0.0) / s,
                (p.y as f32 + (ms.height as f32 - (size.y + 80.0) * s) / 2.0).max(0.0) / s,
            ]);
        }
        let window = Rc::new(egui_winit::create_window(&self.ctx, el, &builder).expect("window"));
        #[cfg(windows)]
        {
            // Load the hand-rendered sizes from the embedded .ico: Windows scales a
            // single bitmap down to 16 px without filtering, which looks jagged.
            use winit::platform::windows::{IconExtWindows, WindowExtWindows};
            use winit::window::Icon;
            let px = |n: f64| {
                let n = (n * window.scale_factor()).round() as u32;
                Some(winit::dpi::PhysicalSize::new(n, n))
            };
            window.set_window_icon(Icon::from_resource(1, px(16.0)).ok());
            window.set_taskbar_icon(Icon::from_resource(1, px(32.0)).ok());
        }
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("surface");
        let state = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(8192),
        );
        window.request_redraw();
        self.win = Some(Win {
            window,
            surface,
            state,
            info: ViewportInfo::default(),
            init: true,
            light: None,
        });
    }

    fn user_event(&mut self, _: &ActiveEventLoop, at: Instant) {
        self.next = Some(self.next.map_or(at, |n| n.min(at)));
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match (self.next, &self.win) {
            (Some(t), Some(w)) if t <= Instant::now() => {
                self.next = None;
                w.window.request_redraw();
                el.set_control_flow(ControlFlow::Wait);
            }
            (Some(t), _) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            _ => el.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(w) = self.win.as_mut() else { return };
        match event {
            WindowEvent::RedrawRequested => return self.frame(el),
            // Let the app veto (unsaved changes) before we actually exit.
            WindowEvent::CloseRequested => w.info.events.push(ViewportEvent::Close),
            _ => {}
        }
        if w.state.on_window_event(&w.window, &event).repaint {
            w.window.request_redraw();
        }
    }
}

impl<F: FnMut(&mut egui::Ui)> Host<F> {
    fn frame(&mut self, el: &ActiveEventLoop) {
        let Some(w) = self.win.as_mut() else { return };
        let mut raw = w.state.take_egui_input(&w.window);
        egui_winit::update_viewport_info(&mut w.info, &self.ctx, &w.window, w.init);
        w.init = false;
        raw.viewports.insert(ViewportId::ROOT, w.info.clone());
        w.info.events.clear();
        let close = raw.viewport().close_requested();

        let mut out = self.ctx.run_ui(raw, &mut self.ui);
        let light = self.ctx.theme() == egui::Theme::Light;
        if w.light != Some(light) {
            w.light = Some(light);
            style_title_bar(&w.window, &self.ctx, light);
        }
        w.state
            .handle_platform_output(&w.window, std::mem::take(&mut out.platform_output));
        self.painter.set(&out.textures_delta);
        let prims = self
            .ctx
            .tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
        let size = w.window.inner_size();
        if let (Some(wd), Some(ht)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
            && w.surface.resize(wd, ht).is_ok()
            && let Ok(mut buf) = w.surface.buffer_mut()
        {
            let clear = self.ctx.global_style().visuals.panel_fill;
            buf.fill(pack(clear.r(), clear.g(), clear.b()));
            self.painter.paint(
                &mut buf,
                size.width as usize,
                size.height as usize,
                out.pixels_per_point,
                &prims,
            );
            let _ = buf.present();
        }
        self.painter.free(&out.textures_delta);
        out.textures_delta.clear();

        let Some(vo) = out.viewport_output.remove(&ViewportId::ROOT) else {
            return;
        };
        if close && !vo.commands.contains(&ViewportCommand::CancelClose) {
            return el.exit();
        }
        // The window manager takes the pointer for a move/resize and the button
        // release never reaches us; release it here, or egui sees the button as
        // still held and ignores the next drag on the title bar.
        if vo.commands.iter().any(|c| {
            matches!(
                c,
                ViewportCommand::StartDrag | ViewportCommand::BeginResize(_)
            )
        }) && let Some(pos) = self.ctx.input(|i| i.pointer.latest_pos())
        {
            let input = w.state.egui_input_mut();
            input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: self.ctx.input(|i| i.modifiers),
            });
        }
        egui_winit::process_viewport_commands(
            &self.ctx,
            &mut w.info,
            vo.commands,
            &w.window,
            &mut Vec::new(),
        );
        if vo.repaint_delay.is_zero() || !w.info.events.is_empty() {
            w.window.request_redraw();
        } else if let Some(at) = Instant::now().checked_add(vo.repaint_delay) {
            self.next = Some(self.next.map_or(at, |n| n.min(at)));
        }
    }
}

/// Make the system title bar match the app: dark/light hint everywhere, and on
/// Windows 11 the exact header colour.
fn style_title_bar(window: &Window, ctx: &egui::Context, light: bool) {
    use winit::window::Theme;
    window.set_theme(Some(if light { Theme::Light } else { Theme::Dark }));
    #[cfg(windows)]
    {
        use winit::platform::windows::{Color, WindowExtWindows};
        let v = &ctx.global_style().visuals;
        let c = |c: Color32| Color::from_rgb(c.r(), c.g(), c.b());
        window.set_title_background_color(Some(c(v.panel_fill)));
        window.set_title_text_color(c(v.text_color()));
        window.set_border_color(Some(c(v.widgets.noninteractive.bg_stroke.color)));
    }
    #[cfg(not(windows))]
    let _ = ctx;
}

// ---------------------------------------------------------------------------
// Rasteriser: premultiplied-alpha triangles in gamma space, as egui expects.

struct Tex {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

#[derive(Default)]
pub struct Painter {
    textures: HashMap<TextureId, Tex>,
}

#[inline]
fn pack(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

#[inline]
fn mul(a: u8, b: u8) -> u32 {
    (a as u32 * b as u32 + 127) / 255
}

/// dst = src + dst * (1 - src.a), src premultiplied, dst 0x00RRGGBB.
#[inline]
fn blend(dst: &mut u32, [r, g, b, a]: [u32; 4]) {
    if a >= 255 {
        *dst = r << 16 | g << 8 | b;
        return;
    }
    if a | r | g | b == 0 {
        return;
    }
    let ia = 255 - a;
    let d = *dst;
    let ch = |s: u32, sh: u32| (s + (((d >> sh) & 255) * ia + 127) / 255).min(255) << sh;
    *dst = ch(r, 16) | ch(g, 8) | ch(b, 0);
}

impl Painter {
    pub fn set(&mut self, delta: &TexturesDelta) {
        for (id, d) in delta
            .set
            .iter()
            .flat_map(|(id, ds)| ds.iter().map(move |d| (id, d)))
        {
            let ImageData::Color(img) = &d.image;
            let [w, h] = img.resolution();
            match d.pos {
                None => {
                    self.textures.insert(
                        *id,
                        Tex {
                            w,
                            h,
                            px: img.pixels().to_vec(),
                        },
                    );
                }
                Some([x, y]) => {
                    if let Some(t) = self.textures.get_mut(id) {
                        for row in 0..h {
                            t.px[(y + row) * t.w + x..][..w]
                                .copy_from_slice(&img.pixels()[row * w..][..w]);
                        }
                    }
                }
            }
        }
    }

    pub fn free(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn paint(&self, buf: &mut [u32], w: usize, h: usize, ppp: f32, prims: &[ClippedPrimitive]) {
        for p in prims {
            let Primitive::Mesh(mesh) = &p.primitive else {
                continue;
            };
            let Some(tex) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            let c = p.clip_rect;
            let clip = [
                (c.min.x * ppp).round().clamp(0.0, w as f32) as i32,
                (c.min.y * ppp).round().clamp(0.0, h as f32) as i32,
                (c.max.x * ppp).round().clamp(0.0, w as f32) as i32,
                (c.max.y * ppp).round().clamp(0.0, h as f32) as i32,
            ];
            if clip[0] >= clip[2] || clip[1] >= clip[3] {
                continue;
            }
            for t in mesh.indices.as_chunks::<3>().0 {
                let v = [0, 1, 2].map(|i| &mesh.vertices[t[i] as usize]);
                triangle(buf, w, clip, ppp, v, tex);
            }
        }
    }
}

#[inline]
fn sample(tex: &Tex, u: f32, v: f32) -> Color32 {
    let x = ((u * tex.w as f32) as isize).clamp(0, tex.w as isize - 1) as usize;
    let y = ((v * tex.h as f32) as isize).clamp(0, tex.h as isize - 1) as usize;
    tex.px[y * tex.w + x]
}

#[inline]
fn modulate(t: Color32, c: Color32) -> [u32; 4] {
    [
        mul(t.r(), c.r()),
        mul(t.g(), c.g()),
        mul(t.b(), c.b()),
        mul(t.a(), c.a()),
    ]
}

fn triangle(
    buf: &mut [u32],
    stride: usize,
    clip: [i32; 4],
    ppp: f32,
    mut v: [&Vertex; 3],
    tex: &Tex,
) {
    let mut p = v.map(|v| [v.pos.x * ppp, v.pos.y * ppp]);
    let cross = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let mut area = cross(p[0], p[1], p[2]);
    if area == 0.0 || !area.is_finite() {
        return;
    }
    if area < 0.0 {
        v.swap(1, 2);
        p.swap(1, 2);
        area = -area;
    }
    let x0 = (p[0][0].min(p[1][0]).min(p[2][0]).floor() as i32).max(clip[0]);
    let x1 = (p[0][0].max(p[1][0]).max(p[2][0]).ceil() as i32).min(clip[2]);
    let y0 = (p[0][1].min(p[1][1]).min(p[2][1]).floor() as i32).max(clip[1]);
    let y1 = (p[0][1].max(p[1][1]).max(p[2][1]).ceil() as i32).min(clip[3]);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // Edge i runs p[i] -> p[i+1]; w_i(x, y) = dx * (y - ay) - dy * (x - ax).
    // A pixel centre exactly on an edge goes to the triangle where the edge
    // satisfies `tie`, which holds for exactly one of the two directions,
    // so shared edges are never painted twice.
    let e = [0, 1, 2].map(|i| {
        let (a, b) = (p[i], p[(i + 1) % 3]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        (dx, dy, a, dy > 0.0 || (dy == 0.0 && dx < 0.0))
    });
    let same_color = v[0].color == v[1].color && v[1].color == v[2].color;
    let solid = same_color && v[0].uv == v[1].uv && v[1].uv == v[2].uv;
    let flat = solid.then(|| modulate(sample(tex, v[0].uv.x, v[0].uv.y), v[0].color));
    if flat.is_some_and(|[r, g, b, a]| r | g | b | a == 0) {
        return;
    }
    let inv = 1.0 / area;
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        // w_i(x) = k_i - dy_i * x on this row; narrow [lo, hi] analytically.
        let (mut lo, mut hi) = (x0 as f32, x1 as f32);
        let mut k = [0.0f32; 3];
        let mut empty = false;
        for (i, &(dx, dy, a, tie)) in e.iter().enumerate() {
            k[i] = dx * (py - a[1]) + dy * a[0];
            if dy == 0.0 {
                empty |= k[i] < 0.0 || (k[i] == 0.0 && !tie);
            } else if dy < 0.0 {
                lo = lo.max(-k[i] / -dy - 0.5);
            } else {
                hi = hi.min(k[i] / dy - 0.5);
            }
        }
        if empty || lo > hi + 1.0 {
            continue;
        }
        let inside = |x: i32| {
            let px = x as f32 + 0.5;
            (0..3).all(|i| {
                let w = k[i] - e[i].1 * px;
                w > 0.0 || (w == 0.0 && e[i].3)
            })
        };
        // The analytic bounds are within a pixel; settle the exact (convex) span at its ends.
        let mut xs = ((lo.floor() as i32) - 1).max(x0);
        let mut xe = ((hi.ceil() as i32) + 2).min(x1);
        while xs < xe && !inside(xs) {
            xs += 1;
        }
        while xe > xs && !inside(xe - 1) {
            xe -= 1;
        }
        if xs >= xe {
            continue;
        }
        let row = &mut buf[y as usize * stride..][xs as usize..xe as usize];
        if let Some(c) = flat {
            if c[3] >= 255 {
                row.fill(c[0] << 16 | c[1] << 8 | c[2]);
            } else {
                row.iter_mut().for_each(|d| blend(d, c));
            }
            continue;
        }
        for (x, dst) in (xs..).zip(row.iter_mut()) {
            let px = x as f32 + 0.5;
            // Barycentric weights: edge i is opposite vertex (i + 2) % 3.
            let (l0, l1, l2) = (
                (k[1] - e[1].1 * px) * inv,
                (k[2] - e[2].1 * px) * inv,
                (k[0] - e[0].1 * px) * inv,
            );
            let u = v[0].uv.x * l0 + v[1].uv.x * l1 + v[2].uv.x * l2;
            let vv = v[0].uv.y * l0 + v[1].uv.y * l1 + v[2].uv.y * l2;
            let col = if same_color {
                v[0].color
            } else {
                let lerp = |f: fn(&Color32) -> u8| {
                    (f(&v[0].color) as f32 * l0
                        + f(&v[1].color) as f32 * l1
                        + f(&v[2].color) as f32 * l2
                        + 0.5)
                        .clamp(0.0, 255.0) as u8
                };
                Color32::from_rgba_premultiplied(
                    lerp(Color32::r),
                    lerp(Color32::g),
                    lerp(Color32::b),
                    lerp(Color32::a),
                )
            };
            blend(dst, modulate(sample(tex, u, vv), col));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two triangles sharing a diagonal through pixel centres must cover every
    // pixel exactly once: a half-transparent fill would show the seam otherwise.
    #[test]
    fn shared_edge_painted_once() {
        let tex = Tex {
            w: 1,
            h: 1,
            px: vec![Color32::WHITE],
        };
        let c = Color32::from_rgba_premultiplied(100, 0, 0, 128);
        let vert = |x: f32, y: f32| Vertex {
            pos: egui::pos2(x, y),
            uv: egui::pos2(0.0, 0.0),
            color: c,
        };
        let (a, b, cc, d) = (
            vert(0.0, 0.0),
            vert(8.0, 0.0),
            vert(8.0, 8.0),
            vert(0.0, 8.0),
        );
        let mut buf = vec![0u32; 64];
        triangle(&mut buf, 8, [0, 0, 8, 8], 1.0, [&a, &b, &cc], &tex);
        triangle(&mut buf, 8, [0, 0, 8, 8], 1.0, [&a, &cc, &d], &tex);
        assert!(buf.iter().all(|&p| p == 100 << 16), "{buf:x?}");
    }
}
