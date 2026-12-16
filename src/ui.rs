mod categorization;
mod theme;

use crate::index::{
    CategorizationPreview, File, Index, MoveCandidate, PAGE, Preview, View, display_path,
};
use anyhow::Result;
use categorization::Categorization;
use eframe::egui::{self, Align, Layout, Margin, RichText, Ui};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};
use theme::{Icon, accent, card, emphasis, muted, palette};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Folders,
    Rules,
    Cleanup,
    Categorization,
}

impl Section {
    const ITEMS: [(Self, &'static str, Icon); 4] = [
        (Self::Folders, "Katalogi", Icon::Folder),
        (Self::Rules, "Reguły", Icon::Rules),
        (Self::Cleanup, "Sprzątanie", Icon::Trash),
        (Self::Categorization, "Kategoryzowanie", Icon::Categorize),
    ];
}

enum Command {
    AddRoot(PathBuf),
    RemoveRoot(String),
    SetRule {
        original: Option<String>,
        ext: String,
        days: i64,
    },
    RemoveRule(String),
    SaveMoveRule {
        id: Option<i64>,
        root: String,
        extension: String,
        destination: PathBuf,
    },
    RemoveMoveRule(i64),
    Scan,
    Preview {
        page: usize,
        as_of: Option<i64>,
    },
    Recycle(Vec<File>, usize),
    CategorizationPreview(usize),
    Categorize(Vec<MoveCandidate>, usize),
}

enum Event {
    Progress(String),
    Finished(Result<Reply>),
    Updated(View),
}

#[derive(Default)]
struct Reply {
    view: Option<View>,
    preview: Option<Preview>,
    message: Option<String>,
    rule_edit_completed: bool,
    categorization_preview: Option<CategorizationPreview>,
    move_rule_saved: bool,
}

fn perform(
    index: &mut Index,
    command: Command,
    progress: impl Fn(String),
    cancelled: Arc<AtomicBool>,
) -> Result<Reply> {
    let mut reply = Reply::default();
    match command {
        Command::AddRoot(path) => {
            index.add_root(&path)?;
            reply.message = Some("Zapisano katalog.".into());
        }
        Command::RemoveRoot(path) => {
            index.remove_root(&path)?;
            reply.message = Some("Usunięto katalog z indeksu.".into());
        }
        Command::SetRule {
            original,
            ext,
            days,
        } => {
            if let Some(original) = original {
                index.edit_rule(&original, &ext, days)?;
                reply.rule_edit_completed = true;
            } else {
                index.set_rule(&ext, days)?;
            }
            reply.message = Some("Zapisano regułę.".into());
        }
        Command::RemoveRule(ext) => {
            index.remove_rule(&ext)?;
            reply.message = Some("Usunięto regułę.".into());
        }
        Command::SaveMoveRule {
            id,
            root,
            extension,
            destination,
        } => {
            index.save_move_rule(id, &root, &extension, &destination)?;
            reply.move_rule_saved = true;
            reply.message = Some("Zapisano regułę kategoryzowania.".into());
        }
        Command::RemoveMoveRule(id) => {
            index.remove_move_rule(id)?;
            reply.message = Some("Usunięto regułę kategoryzowania.".into());
        }
        Command::Scan => reply.message = Some(index.scan(progress, cancelled)?),
        Command::Preview { page, as_of } => {
            reply.preview = Some(match as_of {
                Some(as_of) => index.preview_at(page, as_of)?,
                None => index.preview(page)?,
            });
            return Ok(reply);
        }
        Command::Recycle(files, page) => {
            reply.message = Some(index.recycle(files, progress, cancelled)?);
            let mut preview = index.preview(page)?;
            if preview.files.is_empty() && page > 0 {
                preview = index.preview_at(0, preview.as_of)?;
            }
            reply.preview = Some(preview);
        }
        Command::CategorizationPreview(page) => {
            reply.categorization_preview = Some(index.categorization_preview(page)?);
            return Ok(reply);
        }
        Command::Categorize(selected, page) => {
            reply.message = Some(index.categorize(selected, progress, cancelled)?);
            reply.categorization_preview = Some(index.categorization_preview(page)?);
        }
    }
    reply.view = Some(index.view()?);
    Ok(reply)
}

pub struct Window {
    commands: Sender<Command>,
    events: Receiver<Event>,
    view: View,
    preview: Option<Preview>,
    selection: BTreeMap<String, File>,
    categorization: Categorization,
    show_move_rules: bool,
    section: Section,
    ext: String,
    editing_ext: Option<String>,
    days: String,
    busy: bool,
    db_ready: bool,
    confirming: bool,
    status: String,
    failed: bool,
    cancelled: Arc<AtomicBool>,
    closing: bool,
}

impl Window {
    pub fn new(ctx: egui::Context, data_dir: PathBuf) -> Self {
        theme::apply(&ctx);
        let (commands, inbox) = mpsc::channel();
        let (outbox, events) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let publish = |event| {
                let _ = outbox.send(event);
                ctx.request_repaint();
            };
            let mut index = match Index::open(data_dir) {
                Ok(index) => index,
                Err(error) => {
                    publish(Event::Finished(Err(error)));
                    return;
                }
            };
            publish(Event::Finished(index.view().map(|view| Reply {
                view: Some(view),
                ..Reply::default()
            })));
            while let Ok(command) = inbox.recv() {
                let result = perform(
                    &mut index,
                    command,
                    |message| publish(Event::Progress(message)),
                    Arc::clone(&worker_cancelled),
                );
                if result.is_err()
                    && let Ok(view) = index.view()
                {
                    publish(Event::Updated(view));
                }
                publish(Event::Finished(result));
            }
        });
        Self {
            commands,
            events,
            view: View::default(),
            preview: None,
            selection: BTreeMap::new(),
            categorization: Categorization::default(),
            show_move_rules: false,
            section: Section::Folders,
            ext: String::new(),
            editing_ext: None,
            days: "7".into(),
            busy: true,
            db_ready: false,
            confirming: false,
            status: "Otwieranie bazy…".into(),
            failed: false,
            cancelled,
            closing: false,
        }
    }

    fn send(&mut self, command: Command) {
        if !matches!(
            command,
            Command::Preview { .. } | Command::CategorizationPreview(_)
        ) {
            self.selection.clear();
            self.categorization.invalidate_preview();
        }
        self.cancelled.store(false, Ordering::Relaxed);
        self.failed = false;
        self.status = "Przetwarzanie…".into();
        self.busy = self.commands.send(command).is_ok();
        if !self.busy {
            self.failed = true;
            self.db_ready = false;
            self.status = "Wątek bazy danych zakończył działanie.".into();
        }
    }

    fn receive(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.receive_event(event);
        }
    }

    fn receive_event(&mut self, event: Event) {
        match event {
            Event::Progress(message) => self.status = message,
            Event::Updated(view) => {
                self.view = view;
                self.preview = None;
                self.selection.clear();
                self.categorization.invalidate_preview();
            }
            Event::Finished(result) => {
                self.busy = false;
                match result {
                    Ok(reply) => {
                        self.db_ready = true;
                        if let Some(view) = reply.view {
                            self.view = view;
                            self.preview = None;
                        }
                        if reply.rule_edit_completed
                            || self.editing_ext.as_ref().is_some_and(|ext| {
                                !self.view.rules.iter().any(|(rule, _)| rule == ext)
                            })
                        {
                            self.finish_rule_edit();
                        }
                        if let Some(preview) = reply.preview {
                            self.preview = Some(preview);
                        }
                        self.categorization.receive(
                            reply.categorization_preview,
                            reply.move_rule_saved,
                            &self.view,
                        );
                        self.status = reply.message.unwrap_or_default();
                        self.failed = false;
                    }
                    Err(error) => {
                        self.status = format!("{error:#}");
                        self.failed = true;
                    }
                }
            }
        }
    }

    fn header(&mut self, ctx: &egui::Context) {
        let colors = palette(ctx);
        egui::TopBottomPanel::top("header")
            .frame(theme::chrome(ctx, Margin::symmetric(18, 8)))
            .show(ctx, |ui| {
                egui::Sides::new().height(38.0).show(
                    ui,
                    |ui| {
                        theme::icon_tile(ui, Icon::Folder, 34.0, colors.accent_tint, colors.accent);
                        ui.label(emphasis("Porządnik").size(18.0));
                    },
                    |ui| {
                        if accent(
                            ui,
                            "Skanuj katalogi",
                            self.db_ready && !self.busy && !self.view.roots.is_empty(),
                            false,
                        )
                        .clicked()
                        {
                            self.send(Command::Scan);
                        }
                    },
                );
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .exact_width(206.0)
            .resizable(false)
            .frame(theme::chrome(ctx, Margin::symmetric(10, 14)))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for (section, label, icon) in Section::ITEMS {
                    if theme::navigation(ui, label, icon, self.section == section).clicked()
                        && section != self.section
                    {
                        self.section = section;
                        if section == Section::Cleanup
                            && self.preview.is_none()
                            && self.db_ready
                            && !self.busy
                        {
                            self.send(Command::Preview {
                                page: 0,
                                as_of: None,
                            });
                        }
                        if section == Section::Categorization
                            && !self.categorization.has_preview()
                            && self.db_ready
                            && !self.busy
                        {
                            self.send(Command::CategorizationPreview(0));
                        }
                    }
                }
            });
    }

    fn folders(&mut self, ui: &mut Ui) {
        let colors = palette(ui.ctx());
        let has_folders = !self.view.roots.is_empty();
        let (_, add_from_header) = egui::Sides::new().shrink_left().height(56.0).show(
            ui,
            |ui| {
                heading(
                    ui,
                    "Katalogi",
                    "Wybierz miejsca, które Porządnik ma skanować.",
                );
            },
            |ui| has_folders && accent(ui, "Dodaj katalog…", true, false).clicked(),
        );
        ui.add_space(18.0);
        metrics(
            ui,
            [
                (Icon::Folder, "Katalogi", self.view.roots.len().to_string()),
                (Icon::Files, "Pliki w indeksie", self.view.count.to_string()),
                (Icon::Storage, "Rozmiar plików", size(self.view.total_bytes)),
            ],
        );
        ui.add_space(18.0);

        let mut remove = None;
        let mut add_from_empty = false;
        if has_folders {
            ui.label(emphasis("Katalogi do skanowania").size(16.0));
            group(ui, |ui| {
                for (position, root) in self.view.roots.iter().enumerate() {
                    row(ui, position > 0, |ui| {
                        egui::Sides::new().shrink_left().height(40.0).show(
                            ui,
                            |ui| {
                                let path = display_path(root);
                                ui.horizontal(|ui| {
                                    theme::icon_tile(
                                        ui,
                                        Icon::Folder,
                                        34.0,
                                        colors.accent_tint,
                                        colors.accent,
                                    );
                                    file_label(ui, path);
                                });
                            },
                            |ui| {
                                if ui.button("Usuń z listy").clicked() {
                                    remove = Some(root.clone());
                                }
                            },
                        );
                    });
                }
            });
        } else {
            empty_state(
                ui,
                Icon::Folder,
                "Dodaj pierwszy katalog",
                "Porządnik skanuje pliki bezpośrednio w dodanych katalogach.",
                |ui| add_from_empty = accent(ui, "Dodaj katalog…", true, false).clicked(),
            );
        }

        if let Some(root) = remove {
            self.send(Command::RemoveRoot(root));
        }
        if (add_from_header || add_from_empty)
            && let Some(root) = rfd::FileDialog::new().pick_folder()
        {
            self.send(Command::AddRoot(root));
        }
    }

    fn finish_rule_edit(&mut self) {
        self.editing_ext = None;
        self.ext.clear();
        self.days = "7".into();
    }

    fn rules(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.show_move_rules, false, "Przechowywanie");
            ui.selectable_value(&mut self.show_move_rules, true, "Kategoryzowanie");
        });
        ui.add_space(12.0);
        if self.show_move_rules {
            if let Some(command) = self.categorization.rules(ui, &self.view) {
                self.send(command);
            }
            return;
        }
        heading(
            ui,
            "Reguły",
            "Ustal czas przechowywania plików dla każdego rozszerzenia.",
        );
        ui.add_space(18.0);

        let extension_field = ui.make_persistent_id("rule-extension");
        let mut save = false;
        let mut cancel = false;
        card(ui.ctx()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(emphasis("Dodaj lub edytuj regułę").size(16.0));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                ui.vertical(|ui| {
                    ui.label("Rozszerzenie");
                    let input = ui.add(
                        egui::TextEdit::singleline(&mut self.ext)
                            .id(extension_field)
                            .desired_width(138.0)
                            .margin(Margin::symmetric(8, 7))
                            .hint_text("np. log"),
                    );
                    save |=
                        input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                });
                ui.vertical(|ui| {
                    ui.label("Liczba dni");
                    let input = ui.add(
                        egui::TextEdit::singleline(&mut self.days)
                            .desired_width(84.0)
                            .margin(Margin::symmetric(8, 7)),
                    );
                    save |=
                        input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                });
                ui.with_layout(Layout::right_to_left(Align::BOTTOM), |ui| {
                    if self.editing_ext.is_some() {
                        save |= accent(ui, "Zapisz zmiany", true, false).clicked();
                        cancel = ui.button("Anuluj edycję").clicked();
                    } else {
                        save |= accent(ui, "Zapisz regułę", true, false).clicked();
                    }
                });
            });
        });
        if cancel {
            self.finish_rule_edit();
        } else if save {
            match self.days.trim().parse() {
                Ok(days) => self.send(Command::SetRule {
                    original: self.editing_ext.clone(),
                    ext: self.ext.clone(),
                    days,
                }),
                Err(_) => {
                    self.status = "Podaj liczbę dni.".into();
                    self.failed = true;
                }
            }
        }

        ui.add_space(18.0);
        ui.label(emphasis("Zapisane reguły").size(16.0));
        if self.view.rules.is_empty() {
            empty_state(
                ui,
                Icon::Rules,
                "Brak reguł",
                "Po zapisaniu reguły pojawi się tutaj.",
                |_| {},
            );
            return;
        }
        let mut remove = None;
        group(ui, |ui| {
            for (position, (ext, days)) in self.view.rules.iter().enumerate() {
                row(ui, position > 0, |ui| {
                    egui::Sides::new().shrink_left().height(42.0).show(
                        ui,
                        |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.add(egui::Label::new(emphasis(format!(".{ext}"))).truncate());
                                ui.label(muted(if *days == 1 {
                                    "1 dzień".into()
                                } else {
                                    format!("{days} dni")
                                }));
                            });
                        },
                        |ui| {
                            if ui.button("Usuń").clicked() {
                                remove = Some(ext.clone());
                            }
                            if ui.button("Edytuj").clicked() {
                                self.editing_ext = Some(ext.clone());
                                self.ext.clone_from(ext);
                                self.days = days.to_string();
                                ui.memory_mut(|memory| memory.request_focus(extension_field));
                            }
                        },
                    );
                });
            }
        });
        if let Some(ext) = remove {
            self.send(Command::RemoveRule(ext));
        }
    }

    fn cleanup(&mut self, ui: &mut Ui) {
        let action = if self.preview.is_some() {
            "Odśwież podgląd"
        } else {
            "Pokaż podgląd"
        };
        let (_, refresh) = egui::Sides::new().shrink_left().height(56.0).show(
            ui,
            |ui| {
                heading(
                    ui,
                    "Sprzątanie",
                    "Sprawdź, które pliki spełniają reguły przechowywania.",
                )
            },
            |ui| accent(ui, action, true, false).clicked(),
        );
        if refresh {
            self.selection.clear();
            self.send(Command::Preview {
                page: 0,
                as_of: None,
            });
        }

        ui.add_space(18.0);
        let Some(preview) = &self.preview else {
            if !self.busy {
                empty_state(
                    ui,
                    Icon::Trash,
                    "Podgląd sprzątania",
                    "Otwórz podgląd, aby przejrzeć kandydatów.",
                    |_| {},
                );
            }
            return;
        };
        if preview.files.is_empty() {
            let hint = if self.view.roots.is_empty() {
                "Dodaj katalog, aby rozpocząć."
            } else if self.view.rules.is_empty() {
                "Dodaj regułę przechowywania, aby wyznaczyć kandydatów."
            } else if self.view.count == 0 {
                "Przeskanuj katalogi, aby uzupełnić indeks."
            } else {
                "Po kolejnym skanie możesz ponownie sprawdzić podgląd."
            };
            empty_state(ui, Icon::Trash, "Brak plików do sprzątania", hint, |_| {});
            return;
        }

        let page = preview.page;
        let pages = (preview.count as usize).div_ceil(PAGE);
        let page_end = (page * PAGE + preview.files.len()).min(preview.count as usize);
        let mut target_page = None;
        ui.label(
            emphasis(format!(
                "Kandydaci · {} plików · {}",
                preview.count,
                size(preview.bytes)
            ))
            .size(16.0),
        );
        card(ui.ctx())
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                let all_on_page = preview
                    .files
                    .iter()
                    .all(|file| self.selection.contains_key(&file.path));
                let (select_page, next_page) = egui::Sides::new().shrink_left().show(
                    ui,
                    |ui| {
                        ui.button(if all_on_page {
                            "Odznacz stronę"
                        } else {
                            "Zaznacz stronę"
                        })
                        .clicked()
                    },
                    |ui| {
                        let next = ui
                            .add_enabled(page + 1 < pages, egui::Button::new("Następna"))
                            .clicked();
                        ui.label(muted(format!("{} / {pages}", page + 1)));
                        let previous = ui
                            .add_enabled(page > 0, egui::Button::new("Poprzednia"))
                            .clicked();
                        if next {
                            Some(page + 1)
                        } else if previous {
                            Some(page - 1)
                        } else {
                            None
                        }
                    },
                );
                target_page = next_page;
                if select_page {
                    for file in &preview.files {
                        if all_on_page {
                            self.selection.remove(&file.path);
                        } else {
                            self.selection.insert(file.path.clone(), file.clone());
                        }
                    }
                }
                let summary = selection_summary(&self.selection);
                egui::Sides::new().shrink_left().show(
                    ui,
                    |ui| ui.add(egui::Label::new(muted(summary)).truncate()),
                    |ui| {
                        if accent(ui, "Przenieś do Kosza…", !self.selection.is_empty(), true)
                            .clicked()
                        {
                            self.confirming = true;
                        }
                    },
                );
            });

        let list_height = (ui.available_height() - 26.0).max(64.0);
        group(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("cleanup-files", page))
                .max_height(list_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    cleanup_files(ui, &preview.files, &mut self.selection)
                });
        });
        ui.label(
            muted(format!(
                "Pliki {}–{page_end} z {}",
                page * PAGE + 1,
                preview.count
            ))
            .size(12.0),
        );
        if let Some(page) = target_page {
            self.send(Command::Preview {
                page,
                as_of: Some(preview.as_of),
            });
        }
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        if !self.confirming {
            return;
        }
        let Some(page) = self.preview.as_ref().map(|preview| preview.page) else {
            self.confirming = false;
            return;
        };

        let mut recycle = false;
        let colors = palette(ctx);
        let modal = egui::Modal::new(egui::Id::new("confirm"))
            .frame(card(ctx).corner_radius(18).inner_margin(24))
            .show(ctx, |ui| {
                ui.set_width(355.0);
                theme::icon_tile(ui, Icon::Trash, 48.0, colors.danger_tint, colors.danger);
                ui.label(emphasis("Przenieść pliki do Kosza?").size(22.0));
                ui.label(muted(selection_summary(&self.selection)));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    recycle =
                        accent(ui, "Przenieś do Kosza", !self.selection.is_empty(), true).clicked();
                    if ui.button("Anuluj").clicked() {
                        self.confirming = false;
                    }
                });
            });
        if recycle {
            self.confirming = false;
            let files = std::mem::take(&mut self.selection).into_values().collect();
            self.send(Command::Recycle(files, page));
        } else if modal.should_close() {
            self.confirming = false;
        }
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let colors = palette(ctx);
        egui::TopBottomPanel::bottom("status")
            .frame(theme::chrome(ctx, Margin::symmetric(18, 4)))
            .show(ctx, |ui| {
                let (headline, details) =
                    self.status.split_once('\n').unwrap_or((&self.status, ""));
                egui::Sides::new().height(36.0).shrink_left().show(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            if self.busy {
                                ui.add(egui::Spinner::new().color(colors.accent).size(16.0));
                            }
                            let text = if self.failed {
                                RichText::new(headline).color(colors.danger)
                            } else if self.status.is_empty() {
                                muted("Gotowe")
                            } else {
                                muted(headline)
                            };
                            ui.add(egui::Label::new(text.size(13.0)).truncate())
                                .on_hover_text(headline);
                        });
                    },
                    |ui| {
                        if self.busy {
                            if ui
                                .add_enabled(
                                    !self.closing && !self.cancelled.load(Ordering::Relaxed),
                                    egui::Button::new("Anuluj"),
                                )
                                .clicked()
                            {
                                self.cancelled.store(true, Ordering::Relaxed);
                            }
                        } else if self.section != Section::Folders {
                            ui.label(
                                muted(format!(
                                    "Indeks · {} plików · {}",
                                    self.view.count,
                                    size(self.view.total_bytes)
                                ))
                                .size(13.0),
                            );
                        }
                        if !details.is_empty() || self.failed && !headline.is_empty() {
                            ui.menu_button("Szczegóły", |ui| {
                                ui.set_max_width(510.0);
                                ui.add(egui::Label::new(&self.status).wrap());
                            });
                        }
                    },
                );
            });
    }

    fn draw(&mut self, ctx: &egui::Context) {
        self.receive();
        if self.busy && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.closing = true;
            self.cancelled.store(true, Ordering::Relaxed);
        }
        if self.closing && !self.busy {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        self.header(ctx);
        self.status_bar(ctx);
        self.sidebar(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(palette(ctx).background))
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.db_ready && !self.busy, |ui| {
                    let fixed_toolbar = self.section == Section::Cleanup && self.preview.is_some()
                        || self.section == Section::Categorization;
                    let section_id = self.section as u8;
                    let mut content = |ui: &mut Ui| {
                        egui::Frame::new()
                            .inner_margin(Margin::symmetric(28, 24))
                            .show(ui, |ui| match self.section {
                                Section::Folders => self.folders(ui),
                                Section::Rules => self.rules(ui),
                                Section::Cleanup => self.cleanup(ui),
                                Section::Categorization => {
                                    if let Some(command) = self.categorization.draw(ui) {
                                        self.send(command);
                                    }
                                }
                            });
                    };
                    if fixed_toolbar {
                        content(ui);
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt(section_id)
                            .auto_shrink([false, false])
                            .show(ui, content);
                    }
                });
            });
        self.confirm(ctx);
        if let Some(command) = self.categorization.confirm(ctx) {
            self.send(command);
        }
    }
}

impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

fn heading(ui: &mut Ui, title: &str, description: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(emphasis(title).size(31.0));
        ui.label(muted(description).size(14.0));
    });
}

fn metrics(ui: &mut Ui, items: [(Icon, &str, String); 3]) {
    let colors = palette(ui.ctx());
    ui.columns(items.len(), |columns| {
        for (ui, (icon, label, value)) in columns.iter_mut().zip(items) {
            card(ui.ctx()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    theme::icon_tile(ui, icon, 26.0, colors.accent_tint, colors.accent);
                    ui.label(muted(label).size(13.0));
                });
                ui.label(emphasis(value).size(24.0));
            });
        }
    });
}

fn group(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    card(ui.ctx()).inner_margin(0).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.set_width(ui.available_width());
        contents(ui);
    });
}

fn row(ui: &mut Ui, separator: bool, contents: impl FnOnce(&mut Ui)) {
    if separator {
        ui.add(egui::Separator::default().spacing(1.0));
    }
    egui::Frame::new()
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, contents);
}

fn empty_state(ui: &mut Ui, icon: Icon, title: &str, note: &str, action: impl FnOnce(&mut Ui)) {
    let colors = palette(ui.ctx());
    card(ui.ctx()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(19.0);
            theme::icon_tile(ui, icon, 56.0, colors.accent_tint, colors.accent);
            ui.add_space(3.0);
            ui.label(emphasis(title).size(20.0));
            ui.label(muted(note).size(14.0));
            ui.add_space(7.0);
            action(ui);
            ui.add_space(14.0);
        });
    });
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

