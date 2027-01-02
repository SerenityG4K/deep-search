//! Service du moteur : possède l'index, coordonne les fils de travail et expose
//! une interface non bloquante. L'interface graphique n'attend jamais le disque.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::{Condvar, Mutex, RwLock};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::cache::{self, Position, Provenance};
use super::catchup::{self, Changes, FolderMap, Scope, Update};
use super::content::{self, ContentJob, ContentStats, Snippet, TextMatcher};
use super::dict::TokenDict;
use super::export::{self, ExportFormat};
use super::index::{Segment, hash_bytes};
use super::learn::{Learned, LearnedItem};
use super::lexicon::{self, Kind};
use super::query::{KnownFolder, ParseContext, parse};
use super::search::{self, Compiled, Hit, SearchOptions, SearchOutcome, Snapshot, is_remote};
use super::text::{fold, path_within};
use super::walker::{self, Trouble, WalkConfig, WalkStats};
use super::watch::{MAX_PENDING_CHANGES, Pending, Watch};
use crate::lang::Both;
use crate::platform::{self, DriveKind};
use crate::{t, tf};

const PUBLISH_EVERY: Duration = Duration::from_millis(350);
const LIVE_TICK: Duration = Duration::from_secs(1);
/// Sur une machine très active, les mises à jour d'une racine restent espacées d'autant.
const LIVE_MIN_GAP: Duration = Duration::from_secs(3);
const MAX_CONTENT_CANDIDATES: usize = 400_000;
const EXPORT_LIMIT: usize = 5_000_000;
/// Fils d'une mise à jour de fond, qui doit laisser respirer le reste de la machine.
const REFRESH_THREADS: usize = 8;
const REMOTE_WALK_THREADS: usize = 4;
const LIVE_THREADS: usize = 4;
/// Quantité de journal, en octets, au-delà de laquelle réenregistrer l'index : en relire
/// moins au prochain lancement ne se remarque pas, et l'index pèse plus de cent mégaoctets.
const SAVE_AFTER: i64 = 4 << 20;
const DAY: u64 = 86_400;
/// Même avec un journal, tout relire de temps en temps rattrape ce qu'il ne dit pas,
/// par exemple un disque modifié depuis un autre système.
const FULL_WALK_EVERY: u64 = 7 * DAY;

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
    Drive(DriveKind),
    Folder,
}

#[derive(Clone, Debug)]
pub struct RootSpec {
    pub path: PathBuf,
    /// Nom du volume ou du dossier. Pour l'afficher : `label()`.
    pub name: String,
    pub kind: RootKind,
    pub cloud: bool,
    pub ready: bool,
}

