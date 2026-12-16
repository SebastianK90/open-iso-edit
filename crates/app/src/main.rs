#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod i18n;
mod soft;
mod theme;

fn main() -> Result<(), winit::error::EventLoopError> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == isocore::usb::HELPER_ARG) {
        std::process::exit(isocore::usb::helper_main(&args[1..]));
    }
    let open = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let viewport = egui::ViewportBuilder::default()
        .with_title("open-iso-edit")
        .with_app_id("open-iso-edit")
        .with_inner_size([924.0, 574.0])
        .with_min_inner_size([760.0, 480.0])
        .with_icon(theme::icon());
    let ctx = egui::Context::default();
    let mut app = app::App::new(&ctx, open);
    soft::run(ctx, viewport, move |ui| app.ui(ui))
}