fn file_label(ui: &mut Ui, path: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let name = file_name(path);
        ui.add(egui::Label::new(emphasis(name)).truncate())
            .on_hover_text(path);
        if name != path {
            ui.add(egui::Label::new(muted(path).size(12.0)).truncate())
                .on_hover_text(path);
        }
    });
}

fn cleanup_files(ui: &mut Ui, files: &[File], selection: &mut BTreeMap<String, File>) {
    for (position, file) in files.iter().enumerate() {
        ui.push_id(&file.path, |ui| {
            row(ui, position > 0, |ui| {
                egui::Sides::new()
                    .shrink_left()
                    .truncate()
                    .height(38.0)
                    .show(
                        ui,
                        |ui| {
                            let path = display_path(&file.path);
                            let mut selected = selection.contains_key(&file.path);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.spacing_mut().interact_size.y = 22.0;
                                let label = emphasis(file_name(path));
                                if theme::checkbox(ui, &mut selected, label)
                                    .on_hover_text(path)
                                    .changed()
                                {
                                    if selected {
                                        selection.insert(file.path.clone(), file.clone());
                                    } else {
                                        selection.remove(&file.path);
                                    }
                                }
                                ui.add(egui::Label::new(muted(path).size(12.0)).truncate())
                                    .on_hover_text(path);
                            });
                        },
                        |ui| ui.label(muted(size(file.size))),
                    );
            });
        });
    }
}

