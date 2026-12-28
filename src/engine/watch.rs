//! Surveillance en direct d'une racine. Windows suit tout un disque d'un seul coup ; Linux
//! demande une surveillance par dossier, en nombre limité. On y suit donc ceux qui comptent,
//! d'après l'index : les dossiers personnels d'abord, jamais le système ni les caches.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use notify::event::ModifyKind;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;

use super::index::Segment;

/// Chemins signalés depuis la dernière relecture. Vrai : créé, supprimé ou renommé.
pub type Pending = Arc<Mutex<FxHashMap<PathBuf, bool>>>;

/// Au-delà, tout relire coûte moins que suivre chaque changement.
pub const MAX_PENDING_CHANGES: usize = 200_000;

pub struct Watch {
    #[cfg_attr(windows, expect(dead_code, reason = "surveille tant qu'il existe"))]
    watcher: RecommendedWatcher,
    #[cfg(target_os = "linux")]
    watched: rustc_hash::FxHashSet<PathBuf>,
}

impl Watch {
    /// Commence à surveiller `root`. `missed` devient vrai si des changements ont été perdus.
    pub fn start(root: &Path, pending: &Pending, missed: &Arc<AtomicBool>) -> Option<Watch> {
        let (pending, missed) = (pending.clone(), missed.clone());
        let on_event = move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else {
                missed.store(true, Ordering::SeqCst);
                return;
            };
            if event.need_rescan() {
                missed.store(true, Ordering::SeqCst);
            }
            // Ouvrir ou lire ne change rien ; nos propres relectures en produisent.
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let structural =
                matches!(event.kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)));
            let mut set = pending.lock();
            if set.len() >= MAX_PENDING_CHANGES {
                missed.store(true, Ordering::SeqCst);
                set.clear();
                return;
            }
            for path in event.paths {
                *set.entry(path).or_insert(false) |= structural;
            }
        };
        let config = notify::Config::default().with_follow_symlinks(false);
        Watch::over(RecommendedWatcher::new(on_event, config).ok()?, root)
    }

    #[cfg(not(target_os = "linux"))]
    fn over(mut watcher: RecommendedWatcher, root: &Path) -> Option<Watch> {
        watcher.watch(root, RecursiveMode::Recursive).ok()?;
        Some(Watch { watcher })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn follow(&mut self, _: &[Arc<Segment>], _: bool, _: SystemTime) -> Vec<PathBuf> {
        Vec::new()
    }

    #[cfg(not(target_os = "linux"))]
    pub fn forget(&mut self, _: &[PathBuf]) {}

    #[cfg(target_os = "linux")]
    fn over(mut watcher: RecommendedWatcher, root: &Path) -> Option<Watch> {
        watcher.watch(root, RecursiveMode::NonRecursive).ok()?;
        Some(Watch { watcher, watched: [root.to_owned()].into_iter().collect() })
    }

    /// Surveille les dossiers de l'index qui ne le sont pas encore. `everywhere` : même ceux
    /// des emplacements bruyants. Renvoie ceux qui ont changé depuis `since`, moment où leur
    /// lecture a commencé : personne ne les surveillait encore.
    #[cfg(target_os = "linux")]
    pub fn follow(&mut self, segments: &[Arc<Segment>], everywhere: bool, since: SystemTime) -> Vec<PathBuf> {
        use super::lexicon::NOISE_PRIOR;

        let mut wanted: Vec<(i16, u16, PathBuf)> = Vec::new();
        for seg in segments {
            for (id, d) in seg.dirs.iter().enumerate() {
                let alive = (d.first..d.first + d.count).any(|i| !seg.is_dead(i));
                // Un dossier vide n'a rien de vivant, mais on y créera peut-être un fichier.
                if (everywhere || d.prior > NOISE_PRIOR) && (alive || d.count == 0) {
                    let path = seg.exact_dir_path(id as u32);
                    if !self.watched.contains(&path) {
                        wanted.push((-d.prior, d.depth, path));
                    }
                }
            }
        }
        wanted.sort_unstable();
        wanted.dedup_by(|a, b| a.2 == b.2);
        let room = watch_budget().saturating_sub(self.watched.len());
        let mut changed = Vec::new();
        for (_, _, path) in wanted.into_iter().take(room) {
            match self.watcher.watch(&path, RecursiveMode::NonRecursive) {
                Ok(()) => {}
                Err(e) if matches!(e.kind, notify::ErrorKind::MaxFilesWatch) => break,
                // Disparu, ou interdit : rien à surveiller.
                Err(_) => continue,
            }
            // Une seconde de marge : certains volumes ne datent pas plus finement.
            let modified = std::fs::symlink_metadata(&path).and_then(|m| m.modified()).ok();
            let recent = modified.is_none_or(|m| m + std::time::Duration::from_secs(1) >= since);
            if recent {
                changed.push(path.clone());
            }
            self.watched.insert(path);
        }
        changed
    }

    /// Ces éléments ont été déplacés, supprimés ou remplacés : leurs dossiers seront à
    /// surveiller de nouveau, à leur nouvelle place.
    #[cfg(target_os = "linux")]
    pub fn forget(&mut self, moved: &[PathBuf]) {
        let lost: Vec<PathBuf> =
            self.watched.iter().filter(|w| moved.iter().any(|m| w.starts_with(m))).cloned().collect();
        for path in lost {
            let _ = self.watcher.unwatch(&path);
            self.watched.remove(&path);
        }
    }
}

/// Dossiers que l'on s'autorise à surveiller : la moitié de ce que le système accorde à
/// l'utilisateur, pour en laisser aux autres programmes.
#[cfg(target_os = "linux")]
fn watch_budget() -> usize {
    let limit = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches");
    let limit: usize = limit.ok().and_then(|t| t.trim().parse().ok()).unwrap_or(8192);
    (limit / 2).min(120_000)
}
