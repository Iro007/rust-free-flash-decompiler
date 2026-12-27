use super::{Action, App, Confirm, GOLD, Group, MINT, PANEL, View};
use crate::document::{Document, may_have_scripts};
use eframe::egui::{self, Align, Layout, RichText, ScrollArea, Sense, TextEdit, Ui};
use rffd_core::{Replacement, tag_code_name};
use std::{fmt::Write as _, sync::Arc};

#[derive(Default)]
pub(super) enum Preview {
    #[default]
    Empty,
    Image(egui::TextureHandle),
    Text {
        content: Arc<str>,
        lines: Vec<usize>,
    },
}

impl Preview {
    pub fn listing(content: Arc<str>) -> Self {
        let lines = std::iter::once(0)
            .chain(content.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self::Text { content, lines }
    }
}

#[derive(Default)]
pub(super) struct Inspector {
    pub tag: Option<usize>,
    pub view: View,
    pub clean: bool,
    pub preview: Preview,
    method: usize,
    by_method: bool,
}

fn bytes(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.2} MiB", n as f64 / 1048576.)
    } else if n >= 1024 {
        format!("{:.1} KiB", n as f64 / 1024.)
    } else {
        format!("{n} B")
    }
}

fn accent(ui: &mut Ui, label: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(label).strong().color(PANEL)).fill(MINT))
}

fn mark(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 6., MINT);
    for (i, length) in [0.58, 0.42, 0.24].into_iter().enumerate() {
        let top = rect.min + egui::vec2(0.21, 0.24 + i as f32 * 0.21) * size;
        painter.rect_filled(
            egui::Rect::from_min_size(top, egui::vec2(length, 0.12) * size),
            1.,
            PANEL,
        );
    }
}

