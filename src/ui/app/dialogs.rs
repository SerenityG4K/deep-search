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
                t!("Ce nom de fichier est suspect", "This file name is suspicious")
            } else {
                t!("Ce fichier peut lancer un programme", "This file can run a program")
            };
            ui.horizontal(|ui| {
                ui.set_min_height(30.0);
                icon_label(ui, icons::SHIELD, 24.0, pal.danger);
                ui.label(title(20.0).into_text(heading));
            });
            let body_text = if confirm.deceptive {
                t!(
                    "Son nom contient des caractères invisibles capables de déguiser son extension, par exemple pour faire passer un programme pour un PDF.",
                    "Its name contains invisible characters that can disguise its extension, for example to pass a program off as a PDF."
                )
                .to_owned()
            } else if confirm.ext.is_empty() {
                t!("Ouvrez-le seulement si vous savez d'où il vient.", "Open it only if you know where it comes from.").to_owned()
            } else {
                tf!(
                    "Les fichiers .{} peuvent exécuter du code sur votre ordinateur. Ouvrez-le seulement si vous savez d'où il vient.",
                    ".{} files can run code on your computer. Open this one only if you know where it comes from.",
                    confirm.ext
                )
            };
            ui.add(egui::Label::new(body_text).wrap());
            file_card(ui, &confirm.name, &confirm.path, &pal);
            if !confirm.deceptive && !confirm.ext.is_empty() {
                ui.checkbox(&mut confirm.remember, tf!("Ne plus demander pour les fichiers .{}", "Do not ask again for .{} files", confirm.ext));
            }
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                let cancel_btn = action_button(ui, None, t!("Annuler", "Cancel"), false, &pal);
                if !confirm.focus_set {
                    // Entrée ne doit jamais ouvrir le fichier par réflexe.
                    cancel_btn.request_focus();
                    confirm.focus_set = true;
                }
                cancel = cancel_btn.clicked();
                reveal = action_button(ui, Some(icons::FOLDER_OPEN), t!("Voir dans le dossier", "Show in folder"), false, &pal).clicked();
                open = action_button(ui, None, t!("Ouvrir quand même", "Open anyway"), false, &pal).clicked();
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
        self.dialog(ctx, "reglages", t!("Réglages", "Settings"), 520.0, |app, ui| {
            let like_system = tf!("Comme {}", "Same as {}", platform::SYSTEM);
            section(ui, t!("Langue", "Language"));
            hanging_row(ui, 30.0, |ui| {
                // Chaque langue porte son propre nom : on doit pouvoir revenir à la sienne.
                for (choice, label) in [
                    (LanguageChoice::System, like_system.as_str()),
                    (LanguageChoice::French, "Français"),
                    (LanguageChoice::English, "English"),
                ] {
                    if text_toggle(ui, label, app.settings.language == choice, &pal).clicked() {
                        app.actions.push(Action::SetLanguage(choice));
                    }
                }
            });

            section(ui, t!("Apparence", "Appearance"));
            hanging_row(ui, 30.0, |ui| {
                for (choice, label) in [
                    (ThemeChoice::System, like_system.as_str()),
                    (ThemeChoice::Dark, t!("Sombre", "Dark")),
                    (ThemeChoice::Light, t!("Clair", "Light")),
                ] {
                    if text_toggle(ui, label, app.settings.theme == choice, &pal).clicked() {
                        app.actions.push(Action::SetTheme(choice));
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(t!("Taille de l'interface", "Interface size"));
                let zoom = ui.ctx().zoom_factor();
                if icon_button(ui, icons::MINUS, t!("Réduire (Ctrl -)", "Smaller (Ctrl -)"), false, &pal).clicked() {
                    app.actions.push(Action::SetZoom(zoom - 0.1));
                }
                ui.label(format::percent(&format!("{:.0}", zoom * 100.0)));
                if icon_button(ui, icons::PLUS, t!("Agrandir (Ctrl +)", "Larger (Ctrl +)"), false, &pal).clicked() {
                    app.actions.push(Action::SetZoom(zoom + 0.1));
                }
            });

            section(ui, t!("Résultats", "Results"));
            let mut hide = app.settings.hide_hidden;
            if ui.checkbox(&mut hide, t!("Masquer les éléments cachés et système", "Hide hidden and system items")).changed() {
                app.actions.push(Action::SetHideHidden(hide));
            }

            section(ui, t!("Dossiers ignorés", "Ignored folders"));
            if app.settings.excluded.is_empty() {
                let none = t!(
                    "Aucun pour l'instant. Leur contenu n'apparaît jamais dans les résultats.",
                    "None for now. Their contents never appear in the results."
                );
                ui.colored_label(pal.muted, none);
            }
            for (i, path) in app.settings.excluded.clone().iter().enumerate() {
                ui.horizontal(|ui| {
                    let shown = display_safe(path);
                    let room = ui.available_width() - 44.0;
                    let short = ui.fonts_mut(|f| elide_middle(f, &shown, &[], &body(14.0), room, 0.6)).0;
                    ui.label(short).on_hover_text(shown);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, icons::CLOSE, t!("Ne plus ignorer", "Stop ignoring"), false, &pal).clicked() {
                            app.actions.push(Action::RemoveExcluded(i));
                        }
                    });
                });
            }
            if action_button(ui, Some(icons::PLUS), t!("Ignorer un dossier", "Ignore a folder"), false, &pal).clicked() {
                app.actions.push(Action::PickFolderToExclude);
            }

            section(ui, t!("Vie privée", "Privacy"));
            let promise = t!(
                "Tout reste sur cet ordinateur : aucune donnée n'est envoyée. L'index contient les noms de vos fichiers, pas leur contenu.",
                "Everything stays on this computer: nothing is sent anywhere. The index holds the names of your files, not their contents."
            );
            ui.add(egui::Label::new(egui::RichText::new(promise).color(pal.muted)).wrap());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if action_button(ui, Some(icons::HISTORY), t!("Effacer l'historique", "Clear the history"), false, &pal)
                    .on_hover_text(t!("Oublie les fichiers ouverts et les habitudes apprises.", "Forgets the files you opened and the habits it learned."))
                    .clicked()
                {
                    app.actions.push(Action::ClearLearning);
                }
                if action_button(ui, Some(icons::TRASH), t!("Supprimer l'index enregistré", "Delete the saved index"), false, &pal)
                    .on_hover_text(t!("Vos disques seront relus au prochain démarrage.", "Your disks will be read again at the next start."))
                    .clicked()
                {
                    app.actions.push(Action::ClearCache);
                }
            });
            if inline_link(ui, t!("Ouvrir le dossier de données", "Open the data folder"), None, &pal).clicked() {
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
        self.dialog(ctx, "aide", t!("Chercher comme vous parlez", "Search the way you speak"), 660.0, |app, ui| {
            let intro = t!(
                "Écrivez naturellement. Sous la barre, chaque étiquette montre ce qui a été compris : un clic l'annule. Cliquez sur un exemple pour l'essayer.",
                "Write naturally. Under the search box, each label shows what was understood: click it to undo it. Click an example to try it."
            );
            ui.add(egui::Label::new(egui::RichText::new(intro).color(pal.muted)).wrap());
            for (heading, rows) in HELP {
                section(ui, heading.text());
                for (example, what) in *rows {
                    let example = example.text();
                    help_row(ui, |ui| {
                        if inline_link(ui, example, None, &pal).clicked() {
                            app.actions.push(Action::SetOverlay(Overlay::None));
                            app.actions.push(Action::SetQuery(example.to_owned()));
                        }
                    }, what.text(), &pal);
                }
            }
            section(ui, t!("Raccourcis", "Shortcuts"));
            for (keys, what) in SHORTCUTS {
                help_row(ui, |ui| key_cap(ui, keys.text(), &pal), what.text(), &pal);
            }
        });
    }

    /// Fenêtre titrée, dont le contenu défile quand l'écran est trop petit.
    fn dialog(&mut self, ctx: &egui::Context, id: &str, heading: &str, width: f32, content: impl FnOnce(&mut App, &mut Ui)) {
        let pal = self.pal;
        let width = dialog_width(ctx, width);
        let height = (ctx.content_rect().height() - 150.0).max(140.0);
        let modal = egui::Modal::new(Id::unique(id)).frame(dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            // Sans cela, egui borne d'office le contenu à 400 points de haut.
            ui.set_max_height(height + 60.0);
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.label(title(23.0).into_text(heading));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icons::CLOSE, t!("Fermer (Échap)", "Close (Esc)"), false, &pal).clicked() {
                        self.actions.push(Action::SetOverlay(Overlay::None));
                    }
                });
            });
            ui.add_space(4.0);
            ScrollArea::vertical().id_salt(id).max_height(height).auto_shrink([false, true]).show(ui, |ui| {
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

type HelpRows = &'static [(Both, Both)];

/// Des exemples à essayer. Chacun doit être compris dans sa langue.
pub(super) const HELP: &[(Both, HelpRows)] = &[
    (Both("En langage courant", "In plain words"), &[
        (Both("pdf de la semaine dernière", "pdf from last week"), Both("type et période", "type and period")),
        (Both("photos de 2023 de plus de 5 mo", "photos from 2023 over 5 mb"), Both("type, année et taille", "type, year and size")),
        (Both("gros fichiers", "big files"), Both("plus de 100 Mo, les plus gros d'abord", "over 100 MB, largest first")),
        (Both("rapport dans documents", "report in documents"), Both("dans un dossier personnel", "in a personal folder")),
        (Both("vidéos les plus récentes", "most recent videos"), Both("avec un tri", "in a given order")),
    ]),
    (Both("Tolérant aux erreurs", "Forgiving"), &[
        (Both("raport", "reprot"), Both("fautes de frappe, adaptées au clavier AZERTY", "typos, knowing which keys sit side by side")),
        (Both("fotos", "fotos"), Both("mots qui se prononcent pareil", "words that sound alike")),
        (Both("gs", "gs"), Both("initiales : gui_search", "initials: gui_search")),
        (Both("facture", "invoice"), Both("synonymes français et anglais : invoice", "synonyms in English and French: facture")),
        (Both("ete", "cafe"), Both("sans accents ni majuscules : Été", "without accents or capitals: Café")),
    ]),
    (Both("Filtres précis", "Exact filters"), &[
        (Both("ext:pdf,docx", "ext:pdf,docx"), Both("extensions", "extensions")),
        (Both("type:image", "type:image"), Both("image, video, audio, document, archive, code, dossier", "image, video, audio, document, archive, code, folder")),
        (Both("size:>1go", "size:>1gb"), Both("taille : >10mo, <500ko, 1mo..5mo, vide", "size: >10mb, <500kb, 1mb..5mb, empty")),
        (Both("date:7j", "date:7d"), Both("date : hier, 2024, 2024-03, >2023-06-01, 7j", "date: yesterday, 2024, 2024-03, >2023-06-01, 7d")),
        (Both("dans:compta", "in:projects"), Both("dans un dossier (D: pour un lecteur)", "in a folder (D: for a drive)")),
        (Both("contenu:\"mot de passe\"", "content:\"some words\""), Both("dans le texte des fichiers", "in the text of files")),
        (Both("sort:taille", "sort:size"), Both("tri : date, taille, nom, pertinence", "order: date, size, name, relevance")),
    ]),
    (Both("Mots à la lettre", "Exact words"), &[
        (Both("\"compte rendu\"", "\"annual report\""), Both("expression exacte", "exact phrase")),
        (Both("rapport -brouillon", "report -draft"), Both("exclure un mot", "leave a word out")),
        (Both("facture|devis", "invoice|quote"), Both("l'un ou l'autre", "either one")),
        (Both("rap*2024.pdf", "rep*2024.pdf"), Both("jokers * et ?", "wildcards * and ?")),
        (Both("re:^img_\\d+", "re:^img_\\d+"), Both("expression régulière", "regular expression")),
    ]),
];

const SHORTCUTS: &[(Both, Both)] = &[
    (Both("↑ ↓ Page↑ Page↓", "↑ ↓ PgUp PgDn"), Both("Parcourir les résultats", "Move through the results")),
    (Both("Ctrl+Début Ctrl+Fin", "Ctrl+Home Ctrl+End"), Both("Aller au premier, au dernier", "Go to the first, to the last")),
    (ENTER, Both("Ouvrir", "Open")),
    (CTRL_ENTER, Both("Afficher dans le dossier", "Show in folder")),
    (Both("Ctrl+C", "Ctrl+C"), Both("Copier le chemin", "Copy the path")),
    (Both("Ctrl+L", "Ctrl+L"), Both("Revenir à la recherche", "Back to the search")),
    (Both("Ctrl+P", "Ctrl+P"), Both("Afficher ou masquer le détail", "Show or hide the details")),
    (Both("Ctrl+Maj+F", "Ctrl+Shift+F"), Both("Chercher dans le texte des fichiers", "Search inside files")),
    (Both("Ctrl+E", "Ctrl+E"), Both("Exporter les résultats", "Export the results")),
    (Both("Ctrl+D", "Ctrl+D"), Both("Voir ce qui occupe vos disques", "See what fills your disks")),
    (BACKSPACE, Both("Dans cette vue, remonter d'un dossier", "In that view, go up one folder")),
    (Both("F5", "F5"), Both("Dans cette vue, recalculer les tailles", "In that view, recalculate the sizes")),
    (DELETE, Both("Dans cette vue, mettre à la Corbeille", TO_BIN_HELP)),
    (SHIFT_DELETE, Both("Dans cette vue, supprimer définitivement", "In that view, delete for good")),
    (Both("Ctrl + et Ctrl -", "Ctrl + and Ctrl -"), Both("Agrandir ou réduire l'interface", "Make the interface larger or smaller")),
    (ESCAPE, Both("Arrêter la lecture, effacer la recherche", "Stop reading, clear the search")),
];

const TO_BIN_HELP: &str = if cfg!(windows) { "In that view, move to the Recycle Bin" } else { "In that view, move to the Trash" };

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::query::{ParseContext, parse};
    use crate::lang::{Lang, within};

    /// Un exemple proposé doit donner ce qu'il promet, dans la langue où il est écrit.
    #[test]
    fn every_example_is_understood_in_its_language() {
        let examples = HELP.iter().flat_map(|(_, rows)| rows.iter().map(|(example, _)| *example)).chain(EXAMPLES);
        for example in examples {
            for lang in [Lang::French, Lang::English] {
                within(lang, || {
                    let query = parse(example.text(), &ParseContext::current(Vec::new(), false));
                    let asks_something = !query.is_blank() || query.sort.is_some();
                    assert!(query.error.is_none() && asks_something, "{} : {:?}", example.text(), query.error);
                });
            }
        }
    }
}
