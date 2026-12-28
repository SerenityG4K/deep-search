//! Vue « Espace » : ce qui occupe les disques. Ici l'état, l'en-tête et la liste ; la carte
//! se trouve dans `space_map`.

use super::space_map::{Motion, Painted};
use super::*;
use crate::lang;
use crate::engine::space::{EVERYTHING, Extension, Item, NodeId, SpaceTree};
use super::removal::{Gone, to_bin};
use crate::platform::{CAN_OPEN_WITH, FILE_MANAGER, Removal, VolumeSpace, index_text};
use crate::ui::space::{Answer, Folder, SpaceJob, SpaceView, SpaceWorker};

const ROW_HEIGHT: f32 = 46.0;
/// En dessous, la liste et la carte se partagent la place à tour de rôle.
const SIDE_BY_SIDE: f32 = 760.0;
const LIST_WIDTH: f32 = 350.0;
/// Hauteur gardée sous la carte pour l'élément choisi, même sans choix : la carte ne doit
/// pas changer de taille au premier clic.
const PICK_HEIGHT: f32 = 42.0;
/// Pendant que l'index se remplit, rythme auquel les tailles sont recalculées.
const FLUX_REFRESH: Duration = Duration::from_secs(3);
/// Extensions nommées sous la barre, au plus : la liste complète est dans son onglet.
const NAMED_EXTENSIONS: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Tab {
    /// Seulement dans une fenêtre étroite ; à côté de la liste, la carte est toujours là.
    Map,
    Content,
    Largest,
    Extensions,
}

pub(super) enum SpaceAction {
    Toggle,
    /// Ouvre la vue sur un dossier, ou sur celui d'un fichier.
    Show { path: PathBuf, is_dir: bool },
    Enter(NodeId),
    Up,
    Refresh,
    Select(Item),
    /// Entrer dans un dossier, ouvrir un fichier.
    Activate(Item),
    Shell(Item, ShellAction),
    Copy(Item, CopyWhat),
    SearchIn(Item),
    ShowTab(Tab),
    SetOnline(bool),
    /// Faire ressortir une extension sur la carte, ou tout remontrer.
    Highlight(Extension),
    /// Chercher les fichiers de cette extension dans le dossier affiché.
    ShowFiles(Extension),
    Remove(Item, Removal),
}

pub(super) struct SpaceState {
    pub open: bool,
    worker: SpaceWorker,
    pub(super) epoch: u64,
    asked_at: Instant,
    /// Index et emplacements sur lesquels portent les demandes en cours.
    snapshot: Arc<Snapshot>,
    places: Vec<PathBuf>,
    /// Dossier affiché ou demandé ; `None` pour tous les emplacements réunis.
    folder: Option<PathBuf>,
    with_online: bool,
    pub(super) area: egui::Vec2,
    scale: f32,

    pub(super) view: Option<SpaceView>,
    /// Vue arrivée pendant un clic ou sous un menu : elle attend qu'ils se terminent.
    held: Option<SpaceView>,
    volumes: Vec<(PathBuf, VolumeSpace)>,
    /// Élément à choisir dans la prochaine vue.
    arriving: Option<(PathBuf, bool)>,
    failed: bool,

    tab: Tab,
    /// Extension qui ressort sur la carte ; le reste s'efface.
    pub(super) spot: Option<Extension>,
    pub(super) selected: Option<Item>,
    /// La ligne de la liste qui contient l'élément choisi, ou survolé sur la carte.
    selected_branch: Option<Item>,
    pub(super) hovered_branch: Option<Item>,
    /// Ligne survolée, montrée sur la carte.
    pub(super) hovered_row: Option<Item>,
    pub(super) menu: Option<egui::Id>,
    pub(super) menu_item: Option<Item>,
    pub(super) painted: Option<Painted>,
    pub(super) gone: Gone,
    pub(super) motion: Option<Motion>,

    scroll_offset: f32,
    view_height: f32,
    scroll_reset: bool,
    reveal: bool,

    in_flux: bool,
    partial: bool,
    was_focused: bool,
    due: bool,
}

/// Ce qu'il faut savoir d'un élément pour en parler ou agir dessus.
pub(super) struct About {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_root: bool,
    pub kind: Kind,
    pub flags: u16,
    pub size: u64,
}

impl SpaceState {
    pub(super) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> SpaceState {
        SpaceState {
            open: false,
            worker: SpaceWorker::start(wake),
            epoch: 0,
            asked_at: Instant::now(),
            snapshot: Arc::new(Snapshot::empty()),
            places: Vec::new(),
            folder: None,
            with_online: false,
            area: egui::Vec2::ZERO,
            scale: 1.0,
            view: None,
            held: None,
            volumes: Vec::new(),
            arriving: None,
            failed: false,
            tab: Tab::Map,
            spot: None,
            selected: None,
            selected_branch: None,
            hovered_branch: None,
            hovered_row: None,
            menu: None,
            menu_item: None,
            painted: None,
            gone: Gone::default(),
            motion: None,
            scroll_offset: 0.0,
            view_height: 400.0,
            scroll_reset: false,
            reveal: false,
            in_flux: false,
            partial: false,
            was_focused: true,
            due: false,
        }
    }

    /// Demande le dossier voulu, ou seulement sa carte si l'époque n'a pas changé.
    fn ask(&self) {
        self.worker.show(SpaceJob {
            epoch: self.epoch,
            snapshot: self.snapshot.clone(),
            roots: self.places.clone(),
            partial: self.partial,
            folder: self.folder.clone(),
            with_online: self.with_online,
            area: self.area,
            scale: self.scale,
        });
    }

    fn ask_anew(&mut self) {
        self.epoch += 1;
        self.asked_at = Instant::now();
        self.failed = false;
        self.ask();
    }

    /// La carte a une nouvelle taille à l'écran.
    pub(super) fn fit(&mut self, area: egui::Vec2, scale: f32) {
        if (area - self.area).length() > 0.1 || (scale - self.scale).abs() > 0.001 {
            (self.area, self.scale) = (area, scale);
            self.ask();
        }
    }

    pub(super) fn current(&self) -> Option<Arc<Folder>> {
        self.view.as_ref().map(|v| v.folder.clone())
    }

    fn select(&mut self, item: Option<Item>) {
        self.selected = item;
        self.selected_branch = match (&self.view, item) {
            (Some(v), Some(item)) => v.folder.tree.branch(v.folder.node, item),
            _ => None,
        };
    }

    /// Fait ressortir une extension. Elle prend la place de l'élément choisi sous la carte.
    fn highlight(&mut self, spot: Option<Extension>) {
        self.spot = spot;
        if spot.is_some() {
            self.select(None);
        }
    }

    /// La liste montrée : à côté de la carte, « Carte » n'est pas un onglet.
    fn list_tab(&self) -> Tab {
        if self.tab == Tab::Map { Tab::Content } else { self.tab }
    }

    fn rows<'a>(&self, folder: &'a Folder) -> &'a [crate::engine::space::Row] {
        if self.list_tab() == Tab::Largest { &folder.survey.largest } else { &folder.rows }
    }

    /// Ligne de la liste qui correspond à l'élément choisi.
    fn selected_row(&self, folder: &Folder) -> Option<usize> {
        let wanted = match self.list_tab() {
            Tab::Extensions => return folder.survey.extensions.iter().position(|x| self.spot == Some(x.ext)),
            Tab::Largest => self.selected?,
            _ => self.selected_branch?,
        };
        self.rows(folder).iter().position(|r| r.item == wanted)
    }
}

pub(super) fn about(folder: &Folder, item: Item) -> About {
    let tree = &folder.tree;
    match item {
        Item::Folder(id) => About {
            name: place_name(tree, id),
            path: tree.path(id),
            is_dir: true,
            is_root: tree.is_root(id) || id == EVERYTHING,
            kind: Kind::Folder,
            flags: F_DIR,
            size: tree.total(id).size(folder.with_online),
        },
        Item::File(file) => {
            let (seg, e) = tree.entry(file);
            About {
                name: display_safe(&seg.name(e)),
                path: tree.file_path(file),
                is_dir: false,
                is_root: false,
                kind: Kind::from_u8(e.kind),
                flags: e.flags,
                size: tree.file_size(file, folder.with_online),
            }
        }
    }
}

/// « C: » plutôt que « C:\ », et un dossier ajouté par son seul nom.
pub(super) fn place_name(tree: &SpaceTree, id: NodeId) -> String {
    if id == EVERYTHING {
        return t!("Tous les emplacements", "All locations").to_owned();
    }
    let path = tree.path(id);
    let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
    // « C: » plutôt que « C:\ », mais « / » reste « / ».
    display_safe(name.trim_end_matches('\\'))
}