impl App {
    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.set_min_height(49.);
            mark(ui, 27.);
            ui.label(RichText::new("rffd").size(21.).strong());
            ui.separator();
            if ui.button("Open…").on_hover_text("Ctrl+O").clicked() {
                self.open(ui.ctx(), None);
            }
            let Some(doc) = &self.doc else { return };
            let dirty = doc.dirty();
            let title = doc.title();
            let count = doc.editor.changes().len();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if accent(ui, "Save copy…").on_hover_text("Ctrl+S").clicked() {
                    self.confirm = Some(Confirm::Save);
                }
                let hint = "Save or revert staged edits before bulk export";
                if ui
                    .add_enabled(!dirty, egui::Button::new("Unpack…"))
                    .on_disabled_hover_text(hint)
                    .clicked()
                {
                    self.choose(Action::Unpack);
                }
                if ui
                    .add_enabled(!dirty, egui::Button::new("Export all…"))
                    .on_disabled_hover_text(hint)
                    .clicked()
                {
                    self.choose(Action::Export);
                }
                if dirty {
                    ui.colored_label(GOLD, format!("{count} staged"));
                }
                ui.add(egui::Label::new(RichText::new(&title).strong()).truncate())
                    .on_hover_text(title);
            });
        });
    }

    pub(super) fn sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(9.);
        let mut changed = false;
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.inspector.tag.is_none(), "Overview")
                .clicked()
            {
                self.inspector = Inspector::default();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.weak(format!("{} tags", self.visible.len()));
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            changed |= ui
                .add(
                    TextEdit::singleline(&mut self.search)
                        .hint_text("Name, code or #index")
                        .desired_width((ui.available_width() - 48.).max(100.)),
                )
                .changed();
            if ui.small_button("Clear").clicked() {
                self.search.clear();
                changed = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            ui.spacing_mut().button_padding.x = 6.;
            for (group, name) in [
                (Group::All, "All"),
                (Group::Code, "Scripts"),
                (Group::Art, "Art"),
                (Group::Data, "Data"),
                (Group::Edited, "Edits"),
            ] {
                changed |= ui.selectable_value(&mut self.group, group, name).changed();
            }
        });
        if changed {
            self.filter();
        }
        ui.separator();
        let Some(doc) = &self.doc else { return };
        if self.visible.is_empty() {
            ui.weak("No matching records");
        }
        let mut select = None;
        ScrollArea::vertical()
            .id_salt(("records", self.group as u8))
            .auto_shrink([false; 2])
            .show_rows(ui, 24., self.visible.len(), |ui, range| {
                for row in range {
                    let index = self.visible[row] as usize;
                    let Ok((code, data)) = doc.editor.payload(index) else {
                        continue;
                    };
                    let selected = self.inspector.tag == Some(index);
                    let (rect, response) = ui
                        .allocate_exact_size(egui::vec2(ui.available_width(), 24.), Sense::click());
                    let painter = ui.painter();
                    if selected || response.hovered() {
                        painter.rect_filled(
                            rect,
                            4.,
                            if selected {
                                ui.visuals().selection.bg_fill
                            } else {
                                ui.visuals().widgets.hovered.weak_bg_fill
                            },
                        );
                    }
                    let label = if doc.editor.changed(index) {
                        GOLD
                    } else if selected {
                        MINT
                    } else {
                        ui.visuals().text_color()
                    };
                    let id = format!("#{index}");
                    painter.text(
                        rect.left_center() + egui::vec2(5., 0.),
                        egui::Align2::LEFT_CENTER,
                        &id,
                        egui::FontId::monospace(11.),
                        if doc.editor.changed(index) {
                            GOLD
                        } else {
                            ui.visuals().weak_text_color()
                        },
                    );
                    painter.text(
                        rect.left_center() + egui::vec2(66., 0.),
                        egui::Align2::LEFT_CENTER,
                        tag_code_name(code),
                        egui::FontId::proportional(13.),
                        label,
                    );
                    if response.clicked() {
                        select = Some((index, View::for_tag(code, data)));
                    }
                    response.on_hover_text(format!(
                        "{}   /   code {code}   /   {}",
                        tag_code_name(code),
                        bytes(data.len() as u64)
                    ));
                }
            });
        if let Some((index, view)) = select {
            self.inspector = Inspector {
                tag: Some(index),
                view,
                clean: self.inspector.clean,
                ..Default::default()
            };
            self.reload(ui.ctx());
        }
    }

    pub(super) fn workspace(&mut self, ui: &mut Ui) {
        let Some(doc) = &self.doc else {
            ui.add_space((ui.available_height() * 0.27).max(12.));
            ui.vertical_centered(|ui| {
                mark(ui, 48.);
                ui.add_space(12.);
                ui.label(RichText::new("Inspect a Flash movie").size(26.).strong());
                ui.weak("Drop a SWF here or open one from disk. Scripts are not executed.");
                ui.add_space(10.);
                if accent(ui, "Open movie…").clicked() {
                    self.choose(Action::Open);
                }
                ui.add_space(8.);
                ui.monospace("FWS    /    CWS    /    ZWS");
            });
            return;
        };
        let Some(index) = self.inspector.tag else {
            if let Some(name) = overview(ui, doc) {
                self.group = Group::All;
                self.search = format!("={name}");
                self.filter();
            }
            return;
        };
        let Ok((code, payload)) = doc.editor.payload(index) else {
            return;
        };
        let staged = doc.editor.changed(index);
        let kind = Replacement::for_code(code);
        let mut action = None;
        let mut revert = false;
        ui.horizontal_wrapped(|ui| {
            ui.heading(tag_code_name(code));
            ui.monospace(format!(
                "#{index}    code {code}    {}",
                bytes(payload.len() as u64)
            ));
            if staged {
                ui.colored_label(GOLD, "Staged");
            }
        });
        ui.horizontal_wrapped(|ui| {
            if kind == Some(Replacement::Abc) {
                ui.checkbox(&mut self.inspector.by_method, "Method #");
                ui.add_enabled(
                    self.inspector.by_method,
                    egui::DragValue::new(&mut self.inspector.method).range(0..=1_000_000),
                );
            }
            let method = self.inspector.by_method.then_some(self.inspector.method);
            if ui.button("Extract item…").clicked() {
                action = Some(Action::Dump(index, method));
            }
            if kind == Some(Replacement::Shape) && ui.button("Export SVG…").clicked() {
                action = Some(Action::Svg(index));
            }
            if let Some(kind) = kind {
                let hint = match kind {
                    Replacement::Binary => "Raw binary data",
                    Replacement::Image => "PNG, GIF or JPEG",
                    Replacement::Shape => "DefineShape payload of the same version",
                    Replacement::Actions => "AVM1 bytecode ending with ActionEnd",
                    Replacement::Abc if method.is_some() => {
                        "Method bytecode only, using the current ABC pool"
                    }
                    Replacement::Abc => "Entire ABC file",
                };
                if ui.button("Replace…").on_hover_text(hint).clicked() {
                    action = Some(Action::Replace(index, method));
                }
            }
            if staged {
                revert = ui.button("Revert tag").clicked();
            }
        });
        ui.separator();
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            let view = &mut self.inspector.view;
            if may_have_scripts(code, payload) {
                refresh |= ui
                    .selectable_value(view, View::Source, "ActionScript")
                    .changed();
                refresh |= ui.selectable_value(view, View::Pcode, "P-code").changed();
            }
            if Group::Art.matches(code, false) {
                refresh |= ui.selectable_value(view, View::Art, "Preview").changed();
            }
            refresh |= ui.selectable_value(view, View::Hex, "Hex").changed();
            if *view == View::Source {
                refresh |= ui
                    .checkbox(&mut self.inspector.clean, "Deobfuscate")
                    .changed();
            }
            if !refresh && let Preview::Text { content, .. } = &self.inspector.preview {
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(content.to_string());
                }
                if ui.small_button("Save listing…").clicked() {
                    action = Some(Action::WriteText(content.clone()));
                }
            }
        });
        ui.separator();
        if revert {
            if let Some(doc) = &mut self.doc {
                doc.editor.revert(index);
            }
            self.filter();
            self.status = format!("Reverted tag #{index}");
            self.error = false;
            refresh = true;
        } else if let Some(action) = action {
            self.choose(action);
        } else if !refresh {
            ui.push_id((index, self.inspector.view as u8), |ui| {
                if self.inspector.view == View::Hex {
                    hex(ui, payload);
                } else {
                    self.inspector.preview.draw(ui, self.job.is_some());
                }
            });
        }
        if refresh {
            self.reload(ui.ctx());
        }
    }
}

