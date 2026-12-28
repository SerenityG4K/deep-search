//! Parcours parallèle d'une arborescence. Les liens ne sont jamais suivis, ce qui
//! exclut toute boucle ; un dossier refusé est compté, jamais bloquant.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::catchup::depth_of;
use super::index::{Segment, SegmentBuilder};
use super::text::{fold, path_within};
use crate::platform;
use crate::tf;

/// Taille visée d'un segment.
const SEGMENT_ENTRIES: usize = 64 * 1024;
/// Un segment partiel est publié au moins à cet intervalle, pour voir les résultats arriver.
const FLUSH_EVERY: Duration = Duration::from_millis(400);
const MAX_DEPTH: u16 = 2048;
const MAX_ERROR_SAMPLES: usize = 200;

/// Ce qui n'a pas pu être lu ou enregistré, et pourquoi.
#[derive(Clone, Debug)]
pub enum Trouble {
    Denied(PathBuf),
    /// Une panique, contenue.
    Internal(PathBuf),
    Unreadable(PathBuf, String),
    Interrupted(PathBuf),
    NotSaved(String),
}

impl Trouble {
    pub fn text(&self) -> String {
        match self {
            Trouble::Denied(path) => tf!("{} (accès refusé)", "{} (access denied)", path.display()),
            Trouble::Internal(path) => tf!("{} (erreur interne)", "{} (internal error)", path.display()),
            Trouble::Unreadable(path, why) => format!("{} ({why})", path.display()),
            Trouble::Interrupted(path) => tf!("{} (indexation interrompue)", "{} (indexing interrupted)", path.display()),
            Trouble::NotSaved(why) => tf!("Enregistrement de l'index impossible : {why}", "The index could not be saved: {why}"),
        }
    }
}

#[derive(Default)]
pub struct WalkStats {
    pub entries: AtomicU64,
    pub dirs: AtomicU64,
    pub denied: AtomicU64,
    pub errors: Mutex<Vec<Trouble>>,
    /// Une racine n'a pas pu être lue : le résultat du parcours ne vaut rien.
    pub root_failed: AtomicBool,
}

pub struct WalkConfig<'a> {
    pub roots: &'a [PathBuf],
    pub threads: usize,
    /// Marque tout le contenu comme distant : ses fichiers ne seront jamais lus.
    pub cloud: bool,
    /// Préfixes de chemins repliés à ne pas parcourir.
    pub excluded: &'a [String],
}

struct Queue {
    stack: Vec<Job>,
    active: usize,
}

struct Job {
    path: Box<[u16]>,
    depth: u16,
    is_root: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    idle: AtomicU64,
}

/// Parcourt `cfg.roots` et transmet les segments au fil de l'eau.
pub fn walk(cfg: &WalkConfig, stats: &WalkStats, cancel: &AtomicBool, sink: &(dyn Fn(Segment) + Sync)) {
    let stack: Vec<Job> = cfg
        .roots
        .iter()
        .map(|p| Job { path: platform::index_wide(p).into(), depth: depth_of(p), is_root: true })
        .collect();
    let shared = Shared {
        queue: Mutex::new(Queue { stack, active: 0 }),
        ready: Condvar::new(),
        idle: AtomicU64::new(0),
    };
    std::thread::scope(|scope| {
        for _ in 0..cfg.threads.max(1) {
            scope.spawn(|| worker(cfg, stats, cancel, sink, &shared));
        }
    });
}

