//! Volet de droite : la fiche du résultat choisi et son aperçu.

use super::*;

const LABEL_WIDTH: f32 = 78.0;
/// Un aperçu plus rapide que cela s'affiche sans passer par un message d'attente.
const PATIENCE: Duration = Duration::from_millis(250);

impl App {
    pub(super) fn detail_panel(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        // Le volet garde la largeur choisie, même quand son contenu est étroit.
        ui.take_available_width();
        let Some(slot) = self.selected else {
            self.detail_seen = None;
            keyboard_card(ui, &pal);
            return;
        };
        let ctx = ui.ctx().clone();
        self.ensure_row(&ctx, slot);
        let Some(row) = self.rows.get(&slot) else { return };
        let path = row.path.clone();
        let (name, size, date, kind, flags) =
            (row.name.clone(), row.size.clone(), row.full_date.clone(), row.kind, row.flags);
        let reasons = explain(row.why);
        let fuzzy = row.fuzzy;
        // Jamais l'aperçu d'un autre fichier, même une fraction de seconde.
        let up_to_date = self.preview_for.as_deref() == Some(path.as_path());
        if up_to_date {
            self.refresh_preview_marks(&ctx);
        }

        let mut area = ScrollArea::vertical().id_salt("detail").auto_shrink([false, false]);
        // Un autre fichier se lit depuis le début, même si le précédent avait défilé.
        if self.detail_seen.as_deref() != Some(path.as_path()) {
            area = area.vertical_scroll_offset(0.0);
            ctx.with_plugin(|s: &mut LabelSelectionState| s.clear_selection());
            self.detail_seen = Some(path.clone());
        }
        area.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            let w = ui.available_width();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icon_label(ui, icons::for_kind(kind), 18.0, pal.tint(kind));
                ui.colored_label(pal.muted, egui::RichText::new(kind.label()).size(13.5));
            });
            // Un nom de fichier n'a souvent aucune espace : il se coupe où il faut.
            let mut heading = LayoutJob::simple(name, title(20.0), pal.text, w);
            heading.wrap.break_anywhere = !heading.text.contains(' ');
            let galley = ui.fonts_mut(|f| f.layout_job(heading));
            ui.add(egui::Label::new(galley).selectable(true));

            if flags & F_DECEPTIVE != 0 {
                warning_box(ui, t!(
                    "Ce nom contient des caractères invisibles qui peuvent masquer sa vraie extension. Ne l'ouvrez que si vous en connaissez la provenance.",
                    "This name contains invisible characters that can hide its real extension. Open it only if you know where it comes from."
                ), &pal);
            }

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                if action_button(ui, Some(icons::OPEN), t!("Ouvrir", "Open"), true, &pal).clicked() {
                    self.actions.push(Action::Open(slot));
                }
                let reveal = action_button(ui, Some(icons::FOLDER_OPEN), t!("Dossier", "Folder"), false, &pal);
                if reveal.on_hover_text(t!("Afficher dans le dossier (Ctrl+Entrée)", "Show in folder (Ctrl+Enter)")).clicked() {
                    self.actions.push(Action::ShellOn(slot, ShellAction::Reveal));
                }
                let copy = action_button(ui, Some(icons::COPY), t!("Copier", "Copy"), false, &pal);
                if copy.on_hover_text(t!("Copier le chemin (Ctrl+C)", "Copy the path (Ctrl+C)")).clicked() {
                    self.actions.push(Action::Copy(slot, CopyWhat::Path));
                }
            });

            ui.add_space(4.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 7.0;
                let parent = path.parent().map_or_else(String::new, |p| display_safe(&p.to_string_lossy()));
                if !parent.is_empty() {
                    fact(ui, t!("Dans", "In"), &parent, &pal);
                }
                if !size.is_empty() {
                    fact(ui, t!("Taille", "Size"), &size, &pal);
                }
                if !date.is_empty() {
                    fact(ui, t!("Modifié", "Modified"), &date, &pal);
                }
                if flags & F_CLOUD != 0 {
                    fact(ui, t!("Stockage", "Storage"), t!("En ligne, non téléchargé", "Online, not downloaded"), &pal);
                }
                if flags & F_LINK != 0 {
                    fact(ui, t!("Nature", "Kind"), t!("Lien vers un autre emplacement", "Link to another location"), &pal);
                }
                if !reasons.is_empty() {
                    let label = if fuzzy { t!("Approché", "Similar") } else { t!("Pourquoi", "Why") };
                    fact(ui, label, &format::sentence(&reasons), &pal);
                }
            });

            if up_to_date {
                self.preview_content(ui, w);
            }
        });
    }

    fn preview_content(&self, ui: &mut Ui, w: f32) {
        let pal = self.pal;
        if matches!(self.preview, PreviewView::Empty) {
            return;
        }
        ui.add_space(4.0);
        let (line, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
        ui.painter().rect_filled(line, CornerRadius::ZERO, pal.line);
        ui.add_space(4.0);
        match &self.preview {
            PreviewView::Empty => {}
            PreviewView::Loading => {
                let waited = self.preview_started.elapsed();
                if waited >= PATIENCE {
                    ui.colored_label(pal.muted, t!("Lecture de l'aperçu…", "Reading the preview…"));
                } else {
                    ui.ctx().request_repaint_after(PATIENCE - waited);
                }
            }
            PreviewView::Message(m) => {
                ui.add(egui::Label::new(egui::RichText::new(m).color(pal.muted)).wrap());
            }
            PreviewView::Text { job, .. } => {
                let mut job = job.clone();
                job.wrap.max_width = w;
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                ui.add(egui::Label::new(galley).selectable(true));
            }
            PreviewView::Image(texture, size) => {
                let scale = (w / size[0] as f32).min(1.0);
                let shown = vec2(size[0] as f32 * scale, size[1] as f32 * scale);
                ui.add(egui::Image::new(texture).fit_to_exact_size(shown).corner_radius(CornerRadius::same(6)));
            }
            PreviewView::Folder { items, more } => {
                ui.spacing_mut().item_spacing.y = 4.0;
                for (item, is_dir) in items {
                    let icon = if *is_dir { icons::FOLDER } else { icons::FILE };
                    let text = egui::RichText::new(format!("{icon}  {item}")).size(13.5);
                    ui.add(egui::Label::new(text).truncate());
                }
                if *more {
                    ui.colored_label(pal.muted, egui::RichText::new(t!("et d'autres éléments…", "and more items…")).size(13.5));
                }
            }
        }
    }

    /// Le surlignage de l'aperçu suit la recherche affichée, même quand le fichier choisi
    /// reste le même d'une recherche à l'autre.
    fn refresh_preview_marks(&mut self, ctx: &egui::Context) {
        let pal = self.pal;
        let compiled = self.results.compiled.clone();
        let PreviewView::Text { text, prose, job, marked_for } = &mut self.preview else { return };
        let wanted = compiled.as_ref().map(|c| c.query.raw.clone());
        if *marked_for == Some(wanted.clone()) {
            return;
        }
        self.lazy_fonts.ensure(ctx, text);
        let ranges = compiled.map_or_else(Vec::new, |c| c.highlight_text(text));
        let font = if *prose { body(14.0) } else { theme::mono(12.5) };
        *job = highlight_job(text, &ranges, &font, pal.text, &pal, None);
        for section in &mut job.sections {
            section.format.line_height = Some(if *prose { 21.0 } else { 18.0 });
        }
        *marked_for = Some(wanted);
    }
}

