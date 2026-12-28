//! Bas de la fenêtre : ce qui est indexé, et les messages passagers.

use super::*;
use crate::engine::space::Item;

impl App {
    pub(super) fn status_bar(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        ui.horizontal_centered(|ui| {
            let resp = self.roots_button(ui);
            if resp.clicked() {
                self.engine.refresh_drives();
            }
            self.roots_popup(&resp);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                let hint = |ui: &mut Ui, keys: &str, what: &str| {
                    ui.colored_label(pal.muted, egui::RichText::new(what).size(12.5));
                    key_cap(ui, keys, &pal);
                    ui.add_space(9.0);
                };
                let room = ui.available_width();
                if room >= 90.0 {
                    hint(ui, "F1", t!("aide", "help"));
                }
                if self.space.open {
                    if room >= 420.0 {
                        let spot = self.space.spot.is_some();
                        hint(ui, ESCAPE.text(), if spot { t!("tout montrer", "show all") } else { t!("fermer", "close") });
                        hint(ui, BACKSPACE.text(), t!("remonter", "go up"));
                        let on_file = matches!(self.space.selected, Some(Item::File(_)));
                        let on_extension = spot && self.space.selected.is_none();
                        if self.space_removable() && room >= 620.0 {
                            hint(ui, DELETE.text(), t!("Corbeille", BIN));
                        }
                        let enter = match () {
                            _ if on_extension => t!("chercher", "search"),
                            _ if on_file => t!("ouvrir", "open"),
                            _ => t!("entrer", "go in"),
                        };
                        hint(ui, ENTER.text(), enter);
                    }
                } else if self.selected.is_some() && room >= 330.0 {
                    hint(ui, CTRL_ENTER.text(), t!("dossier", "folder"));
                    hint(ui, ENTER.text(), t!("ouvrir", "open"));
                }
            });
        });
    }

    fn roots_button(&mut self, ui: &mut Ui) -> egui::Response {
        let pal = self.pal;
        let active: Vec<&RootView> = self.roots.iter().filter(|r| r.enabled && !r.covered).collect();
        let is = |test: fn(&RootPhase) -> bool| active.iter().any(|r| test(&r.phase));
        let scanning = is(|p| matches!(p, RootPhase::Scanning { refreshing: false } | RootPhase::Loading));
        let refreshing = is(|p| matches!(p, RootPhase::Scanning { refreshing: true } | RootPhase::CatchingUp));
        let entries: u64 = active.iter().map(|r| r.entries).sum();
        let seen: u64 = active.iter().map(|r| r.entries.max(r.scanned)).sum();

        let names: Vec<String> = active
            .iter()
            .map(|r| match r.spec.kind {
                RootKind::Drive(_) => r.spec.path.to_string_lossy().trim_end_matches('\\').to_owned(),
                RootKind::Folder => format::shorten(&display_safe(&r.spec.label()), 24),
            })
            .collect();
        // Au-delà de trois, la liste complète se lit dans le menu.
        let mut names_text = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        if names.len() > 3 {
            names_text.push_str(&tf!(" et {} autres", " and {} more", names.len() - 3));
        }
        let starting = !self.engine.roots_ready();
        // Rien à lire et rien en réserve : le dire, plutôt que d'annoncer « 0 élément ».
        let missing = !active.is_empty() && active.iter().all(|r| !r.spec.ready && r.entries == 0);
        let text = if starting {
            t!("Démarrage…", "Starting…").to_owned()
        } else if active.is_empty() {
            t!("Aucun lecteur activé", "No drive turned on").to_owned()
        } else if missing {
            tf!("{names_text} : non disponible", "{names_text}: not available")
        } else if scanning {
            tf!("{names_text} : lecture en cours, {} éléments", "{names_text}: reading, {} items", compact_count(seen))
        } else if refreshing {
            tf!("{names_text} : {} éléments, mise à jour en cours", "{names_text}: {} items, updating", compact_count(entries))
        } else {
            tf!("{names_text} : {}", "{names_text}: {}", plural_compact(entries))
        };
        let dot = match () {
            _ if missing || (active.is_empty() && !starting) => pal.danger,
            _ if starting || scanning || refreshing => pal.muted,
            _ => pal.ok,
        };
        let galley = ui.fonts_mut(|f| f.layout_no_wrap(text.clone(), body(13.0), pal.text));
        let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 44.0, 26.0), Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tf!("Lecteurs et dossiers : {text}", "Drives and folders: {text}")));
        let resp = resp.on_hover_text(t!("Choisir les lecteurs et dossiers indexés", "Choose the drives and folders to index")).on_hover_cursor(CursorIcon::PointingHand);
        if resp.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(7), pal.hover);
        }
        let y = rect.center().y;
        ui.painter().circle_filled(pos2(rect.left() + 11.0, y), 4.0, dot);
        ui.painter().galley(pos2(rect.left() + 23.0, y - galley.size().y / 2.0), galley, pal.text);
        icon_at(ui.painter(), pos2(rect.right() - 10.0, y), icons::CARET_DOWN, 11.0, pal.muted);
        focus_ring(ui, &resp, &pal);
        resp
    }

    fn roots_popup(&mut self, button: &egui::Response) {
        let pal = self.pal;
        let ctx = button.ctx.clone();
        let screen = ctx.content_rect();
        let width = (screen.width() - 60.0).clamp(300.0, 470.0);
        egui::Popup::from_toggle_button_response(button)
            .align(RectAlign::TOP_START)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(width)
            .frame(Frame::popup(&ctx.global_style()).inner_margin(Margin::same(18)).fill(pal.panel))
            .show(|ui| {
                ui.set_width(width);
                ui.set_max_height(screen.height() - 120.0);
                ui.label(title(18.0).into_text(t!("Lecteurs et dossiers indexés", "Indexed drives and folders")));
                ui.add_space(6.0);
                let roots = self.roots.clone();
                ScrollArea::vertical().max_height((screen.height() - 210.0).max(90.0)).show(ui, |ui| {
                    ui.set_width(width);
                    for r in &roots {
                        self.root_row(ui, r);
                    }
                });
                ui.add_space(8.0);
                if action_button(ui, Some(icons::PLUS), t!("Ajouter un dossier", "Add a folder"), false, &pal).clicked() {
                    self.actions.push(Action::PickFolderToIndex);
                }
            });
    }

    fn root_row(&mut self, ui: &mut Ui, r: &RootView) {
        let pal = self.pal;
        let available = r.spec.ready;
        let state = if !available {
            let state = if r.entries > 0 {
                t!("non disponible, index conservé", "not available, index kept")
            } else {
                t!("non disponible", "not available")
            };
            state.to_owned()
        } else if !r.enabled {
            let state = if r.spec.cloud { t!("en ligne, désactivé par défaut", "online, off by default") } else { t!("désactivé", "off") };
            state.to_owned()
        } else if r.covered {
            t!("déjà couvert", "already covered").to_owned()
        } else {
            match r.phase {
                RootPhase::Idle | RootPhase::Loading => t!("chargement…", "loading…").to_owned(),
                RootPhase::CatchingUp => tf!("{}, vérification", "{}, checking", plural_compact(r.entries)),
                RootPhase::Scanning { refreshing: false } => tf!("{} vus", "{} seen", compact_count(r.scanned)),
                RootPhase::Scanning { refreshing: true } => tf!("{}, mise à jour", "{}, updating", plural_compact(r.entries)),
                RootPhase::Ready => plural_compact(r.entries),
            }
        };
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            // Les boutons et l'état d'abord : le nom prend la place qui reste.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if r.spec.kind == RootKind::Folder
                    && icon_button(ui, icons::TRASH, t!("Retirer ce dossier de l'index", "Remove this folder from the index"), false, &pal).clicked()
                {
                    self.actions.push(Action::RemoveFolder(r.spec.path.clone()));
                }
                if r.enabled
                    && r.phase == RootPhase::Ready
                    && !r.covered
                    && available
                    && icon_button(ui, icons::REFRESH, t!("Tout relire maintenant", "Read everything again now"), false, &pal).clicked()
                {
                    self.actions.push(Action::Rescan(r.spec.path.clone()));
                }
                if r.denied > 0 {
                    let samples = r.denied_samples.iter().take(12).map(|x| x.text()).collect::<Vec<_>>().join("\n");
                    let unread = Noun(
                        Both("dossier protégé n'a pas pu être lu", "protected folder could not be read"),
                        Both("dossiers protégés n'ont pas pu être lus", "protected folders could not be read"),
                    );
                    let tip = format!("{}.\n{samples}", plural(r.denied, unread));
                    icon_label(ui, icons::INFO, 16.0, pal.muted).on_hover_text(tip.trim_end());
                }
                ui.colored_label(pal.muted, egui::RichText::new(state).size(13.0));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let icon = if r.spec.cloud {
                        icons::CLOUD
                    } else if r.spec.kind == RootKind::Folder {
                        icons::FOLDERS
                    } else {
                        icons::DRIVE
                    };
                    let mut on = r.enabled;
                    let label = display_safe(&r.spec.label());
                    let room = ui.available_width() - 60.0;
                    let short = ui.fonts_mut(|f| elide_middle(f, &label, &[], &body(14.0), room, 0.4)).0;
                    // Une racine absente reste décochable : on peut vouloir l'oublier.
                    let check = egui::Checkbox::new(&mut on, format!("{icon}  {short}"));
                    let resp = ui.add_enabled(available || r.enabled, check).on_hover_text(display_safe(&r.spec.path.to_string_lossy()));
                    if resp.changed() {
                        self.actions.push(Action::ToggleRoot(r.spec.path.clone(), on));
                    }
                });
            });
        });
        if r.spec.cloud && r.enabled {
            let text = t!(
                "Seuls les noms sont indexés : le contenu n'est jamais téléchargé.",
                "Only names are indexed: the contents are never downloaded."
            );
            ui.add(egui::Label::new(egui::RichText::new(text).size(12.5).color(pal.muted)).wrap());
        }
    }

    pub(super) fn paint_toasts(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let pal = self.pal;
        let width = (ctx.content_rect().width() - 80.0).min(400.0);
        egui::Area::new(Id::unique("notifications"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -50.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.with_layout(Layout::top_down(Align::Max), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for t in &self.toasts {
                        let (icon, color) = if t.error { (icons::WARNING, pal.danger) } else { (icons::CHECK, pal.ok) };
                        let mut job = LayoutJob::simple(t.text.clone(), body(14.0), pal.text, width);
                        job.wrap.break_anywhere = false;
                        let galley = ui.fonts_mut(|f| f.layout_job(job));
                        Frame::popup(&ctx.global_style())
                            .fill(pal.panel)
                            .stroke(Stroke::new(1.0, if t.error { pal.danger } else { pal.line }))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    // Dessinée de droite à gauche : le texte d'abord, puis son icône devant.
                                    ui.add(egui::Label::new(galley).selectable(false));
                                    icon_label(ui, icon, 16.0, color);
                                });
                            });
                    }
                });
            });
    }
}

fn plural_compact(n: u64) -> String {
    match n {
        0..10_000 => plural(n, Noun(Both("élément", "item"), Both("éléments", "items"))),
        // « 3,8 M d'éléments », mais « 694 k éléments ».
        10_000..1_000_000 => tf!("{} éléments", "{} items", compact_count(n)),
        _ => tf!("{} d'éléments", "{} items", compact_count(n)),
    }
}
