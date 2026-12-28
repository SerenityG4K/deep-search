//! Application : état, événements et actions. Le dessin de chaque partie de la fenêtre se
//! trouve dans les sous-modules.

mod detail;
mod dialogs;
mod header;
mod list;
mod removal;
mod space;
mod space_map;
mod status;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::epaint::text::LayoutJob;
use egui::text_selection::LabelSelectionState;
use egui::{
    Align, Align2, Color32, CornerRadius, CursorIcon, Event, Frame, Id, Key, Layout, Margin, Modifiers,
    PopupCloseBehavior, Rect, RectAlign, Role, ScrollArea, Sense, Stroke, TextEdit, TextureHandle, TextureOptions, Ui,
    WidgetInfo, pos2, vec2,
};
use rustc_hash::FxHashMap;
use time::UtcOffset;

pub use self::removal::Remover;
use self::removal::Ask;
use self::space::{SpaceAction, SpaceState};
use super::fonts::{self, LazyFonts};
use super::format::{self, compact_count, elide_middle, elide_steps, grouped, highlight_job, plural};
use super::icons;
use super::preview::{PreviewContent, PreviewJob, PreviewWorker};
use super::settings::{LanguageChoice, Settings, ThemeChoice};
use super::theme::{self, DAY, NIGHT, Palette, body, strong, title};
use super::widgets::{
    action_button, chip, drop_button, focus_ring, hanging_row, icon_at, icon_button, icon_label, inline_link, key_cap, menu_item,
    text_toggle,
};
use crate::engine::content::{ContentStats, Snippet};
use crate::engine::export::ExportFormat;
use crate::engine::index::{F_CLOUD, F_DECEPTIVE, F_DIR, F_LINK};
use crate::engine::learn::LearnedItem;
use crate::engine::lexicon::{self, Kind};
use crate::engine::query::{self, KnownFolder, ReadingAction, SortKey, format_size, literalize, remove_span};
use crate::engine::search::{Compiled, Hit, SearchOptions, Snapshot, why};
use crate::engine::service::{Engine, EngineEvent, RootKind, RootPhase, RootView, SearchRequest, unix_now};
use crate::engine::text::display_safe;
use crate::lang::{Both, FILES, Noun};
use crate::platform::{self, BIN, Removal, RemoveError, ShellAction, ShellError};
use crate::{t, tf};

const LIST_LIMIT: usize = 5000;
const HOME_LIMIT: usize = 60;
const TOAST_SECS: u64 = 4;
const CONTENT_DEBOUNCE: Duration = Duration::from_millis(350);
const REFRESH_MIN_GAP: Duration = Duration::from_secs(2);
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(90);
const ROOTS_REFRESH: Duration = Duration::from_millis(300);
const PREVIEW_TEXT_LIMIT: usize = 16 * 1024;
/// Après un clic, laps de temps où la liste ne bouge pas : le second clic d'un double-clic
/// doit toucher le même fichier que le premier.
const CLICK_SETTLE: Duration = Duration::from_millis(700);
/// Au-delà, des résultats qui tardent n'ouvrent plus rien d'eux-mêmes.
const ENTER_PATIENCE: Duration = Duration::from_millis(800);
/// Passé ce délai, le résultat proposé d'office a été vu : il ne change plus tout seul.
const SETTLED_AFTER: Duration = Duration::from_millis(1500);
const MIN_WIDTH_FOR_DETAIL: f32 = 860.0;
const MIN_LIST_WIDTH: f32 = 460.0;
const MIN_DETAIL_WIDTH: f32 = 320.0;
/// Marge de gauche commune à toute la fenêtre, puis place d'une icône devant le texte.
const PAGE_LEFT: f32 = 26.0;
const FIELD_INDENT: f32 = 38.0;

const EXAMPLES: [Both; 5] = [
    Both("facture edf 2024", "invoice acme 2024"),
    Both("pdf de la semaine dernière", "pdf from last week"),
    Both("photos de 2023 de plus de 5 mo", "photos from 2023 over 5 mb"),
    Both("gros fichiers", "big files"),
    Both("raport", "reprot"),
];

/// Un filtre d'un clic : son nom, et le mot qu'il ajoute à la recherche.
struct QuickFilter(Both, Both);

static QUICK_FILTERS: [QuickFilter; 7] = [
    QuickFilter(Both("Documents", "Documents"), Both("type:document", "type:document")),
    QuickFilter(Both("Images", "Images"), Both("type:image", "type:image")),
    QuickFilter(Both("Vidéos", "Videos"), Both("type:video", "type:video")),
    QuickFilter(Both("Audio", "Audio"), Both("type:audio", "type:audio")),
    QuickFilter(Both("Archives", "Archives"), Both("type:archive", "type:archive")),
    QuickFilter(Both("Code", "Code"), Both("type:code", "type:code")),
    QuickFilter(Both("Dossiers", "Folders"), Both("type:dossier", "type:folder")),
];

impl QuickFilter {
    /// Dans l'une ou l'autre langue : la recherche a pu être écrite avant d'en changer.
    fn is_on(&self, query: &str) -> bool {
        query::has_word(query, self.1.0) || query::has_word(query, self.1.1)
    }

    fn removed_from(&self, query: &str) -> String {
        query::without_word(&query::without_word(query, self.1.0), self.1.1)
    }
}

/// Les touches, telles qu'elles sont écrites sur le clavier.
const ENTER: Both = Both("Entrée", "Enter");
const CTRL_ENTER: Both = Both("Ctrl+Entrée", "Ctrl+Enter");
const ESCAPE: Both = Both("Échap", "Esc");
const BACKSPACE: Both = Both("Retour arrière", "Backspace");
const DELETE: Both = Both("Suppr", "Del");
const SHIFT_DELETE: Both = Both("Maj+Suppr", "Shift+Del");

/// Exécute une action sur un fichier. Remplaçable pour les essais, qui ne doivent
/// pas ouvrir de vraies fenêtres.
pub type ShellRunner = Arc<dyn Fn(ShellAction, &Path) -> Result<(), ShellError> + Send + Sync>;

pub struct AppConfig {
    pub engine: Arc<Engine>,
    pub settings: Settings,
    pub data_dir: PathBuf,
    pub pdf_worker: Option<PathBuf>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

enum Slot {
    Header(Both),
    Hit(u32),
    Recent(u32),
}

struct Row {
    name: String,
    /// Dossier, dit comme on le dirait : « Bureau › projets ».
    place: String,
    name_ranges: Vec<Range<usize>>,
    place_ranges: Vec<Range<usize>>,
    snippet: Option<(String, Vec<Range<usize>>)>,
    size: String,
    mtime: u32,
    date: String,
    full_date: String,
    kind: Kind,
    flags: u16,
    path: PathBuf,
    ext: String,
    why: u32,
    fuzzy: bool,
    text: Option<list::RowText>,
}

#[derive(Default)]
struct ResultsView {
    hits: Vec<Hit>,
    total: u64,
    corrections: Vec<(String, String)>,
    synonyms: Vec<String>,
    elapsed: Duration,
    compiled: Option<Arc<Compiled>>,
    snapshot: Option<Arc<Snapshot>>,
    content: Option<Arc<ContentStats>>,
    content_done: bool,
    snippets: FxHashMap<(u32, u32), Snippet>,
    is_home: bool,
    error: Option<String>,
}

struct Toast {
    text: String,
    error: bool,
    until: Instant,
}

struct Confirm {
    path: PathBuf,
    name: String,
    ext: String,
    deceptive: bool,
    remember: bool,
    focus_set: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Overlay {
    None,
    Settings,
    Help,
}

enum PreviewView {
    Empty,
    Loading,
    Message(String),
    Text {
        text: String,
        /// Un texte suivi se lit en caractères proportionnels ; du code, non.
        prose: bool,
        job: LayoutJob,
        /// Recherche dont les mots sont surlignés ; `None` tant que rien n'est mis en forme.
        marked_for: Option<Option<String>>,
    },
    Image(TextureHandle, [usize; 2]),
    Folder { items: Vec<(String, bool)>, more: bool },
}

enum UiMsg {
    Shell { action: ShellAction, path: PathBuf, result: Result<(), ShellError> },
    Removed { path: PathBuf, is_dir: bool, result: Result<Removal, RemoveError> },
    ExportTo(Option<PathBuf>),
    FolderToIndex(Option<PathBuf>),
    FolderToExclude(Option<PathBuf>),
    Recents(Vec<RecentRow>),
}

struct RecentRow {
    path: PathBuf,
    size: u64,
    mtime: u32,
    is_dir: bool,
    attrs: u32,
}

/// Effets demandés pendant le dessin, appliqués une fois celui-ci terminé.
enum Action {
    Select(usize),
    Open(usize),
    ShellOn(usize, ShellAction),
    Copy(usize, CopyWhat),
    SetQuery(String),
    SearchInFolder(usize),
    ShowSpace(usize),
    ToggleFilter(&'static QuickFilter),
    ClearFilters,
    SetSort(Option<SortKey>),
    ToggleRoot(PathBuf, bool),
    Rescan(PathBuf),
    RemoveFolder(PathBuf),
    PickFolderToIndex,
    PickFolderToExclude,
    RemoveExcluded(usize),
    ClearLearning,
    ClearCache,
    SetTheme(ThemeChoice),
    SetLanguage(LanguageChoice),
    SetHideHidden(bool),
    SetZoom(f32),
    OpenData,
    Export,
    SetOverlay(Overlay),
    ToggleContent,
    ToggleStrict,
    TogglePreview,
    CancelContent,
    OpenConfirmed,
    Space(SpaceAction),
}

#[derive(Clone, Copy)]
enum CopyWhat {
    Path,
    Name,
    Folder,
}

pub struct App {
    engine: Arc<Engine>,
    settings: Settings,
    settings_path: PathBuf,
    data_dir: PathBuf,
    pal: Palette,
    applied_pal: Option<Palette>,
    title_bar_done: Option<bool>,
    animate: bool,
    offset: UtcOffset,

