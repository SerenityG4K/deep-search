//! Suppression depuis la vue « Espace ». La carte et les listes ne bougent pas : elles
//! montrent en rouge ce qui vient de partir, jusqu'à la prochaine actualisation.

use super::space::about;
use super::*;
use crate::engine::space::{FileRef, Item, NodeId, SpaceTree};
use crate::platform::{Removal, RemoveError};
use crate::ui::space::Folder;

/// Supprime un fichier ou un dossier. Remplaçable pour les essais, qui ne doivent pas remplir
/// la Corbeille.
pub type Remover = Arc<dyn Fn(Removal, &Path, bool) -> Result<Removal, RemoveError> + Send + Sync>;

struct Removed {
    path: PathBuf,
    is_dir: bool,
    how: Removal,
    size: u64,
    /// Demande de vue en cours à ce moment-là : une carte demandée plus tard part d'un index
    /// qui ne connaît déjà plus cet élément.
    since: u64,
}

/// Ce qui a été supprimé depuis que la carte a été calculée.
#[derive(Default)]
pub(super) struct Gone {
    removed: Vec<Removed>,
    // Les mêmes, retrouvés dans l'arbre affiché.
    files: FxHashMap<FileRef, Removal>,
    folders: Vec<(Range<NodeId>, Removal)>,
    underway: Vec<PathBuf>,
    /// Change à chaque suppression : la carte est alors repeinte.
    pub(super) edition: u32,
}

impl Gone {
    /// Vrai tant qu'une actualisation effacerait ce que l'on montre.
    pub(super) fn holds(&self) -> bool {
        !self.removed.is_empty() || !self.underway.is_empty()
    }

    pub(super) fn is_underway(&self, path: &Path) -> bool {
        self.underway.iter().any(|p| path.starts_with(p))
    }

    fn folder_fate(&self, id: NodeId) -> Option<Removal> {
        self.folders.iter().find(|(span, _)| span.contains(&id)).map(|(_, how)| *how)
    }

    /// Sort d'un fichier dont on connaît déjà le dossier.
    pub(super) fn file_fate(&self, file: FileRef, folder: NodeId) -> Option<Removal> {
        self.files.get(&file).copied().or_else(|| self.folder_fate(folder))
    }

    /// Comment cet élément est parti, seul ou avec un dossier qui le contenait.
    pub(super) fn fate(&self, tree: &SpaceTree, item: Item) -> Option<Removal> {
        match item {
            Item::Folder(id) => self.folder_fate(id),
            Item::File(file) if self.folders.is_empty() => self.files.get(&file).copied(),
            Item::File(file) => self.files.get(&file).copied().or_else(|| self.folder_fate(tree.folder_of(file)?)),
        }
    }

    /// Retient cette suppression si l'élément figure dans l'arbre affiché.
    fn mark(&mut self, tree: &SpaceTree, r: Removed) -> bool {
        let found = if r.is_dir {
            tree.find(&r.path).map(|id| self.folders.push((tree.span(id), r.how)))
        } else {
            tree.find_file(&r.path).map(|file| self.files.extend([(file, r.how)]))
        };
        self.edition += 1;
        if found.is_some() {
            self.removed.push(r);
        }
        found.is_some()
    }

    /// Un nouvel arbre arrive, demandé à l'instant `epoch`. Ne gardent leur marque que les
    /// éléments supprimés après cette demande.
    pub(super) fn carry(&mut self, tree: &SpaceTree, epoch: u64) {
        let removed = std::mem::take(&mut self.removed);
        (self.files, self.folders) = Default::default();
        self.edition += 1;
        for r in removed.into_iter().filter(|r| r.since >= epoch) {
            self.mark(tree, r);
        }
    }

    /// Place libérée ou en passe de l'être. Un fichier parti avant son dossier compte une fois.
    fn size(&self) -> u64 {
        let inside = |r: &Removed| self.removed.iter().any(|f| f.is_dir && f.path != r.path && r.path.starts_with(&f.path));
        self.removed.iter().filter(|r| !inside(r)).map(|r| r.size).sum()
    }

