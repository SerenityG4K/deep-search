//! La liste des résultats, et ce qui la remplace quand elle est vide.

use super::*;

const ROW_HEIGHT: f32 = 54.0;
const ROW_HEIGHT_SNIPPET: f32 = 76.0;
const HEADER_HEIGHT: f32 = 44.0;
/// Début du texte d'une ligne ; les titres et l'écran vide s'y alignent.
const TEXT_X: f32 = PAGE_LEFT + FIELD_INDENT;
const RIGHT_MARGIN: f32 = 24.0;
const DATE_WIDTH: f32 = 104.0;
const SIZE_WIDTH: f32 = 80.0;
/// En dessous, la date et la taille s'empilent au lieu de former deux colonnes.
const TWO_COLUMNS: f32 = 600.0;

/// Texte d'une ligne, coupé à la bonne largeur. Pas de `Galley` ici : egui les périme
/// quand il refait sa texture de caractères, par exemple au changement de zoom.
pub(super) struct RowText {
    width: f32,
    name: LayoutJob,
    place: LayoutJob,
    snippet: Option<LayoutJob>,
}

/// Sous un titre comme sous une ligne, la même grille : seul le titre est moins haut.
#[derive(Clone, Copy)]
struct Rows {
    row: f32,
    headers: [Option<usize>; 2],
}

impl Rows {
    fn top(&self, slot: usize) -> f32 {
        let above = self.headers.iter().flatten().filter(|h| **h < slot).count() as f32;
        slot as f32 * self.row - above * (self.row - HEADER_HEIGHT)
    }

    fn height(&self, slot: usize) -> f32 {
        if self.headers.contains(&Some(slot)) { HEADER_HEIGHT } else { self.row }
    }

    fn visible(&self, view: egui::Rangef, total: usize) -> Range<usize> {
        let mut first = (view.min / self.row).max(0.0) as usize;
        while first < total && self.top(first) + self.height(first) <= view.min {
            first += 1;
        }
        let mut last = first;
        while last < total && self.top(last) < view.max {
            last += 1;
        }
        first..last
    }
}

impl App {
    fn rows_geometry(&self) -> Rows {
        let row = if self.results.content.is_some() { ROW_HEIGHT_SNIPPET } else { ROW_HEIGHT };
        let mut found = self.headers.iter().copied();
        Rows { row, headers: [found.next(), found.next()] }
    }

    /// De combien faire défiler pour qu'une ligne insérée à cette place ne pousse pas
    /// ce qui est en train d'être lu.
    pub(super) fn shift_for_insertion(&self, at: usize) -> f32 {
        let rows = self.rows_geometry();
        if self.scroll_offset > 0.0 && rows.top(at) < self.scroll_offset + self.scroll_shift { rows.row } else { 0.0 }
    }

    /// Nombre de lignes d'un écran, pour Page haut et Page bas.
    pub(super) fn page_rows(&self) -> i32 {
        ((self.view_height / self.rows_geometry().row) as i32 - 1).max(1)
    }

    pub(super) fn results_panel(&mut self, ui: &mut Ui) {
        if self.slots.is_empty() {
            ScrollArea::vertical().id_salt("vide").auto_shrink([false, false]).show(ui, |ui| self.empty_state(ui));
        } else {
            self.results_list(ui);
        }
    }