/// Part d'un tout : « 12 % », « 3,4 % », ou « 3.4% » en anglais.
pub(super) fn share(part: u64, whole: u64) -> String {
    if whole == 0 {
        return String::new();
    }
    let percent = part as f64 * 100.0 / whole as f64;
    match percent {
        p if p <= 0.0 => format::percent("0"),
        p if p < 0.1 => format::percent(t!("<\u{202F}0,1", "<0.1")),
        p if p < 10.0 => format::percent(&lang::decimal(format!("{p:.1}"))),
        p => format::percent(&format!("{p:.0}")),
    }
}

impl App {
    /// La vue de l'espace est-elle affichée, et prête ?
    pub fn space_ready(&self) -> bool {
        self.space.open && self.space.view.as_ref().is_some_and(|v| v.epoch == self.space.epoch && v.map.size == self.space.area)
    }

    /// Dossier affiché par la vue de l'espace. Vide quand elle réunit tous les emplacements.
    pub fn space_folder(&self) -> Option<PathBuf> {
        let view = self.space.view.as_ref().filter(|_| self.space.open)?;
        Some(view.folder.tree.path(view.folder.node))
    }

    /// Élément choisi dans la vue de l'espace.
    pub fn space_selected(&self) -> Option<PathBuf> {
        let folder = self.space.current().filter(|_| self.space.open)?;
        self.space.selected.map(|item| about(&folder, item).path)
    }

    fn open_space(&mut self, target: Option<(PathBuf, bool)>) {
        // Les flèches parcourent maintenant les dossiers, plus le texte de la recherche.
        self.ctx.memory_mut(|m| m.surrender_focus(query_id()));
        self.focus_query = false;
        let s = &mut self.space;
        s.open = true;
        s.was_focused = true;
        s.scroll_reset = true;
        s.selected = None;
        s.selected_branch = None;
        s.arriving = None;
        if let Some((path, is_dir)) = target {
            s.folder = if is_dir { Some(path.clone()) } else { path.parent().map(Path::to_path_buf) };
            s.arriving = (!is_dir).then_some((path, false));
        }
        self.refresh_space();
    }

    pub(super) fn close_space(&mut self) {
        let s = &mut self.space;
        s.open = false;
        s.epoch += 1;
        (s.view, s.held, s.painted, s.motion) = (None, None, None, None);
        (s.selected, s.selected_branch, s.hovered_branch, s.hovered_row) = (None, None, None, None);
        (s.menu, s.menu_item, s.spot) = (None, None, None);
        s.snapshot = Arc::new(Snapshot::empty());
        s.due = false;
        s.gone.clear();
        s.worker.forget();
        self.focus_query = true;
    }

    /// Repart de l'index du moment.
    fn refresh_space(&mut self) {
        // L'état d'abord : l'index pris ensuite ne peut être que plus avancé.
        let roots = self.engine.roots();
        self.space.partial = roots.iter().any(|r| r.enabled && !r.covered && is_unread(r));
        self.space.places = active_places(&roots);
        self.space.snapshot = self.engine.snapshot();
        self.space.due = false;
        self.space.worker.ask_volumes(self.space.places.clone());
        self.space.ask_anew();
    }

    fn go_to(&mut self, folder: Option<PathBuf>) {
        self.space.folder = folder;
        self.space.scroll_reset = true;
        self.space.ask_anew();
    }

    fn is_busy_with_space(&self) -> bool {
        self.last_click.is_some_and(|t| t.elapsed() < CLICK_SETTLE)
            || self.space.menu.is_some_and(|menu| egui::Popup::is_id_open(&self.ctx, menu))
    }

    /// Suit l'index sans déranger : pendant qu'il se remplit, au retour dans la fenêtre, ou
    /// quand les emplacements changent. Le reste du temps, rien ne bouge tout seul.
    pub(super) fn keep_space_fresh(&mut self, ctx: &egui::Context) {
        if !self.space.open {
            return;
        }
        let active = self.roots.iter().filter(|r| r.enabled && !r.covered);
        let flux = active.clone().any(|r| {
            !r.measured && r.spec.ready || matches!(r.phase, RootPhase::Loading | RootPhase::CatchingUp | RootPhase::Scanning { .. })
        });
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        let s = &mut self.space;
        let settled = std::mem::replace(&mut s.in_flux, flux) && !flux;
        let back = !std::mem::replace(&mut s.was_focused, focused) && focused;
        let stale = self.engine.version() != s.snapshot.version;
        s.due |= stale && (settled || back || (flux && s.asked_at.elapsed() >= FLUX_REFRESH));
        // Recalculée, la carte ne montrerait plus ce qui vient d'être supprimé.
        s.due &= !s.gone.holds();
        s.due |= !self.roots.is_empty() && active_places(&self.roots) != s.places;
        if self.space.due {
            if self.is_busy_with_space() {
                ctx.request_repaint_after(CLICK_SETTLE);
            } else {
                self.refresh_space();
            }
        }
    }

    pub(super) fn pump_space(&mut self) {
        while let Some(answer) = self.space.worker.poll() {
            match answer {
                Answer::Ready(view) if self.space.open && view.epoch == self.space.epoch => {
                    let same = self.space.view.as_ref().is_some_and(|v| Arc::ptr_eq(&v.folder, &view.folder));
                    if same || !self.space.menu.is_some_and(|m| egui::Popup::is_id_open(&self.ctx, m)) {
                        self.show_view(view);
                    } else {
                        self.space.held = Some(view);
                    }
                }
                Answer::Volumes(found) => self.space.volumes = found,
                Answer::Failed { epoch } if epoch == self.space.epoch => self.space.failed = true,
                Answer::Ready(_) | Answer::Failed { .. } => {}
            }
        }
        if self.space.held.is_some() && !self.space.menu.is_some_and(|m| egui::Popup::is_id_open(&self.ctx, m)) {
            if let Some(view) = self.space.held.take().filter(|v| v.epoch == self.space.epoch) {
                self.show_view(view);
            }
        }
    }

    fn show_view(&mut self, view: SpaceView) {
        let s = &mut self.space;
        let Some(old) = s.view.replace(view) else {
            let item = s.arriving.take().and_then(|(path, is_dir)| find_item(s.view.as_ref()?.folder.as_ref(), &path, is_dir));
            s.settle_folder();
            s.select(item);
            return;
        };
        let new = s.view.as_ref().map(|v| v.folder.clone()).expect("vient d'être posée");
        if Arc::ptr_eq(&old.folder, &new) {
            // Seule la carte a changé de taille.
            return;
        }
        (s.hovered_row, s.hovered_branch) = (None, None);
        if !Arc::ptr_eq(&old.folder.tree, &new.tree) {
            s.gone.carry(&new.tree, s.view.as_ref().map_or(0, |v| v.epoch));
        }
        // Les numéros d'un arbre ne valent rien dans un autre : tout se retrouve par chemin.
        let old_path = old.folder.tree.path(old.folder.node);
        let new_path = new.tree.path(new.node);
        let chosen = s.selected.map(|item| about(&old.folder, item)).map(|a| (a.path, a.is_dir));
        let item = if let Some((path, is_dir)) = s.arriving.take() {
            find_item(&new, &path, is_dir)
        } else if old_path == new_path {
            chosen.and_then(|(path, is_dir)| find_item(&new, &path, is_dir))
        } else {
            // En remontant, le dossier quitté reste désigné.
            new.tree.find(&old_path).and_then(|id| new.tree.branch(new.node, Item::Folder(id)))
        };
        s.settle_folder();
        s.select(item);
        s.reveal = item.is_some();
        if old_path != new_path && self.animate {
            s.motion = Motion::between(&old, s.view.as_ref().expect("présente"), s.painted.take());
        }
    }

