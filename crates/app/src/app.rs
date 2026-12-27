use crate::i18n::Lang;
use crate::recent;
use crate::theme::{
    self, amber, bg0, bg1, bg2, bg3, border, cyan, folder, green, red, text, violet, weak,
};
use crate::tr;
use egui::{
    self, Align, Align2, Color32, CornerRadius, Key, Layout, Margin, Modifiers, RichText, Sense,
    Stroke, vec2,
};
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as ic;
use isocore::boot::{BootEntry, BootImage};
use isocore::hash::Hashes;
use isocore::project::{NodeId, ROOT};
use isocore::{NodeKind, Progress, Project, human_size};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Background jobs

enum Done {
    /// The file is None for a project built from a folder.
    Opened(Box<Project>, Option<PathBuf>),
    /// Project with local files added, how many were asked for, and what failed.
    Added(Box<Project>, usize, Vec<String>),
    Saved(Box<Project>, PathBuf, u64),
    Extracted(u64, PathBuf),
    Hashed(Hashes, PathBuf),
    Failed(String),
    Cancelled,
}

struct Job {
    /// One text per language, so a language switch while it runs still shows the right text.
    label: [String; 3],
    progress: Arc<Progress>,
    started: Instant,
    rx: Receiver<Done>,
}

fn spawn(
    label: [String; 3],
    ctx: &egui::Context,
    f: impl FnOnce(&Progress) -> Done + Send + 'static,
) -> Job {
    let progress = Arc::new(Progress::default());
    let (tx, rx) = channel();
    let (p, c) = (progress.clone(), ctx.clone());
    std::thread::spawn(move || {
        let r = f(&p);
        let _ = tx.send(r);
        c.request_repaint();
    });
    Job {
        label,
        progress,
        started: Instant::now(),
        rx,
    }
}

fn fail(e: isocore::Error) -> Done {
    match e {
        isocore::Error::Cancelled => Done::Cancelled,
        e => Done::Failed(e.to_string()),
    }
}

// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Size,
    Type,
    Modified,
}

enum Dialog {
    None,
    NewFolder(String),
    Rename(NodeId, String),
    Hash {
        file: PathBuf,
        hashes: Hashes,
        compare: String,
    },
    Confirm(Pending),
    About,
}

enum Pending {
    New,
    NewFromFolder,
    Open(Option<PathBuf>),
    Quit,
}

struct Toast {
    text: String,
    color: Color32,
    at: Instant,
}

pub struct App {
    lang: Lang,
    project: Option<Project>,
    /// Image file the project was loaded from / last saved to.
    file: Option<PathBuf>,
    cwd: NodeId,
    selection: HashSet<NodeId>,
    anchor: Option<usize>,
    sort: (SortBy, bool),
    filter: String,
    job: Option<Job>,
    dialog: Dialog,
    toasts: Vec<Toast>,
    recent: Vec<PathBuf>,
    allow_close: bool,
    title: String,
}

impl App {
    pub fn new(ctx: &egui::Context, open: Option<PathBuf>) -> Self {
        theme::apply(ctx);
        let lang = Lang::load();
        let mut app = App {
            lang,
            project: None,
            file: None,
            cwd: ROOT,
            selection: HashSet::new(),
            anchor: None,
            sort: (SortBy::Name, true),
            filter: String::new(),
            job: None,
            dialog: Dialog::None,
            toasts: vec![],
            recent: recent::load(),
            allow_close: false,
            title: String::new(),
        };
        if let Some(p) = open {
            if p.is_dir() {
                app.load_folder(p, ctx);
            } else {
                app.open_path(p, ctx);
            }
        }
        app
    }

    fn toast(&mut self, text: impl Into<String>, color: Color32) {
        self.toasts.push(Toast {
            text: text.into(),
            color,
            at: Instant::now(),
        });
    }

    fn dirty(&self) -> bool {
        self.project.as_ref().is_some_and(|p| p.dirty)
    }

    fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// While a job runs nothing else may start or change the project: say so.
    fn blocked(&mut self) -> bool {
        if self.busy() {
            self.toast(
                tr!(
                    self.lang,
                    "Please wait until the current task has finished, or cancel it",
                    "Bitte warten, bis der laufende Vorgang fertig ist, oder ihn abbrechen",
                    "Lütfen geçerli işlemin bitmesini bekleyin veya işlemi iptal edin"
                ),
                amber(),
            );
        }
        self.busy()
    }

    fn set_project(&mut self, p: Project, file: Option<PathBuf>) {
        self.project = Some(p);
        self.file = file;
        self.cwd = ROOT;
        self.selection.clear();
        self.anchor = None;
        self.filter.clear();
    }

    // ---- actions ---------------------------------------------------------

    fn guard(&mut self, next: Pending, ctx: &egui::Context) {
        if self.blocked() {
            return;
        }
        if self.dirty() {
            self.dialog = Dialog::Confirm(next);
        } else {
            self.run_pending(next, ctx);
        }
    }