    query: String,
    query_seen: String,
    cursor_to_end: bool,
    focus_query: bool,
    select_query: bool,
    strict: bool,
    content_mode: bool,
    sort_override: Option<SortKey>,

    next_id: u64,
    latest: u64,
    submitted_at: Instant,
    /// La recherche en cours ne fait qu'actualiser la liste affichée.
    refreshing: bool,
    submit_at: Option<Instant>,
    last_refresh: Instant,
    results_version: u64,
    waiting: bool,

    results: ResultsView,
    recents: Vec<RecentRow>,
    slots: Vec<Slot>,
    /// Place des titres dans `slots`, en ordre croissant : deux au plus.
    headers: Vec<usize>,
    rows: FxHashMap<usize, Row>,
    /// Minute à laquelle les dates relatives des lignes ont été écrites.
    rows_minute: u64,
    selected: Option<usize>,
    /// Sélection choisie par l'utilisateur, et non la première proposée d'office.
    moved_by_hand: bool,
    scroll_to_selection: bool,
    scroll_offset: f32,
    view_height: f32,
    list_scroll_reset: bool,
    last_click: Option<Instant>,
    /// Dernier menu ouvert sur une ligne de la liste.
    row_menu: Option<egui::Id>,
    /// Décalage à rattraper quand des lignes s'insèrent au-dessus de ce qui est lu.
    scroll_shift: f32,
    /// Ce qui attend la fermeture d'un menu ou la fin d'un clic pour entrer dans la liste.
    held_hits: Vec<(Hit, Snippet)>,
    held_recents: Option<Vec<RecentRow>>,
    /// Entrée frappée avant l'arrivée des résultats : quand, et s'il faut montrer le dossier.
    held_enter: Option<(Instant, bool)>,

    preview_worker: PreviewWorker,
    preview: PreviewView,
    preview_id: u64,
    preview_for: Option<PathBuf>,
    preview_due: Option<Instant>,
    preview_started: Instant,
    preview_prose: bool,
    detail_seen: Option<PathBuf>,

    space: SpaceState,

    roots: Vec<RootView>,
    roots_at: Instant,
    roots_version: u64,

    toasts: Vec<Toast>,
    confirm: Option<Confirm>,
    /// Suppressions à confirmer, l'une après l'autre.
    asks: Vec<Ask>,
    overlay: Overlay,
    actions: Vec<Action>,

    msg_tx: Sender<UiMsg>,
    msg_rx: Receiver<UiMsg>,
    wake: Arc<dyn Fn() + Send + Sync>,
    ctx: egui::Context,
    shell: ShellRunner,
    remover: Remover,
    removers: Vec<std::thread::JoinHandle<()>>,
    lazy_fonts: LazyFonts,
    relayout: bool,
    panics: u32,
    settings_dirty: bool,
}

const QUERY_ID: &str = "requete";

fn query_id() -> Id {
    Id::unique(QUERY_ID)
}

fn explain(flags: u32) -> Vec<&'static str> {
    const LABELS: [(u32, Both); 18] = [
        (why::EXACT, Both("Le nom correspond exactement", "The name matches exactly")),
        (why::PREFIX, Both("Le nom commence par ce mot", "The name starts with this word")),
        (why::WORD, Both("Ce mot figure dans le nom", "This word is in the name")),
        (why::SUBSTRING, Both("Le nom contient ce texte", "The name contains this text")),
        (why::PLURAL, Both("Même mot, au singulier ou au pluriel", "Same word, singular or plural")),
        (why::SYNONYM, Both("Synonyme ou traduction du mot cherché", "Synonym or translation of your word")),
        (why::ACRONYM, Both("Initiales des mots du nom", "Initials of the words in the name")),
        (why::TYPO, Both("Faute de frappe corrigée", "Typo corrected")),
        (why::SOUND, Both("Se prononce de la même façon", "Sounds the same")),
        (why::LETTERS, Both("Lettres du nom, dans le bon ordre", "Letters of the name, in the right order")),
        (why::PATH, Both("Trouvé dans le chemin du dossier", "Found in the folder path")),
        (why::FAMILY, Both("Du type demandé", "Of the type you asked for")),
        (why::DATE, Both("De la période demandée", "From the period you asked for")),
        (why::EXTENSION, Both("Trouvé dans l'extension", "Found in the extension")),
        (why::CONTENT, Both("Trouvé dans le texte du fichier", "Found in the text of the file")),
        (why::HABIT, Both("Vous l'avez déjà ouvert", "You have opened it before")),
        (why::RECENT, Both("Modifié récemment", "Recently modified")),
        (why::PERSONAL, Both("Dans vos dossiers personnels", "In your personal folders")),
    ];
    LABELS.iter().filter(|(bit, _)| flags & bit != 0).map(|(_, label)| label.text()).collect()
}

fn sort_label(key: SortKey) -> &'static str {
    match key {
        SortKey::Relevance => t!("Pertinence", "Relevance"),
        SortKey::DateDesc => t!("Plus récents", "Newest"),
        SortKey::DateAsc => t!("Plus anciens", "Oldest"),
        SortKey::SizeDesc => t!("Plus gros", "Largest"),
        SortKey::SizeAsc => t!("Plus petits", "Smallest"),
        SortKey::NameAsc => t!("Nom", "Name"),
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, cfg: AppConfig) -> App {
        let ctx = &cc.egui_ctx;
        ctx.set_fonts(fonts::definitions());
        ctx.set_zoom_factor(cfg.settings.zoom);
        let animate = platform::animations_enabled();
        let (msg_tx, msg_rx) = unbounded();
        let preview_worker = PreviewWorker::start(cfg.pdf_worker.clone(), cfg.wake.clone());
        let pal = palette_for(cfg.settings.theme, ctx.system_theme());
        let mut app = App {
            engine: cfg.engine,
            settings_path: cfg.data_dir.join("settings.json"),
            data_dir: cfg.data_dir,
            settings: cfg.settings,
            pal,
            applied_pal: None,
            title_bar_done: None,
            animate,
            offset: UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC),
            query: String::new(),
            query_seen: String::new(),
            cursor_to_end: false,
            focus_query: true,
            select_query: false,
            strict: false,
            content_mode: false,
            sort_override: None,
            next_id: 0,
            latest: 0,
            submitted_at: Instant::now(),
            refreshing: false,
            submit_at: None,
            last_refresh: Instant::now(),
            results_version: 0,
            waiting: false,
            results: ResultsView::default(),
            recents: Vec::new(),
            slots: Vec::new(),
            headers: Vec::new(),
            rows: FxHashMap::default(),
            rows_minute: 0,
            selected: None,
            moved_by_hand: false,
            scroll_to_selection: false,
            scroll_offset: 0.0,
            view_height: 400.0,
            list_scroll_reset: false,
            last_click: None,
            row_menu: None,
            scroll_shift: 0.0,
            held_hits: Vec::new(),
            held_recents: None,
            held_enter: None,
            preview_worker,
            preview: PreviewView::Empty,
            preview_id: 0,
            preview_for: None,
            preview_due: None,
            preview_started: Instant::now(),
            preview_prose: false,
            detail_seen: None,
            space: SpaceState::new(cfg.wake.clone()),
            roots: Vec::new(),
            roots_at: Instant::now() - ROOTS_REFRESH,
            roots_version: 0,
            toasts: Vec::new(),
            confirm: None,
            asks: Vec::new(),
            overlay: Overlay::None,
            actions: Vec::new(),
            msg_tx,
            msg_rx,
            wake: cfg.wake,
            ctx: ctx.clone(),
            shell: Arc::new(platform::shell_action),
            remover: Arc::new(platform::remove),
            removers: Vec::new(),
            lazy_fonts: LazyFonts::default(),
            relayout: false,
            panics: 0,
            settings_dirty: false,
        };
        app.load_recents();
        app.submit(false);
        app
    }