    pub(super) fn apply_space(&mut self, ctx: &egui::Context, action: SpaceAction) {
        match action {
            SpaceAction::Toggle if self.space.open => self.close_space(),
            SpaceAction::Toggle => self.open_space(None),
            SpaceAction::Show { path, is_dir } => {
                self.space.spot = None;
                self.open_space(Some((path, is_dir)));
            }
            SpaceAction::Refresh => self.refresh_space(),
            SpaceAction::ShowTab(tab) => {
                self.space.tab = tab;
                self.space.scroll_reset = true;
                self.space.reveal = true;
            }
            SpaceAction::SetOnline(on) => {
                self.space.with_online = on;
                self.space.ask_anew();
            }
            SpaceAction::Highlight(ext) => {
                self.space.highlight((self.space.spot != Some(ext)).then_some(ext));
                self.space.reveal = true;
            }
            SpaceAction::ShowFiles(ext) => {
                let Some(folder) = self.space.current() else { return };
                let place = match folder.node {
                    EVERYTHING => String::new(),
                    id => tf!(" dans:\"{}\"", " in:\"{}\"", folder.tree.path(id).to_string_lossy()),
                };
                self.set_query(tf!("ext:{}{place} sort:taille", "ext:{}{place} sort:size", ext.text()));
            }
            SpaceAction::Up => {
                let Some(folder) = self.space.current() else { return };
                let several = folder.tree.subfolders(EVERYTHING).nth(1).is_some();
                match folder.tree.parent(folder.node) {
                    Some(EVERYTHING) if several => self.go_to(None),
                    Some(parent) if parent != EVERYTHING => self.go_to(Some(folder.tree.path(parent))),
                    _ => {}
                }
            }
            SpaceAction::Enter(id) => {
                let Some(folder) = self.space.current() else { return };
                if id == EVERYTHING {
                    self.go_to(None);
                } else if id != folder.node {
                    self.go_to(Some(folder.tree.path(id)));
                }
            }
            SpaceAction::Select(item) => {
                self.last_click = Some(Instant::now());
                self.space.select(Some(item));
            }
            SpaceAction::Remove(item, how) => {
                let Some(folder) = self.space.current() else { return };
                self.ask_removal(&folder, item, how);
            }
            SpaceAction::Activate(Item::File(_)) | SpaceAction::Shell(_, ShellAction::Open | ShellAction::OpenAnyway | ShellAction::OpenFolder | ShellAction::OpenWith | ShellAction::Reveal)
                if self.chosen_is_gone(&action) =>
            {
                self.notify(t!("Cet élément a été supprimé.", "This item was deleted."), true);
            }
            SpaceAction::Activate(item) => {
                let Some(folder) = self.space.current() else { return };
                match item {
                    Item::Folder(id) => self.go_to(Some(folder.tree.path(id))),
                    Item::File(_) => {
                        let a = about(&folder, item);
                        self.open_or_confirm(a.name, a.path, a.flags);
                    }
                }
            }
            SpaceAction::Shell(item, shell) => {
                let Some(folder) = self.space.current() else { return };
                let a = about(&folder, item);
                // Un lecteur n'est rangé dans aucun dossier où le montrer.
                let shell = if a.is_root && shell == ShellAction::Reveal { ShellAction::OpenFolder } else { shell };
                self.run_shell(shell, a.path);
            }
            SpaceAction::Copy(item, what) => {
                let Some(folder) = self.space.current() else { return };
                self.copy_from(ctx, &about(&folder, item).path, what);
            }
            SpaceAction::SearchIn(item) => {
                let Some(folder) = self.space.current() else { return };
                let a = about(&folder, item);
                let place = if a.is_dir { Some(a.path.as_path()) } else { a.path.parent() };
                if let Some(place) = place {
                    self.set_query(tf!("dans:\"{}\" ", "in:\"{}\" ", place.to_string_lossy()));
                }
            }
        }
    }

    fn chosen_is_gone(&self, action: &SpaceAction) -> bool {
        let (SpaceAction::Activate(item) | SpaceAction::Shell(item, _)) = action else { return false };
        self.space.current().is_some_and(|f| self.space.gone.fate(&f.tree, *item).is_some())
    }

    // -----------------------------------------------------------------------
    // Clavier
    // -----------------------------------------------------------------------