fn overview(ui: &mut Ui, doc: &Document) -> Option<&'static str> {
    let movie = doc.editor.movie();
    let h = movie.header();
    ui.label(RichText::new("MOVIE OVERVIEW").strong().color(MINT));
    ui.add(egui::Label::new(RichText::new(doc.title()).size(23.).strong()).truncate());
    ui.add_space(5.);
    egui::Grid::new("movie")
        .num_columns(2)
        .spacing([32., 8.])
        .show(ui, |ui| {
            for (key, value) in [
                (
                    "Format",
                    format!(
                        "{}  ·  SWF {}  ·  {:?}",
                        h.compression.as_magic(),
                        h.version,
                        h.avm_kind
                    ),
                ),
                (
                    "Stage",
                    format!("{} × {} px", h.stage_width_px, h.stage_height_px),
                ),
                (
                    "Timeline",
                    format!("{} frames at {} fps", h.num_frames, h.frame_rate),
                ),
                (
                    "Size",
                    format!(
                        "{} on disk  ·  {} decoded",
                        bytes(h.file_size),
                        bytes(h.uncompressed_length.into())
                    ),
                ),
            ] {
                ui.weak(key);
                ui.label(value);
                ui.end_row();
            }
        });
    ui.add_space(12.);
    ui.separator();
    ui.heading("Original tag counts");
    ui.weak("Choose a type to filter the tag list.");
    let mut selected = None;
    ScrollArea::vertical().show(ui, |ui| {
        for &(name, count) in &doc.histogram {
            ui.horizontal(|ui| {
                if ui
                    .add_sized([190., 24.], egui::Button::new(name).frame(false))
                    .clicked()
                {
                    selected = Some(name);
                }
                let fraction = count as f32 / movie.tags().len() as f32;
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .desired_width((ui.available_width() - 85.).max(10.))
                        .desired_height(6.)
                        .fill(MINT),
                );
                ui.monospace(count.to_string());
            });
        }
    });
    selected
}