impl RootSpec {
    /// Comment l'emplacement se présente : « C: Données », « Z: réseau », « / système ».
    pub fn label(&self) -> String {
        if self.kind == RootKind::Folder {
            return self.name.clone();
        }
        let root = self.path.to_string_lossy();
        let letter = root.trim_end_matches('\\');
        if self.kind == RootKind::Drive(DriveKind::Network) {
            tf!("{letter} réseau", "{letter} (network)")
        } else if letter == "/" {
            t!("/ système", "/ (system)").to_owned()
        } else {
            format!("{letter} {}", self.name).trim_end().to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RootPhase {
    /// Pas encore demandé, ou désactivé.
    Idle,
    /// Relecture de l'index enregistré.
    Loading,
    /// Lecture de ce qui a changé depuis l'enregistrement : quelques secondes au plus.
    CatchingUp,
    /// Parcours en cours. `refreshing` : un index plus ancien reste utilisable pendant ce temps.
    Scanning { refreshing: bool },
    Ready,
}

/// État d'une racine, pour l'affichage.
#[derive(Clone, Debug)]
pub struct RootView {
    pub spec: RootSpec,
    pub enabled: bool,
    /// Racine incluse dans une autre : ses fichiers sont déjà couverts.
    pub covered: bool,
    pub phase: RootPhase,
    pub entries: u64,
    pub scanned: u64,
    pub denied: u64,
    pub denied_samples: Vec<Trouble>,
    pub live: bool,
    pub saved_at: u64,
    /// Faux tant que la place occupée n'est qu'estimée, d'après un index d'une version passée.
    pub measured: bool,
}

/// Changements signalés et pas encore appliqués. Le booléen indique un changement de
/// structure (création, suppression, renommage), qui impose de relire un dossier.

struct RootSlot {
    spec: RootSpec,
    enabled: bool,
    phase: RootPhase,
    segments: Vec<Arc<Segment>>,
    /// Table des dossiers de `segments` ; `None` quand elle est à reconstruire.
    folders: Option<FolderMap>,
    provenance: Provenance,
    /// Tenu par quiconque modifie cet index : un seul à la fois.
    turn: Arc<Mutex<()>>,
    stats: Arc<WalkStats>,
    cancel: Arc<AtomicBool>,
    watcher: Option<Watch>,
    /// Prêtée au fil qui l'étend à d'autres dossiers : elle continue de surveiller.
    extending: bool,
    pending: Pending,
    needs_rescan: Arc<AtomicBool>,
    walking: bool,
    last_live: Option<Instant>,
    /// Incrémenté quand un parcours remplace l'index : les positions d'avant ne valent plus.
    generation: u64,
    /// Changements vus pendant un parcours, qu'il a pu manquer : à rejouer après lui.
    replay: FxHashMap<PathBuf, bool>,
}

impl RootSlot {
    fn new(spec: RootSpec, enabled: bool) -> RootSlot {
        RootSlot {
            spec,
            enabled,
            phase: RootPhase::Idle,
            segments: Vec::new(),
            folders: None,
            provenance: Provenance::default(),
            turn: Arc::new(Mutex::new(())),
            stats: Arc::new(WalkStats::default()),
            cancel: Arc::new(AtomicBool::new(false)),
            watcher: None,
            extending: false,
            pending: Arc::new(Mutex::new(FxHashMap::default())),
            needs_rescan: Arc::new(AtomicBool::new(false)),
            walking: false,
            last_live: None,
            generation: 0,
            replay: FxHashMap::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub id: u64,
    pub text: String,
    pub opts: SearchOptions,
    /// Chercher tous les mots dans le texte des fichiers plutôt que dans leur nom.
    pub content_mode: bool,
}

pub struct Results {
    pub id: u64,
    pub outcome: SearchOutcome,
    pub snapshot: Arc<Snapshot>,
    pub content: Option<Arc<ContentStats>>,
}

pub enum EngineEvent {
    Results(Box<Results>),
    ContentHit { id: u64, hit: Hit, snippet: Snippet },
    ContentDone { id: u64 },
    Failed { id: u64, message: String },
    ExportDone(Result<(u64, PathBuf), String>),
}

pub struct EngineConfig {
    pub data_dir: PathBuf,
    /// Racines activées ; `None` applique le choix par défaut (disques internes).
    pub enabled: Option<Vec<PathBuf>>,
    pub folders: Vec<PathBuf>,
    pub excluded: Vec<String>,
    /// Exécutable capable d'extraire le texte d'un PDF ; `None` pour ignorer les PDF.
    pub pdf_worker: Option<PathBuf>,
    /// Désactive les parcours automatiques : pour les tests.
    pub autostart: bool,
}

struct Shared {
    data_dir: PathBuf,
    pdf_worker: Option<PathBuf>,
    roots: Mutex<Vec<RootSlot>>,
    snapshot: RwLock<Arc<Snapshot>>,
    version: AtomicU64,
    dict: RwLock<Arc<TokenDict>>,
    dict_dirty: Mutex<Option<Instant>>,
    /// Change sous le verrou de `dict_dirty` : une demande est en attente, ou en cours, ou finie.
    dict_building: AtomicBool,
    /// Racines annoncées prêtes dont l'index n'est pas encore publié : voir `Settling`.
    settling: AtomicUsize,
    dict_signal: Condvar,
    /// Des changements en direct attendent d'enrichir le vocabulaire, sans urgence.
    dict_live_stale: AtomicBool,
    learned: RwLock<Arc<Learned>>,
    /// Dossiers ignorés, repliés ; et tels que choisis, pour pouvoir les relire.
    excluded: RwLock<Vec<String>>,
    excluded_paths: Mutex<Vec<String>>,
    known_folders: Vec<KnownFolder>,
    latest_search: AtomicU64,
    /// Fenêtre fermée : plus rien à afficher, il reste à terminer et à enregistrer.
    closing: AtomicBool,
    shutdown: AtomicBool,
    saving: AtomicU64,
    roots_ready: AtomicBool,
    learn_save: Mutex<()>,
    wake: Arc<dyn Fn() + Send + Sync>,
    events: Sender<EngineEvent>,
    content_pool: OnceLock<rayon::ThreadPool>,
    dict_pool: OnceLock<rayon::ThreadPool>,
}

impl Shared {
    /// Créé au premier besoin : une recherche par nom n'a pas à payer ces fils.
    fn content_pool(&self) -> &rayon::ThreadPool {
        self.content_pool.get_or_init(|| {
            let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
            rayon::ThreadPoolBuilder::new()
                .num_threads((cores / 2).max(2))
                .thread_name(|i| format!("contenu-{i}"))
                .start_handler(|_| platform::lower_thread_priority(false))
                .build()
                .expect("création du pool de lecture")
        })
    }

    fn dict_pool(&self) -> &rayon::ThreadPool {
        self.dict_pool.get_or_init(|| {
            let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
            rayon::ThreadPoolBuilder::new()
                .num_threads((cores / 3).clamp(2, 6))
                .thread_name(|i| format!("vocabulaire-{i}"))
                .start_handler(|_| platform::lower_thread_priority(true))
                .build()
                .expect("création du pool de vocabulaire")
        })
    }
}

pub struct Engine {
    shared: Arc<Shared>,
    requests: Sender<SearchRequest>,
    events: Receiver<EngineEvent>,
}

fn known_folders() -> Vec<KnownFolder> {
    let mut out = Vec::new();
    for (key, path) in platform::user_folders() {
        let (names, label): (&'static [&'static str], Both) = match key {
            "desktop" => (&["bureau", "desktop"], Both("Bureau", "Desktop")),
            "documents" => (&["documents", "document"], Both("Documents", "Documents")),
            "downloads" => (&["telechargements", "telechargement", "downloads", "download"], Both("Téléchargements", "Downloads")),
            "pictures" => (&["images", "photos", "pictures"], Both("Images", "Pictures")),
            "music" => (&["musique", "music"], Both("Musique", "Music")),
            "videos" => (&["videos", "video"], Both("Vidéos", "Videos")),
            "onedrive" => (&["onedrive"], Both("OneDrive", "OneDrive")),
            _ => continue,
        };
        out.push(KnownFolder { names, label, path: fold(&platform::index_text(&path)) });
    }
    out
}

/// Un chemin écrit avec des `/` désigne le même dossier, mais Windows le refuse sous sa
/// forme longue, celle que lit le parcours.
fn with_own_separators(path: &Path) -> PathBuf {
    platform::native_path(&platform::index_wide(path))
}

/// Forme de comparaison d'un dossier : repliée, sans barre finale.
fn folded_folder(path: &str) -> String {
    fold(&path.replace('/', "\\")).trim_end_matches('\\').to_owned()
}

fn folded_folders(paths: &[String]) -> Vec<String> {
    paths.iter().map(|x| folded_folder(x)).collect()
}

/// Empreinte des dossiers ignorés : un index fait avec d'autres ne vaut plus.
fn exclusions_id(folded: &[String]) -> u64 {
    let mut sorted: Vec<&str> = folded.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    hash_bytes(sorted.join("\n").as_bytes())
}

fn is_under(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('\\');
    path.len() > root.len() && path.starts_with(root) && path.as_bytes()[root.len()] == b'\\'
}

fn normalized_root(p: &Path) -> String {
    folded_folder(&platform::index_text(p))
}

impl Engine {
    pub fn start(cfg: EngineConfig, wake: Arc<dyn Fn() + Send + Sync>) -> Engine {
        let (ev_tx, ev_rx) = unbounded();
        let (req_tx, req_rx) = unbounded();
        let learned = Learned::load(&cfg.data_dir.join("learning.json"));
        remove_stale_temporaries(&cfg.data_dir);
        let shared = Arc::new(Shared {
            data_dir: cfg.data_dir,
            pdf_worker: cfg.pdf_worker,
            roots: Mutex::new(Vec::new()),
            snapshot: RwLock::new(Arc::new(Snapshot::empty())),
            version: AtomicU64::new(0),
            dict: RwLock::new(Arc::new(TokenDict::default())),
            dict_dirty: Mutex::new(None),
            dict_building: AtomicBool::new(false),
            settling: AtomicUsize::new(0),
            dict_signal: Condvar::new(),
            dict_live_stale: AtomicBool::new(false),
            learned: RwLock::new(Arc::new(learned)),
            excluded: RwLock::new(folded_folders(&cfg.excluded)),
            excluded_paths: Mutex::new(cfg.excluded),
            known_folders: known_folders(),
            latest_search: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            saving: AtomicU64::new(0),
            roots_ready: AtomicBool::new(false),
            learn_save: Mutex::new(()),
            wake,
            events: ev_tx,
            content_pool: OnceLock::new(),
            dict_pool: OnceLock::new(),
        });

        {
            let s = shared.clone();
            spawn_named("recherche", move || search_loop(&s, &req_rx));
        }
        {
            let s = shared.clone();
            spawn_named("vocabulaire", move || dict_loop(&s));
        }
        {
            let s = shared.clone();
            spawn_named("direct", move || live_loop(&s));
        }

        // Un lecteur en panne peut bloquer l'interrogation : la fenêtre n'a pas à l'attendre.
        {
            let s = shared.clone();
            let (enabled, folders, autostart) = (cfg.enabled, cfg.folders, cfg.autostart);
            spawn_named("racines", move || install_roots(&s, enabled.as_deref(), &folders, autostart));
        }
        Engine { shared, requests: req_tx, events: ev_rx }
    }

    /// Vrai une fois la liste des lecteurs connue.
    pub fn roots_ready(&self) -> bool {
        self.shared.roots_ready.load(Ordering::SeqCst)
    }

    /// Reprend la liste des lecteurs : clé USB branchée depuis le lancement, lecteur ou
    /// dossier revenu, à réindexer. Le travail se fait hors de l'appelant.
    pub fn refresh_drives(&self) {
        let shared = self.shared.clone();
        spawn_named("lecteurs", move || {
            let drives = platform::list_drives();
            let folders: Vec<PathBuf> = shared
                .roots
                .lock()
                .iter()
                .filter(|s| s.spec.kind == RootKind::Folder)
                .map(|s| s.spec.path.clone())
                .collect();
            let folder_state: Vec<(PathBuf, bool)> = folders
                .into_iter()
                .map(|p| {
                    let ok = std::fs::symlink_metadata(&p).is_ok();
                    (p, ok)
                })
                .collect();
            let mut returned = Vec::new();
            {
                let mut all = shared.roots.lock();
                for slot in all.iter_mut() {
                    let ready = match slot.spec.kind {
                        RootKind::Drive(_) => {
                            drives.iter().find(|d| Path::new(&d.root) == slot.spec.path).is_some_and(|d| d.ready)
                        }
                        RootKind::Folder => {
                            folder_state.iter().find(|(p, _)| *p == slot.spec.path).is_none_or(|(_, ok)| *ok)
                        }
                    };
                    if ready && !slot.spec.ready && slot.enabled {
                        returned.push(slot.spec.path.clone());
                    }
                    slot.spec.ready = ready;
                }
                for d in &drives {
                    if !all.iter().any(|s| Path::new(&d.root) == s.spec.path) {
                        all.push(RootSlot::new(drive_spec(d), false));
                    }
                }
            }
            for path in returned {
                restart_root(&shared, &path, false);
            }
            (shared.wake)();
        });
    }

    pub fn known_folders(&self) -> &[KnownFolder] {
        &self.shared.known_folders
    }

    pub fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.shared.snapshot.read().clone()
    }

    /// Le vocabulaire correspond-il à l'index ? Il peut rester vide pour de bon : un dossier
    /// temporaire ou système n'en fournit pas, ni des noms sans aucun mot.
    pub fn vocabulary_ready(&self) -> bool {
        // Les racines d'abord : chacune demande son vocabulaire avant d'en avoir fini.
        if self.shared.settling.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let waiting = self.shared.dict_dirty.lock();
        waiting.is_none() && !self.shared.dict_building.load(Ordering::SeqCst)
    }

    pub fn roots(&self) -> Vec<RootView> {
        let all = self.shared.roots.lock();
        let enabled_paths: Vec<String> =
            all.iter().filter(|s| s.enabled).map(|s| normalized_root(&s.spec.path)).collect();
        all.iter()
            .map(|s| {
                let norm = normalized_root(&s.spec.path);
                RootView {
                    spec: s.spec.clone(),
                    enabled: s.enabled,
                    covered: enabled_paths.iter().any(|p| is_under(&norm, p)),
                    phase: s.phase.clone(),
                    entries: s.segments.iter().map(|g| g.live_count() as u64).sum(),
                    scanned: s.stats.entries.load(Ordering::Relaxed),
                    denied: s.stats.denied.load(Ordering::Relaxed).max(s.provenance.denied),
                    denied_samples: s.stats.errors.lock().clone(),
                    live: s.watcher.is_some() || s.extending,
                    saved_at: s.provenance.saved_at,
                    measured: s.provenance.walked_at != 0 || s.phase == RootPhase::Scanning { refreshing: false },
                }
            })
            .collect()
    }

    /// Active ou désactive une racine. La désactiver libère sa mémoire, pas son cache.
    pub fn set_root_enabled(&self, path: &Path, enabled: bool) {
        let target = normalized_root(path);
        let mut start = None;
        {
            let mut all = self.shared.roots.lock();
            if let Some((i, slot)) = all.iter_mut().enumerate().find(|(_, s)| normalized_root(&s.spec.path) == target)
            {
                if slot.enabled == enabled {
                    return;
                }
                slot.enabled = enabled;
                if enabled {
                    start = Some(i);
                } else {
                    stop_slot(slot);
                }
            }
        }
        match start {
            Some(i) => start_indexer(&self.shared, i, false),
            None => {
                publish(&self.shared);
                mark_dict_dirty(&self.shared);
            }
        }
    }

    /// Ajoute un dossier à indexer. Refuse s'il est déjà couvert par une racine active.
    pub fn add_folder(&self, path: PathBuf) -> Result<(), String> {
        let target = normalized_root(&path);
        let mut all = self.shared.roots.lock();
        if all.iter().any(|s| normalized_root(&s.spec.path) == target) {
            return Err(t!("Ce dossier est déjà dans la liste.", "This folder is already in the list.").to_owned());
        }
        if let Some(parent) =
            all.iter().find(|s| s.enabled && is_under(&target, &normalized_root(&s.spec.path)))
        {
            return Err(tf!("Ce dossier est déjà couvert par {}.", "This folder is already covered by {}.", parent.spec.label()));
        }
        all.push(RootSlot::new(folder_spec(&path), true));
        let i = all.len() - 1;
        drop(all);
        start_indexer(&self.shared, i, false);
        Ok(())
    }

    pub fn remove_folder(&self, path: &Path) {
        let target = normalized_root(path);
        let mut all = self.shared.roots.lock();
        if let Some(i) = all.iter().position(|s| {
            s.spec.kind == RootKind::Folder && normalized_root(&s.spec.path) == target
        }) {
            let mut slot = all.remove(i);
            stop_slot(&mut slot);
            let _ = std::fs::remove_file(cache::cache_path(&self.shared.data_dir, &slot.spec.path));
        }
        drop(all);
        publish(&self.shared);
        mark_dict_dirty(&self.shared);
    }

    /// Relance un parcours complet. L'index actuel reste utilisable pendant ce temps.
    pub fn rescan(&self, path: &Path) {
        let target = normalized_root(path);
        let idx = self.shared.roots.lock().iter().position(|s| normalized_root(&s.spec.path) == target);
        if let Some(i) = idx {
            start_indexer(&self.shared, i, true);
        }
    }

    /// Change les dossiers ignorés. L'index suit aussitôt : ce qui est ignoré en sort, ce
    /// qui ne l'est plus y revient, sans rien reparcourir d'autre.
    pub fn set_excluded(&self, excluded: &[String]) {
        *self.shared.excluded.write() = folded_folders(excluded);
        let previous = std::mem::replace(&mut *self.shared.excluded_paths.lock(), excluded.to_vec());
        let newly: Vec<String> =
            excluded.iter().filter(|x| !previous.contains(x)).map(|x| x.replace('/', "\\")).collect();
        let restored: Vec<PathBuf> =
            previous.iter().filter(|x| !excluded.contains(x)).map(|x| with_own_separators(Path::new(x))).collect();
        if newly.is_empty() && restored.is_empty() {
            return;
        }
        let shared = self.shared.clone();
        spawn_named("exclusions", move || {
            let roots: Vec<PathBuf> =
                shared.roots.lock().iter().filter(|s| s.enabled).map(|s| s.spec.path.clone()).collect();
            for root in roots {
                apply_exclusions(&shared, &root, &newly, &restored);
            }
            publish(&shared);
            mark_dict_dirty(&shared);
        });
    }

    /// Lance une recherche ; la précédente est annulée. Le résultat arrive par `poll`.
    pub fn submit(&self, req: SearchRequest) {
        self.shared.latest_search.store(req.id, Ordering::SeqCst);
        let _ = self.requests.send(req);
    }

    pub fn cancel_search(&self) {
        self.shared.latest_search.fetch_add(1 << 40, Ordering::SeqCst);
    }

    /// Événement suivant, sans attendre.
    pub fn poll(&self) -> Option<EngineEvent> {
        self.events.try_recv().ok()
    }

    /// Événement suivant, en attendant au plus `timeout`.
    pub fn wait_event(&self, timeout: Duration) -> Option<EngineEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    pub fn record_open(&self, path: &Path, query: &str) {
        {
            let mut learned = self.shared.learned.write();
            let mut next = Learned::clone(&learned);
            next.record_open(&path.to_string_lossy(), query, unix_now());
            *learned = Arc::new(next);
        }
        // Compté parmi les enregistrements : une ouverture juste avant de quitter n'est pas perdue.
        self.shared.saving.fetch_add(1, Ordering::SeqCst);
        let shared = self.shared.clone();
        spawn_named("historique", move || {
            // Un enregistrement à la fois, et toujours de l'état le plus récent.
            let _turn = shared.learn_save.lock();
            let latest = shared.learned.read().clone();
            let _ = latest.save(&shared.data_dir.join("learning.json"));
            shared.saving.fetch_sub(1, Ordering::SeqCst);
        });
    }

    pub fn recent_opens(&self, n: usize) -> Vec<LearnedItem> {
        self.shared.learned.read().recent(n)
    }

    pub fn clear_learning(&self) {
        let _turn = self.shared.learn_save.lock();
        *self.shared.learned.write() = Arc::new(Learned::default());
        let _ = std::fs::remove_file(self.shared.data_dir.join("learning.json"));
    }

    /// Supprime les index enregistrés. Ceux en mémoire restent utilisables.
    pub fn clear_cache(&self) -> u32 {
        let mut removed = 0;
        if let Ok(dir) = std::fs::read_dir(&self.shared.data_dir) {
            for f in dir.flatten() {
                let name = f.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("index-") && name.ends_with(".dsi") && std::fs::remove_file(f.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    /// Retire de l'index un élément constaté absent.
    pub fn forget_path(&self, path: &Path) {
        {
            let mut learned = self.shared.learned.write();
            let mut next = Learned::clone(&learned);
            next.forget(&path.to_string_lossy());
            *learned = Arc::new(next);
        }
        let snap = self.snapshot();
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return };
        let dir = fold(&platform::index_text(parent));
        let name = fold(&platform::index_text(Path::new(name)));
        let wanted = platform::index_text(path);
        // « été.txt » et « ete.txt » se cherchent de la même façon, mais sont deux fichiers.
        let is_it = |seg: &Segment, i: u32| {
            seg.norm_bytes(&seg.entries[i as usize]) == name.as_bytes() && platform::same_path(&platform::index_text(&seg.full_path(i)), &wanted)
        };
        snap.segments.par_iter().for_each(|seg| {
            for d in seg.dirs.iter().filter(|d| seg.dir_norm(d) == dir.as_bytes()) {
                (d.first..d.first + d.count).filter(|i| is_it(seg, *i)).for_each(|i| seg.kill(i));
            }
        });
        catchup::kill_trees(&snap.segments, &[wanted]);
        publish(&self.shared);
    }

    /// Exporte les résultats dans un fichier, en arrière-plan.
    pub fn export(&self, req: SearchRequest, listed: Option<(Arc<Snapshot>, Vec<Hit>)>, path: PathBuf, format: ExportFormat) {
        let shared = self.shared.clone();
        spawn_named("export", move || {
            let result = catch_unwind(AssertUnwindSafe(|| run_export(&shared, &req, listed, &path, format)))
                .unwrap_or_else(|_| Err(t!("L'export a échoué à cause d'une erreur interne.", "The export failed because of an internal error.").to_owned()));
            let _ = shared.events.send(EngineEvent::ExportDone(result.map(|n| (n, path))));
            (shared.wake)();
        });
    }

    /// À appeler une fois la fenêtre fermée. Termine la mise à jour en cours et enregistre
    /// ce qui a changé, pour que le prochain lancement soit à jour d'emblée. Sans cela, une
    /// suite de sessions courtes laisserait l'index vieillir indéfiniment.
    pub fn finish(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        self.shared.closing.store(true, Ordering::SeqCst);
        self.cancel_search();
        self.shared.dict_signal.notify_all();
        while self.shared.roots.lock().iter().any(|s| s.enabled && s.walking) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(40));
        }
        let late: Vec<(RootSpec, Arc<AtomicBool>)> = {
            let mut all = self.shared.roots.lock();
            all.iter_mut()
                .filter(|s| s.enabled && !s.walking && s.phase == RootPhase::Ready)
                .filter(|s| {
                    let known = s.provenance.position;
                    known.zip(catchup::position_now(&s.spec.path)).is_some_and(|(known, now)| {
                        now.journal == known.journal && now.usn - known.usn >= SAVE_AFTER
                    })
                })
                .map(|s| {
                    s.walking = true;
                    (s.spec.clone(), s.cancel.clone())
                })
                .collect()
        };
        for (spec, cancel) in late {
            if Instant::now() < deadline {
                catch_up(&self.shared, &spec, &cancel);
            }
        }
        self.shutdown();
        self.wait_for_saves(deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(5)));
    }

    pub fn shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.cancel_search();
        for slot in self.shared.roots.lock().iter() {
            slot.cancel.store(true, Ordering::SeqCst);
        }
        self.shared.dict_signal.notify_all();
    }

    /// Laisse aux enregistrements en cours le temps de se terminer avant de quitter.
    pub fn wait_for_saves(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.shared.saving.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn drive_spec(d: &platform::DriveInfo) -> RootSpec {
    RootSpec { path: PathBuf::from(&d.root), name: d.label.clone(), kind: RootKind::Drive(d.kind), cloud: d.cloud, ready: d.ready }
}

fn install_roots(shared: &Arc<Shared>, enabled: Option<&[PathBuf]>, folders: &[PathBuf], autostart: bool) {
    let mut slots = Vec::new();
    for d in platform::list_drives() {
        let path = PathBuf::from(&d.root);
        let on = match enabled {
            Some(list) => list.iter().any(|p| normalized_root(p) == normalized_root(&path)),
            None => d.kind == DriveKind::Fixed && !d.cloud,
        };
        slots.push(RootSlot::new(drive_spec(&d), on && d.ready));
    }
    for f in folders {
        let on = enabled.is_none_or(|list| list.iter().any(|p| normalized_root(p) == normalized_root(f)));
        slots.push(RootSlot::new(folder_spec(f), on));
    }
    let mut starts = Vec::new();
    {
        let mut all = shared.roots.lock();
        for slot in slots {
            if !all.iter().any(|s| s.spec.path == slot.spec.path) {
                if slot.enabled {
                    starts.push(all.len());
                }
                all.push(slot);
            }
        }
    }
    shared.roots_ready.store(true, Ordering::SeqCst);
    if autostart {
        for i in starts {
            start_indexer(shared, i, false);
        }
    }
    (shared.wake)();
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.to_owned()).stack_size(4 << 20).spawn(f);
}

fn folder_spec(path: &Path) -> RootSpec {
    let path = with_own_separators(path);
    let name = path
        .file_name()
        .map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
    let unc = path.to_string_lossy().starts_with("\\\\");
    RootSpec { path, name, kind: RootKind::Folder, cloud: unc, ready: true }
}

fn stop_slot(slot: &mut RootSlot) {
    slot.cancel.store(true, Ordering::SeqCst);
    slot.watcher = None;
    slot.extending = false;
    slot.segments = Vec::new();
    slot.folders = None;
    slot.provenance = Provenance::default();
    slot.generation += 1;
    slot.phase = RootPhase::Idle;
    slot.walking = false;
    slot.pending.lock().clear();
    slot.replay = FxHashMap::default();
}

/// Compose un nouvel instantané de l'index à partir des racines actives.
fn publish(shared: &Shared) {
    {
        let all = shared.roots.lock();
        let enabled_paths: Vec<String> =
            all.iter().filter(|s| s.enabled).map(|s| normalized_root(&s.spec.path)).collect();
        let mut segments = Vec::new();
        for slot in all.iter().filter(|s| s.enabled) {
            let norm = normalized_root(&slot.spec.path);
            if !enabled_paths.iter().any(|p| is_under(&norm, p)) {
                segments.extend(slot.segments.iter().cloned());
            }
        }
        let version = shared.version.fetch_add(1, Ordering::Relaxed) + 1;
        let dict = shared.dict.read().clone();
        // Sous le verrou : un appel plus ancien ne peut pas écraser un état plus récent.
        *shared.snapshot.write() = Arc::new(Snapshot { segments, dict, version });
    }
    (shared.wake)();
}

/// Vit entre l'annonce d'une racine prête et la publication de son index. Pendant ce temps, une
/// recherche porterait encore sur l'index d'avant.
struct Settling<'a>(&'a AtomicUsize);

impl<'a> Settling<'a> {
    fn begin(shared: &'a Shared) -> Settling<'a> {
        shared.settling.fetch_add(1, Ordering::SeqCst);
        Settling(&shared.settling)
    }
}

impl Drop for Settling<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn mark_dict_dirty(shared: &Shared) {
    *shared.dict_dirty.lock() = Some(Instant::now());
    shared.dict_signal.notify_all();
}

/// Met une racine à jour en arrière-plan. `full` impose de tout reparcourir ; sinon le
/// journal du volume suffit quand il remonte assez loin.
fn start_indexer(shared: &Arc<Shared>, index: usize, full: bool) {
    let (spec, cancel, stats, pending, rescan_flag) = {
        let mut all = shared.roots.lock();
        let Some(slot) = all.get_mut(index) else { return };
        if !slot.enabled {
            return;
        }
        slot.cancel.store(true, Ordering::SeqCst);
        slot.cancel = Arc::new(AtomicBool::new(false));
        slot.stats = Arc::new(WalkStats::default());
        slot.phase = RootPhase::Loading;
        slot.walking = true;
        // Prêtée à un fil qui vient d'être annulé, la surveillance ne reviendra pas.
        slot.extending = false;
        (slot.spec.clone(), slot.cancel.clone(), slot.stats.clone(), slot.pending.clone(), slot.needs_rescan.clone())
    };
    rescan_flag.store(false, Ordering::SeqCst);
    let s = shared.clone();
    spawn_named("indexation", move || {
        let path = spec.path.clone();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            run_indexer(&s, &spec, &cancel, &stats, &pending, &rescan_flag, full);
        }));
        if outcome.is_err() {
            stats.errors.lock().push(Trouble::Interrupted(path.clone()));
            with_slot(&s, &path, &cancel, |slot| {
                slot.walking = false;
                slot.phase = RootPhase::Ready;
            });
            (s.wake)();
        }
    });
}