    pub(super) fn handle_space_keys(&mut self, ctx: &egui::Context) {
        let writing = ctx.memory(|m| m.focused()) == Some(query_id());
        let free = ctx.memory(|m| m.focused()).is_none_or(|f| f == query_id());
        let page = ((self.space.view_height / ROW_HEIGHT) as i32 - 1).max(1);
        let mut moved = 0i32;
        let mut typing = false;
        let mut picked = Vec::new();
        let selected = self.space.selected;
        let spot = self.space.spot;
        let mut close = false;
        ctx.input_mut(|i| {
            typing = !writing
                && i.events.iter().any(|e| match e {
                    Event::Text(text) => !text.trim().is_empty(),
                    Event::Paste(_) => true,
                    _ => false,
                });
            if i.consume_key(Modifiers::COMMAND, Key::D) {
                picked.push(SpaceAction::Toggle);
            }
            if i.consume_key(Modifiers::NONE, Key::F5) {
                picked.push(SpaceAction::Refresh);
            }
            if i.consume_key(Modifiers::ALT, Key::ArrowUp) || i.pointer.button_pressed(egui::PointerButton::Extra1) {
                picked.push(SpaceAction::Up);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Home) || (!writing && i.consume_key(Modifiers::NONE, Key::Home)) {
                moved = -i32::MAX / 2;
            }
            if i.consume_key(Modifiers::COMMAND, Key::End) || (!writing && i.consume_key(Modifiers::NONE, Key::End)) {
                moved = i32::MAX / 2;
            }
            for (key, step) in [(Key::ArrowDown, 1), (Key::ArrowUp, -1), (Key::PageDown, page), (Key::PageUp, -page)] {
                if i.consume_key(Modifiers::NONE, key) {
                    moved += step;
                }
            }
            if !writing {
                if i.consume_key(Modifiers::NONE, Key::Backspace) || i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                    picked.push(SpaceAction::Up);
                }
                if let Some(Item::Folder(id)) = selected.filter(|_| i.consume_key(Modifiers::NONE, Key::ArrowRight)) {
                    picked.push(SpaceAction::Enter(id));
                }
                // Sous Windows, Maj+Suppr arrive sous la forme d'un « couper ».
                let cut = i.modifiers.shift && !i.modifiers.command && i.events.iter().any(|e| matches!(e, Event::Cut));
                // Avec Maj d'abord : egui reconnaîtrait aussi Suppr seul dans Maj+Suppr.
                let removal = if i.consume_key(Modifiers::SHIFT, Key::Delete) || cut {
                    Some(Removal::Erase)
                } else {
                    i.consume_key(Modifiers::NONE, Key::Delete).then_some(Removal::Recycle)
                };
                picked.extend(selected.zip(removal).map(|(item, how)| SpaceAction::Remove(item, how)));
                if i.events.iter().any(|e| matches!(e, Event::Copy)) {
                    picked.extend(selected.map(|item| SpaceAction::Copy(item, CopyWhat::Path)));
                }
            }
            if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::C) {
                picked.extend(selected.map(|item| SpaceAction::Copy(item, CopyWhat::Path)));
            }
            if free && i.consume_key(Modifiers::COMMAND, Key::Enter) {
                picked.extend(selected.map(|item| SpaceAction::Shell(item, ShellAction::Reveal)));
            }
            if free && i.consume_key(Modifiers::NONE, Key::Enter) {
                match selected {
                    // Dans le champ, Entrée demande les résultats de ce qui est écrit.
                    _ if writing => close = true,
                    Some(item) => picked.push(SpaceAction::Activate(item)),
                    None => picked.extend(spot.filter(|x| can_search(*x)).map(SpaceAction::ShowFiles)),
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                // D'abord tout remontrer, puis seulement fermer.
                match spot {
                    Some(ext) => picked.push(SpaceAction::Highlight(ext)),
                    None => close = true,
                }
            }
            if i.consume_key(Modifiers::NONE, Key::F1) {
                self.actions.push(Action::SetOverlay(Overlay::Help));
            }
            if i.consume_key(Modifiers::COMMAND, Key::L)
                || i.consume_key(Modifiers::COMMAND, Key::F)
                || i.consume_key(Modifiers::COMMAND, Key::K)
                || i.consume_key(Modifiers::NONE, Key::F3)
            {
                close = true;
                self.select_query = true;
            }
        });
        self.actions.extend(picked.into_iter().map(Action::Space));
        if typing {
            // Taper commence une nouvelle recherche, d'où que l'on soit.
            self.query.clear();
            ctx.memory_mut(|m| m.request_focus(query_id()));
            self.close_space();
        } else if close {
            self.close_space();
        } else if moved != 0 {
            self.move_in_space(moved);
        }
    }

    fn move_in_space(&mut self, delta: i32) {
        let Some(folder) = self.space.current() else { return };
        let tab = self.space.list_tab();
        let count = if tab == Tab::Extensions { folder.survey.extensions.len() } else { self.space.rows(&folder).len() };
        if count == 0 {
            return;
        }
        let last = count as i32 - 1;
        let next = match self.space.selected_row(&folder) {
            Some(at) => (at as i32).saturating_add(delta).clamp(0, last),
            None if delta > 0 => (delta - 1).min(last),
            None => delta.saturating_add(count as i32).max(0),
        } as usize;
        if tab == Tab::Extensions {
            self.space.highlight(Some(folder.survey.extensions[next].ext));
        } else {
            let item = self.space.rows(&folder)[next].item;
            self.space.select(Some(item));
        }
        self.space.reveal = true;
    }

    // -----------------------------------------------------------------------
    // En-tête
    // -----------------------------------------------------------------------

    pub(super) fn space_header(&mut self, ui: &mut Ui) {
        self.crumbs(ui);
        self.space_summary(ui);
        ui.add_space(6.0);
        self.ribbon(ui);
        ui.add_space(4.0);
    }

    fn crumbs(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let folder = self.space.current();
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            ui.spacing_mut().item_spacing.x = 0.0;
            let mut chain: Vec<NodeId> = Vec::new();
            if let Some(f) = &folder {
                let several = f.tree.subfolders(EVERYTHING).nth(1).is_some();
                let mut at = Some(f.node);
                while let Some(id) = at {
                    if id != EVERYTHING || several || f.node == EVERYTHING {
                        chain.push(id);
                    }
                    at = f.tree.parent(id);
                }
                chain.reverse();
            }
            // La flèche tient dans la marge : le chemin reste aligné sur ce qui est tapé.
            let (gutter, _) = ui.allocate_exact_size(vec2(FIELD_INDENT, 34.0), Sense::hover());
            if chain.len() > 1 {
                let slot = Rect::from_center_size(pos2(gutter.left() + 11.0, gutter.center().y), egui::Vec2::splat(32.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot));
                if icon_button(&mut child, icons::UP, t!("Dossier parent (Retour arrière)", "Parent folder (Backspace)"), false, &pal).clicked() {
                    self.actions.push(Action::Space(SpaceAction::Up));
                }
            }
            let Some(folder) = folder else {
                ui.label(title(20.0).into_text(t!("Espace occupé", "Used space")));
                return;
            };
            let font = title(20.0);
            let names: Vec<String> = chain.iter().map(|id| place_name(&folder.tree, *id)).collect();
            for name in &names {
                self.relayout |= self.lazy_fonts.ensure(ui.ctx(), name);
            }
            let width = |ui: &Ui, text: &str| ui.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font.clone(), pal.text)).size().x;
            let step = width(ui, format::STEP);
            let room = ui.available_width() - 44.0;
            let widths: Vec<f32> = names.iter().map(|n| width(ui, n).min(260.0)).collect();
            // Les premiers dossiers cèdent la place : on garde l'origine et les derniers.
            let mut hidden = 0..0;
            let total = |hidden: &Range<usize>| {
                let shown: f32 = widths.iter().enumerate().filter(|(i, _)| !hidden.contains(i)).map(|(_, w)| w + step).sum();
                shown + if hidden.is_empty() { 0.0 } else { width(ui, "…") + step }
            };
            while total(&hidden) > room && hidden.end + 1 < names.len() {
                hidden = 1..hidden.end.max(1) + 1;
            }
            for (i, id) in chain.iter().enumerate() {
                if hidden.contains(&i) && i + 1 < hidden.end {
                    continue;
                }
                let last = i + 1 == chain.len();
                let label = if hidden.contains(&i) {
                    "…".to_owned()
                } else {
                    let room = if last { ui.available_width() - 44.0 } else { 260.0 };
                    ui.fonts_mut(|f| elide_middle(f, &names[i], &[], &font, room.max(60.0), 0.4)).0
                };
                let resp = crumb(ui, &label, &names[i], last, &pal);
                let whole = tree_path(&folder.tree, *id);
                let resp = if label == whole || *id == EVERYTHING { resp } else { resp.on_hover_text(whole) };
                if resp.clicked() && !last {
                    self.actions.push(Action::Space(SpaceAction::Enter(*id)));
                }
                if !last {
                    ui.label(font.clone().into_text(format::STEP).color(pal.muted));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icons::REFRESH, t!("Actualiser (F5)", "Refresh (F5)"), false, &pal).clicked() {
                    self.actions.push(Action::Space(SpaceAction::Refresh));
                }
            });
        });
    }

    /// Lecteurs dont l'occupation est comparable à ce qui est affiché : celui d'une racine, ou
    /// tous ceux qui sont réunis. Vide si l'on regarde un simple dossier.
    fn volume_of(&self, folder: &Folder) -> Option<VolumeSpace> {
        let places: Vec<PathBuf> = if folder.node == EVERYTHING {
            folder.tree.subfolders(EVERYTHING).map(|id| folder.tree.path(id)).collect()
        } else if folder.tree.is_root(folder.node) {
            vec![folder.tree.path(folder.node)]
        } else {
            return None;
        };
        let mut sum = VolumeSpace { total: 0, free: 0, device: 0 };
        let mut seen: Vec<u64> = Vec::new();
        for place in &places {
            // Un dossier ajouté à la main n'est qu'une partie de son lecteur.
            self.roots.iter().find(|r| r.spec.path == *place && matches!(r.spec.kind, RootKind::Drive(_)))?;
            let (_, volume) = self.space.volumes.iter().find(|(path, _)| path == place)?;
            // Sous Linux, plusieurs emplacements peuvent se partager un volume : il compte une fois.
            if !seen.contains(&volume.device) {
                seen.push(volume.device);
                sum.total += volume.total;
                sum.free += volume.free;
            }
        }
        // Le reste de ce volume est montré ailleurs : la comparaison ne voudrait rien dire.
        if self.space.volumes.iter().any(|(path, v)| seen.contains(&v.device) && !places.contains(path)) {
            return None;
        }
        (sum.total > 0).then_some(sum)
    }

    /// Pourquoi les tailles affichées ne sont pas encore définitives.
    fn unsettled(&self) -> Option<&'static str> {
        let is = |test: fn(&RootView) -> bool| self.roots.iter().any(|r| r.enabled && !r.covered && test(r));
        if is(is_unread) {
            Some(t!("Lecture en cours, les tailles vont encore augmenter", "Still reading, sizes will keep growing"))
        } else if is(|r| !r.measured && r.spec.ready) {
            Some(t!("Tailles estimées, la mesure exacte est en cours", "Estimated sizes, exact ones are being measured"))
        } else if is(|r| matches!(r.phase, RootPhase::CatchingUp | RootPhase::Scanning { .. })) {
            Some(t!("Mise à jour en cours", "Updating"))
        } else {
            None
        }
    }

    fn space_summary(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let folder = self.space.current();
        ui.horizontal_top(|ui| {
            ui.add_space(FIELD_INDENT);
            let Some(folder) = folder else {
                let slow = self.space.asked_at.elapsed() > Duration::from_millis(300);
                let text = match () {
                    _ if self.space.failed => t!("Le calcul n'a pas abouti. Appuyez sur F5 pour réessayer.", "The calculation failed. Press F5 to try again."),
                    _ if slow => t!("Calcul de la place occupée…", "Working out the used space…"),
                    _ => "",
                };
                ui.colored_label(if self.space.failed { pal.danger } else { pal.muted }, text);
                return;
            };
            let total = folder.tree.total(folder.node);
            let online_label = t!("Avec les fichiers en ligne", "With online files");
            let toggle_width = if total.online > 0 { 200.0 } else { 0.0 };
            let width = (ui.available_width() - toggle_width).max(160.0);
            ui.allocate_ui_with_layout(vec2(width, 26.0), Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(5.0, 2.0);
                ui.label(strong(15.0).into_text(format_size(total.size(folder.with_online))));
                ui.colored_label(pal.muted, tf!("dans {}", "in {}", plural(total.files, FILES)));
                if let Some((text, help)) = self.space.gone.summary() {
                    ui.add_space(12.0);
                    ui.colored_label(pal.gone, text).on_hover_text(help);
                }
                if let Some(volume) = self.volume_of(&folder) {
                    ui.add_space(12.0);
                    ui.colored_label(pal.muted, tf!("{} libres sur {}", "{} free of {}", format_size(volume.free), format_size(volume.total)));
                }
                if total.online > 0 {
                    let text = if folder.with_online {
                        tf!("dont {} en ligne seulement", "including {} only online", format_size(total.online))
                    } else {
                        tf!("{} de plus en ligne seulement", "{} more only online", format_size(total.online))
                    };
                    ui.add_space(12.0);
                    ui.colored_label(pal.muted, text).on_hover_text(t!(
                        "Ces fichiers sont dans le nuage et ne prennent pas de place sur ce disque.",
                        "These files are in the cloud and take no space on this disk."
                    ));
                }
                if let Some(text) = self.unsettled() {
                    ui.add_space(12.0);
                    ui.colored_label(pal.muted, text);
                }
            });
            if total.online > 0 {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if text_toggle(ui, online_label, folder.with_online, &pal).clicked() {
                        self.actions.push(Action::Space(SpaceAction::SetOnline(!folder.with_online)));
                    }
                });
            }
        });
    }

    /// Une barre pour tout le dossier, découpée par extension, et les principales nommées sur
    /// une seule ligne. Cliquer sur l'une d'elles la fait ressortir sur la carte.
    fn ribbon(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let Some(folder) = self.space.current() else { return };
        let extensions = &folder.survey.extensions;
        let counted: u64 = extensions.iter().map(|x| x.size).sum();
        // Le lecteur entier quand on le regarde, avec ce qui reste libre.
        let volume = self.volume_of(&folder).filter(|_| !folder.with_online);
        let hidden = volume.map_or(0, |v| (v.total - v.free).saturating_sub(counted));
        let free = volume.map_or(0, |v| v.free);

        let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
        let bar = Rect::from_min_max(pos2(outer.left() + FIELD_INDENT, outer.top()), outer.max);
        let painter = ui.painter().with_clip_rect(bar);
        painter.rect_filled(bar, CornerRadius::same(3), pal.hover);
        let slices = slices(extensions, hidden, free, bar);
        for slice in &slices {
            let color = match slice.what {
                Sliced::One(ext) => pal.shade(folder.shades.of(ext)),
                Sliced::Rest(_) => pal.neutral,
                Sliced::Hidden => pal.muted,
                Sliced::Free => continue,
            };
            let dim = self.space.spot.is_some_and(|ext| slice.what != Sliced::One(ext));
            let color = if dim { pal.bg.lerp_to_gamma(color, 0.35) } else { color };
            // Un écart entre les parts, tant qu'elles le supportent.
            let gap = if slice.rect.width() > 8.0 { 2.0 } else { 1.0 };
            painter.rect_filled(slice.rect.with_max_x(slice.rect.right() - gap), CornerRadius::ZERO, color);
        }
        // Un peu plus haute que ce qui se voit : une barre fine se vise mal.
        let mut resp = ui.interact(bar.expand2(vec2(0.0, 4.0)), Id::unique("barre-espace"), Sense::CLICK);
        let under = resp.hover_pos().and_then(|p| slices.iter().find(|s| s.rect.x_range().contains(p.x)));
        if let Some(slice) = under {
            let whole = counted + hidden + free;
            let (name, more) = match slice.what {
                Sliced::One(ext) => {
                    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    if resp.clicked() {
                        self.actions.push(Action::Space(SpaceAction::Highlight(ext)));
                    }
                    (extension_name(ext), "")
                }
                Sliced::Rest(count) => (plural(count as u64, Noun(Both("autre extension", "other extension"), Both("autres extensions", "other extensions"))), ""),
                Sliced::Hidden => (OUT_OF_REACH.text().to_owned(), HIDDEN_HELP.text()),
                Sliced::Free => (t!("Libre", "Free").to_owned(), ""),
            };
            resp.on_hover_ui_at_pointer(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(strong(14.0).into_text(name));
                ui.label(egui::RichText::new(tf!("{}, {} du total", "{}, {} of the total", format_size(slice.size), share(slice.size, whole))).size(13.0));
                if !more.is_empty() {
                    ui.label(egui::RichText::new(more).size(12.5).color(pal.muted));
                }
            });
        }
        if is_low(ui.ctx()) {
            return;
        }
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            // Les pastilles, et non leur fond, s'alignent sur la barre.
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(FIELD_INDENT - 8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            self.main_extensions(ui, &folder, counted, hidden);
        });
    }

    /// Autant d'extensions qu'il en tient sur la ligne, puis de quoi voir les autres.
    fn main_extensions(&mut self, ui: &mut Ui, folder: &Folder, counted: u64, hidden: u64) {
        const MORE_WIDTH: f32 = 130.0;
        let pal = self.pal;
        let extensions = &folder.survey.extensions;
        let out_of_reach = (hidden > counted / 1000).then(|| format_size(hidden));
        let tail = out_of_reach.as_ref().map_or(0.0, |size| legend_width(ui, OUT_OF_REACH.text(), size) + 2.0);
        let mut room = ui.available_width() - tail - MORE_WIDTH;
        let mut named = 0;
        // Sous un pour cent, une extension n'explique plus rien.
        for x in extensions.iter().take(NAMED_EXTENSIONS).take_while(|x| x.size > counted / 100) {
            let (name, size) = (extension_name(x.ext), format_size(x.size));
            room -= legend_width(ui, &name, &size) + 2.0;
            if room < 0.0 {
                break;
            }
            named += 1;
            let on = self.space.spot == Some(x.ext);
            let resp = legend(ui, pal.shade(folder.shades.of(x.ext)), &name, &size, on, true, &pal);
            if resp.on_hover_text(t!("Faire ressortir sur la carte", "Highlight on the map")).clicked() {
                self.actions.push(Action::Space(SpaceAction::Highlight(x.ext)));
            }
        }
        if let Some(size) = &out_of_reach {
            legend(ui, pal.muted, OUT_OF_REACH.text(), size, false, false, &pal).on_hover_text(HIDDEN_HELP.text());
        }
        let others = extensions.len() - named;
        if others > 0 {
            ui.add_space(8.0);
            let label = plural(others as u64, Noun(Both("autre", "more"), Both("autres", "more")));
            if inline_link(ui, &label, Some(t!("Voir toutes les extensions", "See all the extensions")), &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::ShowTab(Tab::Extensions)));
            }
        }
    }

    // -----------------------------------------------------------------------
    // Corps
    // -----------------------------------------------------------------------

    pub(super) fn space_panels(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let wide = ui.available_width() >= SIDE_BY_SIDE;
        self.space.hovered_row = None;
        if wide {
            let widest = (ui.available_width() * 0.5).max(LIST_WIDTH);
            egui::Panel::left("espace-liste")
                .frame(Frame::new().fill(pal.bg).inner_margin(Margin { left: 0, right: 0, top: 4, bottom: 0 }))
                .resizable(true)
                .show_separator_line(false)
                .size_range(290.0..=widest)
                .default_size(LIST_WIDTH)
                .show(ui, |ui| {
                    // Sans cela, le volet se resserre sur son contenu pendant le chargement.
                    ui.take_available_space();
                    self.space_tabs(ui, true);
                    self.space_list(ui);
                });
        }
        let margin = Margin { left: if wide { 10 } else { PAGE_LEFT as i8 }, right: 18, top: 4, bottom: 0 };
        egui::CentralPanel::no_frame().frame(Frame::new().fill(pal.bg).inner_margin(if wide { margin } else { Margin::ZERO })).show(ui, |ui| {
            if !wide {
                self.space_tabs(ui, false);
                if self.space.tab != Tab::Map {
                    self.space_list(ui);
                    return;
                }
            }
            let inner = ui.available_rect_before_wrap();
            let inner = if wide { inner } else { inner.shrink2(vec2(PAGE_LEFT - 8.0, 2.0)) };
            if is_low(ui.ctx()) {
                self.space_map(ui, inner);
                return;
            }
            let (map, pick) = inner.split_top_bottom_at_y((inner.bottom() - PICK_HEIGHT).max(inner.top()));
            self.space_map(ui, map);
            self.pick_bar(ui, pick);
        });
    }

    fn space_tabs(&mut self, ui: &mut Ui, wide: bool) {
        let pal = self.pal;
        let current = if wide { self.space.list_tab() } else { self.space.tab };
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            ui.add_space(PAGE_LEFT - 10.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            let tabs = [
                (Tab::Map, t!("Carte", "Map")),
                (Tab::Content, t!("Contenu", "Contents")),
                (Tab::Largest, t!("Plus gros fichiers", "Largest files")),
                (Tab::Extensions, t!("Extensions", "Extensions")),
            ];
            for (tab, label) in tabs.into_iter().filter(|(tab, _)| !wide || *tab != Tab::Map) {
                if text_toggle(ui, label, current == tab, &pal).clicked() {
                    self.actions.push(Action::Space(SpaceAction::ShowTab(tab)));
                }
            }
        });
    }

    fn space_list(&mut self, ui: &mut Ui) {
        let Some(folder) = self.space.current() else { return };
        let tab = self.space.list_tab();
        let total = if tab == Tab::Extensions { folder.survey.extensions.len() } else { self.space.rows(&folder).len() };
        if total == 0 {
            self.nothing_to_measure(ui, folder.node == EVERYTHING);
            return;
        }
        let selected = self.space.selected_row(&folder);
        let mut area = ScrollArea::vertical().id_salt(("espace", tab)).auto_shrink([false, false]);
        let reveal = std::mem::take(&mut self.space.reveal);
        if std::mem::take(&mut self.space.scroll_reset) {
            self.space.scroll_offset = 0.0;
            area = area.vertical_scroll_offset(0.0);
        }
        if let Some(at) = selected.filter(|_| reveal) {
            let (top, bottom) = (at as f32 * ROW_HEIGHT, (at + 1) as f32 * ROW_HEIGHT);
            if top < self.space.scroll_offset {
                area = area.vertical_scroll_offset(top);
            } else if bottom > self.space.scroll_offset + self.space.view_height {
                area = area.vertical_scroll_offset(bottom - self.space.view_height);
            }
        }
        let whole = folder.tree.total(folder.node).size(folder.with_online);
        let out = area.show_viewport(ui, |ui, view| {
            let width = ui.available_width();
            let origin = ui.min_rect().min;
            ui.allocate_space(vec2(width, total as f32 * ROW_HEIGHT + 8.0));
            let first = (view.min.y / ROW_HEIGHT).max(0.0) as usize;
            let last = ((view.max.y / ROW_HEIGHT).ceil().max(0.0) as usize).min(total);
            for at in first..last {
                let rect = Rect::from_min_size(origin + vec2(0.0, at as f32 * ROW_HEIGHT), vec2(width, ROW_HEIGHT));
                let resp = ui.interact(rect, Id::unique(("place", tab, at)), Sense::CLICK).on_hover_cursor(CursorIcon::PointingHand);
                if tab == Tab::Extensions {
                    self.extension_row(ui, &resp, &folder, at, whole);
                } else {
                    self.item_row(ui, &resp, &folder, at, whole, selected == Some(at));
                }
            }
        });
        self.space.scroll_offset = out.state.clamped_offset().y;
        self.space.view_height = out.inner_rect.height();
    }

    fn item_row(&mut self, ui: &Ui, resp: &egui::Response, folder: &Arc<Folder>, at: usize, whole: u64, selected: bool) {
        let pal = self.pal;
        let row = self.space.rows(folder)[at];
        let a = about(folder, row.item);
        let fate = self.space.gone.fate(&folder.tree, row.item);
        self.relayout |= self.lazy_fonts.ensure(ui.ctx(), &a.name);
        let size = format_size(row.size);
        let state = if fate.is_some() { t!(", supprimé", ", deleted") } else { "" };
        resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, format!("{}, {size}{state}", a.name)));
        if resp.hovered() {
            self.space.hovered_row = Some(row.item);
        }
        let lit = resp.hovered() || resp.context_menu_opened() || self.space.hovered_branch == Some(row.item);
        // Un fichier est montré par la couleur de sa case : la liste sert aussi de légende.
        let (mark, color) = match row.item {
            Item::Folder(_) => {
                let tint = if fate.is_some() { pal.muted } else { pal.tint(a.kind) };
                (Mark::Icon(icons::for_kind(a.kind), tint), pal.muted)
            }
            Item::File(file) => {
                let color = pal.shade(folder.shades.of(folder.tree.extension(file)));
                let color = if fate.is_some() { pal.faded(color) } else { color };
                (Mark::Tile(color), color)
            }
        };
        let note = if self.space.list_tab() == Tab::Largest {
            let dir = a.path.parent().map_or_else(String::new, |p| display_safe(&index_text(p)));
            Note::Place(place_of(&dir, self.engine.known_folders()))
        } else {
            Note::Share { part: row.size, whole, color }
        };
        paint_line(ui, resp.rect, &Line { mark, name: &a.name, size: &size, note, selected, lit, gone: fate.is_some() }, &pal);
        if resp.clicked() || resp.secondary_clicked() {
            self.actions.push(Action::Space(SpaceAction::Select(row.item)));
        }
        if resp.double_clicked() {
            self.actions.push(Action::Space(SpaceAction::Activate(row.item)));
        }
        if resp.secondary_clicked() {
            self.space.menu = Some(egui::Popup::default_response_id(resp));
        }
        let actions = &mut self.actions;
        resp.context_menu(|ui| space_menu(ui, folder, row.item, fate, actions, &pal));
    }

    fn extension_row(&mut self, ui: &Ui, resp: &egui::Response, folder: &Arc<Folder>, at: usize, whole: u64) {
        let pal = self.pal;
        let x = folder.survey.extensions[at];
        let name = extension_name(x.ext);
        let on = self.space.spot == Some(x.ext);
        let size = format_size(x.size);
        resp.widget_info(|| WidgetInfo::selected(Role::Button, true, on, format!("{name}, {size}")));
        let shown = format!("{name}  ({})", grouped(x.files));
        let color = pal.shade(folder.shades.of(x.ext));
        let note = Note::Share { part: x.size, whole, color };
        let line = Line { mark: Mark::Tile(color), name: &shown, size: &size, note, selected: on, lit: resp.hovered(), gone: false };
        paint_line(ui, resp.rect, &line, &pal);
        if resp.clicked() {
            self.actions.push(Action::Space(SpaceAction::Highlight(x.ext)));
        }
    }

    pub(super) fn nothing_to_measure(&self, ui: &mut Ui, everything: bool) {
        let pal = self.pal;
        let text = if everything && self.space.places.is_empty() {
            t!("Aucun lecteur n'est activé. Choisissez-en un en bas de la fenêtre.", "No drive is turned on. Choose one at the bottom of the window.")
        } else if self.space.in_flux {
            t!(
                "Lecture du disque en cours : les dossiers apparaîtront ici au fur et à mesure.",
                "The disk is being read: folders will appear here as they are found."
            )
        } else {
            t!("Ce dossier est vide.", "This folder is empty.")
        };
        Frame::new().inner_margin(Margin { left: PAGE_LEFT as i8, right: 20, top: 16, bottom: 0 }).show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(text).color(pal.muted)).wrap());
        });
    }

    /// Sous la carte : l'élément choisi, son chemin et ce qu'on peut en faire.
    fn pick_bar(&mut self, ui: &mut Ui, rect: Rect) {
        let pal = self.pal;
        let Some(folder) = self.space.current() else { return };
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)));
        let Some(item) = self.space.selected else {
            match self.space.spot {
                Some(ext) => self.spot_bar(&mut ui, &folder, ext),
                None => drop(ui.colored_label(pal.muted, t!("Double-cliquez sur un dossier pour y entrer.", "Double-click a folder to go in."))),
            }
            return;
        };
        let a = about(&folder, item);
        self.relayout |= self.lazy_fonts.ensure(ui.ctx(), &a.path.to_string_lossy());
        if let Some(how) = self.space.gone.fate(&folder.tree, item) {
            self.gone_bar(&mut ui, item, &a, how);
            return;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let width = ui.available_width();
            if self.space.gone.is_underway(&a.path) {
                ui.colored_label(pal.muted, t!("Suppression en cours…", "Deleting…"));
            } else if width > 420.0 && !a.is_root && inline_link(ui, &to_bin(), Some(DELETE.text()), &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::Remove(item, Removal::Recycle)));
            }
            if width > 620.0 && !a.is_root && inline_link(ui, t!("Afficher dans le dossier", "Show in folder"), Some(CTRL_ENTER.text()), &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::Shell(item, ShellAction::Reveal)));
            }
            let verb = if a.is_dir { t!("Entrer", "Go in") } else { t!("Ouvrir", "Open") };
            if inline_link(ui, verb, Some(ENTER.text()), &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::Activate(item)));
            }
            ui.colored_label(pal.text, egui::RichText::new(format_size(a.size)).font(strong(14.0)));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                match item {
                    Item::Folder(_) => drop(icon_label(ui, icons::for_kind(a.kind), 17.0, pal.tint(a.kind))),
                    Item::File(file) => swatch(ui, pal.shade(folder.shades.of(folder.tree.extension(file)))),
                }
                let path = display_safe(&a.path.to_string_lossy());
                let room = ui.available_width() - 4.0;
                let short = ui.fonts_mut(|f| elide_middle(f, &path, &[], &body(13.5), room, 0.7)).0;
                ui.label(egui::RichText::new(short).size(13.5)).on_hover_text(path);
            });
        });
    }
}