fn worker(
    cfg: &WalkConfig,
    stats: &WalkStats,
    cancel: &AtomicBool,
    sink: &(dyn Fn(Segment) + Sync),
    shared: &Shared,
) {
    platform::lower_thread_priority(false);
    let mut builder = SegmentBuilder::new(cfg.cloud);
    let mut local: Vec<Job> = Vec::with_capacity(256);
    let mut last_flush = Instant::now();

    loop {
        let job = match local.pop() {
            Some(job) => job,
            None => {
                let mut q = shared.queue.lock();
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        q.stack.clear();
                    }
                    if let Some(job) = q.stack.pop() {
                        q.active += 1;
                        break job;
                    }
                    if q.active == 0 {
                        shared.ready.notify_all();
                        drop(q);
                        if !builder.is_empty() {
                            sink(builder.freeze());
                        }
                        return;
                    }
                    if !builder.is_empty() {
                        // Pendant l'attente, ne pas retenir ce qui est déjà trouvé.
                        sink(builder.freeze());
                        last_flush = Instant::now();
                    }
                    shared.idle.fetch_add(1, Ordering::Relaxed);
                    shared.ready.wait(&mut q);
                    shared.idle.fetch_sub(1, Ordering::Relaxed);
                }
            }
        };

        // Une panique ici laisserait les autres fils attendre pour toujours.
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            visit(cfg, stats, &job, &mut builder, &mut local);
        }));
        if outcome.is_err() {
            note_error(stats, Trouble::Internal(platform::native_path(&job.path)));
            builder = SegmentBuilder::new(cfg.cloud);
        }

        if builder.len() >= SEGMENT_ENTRIES || (last_flush.elapsed() >= FLUSH_EVERY && !builder.is_empty()) {
            sink(builder.freeze());
            last_flush = Instant::now();
        }

        // Répartir le travail dès qu'un autre fil attend.
        if local.len() > 1 && shared.idle.load(Ordering::Relaxed) > 0 {
            let half = local.len() / 2;
            let mut q = shared.queue.lock();
            q.stack.extend(local.drain(..half));
            drop(q);
            shared.ready.notify_all();
        }

        if local.is_empty() {
            let mut q = shared.queue.lock();
            q.active -= 1;
            if q.active == 0 {
                shared.ready.notify_all();
            }
        } else if cancel.load(Ordering::Relaxed) {
            local.clear();
            let mut q = shared.queue.lock();
            q.active -= 1;
            if q.active == 0 {
                shared.ready.notify_all();
            }
        }
    }
}

fn note_error(stats: &WalkStats, trouble: Trouble) {
    stats.denied.fetch_add(1, Ordering::Relaxed);
    let mut errors = stats.errors.lock();
    if errors.len() < MAX_ERROR_SAMPLES {
        errors.push(trouble);
    }
}