fn selection_summary(selection: &BTreeMap<String, File>) -> String {
    let bytes = selection
        .values()
        .fold(0_i64, |total, file| total.saturating_add(file.size));
    format!("Zaznaczono {} · {}", selection.len(), size(bytes))
}

fn size(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut amount = bytes as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit + 1 < UNITS.len() {
        amount /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{amount:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event as Input, FullOutput, Pos2, RawInput, Rect, Shape, vec2};
    use rusqlite::{Connection, params};
    use std::{fs, time::Duration};

    fn render(window: &mut Window, ctx: &egui::Context, events: Vec<Input>) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(790.0, 560.0))),
                events,
                ..RawInput::default()
            },
            |ctx| window.draw(ctx),
        )
    }

    fn label_rect(output: &FullOutput, label: &str) -> Rect {
        fn find(shape: &Shape, label: &str) -> Option<Rect> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    Some(Rect::from_min_size(text.pos, text.galley.size()))
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, label)),
                _ => None,
            }
        }

        output
            .shapes
            .iter()
            .find_map(|shape| find(&shape.shape, label))
            .unwrap_or_else(|| panic!("Brak widocznej kontrolki: {label}"))
    }

    fn click(window: &mut Window, ctx: &egui::Context, output: &FullOutput, label: &str) {
        let pos = label_rect(output, label).center();
        let mut events = vec![Input::PointerMoved(pos)];
        for pressed in [true, false] {
            events.push(Input::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        render(window, ctx, events);
    }

    fn receive_reply(window: &mut Window) -> Result<()> {
        window.receive_event(window.events.recv_timeout(Duration::from_secs(3))?);
        assert!(!window.busy && !window.failed, "{}", window.status);
        Ok(())
    }

    #[test]
    fn open_window_follows_system_theme_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        let mut window = Window::new(ctx.clone(), temp.path().to_path_buf());
        receive_reply(&mut window)?;

        fn has_fill(shape: &Shape, fill: egui::Color32) -> bool {
            match shape {
                Shape::Rect(rect) => rect.fill == fill,
                Shape::Vec(shapes) => shapes.iter().any(|shape| has_fill(shape, fill)),
                _ => false,
            }
        }

        for system_theme in [None, Some(egui::Theme::Dark), Some(egui::Theme::Light)] {
            let expected = system_theme.unwrap_or(egui::Theme::Light);
            let output = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(790.0, 560.0))),
                    system_theme,
                    ..RawInput::default()
                },
                |ctx| window.draw(ctx),
            );
            assert_eq!(ctx.theme(), expected);
            assert_eq!(ctx.style().visuals.dark_mode, expected == egui::Theme::Dark);
            let colors = palette(&ctx);
            for fill in [
                colors.background,
                colors.sidebar,
                colors.accent_tint,
                card(&ctx).fill,
            ] {
                assert!(
                    output
                        .shapes
                        .iter()
                        .any(|shape| has_fill(&shape.shape, fill))
                );
            }
            assert!(label_rect(&output, "Dodaj katalog…").bottom() <= 560.0);
        }
        Ok(())
    }

    #[test]
    fn cleanup_preserves_selection_across_pages_and_shows_total_in_confirmation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("db");
        let folder = temp.path().join("root");
        fs::create_dir(&folder)?;
        let index = Index::open(data.clone())?;
        index.add_root(&folder)?;
        index.set_rule("log", 7)?;
        let root = index.view()?.roots.remove(0);
        drop(index);

        let db = Connection::open(data.join("porzadnik.sqlite3"))?;
        for number in 0..=PAGE {
            db.execute(
                "INSERT INTO files(path, root, size, modified, created, ext, scan, file_id)
                 VALUES (?1, ?2, 1, 0, '0', 'log', 1, X'01')",
                params![format!("{root}\\{number:03}.log"), root],
            )?;
        }
        drop(db);

        let ctx = egui::Context::default();
        let mut window = Window::new(ctx.clone(), data);
        receive_reply(&mut window)?;
        let folders = render(&mut window, &ctx, vec![]);
        assert!(label_rect(&folders, "Dodaj katalog…").max.x < 790.0);
        window.section = Section::Rules;
        let rules = render(&mut window, &ctx, vec![]);
        assert!(label_rect(&rules, "Zapisz regułę").max.x < 790.0);
        window.section = Section::Cleanup;
        window.send(Command::Preview {
            page: 0,
            as_of: None,
        });
        receive_reply(&mut window)?;
        let as_of = window.preview.as_ref().unwrap().as_of;
        let first = render(&mut window, &ctx, vec![]);
        assert!(label_rect(&first, "Przenieś do Kosza…").max.x < 790.0);
        click(&mut window, &ctx, &first, "Zaznacz stronę");
        assert_eq!(window.selection.len(), PAGE);

        let first = render(&mut window, &ctx, vec![]);
        click(&mut window, &ctx, &first, "Następna");
        receive_reply(&mut window)?;
        assert_eq!(window.preview.as_ref().unwrap().page, 1);
        assert_eq!(window.preview.as_ref().unwrap().as_of, as_of);
        assert_eq!(window.selection.len(), PAGE);
        let second = render(&mut window, &ctx, vec![]);
        click(&mut window, &ctx, &second, "Zaznacz stronę");
        assert_eq!(window.selection.len(), PAGE + 1);

        let second = render(&mut window, &ctx, vec![]);
        click(&mut window, &ctx, &second, "Przenieś do Kosza…");
        assert!(window.confirming);
        let confirmation = render(&mut window, &ctx, vec![]);
        let summary = format!("Zaznaczono {} · {} B", PAGE + 1, PAGE + 1);
        assert!(label_rect(&confirmation, &summary).max.y < 560.0);
        drop(window);
        Ok(())
    }

    #[test]
    fn categorization_shows_destination_and_asks_before_moving() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("db");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        fs::create_dir(&source)?;
        fs::create_dir(&target)?;
        let index = Index::open(data.clone())?;
        index.add_root(&source)?;
        let root = index.view()?.roots.remove(0);
        index.save_move_rule(None, &root, "pdf", &target)?;
        drop(index);
        let db = Connection::open(data.join("porzadnik.sqlite3"))?;
        db.execute(
            "INSERT INTO files(path, root, size, modified, created, ext, scan, file_id)
             VALUES (?1, ?2, 1, 0, '0', 'pdf', 1, X'01')",
            params![format!("{root}\\report.pdf"), root],
        )?;
        drop(db);

        let ctx = egui::Context::default();
        let mut window = Window::new(ctx.clone(), data);
        receive_reply(&mut window)?;
        let folders = render(&mut window, &ctx, vec![]);
        click(&mut window, &ctx, &folders, "Kategoryzowanie");
        receive_reply(&mut window)?;
        let preview = render(&mut window, &ctx, vec![]);
        let destination = target.canonicalize()?.join("report.pdf");
        let label = format!("Do {}", display_path(destination.to_str().unwrap()));
        assert!(label_rect(&preview, &label).max.x < 790.0);
        click(&mut window, &ctx, &preview, "Zaznacz stronę");
        let preview = render(&mut window, &ctx, vec![]);
        click(&mut window, &ctx, &preview, "Przenieś pliki…");
        let confirmation = render(&mut window, &ctx, vec![]);
        assert!(
            label_rect(&confirmation, "Przenieść zaznaczone pliki?")
                .max
                .y
                < 560.0
        );
        assert!(!window.busy);
        Ok(())
    }
}
