//! Fenêtres posées par-dessus : confirmation d'ouverture, réglages, aide.

use super::*;

const HELP_COLUMN: f32 = 232.0;

impl App {
    pub(super) fn confirm_modal(&mut self, ctx: &egui::Context) {
        let pal = self.pal;
        let Some(confirm) = &mut self.confirm else { return };
        let mut cancel = false;
        let mut open = false;
        let mut reveal = false;
        let width = dialog_width(ctx, 480.0);
        let modal = egui::Modal::new(Id::unique("confirmer")).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 12.0;
            let heading = if confirm.deceptive {
                "Ce nom de fichier est suspect"
            } else {
                "Ce fichier peut lancer un programme"
            };
            ui.horizontal(|ui| {
                ui.set_min_height(30.0);
                icon_label(ui, icons::SHIELD, 24.0, pal.danger);
                ui.label(title(20.0).into_text(heading));
            });
            let body_text = if confirm.deceptive {
                "Son nom contient des caractères invisibles capables de déguiser son extension, par exemple pour faire passer un programme pour un PDF.".to_owned()
            } else if confirm.ext.is_empty() {
                "Ouvrez-le seulement si vous savez d'où il vient.".to_owned()
            } else {
                format!("Les fichiers .{} peuvent exécuter du code sur votre ordinateur. Ouvrez-le seulement si vous savez d'où il vient.", confirm.ext)
            };
            ui.add(egui::Label::new(body_text).wrap());
            file_card(ui, &confirm.name, &confirm.path, &pal);
            if !confirm.deceptive && !confirm.ext.is_empty() {
                ui.checkbox(&mut confirm.remember, format!("Ne plus demander pour les fichiers .{}", confirm.ext));
            }
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                let cancel_btn = action_button(ui, None, "Annuler", false, &pal);
                if !confirm.focus_set {
                    // Entrée ne doit jamais ouvrir le fichier par réflexe.
                    cancel_btn.request_focus();
                    confirm.focus_set = true;
                }
                cancel = cancel_btn.clicked();
                reveal = action_button(ui, Some(icons::FOLDER_OPEN), "Voir dans le dossier", false, &pal).clicked();
                open = action_button(ui, None, "Ouvrir quand même", false, &pal).clicked();
            });
        });
        cancel |= modal.should_close();
        if open {
            self.actions.push(Action::OpenConfirmed);
        } else if reveal {
            if let Some(c) = self.confirm.take() {
                self.run_shell(ShellAction::Reveal, c.path);
            }
            self.focus_query = true;
        } else if cancel {
            self.confirm = None;
            self.focus_query = true;
        }
    }

    pub(super) fn settings_modal(&mut self, ctx: &egui::Context) {
        if self.overlay != Overlay::Settings {
            return;
        }
        let pal = self.pal;
        self.dialog(ctx, "Réglages", 520.0, |app, ui| {
            section(ui, "Apparence");
            hanging_row(ui, 30.0, |ui| {
                let like_system = format!("Comme {}", platform::SYSTEM);
                for (choice, label) in [
                    (ThemeChoice::System, like_system.as_str()),
                    (ThemeChoice::Dark, "Sombre"),
                    (ThemeChoice::Light, "Clair"),
                ] {
                    if text_toggle(ui, label, app.settings.theme == choice, &pal).clicked() {
                        app.actions.push(Action::SetTheme(choice));
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label("Taille de l'interface");
                let zoom = ui.ctx().zoom_factor();
                if icon_button(ui, icons::MINUS, "Réduire (Ctrl -)", false, &pal).clicked() {
                    app.actions.push(Action::SetZoom(zoom - 0.1));
                }
                ui.label(format!("{:.0} %", zoom * 100.0));
                if icon_button(ui, icons::PLUS, "Agrandir (Ctrl +)", false, &pal).clicked() {
                    app.actions.push(Action::SetZoom(zoom + 0.1));
                }
            });

            section(ui, "Résultats");
            let mut hide = app.settings.hide_hidden;
            if ui.checkbox(&mut hide, "Masquer les éléments cachés et système").changed() {
                app.actions.push(Action::SetHideHidden(hide));
            }

            section(ui, "Dossiers ignorés");
            if app.settings.excluded.is_empty() {
                ui.colored_label(pal.muted, "Aucun pour l'instant. Leur contenu n'apparaît jamais dans les résultats.");
            }
            for (i, path) in app.settings.excluded.clone().iter().enumerate() {
                ui.horizontal(|ui| {
                    let shown = display_safe(path);
                    let room = ui.available_width() - 44.0;
                    let short = ui.fonts_mut(|f| elide_middle(f, &shown, &[], &body(14.0), room, 0.6)).0;
                    ui.label(short).on_hover_text(shown);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, icons::CLOSE, "Ne plus ignorer", false, &pal).clicked() {
                            app.actions.push(Action::RemoveExcluded(i));
                        }
                    });
                });
            }
            if action_button(ui, Some(icons::PLUS), "Ignorer un dossier", false, &pal).clicked() {
                app.actions.push(Action::PickFolderToExclude);
            }

            section(ui, "Vie privée");
            ui.add(egui::Label::new(egui::RichText::new("Tout reste sur cet ordinateur : aucune donnée n'est envoyée. L'index contient les noms de vos fichiers, pas leur contenu.").color(pal.muted)).wrap());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if action_button(ui, Some(icons::HISTORY), "Effacer l'historique", false, &pal)
                    .on_hover_text("Oublie les fichiers ouverts et les habitudes apprises.")
                    .clicked()
                {
                    app.actions.push(Action::ClearLearning);
                }
                if action_button(ui, Some(icons::TRASH), "Supprimer l'index enregistré", false, &pal)
                    .on_hover_text("Vos disques seront relus au prochain démarrage.")
                    .clicked()
                {
                    app.actions.push(Action::ClearCache);
                }
            });
            if inline_link(ui, "Ouvrir le dossier de données", None, &pal).clicked() {
                app.actions.push(Action::OpenData);
            }
            ui.add_space(6.0);
            ui.colored_label(pal.muted, egui::RichText::new(format!("Deep Search {}", env!("CARGO_PKG_VERSION"))).size(12.5));
        });
    }

    pub(super) fn help_modal(&mut self, ctx: &egui::Context) {
        if self.overlay != Overlay::Help {
            return;
        }
        let pal = self.pal;
        self.dialog(ctx, "Chercher comme vous parlez", 660.0, |app, ui| {
            ui.add(egui::Label::new(egui::RichText::new("Écrivez naturellement. Sous la barre, chaque étiquette montre ce qui a été compris : un clic l'annule. Cliquez sur un exemple pour l'essayer.").color(pal.muted)).wrap());
            for (heading, rows) in HELP {
                section(ui, heading);
                for (example, what) in *rows {
                    help_row(ui, |ui| {
                        if inline_link(ui, example, None, &pal).clicked() {
                            app.actions.push(Action::SetOverlay(Overlay::None));
                            app.actions.push(Action::SetQuery((*example).to_owned()));
                        }
                    }, what, &pal);
                }
            }
            section(ui, "Raccourcis");
            for (keys, what) in SHORTCUTS {
                help_row(ui, |ui| key_cap(ui, keys, &pal), what, &pal);
            }
        });
    }

    /// Fenêtre titrée, dont le contenu défile quand l'écran est trop petit.
    fn dialog(&mut self, ctx: &egui::Context, heading: &str, width: f32, content: impl FnOnce(&mut App, &mut Ui)) {
        let pal = self.pal;
        let width = dialog_width(ctx, width);
        let height = (ctx.content_rect().height() - 150.0).max(140.0);
        let modal = egui::Modal::new(Id::unique(heading)).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            // Sans cela, egui borne d'office le contenu à 400 points de haut.
            ui.set_max_height(height + 60.0);
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.label(title(23.0).into_text(heading));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icons::CLOSE, "Fermer (Échap)", false, &pal).clicked() {
                        self.actions.push(Action::SetOverlay(Overlay::None));
                    }
                });
            });
            ui.add_space(4.0);
            ScrollArea::vertical().id_salt(heading).max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                // La barre de défilement ne passe pas sur le texte.
                ui.set_width(width - 14.0);
                ui.spacing_mut().item_spacing.y = 8.0;
                content(self, ui);
            });
        });
        if modal.should_close() {
            self.actions.push(Action::SetOverlay(Overlay::None));
        }
    }
}

