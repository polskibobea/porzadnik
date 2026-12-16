use super::{
    Align, BTreeMap, CategorizationPreview, Command, Icon, Layout, MoveCandidate, PathBuf, Ui,
    View, accent, card, display_path, egui, emphasis, empty_state, file_name, group, heading,
    muted, row, size, theme,
};
use crate::index::PAGE;

#[derive(Default)]
struct RuleForm {
    id: Option<i64>,
    root: String,
    extension: String,
    destination: Option<PathBuf>,
}

#[derive(Default)]
pub(super) struct Categorization {
    form: RuleForm,
    preview: Option<CategorizationPreview>,
    selected: BTreeMap<String, MoveCandidate>,
    confirming: bool,
}

impl Categorization {
    pub(super) fn invalidate_preview(&mut self) {
        self.preview = None;
        self.selected.clear();
        self.confirming = false;
    }

    pub(super) fn has_preview(&self) -> bool {
        self.preview.is_some()
    }

    pub(super) fn receive(
        &mut self,
        preview: Option<CategorizationPreview>,
        saved: bool,
        view: &View,
    ) {
        if let Some(preview) = preview {
            self.preview = Some(preview);
        }
        if saved
            || self
                .form
                .id
                .is_some_and(|id| !view.move_rules.iter().any(|rule| rule.id == id))
        {
            self.form = RuleForm::default();
        }
        if !view.roots.contains(&self.form.root) {
            self.form.root = view.roots.first().cloned().unwrap_or_default();
        }
    }