    /// Remplace l'exécution des actions sur les fichiers.
    pub fn with_shell(mut self, shell: ShellRunner) -> App {
        self.shell = shell;
        self
    }

    /// Remplace la suppression des fichiers.
    pub fn with_remover(mut self, remover: Remover) -> App {
        self.remover = remover;
        self
    }

    /// Remplit la barre de recherche et lance la recherche.
    pub fn set_query(&mut self, text: String) {
        if self.space.open {
            self.close_space();
        }
        self.query = text;
        self.query_seen = self.query.clone();
        self.focus_query = true;
        self.cursor_to_end = true;
        self.submit(false);
    }

    /// Le moteur, qui survit à la fenêtre le temps de finir son travail.
    pub fn engine(&self) -> Arc<Engine> {
        self.engine.clone()
    }

    /// Texte de la barre de recherche.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Chemin du résultat sélectionné.
    pub fn selected_path(&self) -> Option<PathBuf> {
        self.selected.and_then(|s| self.slot_path(s))
    }

    /// Nombre d'incidents de dessin rattrapés depuis le lancement.
    pub fn panic_count(&self) -> u32 {
        self.panics
    }

    /// La recherche porte-t-elle sur le texte des fichiers ?
    pub fn content_mode(&self) -> bool {
        self.content_mode
    }

    fn load_recents(&self) {
        let items: Vec<LearnedItem> = self.engine.recent_opens(5);
        let tx = self.msg_tx.clone();
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("recents".into()).spawn(move || {
            let mut out = Vec::new();
            for item in items {
                let path = PathBuf::from(&item.path);
                let _ = platform::stat_entry(&path, |raw| {
                    out.push(RecentRow { path: path.clone(), size: raw.size, mtime: raw.mtime, is_dir: raw.is_dir, attrs: raw.attrs });
                });
            }
            let _ = tx.send(UiMsg::Recents(out));
            wake();
        });
    }

    // -----------------------------------------------------------------------
    // Recherche
    // -----------------------------------------------------------------------

    fn submit(&mut self, refresh: bool) {
        self.next_id += 1;
        self.latest = self.next_id;
        let text = self.query.trim().to_owned();
        let blank = text.is_empty();
        let opts = SearchOptions {
            limit: if blank { HOME_LIMIT } else { LIST_LIMIT },
            hide_hidden: self.settings.hide_hidden,
            strict: self.strict,
            sort: if blank { Some(SortKey::DateDesc) } else { self.sort_override },
            now: unix_now() as u32,
            personal_only: blank,
        };
        let content_mode = self.content_mode && !blank;
        self.engine.submit(SearchRequest { id: self.latest, text, opts, content_mode });
        self.submit_at = None;
        // Actualiser une recherche dont la réponse n'est pas encore là reste une nouvelle recherche.
        self.refreshing = refresh && (self.refreshing || !self.waiting);
        self.waiting = true;
        if !refresh {
            self.submitted_at = Instant::now();
        }
        self.last_refresh = Instant::now();
    }

    fn request_for_export(&self) -> SearchRequest {
        SearchRequest {
            id: 0,
            text: self.query.trim().to_owned(),
            opts: SearchOptions {
                limit: LIST_LIMIT,
                hide_hidden: self.settings.hide_hidden,
                strict: self.strict,
                sort: self.sort_override,
                now: unix_now() as u32,
                personal_only: false,
            },
            content_mode: self.content_mode,
        }
    }

    fn pump_events(&mut self) {
        while let Some(ev) = self.engine.poll() {
            match ev {
                // Résultats actualisés pendant un clic ou sous un menu ouvert : les afficher
                // ferait agir sur un autre fichier. Ils seront redemandés juste après.
                EngineEvent::Results(r) if r.id == self.latest && self.refreshing && self.is_busy_with_list() => {
                    self.waiting = false;
                }
                EngineEvent::Results(r) if r.id == self.latest => {
                    // Une nouvelle recherche propose son meilleur résultat : c'est lui qu'ouvre Entrée.
                    // Une simple actualisation garde le fichier choisi, ou déjà regardé.
                    let looked_at = self.moved_by_hand || self.submitted_at.elapsed() > SETTLED_AFTER;
                    let keep = self.selected_path().filter(|_| self.refreshing && looked_at);
                    if let Some(menu) = self.row_menu.take_if(|_| !self.refreshing) {
                        // Resté ouvert, il viserait une ligne de l'ancienne liste.
                        egui::Popup::close_id(&self.ctx, menu);
                    }
                    self.held_hits.clear();
                    let is_home = self.query.trim().is_empty();
                    self.results_version = r.snapshot.version;
                    self.results = ResultsView {
                        total: r.outcome.total,
                        corrections: r.outcome.corrections,
                        synonyms: r.outcome.synonyms,
                        elapsed: r.outcome.elapsed,
                        error: r.outcome.compiled.query.error.clone(),
                        hits: r.outcome.hits,
                        compiled: Some(r.outcome.compiled),
                        snapshot: Some(r.snapshot),
                        content: r.content,
                        content_done: false,
                        snippets: FxHashMap::default(),
                        is_home,
                    };
                    self.waiting = false;
                    self.rebuild_slots(keep, !self.refreshing);
                }
                EngineEvent::Results(_) => {}
                EngineEvent::ContentHit { id, hit, snippet } if id == self.latest => {
                    self.held_hits.push((hit, snippet));
                }
                EngineEvent::ContentDone { id } if id == self.latest => {
                    self.results.content_done = true;
                }
                EngineEvent::Failed { id, message } => {
                    if id == self.latest {
                        self.waiting = false;
                        self.toast(message, true);
                    }
                }
                EngineEvent::ExportDone(result) => match result {
                    Ok((n, path)) => {
                        let name = path.file_name().map_or_else(String::new, |x| x.to_string_lossy().into_owned());
                        const EXPORTED: Noun = Noun(
                            Both("résultat exporté", "result exported"),
                            Both("résultats exportés", "results exported"),
                        );
                        self.toast(tf!("{} dans {name}", "{} to {name}", plural(n, EXPORTED)), false);
                    }
                    Err(e) => self.toast(e, true),
                },
                _ => {}
            }
        }
        while let Ok(msg) = self.msg_rx.try_recv() {
            self.handle_msg(msg);
        }
        while let Some(res) = self.preview_worker.poll() {
            if res.id == self.preview_id {
                self.set_preview_content(res.content);
            }
        }
        self.pump_space();
        if self.held_hits.is_empty() && self.held_recents.is_none() {
            return;
        }
        if self.is_busy_with_list() {
            self.ctx.request_repaint_after(CLICK_SETTLE);
            return;
        }
        for (hit, snippet) in std::mem::take(&mut self.held_hits) {
            self.results.snippets.insert((hit.seg, hit.idx), snippet);
            self.results.total += 1;
            self.insert_hit(hit);
        }
        if let Some(list) = self.held_recents.take() {
            self.recents = list;
            if self.results.is_home {
                let keep = self.selected_path();
                self.rebuild_slots(keep, false);
            }
        }
    }

