use crate::index::{File, Index, PAGE, Preview, View, display_path};
use anyhow::Result;
use eframe::egui;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

enum Command {
    AddRoot(PathBuf),
    RemoveRoot(String),
    SetRule(String, i64),
    RemoveRule(String),
    Scan,
    Preview(usize),
    Recycle(Vec<File>, usize),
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
}

fn perform(
    index: &mut Index,
    command: Command,
    progress: impl Fn(String),
    cancelled: Arc<AtomicBool>,
) -> Result<Reply> {
    let mut reply = Reply::default();
    match command {
        Command::AddRoot(path) => index.add_root(&path)?,
        Command::RemoveRoot(path) => index.remove_root(&path)?,
        Command::SetRule(ext, days) => index.set_rule(&ext, days)?,
        Command::RemoveRule(ext) => index.remove_rule(&ext)?,
        Command::Scan => reply.message = Some(index.scan(progress, cancelled)?),
        Command::Preview(page) => {
            reply.preview = Some(index.preview(page)?);
            return Ok(reply);
        }
        Command::Recycle(files, page) => {
            reply.message = Some(index.recycle(files, progress, cancelled)?);
            let mut preview = index.preview(page)?;
            if preview.files.is_empty() && page > 0 {
                preview = index.preview(0)?;
            }
            reply.preview = Some(preview);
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
    selection: HashSet<String>,
    ext: String,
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
            selection: HashSet::new(),
            ext: String::new(),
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
            match event {
                Event::Progress(message) => self.status = message,
                Event::Updated(view) => {
                    self.view = view;
                    self.preview = None;
                    self.selection.clear();
                }
                Event::Finished(result) => {
                    self.busy = false;
                    match result {
                        Ok(reply) => {
                            self.db_ready = true;
                            if let Some(view) = reply.view {
                                self.view = view;
                            }
                            self.preview = reply.preview;
                            self.selection.clear();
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
    }

    fn configure(&mut self, ui: &mut egui::Ui) {
        ui.heading("Katalogi");
        if ui.button("Dodaj katalog…").clicked()
            && let Some(path) = rfd::FileDialog::new().pick_folder()
        {
            self.send(Command::AddRoot(path));
        }
        let mut to_remove = None;
        egui::ScrollArea::vertical()
            .id_salt("roots")
            .max_height(122.0)
            .show(ui, |ui| {
                for root in &self.view.roots {
                    ui.horizontal(|ui| {
                        if ui.small_button("Usuń z listy").clicked() {
                            to_remove = Some(root.clone());
                        }
                        ui.label(display_path(root));
                    });
                }
            });
        if let Some(root) = to_remove {
            self.send(Command::RemoveRoot(root));
        }

        ui.separator();
        ui.heading("Czas przechowywania");
        ui.horizontal(|ui| {
            ui.label("Rozszerzenie");
            ui.add(
                egui::TextEdit::singleline(&mut self.ext)
                    .desired_width(95.0)
                    .hint_text("np. log"),
            );
            ui.label("Dni");
            ui.add(egui::TextEdit::singleline(&mut self.days).desired_width(56.0));
            if ui.button("Zapisz regułę").clicked() {
                match self.days.trim().parse() {
                    Ok(days) => self.send(Command::SetRule(self.ext.clone(), days)),
                    Err(_) => {
                        self.status = "Podaj liczbę dni.".into();
                        self.failed = true;
                    }
                }
            }
        });

        let mut to_remove = None;
        egui::ScrollArea::vertical()
            .id_salt("rules")
            .max_height(122.0)
            .show(ui, |ui| {
                for (ext, days) in &self.view.rules {
                    ui.horizontal(|ui| {
                        if ui.small_button("Edytuj").clicked() {
                            self.ext = ext.clone();
                            self.days = days.to_string();
                        }
                        if ui.small_button("Usuń").clicked() {
                            to_remove = Some(ext.clone());
                        }
                        ui.label(format!(".{ext} · {days} dni"));
                    });
                }
            });
        if let Some(ext) = to_remove {
            self.send(Command::RemoveRule(ext));
        }
    }

    fn cleanup(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.view.roots.is_empty(),
                    egui::Button::new("Skanuj katalogi"),
                )
                .clicked()
            {
                self.send(Command::Scan);
            }
            if ui.button("Podgląd sprzątania").clicked() {
                self.send(Command::Preview(0));
            }
            ui.label(format!(
                "Indeks · {} plików · {}",
                self.view.count,
                size(self.view.total_bytes)
            ));
        });

        let Some(preview) = &self.preview else { return };
        let page = preview.page;
        let has_next = (page + 1) * PAGE < preview.count as usize;
        let mut command = None;
        ui.label(format!(
            "Kandydaci · {} plików · {}",
            preview.count,
            size(preview.bytes)
        ));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(page > 0, egui::Button::new("Poprzednia"))
                .clicked()
            {
                command = Some(Command::Preview(page - 1));
            }
            ui.label(format!("Strona {}", page + 1));
            if ui
                .add_enabled(has_next, egui::Button::new("Następna"))
                .clicked()
            {
                command = Some(Command::Preview(page + 1));
            }
            if ui
                .add_enabled(
                    !self.selection.is_empty(),
                    egui::Button::new("Przenieś zaznaczone do Kosza…"),
                )
                .clicked()
            {
                self.confirming = true;
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("preview")
            .show(ui, |ui| {
                for file in &preview.files {
                    let mut selected = self.selection.contains(&file.path);
                    if ui
                        .checkbox(
                            &mut selected,
                            format!("{} · {}", display_path(&file.path), size(file.size)),
                        )
                        .changed()
                    {
                        if selected {
                            self.selection.insert(file.path.clone());
                        } else {
                            self.selection.remove(&file.path);
                        }
                    }
                }
            });
        if let Some(command) = command {
            self.send(command);
        }
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        if !self.confirming {
            return;
        }
        let Some(preview) = &self.preview else {
            self.confirming = false;
            return;
        };
        let mut command = None;
        egui::Modal::new(egui::Id::new("confirm")).show(ctx, |ui| {
            ui.heading("Przenieść pliki do Kosza?");
            ui.label(format!("Zaznaczono {} plików.", self.selection.len()));
            ui.horizontal(|ui| {
                if ui.button("Anuluj").clicked() {
                    self.confirming = false;
                }
                if ui.button("Przenieś do Kosza").clicked() {
                    self.confirming = false;
                    command = Some(Command::Recycle(
                        preview
                            .files
                            .iter()
                            .filter(|file| self.selection.contains(&file.path))
                            .cloned()
                            .collect(),
                        preview.page,
                    ));
                }
            });
        });
        if let Some(command) = command {
            self.send(command);
        }
    }
}

impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive();
        if self.busy && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.closing = true;
            self.cancelled.store(true, Ordering::Relaxed);
        }
        if self.closing && !self.busy {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            if self.busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(&self.status);
                    if ui
                        .add_enabled(
                            !self.cancelled.load(Ordering::Relaxed),
                            egui::Button::new("Anuluj"),
                        )
                        .clicked()
                    {
                        self.cancelled.store(true, Ordering::Relaxed);
                    }
                });
                ctx.request_repaint_after(Duration::from_millis(150));
            } else if self.failed {
                ui.colored_label(ui.visuals().error_fg_color, &self.status);
            } else if !self.status.is_empty() {
                ui.label(&self.status);
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_enabled_ui(self.db_ready && !self.busy, |ui| {
                self.configure(ui);
                self.cleanup(ui);
            });
        });
        self.confirm(ctx);
    }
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