/// Sans fichier choisi, le volet garde sa place et sert d'aide-mémoire.
fn keyboard_card(ui: &mut Ui, pal: &Palette) {
    ui.spacing_mut().item_spacing.y = 10.0;
    ui.label(title(20.0).into_text(t!("Au clavier", "Keyboard")));
    ui.add_space(2.0);
    egui::Grid::new("aide-memoire").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
        for (keys, what) in [
            ("↑ ↓", t!("parcourir les résultats", "move through the results")),
            (ENTER.text(), t!("ouvrir", "open")),
            (CTRL_ENTER.text(), t!("afficher dans le dossier", "show in folder")),
            ("Ctrl+C", t!("copier le chemin", "copy the path")),
            (ESCAPE.text(), t!("effacer la recherche", "clear the search")),
            ("Ctrl+P", t!("masquer ce volet", "hide this pane")),
            ("F1", t!("aide et syntaxe", "help and syntax")),
        ] {
            ui.horizontal(|ui| key_cap(ui, keys, pal));
            ui.colored_label(pal.muted, what);
            ui.end_row();
        }
    });
}

fn fact(ui: &mut Ui, label: &str, value: &str, pal: &Palette) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(vec2(LABEL_WIDTH, 18.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(LABEL_WIDTH);
            ui.label(egui::RichText::new(label).size(13.5).color(pal.muted));
        });
        ui.vertical(|ui| {
            ui.add(egui::Label::new(egui::RichText::new(value).size(13.5)).wrap().selectable(true));
        });
    });
}

fn warning_box(ui: &mut Ui, text: &str, pal: &Palette) {
    Frame::new().stroke(Stroke::new(1.0, pal.danger)).corner_radius(8).inner_margin(Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(format!("{}  {text}", icons::WARNING)).wrap());
    });
}