    /// Un menu de fichier ouvert ou un clic à peine donné visent une ligne précise.
    fn is_busy_with_list(&self) -> bool {
        self.last_click.is_some_and(|t| t.elapsed() < CLICK_SETTLE)
            || self.row_menu.is_some_and(|menu| egui::Popup::is_id_open(&self.ctx, menu))
    }

    /// Range un fichier trouvé dans l'ordre demandé : ils arrivent dans l'ordre de lecture.
    fn insert_hit(&mut self, hit: Hit) {
        let at = self.results.hits.partition_point(|h| h.rank >= hit.rank);
        self.results.hits.insert(at, hit);
        self.slots.push(Slot::Hit(self.slots.len() as u32));
        self.rows.retain(|slot, _| *slot < at);
        self.scroll_shift += self.shift_for_insertion(at);
        match self.selected {
            Some(s) if self.moved_by_hand => self.selected = Some(if at <= s { s + 1 } else { s }),
            _ => self.select_first(),
        }
    }

    fn handle_msg(&mut self, msg: UiMsg) {
        match msg {
            UiMsg::Shell { action, path, result } => {
                match result {
                    Ok(()) if matches!(action, ShellAction::Open | ShellAction::OpenAnyway | ShellAction::OpenFolder) => {
                        self.engine.record_open(&path, self.query.trim());
                    }
                    Ok(()) => {}
                    Err(ShellError::NeedsConsent) => {
                        let name = display_safe(&path.file_name().unwrap_or_default().to_string_lossy());
                        let ext = extension_opened(&path);
                        self.confirm = Some(Confirm { name, ext, path, deceptive: false, remember: false, focus_set: false });
                    }
                    Err(ShellError::Missing) => {
                        self.engine.forget_path(&path);
                        self.notify(t!("Ce fichier n'existe plus à cet emplacement.", "This file is no longer there."), true);
                    }
                    Err(ShellError::Failed(message)) => self.toast(message, true),
                }
            }
            UiMsg::Removed { path, is_dir, result } => self.removal_done(path, is_dir, result),
            UiMsg::ExportTo(Some(path)) => {
                let format = match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
                    Some("txt") => ExportFormat::Txt,
                    _ => ExportFormat::Csv(platform::csv_separator()),
                };
                let listed = if self.results.content.is_some() {
                    self.results.snapshot.clone().map(|s| (s, self.results.hits.clone()))
                } else {
                    None
                };
                self.engine.export(self.request_for_export(), listed, path, format);
                self.notify(t!("Export en cours…", "Exporting…"), false);
            }
            UiMsg::FolderToIndex(Some(path)) => match self.engine.add_folder(path.clone()) {
                Ok(()) => {
                    self.settings.folders.push(path);
                    self.persist_enabled_roots();
                }
                Err(e) => self.toast(e, true),
            },
            UiMsg::FolderToExclude(Some(path)) => {
                let folder = path.to_string_lossy().into_owned();
                if self.settings.excluded.contains(&folder) {
                    self.notify(t!("Ce dossier est déjà ignoré.", "This folder is already ignored."), false);
                    return;
                }
                self.settings.excluded.push(folder);
                self.engine.set_excluded(&self.settings.excluded);
                self.settings_dirty = true;
                let text = t!(
                    "Dossier ignoré : son contenu disparaît des résultats.",
                    "Folder ignored: its contents no longer appear in the results."
                );
                self.notify(text, false);
            }
            UiMsg::Recents(list) => self.held_recents = Some(list),
            UiMsg::ExportTo(None) | UiMsg::FolderToIndex(None) | UiMsg::FolderToExclude(None) => {}
        }
    }

    fn notify(&mut self, text: &str, error: bool) {
        self.toast(text.to_owned(), error);
    }

    fn toast(&mut self, text: String, error: bool) {
        let secs = if error { TOAST_SECS * 2 } else { TOAST_SECS };
        self.toasts.push(Toast { text, error, until: Instant::now() + Duration::from_secs(secs) });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn rebuild_slots(&mut self, keep: Option<PathBuf>, fresh_list: bool) {
        self.rows.clear();
        self.slots.clear();
        self.moved_by_hand = keep.is_some() && self.moved_by_hand;
        if self.results.is_home {
            if !self.recents.is_empty() {
                self.slots.push(Slot::Header(Both("Ouverts récemment", "Recently opened")));
                self.slots.extend((0..self.recents.len()).map(|i| Slot::Recent(i as u32)));
            }
            if !self.results.hits.is_empty() {
                let heading = Both("Modifiés récemment dans vos dossiers", "Recently modified in your folders");
                self.slots.push(Slot::Header(heading));
                self.slots.extend((0..self.results.hits.len()).map(|i| Slot::Hit(i as u32)));
            }
            self.selected = keep.as_deref().and_then(|path| self.slot_of(path));
        } else {
            let mut approx_shown = false;
            let sorted_by_relevance =
                self.results.compiled.as_ref().is_none_or(|c| c.sort() == SortKey::Relevance);
            for (i, h) in self.results.hits.iter().enumerate() {
                if h.fuzzy && !approx_shown && sorted_by_relevance {
                    approx_shown = true;
                    self.slots.push(Slot::Header(Both("Correspondances approchées", "Approximate matches")));
                }
                self.slots.push(Slot::Hit(i as u32));
            }
            self.selected = keep.as_deref().and_then(|path| self.slot_of(path));
            if self.selected.is_none() {
                self.select_first();
            }
        }
        let is_header = |(i, slot): (usize, &Slot)| matches!(slot, Slot::Header(_)).then_some(i);
        self.headers = self.slots.iter().enumerate().filter_map(is_header).collect();
        if fresh_list {
            self.list_scroll_reset = true;
        }
        self.schedule_preview();
    }

    fn slot_of(&self, path: &Path) -> Option<usize> {
        (0..self.slots.len()).find(|s| self.slot_path(*s).as_deref() == Some(path))
    }

    fn select_first(&mut self) {
        self.selected = self.slots.iter().position(|s| !matches!(s, Slot::Header(_)));
        self.schedule_preview();
    }

    fn slot_path(&self, slot: usize) -> Option<PathBuf> {
        match self.slots.get(slot)? {
            Slot::Hit(i) => {
                let hit = self.results.hits.get(*i as usize)?;
                let snap = self.results.snapshot.as_ref()?;
                let (seg, _) = snap.resolve(hit)?;
                Some(seg.full_path(hit.idx))
            }
            Slot::Recent(i) => Some(self.recents.get(*i as usize)?.path.clone()),
            Slot::Header(_) => None,
        }
    }

    fn ensure_row(&mut self, ctx: &egui::Context, slot: usize) {
        if self.rows.contains_key(&slot) {
            return;
        }
        let Some(row) = self.make_row(slot) else { return };
        self.relayout |= self.lazy_fonts.ensure(ctx, &row.name);
        self.relayout |= self.lazy_fonts.ensure(ctx, &row.place);
        if let Some((text, _)) = &row.snippet {
            self.relayout |= self.lazy_fonts.ensure(ctx, text);
        }
        self.rows.insert(slot, row);
    }

    fn make_row(&self, slot: usize) -> Option<Row> {
        let now = unix_now();
        match self.slots.get(slot)? {
            Slot::Hit(i) => {
                let hit = self.results.hits.get(*i as usize)?;
                let snap = self.results.snapshot.as_ref()?;
                let (seg, e) = snap.resolve(hit)?;
                let name = display_safe(&seg.name(e));
                let dir = seg.dir_path(seg.dirs.get(e.dir as usize)?);
                let place = place_of(&display_safe(&dir), self.engine.known_folders());
                let compiled = self.results.compiled.as_ref();
                let name_ranges = compiled.map_or_else(Vec::new, |c| c.highlight_name(&name));
                // Le chemin ne se surligne que s'il explique la présence du résultat.
                let path_matters = hit.why & why::PATH != 0 || compiled.is_some_and(|c| !c.query.in_paths.is_empty());
                let place_ranges = match compiled {
                    Some(c) if path_matters => c.highlight_path(&place),
                    _ => Vec::new(),
                };
                let snippet = self.results.snippets.get(&(hit.seg, hit.idx)).map(|s| {
                    let text = tf!("Ligne {} : {}", "Line {}: {}", s.line, display_safe(&s.text));
                    let ranges = compiled.map_or_else(Vec::new, |c| c.highlight_text(&text));
                    (text, ranges)
                });
                Some(Row {
                    name,
                    place,
                    name_ranges,
                    place_ranges,
                    snippet,
                    size: if e.flags & F_DIR != 0 { String::new() } else { format_size(e.size) },
                    mtime: e.mtime,
                    date: format::relative_date(e.mtime, now, self.offset),
                    full_date: format::full_date(e.mtime, self.offset),
                    kind: Kind::from_u8(e.kind),
                    flags: e.flags,
                    path: seg.full_path(hit.idx),
                    ext: String::from_utf8_lossy(seg.ext_bytes(e)).into_owned(),
                    why: hit.why,
                    fuzzy: hit.fuzzy,
                    text: None,
                })
            }
            Slot::Recent(i) => {
                let r = self.recents.get(*i as usize)?;
                let raw_name = r.path.file_name().map_or_else(|| r.path.to_string_lossy(), |n| n.to_string_lossy());
                let name = display_safe(&raw_name);
                let dir = r.path.parent().map_or_else(String::new, |p| display_safe(&platform::index_text(p)));
                let place = place_of(&dir, self.engine.known_folders());
                let ext = crate::engine::text::fold(
                    &r.path.extension().map_or_else(String::new, |x| x.to_string_lossy().into_owned()),
                );
                let mut flags = 0;
                if r.is_dir {
                    flags |= F_DIR;
                }
                if r.attrs & platform::CLOUD_ONLY_ATTRS != 0 {
                    flags |= F_CLOUD;
                }
                if raw_name.chars().any(crate::engine::text::is_deceptive_char) {
                    flags |= F_DECEPTIVE;
                }
                Some(Row {
                    name,
                    place,
                    name_ranges: Vec::new(),
                    place_ranges: Vec::new(),
                    snippet: None,
                    size: if r.is_dir { String::new() } else { format_size(r.size) },
                    mtime: r.mtime,
                    date: format::relative_date(r.mtime, now, self.offset),
                    full_date: format::full_date(r.mtime, self.offset),
                    kind: if r.is_dir { Kind::Folder } else { lexicon::kind_of_ext(&ext) },
                    flags,
                    path: r.path.clone(),
                    ext,
                    why: why::HABIT,
                    fuzzy: false,
                    text: None,
                })
            }
            Slot::Header(_) => None,
        }
    }

    // -----------------------------------------------------------------------
    // Aperçu
    // -----------------------------------------------------------------------

    fn schedule_preview(&mut self) {
        self.preview_due = Some(Instant::now() + PREVIEW_DEBOUNCE);
    }

    fn start_preview(&mut self) {
        self.preview_due = None;
        let Some(slot) = self.selected else {
            self.preview = PreviewView::Empty;
            self.preview_for = None;
            return;
        };
        let Some(path) = self.slot_path(slot) else { return };
        if self.preview_for.as_deref() == Some(path.as_path()) {
            return;
        }
        let Some(row) = self.make_row(slot) else { return };
        self.preview_id += 1;
        self.preview_for = Some(path.clone());
        self.preview = PreviewView::Loading;
        self.preview_started = Instant::now();
        let code = matches!(row.kind, Kind::Code | Kind::Database | Kind::System | Kind::Other);
        self.preview_prose = !code && !matches!(row.ext.as_str(), "csv" | "tsv" | "log" | "ini" | "json" | "xml");
        self.preview_worker.request(PreviewJob {
            id: self.preview_id,
            path,
            is_dir: row.flags & F_DIR != 0,
            is_image: row.kind == Kind::Image,
            is_text_like: crate::engine::content::is_searchable_kind(row.kind),
            remote: row.flags & F_CLOUD != 0,
            size: self.selected_size(slot),
            ext: row.ext,
        });
    }

    fn selected_size(&self, slot: usize) -> u64 {
        match self.slots.get(slot) {
            Some(Slot::Hit(i)) => {
                let hit = self.results.hits.get(*i as usize);
                let snap = self.results.snapshot.as_ref();
                match (hit, snap) {
                    (Some(h), Some(s)) => s.resolve(h).map_or(0, |(_, e)| e.size),
                    _ => 0,
                }
            }
            Some(Slot::Recent(i)) => self.recents.get(*i as usize).map_or(0, |r| r.size),
            _ => 0,
        }
    }

    fn set_preview_content(&mut self, content: PreviewContent) {
        self.preview = match content {
            PreviewContent::Message(m) => PreviewView::Message(m),
            PreviewContent::Text(text) => {
                let text = text.trim_start();
                let mut clean: String = text.chars().take(PREVIEW_TEXT_LIMIT).map(clean_preview_char).collect();
                if text.chars().nth(PREVIEW_TEXT_LIMIT).is_some() {
                    clean.push('…');
                }
                PreviewView::Text {
                    text: clean,
                    prose: self.preview_prose,
                    job: LayoutJob::default(),
                    marked_for: None,
                }
            }
            PreviewContent::Image(image) => {
                let size = image.size;
                PreviewView::Image(self.ctx.load_texture("apercu", image, TextureOptions::LINEAR), size)
            }
            PreviewContent::Folder { items, more } => {
                let items: Vec<(String, bool)> = items.into_iter().map(|(n, dir)| (display_safe(&n), dir)).collect();
                for (name, _) in &items {
                    self.lazy_fonts.ensure(&self.ctx, name);
                }
                PreviewView::Folder { items, more }
            }
        };
    }

    // -----------------------------------------------------------------------
    // Actions
    // -----------------------------------------------------------------------

    fn run_shell(&self, action: ShellAction, path: PathBuf) {
        let tx = self.msg_tx.clone();
        let wake = self.wake.clone();
        let shell = self.shell.clone();
        let _ = std::thread::Builder::new().name("shell".into()).spawn(move || {
            let result = shell(action, &path);
            let _ = tx.send(UiMsg::Shell { action, path, result });
            wake();
        });
    }

    fn request_open(&mut self, slot: usize) {
        let Some(row) = self.make_row(slot) else { return };
        self.open_or_confirm(row.name, row.path, row.flags);
    }

    /// Ouvre, ou demande d'abord si ce fichier peut lancer un programme ou cache son type.
    fn open_or_confirm(&mut self, name: String, path: PathBuf, flags: u16) {
        // D'après le vrai nom : l'index ne retient pas les extensions les plus longues.
        let ext = extension_opened(&path);
        let deceptive = flags & F_DECEPTIVE != 0;
        let is_dir = flags & F_DIR != 0;
        let risky = !is_dir && (lexicon::is_risky_to_open(&ext) || platform::is_dangerous_type(&ext));
        let trusted = self.settings.trusted_exts.contains(&ext);
        if deceptive || (risky && !trusted) {
            self.confirm = Some(Confirm { name, ext, path, deceptive, remember: false, focus_set: false });
        } else {
            self.run_shell(if is_dir { ShellAction::OpenFolder } else { ShellAction::Open }, path);
        }
    }

    fn copy_from(&mut self, ctx: &egui::Context, path: &Path, what: CopyWhat) {
        let (part, note) = match what {
            CopyWhat::Path => (Some(path.as_os_str()), t!("Chemin copié", "Path copied")),
            CopyWhat::Name => (path.file_name().or(Some(path.as_os_str())), t!("Nom copié", "Name copied")),
            CopyWhat::Folder => (path.parent().map(Path::as_os_str), t!("Dossier copié", "Folder copied")),
        };
        ctx.copy_text(part.map_or_else(String::new, |p| p.to_string_lossy().into_owned()));
        self.notify(note, false);
    }

    fn apply_actions(&mut self, ctx: &egui::Context) {
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::Select(slot) => {
                    self.selected = Some(slot);
                    self.moved_by_hand = true;
                    self.last_click = Some(Instant::now());
                    self.focus_query = true;
                    self.schedule_preview();
                }
                Action::Open(slot) => self.request_open(slot),
                Action::ShellOn(slot, shell) => {
                    if let Some(path) = self.slot_path(slot) {
                        self.run_shell(shell, path);
                    }
                }
                Action::Copy(slot, what) => {
                    if let Some(row) = self.make_row(slot) {
                        self.copy_from(ctx, &row.path, what);
                    }
                }
                Action::SetQuery(text) => {
                    self.set_query(text);
                    self.select_query = false;
                }
                Action::SearchInFolder(slot) => {
                    if let Some(row) = self.make_row(slot) {
                        let folder = if row.flags & F_DIR != 0 {
                            row.path.to_string_lossy().into_owned()
                        } else {
                            row.path.parent().map_or_else(String::new, |p| p.to_string_lossy().into_owned())
                        };
                        self.set_query(tf!("dans:\"{folder}\" ", "in:\"{folder}\" "));
                    }
                }
                Action::ShowSpace(slot) => {
                    if let Some(row) = self.make_row(slot) {
                        self.apply_space(ctx, SpaceAction::Show { path: row.path, is_dir: row.flags & F_DIR != 0 });
                    }
                }
                Action::ToggleFilter(filter) => {
                    let token = filter.1.text();
                    let on = !filter.is_on(&self.query);
                    let mut q = self.query_without_filters();
                    if on {
                        q = if q.is_empty() { token.to_owned() } else { format!("{q} {token}") };
                    }
                    self.set_query(q);
                }
                Action::ClearFilters => {
                    let q = self.query_without_filters();
                    self.set_query(q);
                }
                Action::SetSort(key) => {
                    self.sort_override = key;
                    self.list_scroll_reset = true;
                    self.focus_query = true;
                    self.submit(false);
                }
                Action::ToggleRoot(path, on) => {
                    self.engine.set_root_enabled(&path, on);
                    self.roots_at = Instant::now() - ROOTS_REFRESH;
                    self.persist_enabled_roots();
                    self.submit(true);
                }
                Action::Rescan(path) => {
                    self.engine.rescan(&path);
                    let text = t!(
                        "Relecture lancée. L'index actuel reste utilisable.",
                        "Reading everything again. You can keep searching meanwhile."
                    );
                    self.notify(text, false);
                }
                Action::RemoveFolder(path) => {
                    self.engine.remove_folder(&path);
                    self.settings.folders.retain(|f| f != &path);
                    self.persist_enabled_roots();
                    self.submit(true);
                }
                Action::PickFolderToIndex => {
                    self.pick_folder(UiMsg::FolderToIndex);
                }
                Action::PickFolderToExclude => {
                    self.pick_folder(UiMsg::FolderToExclude);
                }
                Action::RemoveExcluded(i) => {
                    if i < self.settings.excluded.len() {
                        self.settings.excluded.remove(i);
                        self.engine.set_excluded(&self.settings.excluded);
                        self.settings_dirty = true;
                    }
                }
                Action::ClearLearning => {
                    self.engine.clear_learning();
                    self.recents.clear();
                    let keep = self.selected_path();
                    if self.results.is_home {
                        self.rebuild_slots(keep, false);
                    }
                    self.notify(t!("Historique effacé.", "History cleared."), false);
                }
                Action::ClearCache => {
                    let n = self.engine.clear_cache();
                    let text = if n == 0 {
                        t!("Aucun index enregistré à supprimer.", "There is no saved index to delete.")
                    } else {
                        t!(
                            "Index supprimé. Vos disques seront relus au prochain démarrage.",
                            "Index deleted. Your disks will be read again at the next start."
                        )
                    };
                    self.notify(text, false);
                }
                Action::SetTheme(choice) => {
                    self.settings.theme = choice;
                    self.settings_dirty = true;
                }
                Action::SetLanguage(choice) => {
                    self.settings.language = choice;
                    self.settings_dirty = true;
                    choice.apply();
                    // Ce qui est déjà écrit : les lignes, la carte, l'aperçu et la phrase comprise.
                    self.rows.clear();
                    self.space.painted = None;
                    self.preview_for = None;
                    self.schedule_preview();
                    self.submit(true);
                }
                Action::SetHideHidden(hide) => {
                    self.settings.hide_hidden = hide;
                    self.settings_dirty = true;
                    self.submit(true);
                }
                Action::SetZoom(zoom) => ctx.set_zoom_factor(zoom.clamp(0.6, 2.5)),
                Action::OpenData => {
                    self.run_shell(ShellAction::Open, self.data_dir.clone());
                }
                Action::Export => self.start_export(),
                Action::SetOverlay(o) => {
                    self.overlay = o;
                    if o == Overlay::None {
                        self.focus_query = true;
                    }
                }
                Action::ToggleContent => {
                    self.content_mode = !self.content_mode;
                    self.list_scroll_reset = true;
                    self.focus_query = true;
                    self.submit(false);
                }
                Action::ToggleStrict => {
                    self.strict = !self.strict;
                    self.list_scroll_reset = true;
                    self.focus_query = true;
                    self.submit(false);
                }
                Action::TogglePreview => {
                    self.settings.show_preview = !self.settings.show_preview;
                    self.settings_dirty = true;
                    self.focus_query = true;
                }
                Action::CancelContent => {
                    self.engine.cancel_search();
                    self.results.content_done = true;
                    if let Some(stats) = &self.results.content {
                        stats.done.store(true, Ordering::Relaxed);
                    }
                }
                Action::Space(action) => self.apply_space(ctx, action),
                Action::OpenConfirmed => {
                    if let Some(c) = self.confirm.take() {
                        if c.remember && !c.deceptive && !c.ext.is_empty() && !self.settings.trusted_exts.contains(&c.ext) {
                            self.settings.trusted_exts.push(c.ext);
                            self.settings_dirty = true;
                        }
                        self.run_shell(ShellAction::OpenAnyway, c.path);
                        self.focus_query = true;
                    }
                }
            }
        }
    }

    fn query_without_filters(&self) -> String {
        QUICK_FILTERS.iter().fold(self.query.clone(), |q, filter| filter.removed_from(&q))
    }

    fn pick_folder(&self, wrap: fn(Option<PathBuf>) -> UiMsg) {
        let tx = self.msg_tx.clone();
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("dialogue".into()).spawn(move || {
            let picked = rfd::FileDialog::new().set_title(t!("Choisir un dossier", "Choose a folder")).pick_folder();
            let _ = tx.send(wrap(picked));
            wake();
        });
    }

    fn start_export(&mut self) {
        if self.results.is_home || self.results.hits.is_empty() {
            let text = t!("Aucun résultat à exporter. Lancez d'abord une recherche.", "There is nothing to export. Search for something first.");
            self.notify(text, true);
            return;
        }
        let tx = self.msg_tx.clone();
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("dialogue".into()).spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title(t!("Exporter les résultats", "Export the results"))
                .set_file_name(t!("resultats-deep-search.csv", "deep-search-results.csv"))
                .add_filter(t!("Tableur (CSV, s'ouvre dans Excel)", "Spreadsheet (CSV, opens in Excel)"), &["csv"])
                .add_filter(t!("Liste de chemins (TXT)", "List of paths (TXT)"), &["txt"])
                .save_file();
            let _ = tx.send(UiMsg::ExportTo(picked));
            wake();
        });
    }

    fn persist_enabled_roots(&mut self) {
        let list: Vec<PathBuf> =
            self.engine.roots().into_iter().filter(|r| r.enabled).map(|r| r.spec.path).collect();
        self.settings.enabled_roots = Some(list);
        self.settings_dirty = true;
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.toast(tf!("Réglages non enregistrés : {e}", "The settings were not saved: {e}"), true);
        }
        self.settings_dirty = false;
    }

    fn move_selection(&mut self, delta: i32) {
        if self.slots.is_empty() {
            return;
        }
        let last = self.slots.len() as i32 - 1;
        let start = match self.selected {
            Some(s) => s as i32,
            None if delta > 0 => -1,
            None => last + 1,
        };
        let mut next = start.saturating_add(delta).clamp(0, last);
        let step = if delta >= 0 { 1 } else { -1 };
        while (0..=last).contains(&next) && matches!(self.slots[next as usize], Slot::Header(_)) {
            next += step;
        }
        if !(0..=last).contains(&next) {
            // Une en-tête en bout de liste : chercher dans l'autre sens.
            next = start.saturating_add(delta).clamp(0, last);
            while (0..=last).contains(&next) && matches!(self.slots[next as usize], Slot::Header(_)) {
                next -= step;
            }
        }
        if (0..=last).contains(&next) {
            self.selected = Some(next as usize);
            self.moved_by_hand = true;
            self.scroll_to_selection = true;
            self.schedule_preview();
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Un menu ouvert a ses propres touches : flèches, Entrée et Échap lui reviennent.
        if self.overlay != Overlay::None || self.confirm.is_some() || !self.asks.is_empty() || egui::Popup::is_any_open(ctx) {
            return;
        }
        if self.space.open {
            self.handle_space_keys(ctx);
            return;
        }
        let page = self.page_rows();
        let focused = ctx.memory(|m| m.focused());
        let mut moved = 0i32;
        let mut open = false;
        let mut reveal = false;
        let mut copy = false;
        let mut escape = false;
        let mut typing = false;
        ctx.input_mut(|i| {
            typing = i.events.iter().any(|e| match e {
                // Une espace presse le bouton qui a le focus.
                Event::Text(text) => !text.trim().is_empty(),
                Event::Paste(_) => true,
                Event::Key { key: Key::Backspace, pressed, .. } => *pressed,
                _ => false,
            });
            if i.consume_key(Modifiers::COMMAND, Key::Home) {
                moved = -i32::MAX / 2;
            }
            if i.consume_key(Modifiers::COMMAND, Key::End) {
                moved = i32::MAX / 2;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                moved += 1;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                moved -= 1;
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown) {
                moved += page;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) {
                moved -= page;
            }
            // Sur un bouton atteint avec Tab, Entrée doit presser ce bouton.
            if focused.is_none_or(|f| f == query_id()) {
                reveal = i.consume_key(Modifiers::COMMAND, Key::Enter);
                open = i.consume_key(Modifiers::NONE, Key::Enter);
            }
            copy = i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::C);
            escape = i.consume_key(Modifiers::NONE, Key::Escape);
            // Avant Ctrl+F : egui y reconnaîtrait aussi Ctrl+Maj+F.
            if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::F) {
                self.actions.push(Action::ToggleContent);
            }
            if i.consume_key(Modifiers::COMMAND, Key::L)
                || i.consume_key(Modifiers::COMMAND, Key::F)
                || i.consume_key(Modifiers::COMMAND, Key::K)
                || i.consume_key(Modifiers::NONE, Key::F3)
            {
                self.focus_query = true;
                self.select_query = true;
            }
            if i.consume_key(Modifiers::COMMAND, Key::P) {
                self.actions.push(Action::TogglePreview);
            }
            if i.consume_key(Modifiers::COMMAND, Key::E) {
                self.actions.push(Action::Export);
            }
            if i.consume_key(Modifiers::COMMAND, Key::D) {
                self.actions.push(Action::Space(SpaceAction::Toggle));
            }
            if i.consume_key(Modifiers::NONE, Key::F1) {
                self.actions.push(Action::SetOverlay(Overlay::Help));
            }
        });
        // Taper écrit toujours dans la recherche, où que soit passé le focus.
        if typing && focused != Some(query_id()) {
            ctx.memory_mut(|m| m.request_focus(query_id()));
        }
        if moved != 0 {
            self.move_selection(moved);
        }
        if open || reveal {
            self.held_enter = Some((Instant::now(), reveal));
            if let Some(at) = &mut self.submit_at {
                // Entrée dit que la phrase est finie : inutile d'attendre la suite.
                *at = Instant::now();
            }
        }
        // Les résultats affichés répondent-ils à ce qui est écrit ? Sinon, Entrée patiente :
        // ouvrir le premier résultat de la recherche précédente serait une surprise.
        let answered = !typing
            && self.query == self.query_seen
            && self.submit_at.is_none()
            && (self.refreshing || !self.waiting);
        if let Some((at, reveal)) = self.held_enter.filter(|_| answered) {
            self.held_enter = None;
            if let Some(s) = self.selected.filter(|_| at.elapsed() < ENTER_PATIENCE) {
                self.actions.push(if reveal { Action::ShellOn(s, ShellAction::Reveal) } else { Action::Open(s) });
            }
        }
        if let Some(s) = self.selected.filter(|_| copy) {
            self.actions.push(Action::Copy(s, CopyWhat::Path));
        }
        if escape {
            if self.content_running() {
                self.actions.push(Action::CancelContent);
            } else if !self.query.is_empty() {
                self.actions.push(Action::SetQuery(String::new()));
            }
        }
    }

    fn content_running(&self) -> bool {
        self.results.content.as_ref().is_some_and(|c| !c.done.load(Ordering::Relaxed)) && !self.results.content_done
    }

    // -----------------------------------------------------------------------
    // Dessin
    // -----------------------------------------------------------------------

    fn sync_theme(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let pal = palette_for(self.settings.theme, ctx.system_theme());
        if self.applied_pal != Some(pal) {
            self.pal = pal;
            theme::apply(ctx, &pal, self.animate);
            self.applied_pal = Some(pal);
            self.rows.clear();
            self.preview_for = None;
            self.schedule_preview();
        }
        if self.title_bar_done != Some(pal.dark) {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = frame.window_handle() {
                if let RawWindowHandle::Win32(h) = handle.as_raw() {
                    platform::style_title_bar(h.hwnd.get(), pal.dark, pal.bg.to_array(), pal.text.to_array());
                }
            }
            self.title_bar_done = Some(pal.dark);
        }
    }

    /// « il y a 5 min » ne le reste pas : les dates affichées avancent chaque minute.
    fn keep_dates_fresh(&mut self, ctx: &egui::Context) {
        let now = unix_now();
        if now / 60 != self.rows_minute {
            self.rows_minute = now / 60;
            for row in self.rows.values_mut() {
                row.date = format::relative_date(row.mtime, now, self.offset);
            }
        }
        if ctx.input(|i| i.viewport().focused).unwrap_or(true) {
            ctx.request_repaint_after(Duration::from_secs(60 - now % 60));
        }
    }

    fn search_panels(&mut self, ui: &mut Ui) {
        let pal = self.pal;
        let window = ui.ctx().content_rect().width();
        // Le volet garde sa place même sans sélection : une liste qui s'élargit ou se resserre
        // au premier clic ferait rater le second.
        if self.settings.show_preview && window >= MIN_WIDTH_FOR_DETAIL {
            let widest = (window - MIN_LIST_WIDTH).clamp(MIN_DETAIL_WIDTH, 900.0);
            let panel = egui::Panel::right("detail")
                .frame(Frame::new().fill(pal.panel).inner_margin(Margin { left: 22, right: 20, top: 18, bottom: 10 }))
                .resizable(true)
                .show_separator_line(false)
                .size_range(MIN_DETAIL_WIDTH..=widest)
                .default_size(self.settings.preview_width)
                .show(ui, |ui| self.detail_panel(ui));
            let width = panel.response.rect.width();
            if (width - self.settings.preview_width).abs() > 1.0 {
                self.settings.preview_width = width;
                self.settings_dirty = true;
            }
        }
        egui::CentralPanel::no_frame()
            .frame(Frame::new().fill(pal.bg))
            .show(ui, |ui| self.results_panel(ui));
    }

    fn render(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_theme(&ctx, frame);
        // Une police vient d'arriver : remettre en page ce qui avait été mesuré sans elle.
        if std::mem::take(&mut self.relayout) {
            for row in self.rows.values_mut() {
                row.text = None;
            }
        }
        self.relayout |= self.lazy_fonts.ensure(&ctx, &self.query);
        self.keep_dates_fresh(&ctx);
        self.handle_keys(&ctx);

        let version = self.engine.version();
        if self.roots_at.elapsed() >= ROOTS_REFRESH || version != self.roots_version {
            self.roots = self.engine.roots();
            self.roots_at = Instant::now();
            self.roots_version = version;
        }

        // Le texte a changé : relancer la recherche.
        if self.query != self.query_seen {
            self.query_seen = self.query.clone();
            self.list_scroll_reset = true;
            if self.space.open {
                self.close_space();
            }
            if self.content_mode && !self.query.trim().is_empty() {
                self.submit_at = Some(Instant::now() + CONTENT_DEBOUNCE);
                self.engine.cancel_search();
            } else {
                self.submit(false);
            }
        }
        if let Some(at) = self.submit_at {
            if Instant::now() >= at {
                self.submit(false);
            } else {
                ctx.request_repaint_after(at - Instant::now());
            }
        }

        // L'index a évolué : actualiser les résultats sans déranger la lecture.
        // Fenêtre au second plan : rien à recalculer avant son retour, sauf une liste vide. Elle
        // peut rester visible, et dirait à tort que rien ne correspond.
        let content_running = self.content_running();
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        self.keep_space_fresh(&ctx);
        if (focused || self.results.hits.is_empty())
            && !self.space.open
            && !self.waiting
            && !content_running
            && self.results.content.is_none()
            && self.engine.version() != self.results_version
        {
            let since = self.last_refresh.elapsed();
            if self.is_busy_with_list() {
                ctx.request_repaint_after(CLICK_SETTLE);
            } else if since >= REFRESH_MIN_GAP {
                self.submit(true);
            } else {
                ctx.request_repaint_after(REFRESH_MIN_GAP - since);
            }
        }
        if let Some(due) = self.preview_due {
            if Instant::now() >= due {
                self.start_preview();
            } else {
                ctx.request_repaint_after(due - Instant::now());
            }
        }
        let scanning = self.roots.iter().any(|r| matches!(r.phase, RootPhase::Scanning { .. } | RootPhase::Loading | RootPhase::CatchingUp));
        if scanning || content_running || self.waiting {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.toasts.retain(|t| t.until > Instant::now());
        if let Some(t) = self.toasts.iter().map(|t| t.until).min() {
            ctx.request_repaint_after(t.saturating_duration_since(Instant::now()));
        }

        let pal = self.pal;
        let left = PAGE_LEFT as i8;
        egui::Panel::top("recherche")
            .frame(Frame::new().fill(pal.bg).inner_margin(Margin { left, right: 18, top: 14, bottom: 6 }))
            .show_separator_line(false)
            .show(ui, |ui| self.search_panel(ui));
        egui::Panel::bottom("etat")
            .frame(Frame::new().fill(pal.bg).inner_margin(Margin { left: left - 7, right: 18, top: 4, bottom: 4 }))
            .show_separator_line(false)
            .exact_size(38.0)
            .show(ui, |ui| self.status_bar(ui));
        if self.space.open {
            self.space_panels(ui);
        } else {
            self.search_panels(ui);
        }

        self.confirm_modal(&ctx);
        self.removal_modal(&ctx);
        self.settings_modal(&ctx);
        self.help_modal(&ctx);
        self.paint_toasts(&ctx);
        self.apply_actions(&ctx);

        let zoom = ctx.zoom_factor();
        if (zoom - self.settings.zoom).abs() > 0.001 {
            self.settings.zoom = zoom;
            self.settings_dirty = true;
        }
        // Mesurée hors plein écran, et au zoom près : c'est elle qu'on retrouvera.
        ctx.input(|i| {
            let view = i.viewport();
            self.settings.maximized = view.maximized.unwrap_or(false);
            if let Some(rect) = view.inner_rect.filter(|_| !self.settings.maximized && view.minimized != Some(true)) {
                if rect.width() > 0.0 && rect.height() > 0.0 {
                    self.settings.window = [rect.width() * zoom, rect.height() * zoom];
                }
            }
        });
        if self.settings_dirty && ctx.input(|i| i.pointer.any_released() || i.events.is_empty()) {
            self.save_settings();
        }
    }
}

