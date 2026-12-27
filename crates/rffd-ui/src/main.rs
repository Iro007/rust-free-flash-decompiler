mod document;
mod views;

use document::{Action, Document, Group, Outcome, View};
use eframe::egui::{self, Color32, Context, Key, Modifiers, RichText, ViewportCommand};
use egui_file_dialog::{DialogState, FileDialog};
use rffd_core::CompressionKind;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};
use views::{Inspector, Preview};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180., 760.])
            .with_min_inner_size([920., 580.]),
        ..Default::default()
    };
    eframe::run_native("rffd", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

const MINT: Color32 = Color32::from_rgb(99, 226, 191);
const GOLD: Color32 = Color32::from_rgb(255, 196, 99);
const PANEL: Color32 = Color32::from_rgb(26, 33, 43);
const CANVAS: Color32 = Color32::from_rgb(17, 23, 32);

struct Job {
    label: &'static str,
    result: Receiver<Result<Outcome, String>>,
}

enum Confirm {
    Open(Option<PathBuf>),
    Close,
    Save,
}

struct App {
    doc: Option<Document>,
    group: Group,
    search: String,
    visible: Vec<u32>,
    inspector: Inspector,
    dialog: FileDialog,
    action: Option<Action>,
    confirm: Option<Confirm>,
    job: Option<Job>,
    codec: CompressionKind,
    version: u8,
    status: String,
    error: bool,
    exiting: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self::init(&cc.egui_ctx);
        if let Some(path) = std::env::args_os().nth(1) {
            app.run(&cc.egui_ctx, Action::Open, path.into());
        }
        app
    }

    fn init(ctx: &Context) -> Self {
        ctx.set_visuals(egui::Visuals::dark());
        ctx.style_mut(|style| {
            style.spacing.item_spacing = egui::vec2(8., 6.);
            style.spacing.button_padding = egui::vec2(11., 6.);
            style.spacing.interact_size.y = 27.;
            let v = &mut style.visuals;
            v.panel_fill = PANEL;
            v.window_fill = PANEL;
            v.extreme_bg_color = CANVAS;
            v.selection.bg_fill = Color32::from_rgb(30, 86, 82);
            v.selection.stroke.color = MINT;
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(42, 53, 68);
            v.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(202, 213, 228);
        });
        Self {
            doc: None,
            group: Group::All,
            search: String::new(),
            visible: Vec::new(),
            inspector: Inspector::default(),
            dialog: FileDialog::new(),
            action: None,
            confirm: None,
            job: None,
            codec: CompressionKind::None,
            version: 0,
            status: "Ready".into(),
            error: false,
            exiting: false,
        }
    }

    fn dirty(&self) -> bool {
        self.doc.as_ref().is_some_and(Document::dirty)
    }

    fn choose(&mut self, action: Action) {
        let mut dialog = FileDialog::new().title(action.label());
        if let Some(parent) = self.doc.as_ref().and_then(|d| d.path.parent()) {
            dialog = dialog.initial_directory(parent.to_owned());
        }
        match action {
            Action::Open | Action::Replace(..) => dialog.pick_file(),
            Action::Export | Action::Unpack => dialog.pick_directory(),
            Action::Save(..) => {
                dialog = dialog.default_file_name("edited.swf");
                dialog.save_file();
            }
            Action::WriteText(_) => {
                let name = if self.inspector.view == View::Source {
                    "source.as"
                } else {
                    "listing.txt"
                };
                dialog = dialog.default_file_name(name);
                dialog.save_file();
            }
            Action::Dump(tag, method) => {
                let name =
                    method.map_or_else(|| format!("tag-{tag}.bin"), |i| format!("method-{i}.bin"));
                dialog = dialog.default_file_name(&name);
                dialog.save_file();
            }
            Action::Svg(tag) => {
                dialog = dialog.default_file_name(&format!("shape-{tag}.svg"));
                dialog.save_file();
            }
        }
        self.dialog = dialog;
        self.action = Some(action);
    }

    fn open(&mut self, ctx: &Context, path: Option<PathBuf>) {
        if self.dirty() {
            self.confirm = Some(Confirm::Open(path));
        } else if let Some(path) = path {
            self.run(ctx, Action::Open, path);
        } else {
            self.choose(Action::Open);
        }
    }

    fn start(
        &mut self,
        ctx: &Context,
        label: &'static str,
        work: impl FnOnce() -> document::Result<Outcome> + Send + 'static,
    ) {
        let (tx, result) = mpsc::channel();
        let ctx = ctx.clone();
        let spawn = std::thread::Builder::new()
            .name(label.to_owned())
            .stack_size(8 << 20)
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .map_err(|_| "Could not process this input".to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()));
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
        match spawn {
            Ok(_) => self.job = Some(Job { label, result }),
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn run(&mut self, ctx: &Context, action: Action, path: PathBuf) {
        let editor = self.doc.as_ref().map(|d| d.editor.clone());
        self.start(ctx, action.label(), move || action.run(path, editor));
    }

    fn fail(&mut self, message: String) {
        self.status = message;
        self.error = true;
    }

    fn poll(&mut self, ctx: &Context) {
        let Some(job) = &self.job else { return };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("Worker stopped unexpectedly".into()),
            Err(TryRecvError::Empty) => return,
        };
        self.job = None;
        self.error = false;
        self.status = match result {
            Err(message) => {
                self.fail(message);
                return;
            }
            Ok(Outcome::Opened(doc)) => {
                self.codec = doc.editor.movie().header().compression;
                self.version = doc.editor.movie().header().version;
                ctx.send_viewport_cmd(ViewportCommand::Title(format!("{}  —  rffd", doc.title())));
                let status = doc.path.display().to_string();
                self.doc = Some(doc);
                self.inspector = Inspector::default();
                self.search.clear();
                self.group = Group::All;
                self.filter();
                status
            }
            Ok(Outcome::Replaced(editor)) => {
                if let Some(doc) = &mut self.doc {
                    doc.editor = editor;
                }
                self.filter();
                self.reload(ctx);
                "Replacement checked. Save a copy to publish your edits.".into()
            }
            Ok(Outcome::Message(message)) => message,
            Ok(Outcome::Image { pixels, stats }) => {
                self.inspector.preview =
                    Preview::Image(ctx.load_texture("artwork", pixels, Default::default()));
                stats
            }
            Ok(Outcome::Text { content, stats }) => {
                self.inspector.preview = Preview::listing(content);
                stats
            }
        };
    }

    fn filter(&mut self) {
        if let Some(doc) = &self.doc {
            self.visible = self.group.filter(&doc.editor, &self.search);
        }
    }

    fn reload(&mut self, ctx: &Context) {
        self.inspector.preview = Preview::Empty;
        let (Some(tag), Some(doc)) = (self.inspector.tag, self.doc.as_ref()) else {
            return;
        };
        let view = self.inspector.view;
        let clean = self.inspector.clean;
        if view != View::Hex {
            let editor = doc.editor.clone();
            self.start(ctx, "Preparing preview", move || {
                document::preview(editor, tag, view, clean)
            });
        }
    }

    fn show_modal(&mut self, ctx: &Context) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let mut proceed = false;
        let mut cancel = false;
        let modal = egui::Modal::new("confirm".into()).show(ctx, |ui| {
            ui.set_width(365.);
            let ok = if matches!(confirm, Confirm::Save) {
                ui.heading("Save a verified copy");
                ui.label("Choose a new file. Existing files will not be overwritten.");
                ui.horizontal(|ui| {
                    for kind in [
                        CompressionKind::None,
                        CompressionKind::Zlib,
                        CompressionKind::Lzma,
                    ] {
                        ui.selectable_value(&mut self.codec, kind, kind.as_magic());
                    }
                });
                let original = self
                    .doc
                    .as_ref()
                    .map_or(1, |d| d.editor.movie().header().version);
                let min = original.max(match self.codec {
                    CompressionKind::None => 1,
                    CompressionKind::Zlib => 6,
                    CompressionKind::Lzma => 13,
                });
                self.version = self.version.max(min);
                ui.horizontal(|ui| {
                    ui.label("SWF version");
                    ui.add(egui::DragValue::new(&mut self.version).range(min..=u8::MAX));
                });
                if self.version > original {
                    ui.colored_label(
                        GOLD,
                        "Upgrading can change script behavior and tag numbering.",
                    );
                }
                "Choose location"
            } else {
                ui.heading("Discard unsaved edits?");
                ui.label("Cancel to keep editing or save a copy first.");
                "Discard edits"
            };
            ui.separator();
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                proceed = ui.button(RichText::new(ok).strong()).clicked();
            });
        });
        if proceed {
            match confirm {
                Confirm::Save => self.choose(Action::Save(self.codec, self.version)),
                Confirm::Open(Some(path)) => self.run(ctx, Action::Open, path),
                Confirm::Open(None) => self.choose(Action::Open),
                Confirm::Close => {
                    self.exiting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        } else if !cancel && !modal.should_close() {
            self.confirm = Some(confirm);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl App {
    fn idle(&self) -> bool {
        self.job.is_none() && self.confirm.is_none() && self.action.is_none()
    }

    fn draw(&mut self, ctx: &Context) {
        self.poll(ctx);
        if !self.exiting
            && ctx.input(|i| i.viewport().close_requested())
            && (self.dirty() || self.job.is_some())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if self.idle() {
                self.confirm = Some(Confirm::Close);
            }
        }
        if self.idle() {
            if let Some(path) =
                ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone()))
            {
                self.open(ctx, Some(path));
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
                self.open(ctx, None);
            } else if self.doc.is_some()
                && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S))
            {
                self.confirm = Some(Confirm::Save);
            }
        }
        egui::TopBottomPanel::top("actions").show(ctx, |ui| {
            ui.add_enabled_ui(self.idle(), |ui| self.toolbar(ui));
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(28.);
                if let Some(job) = &self.job {
                    ui.spinner();
                    ui.label(job.label);
                } else {
                    let color = if self.error { GOLD } else { MINT };
                    ui.colored_label(color, if self.error { "Error" } else { "Ready" });
                    ui.add(egui::Label::new(&self.status).truncate())
                        .on_hover_text(&self.status);
                }
            });
        });
        if self.doc.is_some() {
            egui::SidePanel::left("tags")
                .width_range(252.0..=480.0)
                .default_width(306.)
                .show(ctx, |ui| {
                    ui.add_enabled_ui(self.idle(), |ui| self.sidebar(ui));
                });
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(18))
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.idle(), |ui| self.workspace(ui));
            });
        self.show_modal(ctx);
        if self.action.is_some() {
            self.dialog.update(ctx);
            if let Some(path) = self.dialog.take_picked() {
                if let Some(action) = self.action.take() {
                    self.run(ctx, action, path);
                }
            } else if matches!(
                self.dialog.state(),
                DialogState::Cancelled | DialogState::Closed
            ) {
                self.action = None;
            }
        }
    }
}