    /// Ce que l'en-tête en dit, et ce qu'il faut savoir de plus.
    pub(super) fn summary(&self) -> Option<(String, String)> {
        if self.removed.is_empty() {
            return None;
        }
        let help = if self.removed.iter().any(|r| r.how == Removal::Recycle) {
            tf!(
                "La place sera libérée quand vous viderez la Corbeille. F5 recalcule la carte sans ces éléments.",
                "The space will be freed when you empty the {BIN}. F5 recalculates the map without these items."
            )
        } else {
            t!("F5 recalcule la carte sans ces éléments.", "F5 recalculates the map without these items.").to_owned()
        };
        Some((tf!("{} supprimés", "{} deleted", format_size(self.size())), help))
    }

    pub(super) fn clear(&mut self) {
        let underway = std::mem::take(&mut self.underway);
        *self = Gone { underway, edition: self.edition + 1, ..Gone::default() };
    }
}

/// Une suppression qui attend l'accord de l'utilisateur.
pub(super) struct Ask {
    path: PathBuf,
    name: String,
    is_dir: bool,
    how: Removal,
    size: u64,
    files: u64,
    online: bool,
    /// La Corbeille a refusé : trop gros, ou lecteur qui n'en a pas.
    refused: bool,
    focus_set: bool,
}

impl Ask {
    fn heading(&self) -> String {
        match (self.how, self.is_dir) {
            (Removal::Erase, _) => t!("Supprimer définitivement ?", "Delete for good?").to_owned(),
            (Removal::Recycle, true) => tf!("Mettre ce dossier à la Corbeille ?", "Move this folder to the {BIN}?"),
            (Removal::Recycle, false) => {
                t!("Supprimer aussi de votre espace en ligne ?", "Delete it from your online storage too?").to_owned()
            }
        }
    }

    fn explanation(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.refused {
            parts.push(tf!(
                "La Corbeille ne peut pas le garder : il est trop gros pour elle, ou ce lecteur n'en a pas.",
                "The {BIN} cannot keep it: it is too big, or this drive has none."
            ));
        }
        if self.is_dir {
            parts.push(tf!("Il contient {}, {} en tout.", "It contains {}, {} in all.", plural(self.files, FILES), format_size(self.size)));
        }
        if self.online {
            parts.push(
                if self.is_dir {
                    t!(
                        "Certains ne sont qu'en ligne : ils disparaîtront aussi de vos autres appareils.",
                        "Some are only online: they will disappear from your other devices too."
                    )
                } else {
                    t!(
                        "Ce fichier n'est qu'en ligne : il disparaîtra aussi de vos autres appareils.",
                        "This file is only online: it will disappear from your other devices too."
                    )
                }
                .to_owned(),
            );
        }
        match self.how {
            Removal::Erase => parts.push(t!("Vous ne pourrez pas le récupérer.", "You will not be able to get it back.").to_owned()),
            Removal::Recycle if self.is_dir => {
                parts.push(tf!("Vous pourrez le restaurer depuis la Corbeille.", "You can restore it from the {BIN}."));
            }
            Removal::Recycle => {}
        }
        parts.join(" ")
    }
}

/// Le libellé de l'action, partout le même.
pub(super) fn to_bin() -> String {
    tf!("Mettre à la Corbeille", "Move to the {BIN}")
}

impl App {
    /// Demande de suppression : immédiate pour un fichier qui part à la Corbeille, d'où il peut
    /// revenir ; confirmée pour un dossier, un fichier en ligne ou un effacement définitif.
    pub(super) fn ask_removal(&mut self, folder: &Folder, item: Item, how: Removal) {
        let a = about(folder, item);
        if a.is_root || self.space.gone.fate(&folder.tree, item).is_some() || self.space.gone.is_underway(&a.path) {
            return;
        }
        let (files, online) = match item {
            Item::Folder(id) => {
                let total = folder.tree.total(id);
                (total.files, total.online > 0)
            }
            Item::File(_) => (1, a.flags & F_CLOUD != 0),
        };
        if a.is_dir || online || how == Removal::Erase {
            let Some(size) = self.removal_size(&a.path, a.is_dir) else { return };
            let (path, name, is_dir) = (a.path, a.name, a.is_dir);
            self.asks.push(Ask { path, name, is_dir, how, size, files, online, refused: false, focus_set: false });
        } else {
            self.start_removal(a.path, false, how);
        }
    }