/// Applique `f` si cette racine est toujours gérée par ce fil et n'a pas été annulée.
fn with_slot<R>(shared: &Shared, path: &Path, cancel: &Arc<AtomicBool>, f: impl FnOnce(&mut RootSlot) -> R) -> Option<R> {
    if cancel.load(Ordering::SeqCst) {
        return None;
    }
    let mut all = shared.roots.lock();
    let slot = all.iter_mut().find(|s| s.spec.path == path && Arc::ptr_eq(&s.cancel, cancel))?;
    Some(f(slot))
}

fn run_indexer(
    shared: &Arc<Shared>,
    spec: &RootSpec,
    cancel: &Arc<AtomicBool>,
    stats: &Arc<WalkStats>,
    pending: &Pending,
    rescan_flag: &Arc<AtomicBool>,
    full: bool,
) {
    let mut had_index = with_slot(shared, &spec.path, cancel, |slot| !slot.segments.is_empty()).unwrap_or(false);
    if !had_index {
        if let Some(cached) = cache::load(&cache::cache_path(&shared.data_dir, &spec.path), &spec.path) {
            with_slot(shared, &spec.path, cancel, |slot| {
                slot.segments = cached.segments;
                slot.folders = None;
                slot.generation += 1;
                slot.provenance = cached.provenance;
            });
            had_index = true;
            publish(shared);
            mark_dict_dirty(shared);
        }
    }
    start_watcher(shared, spec, cancel, pending, rescan_flag);
    if had_index && !full && catch_up(shared, spec, cancel) {
        return;
    }
    walk_everything(shared, spec, cancel, stats, had_index);
}