/// Une barre découpée par extension, de la plus encombrante à la plus légère.
struct Slice {
    rect: Rect,
    what: Sliced,
    size: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum Sliced {
    One(Extension),
    /// Les extensions trop légères pour avoir leur part.
    Rest(usize),
    Hidden,
    Free,
}

const OUT_OF_REACH: Both = Both("Hors de portée", "Out of reach");

const HIDDEN_HELP: Both = if cfg!(windows) {
    Both(
        "Occupé selon Windows, mais illisible sans droits d'administrateur : dossiers protégés, points de restauration, structures du disque.",
        "Used according to Windows, but unreadable without administrator rights: protected folders, restore points, disk structures.",
    )
} else {
    Both(
        "Occupé selon Linux, mais illisible sans droits d'administrateur : dossiers protégés, place réservée au système, structures du disque.",
        "Used according to Linux, but unreadable without administrator rights: protected folders, space reserved for the system, disk structures.",
    )
};

/// Répartit la barre. Une extension garde sa part tant qu'elle se voit.
fn slices(extensions: &[crate::engine::space::ExtensionSum], hidden: u64, free: u64, bar: Rect) -> Vec<Slice> {
    const THINNEST: f32 = 3.0;
    let counted: u64 = extensions.iter().map(|x| x.size).sum();
    let whole = (counted + hidden + free).max(1);
    let wide = |size: u64| bar.width() * (size as f64 / whole as f64) as f32;
    let shown = extensions.iter().take_while(|x| wide(x.size) >= THINNEST).count();
    let rest: u64 = extensions[shown..].iter().map(|x| x.size).sum();
    let parts = extensions[..shown]
        .iter()
        .map(|x| (Sliced::One(x.ext), x.size))
        .chain([(Sliced::Rest(extensions.len() - shown), rest), (Sliced::Hidden, hidden), (Sliced::Free, free)]);
    let mut x = bar.left();
    parts
        .filter(|(_, size)| wide(*size) >= 0.5)
        .map(|(what, size)| {
            let rect = Rect::from_min_size(pos2(x, bar.top()), vec2(wide(size), bar.height()));
            x = rect.right();
            Slice { rect, what, size }
        })
        .collect()
}

impl App {
    /// Sous la carte, quand l'élément choisi a été supprimé : ce qu'il est devenu.
    fn gone_bar(&mut self, ui: &mut Ui, item: Item, a: &About, how: Removal) {
        let pal = self.pal;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let in_bin = how == Removal::Recycle;
            if in_bin && inline_link(ui, &open_bin(), None, &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::Shell(item, ShellAction::ShowBin)));
            }
            ui.colored_label(pal.muted, fate_label(how));
            ui.colored_label(pal.muted, egui::RichText::new(format_size(a.size)).font(strong(14.0)));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                icon_label(ui, icons::TRASH, 17.0, pal.gone);
                let path = display_safe(&a.path.to_string_lossy());
                let room = ui.available_width() - 4.0;
                let short = ui.fonts_mut(|f| elide_middle(f, &path, &[], &body(13.5), room, 0.7)).0;
                ui.add(egui::Label::new(struck(short, 13.5, &pal))).on_hover_text(path);
            });
        });
    }

    /// Sous la carte, quand une extension ressort : ce qu'elle pèse dans le dossier affiché.
    fn spot_bar(&mut self, ui: &mut Ui, folder: &Folder, ext: Extension) {
        let pal = self.pal;
        let whole = folder.tree.total(folder.node).size(folder.with_online);
        let sum = folder.survey.extensions.iter().find(|x| x.ext == ext);
        let (size, files) = sum.map_or((0, 0), |x| (x.size, x.files));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if inline_link(ui, t!("Tout montrer", "Show all"), Some(ESCAPE.text()), &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::Highlight(ext)));
            }
            if files > 0 && can_search(ext) && inline_link(ui, t!("Voir ces fichiers", "See these files"), Some(ENTER.text()), &pal).clicked() {
                self.actions.push(Action::Space(SpaceAction::ShowFiles(ext)));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                swatch(ui, pal.shade(folder.shades.of(ext)));
                ui.label(strong(14.0).into_text(extension_name(ext)));
                let text = if files == 0 {
                    t!("aucun fichier dans ce dossier", "no file in this folder").to_owned()
                } else {
                    tf!(
                        "{} dans {}, {} du dossier affiché",
                        "{} in {}, {} of the folder shown",
                        format_size(size),
                        plural(files, FILES),
                        share(size, whole)
                    )
                };
                ui.add(egui::Label::new(egui::RichText::new(text).size(13.5).color(pal.muted)).truncate());
            });
        });
    }
}