fn palette_for(choice: ThemeChoice, system: Option<egui::Theme>) -> Palette {
    match choice {
        ThemeChoice::Dark => NIGHT,
        ThemeChoice::Light => DAY,
        ThemeChoice::System => match system {
            Some(egui::Theme::Light) => DAY,
            _ => NIGHT,
        },
    }
}

/// Extension qui décide du programme lancé : tout ce qui suit le dernier point, même quand le nom
/// commence par lui. Pour Windows, « .bat » est un script.
fn extension_opened(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.rsplit_once('.').map_or_else(String::new, |(_, ext)| crate::engine::text::fold(ext))
}

/// Emplacement lisible d'un dossier : « Bureau › projets » plutôt que
/// `C:\Users\moi\Desktop\projets`. `whole` a la forme de l'index. Le chemin exact reste dans le volet de détail.
fn place_of(whole: &str, known: &[KnownFolder]) -> String {
    let dir = whole.trim_end_matches('\\');
    let folded = crate::engine::text::fold(dir);
    // Le plus précis l'emporte : OneDrive peut contenir le Bureau.
    let home = known.iter().filter(|k| path_starts_with(&folded, &k.path)).max_by_key(|k| k.path.len());
    let skipped = home.map_or(0, |k| k.path.trim_end_matches('\\').split('\\').count());
    let (share, rest) = if dir.starts_with("\\\\") { ("\\\\", &dir[2..]) } else { ("", dir) };
    let steps = rest.split('\\').skip(skipped);
    // Sous Linux, un chemin part de la racine, qui n'a pas de nom à elle.
    let from_root = home.is_none() && share.is_empty() && (rest.starts_with('\\') || whole == "\\");
    let steps = steps.skip(from_root as usize);
    let named = home.map(|k| k.label.text()).or(from_root.then_some("/"));
    format!("{share}{}", named.into_iter().chain(steps).collect::<Vec<_>>().join(format::STEP))
}