    fn run_pending(&mut self, p: Pending, ctx: &egui::Context) {
        if !matches!(p, Pending::Quit) && self.blocked() {
            return;
        }
        match p {
            Pending::New => self.set_project(Project::new(), None),
            Pending::NewFromFolder => {
                if let Some(d) = rfd::FileDialog::new()
                    .set_title(tr!(
                        self.lang,
                        "Choose a folder",
                        "Ordner wählen",
                        "Klasör seçin"
                    ))
                    .pick_folder()
                {
                    self.load_folder(d, ctx);
                }
            }
            Pending::Open(path) => {
                let path = path.or_else(|| {
                    rfd::FileDialog::new()
                        .set_title(tr!(
                            self.lang,
                            "Open disc image",
                            "Abbild öffnen",
                            "Disk görüntüsü aç"
                        ))
                        .add_filter(
                            tr!(self.lang, "Disc images", "Abbilder", "Disk görüntüleri"),
                            &["iso", "img", "udf", "ISO", "IMG"],
                        )
                        .add_filter(
                            tr!(self.lang, "All files", "Alle Dateien", "Tüm dosyalar"),
                            &["*"],
                        )
                        .pick_file()
                });
                if let Some(p) = path {
                    self.open_path(p, ctx);
                }
            }
            Pending::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn load_folder(&mut self, d: PathBuf, ctx: &egui::Context) {
        self.job = Some(spawn(
            [
                format!("Reading {}", file_name(&d)),
                format!("Lese {}", file_name(&d)),
                format!("Okunuyor: {}", file_name(&d)),
            ],
            ctx,
            move |pr| match Project::from_folder_with(&d, pr) {
                Ok(mut p) => {
                    p.dirty = true;
                    Done::Opened(Box::new(p), None)
                }
                Err(e) => fail(e),
            },
        ));
    }

    fn open_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        let p2 = path.clone();
        self.job = Some(spawn(
            [
                format!("Opening {}", file_name(&path)),
                format!("Öffne {}", file_name(&path)),
                format!("Açılıyor: {}", file_name(&path)),
            ],
            ctx,
            move |pr| match Project::open_with(&p2, pr) {
                Ok(p) => Done::Opened(Box::new(p), Some(p2)),
                Err(e) => fail(e),
            },
        ));
    }

    fn save(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.project else { return };
        let name = format!(
            "{}.iso",
            if p.volume_label.is_empty() {
                "image"
            } else {
                &p.volume_label
            }
        );
        let mut dlg = rfd::FileDialog::new()
            .set_title(tr!(
                self.lang,
                "Save ISO image",
                "ISO-Abbild speichern",
                "ISO görüntüsünü kaydet"
            ))
            .add_filter("ISO", &["iso"])
            .set_file_name(name);
        if let Some(dir) = self.file.as_ref().and_then(|f| f.parent()) {
            dlg = dlg.set_directory(dir);
        }
        let Some(out) = dlg.save_file() else { return };
        let p = p.clone();
        self.job = Some(spawn(
            [
                format!("Writing {}", file_name(&out)),
                format!("Schreibe {}", file_name(&out)),
                format!("Yazılıyor: {}", file_name(&out)),
            ],
            ctx,
            move |pr| {
                match isocore::writer::write_iso(&p, &out, Default::default(), pr) {
                    // Reload so the project points at the new, consistent image.
                    Ok(n) => match Project::open(&out) {
                        Ok(np) => Done::Saved(Box::new(np), out, n),
                        Err(e) => fail(e),
                    },
                    Err(e) => fail(e),
                }
            },
        ));
    }

    fn extract(&mut self, ids: Vec<NodeId>, ctx: &egui::Context) {
        let Some(p) = &self.project else { return };
        let Some(dest) = rfd::FileDialog::new()
            .set_title(tr!(
                self.lang,
                "Extract to…",
                "Extrahieren nach…",
                "Şuraya ayıkla…"
            ))
            .pick_folder()
        else {
            return;
        };
        let p = p.clone();
        self.job = Some(spawn(
            [
                "Extracting".into(),
                "Extrahiere".into(),
                "Ayıklanıyor".into(),
            ],
            ctx,
            move |pr| match isocore::extract::extract(&p, &ids, &dest, pr) {
                Ok(n) => Done::Extracted(n, dest),
                Err(e) => fail(e),
            },
        ));
    }

    fn hash(&mut self, ctx: &egui::Context) {
        if self.blocked() {
            return;
        }
        let file = self.file.clone().or_else(|| {
            rfd::FileDialog::new()
                .set_title(tr!(
                    self.lang,
                    "Choose file to check",
                    "Datei zum Prüfen wählen",
                    "Denetlenecek dosyayı seçin"
                ))
                .pick_file()
        });
        let Some(file) = file else { return };
        let f2 = file.clone();
        self.job = Some(spawn(
            [
                "Calculating checksums".into(),
                "Berechne Prüfsummen".into(),
                "Sağlama toplamları hesaplanıyor".into(),
            ],
            ctx,
            move |pr| match isocore::hash::hash_file(&f2, pr) {
                Ok(h) => Done::Hashed(h, f2),
                Err(e) => fail(e),
            },
        ));
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if self.blocked() {
            return;
        }
        let cwd = self.cwd;
        // Work on a copy, so cancelling leaves the project as it was.
        let mut p = self.project.clone().unwrap_or_default();
        self.job = Some(spawn(
            [
                "Adding files".into(),
                "Füge Dateien hinzu".into(),
                "Dosyalar ekleniyor".into(),
            ],
            ctx,
            move |pr| {
                let mut errs = vec![];
                for path in &paths {
                    match p.add_local_with(cwd, path, pr) {
                        Ok(_) => {}
                        Err(isocore::Error::Cancelled) => return Done::Cancelled,
                        Err(e) => errs.push(e.to_string()),
                    }
                }
                Done::Added(Box::new(p), paths.len(), errs)
            },
        ));
    }

    fn delete_selection(&mut self) {
        let Some(p) = &mut self.project else { return };
        let n = self.selection.len();
        for id in self.selection.drain() {
            p.remove(id);
        }
        if n > 0 {
            let msg = format!(
                "{n} {}",
                tr!(
                    self.lang,
                    "item(s) removed",
                    "Element(e) entfernt",
                    "öğe kaldırıldı"
                )
            );
            self.toast(msg, amber());
        }
    }

    fn poll_job(&mut self) {
        let Some(job) = &self.job else { return };
        let Ok(done) = job.rx.try_recv() else { return };
        let elapsed = job.started.elapsed();
        self.job = None;
        let l = self.lang;
        match done {
            Done::Opened(p, path) => {
                if let Some(f) = &path {
                    self.recent = recent::add(f);
                }
                self.set_project(*p, path);
            }
            Done::Added(p, n, errs) => {
                // The user may have moved into a folder that a new file has replaced.
                let attached = |id: NodeId| p.ancestors(id)[0] == ROOT;
                if !attached(self.cwd) {
                    self.cwd = ROOT;
                }
                self.selection.retain(|&id| attached(id));
                self.project = Some(*p);
                if errs.is_empty() {
                    let msg = format!(
                        "{n} {}",
                        tr!(l, "item(s) added", "Element(e) hinzugefügt", "öğe eklendi")
                    );
                    self.toast(msg, green());
                } else {
                    self.toast(errs.join("\n"), red());
                }
            }
            Done::Saved(p, path, n) => {
                let msg = format!(
                    "{} {} ({}, {:.1}s)",
                    tr!(l, "Saved", "Gespeichert:", "Kaydedildi:"),
                    file_name(&path),
                    human_size(n),
                    elapsed.as_secs_f32()
                );
                self.recent = recent::add(&path);
                self.set_project(*p, Some(path));
                self.toast(msg, green());
            }
            Done::Extracted(n, dest) => {
                let msg = format!(
                    "{} {} {} ({:.1}s)",
                    human_size(n),
                    tr!(l, "extracted to", "extrahiert nach", "ayıklandı:"),
                    dest.display(),
                    elapsed.as_secs_f32()
                );
                self.toast(msg, green());
            }
            Done::Hashed(h, f) => {
                self.dialog = Dialog::Hash {
                    file: f,
                    hashes: h,
                    compare: String::new(),
                }
            }
            Done::Failed(e) => self.toast(e, red()),
            Done::Cancelled => {
                self.toast(tr!(l, "Cancelled", "Abgebrochen", "İptal edildi"), amber())
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if !matches!(self.dialog, Dialog::None) || ctx.egui_wants_keyboard_input() {
            return;
        }
        let k = |key, m| ctx.input_mut(|i| i.consume_key(m, key));
        if k(Key::O, Modifiers::COMMAND) {
            self.guard(Pending::Open(None), ctx);
        }
        if k(Key::N, Modifiers::COMMAND) {
            self.guard(Pending::New, ctx);
        }
        if self.project.is_none() || self.busy() {
            return;
        }
        if k(Key::S, Modifiers::COMMAND) {
            self.save(ctx);
        }
        if k(Key::E, Modifiers::COMMAND) {
            let ids = if self.selection.is_empty() {
                vec![self.cwd]
            } else {
                self.selection.iter().copied().collect()
            };
            self.extract(ids, ctx);
        }
        if k(Key::Delete, Modifiers::NONE) {
            self.delete_selection();
        }
        if k(Key::F2, Modifiers::NONE) && self.selection.len() == 1 {
            let id = *self.selection.iter().next().unwrap();
            let name = self.project.as_ref().unwrap().node(id).name.clone();
            self.dialog = Dialog::Rename(id, name);
        }
        if k(Key::Backspace, Modifiers::NONE)
            && let Some(p) = self.project.as_ref().and_then(|p| p.node(self.cwd).parent)
        {
            self.cwd = p;
            self.selection.clear();
        }
        if k(Key::A, Modifiers::COMMAND) {
            self.selection = self
                .project
                .as_ref()
                .unwrap()
                .node(self.cwd)
                .children
                .iter()
                .copied()
                .collect();
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn kind_label(l: Lang, n: &isocore::Node) -> String {
    match n.kind {
        NodeKind::Dir => tr!(l, "Folder", "Ordner", "Klasör").into(),
        NodeKind::Symlink => tr!(l, "Link", "Verknüpfung", "Bağlantı").into(),
        NodeKind::File => match n.name.rsplit_once('.') {
            Some((b, e)) if !b.is_empty() && e.len() <= 8 => format!(
                "{} {}",
                e.to_uppercase(),
                tr!(l, "file", "-Datei", "dosyası")
            )
            .replace(" -", "-"),
            _ => tr!(l, "File", "Datei", "Dosya").into(),
        },
    }
}

fn icon_for(n: &isocore::Node) -> (&'static str, Color32) {
    match n.kind {
        NodeKind::Dir => (ic::FOLDER, folder()),
        NodeKind::Symlink => (ic::LINK, cyan()),
        NodeKind::File => {
            let e = n
                .name
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            match e.as_str() {
                "iso" | "img" | "udf" | "bin" | "efi" => (ic::DISC, violet()),
                "zip" | "gz" | "xz" | "zst" | "bz2" | "7z" | "tar" | "cab" | "wim" | "squashfs"
                | "cpio" => (ic::FILE_ZIP, amber()),
                "exe" | "com" | "msi" | "sh" | "c32" => (ic::LIGHTNING, green()),
                "cfg" | "conf" | "txt" | "md" | "inf" | "ini" | "xml" | "json" => {
                    (ic::FILE, theme::doc())
                }
                _ => (ic::FILE, weak()),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// UI

impl App {
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.poll_job();
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Window close with unsaved changes.
        if ctx.input(|i| i.viewport().close_requested()) && self.dirty() && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Dialog::Confirm(Pending::Quit);
        }

        let title = match (&self.file, self.dirty()) {
            (Some(f), d) => format!(
                "{}{} — open-iso-edit",
                if d { "● " } else { "" },
                file_name(f)
            ),
            (None, true) => "● open-iso-edit".into(),
            (None, false) => "open-iso-edit".into(),
        };
        // Sending a command requests a repaint, so only send changes (else it repaints forever).
        if title != self.title {
            self.title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        // Drag & drop from the file manager.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() && !matches!(self.dialog, Dialog::None) {
            self.toast(
                tr!(
                    self.lang,
                    "Close the open dialog first, then drop again",
                    "Bitte erst den offenen Dialog schließen und dann erneut ablegen",
                    "Önce açık olan pencereyi kapatın, sonra yeniden bırakın"
                ),
                amber(),
            );
        } else if !dropped.is_empty() && !self.blocked() {
            let is_img = |p: &PathBuf| {
                p.extension().is_some_and(|e| {
                    matches!(e.to_ascii_lowercase().to_str(), Some("iso" | "img" | "udf"))
                })
            };
            if self.project.is_none() && dropped.len() == 1 && is_img(&dropped[0]) {
                self.open_path(dropped[0].clone(), &ctx);
            } else {
                self.add_paths(dropped, &ctx);
            }
        }

        self.shortcuts(&ctx);
        self.header(ui);
        self.toolbar(ui);
        self.status_bar(ui);
        if self.project.is_some() {
            self.tree_panel(ui);
            self.info_panel(ui);
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(bg0())
                        .inner_margin(Margin::same(14)),
                )
                .show(ui, |ui| self.files_view(ui));
        } else {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(bg0()))
                .show(ui, |ui| self.welcome(ui));
        }
        self.dialogs(&ctx);
        self.draw_toasts(&ctx);
        self.drop_overlay(&ctx);
        if CSD {
            window_edges(&ctx);
        }
    }
}

/// Draw our own title bar on Linux: system ones there can't take the app's colours.
pub const CSD: bool = cfg!(target_os = "linux");

/// Undecorated window: thin border, and resizing from its edges.
fn window_edges(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as D;
    let r = ctx.content_rect();
    let vp = ctx
        .input(|i| i.viewport().maximized == Some(true) || i.viewport().fullscreen == Some(true));
    if vp {
        return;
    }
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("edge"),
    ))
    .rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, border()),
        egui::StrokeKind::Inside,
    );
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    const E: f32 = 5.0;
    let (w, e, n, s) = (
        p.x - r.left() < E,
        r.right() - p.x < E,
        p.y - r.top() < E,
        r.bottom() - p.y < E,
    );
    use egui::CursorIcon as C;
    let (dir, cursor) = match (w, e, n, s) {
        (true, _, true, _) => (D::NorthWest, C::ResizeNorthWest),
        (_, true, true, _) => (D::NorthEast, C::ResizeNorthEast),
        (true, _, _, true) => (D::SouthWest, C::ResizeSouthWest),
        (_, true, _, true) => (D::SouthEast, C::ResizeSouthEast),
        (true, ..) => (D::West, C::ResizeWest),
        (_, true, ..) => (D::East, C::ResizeEast),
        (_, _, true, _) => (D::North, C::ResizeNorth),
        (.., true) => (D::South, C::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("header")
            .exact_size(54.0)
            .frame(
                egui::Frame::new()
                    .fill(bg1())
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| {
                let full = ui.max_rect();
                theme::gradient(
                    ui.painter(),
                    egui::Rect::from_min_max(
                        full.left_bottom() - vec2(16.0, 2.0),
                        full.right_bottom() + vec2(16.0, 0.0),
                    ),
                    violet(),
                    cyan(),
                );
                // Own title bar (Linux): drag to move, double-click to maximize.
                if CSD {
                    let bar = ui.interact(
                        full.expand2(vec2(16.0, 0.0)),
                        ui.scope_id().with("title-bar"),
                        Sense::click_and_drag(),
                    );
                    if bar.double_clicked() {
                        let max = ui.input(|i| i.viewport().maximized == Some(true));
                        ui.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                    } else if bar.drag_started_by(egui::PointerButton::Primary) {
                        ui.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                }
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                    theme::logo(ui.painter(), r.center(), 14.0);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("open-iso-edit")
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    if let Some(f) = &self.file {
                        ui.label(RichText::new("/").color(border()).size(18.0));
                        ui.label(RichText::new(file_name(f)).color(weak()).size(14.0));
                    } else if self.project.is_some() {
                        ui.label(RichText::new("/").color(border()).size(18.0));
                        ui.label(
                            RichText::new(tr!(
                                self.lang,
                                "Untitled project",
                                "Unbenanntes Projekt",
                                "Adsız proje"
                            ))
                            .color(weak())
                            .size(14.0),
                        );
                    }
                    if self.dirty() {
                        theme::chip(
                            ui,
                            tr!(self.lang, "unsaved", "ungespeichert", "kaydedilmedi"),
                            amber(),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if CSD {
                            self.window_buttons(ui);
                            ui.add_space(8.0);
                        }
                        ui.label(
                            RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                                .size(11.5)
                                .color(weak()),
                        );
                        if ui
                            .add(egui::Button::new(RichText::new(ic::INFO).size(18.0)).frame(false))
                            .on_hover_text(tr!(self.lang, "About", "Über", "Hakkında"))
                            .clicked()
                        {
                            self.dialog = Dialog::About;
                        }
                        for (l, code) in [(Lang::Tr, "TR"), (Lang::De, "DE"), (Lang::En, "EN")] {
                            let sel = self.lang == l;
                            let b = egui::Button::new(
                                RichText::new(code).size(12.0).strong().color(if sel {
                                    text()
                                } else {
                                    weak()
                                }),
                            )
                            .fill(if sel {
                                violet().gamma_multiply(0.5)
                            } else {
                                bg2()
                            })
                            .corner_radius(CornerRadius::same(6))
                            .min_size(vec2(34.0, 24.0));
                            if ui.add(b).clicked() {
                                self.lang = l;
                                l.save();
                            }
                        }
                        ui.label(RichText::new(ic::TRANSLATE).color(weak()).size(16.0));
                        ui.add_space(6.0);
                        let (icon, tip) = if theme::is_light() {
                            (
                                ic::MOON,
                                tr!(self.lang, "Dark mode", "Dunkler Modus", "Koyu tema"),
                            )
                        } else {
                            (
                                ic::SUN,
                                tr!(self.lang, "Light mode", "Heller Modus", "Açık tema"),
                            )
                        };
                        if ui
                            .add(egui::Button::new(RichText::new(icon).size(17.0)).frame(false))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            theme::set_light(ui.ctx(), !theme::is_light());
                        }
                    });
                });
            });
    }

    /// Minimize, maximize/restore and close, right to left.
    fn window_buttons(&self, ui: &mut egui::Ui) {
        use egui::ViewportCommand as V;
        let max = ui.input(|i| i.viewport().maximized == Some(true));
        let btn = |ui: &mut egui::Ui, icon: &str, tip: &str, danger: bool| {
            let (r, resp) = ui.allocate_exact_size(vec2(34.0, 30.0), Sense::click());
            let hot = resp.hovered();
            if hot {
                let fill = if danger { red() } else { bg3() };
                ui.painter().rect_filled(r, CornerRadius::same(6), fill);
            }
            let color = if hot && danger {
                Color32::WHITE
            } else {
                weak()
            };
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                icon,
                egui::FontId::proportional(15.0),
                color,
            );
            resp.on_hover_text(tip).clicked()
        };
        if btn(
            ui,
            ic::X,
            tr!(self.lang, "Close", "Schließen", "Kapat"),
            true,
        ) {
            ui.send_viewport_cmd(V::Close);
        }
        let tip = if max {
            tr!(self.lang, "Restore", "Wiederherstellen", "Önceki boyut")
        } else {
            tr!(self.lang, "Maximize", "Maximieren", "Ekranı kapla")
        };
        if btn(ui, if max { ic::COPY } else { ic::SQUARE }, tip, false) {
            ui.send_viewport_cmd(V::Maximized(!max));
        }
        if btn(
            ui,
            ic::MINUS,
            tr!(self.lang, "Minimize", "Minimieren", "Simge durumuna küçült"),
            false,
        ) {
            ui.send_viewport_cmd(V::Minimized(true));
        }
    }