pub(super) fn extension_name(ext: Extension) -> String {
    let text = ext.text();
    if text.is_empty() { t!("Sans extension", "No extension").to_owned() } else { format!(".{}", display_safe(&text)) }
}

/// Une extension que la syntaxe de recherche sait écrire.
fn can_search(ext: Extension) -> bool {
    let text = ext.text();
    !text.is_empty() && text.chars().all(char::is_alphanumeric)
}

/// Carré de la couleur d'une case.
fn swatch(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, ui.spacing().interact_size.y), Sense::hover());
    ui.painter().rect_filled(Rect::from_center_size(rect.center(), egui::Vec2::splat(13.0)), CornerRadius::same(4), color);
}

impl SpaceState {
    /// Retient le dossier réellement affiché : celui demandé a pu disparaître.
    fn settle_folder(&mut self) {
        if let Some(f) = self.current() {
            self.folder = (f.node != EVERYTHING).then(|| f.tree.path(f.node));
        }
    }
}

/// Fenêtre si basse que la carte passe avant tout le reste.
fn is_low(ctx: &egui::Context) -> bool {
    ctx.content_rect().height() < 560.0
}

/// Son contenu n'est pas encore connu, ou pas en entier.
fn is_unread(root: &RootView) -> bool {
    matches!(root.phase, RootPhase::Loading | RootPhase::Scanning { refreshing: false })
}