type HelpRows = &'static [(&'static str, &'static str)];

const HELP: &[(&str, HelpRows)] = &[
    ("En langage courant", &[
        ("pdf de la semaine dernière", "type et période"),
        ("photos de 2023 de plus de 5 mo", "type, année et taille"),
        ("gros fichiers", "plus de 100 Mo, les plus gros d'abord"),
        ("rapport dans documents", "dans un dossier personnel"),
        ("vidéos les plus récentes", "avec un tri"),
    ]),
    ("Tolérant aux erreurs", &[
        ("raport", "fautes de frappe, adaptées au clavier AZERTY"),
        ("fotos", "mots qui se prononcent pareil"),
        ("gs", "initiales : gui_search"),
        ("facture", "synonymes français et anglais : invoice"),
        ("ete", "sans accents ni majuscules : Été"),
    ]),
    ("Filtres précis", &[
        ("ext:pdf,docx", "extensions"),
        ("type:image", "image, video, audio, document, archive, code, dossier"),
        ("size:>1go", "taille : >10mo, <500ko, 1mo..5mo, vide"),
        ("date:7j", "date : hier, 2024, 2024-03, >2023-06-01, 7j"),
        ("dans:compta", "dans un dossier (D: pour un lecteur)"),
        ("contenu:\"mot de passe\"", "dans le texte des fichiers"),
        ("sort:taille", "tri : date, taille, nom, pertinence"),
    ]),
    ("Mots à la lettre", &[
        ("\"compte rendu\"", "expression exacte"),
        ("rapport -brouillon", "exclure un mot"),
        ("facture|devis", "l'un ou l'autre"),
        ("rap*2024.pdf", "jokers * et ?"),
        ("re:^img_\\d+", "expression régulière"),
    ]),
];