    fn tool(ui: &mut egui::Ui, icon: &str, label: &str, enabled: bool, hint: &str) -> bool {
        Self::tool_c(ui, icon, label, enabled, hint, false)
    }

    /// Toolbar button; `compact` shows only the icon (label moves to the tooltip).
    fn tool_c(
        ui: &mut egui::Ui,
        icon: &str,
        label: &str,
        enabled: bool,
        hint: &str,
        compact: bool,
    ) -> bool {
        let text = if compact {
            RichText::new(icon).size(16.0)
        } else {
            RichText::new(format!("{icon}  {label}")).size(13.5)
        };
        let b = egui::Button::new(text)
            .fill(Color32::TRANSPARENT)
            .corner_radius(CornerRadius::same(8));
        let tip = if compact {
            if hint.is_empty() {
                label.to_string()
            } else {
                format!("{label} – {hint}")
            }
        } else {
            hint.to_string()
        };
        let r = ui.add_enabled(enabled, b);
        if tip.is_empty() {
            r.clicked()
        } else {
            r.on_hover_text(tip).clicked()
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let l = self.lang;
        let has = self.project.is_some();
        let idle = !self.busy();
        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::new()
                    .fill(bg1())
                    .inner_margin(Margin::symmetric(12, 8))
                    .stroke(Stroke::new(1.0, border())),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Long (German) labels: fold the editing tools into icons on narrow windows.
                    let w = ui.available_width();
                    let compact = w < if l == Lang::De { 1560.0 } else { 1300.0 };
                    // Very narrow: the remaining tools become icons too.
                    let tight = w < if l == Lang::De { 1180.0 } else { 1020.0 };
                    let sep = |ui: &mut egui::Ui| {
                        ui.add_space(4.0);
                        let (r, _) = ui.allocate_exact_size(vec2(1.0, 22.0), Sense::hover());
                        ui.painter().rect_filled(r, 0.0, border());
                        ui.add_space(4.0);
                    };
                    ui.menu_button(
                        RichText::new(format!(
                            "{}  {}  {}",
                            ic::PLUS,
                            tr!(l, "New", "Neu", "Yeni"),
                            ic::CARET_DOWN
                        ))
                        .size(13.5),
                        |ui| {
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    ic::FILE_PLUS,
                                    tr!(l, "Empty image", "Leeres Abbild", "Boş görüntü")
                                ))
                                .clicked()
                            {
                                self.guard(Pending::New, &ctx);
                            }
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    ic::FOLDER_OPEN,
                                    tr!(
                                        l,
                                        "Image from folder…",
                                        "Abbild aus Ordner…",
                                        "Klasörden görüntü…"
                                    )
                                ))
                                .clicked()
                            {
                                self.guard(Pending::NewFromFolder, &ctx);
                            }
                        },
                    );
                    if Self::tool(
                        ui,
                        ic::FOLDER_OPEN,
                        tr!(l, "Open", "Öffnen", "Aç"),
                        idle,
                        tr!(l, "Ctrl+O", "Strg+O", "Ctrl+O"),
                    ) {
                        self.guard(Pending::Open(None), &ctx);
                    }
                    ui.add_enabled_ui(idle && !self.recent.is_empty(), |ui| {
                        ui.menu_button(RichText::new(ic::CARET_DOWN).size(13.5), |ui| {
                            ui.set_max_width(300.0);
                            for f in self.recent.clone() {
                                let b =
                                    egui::Button::new(format!("{}  {}", ic::DISC, file_name(&f)));
                                if ui
                                    .add(b.truncate())
                                    .on_hover_text(f.display().to_string())
                                    .clicked()
                                {
                                    self.guard(Pending::Open(Some(f)), &ctx);
                                }
                            }
                            ui.separator();
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    ic::TRASH,
                                    tr!(l, "Clear list", "Liste leeren", "Listeyi temizle")
                                ))
                                .clicked()
                            {
                                self.recent.clear();
                                recent::save(&[]);
                            }
                        })
                        .response
                        .on_hover_text(tr!(
                            l,
                            "Recently opened",
                            "Zuletzt geöffnet",
                            "Son açılanlar"
                        ));
                    });
                    let save = egui::Button::new(
                        RichText::new(format!(
                            "{}  {}",
                            ic::FLOPPY_DISK,
                            tr!(l, "Save ISO", "ISO speichern", "ISO kaydet")
                        ))
                        .size(13.5)
                        .color(Color32::WHITE),
                    )
                    .fill(violet())
                    .corner_radius(CornerRadius::same(8));
                    if ui
                        .add_enabled(has && idle, save)
                        .on_hover_text(tr!(l, "Ctrl+S", "Strg+S", "Ctrl+S"))
                        .clicked()
                    {
                        self.save(&ctx);
                    }
                    sep(ui);
                    if Self::tool_c(
                        ui,
                        ic::FILE_PLUS,
                        tr!(l, "Add files", "Dateien hinzufügen", "Dosya ekle"),
                        idle,
                        tr!(
                            l,
                            "Add files to the current folder (or drop them here)",
                            "Dateien zum aktuellen Ordner hinzufügen (oder hierher ziehen)",
                            "Geçerli klasöre dosya ekleyin (veya buraya sürükleyin)"
                        ),
                        compact,
                    ) && let Some(f) = rfd::FileDialog::new().pick_files()
                    {
                        self.add_paths(f, &ctx);
                    }
                    if Self::tool_c(
                        ui,
                        ic::TRAY_ARROW_DOWN,
                        tr!(l, "Add folder", "Ordner hinzufügen", "Klasör ekle"),
                        idle,
                        "",
                        compact,
                    ) && let Some(f) = rfd::FileDialog::new().pick_folders()
                    {
                        self.add_paths(f, &ctx);
                    }
                    if Self::tool_c(
                        ui,
                        ic::FOLDER_SIMPLE_PLUS,
                        tr!(l, "New folder", "Neuer Ordner", "Yeni klasör"),
                        has && idle,
                        "",
                        compact,
                    ) {
                        self.dialog = Dialog::NewFolder(String::new());
                    }
                    let one = self.selection.len() == 1;
                    if Self::tool_c(
                        ui,
                        ic::PENCIL_SIMPLE,
                        tr!(l, "Rename", "Umbenennen", "Yeniden adlandır"),
                        one && idle,
                        "F2",
                        compact,
                    ) {
                        let id = *self.selection.iter().next().unwrap();
                        self.dialog = Dialog::Rename(
                            id,
                            self.project.as_ref().unwrap().node(id).name.clone(),
                        );
                    }
                    if Self::tool_c(
                        ui,
                        ic::TRASH,
                        tr!(l, "Delete", "Löschen", "Sil"),
                        !self.selection.is_empty() && idle,
                        "Del",
                        compact,
                    ) {
                        self.delete_selection();
                    }
                    sep(ui);
                    if Self::tool_c(
                        ui,
                        ic::EXPORT,
                        tr!(l, "Extract", "Extrahieren", "Ayıkla"),
                        has && idle,
                        tr!(
                            l,
                            "Extract selection (or current folder) – Ctrl+E",
                            "Auswahl (oder aktuellen Ordner) extrahieren – Strg+E",
                            "Seçimi (veya geçerli klasörü) ayıkla – Ctrl+E"
                        ),
                        tight,
                    ) {
                        let ids = if self.selection.is_empty() {
                            vec![self.cwd]
                        } else {
                            self.selection.iter().copied().collect()
                        };
                        self.extract(ids, &ctx);
                    }
                    if Self::tool_c(
                        ui,
                        ic::FINGERPRINT,
                        tr!(l, "Checksums", "Prüfsummen", "Sağlama toplamları"),
                        idle,
                        "MD5 · SHA-1 · SHA-256 · CRC32",
                        tight,
                    ) {
                        self.hash(&ctx);
                    }
                    if has {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.filter)
                                    .hint_text(format!(
                                        "{}  {}",
                                        ic::MAGNIFYING_GLASS,
                                        tr!(l, "Search…", "Suchen…", "Ara…")
                                    ))
                                    .desired_width(if tight { 150.0 } else { 240.0 })
                                    .margin(Margin::symmetric(10, 6)),
                            );
                        });
                    }
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        egui::Panel::bottom("status")
            .exact_size(34.0)
            .frame(
                egui::Frame::new()
                    .fill(bg1())
                    .inner_margin(Margin::symmetric(14, 0))
                    .stroke(Stroke::new(1.0, border())),
            )
            .show(ui, |ui| {
                let (stats, sel) = match &self.project {
                    Some(p) => {
                        let s = p.stats(ROOT);
                        let stats = format!(
                            "{} {} · {} {} · {}",
                            s.files,
                            tr!(l, "files", "Dateien", "dosya"),
                            s.dirs,
                            tr!(l, "folders", "Ordner", "klasör"),
                            human_size(s.bytes)
                        );
                        let sel = (!self.selection.is_empty()).then(|| {
                            let b: u64 = self.selection.iter().map(|&i| p.stats(i).bytes).sum();
                            format!(
                                "· {} {} ({})",
                                self.selection.len(),
                                tr!(l, "selected", "ausgewählt", "seçili"),
                                human_size(b)
                            )
                        });
                        (stats, sel)
                    }
                    None => (tr!(l, "Ready", "Bereit", "Hazır").to_string(), None),
                };
                let text_w = |t: &str| {
                    ui.painter()
                        .layout_no_wrap(t.into(), egui::FontId::proportional(12.5), weak())
                        .size()
                        .x
                };
                // Width the stats need; the job name gets whatever is left after them.
                let stats_w =
                    text_w(&stats) + sel.as_deref().map_or(0.0, |t| text_w(t) + 8.0) + 16.0;
                // Job (right) is laid out first so the stats (left) only get the space that is left
                // and get cut off with … instead of being painted underneath.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(job) = &self.job {
                        if ui
                            .add(egui::Button::new(RichText::new(ic::X).color(red())).frame(false))
                            .on_hover_text(tr!(l, "Cancel", "Abbrechen", "İptal"))
                            .clicked()
                        {
                            job.progress.cancel();
                        }
                        let pr = &job.progress;
                        let f = pr.fraction();
                        let done = pr.done.load(std::sync::atomic::Ordering::Relaxed);
                        let secs = job.started.elapsed().as_secs_f64().max(0.001);
                        let speed = done as f64 / secs;
                        let total = pr.total.load(std::sync::atomic::Ordering::Relaxed);
                        if total > 0 && speed > 0.0 {
                            let eta = ((total.saturating_sub(done)) as f64 / speed) as u64;
                            ui.label(
                                RichText::new(format!(
                                    "{}/s · ETA {}:{:02}",
                                    human_size(speed as u64),
                                    eta / 60,
                                    eta % 60
                                ))
                                .color(weak())
                                .size(12.5)
                                .monospace(),
                            );
                        }
                        if total > 0 {
                            let (r, _) = ui.allocate_exact_size(
                                vec2(
                                    if ui.available_width() > 900.0 {
                                        220.0
                                    } else {
                                        120.0
                                    },
                                    8.0,
                                ),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(r, CornerRadius::same(4), bg3());
                            if f > 0.0 {
                                let fr = egui::Rect::from_min_size(
                                    r.min,
                                    vec2(r.width() * f, r.height()),
                                );
                                theme::gradient(
                                    &ui.painter().with_clip_rect(fr),
                                    r,
                                    violet(),
                                    cyan(),
                                );
                            }
                            ui.label(
                                RichText::new(format!("{:.0}%", f * 100.0))
                                    .size(12.5)
                                    .strong(),
                            );
                        } else if done > 0 {
                            // Total unknown (opening, adding folders): count entries instead.
                            ui.label(
                                RichText::new(format!(
                                    "{done} {}",
                                    tr!(l, "entries", "Einträge", "girdi")
                                ))
                                .size(12.5)
                                .strong(),
                            );
                        }
                        let lw = (ui.available_width() - stats_w - 24.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            vec2(lw, 20.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&job.label[l as usize]).size(12.5),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&job.label[l as usize]);
                            },
                        );
                        ui.add(egui::Spinner::new().size(14.0).color(cyan()));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(stats).color(weak()).size(12.5))
                                .truncate(),
                        );
                        if let Some(sel) = sel {
                            ui.add(
                                egui::Label::new(RichText::new(sel).color(cyan()).size(12.5))
                                    .truncate(),
                            );
                        }
                    });
                });
            });
    }

    fn tree_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("tree")
            .resizable(true)
            .default_size(200.0)
            .size_range(150.0..=480.0)
            .frame(
                egui::Frame::new()
                    .fill(bg1())
                    .inner_margin(Margin::same(10)),
            )
            .show(ui, |ui| {
                ui.label(
                    RichText::new(tr!(self.lang, "FOLDERS", "ORDNER", "KLASÖRLER"))
                        .size(11.0)
                        .color(weak())
                        .strong(),
                );
                ui.add_space(4.0);
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let open: HashSet<NodeId> = self
                            .project
                            .as_ref()
                            .unwrap()
                            .ancestors(self.cwd)
                            .into_iter()
                            .collect();
                        self.tree_node(ui, ROOT, &open);
                    });
            });
    }

    fn tree_node(&mut self, ui: &mut egui::Ui, id: NodeId, open: &HashSet<NodeId>) {
        let p = self.project.as_ref().unwrap();
        let label = if id == ROOT {
            if p.volume_label.is_empty() {
                "/".to_string()
            } else {
                p.volume_label.clone()
            }
        } else {
            p.node(id).name.clone()
        };
        let kids: Vec<NodeId> = p
            .sorted_children(id)
            .into_iter()
            .filter(|&c| p.node(c).is_dir())
            .collect();
        let sel = self.cwd == id;
        let icon = if id == ROOT {
            ic::DISC
        } else if sel {
            ic::FOLDER_OPEN
        } else {
            ic::FOLDER
        };
        let color = if id == ROOT { violet() } else { folder() };
        let ico = RichText::new(format!("{icon}  ")).color(color);
        let mut job = egui::text::LayoutJob::default();
        ico.append_to(
            &mut job,
            ui.style(),
            egui::FontSelection::Default,
            Align::Center,
        );
        RichText::new(&label)
            .color(if sel { text() } else { theme::tree_text() })
            .append_to(
                &mut job,
                ui.style(),
                egui::FontSelection::Default,
                Align::Center,
            );
        let clicked = |ui: &mut egui::Ui| {
            ui.add(
                egui::Button::selectable(sel, job.clone())
                    .frame_when_inactive(false)
                    .truncate(),
            )
            .on_hover_text(&label)
            .clicked()
        };
        if kids.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                if clicked(ui) {
                    self.cwd = id;
                    self.selection.clear();
                }
            });
            return;
        }
        let hid = ui.make_persistent_id(("tree", id));
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            hid,
            id == ROOT,
        );
        if open.contains(&id) && id != self.cwd {
            state.set_open(true);
        }
        state
            .show_header(ui, |ui| {
                if clicked(ui) {
                    self.cwd = id;
                    self.selection.clear();
                }
            })
            .body(|ui| {
                for c in kids {
                    self.tree_node(ui, c, open);
                }
            });
    }

    fn info_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let l = self.lang;
        egui::Panel::right("info").resizable(false).default_size(280.0).size_range(240.0..=280.0).frame(egui::Frame::new().fill(bg1())).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
              egui::Frame::new().inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width() - 24.0);
                if self.busy() {
                    ui.disable(); // the finished job may replace the project
                }
                let p = self.project.as_mut().unwrap();
                theme::card(ui, |ui| {
                    ui.label(RichText::new(tr!(l, "VOLUME LABEL", "DATENTRÄGER-NAME", "BİRİM ETİKETİ")).size(11.0).color(weak()).strong());
                    let r = ui.add(egui::TextEdit::singleline(&mut p.volume_label).desired_width(f32::INFINITY).font(egui::FontId::proportional(13.0)).margin(Margin::symmetric(8, 6)));
                    if r.changed() {
                        p.dirty = true;
                    }
                    ui.add_space(8.0);
                    let s = p.stats(ROOT);
                    let est = s.bytes + (s.files + s.dirs) * 2048 + 64 * 1024;
                    ui.columns(2, |c| {
                        stat(&mut c[0], ic::FILE, tr!(l, "Files", "Dateien", "Dosya"), &s.files.to_string());
                        stat(&mut c[1], ic::FOLDERS, tr!(l, "Folders", "Ordner", "Klasör"), &s.dirs.to_string());
                    });
                    ui.add_space(4.0);
                    ui.columns(2, |c| {
                        stat(&mut c[0], ic::PACKAGE, tr!(l, "Content", "Inhalt", "İçerik"), &human_size(s.bytes));
                        stat(&mut c[1], ic::DISC, tr!(l, "Image (est.)", "Abbild (ca.)", "ISO (yakl.)"), &human_size(est));
                    });
                    ui.add_space(8.0);
                    // Media fill indicator.
                    let media = [("CD 700 MB", 737_280_000u64), ("DVD 4.7 GB", 4_700_372_992), ("DVD DL 8.5 GB", 8_543_666_176), ("BD 25 GB", 25_025_314_816)];
                    let (name, cap) = media.iter().copied().find(|(_, c)| est <= *c).unwrap_or(("BD 50 GB", 50_050_629_632));
                    let f = (est as f32 / cap as f32).min(1.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} {name}", tr!(l, "Fits on", "Passt auf", "Sığdığı disk:"))).size(12.0).color(weak()));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new(format!("{:.0}%", f * 100.0)).size(12.0).color(weak())));
                    });
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                    ui.painter().rect_filled(r, CornerRadius::same(3), bg3());
                    theme::gradient(&ui.painter().with_clip_rect(egui::Rect::from_min_size(r.min, vec2(r.width() * f, 6.0))), r, violet(), cyan());
                });
                ui.add_space(10.0);
                theme::card(ui, |ui| {
                    ui.label(RichText::new(tr!(l, "FILE SYSTEMS", "DATEISYSTEME", "DOSYA SİSTEMLERİ")).size(11.0).color(weak()).strong());
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        if p.info.filesystems.is_empty() {
                            for f in ["ISO 9660", "Joliet", "Rock Ridge"] {
                                theme::chip(ui, f, cyan());
                            }
                        }
                        for f in &p.info.filesystems {
                            let c = if f.starts_with("UDF") { violet() } else if f.contains("Torito") { green() } else { cyan() };
                            theme::chip(ui, f, c);
                        }
                        if p.info.hybrid {
                            theme::chip(ui, tr!(l, "Hybrid (USB bootable)", "Hybrid (USB-bootfähig)", "Hibrit (USB'den önyüklenebilir)"), amber());
                        }
                    });
                    if !p.info.filesystems.is_empty() {
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("{} {}", tr!(l, "Showing tree from", "Angezeigter Baum:", "Gösterilen ağaç:"), p.info.tree_source)).size(12.0).color(weak()));
                    } else {
                        ui.label(RichText::new(tr!(l, "Will be written as ISO 9660 + Joliet + Rock Ridge", "Wird als ISO 9660 + Joliet + Rock Ridge geschrieben", "ISO 9660 + Joliet + Rock Ridge olarak yazılacak")).size(12.0).color(weak()));
                    }
                });
                ui.add_space(10.0);
                theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(tr!(l, "BOOT (EL TORITO)", "BOOT (EL TORITO)", "ÖNYÜKLEME (EL TORITO)")).size(11.0).color(weak()).strong());
                    });
                    if p.boot.is_empty() {
                        ui.label(RichText::new(tr!(l, "Not bootable. Right-click a boot image in the file list to add one.", "Nicht bootfähig. Rechtsklick auf ein Boot-Abbild in der Dateiliste, um es hinzuzufügen.", "Önyüklenebilir değil. Eklemek için dosya listesinde bir önyükleme görüntüsüne sağ tıklayın.")).size(12.5).color(weak()));
                    }
                    let mut remove = None;
                    for (i, b) in p.boot.iter().enumerate() {
                        ui.horizontal(|ui| {
                            theme::chip(ui, b.platform_name(), if b.platform == isocore::boot::PLATFORM_EFI { cyan() } else { green() });
                            let what = match b.image {
                                BootImage::Node(n) => p.path(n),
                                BootImage::Blob(ref d) => format!("{} ({})", tr!(l, "hidden image", "verstecktes Abbild", "gizli görüntü"), human_size(d.len() as u64)),
                            };
                            ui.add(egui::Label::new(RichText::new(what).size(12.5)).truncate()).on_hover_text(format!("{} · {} × 512 B{}", b.media_name(), b.sector_count, if b.boot_info_table { " · boot-info-table" } else { "" }));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.add(egui::Button::new(RichText::new(ic::X).color(weak())).frame(false)).clicked() {
                                    remove = Some(i);
                                }
                            });
                        });
                    }
                    if let Some(i) = remove {
                        p.boot.remove(i);
                        p.dirty = true;
                    }
                    if p.info.hybrid {
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("{} {}", ic::WARNING, tr!(l, "The hybrid MBR is not kept when saving; use the original image for USB boot.", "Der Hybrid-MBR wird beim Speichern nicht übernommen; für USB-Boot das Originalabbild verwenden.", "Kaydederken hibrit MBR korunmaz; USB'den önyüklemek için özgün görüntüyü kullanın."))).size(12.0).color(amber()));
                    }
                });
                if !p.info.volume_id.is_empty() || p.info.created.is_some() {
                    ui.add_space(10.0);
                    theme::card(ui, |ui| {
                        ui.label(RichText::new(tr!(l, "DETAILS", "DETAILS", "AYRINTILAR")).size(11.0).color(weak()).strong());
                        egui::Grid::new("details").num_columns(2).spacing(vec2(10.0, 4.0)).show(ui, |ui| {
                            let mut row = |k: &str, v: String| {
                                if !v.is_empty() {
                                    ui.label(RichText::new(k).color(weak()).size(12.5));
                                    ui.add(egui::Label::new(RichText::new(v).size(12.5)).wrap());
                                    ui.end_row();
                                }
                            };
                            row(tr!(l, "Image size", "Abbildgröße", "Görüntü boyutu"), human_size(p.info.file_size));
                            row(tr!(l, "Sectors", "Sektoren", "Sektör"), p.info.block_count.to_string());
                            row("System", p.info.system_id.clone());
                            row(tr!(l, "Publisher", "Herausgeber", "Yayımcı"), p.info.publisher.clone());
                            row(tr!(l, "Preparer", "Ersteller", "Hazırlayan"), p.info.preparer.clone());
                            row(tr!(l, "Application", "Anwendung", "Uygulama"), p.info.application.clone());
                            row(tr!(l, "Created", "Erstellt", "Oluşturma"), p.info.created.map(isocore::time::format).unwrap_or_default());
                            row(tr!(l, "Modified", "Geändert", "Değiştirme"), p.info.modified.map(isocore::time::format).unwrap_or_default());
                        });
                    });
                }
              });
            });
        });
        let _ = ctx;
    }

    fn rows(&self) -> Vec<NodeId> {
        let p = self.project.as_ref().unwrap();
        let mut v: Vec<NodeId> = if self.filter.trim().is_empty() {
            p.node(self.cwd).children.clone()
        } else {
            let q = self.filter.trim().to_lowercase();
            p.subtree(self.cwd)
                .into_iter()
                .skip(1)
                .filter(|&i| p.node(i).name.to_lowercase().contains(&q))
                .take(5000)
                .collect()
        };
        let (by, asc) = self.sort;
        v.sort_by(|&a, &b| {
            let (na, nb) = (p.node(a), p.node(b));
            let o = match by {
                SortBy::Name => na.name.to_lowercase().cmp(&nb.name.to_lowercase()),
                SortBy::Size => p.stats(a).bytes.cmp(&p.stats(b).bytes),
                SortBy::Type => kind_label(self.lang, na).cmp(&kind_label(self.lang, nb)),
                SortBy::Modified => na.mtime.cmp(&nb.mtime),
            };
            nb.is_dir()
                .cmp(&na.is_dir())
                .then(if asc { o } else { o.reverse() })
        });
        v
    }

    fn files_view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let l = self.lang;
        // Breadcrumbs
        ui.horizontal(|ui| {
            let p = self.project.as_ref().unwrap();
            let up = p.node(self.cwd).parent;
            if ui
                .add_enabled(
                    up.is_some(),
                    egui::Button::new(RichText::new(ic::ARROW_UP).size(15.0)).fill(bg2()),
                )
                .on_hover_text(tr!(
                    l,
                    "Up (Backspace)",
                    "Nach oben (Rücktaste)",
                    "Yukarı (Backspace)"
                ))
                .clicked()
            {
                self.cwd = up.unwrap();
                self.selection.clear();
            }
            let mut goto = None;
            for (i, a) in p.ancestors(self.cwd).into_iter().enumerate() {
                if i > 0 {
                    ui.label(RichText::new(ic::CARET_RIGHT).color(weak()).size(12.0));
                }
                let name = if a == ROOT {
                    format!(
                        "{}  {}",
                        ic::DISC,
                        if p.volume_label.is_empty() {
                            "/"
                        } else {
                            &p.volume_label
                        }
                    )
                } else {
                    p.node(a).name.clone()
                };
                let cur = a == self.cwd;
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(name)
                                .color(if cur { text() } else { weak() })
                                .strong(),
                        )
                        .frame(false),
                    )
                    .clicked()
                {
                    goto = Some(a);
                }
            }
            if let Some(g) = goto {
                self.cwd = g;
                self.selection.clear();
            }
        });
        ui.add_space(8.0);

        let rows = self.rows();
        let searching = !self.filter.trim().is_empty();
        if rows.is_empty() {
            ui.add_space(80.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(if searching {
                        ic::MAGNIFYING_GLASS
                    } else {
                        ic::FOLDER_OPEN
                    })
                    .size(48.0)
                    .color(border()),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(if searching {
                        tr!(l, "No matches", "Keine Treffer", "Eşleşme yok")
                    } else {
                        tr!(
                            l,
                            "This folder is empty",
                            "Dieser Ordner ist leer",
                            "Bu klasör boş"
                        )
                    })
                    .size(16.0)
                    .color(weak()),
                );
                if !searching {
                    ui.label(
                        RichText::new(tr!(
                            l,
                            "Drop files here or use “Add files”.",
                            "Dateien hierher ziehen oder „Dateien hinzufügen“ nutzen.",
                            "Dosyaları buraya sürükleyin veya “Dosya ekle” düğmesini kullanın."
                        ))
                        .color(weak()),
                    );
                }
            });
            return;
        }

        let mut open_dir = None;
        let mut clicked: Option<(usize, Modifiers)> = None;
        let mut ctx_action: Option<(NodeId, &'static str)> = None;
        egui::Frame::new()
            .fill(bg1())
            .corner_radius(CornerRadius::same(12))
            .stroke(Stroke::new(1.0, border()))
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                let p = self.project.as_ref().unwrap();
                let boot_nodes: HashSet<NodeId> = p
                    .boot
                    .iter()
                    .filter_map(|b| {
                        if let BootImage::Node(n) = b.image {
                            Some(n)
                        } else {
                            None
                        }
                    })
                    .collect();
                let header =
                    |ui: &mut egui::Ui, sort: &mut (SortBy, bool), by: SortBy, label: &str| {
                        let arrow = if sort.0 == by {
                            if sort.1 { ic::CARET_UP } else { ic::CARET_DOWN }
                        } else {
                            ""
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!("{label} {arrow}"))
                                        .size(12.0)
                                        .color(weak())
                                        .strong(),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            *sort = if sort.0 == by {
                                (by, !sort.1)
                            } else {
                                (by, true)
                            };
                        }
                    };
                let mut sort = self.sort;
                // Drop secondary columns when the list gets narrow.
                let width = ui.available_width();
                let show_type = width > 520.0;
                let show_date = width > 640.0;
                let mut tb = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(false)
                    .sense(Sense::click())
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::remainder().at_least(140.0).clip(true))
                    .column(Column::initial(88.0).at_least(60.0).clip(true));
                if show_type {
                    tb = tb.column(Column::initial(96.0).at_least(60.0).clip(true));
                }
                if show_date {
                    tb = tb.column(Column::initial(128.0).at_least(90.0).clip(true));
                }
                tb.header(28.0, |mut h| {
                    h.col(|ui| header(ui, &mut sort, SortBy::Name, tr!(l, "NAME", "NAME", "AD")));
                    h.col(|ui| {
                        header(
                            ui,
                            &mut sort,
                            SortBy::Size,
                            tr!(l, "SIZE", "GRÖSSE", "BOYUT"),
                        )
                    });
                    if show_type {
                        h.col(|ui| {
                            header(ui, &mut sort, SortBy::Type, tr!(l, "TYPE", "TYP", "TÜR"))
                        });
                    }
                    if show_date {
                        h.col(|ui| {
                            header(
                                ui,
                                &mut sort,
                                SortBy::Modified,
                                tr!(l, "MODIFIED", "GEÄNDERT", "DEĞİŞTİRME"),
                            )
                        });
                    }
                })
                .body(|body| {
                    body.rows(30.0, rows.len(), |mut row| {
                        let i = row.index();
                        let id = rows[i];
                        let n = p.node(id);
                        row.set_selected(self.selection.contains(&id));
                        row.col(|ui| {
                            let (icon, color) = icon_for(n);
                            ui.add_space(4.0);
                            ui.label(RichText::new(icon).size(17.0).color(color));
                            let name = if searching {
                                p.path(id)
                            } else {
                                n.name.clone()
                            };
                            ui.add(
                                egui::Label::new(RichText::new(name).color(text()))
                                    .truncate()
                                    .selectable(false),
                            );
                            if boot_nodes.contains(&id) {
                                theme::chip(ui, "boot", green());
                            }
                            if let Some(t) = &n.link_target {
                                ui.label(
                                    RichText::new(format!("{}  {t}", ic::ARROW_RIGHT))
                                        .color(weak())
                                        .size(12.0),
                                );
                            }
                        });
                        row.col(|ui| {
                            let s = if n.is_dir() {
                                format!(
                                    "{} {}",
                                    n.children.len(),
                                    if n.children.len() == 1 {
                                        tr!(l, "item", "Element", "öğe")
                                    } else {
                                        tr!(l, "items", "Elemente", "öğe")
                                    }
                                )
                            } else {
                                human_size(n.size)
                            };
                            ui.label(RichText::new(s).color(weak()).size(13.0));
                        });
                        if show_type {
                            row.col(|ui| {
                                ui.label(RichText::new(kind_label(l, n)).color(weak()).size(13.0));
                            });
                        }
                        if show_date {
                            row.col(|ui| {
                                ui.label(
                                    RichText::new(if n.mtime > 0 {
                                        isocore::time::format(n.mtime)
                                    } else {
                                        String::new()
                                    })
                                    .color(weak())
                                    .size(13.0),
                                );
                            });
                        }
                        let r = row.response();
                        if r.double_clicked() && n.is_dir() {
                            open_dir = Some(id);
                        } else if r.clicked() {
                            clicked = Some((i, r.ctx.input(|i| i.modifiers)));
                        }
                        r.context_menu(|ui| {
                            if n.is_dir()
                                && ui
                                    .button(format!(
                                        "{}  {}",
                                        ic::FOLDER_OPEN,
                                        tr!(l, "Open", "Öffnen", "Aç")
                                    ))
                                    .clicked()
                            {
                                ctx_action = Some((id, "open"));
                            }
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    ic::EXPORT,
                                    tr!(l, "Extract…", "Extrahieren…", "Ayıkla…")
                                ))
                                .clicked()
                            {
                                ctx_action = Some((id, "extract"));
                            }
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    ic::PENCIL_SIMPLE,
                                    tr!(l, "Rename", "Umbenennen", "Yeniden adlandır")
                                ))
                                .clicked()
                            {
                                ctx_action = Some((id, "rename"));
                            }
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    ic::TRASH,
                                    tr!(l, "Delete", "Löschen", "Sil")
                                ))
                                .clicked()
                            {
                                ctx_action = Some((id, "delete"));
                            }
                            if n.kind == NodeKind::File {
                                ui.separator();
                                if ui
                                    .button(format!(
                                        "{}  {}",
                                        ic::ROCKET_LAUNCH,
                                        tr!(
                                            l,
                                            "Use as BIOS boot image",
                                            "Als BIOS-Boot-Abbild verwenden",
                                            "BIOS önyükleme görüntüsü olarak kullan"
                                        )
                                    ))
                                    .clicked()
                                {
                                    ctx_action = Some((id, "bios"));
                                }
                                if ui
                                    .button(format!(
                                        "{}  {}",
                                        ic::ROCKET_LAUNCH,
                                        tr!(
                                            l,
                                            "Use as UEFI boot image",
                                            "Als UEFI-Boot-Abbild verwenden",
                                            "UEFI önyükleme görüntüsü olarak kullan"
                                        )
                                    ))
                                    .clicked()
                                {
                                    ctx_action = Some((id, "efi"));
                                }
                            }
                        });
                    });
                });
                self.sort = sort;
            });

        if let Some(d) = open_dir {
            self.cwd = d;
            self.selection.clear();
            self.filter.clear();
            self.anchor = None;
        }
        if let Some((i, m)) = clicked {
            let id = rows[i];
            if m.shift {
                let a = self.anchor.unwrap_or(i).min(rows.len() - 1);
                let (s, e) = (a.min(i), a.max(i));
                if !m.command {
                    self.selection.clear();
                }
                self.selection.extend(&rows[s..=e]);
            } else if m.command {
                if !self.selection.remove(&id) {
                    self.selection.insert(id);
                }
                self.anchor = Some(i);
            } else {
                self.selection = [id].into();
                self.anchor = Some(i);
            }
        }
        if let Some((id, what)) = ctx_action
            && (what == "open" || !self.blocked())
        {
            if !self.selection.contains(&id) {
                self.selection = [id].into();
            }
            match what {
                "open" => {
                    self.cwd = id;
                    self.selection.clear();
                }
                "extract" => self.extract(self.selection.iter().copied().collect(), &ctx),
                "rename" => {
                    self.dialog =
                        Dialog::Rename(id, self.project.as_ref().unwrap().node(id).name.clone())
                }
                "delete" => self.delete_selection(),
                "bios" | "efi" => {
                    let p = self.project.as_mut().unwrap();
                    let e = if what == "bios" {
                        BootEntry::bios(id)
                    } else {
                        BootEntry::efi(id, p.node(id).size)
                    };
                    p.boot.retain(|b| b.platform != e.platform);
                    p.boot.push(e);
                    p.boot
                        .sort_by_key(|b| b.platform == isocore::boot::PLATFORM_EFI);
                    p.dirty = true;
                }
                _ => {}
            }
        }
        // Click on empty space clears the selection.
        let rest = ui.allocate_response(ui.available_size(), Sense::click());
        if rest.clicked() {
            self.selection.clear();
        }
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let l = self.lang;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.16).max(20.0));
            let (r, _) = ui.allocate_exact_size(vec2(110.0, 110.0), Sense::hover());
            ui.painter()
                .circle_filled(r.center(), 70.0, violet().gamma_multiply(0.07));
            ui.painter()
                .circle_filled(r.center(), 56.0, violet().gamma_multiply(0.08));
            theme::logo(ui.painter(), r.center(), 44.0);
            ui.add_space(18.0);
            ui.label(
                RichText::new("open-iso-edit")
                    .size(34.0)
                    .strong()
                    .color(text()),
            );
            ui.label(
                RichText::new(tr!(
                    l,
                    "Create, edit, extract and burn disc images. Fast.",
                    "Abbilder erstellen, bearbeiten, extrahieren und brennen. Schnell.",
                    "Disk görüntüleri oluşturun, düzenleyin, ayıklayın ve diske yazın. Hızlı."
                ))
                .size(15.0)
                .color(weak()),
            );
            ui.add_space(28.0);
            let w = 640.0f32.min(ui.available_width() - 40.0);
            ui.allocate_ui_with_layout(
                vec2(w, 120.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let cw = (w - 3.0 * 12.0) / 4.0;
                    let big = |ui: &mut egui::Ui,
                               icon: &str,
                               title: &str,
                               sub: &str,
                               accent: Color32|
                     -> bool {
                        let (rect, resp) = ui.allocate_exact_size(vec2(cw, 116.0), Sense::click());
                        let hov = resp.hovered();
                        let painter = ui.painter();
                        painter.rect(
                            rect,
                            CornerRadius::same(14),
                            if hov { bg3() } else { bg2() },
                            Stroke::new(1.0, if hov { accent } else { border() }),
                            egui::StrokeKind::Inside,
                        );
                        painter.text(
                            rect.center_top() + vec2(0.0, 34.0),
                            egui::Align2::CENTER_CENTER,
                            icon,
                            egui::FontId::proportional(30.0),
                            accent,
                        );
                        painter.text(
                            rect.center_top() + vec2(0.0, 72.0),
                            egui::Align2::CENTER_CENTER,
                            title,
                            egui::FontId::proportional(14.5),
                            text(),
                        );
                        painter.text(
                            rect.center_top() + vec2(0.0, 93.0),
                            egui::Align2::CENTER_CENTER,
                            sub,
                            egui::FontId::proportional(11.5),
                            weak(),
                        );
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                    };
                    if big(
                        ui,
                        ic::FOLDER_OPEN,
                        tr!(l, "Open image", "Abbild öffnen", "Görüntü aç"),
                        "ISO · UDF · IMG",
                        violet(),
                    ) {
                        self.run_pending(Pending::Open(None), &ctx);
                    }
                    if big(
                        ui,
                        ic::FOLDERS,
                        tr!(l, "From folder", "Aus Ordner", "Klasörden"),
                        tr!(l, "build a new ISO", "neue ISO bauen", "yeni ISO oluştur"),
                        cyan(),
                    ) {
                        self.run_pending(Pending::NewFromFolder, &ctx);
                    }
                    if big(
                        ui,
                        ic::FILE_PLUS,
                        tr!(l, "Empty project", "Leeres Projekt", "Boş proje"),
                        tr!(
                            l,
                            "add files later",
                            "Dateien später",
                            "dosyaları sonra ekle"
                        ),
                        green(),
                    ) {
                        self.run_pending(Pending::New, &ctx);
                    }
                    if big(
                        ui,
                        ic::FINGERPRINT,
                        tr!(l, "Verify file", "Datei prüfen", "Dosya doğrula"),
                        "SHA-256 · MD5",
                        amber(),
                    ) {
                        self.hash(&ctx);
                    }
                },
            );
            ui.add_space(26.0);
            ui.label(
                RichText::new(format!(
                    "{}  {}",
                    ic::DOWNLOAD_SIMPLE,
                    tr!(
                        l,
                        "or drop an ISO file anywhere in this window",
                        "oder eine ISO-Datei einfach in dieses Fenster ziehen",
                        "veya bir ISO dosyasını bu pencereye sürükleyin"
                    )
                ))
                .color(weak()),
            );
        });
    }

    fn drop_overlay(&self, ctx: &egui::Context) {
        if !ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            return;
        }
        let rect = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("drop"),
        ));
        painter.rect_filled(rect, 0.0, Color32::from_black_alpha(170));
        let inner = rect.shrink(30.0);
        painter.rect_stroke(
            inner,
            CornerRadius::same(20),
            Stroke::new(2.0, cyan()),
            egui::StrokeKind::Inside,
        );
        painter.text(
            inner.center() - vec2(0.0, 20.0),
            egui::Align2::CENTER_CENTER,
            ic::DOWNLOAD_SIMPLE,
            egui::FontId::proportional(48.0),
            cyan(),
        );
        let msg = if self.project.is_some() {
            tr!(
                self.lang,
                "Drop to add to the current folder",
                "Loslassen, um zum aktuellen Ordner hinzuzufügen",
                "Geçerli klasöre eklemek için bırakın"
            )
        } else {
            tr!(
                self.lang,
                "Drop to open",
                "Loslassen zum Öffnen",
                "Açmak için bırakın"
            )
        };
        painter.text(
            inner.center() + vec2(0.0, 30.0),
            egui::Align2::CENTER_CENTER,
            msg,
            egui::FontId::proportional(18.0),
            text(),
        );
    }

    fn draw_toasts(&mut self, ctx: &egui::Context) {
        self.toasts
            .retain(|t| t.at.elapsed() < Duration::from_secs(6));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, vec2(-16.0, -48.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    egui::Frame::new()
                        .fill(bg2())
                        .stroke(Stroke::new(1.0, t.color.gamma_multiply(0.6)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_max_width(300.0);
                            ui.horizontal(|ui| {
                                let icon = if t.color == red() {
                                    ic::WARNING
                                } else if t.color == green() {
                                    ic::CHECK_CIRCLE
                                } else {
                                    ic::INFO
                                };
                                ui.label(RichText::new(icon).color(t.color).size(18.0));
                                ui.add(
                                    egui::Label::new(RichText::new(&t.text).color(text())).wrap(),
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
            });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let l = self.lang;
        let mut close = false;
        let mut next: Option<Pending> = None;
        match &mut self.dialog {
            Dialog::None => return,
            Dialog::NewFolder(_) | Dialog::Rename(..) => {
                let rename = matches!(self.dialog, Dialog::Rename(..));
                let (id, name) = match &mut self.dialog {
                    Dialog::Rename(id, n) => (Some(*id), n),
                    Dialog::NewFolder(n) => (None, n),
                    _ => unreachable!(),
                };
                let _ = &name;
                let mut ok = false;
                let r = egui::Modal::new(egui::Id::unique("name")).show(ctx, |ui| {
                    ui.set_width(380.0);
                    ui.heading(if rename {
                        tr!(l, "Rename", "Umbenennen", "Yeniden adlandır")
                    } else {
                        tr!(l, "New folder", "Neuer Ordner", "Yeni klasör")
                    });
                    ui.add_space(8.0);
                    let te = ui.add(
                        egui::TextEdit::singleline(name)
                            .desired_width(f32::INFINITY)
                            .margin(Margin::symmetric(8, 6)),
                    );
                    // Check Enter before re-focusing: request_focus would clear lost_focus.
                    if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        ok = true;
                    } else {
                        te.request_focus();
                    }
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(tr!(l, "OK", "OK", "Tamam"))
                                        .color(Color32::WHITE),
                                )
                                .fill(violet()),
                            )
                            .clicked()
                        {
                            ok = true;
                        }
                        if ui.button(tr!(l, "Cancel", "Abbrechen", "İptal")).clicked() {
                            close = true;
                        }
                    });
                });
                if r.should_close() {
                    close = true;
                }
                if ok {
                    let name = name.trim().to_string();
                    let p = self.project.as_mut().unwrap();
                    let res = match id {
                        Some(id) => p.rename(id, &name),
                        None => p.new_dir(self.cwd, &name).map(|_| ()),
                    };
                    match res {
                        Ok(()) => close = true,
                        Err(e) => {
                            let m = e.to_string();
                            self.toasts.push(Toast {
                                text: m,
                                color: red(),
                                at: Instant::now(),
                            });
                        }
                    }
                }
            }
            Dialog::Hash {
                file,
                hashes,
                compare,
            } => {
                let r = egui::Modal::new(egui::Id::unique("hash")).show(ctx, |ui| {
                    ui.set_width(620.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ic::FINGERPRINT).size(22.0).color(cyan()));
                        ui.heading(tr!(l, "Checksums", "Prüfsummen", "Sağlama toplamları"));
                    });
                    ui.label(RichText::new(file.display().to_string()).color(weak()));
                    ui.add_space(10.0);
                    egui::Grid::new("hashes")
                        .num_columns(3)
                        .spacing(vec2(12.0, 8.0))
                        .show(ui, |ui| {
                            for (k, v) in [
                                ("SHA-256", &hashes.sha256),
                                ("SHA-1", &hashes.sha1),
                                ("MD5", &hashes.md5),
                                ("CRC32", &hashes.crc32),
                            ] {
                                ui.label(RichText::new(k).color(weak()).strong());
                                ui.label(RichText::new(v.as_str()).monospace().color(text()));
                                if ui
                                    .add(egui::Button::new(ic::COPY).frame(false))
                                    .on_hover_text(tr!(l, "Copy", "Kopieren", "Kopyala"))
                                    .clicked()
                                {
                                    ui.ctx().copy_text(v.clone());
                                }
                                ui.end_row();
                            }
                        });
                    ui.add_space(12.0);
                    ui.label(tr!(
                        l,
                        "Compare with a published checksum:",
                        "Mit veröffentlichter Prüfsumme vergleichen:",
                        "Yayımlanan sağlama toplamıyla karşılaştırın:"
                    ));
                    ui.add(
                        egui::TextEdit::singleline(compare)
                            .desired_width(f32::INFINITY)
                            .font(egui::TextStyle::Monospace)
                            .margin(Margin::symmetric(8, 6)),
                    );
                    if !compare.trim().is_empty() {
                        match hashes.matches(compare) {
                            Some(alg) => ui.label(
                                RichText::new(format!(
                                    "{}  {} {alg}",
                                    ic::SEAL_CHECK,
                                    tr!(l, "Match:", "Stimmt überein:", "Eşleşti:")
                                ))
                                .color(green())
                                .strong(),
                            ),
                            None => ui.label(
                                RichText::new(format!(
                                    "{}  {}",
                                    ic::WARNING,
                                    tr!(l, "No match", "Keine Übereinstimmung", "Eşleşme yok")
                                ))
                                .color(red())
                                .strong(),
                            ),
                        };
                    }
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(tr!(l, "Close", "Schließen", "Kapat")).clicked() {
                            close = true;
                        }
                    });
                });
                close |= r.should_close();
            }
            Dialog::Confirm(_) => {
                let mut choice = None;
                let r = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
                    ui.set_width(400.0);
                    ui.heading(tr!(
                        l,
                        "Discard unsaved changes?",
                        "Ungespeicherte Änderungen verwerfen?",
                        "Kaydedilmemiş değişiklikler atılsın mı?"
                    ));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(tr!(
                            l,
                            "Your changes to this image have not been saved yet.",
                            "Deine Änderungen an diesem Abbild sind noch nicht gespeichert.",
                            "Bu görüntüdeki değişiklikleriniz henüz kaydedilmedi."
                        ))
                        .color(weak()),
                    );
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(tr!(
                                        l,
                                        "Discard",
                                        "Verwerfen",
                                        "Değişiklikleri at"
                                    ))
                                    .color(Color32::WHITE),
                                )
                                .fill(red()),
                            )
                            .clicked()
                        {
                            choice = Some(true);
                        }
                        if ui.button(tr!(l, "Cancel", "Abbrechen", "İptal")).clicked() {
                            choice = Some(false);
                        }
                    });
                });
                if r.should_close() {
                    choice = Some(false);
                }
                if let Some(c) = choice
                    && let Dialog::Confirm(p) = std::mem::replace(&mut self.dialog, Dialog::None)
                    && c
                {
                    if let Some(pr) = &mut self.project {
                        pr.dirty = false;
                    }
                    next = Some(p);
                }
            }
            Dialog::About => {
                let r = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
                    ui.set_width(420.0);
                    ui.vertical_centered(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                        theme::logo(ui.painter(), r.center(), 28.0);
                        ui.label(RichText::new("open-iso-edit").size(22.0).strong());
                        ui.label(
                            RichText::new(format!(
                                "{} {}",
                                tr!(l, "Version", "Version", "Sürüm"),
                                env!("CARGO_PKG_VERSION")
                            ))
                            .color(weak()),
                        );
                        ui.add_space(8.0);
                        ui.label(tr!(
                            l,
                            "A fast, open-source disc image editor written in Rust.",
                            "Ein schneller Open-Source-Editor für Abbilder, geschrieben in Rust.",
                            "Rust ile yazılmış hızlı, açık kaynaklı disk görüntüsü düzenleyicisi."
                        ));
                        ui.label(
                            RichText::new("ISO 9660 · Joliet · Rock Ridge · UDF · El Torito")
                                .color(cyan())
                                .size(12.5),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(tr!(
                                l,
                                "Licensed under the MIT license",
                                "Lizenz: MIT",
                                "MIT lisansı ile lisanslanmıştır"
                            ))
                            .color(weak())
                            .size(12.0),
                        );
                        ui.add_space(10.0);
                        if ui.button(tr!(l, "Close", "Schließen", "Kapat")).clicked() {
                            close = true;
                        }
                    });
                });
                close |= r.should_close();
            }
        }
        if close {
            self.dialog = Dialog::None;
        }
        if let Some(p) = next {
            self.run_pending(p, ctx);
        }
    }
}

fn stat(ui: &mut egui::Ui, icon: &str, label: &str, value: &str) {
    let w = ui.available_width() - 20.0;
    egui::Frame::new()
        .fill(bg0().gamma_multiply(0.6))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(w);
            ui.label(
                RichText::new(format!("{icon}  {label}"))
                    .size(11.5)
                    .color(weak()),
            );
            ui.label(RichText::new(value).size(17.0).strong().color(text()));
        });
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