/// Index d'une racine, emprunté le temps de le comparer au disque.
struct Borrowed {
    segments: Vec<Arc<Segment>>,
    folders: FolderMap,
    generation: u64,
    provenance: Provenance,
}

/// L'appelant tient déjà le tour de cette racine.
fn borrow_index(shared: &Shared, root: &Path, cancel: &Arc<AtomicBool>) -> Option<Borrowed> {
    let (segments, folders, generation, provenance) = with_slot(shared, root, cancel, |slot| {
        (slot.segments.clone(), slot.folders.take(), slot.generation, slot.provenance)
    })?;
    // Hors du verrou : l'interface le prend à chaque image.
    let folders = folders.unwrap_or_else(|| FolderMap::build(&segments));
    Some(Borrowed { segments, folders, generation, provenance })
}

/// Applique une relecture à l'index dont elle est issue, puis le rend. Vrai s'il a changé.
fn install_update(shared: &Shared, root: &Path, cancel: &Arc<AtomicBool>, index: Borrowed, update: Update) -> bool {
    let Borrowed { segments, mut folders, mut generation, .. } = index;
    let changed = !update.is_empty();
    let current = with_slot(shared, root, cancel, |slot| {
        // Index remplacé entre-temps : ces changements seront rejoués sur le nouveau.
        if slot.generation != generation {
            return None;
        }
        update.retire(&segments);
        for seg in update.added {
            folders.add(slot.segments.len(), &seg);
            slot.segments.push(seg);
        }
        slot.folders = Some(folders);
        Some(slot.segments.clone())
    });
    let Some(current) = current.flatten() else { return false };
    if let Some(packed) = catchup::compact(&current) {
        with_slot(shared, root, cancel, |slot| {
            if slot.generation == generation {
                generation += 1;
                slot.generation = generation;
                slot.segments = packed;
                slot.folders = None;
            }
        });
    }
    changed
}

/// Met l'index à jour d'après le journal du volume. Faux s'il faut tout reparcourir :
/// pas de journal, journal trop court pour l'absence, ou index trop ancien.
fn catch_up(shared: &Arc<Shared>, spec: &RootSpec, cancel: &Arc<AtomicBool>) -> bool {
    let root = spec.path.as_path();
    let Some(turn) = with_slot(shared, root, cancel, |slot| slot.turn.clone()) else { return true };
    let _turn = turn.lock();
    let excluded = shared.excluded.read().clone();
    let Some(index) = borrow_index(shared, root, cancel) else { return true };
    with_slot(shared, root, cancel, |slot| slot.phase = RootPhase::CatchingUp);
    (shared.wake)();

    let before = index.provenance;
    let scope = Scope { root, cloud: spec.cloud, excluded: &excluded, threads: REFRESH_THREADS, cancel };
    // Une clé USB a pu être modifiée ailleurs, sans que son journal le dise.
    let trusted = !spec.cloud
        && spec.kind != RootKind::Drive(DriveKind::Removable)
        && before.exclusions == exclusions_id(&excluded);
    let from = before.position.filter(|_| trusted);
    let known = from.and_then(|from| catchup::changes_since(&scope, from).ok().map(|(ch, reached)| (from, ch, reached)));
    let Some((from, changes, reached)) = known else {
        // En attendant le parcours complet, vos dossiers sont remis à jour tout de suite.
        if !spec.cloud {
            let trees = platform::user_folders().into_iter().map(|(_, p)| p).filter(|p| p.starts_with(root)).collect();
            let changes = Changes { folders: Vec::new(), trees };
            let update = catchup::refresh(&scope, &index.segments, &index.folders, changes);
            if install_update(shared, root, cancel, index, update) {
                publish(shared);
            }
        }
        return false;
    };
    let update = catchup::refresh(&scope, &index.segments, &index.folders, changes);
    if cancel.load(Ordering::SeqCst) {
        return true;
    }
    let changed = install_update(shared, root, cancel, index, update);

    let now = unix_now();
    let fresh_enough = now.saturating_sub(before.walked_at) < FULL_WALK_EVERY;
    let worth_saving = reached.usn - from.usn >= SAVE_AFTER || now.saturating_sub(before.saved_at) >= DAY;
    // Compté avant d'annoncer que tout est prêt : quitter à cet instant attend l'écriture.
    shared.saving.fetch_add(1, Ordering::SeqCst);
    let settling = Settling::begin(shared);
    with_slot(shared, root, cancel, |slot| {
        slot.provenance.position = Some(reached);
        if fresh_enough {
            slot.walking = false;
            slot.phase = RootPhase::Ready;
        }
    });
    publish(shared);
    if changed {
        mark_dict_dirty(shared);
    }
    drop(settling);
    if worth_saving {
        save_index(shared, root, cancel);
    }
    shared.saving.fetch_sub(1, Ordering::SeqCst);
    fresh_enough || shared.closing.load(Ordering::SeqCst)
}

fn save_index(shared: &Shared, root: &Path, cancel: &Arc<AtomicBool>) {
    let job = with_slot(shared, root, cancel, |slot| {
        slot.provenance.saved_at = unix_now();
        (slot.segments.clone(), slot.provenance, slot.stats.clone())
    });
    let Some((segments, provenance, stats)) = job else { return };
    if let Err(e) = cache::save(&cache::cache_path(&shared.data_dir, root), root, &segments, &provenance) {
        stats.errors.lock().push(Trouble::NotSaved(e.to_string()));
    }
}