fn visit(cfg: &WalkConfig, stats: &WalkStats, job: &Job, builder: &mut SegmentBuilder, local: &mut Vec<Job>) {
    builder.begin_dir(&job.path, job.depth);
    let mut count = 0u64;
    let path = &job.path;
    let listing = platform::list_dir(path, |item| {
        count += 1;
        builder.push(item);
        if item.is_dir && !item.is_link && job.depth < MAX_DEPTH {
            let mut child: Vec<u16> = Vec::with_capacity(path.len() + item.name.len() + 1);
            child.extend_from_slice(path);
            if child.last() != Some(&(b'\\' as u16)) {
                child.push(b'\\' as u16);
            }
            child.extend_from_slice(item.name);
            if !cfg.excluded.is_empty() {
                let folded = fold(&String::from_utf16_lossy(&child));
                if cfg.excluded.iter().any(|x| path_within(&folded, x)) {
                    return;
                }
            }
            local.push(Job { path: child.into(), depth: job.depth + 1, is_root: false });
        }
    });
    stats.entries.fetch_add(count, Ordering::Relaxed);
    stats.dirs.fetch_add(1, Ordering::Relaxed);
    if let Err(e) = listing {
        if job.is_root {
            stats.root_failed.store(true, Ordering::SeqCst);
        }
        // Pendant un parcours, un dossier peut disparaître : ce n'est pas une anomalie.
        if e.kind() != std::io::ErrorKind::NotFound {
            let path = platform::native_path(path);
            let denied = e.kind() == std::io::ErrorKind::PermissionDenied;
            note_error(stats, if denied { Trouble::Denied(path) } else { Trouble::Unreadable(path, e.to_string()) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("deep_search_walk_{tag}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(root: &Path, excluded: &[String]) -> (Vec<Segment>, WalkStats) {
        let stats = WalkStats::default();
        let cancel = AtomicBool::new(false);
        let out = Mutex::new(Vec::new());
        let roots = [root.to_owned()];
        let cfg = WalkConfig { roots: &roots, threads: 4, cloud: false, excluded };
        walk(&cfg, &stats, &cancel, &|s| out.lock().push(s));
        (out.into_inner(), stats)
    }

    fn all_names(segs: &[Segment]) -> Vec<String> {
        let mut names: Vec<String> =
            segs.iter().flat_map(|s| s.entries.iter().map(|e| s.name(e))).collect();
        names.sort();
        names
    }

    #[test]
    fn walks_nested_trees_completely() {
        let t = TempTree::new("nested");
        for i in 0..50 {
            let d = t.0.join(format!("d{i}")).join("sous");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(format!("f{i}.txt")), b"x").unwrap();
        }
        fs::write(t.0.join("racine.txt"), b"abc").unwrap();
        let (segs, stats) = run(&t.0, &[]);
        let names = all_names(&segs);
        // 50 dossiers d*, 50 « sous », 50 fichiers et un fichier racine.
        assert_eq!(names.len(), 151);
        assert_eq!(stats.entries.load(Ordering::Relaxed), 151);
        assert!(names.contains(&"racine.txt".to_owned()));
        assert!(names.contains(&"f49.txt".to_owned()));
        assert_eq!(stats.denied.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn exposes_size_date_and_paths() {
        let t = TempTree::new("meta");
        fs::write(t.0.join("Été.txt"), b"hello").unwrap();
        let (segs, _) = run(&t.0, &[]);
        let s = segs.iter().find(|s| !s.entries.is_empty()).unwrap();
        let e = &s.entries[0];
        assert_eq!(e.size, 5);
        assert!(e.mtime > 1_600_000_000);
        assert_eq!(s.full_path(0), t.0.join("Été.txt"));
    }

    #[test]
    fn excluded_folders_are_listed_but_not_entered() {
        let t = TempTree::new("excl");
        fs::create_dir_all(t.0.join("garde")).unwrap();
        fs::create_dir_all(t.0.join("ignore")).unwrap();
        fs::write(t.0.join("garde").join("a.txt"), b"").unwrap();
        fs::write(t.0.join("ignore").join("b.txt"), b"").unwrap();
        let excluded = vec![fold(&platform::index_text(&t.0.join("ignore")))];
        let names = all_names(&run(&t.0, &excluded).0);
        assert!(names.contains(&"a.txt".to_owned()));
        assert!(!names.contains(&"b.txt".to_owned()));
    }

    #[test]
    fn deep_paths_beyond_260_characters_are_reached() {
        let t = TempTree::new("deep");
        let segment = "dossier_tres_long_pour_depasser_la_limite_de_windows";
        let mut path = t.0.clone();
        for _ in 0..8 {
            path.push(segment);
            fs::create_dir(platform::exact_path(&path)).unwrap();
        }
        path.push("cible_profonde.txt");
        fs::write(platform::exact_path(&path), b"x").unwrap();
        assert!(path.as_os_str().len() > 260);

        let names = all_names(&run(&t.0, &[]).0);
        assert!(names.contains(&"cible_profonde.txt".to_owned()));
    }

    #[test]
    fn missing_root_ends_cleanly() {
        let (segs, stats) = run(Path::new(r"C:\ce_dossier_n_existe_pas_12345"), &[]);
        assert_eq!(all_names(&segs).len(), 0);
        assert_eq!(stats.denied.load(Ordering::Relaxed), 0);
        assert!(stats.root_failed.load(Ordering::Relaxed), "une racine absente doit se signaler");
    }

    #[test]
    fn a_readable_root_is_not_reported_as_failed() {
        let t = TempTree::new("rootok");
        let (_, stats) = run(&t.0, &[]);
        assert!(!stats.root_failed.load(Ordering::Relaxed));
    }

    #[test]
    fn excluding_a_folder_spares_its_lookalikes() {
        let t = TempTree::new("lookalike");
        fs::create_dir_all(t.0.join("jeux")).unwrap();
        fs::create_dir_all(t.0.join("jeux-video")).unwrap();
        fs::write(t.0.join("jeux").join("a.txt"), b"").unwrap();
        fs::write(t.0.join("jeux-video").join("b.txt"), b"").unwrap();
        let excluded = vec![fold(&platform::index_text(&t.0.join("jeux")))];
        let names = all_names(&run(&t.0, &excluded).0);
        assert!(!names.contains(&"a.txt".to_owned()));
        assert!(names.contains(&"b.txt".to_owned()), "{names:?}");
    }

    #[test]
    fn cancelling_stops_the_walk_without_hanging() {
        let t = TempTree::new("cancel");
        for i in 0..20 {
            fs::create_dir_all(t.0.join(format!("d{i}"))).unwrap();
        }
        let stats = WalkStats::default();
        let cancel = AtomicBool::new(true);
        let roots = [t.0.clone()];
        let cfg = WalkConfig { roots: &roots, threads: 8, cloud: false, excluded: &[] };
        walk(&cfg, &stats, &cancel, &|_| {});
        assert!(stats.entries.load(Ordering::Relaxed) <= 20);
    }

    #[test]
    fn links_are_recorded_but_never_followed() {
        let t = TempTree::new("link");
        let real = t.0.join("reel");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("dedans.txt"), b"").unwrap();
        let link = t.0.join("jonction");
        // Sans droits particuliers, Windows ne laisse créer que des jonctions.
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&real).output();
            if !made.unwrap().status.success() {
                return;
            }
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let names = all_names(&run(&t.0, &[]).0);
        assert!(names.contains(&"jonction".to_owned()));
        assert_eq!(names.iter().filter(|n| *n == "dedans.txt").count(), 1);
    }
}