fn active_places(roots: &[RootView]) -> Vec<PathBuf> {
    roots.iter().filter(|r| r.enabled && !r.covered).map(|r| r.spec.path.clone()).collect()
}

fn tree_path(tree: &SpaceTree, id: NodeId) -> String {
    display_safe(&tree.path(id).to_string_lossy())
}

fn find_item(folder: &Folder, path: &Path, is_dir: bool) -> Option<Item> {
    if is_dir { folder.tree.find(path).map(Item::Folder) } else { folder.tree.find_file(path).map(Item::File) }
}

/// Étape du chemin affiché en titre.
fn crumb(ui: &mut Ui, label: &str, full: &str, last: bool, pal: &Palette) -> egui::Response {
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), title(20.0), pal.text));
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x, 30.0), if last { Sense::hover() } else { Sense::click() });
    resp.widget_info(|| WidgetInfo::labeled(if last { Role::Heading } else { Role::Link }, true, full));
    let color = if last || resp.hovered() { pal.text } else { pal.muted };
    ui.painter().galley_with_override_text_color(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, color);
    if last {
        return resp;
    }
    if resp.hovered() {
        ui.painter().hline(rect.x_range(), rect.bottom() - 2.0, Stroke::new(1.0, pal.text));
    }
    focus_ring(ui, &resp, pal);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Place que prendra une entrée de légende.
fn legend_width(ui: &Ui, label: &str, size: &str) -> f32 {
    let wide = |text: &str| ui.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), body(13.0), Color32::WHITE)).size().x;
    8.0 + 10.0 + 7.0 + wide(label) + 6.0 + wide(size) + 8.0
}

/// Une entrée de légende : pastille, nom, taille.
fn legend(ui: &mut Ui, color: Color32, label: &str, size: &str, on: bool, active: bool, pal: &Palette) -> egui::Response {
    let wanted = vec2(legend_width(ui, label, size), 24.0);
    let name = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), body(13.0), pal.text));
    let amount = ui.fonts_mut(|f| f.layout_no_wrap(size.to_owned(), body(13.0), pal.muted));
    let (rect, resp) = ui.allocate_exact_size(wanted, if active { Sense::click() } else { Sense::hover() });
    let role = if active { Role::Button } else { Role::Label };
    resp.widget_info(|| WidgetInfo::selected(role, true, on, format!("{label}, {size}")));
    if on || (active && resp.hovered()) {
        ui.painter().rect_filled(rect, CornerRadius::same(7), if on { pal.selected } else { pal.hover });
    }
    let y = rect.center().y;
    let mark = Rect::from_center_size(pos2(rect.left() + 13.0, y), egui::Vec2::splat(10.0));
    ui.painter().rect_filled(mark, CornerRadius::same(3), color);
    let x = mark.right() + 7.0;
    let after = x + name.size().x + 6.0;
    ui.painter().galley(pos2(x, y - name.size().y / 2.0), name, pal.text);
    ui.painter().galley(pos2(after, y - amount.size().y / 2.0), amount, pal.muted);
    if !active {
        return resp;
    }
    focus_ring(ui, &resp, pal);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

enum Note {
    /// Une barre à la mesure de sa part dans le dossier affiché.
    Share { part: u64, whole: u64, color: Color32 },
    Place(String),
}

enum Mark {
    Icon(&'static str, Color32),
    /// La couleur de la case sur la carte.
    Tile(Color32),
}

struct Line<'a> {
    mark: Mark,
    name: &'a str,
    size: &'a str,
    note: Note,
    selected: bool,
    lit: bool,
    /// Supprimé : barré, en rouge.
    gone: bool,
}