/// Parcourt toute la racine. Si un index existe déjà, il reste utilisable pendant ce temps.
fn walk_everything(
    shared: &Arc<Shared>,
    spec: &RootSpec,
    cancel: &Arc<AtomicBool>,
    stats: &Arc<WalkStats>,
    had_index: bool,
) {
    let measured = with_slot(shared, &spec.path, cancel, |slot| {
        slot.phase = RootPhase::Scanning { refreshing: had_index };
        slot.provenance.walked_at != 0
    });
    (shared.wake)();

    let started = SystemTime::now();
    // Relevée avant de commencer : ce qui change pendant le parcours sera relu ensuite.
    let position: Option<Position> = if spec.cloud { None } else { catchup::position_now(&spec.path) };
    let excluded = shared.excluded.read().clone();
    // Un premier parcours attend surtout le disque : plus de fils l'occupent mieux. De même
    // tant que la place occupée n'est qu'estimée : la vue de l'espace attend la vraie.
    let cores = std::thread::available_parallelism().map_or(REFRESH_THREADS, |n| n.get());
    let threads = match (spec.cloud, had_index) {
        (true, _) => REMOTE_WALK_THREADS,
        (_, true) if measured == Some(true) => REFRESH_THREADS,
        _ => cores.clamp(REFRESH_THREADS, 2 * REFRESH_THREADS),
    };
    let roots = [spec.path.clone()];
    let cfg = WalkConfig { roots: &roots, threads, cloud: spec.cloud, excluded: &excluded };
    let collected: Mutex<Vec<Arc<Segment>>> = Mutex::new(Vec::new());
    let last_publish = Mutex::new(Instant::now());
    let sink = |seg: Segment| {
        let seg = Arc::new(seg);
        collected.lock().push(seg.clone());
        // Sans index antérieur, on rend les résultats visibles au fil du parcours.
        if !had_index && !shared.closing.load(Ordering::Relaxed) {
            with_slot(shared, &spec.path, cancel, |slot| slot.segments.push(seg));
            let mut last = last_publish.lock();
            if last.elapsed() >= PUBLISH_EVERY {
                *last = Instant::now();
                drop(last);
                publish(shared);
                // Corriger les fautes doit aussi marcher pendant une première longue indexation.
                mark_dict_dirty(shared);
            }
        }
    };
    walker::walk(&cfg, stats, cancel, &sink);
    if cancel.load(Ordering::SeqCst) {
        return;
    }

    // Lecteur débranché, dossier disparu : un parcours vide ne doit jamais remplacer
    // l'index ni le cache. La racine sera relue à son retour.
    if stats.root_failed.load(Ordering::SeqCst) || std::fs::symlink_metadata(&spec.path).is_err() {
        let _settling = Settling::begin(shared);
        with_slot(shared, &spec.path, cancel, |slot| {
            slot.spec.ready = false;
            slot.walking = false;
            slot.watcher = None;
            slot.phase = RootPhase::Ready;
        });
        publish(shared);
        return;
    }

    // Beaucoup de petits segments naissent pendant l'attente du disque.
    let segments = collected.into_inner();
    let segments = catchup::compact(&segments).unwrap_or(segments);
    #[cfg(test)]
    if had_index && spec.path.to_string_lossy().contains("svc_lent") {
        std::thread::sleep(Duration::from_secs(4));
    }

    let Some(turn) = with_slot(shared, &spec.path, cancel, |slot| slot.turn.clone()) else { return };
    let _turn = turn.lock();
    let now = unix_now();
    shared.saving.fetch_add(1, Ordering::SeqCst);
    let settling = Settling::begin(shared);
    let replaced = with_slot(shared, &spec.path, cancel, |slot| {
        slot.segments = segments;
        slot.generation += 1;
        slot.folders = None;
        slot.walking = false;
        // Le parcours a pu passer avant ces changements : ils repartent dans la file.
        let replay = std::mem::take(&mut slot.replay);
        if replay.len() >= MAX_PENDING_CHANGES {
            slot.needs_rescan.store(true, Ordering::SeqCst);
        } else {
            let mut set = slot.pending.lock();
            for (path, structural) in replay {
                *set.entry(path).or_insert(false) |= structural;
            }
        }
        slot.provenance =
            Provenance {
                saved_at: now,
                walked_at: now,
                position,
                exclusions: exclusions_id(&excluded),
                denied: stats.denied.load(Ordering::Relaxed),
            };
        slot.phase = RootPhase::Ready;
    });
    if replaced.is_some() {
        publish(shared);
        mark_dict_dirty(shared);
        drop(settling);
        follow_folders(shared, &spec.path, cancel, started);
        save_index(shared, &spec.path, cancel);
    }
    shared.saving.fetch_sub(1, Ordering::SeqCst);
}

/// Retire de l'index les dossiers désormais ignorés, et relit ceux qui ne le sont plus.
fn apply_exclusions(shared: &Arc<Shared>, root: &Path, newly: &[String], restored: &[PathBuf]) {
    let found = {
        let all = shared.roots.lock();
        all.iter().enumerate().find(|(_, s)| s.spec.path == root).map(|(i, s)| {
            (i, s.walking, s.spec.clone(), s.cancel.clone(), s.turn.clone())
        })
    };
    let Some((position, walking, spec, cancel, turn)) = found else { return };
    if walking {
        // Le parcours en cours suit l'ancienne liste : autant le reprendre.
        start_indexer(shared, position, false);
        return;
    }
    let _turn = turn.lock();
    let Some(index) = borrow_index(shared, root, &cancel) else { return };
    catchup::kill_trees(&index.segments, newly);
    let excluded = shared.excluded.read().clone();
    let scope = Scope { root, cloud: spec.cloud, excluded: &excluded, threads: REFRESH_THREADS, cancel: &cancel };
    let changes = Changes { folders: Vec::new(), trees: restored.to_vec() };
    let update = catchup::refresh(&scope, &index.segments, &index.folders, changes);
    install_update(shared, root, &cancel, index, update);
    shared.saving.fetch_add(1, Ordering::SeqCst);
    with_slot(shared, root, &cancel, |slot| slot.provenance.exclusions = exclusions_id(&excluded));
    save_index(shared, root, &cancel);
    shared.saving.fetch_sub(1, Ordering::SeqCst);
}