    pub(super) fn rules(&mut self, ui: &mut Ui, view: &View) -> Option<Command> {
        heading(
            ui,
            "Reguły kategoryzowania",
            "Wybierz folder źródłowy, rozszerzenie i folder docelowy.",
        );
        ui.add_space(16.0);
        if view.roots.is_empty() {
            empty_state(
                ui,
                Icon::Rules,
                "Brak folderów źródłowych",
                "Dodaj folder w widoku Katalogi.",
                |_| {},
            );
            return None;
        }
        let mut command = None;
        card(ui.ctx()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label("Folder źródłowy");
            egui::ComboBox::from_id_salt("move-rule-source")
                .width(ui.available_width())
                .truncate()
                .selected_text(display_path(&self.form.root))
                .show_ui(ui, |ui| {
                    for root in &view.roots {
                        if ui
                            .add(
                                egui::Button::selectable(
                                    self.form.root == *root,
                                    display_path(root),
                                )
                                .truncate(),
                            )
                            .on_hover_text(display_path(root))
                            .clicked()
                        {
                            self.form.root.clone_from(root);
                        }
                    }
                });
            ui.add_space(4.0);
            ui.label("Rozszerzenie");
            ui.add(
                egui::TextEdit::singleline(&mut self.form.extension)
                    .hint_text("np. pdf")
                    .desired_width(140.0),
            );
            ui.add_space(4.0);
            ui.label("Folder docelowy");
            let (_, destination) = egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    let path = self
                        .form
                        .destination
                        .as_deref()
                        .and_then(|path| path.to_str())
                        .map(display_path)
                        .unwrap_or("Wybierz folder docelowy");
                    ui.add(egui::Label::new(muted(path)).truncate())
                        .on_hover_text(path);
                },
                |ui| {
                    ui.button("Wybierz folder…")
                        .clicked()
                        .then(|| rfd::FileDialog::new().pick_folder())
                        .flatten()
                },
            );
            if let Some(path) = destination {
                self.form.destination = Some(path);
            }
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ready = !self.form.root.is_empty() && !self.form.extension.trim().is_empty();
                let button = if self.form.id.is_some() {
                    "Zapisz zmiany"
                } else {
                    "Zapisz regułę"
                };
                if accent(ui, button, ready && self.form.destination.is_some(), false).clicked()
                    && let Some(destination) = self.form.destination.clone()
                {
                    command = Some(Command::SaveMoveRule {
                        id: self.form.id,
                        root: self.form.root.clone(),
                        extension: self.form.extension.clone(),
                        destination,
                    });
                }
                if self.form.id.is_some() && ui.button("Anuluj edycję").clicked() {
                    self.form = RuleForm {
                        root: self.form.root.clone(),
                        ..RuleForm::default()
                    };
                }
            });
        });

        if !view.move_rules.is_empty() {
            ui.add_space(16.0);
            ui.label(emphasis("Zapisane reguły").size(16.0));
            group(ui, |ui| {
                for (position, rule) in view.move_rules.iter().enumerate() {
                    ui.push_id(rule.id, |ui| {
                        row(ui, position > 0, |ui| {
                            egui::Sides::new().shrink_left().show(
                                ui,
                                |ui| {
                                    ui.vertical(|ui| {
                                        ui.label(emphasis(format!(".{}", rule.extension)));
                                        let route = format!(
                                            "{} → {}",
                                            display_path(&rule.root),
                                            display_path(&rule.destination)
                                        );
                                        ui.add(egui::Label::new(muted(&route)).truncate())
                                            .on_hover_text(route);
                                    });
                                },
                                |ui| {
                                    if ui.button("Usuń").clicked() {
                                        command = Some(Command::RemoveMoveRule(rule.id));
                                    }
                                    if ui.button("Edytuj").clicked() {
                                        self.form = RuleForm {
                                            id: Some(rule.id),
                                            root: rule.root.clone(),
                                            extension: rule.extension.clone(),
                                            destination: Some(PathBuf::from(&rule.destination)),
                                        };
                                    }
                                },
                            );
                        })
                    });
                }
            });
        }
        command
    }

    pub(super) fn draw(&mut self, ui: &mut Ui) -> Option<Command> {
        let refresh_label = if self.has_preview() {
            "Odśwież podgląd"
        } else {
            "Pokaż podgląd"
        };
        let (_, refresh) = egui::Sides::new().shrink_left().show(
            ui,
            |ui| heading(ui, "Kategoryzowanie", "Sprawdź, dokąd trafią pliki."),
            |ui| accent(ui, refresh_label, true, false).clicked(),
        );
        if refresh {
            self.invalidate_preview();
            return Some(Command::CategorizationPreview(0));
        }
        ui.add_space(16.0);
        let Some(preview) = &self.preview else {
            return None;
        };
        if preview.candidates.is_empty() {
            empty_state(
                ui,
                Icon::Categorize,
                "Brak plików do przeniesienia",
                "Dodaj regułę w sekcji Reguły → Kategoryzowanie i przeskanuj katalogi.",
                |_| {},
            );
            return None;
        }

        let mut command = None;
        let page = preview.page;
        let pages = preview.count.div_ceil(PAGE);
        ui.label(emphasis(format!("Dopasowane pliki · {}", preview.count)).size(16.0));
        card(ui.ctx()).show(ui, |ui| {
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    let all_selected = preview
                        .candidates
                        .iter()
                        .all(|candidate| self.selected.contains_key(&candidate.file.path));
                    let label = if all_selected {
                        "Odznacz stronę"
                    } else {
                        "Zaznacz stronę"
                    };
                    if ui.button(label).clicked() {
                        for candidate in &preview.candidates {
                            set_selected(&mut self.selected, candidate, !all_selected);
                        }
                    }
                },
                |ui| {
                    if ui
                        .add_enabled(page + 1 < pages, egui::Button::new("Następna"))
                        .clicked()
                    {
                        command = Some(Command::CategorizationPreview(page + 1));
                    }
                    ui.label(muted(format!("{} / {pages}", page + 1)));
                    if ui
                        .add_enabled(page > 0, egui::Button::new("Poprzednia"))
                        .clicked()
                    {
                        command = Some(Command::CategorizationPreview(page - 1));
                    }
                },
            );
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| ui.label(muted(selection_summary(&self.selected))),
                |ui| {
                    if accent(ui, "Przenieś pliki…", !self.selected.is_empty(), false).clicked()
                    {
                        self.confirming = true;
                    }
                },
            );
        });
        egui::ScrollArea::vertical()
            .id_salt(("categorization-files", page))
            .show(ui, |ui| {
                group(ui, |ui| {
                    for (position, candidate) in preview.candidates.iter().enumerate() {
                        ui.push_id(&candidate.file.path, |ui| {
                            row(ui, position > 0, |ui| {
                                let source = display_path(&candidate.file.path);
                                let destination = candidate.destination.to_string_lossy();
                                let target = format!("Do {}", display_path(&destination));
                                let mut selected = self.selected.contains_key(&candidate.file.path);
                                if theme::checkbox(ui, &mut selected, emphasis(file_name(source)))
                                    .on_hover_text(source)
                                    .changed()
                                {
                                    set_selected(&mut self.selected, candidate, selected);
                                }
                                ui.add(egui::Label::new(muted(&target).size(12.0)).truncate())
                                    .on_hover_text(target);
                            })
                        });
                    }
                })
            });
        command
    }

    pub(super) fn confirm(&mut self, ctx: &egui::Context) -> Option<Command> {
        if !self.confirming {
            return None;
        }
        let page = self.preview.as_ref()?.page;
        let mut confirmed = false;
        let modal = egui::Modal::new(egui::Id::new("confirm-categorization"))
            .frame(card(ctx).corner_radius(18).inner_margin(24))
            .show(ctx, |ui| {
                ui.set_width(355.0);
                let colors = theme::palette(ctx);
                theme::icon_tile(
                    ui,
                    Icon::Categorize,
                    48.0,
                    colors.accent_tint,
                    colors.accent,
                );
                ui.label(emphasis("Przenieść zaznaczone pliki?").size(22.0));
                ui.label(muted(selection_summary(&self.selected)));
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    confirmed =
                        accent(ui, "Przenieś pliki", !self.selected.is_empty(), false).clicked();
                    if ui.button("Anuluj").clicked() {
                        self.confirming = false;
                    }
                });
            });
        if confirmed {
            self.confirming = false;
            let selected = std::mem::take(&mut self.selected).into_values().collect();
            return Some(Command::Categorize(selected, page));
        }
        if modal.should_close() {
            self.confirming = false;
        }
        None
    }
}

fn set_selected(
    selected: &mut BTreeMap<String, MoveCandidate>,
    candidate: &MoveCandidate,
    checked: bool,
) {
    if checked {
        selected.insert(candidate.file.path.clone(), candidate.clone());
    } else {
        selected.remove(&candidate.file.path);
    }
}

fn selection_summary(selected: &BTreeMap<String, MoveCandidate>) -> String {
    let bytes = selected.values().fold(0_i64, |total, candidate| {
        total.saturating_add(candidate.file.size)
    });
    format!("Zaznaczono {} · {}", selected.len(), size(bytes))
}