const SHORTCUTS: &[(&str, &str)] = &[
    ("↑ ↓ Page↑ Page↓", "Parcourir les résultats"),
    ("Ctrl+Début Ctrl+Fin", "Aller au premier, au dernier"),
    ("Entrée", "Ouvrir"),
    ("Ctrl+Entrée", "Afficher dans le dossier"),
    ("Ctrl+C", "Copier le chemin"),
    ("Ctrl+L", "Revenir à la recherche"),
    ("Ctrl+P", "Afficher ou masquer le détail"),
    ("Ctrl+Maj+F", "Chercher dans le texte des fichiers"),
    ("Ctrl+E", "Exporter les résultats"),
    ("Ctrl+D", "Voir ce qui occupe vos disques"),
    ("Retour arrière", "Dans cette vue, remonter d'un dossier"),
    ("F5", "Dans cette vue, recalculer les tailles"),
    ("Suppr", "Dans cette vue, mettre à la Corbeille"),
    ("Maj+Suppr", "Dans cette vue, supprimer définitivement"),
    ("Ctrl + et Ctrl -", "Agrandir ou réduire l'interface"),
    ("Échap", "Arrêter la lecture, effacer la recherche"),
];

/// Le fichier dont parle une question : son nom, puis son dossier.
pub(super) fn file_card(ui: &mut Ui, name: &str, path: &Path, pal: &Palette) {
    Frame::new().fill(pal.bg).corner_radius(8).inner_margin(Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        // Un chemin démesuré ne doit pas repousser les boutons hors de la fenêtre.
        let folder = path.parent().map_or_else(String::new, |p| display_safe(&p.to_string_lossy()));
        ui.add(egui::Label::new(strong(14.5).into_text(format::shorten(name, 160))).wrap());
        ui.add(egui::Label::new(egui::RichText::new(format::shorten(&folder, 220)).size(13.0).color(pal.muted)).wrap());
    });
}

pub(super) fn dialog_frame(ctx: &egui::Context) -> Frame {
    Frame::window(&ctx.global_style()).inner_margin(Margin { left: 26, right: 22, top: 20, bottom: 24 })
}

/// Largeur du contenu, sans jamais toucher les bords de la fenêtre.
pub(super) fn dialog_width(ctx: &egui::Context, wanted: f32) -> f32 {
    (ctx.content_rect().width() - 110.0).min(wanted).max(260.0)
}

fn section(ui: &mut Ui, heading: &str) {
    ui.add_space(12.0);
    ui.label(title(17.0).into_text(heading));
}

/// Même colonne de gauche dans toutes les sections, pour que l'œil descende tout droit.
fn help_row(ui: &mut Ui, left: impl FnOnce(&mut Ui), what: &str, pal: &Palette) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let column = HELP_COLUMN.min(ui.available_width() * 0.5);
        ui.allocate_ui_with_layout(vec2(column, 22.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(column);
            left(ui);
        });
        ui.add(egui::Label::new(egui::RichText::new(what).size(14.0).color(pal.muted)).wrap());
    });
}