fn paint_line(ui: &Ui, rect: Rect, line: &Line<'_>, pal: &Palette) {
    let painter = ui.painter();
    let bg = rect.shrink2(vec2(10.0, 1.0));
    if line.selected || line.lit {
        painter.rect_filled(bg, CornerRadius::same(9), if line.selected { pal.selected } else { pal.hover });
    }
    let (left, right) = (rect.left() + PAGE_LEFT + 28.0, rect.right() - 20.0);
    let (first, second) = (rect.top() + 16.0, rect.top() + 34.0);
    let mark = pos2(rect.left() + PAGE_LEFT + 9.0, rect.center().y);
    match line.mark {
        Mark::Icon(icon, tint) => icon_at(painter, mark, icon, 19.0, tint),
        Mark::Tile(color) => {
            painter.rect_filled(Rect::from_center_size(mark, egui::Vec2::splat(16.0)), CornerRadius::same(4), color);
        }
    }
    let size_color = if line.gone { pal.muted } else { pal.text };
    let size = painter.text(pos2(right, first), Align2::RIGHT_CENTER, line.size, body(13.5), size_color);
    let room = (size.left() - left - 10.0).max(40.0);
    let name = ui.fonts_mut(|f| elide_middle(f, line.name, &[], &body(14.5), room, 0.3)).0;
    if line.gone {
        let galley = ui.fonts_mut(|f| f.layout_job(struck(name, 14.5, pal)));
        painter.galley(pos2(left, first - galley.size().y / 2.0), galley, pal.gone);
    } else {
        painter.text(pos2(left, first), Align2::LEFT_CENTER, name, body(14.5), pal.text);
    }
    match &line.note {
        Note::Place(place) => {
            let place = ui.fonts_mut(|f| elide_steps(f, place, &[], &body(12.5), right - left)).0;
            painter.text(pos2(left, second), Align2::LEFT_CENTER, place, body(12.5), pal.muted);
        }
        Note::Share { part, whole, color } => {
            painter.text(pos2(right, second), Align2::RIGHT_CENTER, share(*part, *whole), body(12.0), pal.muted);
            let track = Rect::from_min_max(pos2(left, second - 2.0), pos2(right - 52.0, second + 2.0));
            painter.rect_filled(track, CornerRadius::same(2), if line.selected || line.lit { pal.bg } else { pal.hover });
            let width = track.width() * (*part as f64 / (*whole).max(1) as f64) as f32;
            if width >= 0.5 {
                painter.rect_filled(Rect::from_min_size(track.min, vec2(width.max(2.0), 4.0)), CornerRadius::same(2), *color);
            }
        }
    }
}

/// Le nom de ce qui a été supprimé : barré, en rouge.
fn struck(name: String, size: f32, pal: &Palette) -> LayoutJob {
    let mut job = LayoutJob::simple_singleline(name, body(size), pal.gone);
    for section in &mut job.sections {
        section.format.strikethrough = Stroke::new(1.5, pal.gone);
    }
    job
}

fn open_bin() -> String {
    tf!("Ouvrir la Corbeille", "Open the {BIN}")
}

/// Ce qu'est devenu un élément supprimé.
pub(super) fn fate_label(how: Removal) -> String {
    match how {
        Removal::Recycle => tf!("Dans la Corbeille", "In the {BIN}"),
        Removal::Erase => t!("Supprimé", "Deleted").to_owned(),
    }
}

/// Menu d'un élément, le même dans la liste et sur la carte.
pub(super) fn space_menu(ui: &mut Ui, folder: &Folder, item: Item, fate: Option<Removal>, actions: &mut Vec<Action>, pal: &Palette) {
    ui.set_width(300.0);
    ui.spacing_mut().item_spacing.y = 1.0;
    let mut entry = |ui: &mut Ui, icon: &str, label: &str, keys: &str, action: SpaceAction| {
        if menu_item(ui, Some(icon), label, keys, false, pal).clicked() {
            actions.push(Action::Space(action));
        }
    };
    if let Some(how) = fate {
        // Il n'est plus là : reste à le retrouver.
        if how == Removal::Recycle {
            entry(ui, icons::TRASH, &open_bin(), "", SpaceAction::Shell(item, ShellAction::ShowBin));
        }
        entry(ui, icons::COPY, t!("Copier le chemin", "Copy the path"), "Ctrl+C", SpaceAction::Copy(item, CopyWhat::Path));
        entry(ui, icons::FILE_TEXT, t!("Copier le nom", "Copy the name"), "", SpaceAction::Copy(item, CopyWhat::Name));
        return;
    }
    let is_root = matches!(item, Item::Folder(id) if folder.tree.is_root(id) || id == EVERYTHING);
    let holder = match item {
        Item::Folder(id) => {
            entry(ui, icons::SPACE, t!("Entrer dans ce dossier", "Go into this folder"), ENTER.text(), SpaceAction::Enter(id));
            entry(ui, icons::OPEN, &tf!("Ouvrir dans {}", "Open in {}", FILE_MANAGER.text()), "", SpaceAction::Shell(item, ShellAction::OpenFolder));
            folder.tree.parent(id)
        }
        Item::File(file) => {
            entry(ui, icons::OPEN, t!("Ouvrir", "Open"), ENTER.text(), SpaceAction::Activate(item));
            if CAN_OPEN_WITH {
                entry(ui, icons::APP, t!("Ouvrir avec…", "Open with…"), "", SpaceAction::Shell(item, ShellAction::OpenWith));
            }
            folder.tree.folder_of(file)
        }
    };
    if !is_root {
        entry(ui, icons::FOLDER_OPEN, t!("Afficher dans le dossier", "Show in folder"), CTRL_ENTER.text(), SpaceAction::Shell(item, ShellAction::Reveal));
    }
    // Sur la carte, un fichier peut être rangé bien plus bas que le dossier affiché.
    if let Some(id) = holder.filter(|id| *id != folder.node && *id != EVERYTHING) {
        entry(ui, icons::FOLDER, t!("Aller au dossier qui le contient", "Go to the folder that holds it"), "", SpaceAction::Enter(id));
    }
    ui.separator();
    entry(ui, icons::COPY, t!("Copier le chemin", "Copy the path"), "Ctrl+C", SpaceAction::Copy(item, CopyWhat::Path));
    entry(ui, icons::FILE_TEXT, t!("Copier le nom", "Copy the name"), "", SpaceAction::Copy(item, CopyWhat::Name));
    ui.separator();
    let label = if matches!(item, Item::Folder(_)) {
        t!("Chercher dans ce dossier", "Search in this folder")
    } else {
        t!("Chercher dans le même dossier", "Search in the same folder")
    };
    entry(ui, icons::TEXT_SEARCH, label, "", SpaceAction::SearchIn(item));
    entry(ui, icons::INFO, t!("Propriétés", "Properties"), "", SpaceAction::Shell(item, ShellAction::Properties));
    if !is_root {
        ui.separator();
        entry(ui, icons::TRASH, &to_bin(), DELETE.text(), SpaceAction::Remove(item, Removal::Recycle));
        entry(ui, icons::CLOSE, t!("Supprimer définitivement…", "Delete for good…"), SHIFT_DELETE.text(), SpaceAction::Remove(item, Removal::Erase));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_is_filled_exactly_and_gathers_what_is_too_thin() {
        use crate::engine::space::{ExtensionSum, Family};
        let sum = |ext: &[u8], size| ExtensionSum { ext: Extension::new(ext), family: Family::Other, size, files: 1 };
        let bar = Rect::from_min_size(pos2(50.0, 10.0), vec2(1000.0, 10.0));
        let all = [sum(b"pak", 500), sum(b"", 190), sum(b"zip", 4), sum(b"txt", 2), sum(b"ini", 2), sum(b"log", 2)];
        let parts = slices(&all, 100, 200, bar);
        let kinds: Vec<_> = parts.iter().map(|s| (s.what, s.size)).collect();
        let one = |ext: &[u8]| Sliced::One(Extension::new(ext));
        let wanted = [(one(b"pak"), 500), (one(b""), 190), (one(b"zip"), 4), (Sliced::Rest(3), 6), (Sliced::Hidden, 100), (Sliced::Free, 200)];
        assert!(kinds == wanted);
        assert!((parts.last().unwrap().rect.right() - bar.right()).abs() < 0.01);
        assert!(parts.windows(2).all(|w| (w[0].rect.right() - w[1].rect.left()).abs() < 0.01));
        assert!(slices(&[], 0, 0, bar).is_empty());
    }

    #[test]
    fn shares_read_naturally_in_both_languages() {
        assert_eq!(share(1, 2), "50\u{202F}%");
        assert_eq!(share(34, 1000), "3,4\u{202F}%");
        assert_eq!(share(1, 1_000_000), "<\u{202F}0,1\u{202F}%");
        assert_eq!(share(0, 10), "0\u{202F}%");
        assert_eq!(share(5, 0), "");
        lang::within(lang::Lang::English, || {
            assert_eq!([share(1, 2), share(34, 1000), share(1, 1_000_000)], ["50%", "3.4%", "<0.1%"]);
        });
    }
}