/// Supprime les fichiers temporaires laissés par un arrêt brutal. L'âge minimal
/// évite de toucher à ceux qu'une autre instance est en train d'écrire.
fn remove_stale_temporaries(data_dir: &Path) {
    const MIN_AGE: Duration = Duration::from_secs(600);
    let Ok(dir) = std::fs::read_dir(data_dir) else { return };
    for f in dir.flatten() {
        let is_temp = f.path().extension().is_some_and(|x| x.to_string_lossy().starts_with("tmp"));
        let old_enough = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > MIN_AGE);
        if is_temp && old_enough {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

fn start_watcher(
    shared: &Arc<Shared>,
    spec: &RootSpec,
    cancel: &Arc<AtomicBool>,
    pending: &Pending,
    rescan_flag: &Arc<AtomicBool>,
) {
    if spec.cloud {
        return;
    }
    let exists = with_slot(shared, &spec.path, cancel, |slot| slot.watcher.is_some() || slot.extending).unwrap_or(true);
    if exists {
        return;
    }
    if let Some(watch) = Watch::start(&spec.path, pending, rescan_flag) {
        with_slot(shared, &spec.path, cancel, |slot| slot.watcher = Some(watch));
    }
    // L'index enregistré dit déjà quels dossiers suivre, sans attendre qu'ils soient relus.
    follow_folders(shared, &spec.path, cancel, SystemTime::now());
}

/// Un emplacement où les changements incessants n'intéressent personne.
fn is_noisy(path: &Path) -> bool {
    lexicon::location_prior(&fold(&platform::index_text(path))) <= lexicon::NOISE_PRIOR
}

/// Étend la surveillance aux dossiers connus de l'index. Ceux qui ont changé depuis `since`,
/// sans que personne ne les surveille, repartent dans la file.
fn follow_folders(shared: &Shared, root: &Path, cancel: &Arc<AtomicBool>, since: SystemTime) {
    if cfg!(windows) {
        return;
    }
    let taken = with_slot(shared, root, cancel, |slot| {
        let watch = slot.watcher.take();
        slot.extending = watch.is_some();
        (watch, slot.segments.clone(), slot.pending.clone())
    });
    let Some((Some(mut watch), segments, pending)) = taken else { return };
    // Hors du verrou : poser des milliers de surveillances prend du temps.
    let changed = watch.follow(&segments, is_noisy(root), since);
    {
        let mut set = pending.lock();
        for folder in changed {
            // La relecture porte sur le dossier qui contient ce qui est signalé.
            set.entry(folder.join("?")).or_insert(false);
        }
    }
    with_slot(shared, root, cancel, |slot| {
        slot.watcher = Some(watch);
        slot.extending = false;
    });
}

/// Applique les changements signalés par le système à une racine.
fn apply_changes(shared: &Arc<Shared>, root: &Path, reported: Vec<(PathBuf, bool)>) -> bool {
    let found = {
        let all = shared.roots.lock();
        all.iter().find(|s| s.spec.path == root).map(|s| (s.spec.clone(), s.cancel.clone(), s.turn.clone()))
    };
    let Some((spec, cancel, turn)) = found else { return false };

    // Un dossier ajouté à la main est suivi même s'il se trouve dans un emplacement bruyant.
    let follow_noise = is_noisy(&spec.path);
    let data_dir = normalized_root(&shared.data_dir);
    let excluded = shared.excluded.read().clone();
    let mut changes = Changes::default();
    for (path, structural) in reported {
        let folded = fold(&platform::index_text(&path));
        if path_within(&folded, &data_dir) || excluded.iter().any(|x| path_within(&folded, x)) {
            continue;
        }
        let Some(parent) = path.parent() else { continue };
        if !follow_noise && is_noisy(parent) {
            continue;
        }
        changes.folders.push(parent.to_owned());
        // Dossier nouveau, ou remplacé par un autre sous le même nom : à relire en entier.
        if structural {
            changes.trees.push(path);
        }
    }
    if changes.folders.is_empty() {
        return false;
    }

    let _turn = turn.lock();
    let Some(index) = borrow_index(shared, root, &cancel) else { return false };
    let scope = Scope { root, cloud: spec.cloud, excluded: &excluded, threads: LIVE_THREADS, cancel: &cancel };
    let (started, moved) = (SystemTime::now(), changes.trees.clone());
    let update = catchup::refresh(&scope, &index.segments, &index.folders, changes);
    let changed = install_update(shared, root, &cancel, index, update);
    if cfg!(not(windows)) && (changed || !moved.is_empty()) {
        with_slot(shared, root, &cancel, |slot| slot.watcher.as_mut().map(|w| w.forget(&moved)));
        follow_folders(shared, root, &cancel, started);
    }
    changed
}

/// Remet une racine à jour, si elle existe encore.
fn restart_root(shared: &Arc<Shared>, root: &Path, full: bool) {
    let index = shared.roots.lock().iter().position(|s| s.spec.path == root);
    if let Some(i) = index {
        start_indexer(shared, i, full);
    }
}

fn live_loop(shared: &Arc<Shared>) {
    while !shared.closing.load(Ordering::SeqCst) && !shared.shutdown.load(Ordering::SeqCst) {
        std::thread::sleep(LIVE_TICK);
        let roots: Vec<PathBuf> = shared.roots.lock().iter().map(|s| s.spec.path.clone()).collect();
        let mut any = false;
        for root in &roots {
            let job = {
                let mut all = shared.roots.lock();
                all.iter_mut().find(|s| s.spec.path == *root).and_then(|slot| {
                    if !slot.enabled {
                        return None;
                    }
                    // Pendant une mise à jour de fond, l'ancien index reste vivant ; pendant
                    // un premier parcours, c'est lui qui verra ces fichiers, ou le rejeu.
                    let refreshing = slot.phase == RootPhase::Scanning { refreshing: true };
                    if slot.walking && !refreshing {
                        return None;
                    }
                    if !slot.walking && slot.needs_rescan.swap(false, Ordering::SeqCst) {
                        return Some(Err(()));
                    }
                    // Un changement isolé apparaît en moins d'une seconde ; une rafale est regroupée.
                    if slot.last_live.is_some_and(|t| t.elapsed() < LIVE_MIN_GAP) {
                        return None;
                    }
                    let changes: Vec<(PathBuf, bool)> = slot.pending.lock().drain().collect();
                    if changes.is_empty() {
                        return None;
                    }
                    slot.last_live = Some(Instant::now());
                    if refreshing {
                        for (path, structural) in &changes {
                            *slot.replay.entry(path.clone()).or_insert(false) |= *structural;
                        }
                    }
                    Some(Ok(changes))
                })
            };
            match job {
                Some(Ok(changes)) => {
                    let outcome = catch_unwind(AssertUnwindSafe(|| apply_changes(shared, root, changes)));
                    any |= outcome.unwrap_or(false);
                }
                Some(Err(())) => restart_root(shared, root, false),
                None => {}
            }
        }
        if any {
            publish(shared);
            shared.dict_live_stale.store(true, Ordering::Relaxed);
        }
    }
}

/// Reconstruit le vocabulaire quand l'index a changé, sans gêner la recherche.
fn dict_loop(shared: &Arc<Shared>) {
    const QUIET: Duration = Duration::from_millis(400);
    const MAX_WAIT: Duration = Duration::from_secs(20);
    // Quelques fichiers de plus ne changent guère le vocabulaire : sur une machine active,
    // le reconstruire à chaque changement occuperait le processeur pour rien.
    const LIVE_REBUILD_EVERY: Duration = Duration::from_secs(600);
    let mut first_dirty: Option<Instant> = None;
    let mut last_built = Instant::now();
    while !shared.closing.load(Ordering::SeqCst) && !shared.shutdown.load(Ordering::SeqCst) {
        {
            let mut dirty = shared.dict_dirty.lock();
            let Some(last) = *dirty else {
                first_dirty = None;
                if last_built.elapsed() >= LIVE_REBUILD_EVERY && shared.dict_live_stale.swap(false, Ordering::Relaxed) {
                    *dirty = Some(Instant::now());
                } else {
                    shared.dict_signal.wait_for(&mut dirty, Duration::from_secs(5));
                }
                continue;
            };
            let began = *first_dirty.get_or_insert(last);
            if last.elapsed() < QUIET && began.elapsed() < MAX_WAIT {
                shared.dict_signal.wait_for(&mut dirty, QUIET);
                continue;
            }
            *dirty = None;
            first_dirty = None;
            shared.dict_building.store(true, Ordering::SeqCst);
        }
        let snapshot = shared.snapshot.read().clone();
        let built = shared.dict_pool().install(|| catch_unwind(AssertUnwindSafe(|| TokenDict::build(&snapshot.segments))));
        drop(snapshot);
        last_built = Instant::now();
        if let Ok(dict) = built {
            *shared.dict.write() = Arc::new(dict);
            publish(shared);
        }
        shared.dict_building.store(false, Ordering::SeqCst);
    }
}

fn search_loop(shared: &Arc<Shared>, requests: &Receiver<SearchRequest>) {
    while let Ok(mut req) = requests.recv() {
        // Seule la frappe la plus récente compte.
        while let Ok(newer) = requests.try_recv() {
            req = newer;
        }
        let id = req.id;
        if shared.latest_search.load(Ordering::SeqCst) != id {
            continue;
        }
        let run = catch_unwind(AssertUnwindSafe(|| run_search(shared, req)));
        if run.is_err() {
            let _ = shared.events.send(EngineEvent::Failed {
                id,
                message: t!(
                    "La recherche a rencontré une erreur interne. L'index reste intact : relancez la recherche.",
                    "The search hit an internal error. The index is intact: search again."
                )
                .to_owned(),
            });
            (shared.wake)();
        }
    }
}

fn parse_request(shared: &Shared, req: &SearchRequest) -> super::query::Query {
    let ctx = ParseContext::current(shared.known_folders.clone(), req.opts.strict);
    let mut query = parse(&req.text, &ctx);
    if req.content_mode {
        let terms = std::mem::take(&mut query.terms);
        query.content.extend(terms.into_iter().map(|t| t.text));
    }
    query
}

fn run_search(shared: &Arc<Shared>, req: SearchRequest) {
    let id = req.id;
    let cancel = || shared.latest_search.load(Ordering::Relaxed) != id;
    let query = parse_request(shared, &req);
    let snapshot = shared.snapshot.read().clone();
    let learned = shared.learned.read().clone();
    let content_terms = query.content.clone();

    if content_terms.is_empty() || query.error.is_some() {
        let Some(outcome) = search::run(query, &req.opts, &snapshot, &learned, &cancel) else { return };
        let _ = shared.events.send(EngineEvent::Results(Box::new(Results { id, outcome, snapshot, content: None })));
        (shared.wake)();
        return;
    }
    run_content_search(shared, id, query, content_terms, &req.opts, snapshot, &cancel);
}

fn run_content_search(
    shared: &Arc<Shared>,
    id: u64,
    query: super::query::Query,
    terms: Vec<String>,
    opts: &SearchOptions,
    snapshot: Arc<Snapshot>,
    cancel: &(dyn Fn() -> bool + Sync),
) {
    let started = Instant::now();
    let compiled = Arc::new(Compiled::new(query, opts));
    let stats = Arc::new(ContentStats::default());
    let outcome = SearchOutcome {
        hits: Vec::new(),
        total: 0,
        direct_total: 0,
        corrections: Vec::new(),
        synonyms: Vec::new(),
        elapsed: started.elapsed(),
        compiled: compiled.clone(),
    };
    let _ = shared.events.send(EngineEvent::Results(Box::new(Results {
        id,
        outcome,
        snapshot: snapshot.clone(),
        content: Some(stats.clone()),
    })));
    (shared.wake)();

    let mut candidates = search::content_candidates(&compiled, &snapshot, MAX_CONTENT_CANDIDATES, cancel);
    candidates.retain(|h| {
        snapshot.resolve(h).is_some_and(|(_, e)| content::is_searchable_kind(Kind::from_u8(e.kind)))
    });
    stats.total.store(candidates.len() as u64, Ordering::Relaxed);
    (shared.wake)();

    let matcher = TextMatcher::new(&terms);
    let worker = shared.pdf_worker.as_deref();
    shared.content_pool().install(|| {
        candidates.par_iter().for_each(|hit| {
            if cancel() {
                return;
            }
            let Some((seg, e)) = snapshot.resolve(hit) else { return };
            let job = ContentJob {
                path: seg.full_path(hit.idx),
                ext: String::from_utf8_lossy(seg.ext_bytes(e)).into_owned(),
                remote: is_remote(e),
            };
            if let Some(snippet) = content::inspect(&job, &matcher, &stats, worker, cancel) {
                let mut hit = *hit;
                hit.why |= search::why::CONTENT;
                let _ = shared.events.send(EngineEvent::ContentHit { id, hit, snippet });
                (shared.wake)();
            }
        });
    });
    stats.done.store(true, Ordering::Relaxed);
    let _ = shared.events.send(EngineEvent::ContentDone { id });
    (shared.wake)();
}

fn run_export(
    shared: &Arc<Shared>,
    req: &SearchRequest,
    listed: Option<(Arc<Snapshot>, Vec<Hit>)>,
    path: &Path,
    format: ExportFormat,
) -> Result<u64, String> {
    let (snapshot, hits) = match listed {
        Some(pair) => pair,
        None => {
            let query = parse_request(shared, req);
            let snapshot = shared.snapshot.read().clone();
            let learned = shared.learned.read().clone();
            let opts = SearchOptions { limit: EXPORT_LIMIT, ..req.opts.clone() };
            let outcome = search::run(query, &opts, &snapshot, &learned, &|| false)
                .ok_or_else(|| t!("L'export a été interrompu.", "The export was interrupted.").to_owned())?;
            (snapshot, outcome.hits)
        }
    };
    export::write_results(path, format, &snapshot, &hits)
        .map_err(|e| tf!("Impossible d'écrire le fichier : {e}", "The file could not be written: {e}"))?;
    Ok(hits.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Rig {
        engine: Engine,
        base: PathBuf,
        root: PathBuf,
        data: PathBuf,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.engine.shutdown();
            self.engine.wait_for_saves(Duration::from_secs(5));
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn rig(tag: &str) -> Rig {
        let base = std::env::temp_dir().join(format!("deep_search_svc_{tag}_{}", std::process::id()));
        let root = base.join("arbre");
        let data = base.join("donnees");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(root.join("rapport_final.txt"), b"le contenu parle du budget 2024").unwrap();
        fs::create_dir_all(root.join("sous")).unwrap();
        fs::write(root.join("sous").join("facture.pdf"), b"%PDF").unwrap();
        let engine = Engine::start(
            EngineConfig {
                data_dir: data.clone(),
                enabled: Some(vec![]),
                folders: Vec::new(),
                excluded: Vec::new(),
                pdf_worker: None,
                autostart: false,
            },
            Arc::new(|| {}),
        );
        engine.add_folder(root.clone()).unwrap();
        wait_ready(&engine, &root);
        Rig { engine, base, root, data }
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ok() {
            assert!(Instant::now() < deadline, "délai dépassé : {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_ready(engine: &Engine, root: &Path) {
        wait_until("indexation", || {
            engine.roots().iter().any(|r| r.spec.path == root && r.phase == RootPhase::Ready)
        });
    }

    fn request(id: u64, text: &str, content_mode: bool) -> SearchRequest {
        SearchRequest {
            id,
            text: text.to_owned(),
            opts: SearchOptions { limit: 50, now: unix_now() as u32, ..SearchOptions::default() },
            content_mode,
        }
    }

    fn search_names(engine: &Engine, id: u64, text: &str) -> Vec<String> {
        engine.submit(request(id, text, false));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline, "pas de résultat");
            match engine.wait_event(Duration::from_secs(5)) {
                Some(EngineEvent::Results(r)) if r.id == id => {
                    return r
                        .outcome
                        .hits
                        .iter()
                        .map(|h| {
                            let (s, e) = r.snapshot.resolve(h).unwrap();
                            s.name(e)
                        })
                        .collect();
                }
                _ => {}
            }
        }
    }

    #[test]
    fn the_vocabulary_is_ready_even_when_nothing_feeds_it() {
        // Le dossier temporaire est un emplacement bruyant : aucun de ses noms n'y entre.
        let r = rig("vocabulaire");
        wait_until("vocabulaire", || r.engine.vocabulary_ready());
        let snapshot = r.engine.snapshot();
        assert!(snapshot.entry_count() > 0, "une racine prête est déjà publiée");
        assert!(snapshot.dict.is_empty());
        mark_dict_dirty(&r.engine.shared);
        assert!(!r.engine.vocabulary_ready(), "une nouvelle demande est en attente");
        let settling = Settling::begin(&r.engine.shared);
        wait_until("reconstruction", || r.engine.shared.dict_dirty.lock().is_none());
        assert!(!r.engine.vocabulary_ready(), "une racine n'a pas fini de publier");
        drop(settling);
        wait_until("vocabulaire refait", || r.engine.vocabulary_ready());
    }

    #[test]
    fn indexes_a_folder_and_finds_its_files() {
        let r = rig("basic");
        assert_eq!(search_names(&r.engine, 1, "raport"), ["rapport_final.txt"]);
        assert_eq!(search_names(&r.engine, 2, "facture"), ["facture.pdf"]);
    }

    #[test]
    fn folders_written_with_forward_slashes_are_read_too() {
        let r = rig("barres");
        r.engine.remove_folder(&r.root);
        let slashed = PathBuf::from(r.root.to_string_lossy().replace('\\', "/"));
        r.engine.add_folder(slashed.clone()).unwrap();
        wait_ready(&r.engine, &r.root);
        assert_eq!(search_names(&r.engine, 1, "facture"), ["facture.pdf"]);
        assert!(r.engine.add_folder(r.root.clone()).is_err(), "c'est le même dossier");
        r.engine.set_excluded(&[format!("{}/sous", slashed.display())]);
        wait_until("exclusion", || search_names(&r.engine, 2, "facture").is_empty());
    }

    #[test]
    fn index_survives_a_restart_through_the_cache() {
        let r = rig("restart");
        wait_until("cache écrit", || fs::read_dir(&r.data).unwrap().flatten().any(|f| {
            f.file_name().to_string_lossy().ends_with(".dsi")
        }));
        let second = Engine::start(
            EngineConfig {
                data_dir: r.data.clone(),
                enabled: Some(vec![]),
                folders: Vec::new(),
                excluded: Vec::new(),
                pdf_worker: None,
                autostart: false,
            },
            Arc::new(|| {}),
        );
        second.add_folder(r.root.clone()).unwrap();
        wait_ready(&second, &r.root);
        assert_eq!(search_names(&second, 1, "facture"), ["facture.pdf"]);
        second.shutdown();
    }

    fn start_on(data: &Path, root: &Path, excluded: Vec<String>) -> Engine {
        let engine = Engine::start(
            EngineConfig {
                data_dir: data.to_owned(),
                enabled: Some(vec![]),
                folders: Vec::new(),
                excluded,
                pdf_worker: None,
                autostart: false,
            },
            Arc::new(|| {}),
        );
        engine.add_folder(root.to_owned()).unwrap();
        engine
    }

    fn view(engine: &Engine, root: &Path) -> RootView {
        engine.roots().into_iter().find(|r| r.spec.path == root).unwrap()
    }

    #[test]
    fn changes_made_while_closed_are_caught_up_without_a_full_walk() {
        let r = rig("absence");
        r.engine.finish(Duration::from_secs(20));
        if cache::load(&cache::cache_path(&r.data, &r.root), &r.root).unwrap().provenance.position.is_none() {
            return; // Volume sans journal : rien à vérifier ici.
        }
        fs::write(r.root.join("pendant_absence.txt"), b"x").unwrap();
        fs::remove_file(r.root.join("sous").join("facture.pdf")).unwrap();
        fs::create_dir_all(r.root.join("neuf").join("profond")).unwrap();
        fs::write(r.root.join("neuf").join("profond").join("au_fond.txt"), b"x").unwrap();

        // Plusieurs sessions courtes de suite : aucune ne perd ce que la précédente savait.
        for _ in 0..3 {
            let next = start_on(&r.data, &r.root, Vec::new());
            wait_ready(&next, &r.root);
            assert_eq!(search_names(&next, next_id(), "pendant_absence").len(), 1);
            assert_eq!(search_names(&next, next_id(), "au_fond").len(), 1);
            assert!(search_names(&next, next_id(), "facture").is_empty());
            assert_eq!(view(&next, &r.root).scanned, 0, "aucun parcours complet ne doit avoir eu lieu");
            next.finish(Duration::from_secs(20));
        }
    }

    #[test]
    fn closing_early_still_completes_and_saves_the_index() {
        let r = rig("fermeture");
        r.engine.finish(Duration::from_secs(20));
        let _ = fs::remove_file(cache::cache_path(&r.data, &r.root));
        let second = start_on(&r.data, &r.root, Vec::new());
        // Fermée aussitôt, sans attendre la fin du premier parcours.
        second.finish(Duration::from_secs(20));
        let saved = cache::load(&cache::cache_path(&r.data, &r.root), &r.root).expect("index enregistré");
        assert_eq!(saved.segments.iter().map(|s| s.live_count()).sum::<usize>(), 3);
    }

    #[test]
    fn an_index_made_with_other_exclusions_is_walked_again() {
        let r = rig("anciennes_exclusions");
        r.engine.finish(Duration::from_secs(20));
        let hidden = r.root.join("sous").to_string_lossy().into_owned();
        let next = start_on(&r.data, &r.root, vec![hidden]);
        wait_ready(&next, &r.root);
        assert!(search_names(&next, next_id(), "facture").is_empty());
        next.finish(Duration::from_secs(20));
    }

    #[test]
    fn exclusions_apply_at_once_and_can_be_undone() {
        let r = rig("exclusions");
        let hidden = r.root.join("sous").to_string_lossy().into_owned();
        assert_eq!(search_names(&r.engine, next_id(), "facture").len(), 1);
        r.engine.set_excluded(std::slice::from_ref(&hidden));
        wait_until("dossier ignoré", || search_names(&r.engine, next_id(), "facture").is_empty());
        // Le dossier lui-même reste trouvable : seul son contenu est ignoré.
        assert_eq!(search_names(&r.engine, next_id(), "sous").len(), 1);
        r.engine.set_excluded(&[]);
        wait_until("dossier revenu", || search_names(&r.engine, next_id(), "facture").len() == 1);
        assert_eq!(view(&r.engine, &r.root).entries, 3);
    }

    #[test]
    fn live_changes_reach_the_index() {
        let r = rig("live");
        wait_until("surveillance active", || r.engine.roots().iter().any(|x| x.spec.path == r.root && x.live));

        // Création.
        let created = r.root.join("nouveau_document.txt");
        fs::write(&created, b"x").unwrap();
        wait_until("création vue", || search_names(&r.engine, next_id(), "nouveau_document").len() == 1);

        // Suppression.
        fs::remove_file(&created).unwrap();
        wait_until("suppression vue", || search_names(&r.engine, next_id(), "nouveau_document").is_empty());

        // Renommage.
        fs::rename(r.root.join("rapport_final.txt"), r.root.join("bilan_annuel.txt")).unwrap();
        wait_until("renommage vu", || search_names(&r.engine, next_id(), "bilan_annuel").len() == 1);
        wait_until("ancien nom retiré", || !search_names(&r.engine, next_id(), "rapport_final").contains(&"rapport_final.txt".to_owned()));

        // Dossier déplacé avec son contenu.
        let moved = r.root.join("arrive");
        let outside = r.data.join("hors_index");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("fichier_arrive.txt"), b"y").unwrap();
        fs::rename(&outside, &moved).unwrap();
        wait_until("dossier arrivé", || search_names(&r.engine, next_id(), "fichier_arrive").len() == 1);

        // Suppression du dossier : tout son contenu disparaît.
        fs::remove_dir_all(&moved).unwrap();
        wait_until("dossier parti", || search_names(&r.engine, next_id(), "fichier_arrive").is_empty());
    }

    fn next_id() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1000);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    #[test]
    fn content_search_streams_matches() {
        let r = rig("content");
        let run = |id: u64, text: &str| {
            r.engine.submit(request(id, text, true));
            let mut names = Vec::new();
            let mut snap = None;
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                assert!(Instant::now() < deadline);
                match r.engine.wait_event(Duration::from_secs(5)) {
                    Some(EngineEvent::Results(res)) if res.id == id => snap = Some(res.snapshot.clone()),
                    Some(EngineEvent::ContentHit { id: got, hit, snippet }) if got == id => {
                        let s: &Arc<Snapshot> = snap.as_ref().unwrap();
                        let (seg, e) = s.resolve(&hit).unwrap();
                        names.push((seg.name(e), snippet.line));
                    }
                    Some(EngineEvent::ContentDone { id: got }) if got == id => return names,
                    _ => {}
                }
            }
        };
        // Le rig est dans le dossier temporaire de Windows : ignoré par défaut, lu sur demande.
        assert!(run(7, "budget 2024").is_empty());
        assert_eq!(run(8, "budget 2024 dans:arbre"), [("rapport_final.txt".to_owned(), 1)]);
    }

    #[test]
    fn an_unavailable_root_keeps_its_index_and_its_cache() {
        let r = rig("absent");
        wait_until("cache écrit", || fs::read_dir(&r.data).unwrap().flatten().any(|f| {
            f.file_name().to_string_lossy().ends_with(".dsi")
        }));
        let cache_file = cache::cache_path(&r.data, &r.root);
        let saved = fs::read(&cache_file).unwrap();

        fs::remove_dir_all(&r.root).unwrap();
        r.engine.rescan(&r.root);
        wait_until("racine signalée absente", || {
            r.engine.roots().iter().any(|x| x.spec.path == r.root && !x.spec.ready && x.phase == RootPhase::Ready)
        });
        assert_eq!(fs::read(&cache_file).unwrap(), saved, "le cache ne doit pas être remplacé");
        // Laisser la surveillance constater la suppression n'efface pas la recherche par nom
        // tant que la racine revient : l'index n'a pas été remplacé par un parcours vide.
        assert!(r.engine.snapshot().entry_count() > 0);

        // Au retour de la racine, elle est relue.
        fs::create_dir_all(&r.root).unwrap();
        fs::write(r.root.join("revenu.txt"), b"x").unwrap();
        r.engine.refresh_drives();
        wait_until("racine relue", || search_names(&r.engine, next_id(), "revenu").len() == 1);
        assert!(r.engine.roots().iter().any(|x| x.spec.path == r.root && x.spec.ready));
    }

    #[test]
    fn a_new_folder_and_its_content_appear_exactly_once() {
        let r = rig("double");
        wait_until("surveillance active", || r.engine.roots().iter().any(|x| x.spec.path == r.root && x.live));
        let dir = r.root.join("nouveau_dossier");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("unique_dans_lot.txt"), b"x").unwrap();
        wait_until("contenu vu", || !search_names(&r.engine, next_id(), "unique_dans_lot").is_empty());
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(search_names(&r.engine, next_id(), "unique_dans_lot").len(), 1);
    }

    #[test]
    fn swapping_a_folder_by_renames_refreshes_its_content() {
        let r = rig("echange");
        wait_until("surveillance active", || r.engine.roots().iter().any(|x| x.spec.path == r.root && x.live));
        let (a, autre, b) = (r.root.join("place"), r.root.join("ancien"), r.root.join("suivant"));
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join("contenu_avant.txt"), b"x").unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("contenu_apres.txt"), b"x").unwrap();
        wait_until("préparation", || search_names(&r.engine, next_id(), "contenu_avant").len() == 1);
        wait_until("préparation", || search_names(&r.engine, next_id(), "contenu_apres").len() == 1);
        // Les deux renommages tombent dans le même lot de changements.
        fs::rename(&a, &autre).unwrap();
        fs::rename(&b, &a).unwrap();
        let expected_new = a.join("contenu_apres.txt");
        let expected_old = autre.join("contenu_avant.txt");
        wait_until("nouveaux chemins", || {
            let snap = r.engine.snapshot();
            let live_paths: Vec<PathBuf> = snap
                .segments
                .iter()
                .flat_map(|s| (0..s.entries.len() as u32).filter(|i| !s.is_dead(*i)).map(|i| s.full_path(i)).collect::<Vec<_>>())
                .collect();
            live_paths.contains(&expected_new) && live_paths.contains(&expected_old)
        });
    }

    #[test]
    fn excluded_folders_stay_out_of_live_updates() {
        let r = rig("exclu");
        wait_until("surveillance active", || r.engine.roots().iter().any(|x| x.spec.path == r.root && x.live));
        let hidden = r.root.join("prive");
        r.engine.set_excluded(&[hidden.to_string_lossy().into_owned()]);
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join("secret_exclu.txt"), b"x").unwrap();
        let lookalike = r.root.join("prive-public");
        fs::create_dir_all(&lookalike).unwrap();
        fs::write(lookalike.join("visible_voisin.txt"), b"x").unwrap();
        wait_until("voisin vu", || search_names(&r.engine, next_id(), "visible_voisin").len() == 1);
        assert!(search_names(&r.engine, next_id(), "secret_exclu").is_empty());
    }

    #[test]
    fn changes_during_a_refresh_show_at_once_and_survive_it() {
        // Dans ce rig, le remplacement de l'index attend quelques secondes après le parcours :
        // le parcours a donc forcément manqué ce qui se passe entre-temps.
        let r = rig("lent");
        wait_until("surveillance active", || r.engine.roots().iter().any(|x| x.spec.path == r.root && x.live));
        wait_until("mise à jour terminée", || {
            r.engine.roots().iter().any(|x| x.spec.path == r.root && x.phase == RootPhase::Ready)
        });
        r.engine.rescan(&r.root);
        wait_until("mise à jour en cours", || {
            r.engine
                .roots()
                .iter()
                .any(|x| x.spec.path == r.root && x.phase == RootPhase::Scanning { refreshing: true })
        });
        std::thread::sleep(Duration::from_millis(300));

        let created = r.root.join("pendant_le_parcours.txt");
        fs::write(&created, b"x").unwrap();
        fs::remove_file(r.root.join("sous").join("facture.pdf")).unwrap();
        wait_until("création vue pendant la mise à jour", || search_names(&r.engine, next_id(), "pendant_le_parcours").len() == 1);
        assert!(
            r.engine.roots().iter().any(|x| x.spec.path == r.root && x.phase == RootPhase::Scanning { refreshing: true }),
            "le fichier doit apparaître avant la fin de la mise à jour"
        );
        wait_until("suppression vue", || search_names(&r.engine, next_id(), "facture").is_empty());

        // Après le remplacement, rien ne doit être revenu ni perdu, et sans doublon.
        wait_until("fin de la mise à jour", || {
            r.engine.roots().iter().any(|x| x.spec.path == r.root && x.phase == RootPhase::Ready)
        });
        std::thread::sleep(Duration::from_millis(1500));
        wait_until("création conservée", || search_names(&r.engine, next_id(), "pendant_le_parcours").len() == 1);
        wait_until("suppression conservée", || search_names(&r.engine, next_id(), "facture").is_empty());
    }

    #[test]
    fn newest_request_wins() {
        let r = rig("latest");
        for i in 1..=50 {
            r.engine.submit(request(i, "rapport", false));
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline);
            if let Some(EngineEvent::Results(res)) = r.engine.wait_event(Duration::from_secs(5)) {
                if res.id == 50 {
                    break;
                }
            }
        }
    }

    #[test]
    fn nested_folders_are_refused_and_duplicates_too() {
        let r = rig("nested");
        assert!(r.engine.add_folder(r.root.join("sous")).is_err());
        assert!(r.engine.add_folder(r.root.clone()).is_err());
    }

    #[test]
    fn disabling_a_root_removes_its_files() {
        let r = rig("disable");
        assert_eq!(search_names(&r.engine, 1, "facture").len(), 1);
        r.engine.set_root_enabled(&r.root, false);
        assert!(search_names(&r.engine, 2, "facture").is_empty());
        r.engine.set_root_enabled(&r.root, true);
        wait_ready(&r.engine, &r.root);
        wait_until("retour", || search_names(&r.engine, next_id(), "facture").len() == 1);
    }

    #[test]
    fn export_writes_a_file() {
        let r = rig("export");
        let out = r.data.join("sortie.csv");
        r.engine.export(request(9, "rapport", false), None, out.clone(), ExportFormat::Csv(';'));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline);
            if let Some(EngineEvent::ExportDone(res)) = r.engine.wait_event(Duration::from_secs(5)) {
                assert_eq!(res.unwrap().0, 1);
                break;
            }
        }
        assert!(fs::read_to_string(&out).unwrap().contains("rapport_final.txt"));
    }

    #[test]
    fn opening_a_file_is_remembered_and_can_be_cleared() {
        let r = rig("learn");
        r.engine.record_open(&r.root.join("rapport_final.txt"), "rapp");
        assert_eq!(r.engine.recent_opens(5).len(), 1);
        wait_until("historique écrit", || r.data.join("learning.json").exists());
        r.engine.clear_learning();
        assert!(r.engine.recent_opens(5).is_empty());
    }

    #[test]
    fn every_opening_reaches_the_history_file() {
        let r = rig("historique");
        let file = r.data.join("learning.json");
        r.engine.record_open(&r.root.join("rapport_final.txt"), "rapp");
        wait_until("première écriture", || Learned::load(&file).recent(5).len() == 1);
        // Le fichier existe déjà : la deuxième ouverture doit le remplacer.
        r.engine.record_open(&r.root.join("sous").join("facture.pdf"), "fact");
        wait_until("deuxième écriture", || Learned::load(&file).recent(5).len() == 2);
        for i in 0..20 {
            r.engine.record_open(&r.root.join(format!("rafale_{i}.txt")), "x");
        }
        wait_until("rafale complète", || Learned::load(&file).recent(100).len() == 22);
    }

    #[test]
    fn forgetting_a_path_removes_it_immediately() {
        let r = rig("forget");
        let p = r.root.join("sous").join("facture.pdf");
        r.engine.forget_path(&p);
        assert!(search_names(&r.engine, 1, "facture").is_empty());
        // Un dossier part avec ce qu'il contient, et lui seul.
        let before = search_names(&r.engine, 2, "").len();
        assert!(before > 0);
        r.engine.forget_path(&r.root.join("sous"));
        let left: Vec<PathBuf> = r
            .engine
            .snapshot()
            .segments
            .iter()
            .flat_map(|s| (0..s.entries.len() as u32).filter(|i| !s.is_dead(*i)).map(|i| s.full_path(i)).collect::<Vec<_>>())
            .collect();
        assert!(!left.is_empty() && left.iter().all(|p| !p.starts_with(r.root.join("sous"))), "{left:?}");
    }

    #[test]
    fn forgetting_a_file_spares_the_one_that_differs_by_an_accent() {
        let r = rig("accents");
        fs::write(r.root.join("été.txt"), b"x").unwrap();
        fs::write(r.root.join("ete.txt"), b"x").unwrap();
        wait_until("fichiers vus", || search_names(&r.engine, next_id(), "ete").len() == 2);
        r.engine.forget_path(&r.root.join("été.txt"));
        assert_eq!(search_names(&r.engine, next_id(), "ete"), ["ete.txt"]);
    }
}