    fn results_list(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let rows = self.rows_geometry();
        let total = self.slots.len();

        let mut area = ScrollArea::vertical().id_salt("liste").auto_shrink([false, false]);
        let reveal = std::mem::take(&mut self.scroll_to_selection);
        let shift = std::mem::take(&mut self.scroll_shift);
        if shift > 0.0 {
            self.scroll_offset += shift;
            area = area.vertical_scroll_offset(self.scroll_offset);
        }
        if std::mem::take(&mut self.list_scroll_reset) {
            area = area.vertical_scroll_offset(0.0);
        } else if let Some(s) = self.selected.filter(|_| reveal) {
            // Remonter au premier élément montre aussi le titre qui le précède.
            let first = if s > 0 && self.headers.contains(&(s - 1)) { s - 1 } else { s };
            let (top, bottom) = (rows.top(first), rows.top(s) + rows.height(s));
            if top < self.scroll_offset {
                area = area.vertical_scroll_offset(top);
            } else if bottom > self.scroll_offset + self.view_height {
                area = area.vertical_scroll_offset(bottom - self.view_height);
            }
        }

        let ctx = ui.ctx().clone();
        let out = area.show_viewport(ui, |ui, view| {
            let width = ui.available_width();
            let origin = ui.min_rect().min;
            ui.allocate_space(vec2(width, rows.top(total) + 8.0));
            for slot in rows.visible(view.y_range(), total) {
                let rect = Rect::from_min_size(origin + vec2(0.0, rows.top(slot)), vec2(width, rows.height(slot)));
                if let Some(Slot::Header(title_text)) = self.slots.get(slot) {
                    let resp = ui.interact(rect, Id::unique(("titre", slot)), Sense::hover());
                    resp.widget_info(|| WidgetInfo::labeled(Role::Heading, true, title_text.text()));
                    let galley = ui.fonts_mut(|f| f.layout_no_wrap(title_text.text().to_owned(), title(17.0), pal.text));
                    ui.painter().galley(pos2(rect.left() + PAGE_LEFT, rect.bottom() - 10.0 - galley.size().y), galley, pal.text);
                    continue;
                }
                self.ensure_row(&ctx, slot);
                // Au clavier, les flèches parcourent la liste : la touche Tab n'a pas à y passer.
                let resp = ui.interact(rect, Id::unique(("ligne", slot)), Sense::CLICK);
                let selected = self.selected == Some(slot);
                let Some(row) = self.rows.get_mut(&slot) else { continue };
                fit_row(ui, row, width, &pal);
                resp.widget_info(|| {
                    WidgetInfo::selected(Role::Button, true, selected, format!("{}, {}", row.name, row.place))
                });
                paint_row(ui, rect, row, selected, resp.hovered() || resp.context_menu_opened(), &pal);
                let is_dir = row.flags & F_DIR != 0;

                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                if resp.clicked() || resp.secondary_clicked() {
                    self.actions.push(Action::Select(slot));
                }
                if resp.double_clicked() {
                    self.actions.push(Action::Open(slot));
                }
                if resp.secondary_clicked() {
                    self.row_menu = Some(egui::Popup::default_response_id(&resp));
                }
                let actions = &mut self.actions;
                resp.context_menu(|ui| context_menu(ui, slot, is_dir, actions, &pal));
            }
        });
        self.scroll_offset = out.state.clamped_offset().y;
        self.view_height = out.inner_rect.height();
    }

    fn empty_state(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let enabled = self.roots.iter().filter(|r| r.enabled).count();
        let first_time = |r: &&RootView| r.enabled && matches!(r.phase, RootPhase::Loading | RootPhase::Scanning { refreshing: false });
        let is_scanning = self.roots.iter().any(|r| first_time(&r));
        let scanned: u64 = self.roots.iter().filter(first_time).map(|r| r.scanned).sum();
        let query = self.query.trim().to_owned();
        let has_reading = self.results.compiled.as_ref().is_some_and(|c| !c.query.reading.is_empty());

        let margin = Margin { left: TEXT_X as i8, right: RIGHT_MARGIN as i8, top: 36, bottom: 16 };
        Frame::new().inner_margin(margin).show(ui, |ui| {
            ui.set_max_width(560.0);
            ui.spacing_mut().item_spacing.y = 12.0;
            let headline = |ui: &mut Ui, text: &str| {
                ui.add(egui::Label::new(title(25.0).into_text(text)).wrap());
            };
            let say = |ui: &mut Ui, text: &str| {
                ui.add(egui::Label::new(egui::RichText::new(text).size(15.0).color(pal.muted)).wrap());
            };
            if enabled == 0 && self.engine.roots_ready() {
                headline(ui, t!("Aucun lecteur n'est activé", "No drive is turned on"));
                say(ui, t!(
                    "Choisissez au moins un lecteur ou un dossier, en bas de la fenêtre, pour commencer à chercher.",
                    "Choose at least one drive or folder, at the bottom of the window, to start searching."
                ));
                return;
            }
            if let Some(err) = self.results.error.clone().filter(|_| !query.is_empty()) {
                headline(ui, t!("Cette recherche n'a pas pu être lue", "This search could not be read"));
                say(ui, &err);
                return;
            }
            if query.is_empty() {
                if is_scanning {
                    headline(ui, t!("Première lecture de vos disques", "Reading your disks for the first time"));
                    say(ui, &tf!(
                        "{} éléments déjà vus. Cherchez sans attendre : les résultats s'ajoutent au fur et à mesure. Les prochains démarrages seront immédiats.",
                        "{} items seen so far. Search right away: results are added as they are found. The next starts will be immediate.",
                        grouped(scanned)
                    ));
                } else {
                    headline(ui, t!("Tapez ce dont vous vous souvenez", "Type what you remember"));
                    say(ui, t!(
                        "Inutile de connaître le nom exact : les fautes, les accents, les synonymes et les phrases comme « photos de 2023 » sont compris.",
                        "No need for the exact name: typos, synonyms and phrases like “photos from 2023” are understood."
                    ));
                }
                return;
            }
            if self.waiting || self.content_running() {
                return;
            }
            headline(ui, &tf!("Rien ne correspond à « {} »", "Nothing matches “{}”", format::shorten(&display_safe(&query), 60)));
            if is_scanning {
                say(ui, &tf!(
                    "La lecture des disques continue ({} éléments vus) : ce fichier n'a peut-être pas encore été atteint.",
                    "The disks are still being read ({} items seen): this file may not have been reached yet.",
                    grouped(scanned)
                ));
            }
            if has_reading {
                say(ui, t!(
                    "Vous pouvez retirer un filtre en cliquant dessus, au-dessus de cette liste.",
                    "You can remove a filter by clicking it, above this list."
                ));
            }
            if !self.content_mode && inline_link(ui, t!("Chercher ces mots dans le texte des fichiers", "Search for these words inside files"), None, &pal).clicked() {
                self.actions.push(Action::ToggleContent);
            }
            if self.strict && inline_link(ui, t!("Désactiver le mode exact", "Turn off exact mode"), None, &pal).clicked() {
                self.actions.push(Action::ToggleStrict);
            }
            if self.settings.hide_hidden && inline_link(ui, t!("Inclure les éléments cachés", "Include hidden items"), None, &pal).clicked() {
                self.actions.push(Action::SetHideHidden(false));
            }
        });
    }
}

