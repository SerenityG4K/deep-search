//! Haut de la fenêtre : la recherche, ses filtres, et ce qui en a été compris.

use egui::text::{CCursor, CCursorRange};

use super::*;

const FIELD_FONT: f32 = 26.0;
const FILTERS_WIDTH: f32 = 520.0;
const MODES_WIDTH: f32 = 190.0;
const SORT_WIDTH: f32 = 140.0;

impl App {
    pub(super) fn search_panel(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let mut typed_width = 0.0;
        let mut focused = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (icon_rect, _) = ui.allocate_exact_size(vec2(FIELD_INDENT, 44.0), Sense::hover());
            icon_at(ui.painter(), pos2(icon_rect.left() + 11.0, icon_rect.center().y), icons::SEARCH, 22.0, pal.muted);
            // Six boutons à droite, dont la croix, qui garde sa place même absente.
            let width = (ui.available_width() - 6.0 * 32.0 - 24.0).max(120.0);
            let out = TextEdit::singleline(&mut self.query)
                .id(query_id())
                .hint_text(egui::RichText::new(t!("Que cherchez-vous ?", "What are you looking for?")).font(title(FIELD_FONT)).color(pal.muted))
                .font(title(FIELD_FONT))
                .frame(Frame::NONE)
                .margin(Margin::symmetric(0, 4))
                .desired_width(width)
                .return_key(None)
                .show(ui);
            // Dans la vue de l'espace, les flèches et Entrée parcourent les dossiers.
            if std::mem::take(&mut self.focus_query) && !self.space.open {
                out.response.request_focus();
            }
            let select_all = std::mem::take(&mut self.select_query);
            if select_all || std::mem::take(&mut self.cursor_to_end) {
                self.cursor_to_end = false;
                let mut state = out.state.clone();
                let end = CCursor::new(self.query.chars().count());
                let range = if select_all { CCursorRange::two(CCursor::new(0), end) } else { CCursorRange::one(end) };
                state.cursor.set_char_range(Some(range));
                state.store(ui.ctx(), query_id());
            }
            focused = out.response.has_focus();
            // Copier sans sélection dans le champ : copie le chemin du résultat choisi. Ailleurs,
            // par exemple dans l'aperçu, Ctrl+C copie le texte sélectionné et rien d'autre.
            let elsewhere = ui.ctx().with_plugin(|s: &mut LabelSelectionState| s.has_selection()).unwrap_or(false);
            let nothing_selected = !elsewhere && out.cursor_range.is_none_or(|r| r.is_empty());
            let copy_event = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Copy)));
            if copy_event && focused && nothing_selected && !self.space.open {
                if let Some(s) = self.selected {
                    self.actions.push(Action::Copy(s, CopyWhat::Path));
                }
            }
            typed_width = out.galley.size().x.min(width);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icons::SETTINGS, t!("Réglages", "Settings"), self.overlay == Overlay::Settings, &pal).clicked() {
                    self.actions.push(Action::SetOverlay(Overlay::Settings));
                }
                if icon_button(ui, icons::HELP, t!("Aide et syntaxe (F1)", "Help and syntax (F1)"), self.overlay == Overlay::Help, &pal).clicked() {
                    self.actions.push(Action::SetOverlay(Overlay::Help));
                }
                let tip = if self.space.open {
                    t!("Revenir à la recherche (Ctrl+D)", "Back to the search (Ctrl+D)")
                } else {
                    t!("Voir ce qui occupe vos disques (Ctrl+D)", "See what fills your disks (Ctrl+D)")
                };
                if icon_button(ui, icons::SPACE, tip, self.space.open, &pal).clicked() {
                    self.actions.push(Action::Space(SpaceAction::Toggle));
                }
                // À gauche des autres : ces deux-là ne concernent que les résultats.
                if !self.space.open {
                    if icon_button(ui, icons::EXPORT, t!("Exporter les résultats (Ctrl+E)", "Export the results (Ctrl+E)"), false, &pal).clicked() {
                        self.actions.push(Action::Export);
                    }
                    let tip = if self.settings.show_preview {
                        t!("Masquer le détail (Ctrl+P)", "Hide the details (Ctrl+P)")
                    } else {
                        t!("Afficher le détail (Ctrl+P)", "Show the details (Ctrl+P)")
                    };
                    if icon_button(ui, icons::SIDEBAR, tip, self.settings.show_preview, &pal).clicked() {
                        self.actions.push(Action::TogglePreview);
                    }
                }
                ui.add_space(10.0);
                if !self.query.is_empty() && icon_button(ui, icons::CLOSE, t!("Effacer (Échap)", "Clear (Esc)"), false, &pal).clicked() {
                    self.actions.push(Action::SetQuery(String::new()));
                }
            });
        });

        // Le trait surligneur suit ce que vous tapez.
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
        let base = Rect::from_min_max(pos2(line.left(), line.bottom() - 1.0), line.max);
        ui.painter().rect_filled(base, CornerRadius::ZERO, pal.line);
        let target = match (self.query.is_empty(), focused) {
            (true, false) => 0.0,
            (true, true) => 22.0,
            (false, _) => FIELD_INDENT + typed_width,
        };
        let w = ui.ctx().animate_value_with_time(Id::unique("trait"), target, if self.animate { 0.14 } else { 0.0 });
        if w > 0.5 {
            let marked = Rect::from_min_size(line.min, vec2(w.min(line.width()), 3.0));
            ui.painter().rect_filled(marked, CornerRadius::ZERO, pal.marker);
        }
        ui.add_space(8.0);
        if self.space.open {
            self.space_header(ui);
            return;
        }
        self.toolbar(ui);
        ui.add_space(2.0);
        self.reading_line(ui);
    }

    /// Filtres et modes de recherche, toujours à la même place.
    fn toolbar(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        hanging_row(ui, 30.0, |ui| {
            let active = QUICK_FILTERS.iter().position(|f| f.is_on(&self.query));
            if ui.available_width() >= FILTERS_WIDTH + MODES_WIDTH {
                if text_toggle(ui, t!("Tout", "All"), active.is_none(), &pal).clicked() {
                    self.actions.push(Action::ClearFilters);
                }
                for (i, filter) in QUICK_FILTERS.iter().enumerate() {
                    if text_toggle(ui, filter.0.text(), active == Some(i), &pal).clicked() {
                        self.actions.push(Action::ToggleFilter(filter));
                    }
                }
            } else {
                let every = t!("Tous les types", "All types");
                let resp = drop_button(ui, active.map_or(every, |i| QUICK_FILTERS[i].0.text()), &pal);
                egui::Popup::menu(&resp).align(RectAlign::BOTTOM_START).show(|ui| {
                    ui.set_width(170.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    if menu_item(ui, None, every, "", active.is_none(), &pal).clicked() {
                        self.actions.push(Action::ClearFilters);
                    }
                    for (i, filter) in QUICK_FILTERS.iter().enumerate() {
                        let on = active == Some(i);
                        if menu_item(ui, None, filter.0.text(), "", on, &pal).clicked() && !on {
                            self.actions.push(Action::ToggleFilter(filter));
                        }
                    }
                });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let strict = text_toggle(ui, t!("Exact", "Exact"), self.strict, &pal).on_hover_text(t!(
                    "Prendre chaque mot à la lettre : pas de synonymes, de corrections ni d'interprétation.",
                    "Take each word literally: no synonyms, corrections or interpretation."
                ));
                if strict.clicked() {
                    self.actions.push(Action::ToggleStrict);
                }
                let content = text_toggle(ui, t!("Dans le texte", "Inside files"), self.content_mode, &pal).on_hover_text(t!(
                    "Chercher dans le contenu des fichiers : texte, Word, Excel, PowerPoint, PDF (Ctrl+Maj+F). Les fichiers en ligne ne sont jamais téléchargés.",
                    "Search the contents of files: text, Word, Excel, PowerPoint, PDF (Ctrl+Shift+F). Online files are never downloaded."
                ));
                if content.clicked() {
                    self.actions.push(Action::ToggleContent);
                }
            });
        });
    }

    /// Combien de résultats, comment la phrase a été comprise, et dans quel ordre.
    fn reading_line(&mut self, ui: &mut Ui) {
        let home = self.query.trim().is_empty();
        ui.horizontal_top(|ui| {
            let width = (ui.available_width() - if home { 0.0 } else { SORT_WIDTH }).max(120.0);
            ui.allocate_ui_with_layout(vec2(width, 30.0), Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| {
                ui.set_width(width);
                ui.set_min_height(30.0);
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                if home {
                    self.examples(ui);
                } else {
                    self.reading(ui);
                }
            });
            if !home {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| self.sort_control(ui));
            }
        });
    }

    fn examples(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        ui.colored_label(pal.muted, t!("Essayez", "Try"));
        ui.spacing_mut().item_spacing.x = 16.0;
        for example in EXAMPLES.map(Both::text) {
            // Un exemple coupé en deux n'aide personne : on s'arrête à ce qui tient.
            let needed = ui.fonts_mut(|f| f.layout_no_wrap(example.to_owned(), body(14.0), pal.text)).size().x;
            if needed > ui.available_size_before_wrap().x {
                break;
            }
            if inline_link(ui, example, None, &pal).clicked() {
                self.actions.push(Action::SetQuery(example.to_owned()));
            }
        }
    }

    fn reading(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let Some(compiled) = self.results.compiled.clone() else { return };
        if let Some(err) = &self.results.error {
            ui.colored_label(pal.danger, format!("{}  {err}", icons::WARNING));
            return;
        }
        let summary = self.summary_string();
        if !summary.is_empty() {
            ui.colored_label(pal.muted, summary);
            ui.add_space(8.0);
        }
        if self.content_running() && inline_link(ui, t!("Arrêter", "Stop"), Some(ESCAPE.text()), &pal).clicked() {
            self.actions.push(Action::CancelContent);
        }
        // Les passages désignés valent pour le texte analysé, pas pour ce qui s'est tapé depuis.
        let raw = &compiled.query.raw;
        for part in &compiled.query.reading {
            match &part.action {
                // « dont le nom contient » serait faux ici : c'est le texte des fichiers qui est lu.
                ReadingAction::None if self.results.content.is_some() => {}
                ReadingAction::None => {
                    ui.colored_label(pal.muted, &part.text);
                }
                ReadingAction::Literalize(span) => {
                    if chip(ui, &part.text, t!("Prendre ces mots à la lettre", "Take these words literally"), &pal).clicked() {
                        self.actions.push(Action::SetQuery(literalize(raw, span)));
                    }
                }
                ReadingAction::Remove(span) => {
                    if chip(ui, &part.text, t!("Retirer ce filtre", "Remove this filter"), &pal).clicked() {
                        self.actions.push(Action::SetQuery(remove_span(raw, span)));
                    }
                }
            }
        }
        for (typed, fixed) in &self.results.corrections {
            ui.colored_label(pal.muted, tf!("« {typed} » n'apparaît nulle part. Vouliez-vous dire", "“{typed}” appears nowhere. Did you mean"));
            if inline_link(ui, fixed, Some(t!("Remplacer dans la recherche", "Replace it in the search")), &pal).clicked() {
                self.actions.push(Action::SetQuery(query::replace_word(raw, typed, fixed)));
            }
            ui.colored_label(pal.muted, "?");
        }
        if !self.results.synonyms.is_empty() {
            let list = self.results.synonyms.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
            ui.colored_label(pal.muted, tf!("Cherche aussi : {list}", "Also searching: {list}"));
        }
    }

    fn sort_control(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let current = self
            .sort_override
            .or_else(|| self.results.compiled.as_ref().map(|c| c.sort()))
            .unwrap_or(SortKey::Relevance);
        let resp = drop_button(ui, sort_label(current), &pal).on_hover_text(t!("Ordre des résultats", "Order of the results"));
        egui::Popup::menu(&resp).align(RectAlign::BOTTOM_END).show(|ui| {
            ui.set_width(170.0);
            ui.spacing_mut().item_spacing.y = 1.0;
            for key in [
                SortKey::Relevance,
                SortKey::DateDesc,
                SortKey::DateAsc,
                SortKey::SizeDesc,
                SortKey::SizeAsc,
                SortKey::NameAsc,
            ] {
                if menu_item(ui, None, sort_label(key), "", current == key, &pal).clicked() {
                    self.actions.push(Action::SetSort(Some(key)));
                }
            }
        });
    }

    fn summary_string(&self) -> String {
        if let Some(stats) = &self.results.content {
            let total = stats.total.load(Ordering::Relaxed);
            let scanned = stats.scanned.load(Ordering::Relaxed);
            let matched = stats.matched.load(Ordering::Relaxed);
            let cloud = stats.cloud.load(Ordering::Relaxed);
            let too_big = stats.too_big.load(Ordering::Relaxed);
            let unreadable = stats.unreadable.load(Ordering::Relaxed);
            if !self.content_running() {
                let mut details = Vec::new();
                if cloud > 0 {
                    let noun = Noun(Both("en ligne ignoré", "online file skipped"), Both("en ligne ignorés", "online files skipped"));
                    details.push(plural(cloud, noun));
                }
                if too_big > 0 {
                    details.push(plural(too_big, Noun(Both("trop volumineux", "too big"), Both("trop volumineux", "too big"))));
                }
                if unreadable > 0 {
                    details.push(plural(unreadable, Noun(Both("illisible", "unreadable"), Both("illisibles", "unreadable"))));
                }
                let verb = Noun(Both("contient", "contains"), Both("contiennent", "contain")).agreed(matched);
                // En anglais, le nom suit le second nombre : « 1 of 12 files read contains these words ».
                let mut text = if crate::lang::is_french() {
                    format!("{} sur {} lus {verb} ces mots", plural(matched, FILES), grouped(scanned))
                } else {
                    format!("{} of {} read {verb} these words", grouped(matched), plural(scanned, FILES))
                };
                if !details.is_empty() {
                    text.push_str(&format!(" ({})", details.join(", ")));
                }
                return text;
            }
            let found = Noun(Both("trouvé", "found"), Both("trouvés", "found"));
            return tf!(
                "Lecture de {} sur {}, {}",
                "Reading {} of {}, {}",
                grouped(scanned),
                plural(total, FILES),
                plural(matched, found)
            );
        }
        if self.waiting && self.submitted_at.elapsed() > Duration::from_millis(150) {
            return t!("Recherche…", "Searching…").to_owned();
        }
        let total = self.results.total;
        if total == 0 || self.results.is_home {
            return String::new();
        }
        let shown = self.results.hits.len() as u64;
        let ms = self.results.elapsed.as_secs_f64() * 1000.0;
        let timing = if ms < 1.0 { t!("moins de 1 ms", "less than 1 ms").to_owned() } else { format!("{ms:.0} ms") };
        if total > shown {
            tf!("{} premiers sur {} en {timing}", "First {} of {} in {timing}", grouped(shown), grouped(total))
        } else {
            let results = Noun(Both("résultat", "result"), Both("résultats", "results"));
            tf!("{} en {timing}", "{} in {timing}", plural(total, results))
        }
    }
}