    /// L'élément choisi peut-il être supprimé ?
    pub(super) fn space_removable(&self) -> bool {
        let Some((folder, item)) = self.space.current().zip(self.space.selected) else { return false };
        let is_root = matches!(item, Item::Folder(id) if folder.tree.is_root(id));
        !is_root && self.space.gone.fate(&folder.tree, item).is_none()
    }

    /// Place prise sur le disque par cet élément, d'après l'arbre affiché.
    fn removal_size(&self, path: &Path, is_dir: bool) -> Option<u64> {
        let tree = &self.space.view.as_ref()?.folder.tree;
        if is_dir { tree.find(path).map(|id| tree.total(id).size(false)) } else { tree.find_file(path).map(|f| tree.file_size(f, false)) }
    }

    fn start_removal(&mut self, path: PathBuf, is_dir: bool, how: Removal) {
        self.space.gone.underway.push(path.clone());
        let (tx, wake, remove, engine) = (self.msg_tx.clone(), self.wake.clone(), self.remover.clone(), self.engine.clone());
        let work = move || {
            let result = remove(how, &path, is_dir);
            if matches!(result, Ok(_) | Err(RemoveError::Missing)) {
                engine.forget_path(&path);
            }
            let _ = tx.send(UiMsg::Removed { path, is_dir, result });
            wake();
        };
        self.removers.retain(|t| !t.is_finished());
        self.removers.extend(std::thread::Builder::new().name("suppression".into()).spawn(work).ok());
    }

    /// Fermer la fenêtre ne coupe pas une suppression en deux.
    pub(super) fn finish_removals(&mut self) {
        for thread in self.removers.drain(..) {
            let _ = thread.join();
        }
    }

    pub(super) fn removal_done(&mut self, path: PathBuf, is_dir: bool, result: Result<Removal, RemoveError>) {
        self.space.gone.underway.retain(|p| *p != path);
        let name = display_safe(&path.file_name().unwrap_or_default().to_string_lossy());
        let short = format::shorten(&name, 60);
        let size = self.removal_size(&path, is_dir).unwrap_or(0);
        let how = match result {
            Ok(how) => how,
            Err(RemoveError::Missing) => {
                self.toast(tf!("« {short} » n'était déjà plus là.", "“{short}” was already gone."), false);
                Removal::Erase
            }
            Err(RemoveError::NoBin) => {
                let tree = self.space.view.as_ref().map(|v| &v.folder.tree);
                let files = tree.and_then(|t| Some(t.total(t.find(&path)?).files)).unwrap_or(1);
                let how = Removal::Erase;
                self.asks.push(Ask { path, name, is_dir, how, size, files, online: false, refused: true, focus_set: false });
                return;
            }
            Err(RemoveError::Failed(message)) => {
                self.toast(tf!("« {short} » : {message}", "“{short}”: {message}"), true);
                return;
            }
        };
        let shown = self.space.current().is_some_and(|folder| {
            let since = self.space.epoch;
            self.space.gone.mark(&folder.tree, Removed { path, is_dir, how, size, since })
        });
        if !shown {
            let text = match how {
                Removal::Recycle => tf!("« {short} » est dans la Corbeille.", "“{short}” is in the {BIN}."),
                Removal::Erase => tf!("« {short} » est supprimé.", "“{short}” is deleted."),
            };
            self.toast(text, false);
        }
    }