fn fit_row(ui: &Ui, row: &mut Row, width: f32, pal: &Palette) {
    if row.text.as_ref().is_some_and(|t| (t.width - width).abs() < 0.5) {
        return;
    }
    let full = (width - TEXT_X - RIGHT_MARGIN).max(80.0);
    let (name_room, place_room) = if width >= TWO_COLUMNS {
        (full - DATE_WIDTH - SIZE_WIDTH - 24.0, full)
    } else {
        (full - DATE_WIDTH - 12.0, full - DATE_WIDTH - 12.0)
    };
    let badges = [F_DECEPTIVE, F_CLOUD, F_LINK].iter().filter(|f| row.flags & **f != 0).count() as f32;
    let name_room = (name_room - badges * 20.0).max(60.0);
    let (name_font, small) = (body(15.5), body(13.0));
    let (name, name_ranges) = ui.fonts_mut(|f| elide_middle(f, &row.name, &row.name_ranges, &name_font, name_room, 0.3));
    let (place, place_ranges) = ui.fonts_mut(|f| elide_steps(f, &row.place, &row.place_ranges, &small, place_room));
    let name = highlight_job(&name, &name_ranges, &name_font, pal.text, pal, Some(name_room + 8.0));
    let mut place = highlight_job(&place, &place_ranges, &small, pal.muted, pal, Some(place_room + 8.0));
    // Sur le chemin, un surlignage plus discret : le nom reste ce qu'on lit d'abord.
    for section in &mut place.sections {
        if section.format.background != Color32::TRANSPARENT {
            section.format.background = pal.marker.gamma_multiply(0.28);
            section.format.color = pal.text;
        }
    }
    let snippet =
        row.snippet.as_ref().map(|(text, ranges)| highlight_job(text, ranges, &small, pal.text, pal, Some(full)));
    row.text = Some(RowText { width, name, place, snippet });
}

