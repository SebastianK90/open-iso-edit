//! Drives the real UI without a window: feeds egui input events and reads back the drawn text.

use super::*;
use crate::strings::STRINGS;
use egui::{Event, PointerButton, RawInput, Shape, ViewportCommand, ViewportEvent, ViewportId};

struct Ui {
    ctx: egui::Context,
    app: App,
    size: egui::Vec2,
    /// Draw pixels? Slow, so tests that only need the layout turn it off.
    paint: bool,
    painter: crate::soft::Painter,
    /// Text drawn in the last frame and where.
    texts: Vec<(String, egui::Rect)>,
    commands: Vec<ViewportCommand>,
}

#[derive(Debug)]
struct Dropped(PathBuf);
impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        unreachable!("the app reads dropped files itself")
    }
}

impl Ui {
    fn new(lang: Lang) -> Ui {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, None);
        app.lang = lang;
        let mut ui = Ui {
            ctx,
            app,
            size: vec2(1100.0, 700.0),
            paint: true,
            painter: Default::default(),
            texts: vec![],
            commands: vec![],
        };
        ui.settle();
        ui
    }

    /// With an unchanged image open: /docs/a.txt, /b.bin, /setup.exe
    fn with_project(lang: Lang) -> Ui {
        let mut ui = Ui::new(lang);
        let mut p = Project::new();
        let docs = p.new_dir(ROOT, "docs").unwrap();
        for (dir, name) in [(docs, "a.txt"), (ROOT, "b.bin"), (ROOT, "setup.exe")] {
            let node = isocore::project::file_node(name, 0, 0, isocore::Source::None);
            p.push(dir, node);
        }
        p.dirty = false;
        ui.app.set_project(p, Some("disc.iso".into()));
        ui.settle();
        ui
    }

    /// One frame, drawn into pixels like the real window does.
    fn frame(&mut self, mut raw: RawInput) -> Vec<u32> {
        raw.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size));
        let app = &mut self.app;
        let mut out = self.ctx.run_ui(raw, |ui| app.ui(ui));
        fn collect(s: &Shape, v: &mut Vec<(String, egui::Rect)>) {
            match s {
                Shape::Vec(s) => s.iter().for_each(|s| collect(s, v)),
                Shape::Text(t) => v.push((t.galley.text().into(), t.visual_bounding_rect())),
                _ => {}
            }
        }
        self.texts.clear();
        out.shapes
            .iter()
            .for_each(|s| collect(&s.shape, &mut self.texts));
        if let Some(vo) = out.viewport_output.remove(&ViewportId::ROOT) {
            self.commands.extend(vo.commands);
        }
        self.painter.set(&out.textures_delta);
        let prims = self
            .ctx
            .tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
        let (w, h) = (self.size.x as usize, self.size.y as usize);
        let mut px = vec![0; w * h];
        if self.paint {
            self.painter
                .paint(&mut px, w, h, out.pixels_per_point, &prims);
        }
        self.painter.free(&out.textures_delta);
        out.textures_delta.clear();
        px
    }

    /// A few empty frames: egui needs them to size new windows and dialogs.
    fn settle(&mut self) {
        for _ in 0..3 {
            self.frame(RawInput::default());
        }
    }

    fn events(&mut self, events: Vec<Event>) {
        self.frame(RawInput {
            events,
            ..Default::default()
        });
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.events(vec![Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            }]);
        }
        self.settle();
    }

    fn shows(&self, text: &str) -> bool {
        self.texts.iter().any(|(t, _)| t.contains(text))
    }

    /// Click the text drawn last (topmost) that is exactly `text`.
    fn click(&mut self, text: &str) {
        let found = self.texts.iter().rev().find(|(t, _)| t == text);
        let pos = found
            .unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts))
            .1
            .center();
        self.events(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.events(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.settle();
    }

    fn drop_files(&mut self, paths: &[PathBuf]) {
        let files = paths.iter().map(|p| Arc::new(Dropped(p.clone())) as _);
        self.frame(RawInput {
            dropped_files: files.collect(),
            ..Default::default()
        });
    }

    /// The user closes the window. Returns whether it may close.
    fn close_window(&mut self) -> bool {
        self.commands.clear();
        let mut raw = RawInput::default();
        let vp = raw.viewports.entry(ViewportId::ROOT).or_default();
        vp.events.push(ViewportEvent::Close);
        self.frame(raw);
        let closes = !self.commands.contains(&ViewportCommand::CancelClose);
        self.settle();
        closes
    }

    fn wait_for_job(&mut self) {
        let start = Instant::now();
        while self.app.busy() {
            assert!(start.elapsed().as_secs() < 30, "job hangs");
            std::thread::sleep(Duration::from_millis(5));
            self.settle();
        }
    }

    fn names(&self) -> Vec<String> {
        let p = self.app.project.as_ref().unwrap();
        let kids = p.sorted_children(ROOT);
        kids.iter().map(|&c| p.node(c).name.clone()).collect()
    }

    fn select(&mut self, name: &str) {
        let p = self.app.project.as_ref().unwrap();
        self.app.selection = [p.child_named(ROOT, name).unwrap()].into();
    }
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("open-iso-edit-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn unsaved_changes_are_not_lost_without_asking() {
    for lang in Lang::ALL {
        let (cancel, discard) = (tr!(lang, "Cancel"), tr!(lang, "Discard"));
        let mut ui = Ui::with_project(lang);
        assert!(ui.close_window(), "nothing changed: no question");

        ui.select("b.bin");
        ui.key(Key::Delete, Modifiers::NONE);
        assert_eq!(ui.names(), ["docs", "setup.exe"]);
        assert!(!ui.close_window());
        ui.click(cancel);
        assert!(!ui.shows(discard), "dialog is still open");
        assert_eq!(ui.names(), ["docs", "setup.exe"]);

        // Ctrl+N asks too, and only replaces the project after "Discard".
        ui.key(Key::N, Modifiers::COMMAND);
        assert_eq!(ui.names(), ["docs", "setup.exe"]);
        ui.click(discard);
        assert!(ui.names().is_empty());

        ui.app.project.as_mut().unwrap().dirty = true;
        assert!(!ui.close_window());
        ui.commands.clear();
        ui.click(discard);
        assert!(ui.commands.contains(&ViewportCommand::Close));
        assert!(ui.close_window());
    }
}

#[test]
fn rename_with_the_keyboard() {
    let mut ui = Ui::with_project(Lang::En);
    let rename = |ui: &mut Ui, to: &str| {
        ui.key(Key::A, Modifiers::COMMAND);
        ui.events(vec![Event::Text(to.into())]);
        ui.key(Key::Enter, Modifiers::NONE);
    };
    ui.select("b.bin");
    ui.key(Key::F2, Modifiers::NONE);
    assert!(ui.shows("Rename"));

    // A name that is taken keeps the dialog open and says why.
    rename(&mut ui, "docs");
    assert!(ui.shows("already exists"));
    assert!(matches!(ui.app.dialog, Dialog::Rename(..)));
    assert!(!ui.app.dirty());

    rename(&mut ui, "c.bin");
    assert!(matches!(ui.app.dialog, Dialog::None));
    assert_eq!(ui.names(), ["docs", "c.bin", "setup.exe"]);
    assert!(ui.app.dirty());

    // Delete while typing edits the text, not the image.
    ui.key(Key::F2, Modifiers::NONE);
    ui.key(Key::Delete, Modifiers::NONE);
    ui.key(Key::Escape, Modifiers::NONE);
    assert_eq!(ui.names(), ["docs", "c.bin", "setup.exe"]);
}

#[test]
fn drop_files_and_open_a_dropped_image() {
    let d = tmp("drop");
    std::fs::write(d.join("new.txt"), b"new").unwrap();
    let mut ui = Ui::with_project(Lang::En);
    ui.drop_files(&[d.join("new.txt"), d.join("missing.txt")]);
    ui.wait_for_job();
    assert_eq!(ui.names(), ["docs", "b.bin", "new.txt", "setup.exe"]);
    assert!(ui.app.dirty());
    assert!(ui.shows("missing.txt"), "the failed file is reported");

    // Save what is open, then drop that image on the start page.
    let iso = d.join("out.iso");
    let p = ui.app.project.as_ref().unwrap();
    isocore::writer::write_iso(p, &iso, Default::default(), &Progress::default()).unwrap();
    let mut ui = Ui::new(Lang::En);
    ui.drop_files(std::slice::from_ref(&iso));
    ui.wait_for_job();
    assert!(ui.names().contains(&"new.txt".into()));
    assert!(!ui.app.dirty());
    assert!(ui.shows("out.iso"));
    assert_eq!(ui.app.recent.first(), Some(&iso));

    // A broken image leaves the open one alone.
    std::fs::write(d.join("bad.iso"), vec![0u8; 100_000]).unwrap();
    let ctx = ui.ctx.clone();
    ui.app.open_path(d.join("bad.iso"), &ctx);
    ui.wait_for_job();
    assert!(ui.names().contains(&"new.txt".into()));
    assert_eq!(ui.app.file, Some(iso));
    std::fs::remove_dir_all(&d).unwrap();
}

/// A finished job may replace the project, so edits made meanwhile would be lost.
#[test]
fn no_edits_while_a_job_runs() {
    let mut ui = Ui::with_project(Lang::En);
    let before = ui.names();
    let (finish, wait) = channel::<()>();
    ui.app.job = Some(spawn(
        (row!("Extracting"), String::new()),
        &ui.ctx,
        move |_| {
            let _ = wait.recv();
            Done::Cancelled
        },
    ));
    ui.select("b.bin");
    ui.key(Key::Delete, Modifiers::NONE);
    ui.key(Key::N, Modifiers::COMMAND);
    ui.drop_files(&["x.txt".into()]);
    ui.settle();
    assert!(ui.shows("Please wait until the current task has finished"));
    assert_eq!(ui.names(), before);
    assert!(!ui.app.dirty());

    finish.send(()).unwrap();
    ui.wait_for_job();
    assert!(ui.shows("Cancelled"));
    ui.key(Key::Delete, Modifiers::NONE);
    assert_eq!(ui.names(), ["docs", "setup.exe"]);
}

#[test]
fn every_screen_draws_in_all_languages() {
    let check = |ui: &mut Ui, row: &Row| {
        for lang in Lang::ALL {
            ui.app.lang = lang;
            ui.settle();
            let px = ui.frame(RawInput::default());
            let yes = row[lang as usize];
            assert!(px.iter().any(|&p| p != px[0]), "{yes}: blank screen");
            assert!(ui.shows(yes), "{yes}: {:?}", ui.texts);
            let other = ui
                .texts
                .iter()
                .find(|(t, _)| t != yes && row.contains(&t.as_str()));
            assert!(other.is_none(), "{lang:?}: {other:?}");
        }
    };
    check(
        &mut Ui::new(Lang::En),
        row!("Create, edit, extract and burn disc images. Fast."),
    );
    let mut ui = Ui::with_project(Lang::En);
    check(&mut ui, row!("FOLDERS"));
    ui.app.filter = "a.txt".into();
    ui.settle();
    assert!(ui.shows("a.txt") && !ui.shows("b.bin"));
    let hash = Dialog::Hash {
        file: "disc.iso".into(),
        hashes: Hashes::default(),
        compare: "abc".into(),
    };
    for (dialog, row) in [
        (Dialog::NewFolder("x".into()), row!("Cancel")),
        (Dialog::Rename(1, "x".into()), row!("Cancel")),
        (hash, row!("No match")),
        (Dialog::Confirm(Pending::New), row!("Discard")),
        (Dialog::About, row!("Licensed under the MIT license")),
    ] {
        ui.app.dialog = dialog;
        check(&mut ui, row);
    }
}

#[test]
fn language_menu_switches_and_remembers() {
    let mut ui = Ui::with_project(Lang::En);
    for lang in Lang::ALL.into_iter().rev() {
        ui.click(&format!(
            "{}  {}  {}",
            ic::TRANSLATE,
            ui.app.lang.name(),
            ic::CARET_DOWN
        ));
        for l in Lang::ALL {
            assert!(ui.shows(l.name()), "{} is not in the menu", l.name());
        }
        ui.click(lang.name());
        assert!(ui.app.lang == lang && ui.shows(tr!(lang, "FOLDERS")));
        assert_eq!(Lang::load(), lang);
    }
}

#[test]
fn translations_are_complete() {
    for (i, row) in STRINGS.iter().enumerate() {
        let values = row[0].matches("{}").count();
        for text in row {
            assert!(!text.trim().is_empty(), "missing: {row:?}");
            assert_eq!(text.matches("{}").count(), values, "{text:?}");
        }
        assert!(
            STRINGS[..i].iter().all(|r| r[0] != row[0]),
            "twice: {row:?}"
        );
    }
}

/// Labels differ in length per language: from the default window width up, the toolbar must
/// leave room for the search box.
#[test]
fn toolbar_fits_in_all_languages() {
    for lang in Lang::ALL {
        let hint = tr!(lang, "Search…");
        let mut ui = Ui::with_project(lang);
        ui.paint = false;
        let mut hint_width = |width: f32| {
            ui.size.x = width;
            ui.settle();
            let found = ui.texts.iter().find(|(t, _)| t.contains(hint));
            found.expect("search box").1.width()
        };
        let full = hint_width(2000.0);
        for width in (924..1700).step_by(32) {
            let w = hint_width(width as f32);
            assert!(w >= full, "{lang:?}, {width} px wide: search box cut off");
        }
    }
}

/// The embedded fonts only hold the characters we use: a new icon or special character that
/// is missing there would show up as an empty box.
#[test]
fn fonts_have_every_icon_and_character() {
    let ui = Ui::new(Lang::En);
    let src = include_str!("app.rs");
    let font = egui::FontId::proportional(14.0);
    let missing = |s: &str| ui.ctx.fonts_mut(|f| !f.has_glyphs(&font, s));
    let mut icons = 0;
    for rest in src
        .split([' ', '(', '&'])
        .filter_map(|w| w.strip_prefix("ic::"))
    {
        let end = rest.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'));
        let name = &rest[..end.unwrap_or(rest.len())];
        let Some((_, icon)) = ic::ICONS.iter().find(|(n, _)| *n == name) else {
            panic!("unknown icon {name:?}")
        };
        assert!(!missing(icon), "icon {name} is not in Phosphor.subset.ttf");
        icons += 1;
    }
    assert!(icons > 30, "only found {icons} icons");
    let texts = [src, include_str!("i18n.rs"), include_str!("strings.rs")];
    let code = texts
        .iter()
        .flat_map(|s| s.lines())
        .filter(|l| !l.trim_start().starts_with("//"));
    let mut boxes: Vec<char> = code.flat_map(str::chars).collect();
    // ● only appears in the window title, which the system draws.
    boxes.retain(|&c| !c.is_ascii() && c != '●' && missing(&c.to_string()));
    assert!(boxes.is_empty(), "no glyph for {boxes:?}");
}