fn path_starts_with(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('\\');
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

fn clean_preview_char(c: char) -> char {
    match c {
        '\n' => '\n',
        '\t' => ' ',
        '\r' => ' ',
        c if crate::engine::text::is_deceptive_char(c) => '\u{FFFD}',
        c => c,
    }
}

trait FontIdExt {
    fn into_text(self, text: impl Into<String>) -> egui::RichText;
}

impl FontIdExt for egui::FontId {
    fn into_text(self, text: impl Into<String>) -> egui::RichText {
        egui::RichText::new(text).font(self)
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.pal.bg.to_normalized_gamma_f32()
    }

    // Ici et non dans `ui` : eframe n'appelle plus `ui` quand la fenêtre est masquée, or une
    // ouverture réussie doit être retenue même si le programme ouvert la recouvre.
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        // Une erreur de dessin ne doit jamais emporter l'application.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.render(ui, frame)));
        if outcome.is_err() {
            self.panics += 1;
            self.rows.clear();
            self.actions.clear();
            let text = t!(
                "Un incident d'affichage a été évité. Le détail se trouve dans le journal.",
                "A display problem was contained. The details are in the log."
            );
            self.notify(text, true);
            if self.panics > 8 {
                std::process::exit(3);
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Le moteur, lui, termine après la disparition de la fenêtre : voir `ui::run`.
        let _ = self.settings.save(&self.settings_path);
        self.engine.cancel_search();
        self.finish_removals();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_can_run_escapes_the_question() {
        for name in [".bat", ".lnk", ".hta", "a.PDF.exe", "x.SettingContent-ms", "photo.jpg.Desktop"] {
            assert!(lexicon::is_risky_to_open(&extension_opened(Path::new(name))), "{name}");
        }
        for name in ["exe", "notes.txt", "bat.pdf", ".gitignore"] {
            assert!(!lexicon::is_risky_to_open(&extension_opened(Path::new(name))), "{name}");
        }
    }

    #[test]
    fn places_read_like_a_person_would_say_them() {
        let known = [
            KnownFolder { names: &[], label: Both("Bureau", "Desktop"), path: "c:\\users\\elodie\\desktop".to_owned() },
            KnownFolder { names: &[], label: Both("OneDrive", "OneDrive"), path: "c:\\users\\elodie\\onedrive".to_owned() },
            KnownFolder { names: &[], label: Both("Documents", "Documents"), path: "c:\\users\\elodie\\onedrive\\documents".to_owned() },
        ];
        for (dir, place) in [
            ("C:\\Users\\Élodie\\Desktop", "Bureau"),
            ("C:\\Users\\Élodie\\Desktop\\Été 2024\\photos", "Bureau › Été 2024 › photos"),
            ("C:\\Users\\Élodie\\DesktopVieux", "C: › Users › Élodie › DesktopVieux"),
            ("C:\\Users\\Élodie\\OneDrive\\Documents\\a", "Documents › a"),
            ("C:\\Users\\Élodie\\OneDrive\\b", "OneDrive › b"),
            ("D:\\", "D:"),
            ("\\\\serveur\\partage\\x", "\\\\serveur › partage › x"),
            ("\\usr\\share", "/ › usr › share"),
            ("\\", "/"),
            ("", ""),
        ] {
            assert_eq!(place_of(dir, &known), place);
        }
    }
}