    pub(super) fn removal_modal(&mut self, ctx: &egui::Context) {
        let pal = self.pal;
        let Some(ask) = self.asks.first_mut() else { return };
        let (mut cancel, mut accept) = (false, false);
        let width = dialogs::dialog_width(ctx, 480.0);
        let modal = egui::Modal::new(Id::unique("supprimer")).frame(dialogs::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.horizontal(|ui| {
                ui.set_min_height(30.0);
                icon_label(ui, icons::TRASH, 24.0, pal.danger);
                ui.label(title(20.0).into_text(ask.heading()));
            });
            ui.add(egui::Label::new(ask.explanation()).wrap());
            dialogs::file_card(ui, &ask.name, &ask.path, &pal);
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
                let cancel_btn = action_button(ui, None, t!("Annuler", "Cancel"), false, &pal);
                if !ask.focus_set {
                    cancel_btn.request_focus();
                    ask.focus_set = true;
                }
                cancel = cancel_btn.clicked();
                let label = if ask.how == Removal::Erase { t!("Supprimer définitivement", "Delete for good").to_owned() } else { to_bin() };
                accept = action_button(ui, Some(icons::TRASH), &label, false, &pal).clicked();
            });
        });
        if accept {
            let ask = self.asks.remove(0);
            self.start_removal(ask.path, ask.is_dir, ask.how);
        } else if cancel || modal.should_close() {
            self.asks.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::index::testkit::{real, segment};

    const K: u64 = 4096;

    fn tree() -> SpaceTree {
        let seg = segment(&[
            (r"C:\", "a\\", 0, 0),
            (r"C:\", "b.txt", K, 0),
            (r"C:\a", "x.txt", 2 * K, 0),
            (r"C:\a", "sous\\", 0, 0),
            (r"C:\a\sous", "y.txt", 4 * K, 0),
        ]);
        let snapshot = Snapshot { segments: vec![Arc::new(seg)], ..Snapshot::empty() };
        SpaceTree::build(Arc::new(snapshot), &[real(r"C:\")])
    }

    fn removed(path: &str, is_dir: bool, size: u64, since: u64) -> Removed {
        Removed { path: real(path), is_dir, how: Removal::Recycle, size, since }
    }

    #[test]
    fn a_removed_folder_takes_everything_below_with_it() {
        let t = tree();
        let file = |path: &str| Item::File(t.find_file(&real(path)).unwrap());
        let mut gone = Gone::default();
        assert!(gone.mark(&t, removed(r"C:\a\x.txt", false, 2 * K, 1)));
        assert_eq!(gone.fate(&t, file(r"C:\a\x.txt")), Some(Removal::Recycle));
        assert_eq!(gone.fate(&t, file(r"C:\a\sous\y.txt")), None);
        assert!(gone.mark(&t, removed(r"C:\a", true, 6 * K, 1)));
        assert_eq!(gone.fate(&t, file(r"C:\a\sous\y.txt")), Some(Removal::Recycle));
        assert_eq!(gone.fate(&t, Item::Folder(t.find(&real(r"C:\a\sous")).unwrap())), Some(Removal::Recycle));
        assert_eq!(gone.fate(&t, file(r"C:\b.txt")), None);
        assert_eq!(gone.size(), 6 * K, "x.txt ne compte pas deux fois");
        assert!(!gone.mark(&t, removed(r"C:\absent.txt", false, K, 1)));
    }

    #[test]
    fn a_new_map_only_keeps_what_was_removed_after_it_was_asked_for() {
        let t = tree();
        let mut gone = Gone::default();
        gone.mark(&t, removed(r"C:\b.txt", false, K, 4));
        gone.mark(&t, removed(r"C:\a\x.txt", false, 2 * K, 5));
        // Demandée en 5 : b.txt, supprimé avant et pourtant présent, a donc été restauré.
        gone.carry(&t, 5);
        assert_eq!(gone.fate(&t, Item::File(t.find_file(&real(r"C:\b.txt")).unwrap())), None);
        assert!(gone.fate(&t, Item::File(t.find_file(&real(r"C:\a\x.txt")).unwrap())).is_some());
        gone.carry(&t, 6);
        assert!(!gone.holds() && gone.summary().is_none());
    }
}