fn hex(ui: &mut Ui, data: &[u8]) {
    if data.is_empty() {
        ui.weak("Empty payload");
        return;
    }
    ui.monospace("OFFSET     00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F   ASCII");
    ScrollArea::both().show_rows(ui, 16., data.len().div_ceil(16), |ui, rows| {
        for i in rows {
            let chunk = &data[i * 16..(i * 16 + 16).min(data.len())];
            let mut text = format!("{:08X}   ", i * 16);
            for b in chunk {
                let _ = write!(text, "{b:02X} ");
            }
            text.push_str(&" ".repeat((16 - chunk.len()) * 3 + 2));
            text.extend(chunk.iter().map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    char::from(b)
                } else {
                    '.'
                }
            }));
            ui.monospace(text);
        }
    });
}

impl Preview {
    fn draw(&self, ui: &mut Ui, busy: bool) {
        match self {
            Self::Empty if !busy => {
                ui.weak("No preview. Select Hex to inspect the raw payload.");
            }
            Self::Empty => {
                ui.spinner();
            }
            Self::Image(texture) => {
                let size = texture.size_vec2();
                let scale = (ui.available_width() / size.x)
                    .min(ui.available_height() / size.y)
                    .min(5.);
                ui.centered_and_justified(|ui| {
                    ui.image((texture.id(), size * scale.max(0.01)));
                });
            }
            Self::Text { content, lines } => {
                ScrollArea::both().show_rows(ui, 16., lines.len(), |ui, rows| {
                    for i in rows {
                        let end = lines.get(i + 1).copied().unwrap_or(content.len());
                        let line = content[lines[i]..end].trim_end();
                        let excerpt = if line.len() > 4096 {
                            &line[..line.floor_char_boundary(4096)]
                        } else {
                            line
                        };
                        let color = if line.trim_start().starts_with("//") {
                            MINT
                        } else {
                            ui.visuals().text_color()
                        };
                        let suffix = if line.len() > excerpt.len() {
                            " […]"
                        } else {
                            ""
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{:>5}   {excerpt}{suffix}", i + 1))
                                    .monospace()
                                    .color(color),
                            )
                            .extend(),
                        );
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Outcome;

    #[test]
    fn renders_without_a_window_or_gpu() {
        let ctx = egui::Context::default();
        let mut app = App::init(&ctx);
        let frame = ctx.run(Default::default(), |ctx| app.draw(ctx));
        assert!(!frame.shapes.is_empty());
        let listing = Preview::listing("α\n\nfinal".into());
        let frame = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                listing.draw(ui, false);
                hex(ui, &[0xff; 17]);
            });
        });
        assert!(!frame.shapes.is_empty());
    }

    #[test]
    fn worker_completion_updates_status() -> crate::document::Result<()> {
        let ctx = egui::Context::default();
        let mut app = App::init(&ctx);
        app.start(&ctx, "Test", || {
            Ok(Outcome::Message("Ready to save".into()))
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let job = app.job.as_mut().ok_or("no worker")?;
        tx.send(job.result.recv_timeout(std::time::Duration::from_secs(5))?)?;
        job.result = rx;
        app.poll(&ctx);
        assert!(app.idle());
        assert_eq!(app.status, "Ready to save");
        Ok(())
    }
}