fn paint_row(ui: &Ui, rect: Rect, row: &Row, selected: bool, hovered: bool, pal: &Palette) {
    let painter = ui.painter();
    let bg = rect.shrink2(vec2(10.0, 1.0));
    if selected {
        painter.rect_filled(bg, CornerRadius::same(9), pal.selected);
    } else if hovered {
        painter.rect_filled(bg, CornerRadius::same(9), pal.hover);
    }
    let center = pos2(rect.left() + PAGE_LEFT + 11.0, rect.top() + 27.0);
    icon_at(painter, center, icons::for_kind(row.kind), 22.0, pal.tint(row.kind));
    let Some(text) = &row.text else { return };
    let lay = |job: &LayoutJob| ui.fonts_mut(|f| f.layout_job(job.clone()));
    let x = rect.left() + TEXT_X;
    let name = lay(&text.name);
    let mut badge_x = x + name.size().x + 8.0;
    painter.galley(pos2(x, rect.top() + 7.0), name, pal.text);
    painter.galley(pos2(x, rect.top() + 29.0), lay(&text.place), pal.muted);
    if let Some(snippet) = &text.snippet {
        painter.galley(pos2(x, rect.top() + 51.0), lay(snippet), pal.text);
    }
    for (flag, icon, color) in [
        (F_DECEPTIVE, icons::WARNING, pal.danger),
        (F_CLOUD, icons::CLOUD, pal.muted),
        (F_LINK, icons::LINK, pal.muted),
    ] {
        if row.flags & flag != 0 {
            icon_at(painter, pos2(badge_x + 7.0, rect.top() + 17.0), icon, 14.0, color);
            badge_x += 20.0;
        }
    }

    let right = rect.right() - RIGHT_MARGIN;
    let first_line = rect.top() + 17.0;
    let size_at =
        if rect.width() >= TWO_COLUMNS { pos2(right - DATE_WIDTH, first_line) } else { pos2(right, rect.top() + 37.0) };
    painter.text(pos2(right, first_line), Align2::RIGHT_CENTER, &row.date, body(13.0), pal.muted);
    painter.text(size_at, Align2::RIGHT_CENTER, &row.size, body(13.0), pal.muted);
}

fn context_menu(ui: &mut Ui, slot: usize, is_dir: bool, actions: &mut Vec<Action>, pal: &Palette) {
    ui.set_width(290.0);
    ui.spacing_mut().item_spacing.y = 1.0;
    let mut item = |ui: &mut Ui, icon: &str, label: &str, keys: &str, action: Action| {
        if menu_item(ui, Some(icon), label, keys, false, pal).clicked() {
            actions.push(action);
        }
    };
    item(ui, icons::OPEN, t!("Ouvrir", "Open"), ENTER.text(), Action::Open(slot));
    if !is_dir {
        if platform::CAN_OPEN_WITH {
            item(ui, icons::APP, t!("Ouvrir avec…", "Open with…"), "", Action::ShellOn(slot, ShellAction::OpenWith));
        }
    }
    item(ui, icons::FOLDER_OPEN, t!("Afficher dans le dossier", "Show in folder"), CTRL_ENTER.text(), Action::ShellOn(slot, ShellAction::Reveal));
    ui.separator();
    item(ui, icons::COPY, t!("Copier le chemin", "Copy the path"), "Ctrl+C", Action::Copy(slot, CopyWhat::Path));
    item(ui, icons::FILE_TEXT, t!("Copier le nom", "Copy the name"), "", Action::Copy(slot, CopyWhat::Name));
    item(ui, icons::FOLDER, t!("Copier le dossier", "Copy the folder"), "", Action::Copy(slot, CopyWhat::Folder));
    ui.separator();
    let label = if is_dir { t!("Chercher dans ce dossier", "Search in this folder") } else { t!("Chercher dans le même dossier", "Search in the same folder") };
    item(ui, icons::TEXT_SEARCH, label, "", Action::SearchInFolder(slot));
    item(ui, icons::SPACE, t!("Voir la place occupée", "See the space it takes"), "", Action::ShowSpace(slot));
    item(ui, icons::INFO, t!("Propriétés", "Properties"), "", Action::ShellOn(slot, ShellAction::Properties));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_shorter_than_rows_and_nothing_overlaps() {
        let rows = Rows { row: 54.0, headers: [Some(0), Some(6)] };
        for slot in 0..200 {
            assert_eq!(rows.top(slot) + rows.height(slot), rows.top(slot + 1), "ligne {slot}");
        }
        for start in 0..2000 {
            let view = egui::Rangef::new(start as f32 * 3.0, start as f32 * 3.0 + 400.0);
            let seen = rows.visible(view, 200);
            let expected: Vec<usize> =
                (0..200).filter(|s| rows.top(*s) + rows.height(*s) > view.min && rows.top(*s) < view.max).collect();
            assert_eq!(seen.collect::<Vec<_>>(), expected, "à {start}");
        }
    }
}
