//! Mise à jour ciblée d'un index. On relit seulement les dossiers signalés, par la
//! surveillance de Windows ou par le journal du volume, et on ne remplace que ce qui a
//! vraiment changé. Quelques secondes suffisent, là où tout reparcourir en prend cent.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use parking_lot::Mutex;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::cache::Position;
use super::index::{DiskSize, F_DECEPTIVE, F_DIR, F_LINK, Segment, SegmentBuilder, flags_of, hash_bytes};
use super::text::{fold, path_within};
use super::walker::{self, WalkConfig, WalkStats};
use crate::platform::{self, RawItem, Volume};

/// Au-delà, tout reparcourir coûte moins que relire dossier par dossier.
const MAX_FOLDERS: usize = 60_000;
/// Taille visée d'un segment fusionné, et taille en dessous de laquelle on fusionne.
const MERGED_ENTRIES: usize = 64 * 1024;
const SMALL_SEGMENT: usize = 8 * 1024;
const MAX_SMALL_SEGMENTS: usize = 48;

/// Profondeur d'un dossier dans son volume : `C:\` vaut zéro.
pub fn depth_of(path: &Path) -> u16 {
    path.components().filter(|c| matches!(c, Component::Normal(_))).count().min(u16::MAX as usize) as u16
}

/// Même nom ou même chemin pour le système.
fn same_text(a: &[u8], b: &str) -> bool {
    a == b.as_bytes() || platform::same_path(&String::from_utf8_lossy(a), b)
}

/// Retrouve un dossier de l'index d'après son chemin.
#[derive(Default)]
pub struct FolderMap {
    /// (empreinte du chemin replié, segment, dossier), trié.
    sorted: Vec<(u64, u32, u32)>,
    recent: FxHashMap<u64, Vec<(u32, u32)>>,
}

impl FolderMap {
    pub fn build(segments: &[Arc<Segment>]) -> FolderMap {
        let mut sorted: Vec<(u64, u32, u32)> = segments
            .par_iter()
            .enumerate()
            .flat_map_iter(|(si, seg)| {
                seg.dirs.iter().enumerate().map(move |(di, d)| (d.hash, si as u32, di as u32))
            })
            .collect();
        sorted.par_sort_unstable();
        FolderMap { sorted, recent: FxHashMap::default() }
    }

    /// Ajoute un segment placé en position `si`.
    pub fn add(&mut self, si: usize, seg: &Segment) {
        for (di, d) in seg.dirs.iter().enumerate() {
            self.recent.entry(d.hash).or_default().push((si as u32, di as u32));
        }
    }

    /// Emplacements de ce dossier, un par segment qui en contient une partie.
    fn find(&self, segments: &[Arc<Segment>], path: &str) -> Vec<(u32, u32)> {
        let hash = hash_bytes(fold(path).as_bytes());
        let start = self.sorted.partition_point(|x| x.0 < hash);
        let known = self.sorted[start..].iter().take_while(|x| x.0 == hash).map(|x| (x.1, x.2));
        let recent = self.recent.get(&hash).into_iter().flatten().copied();
        known
            .chain(recent)
            .filter(|(si, di)| {
                segments.get(*si as usize).is_some_and(|seg| {
                    seg.dirs.get(*di as usize).is_some_and(|d| same_text(seg.dir_path(d).as_bytes(), path))
                })
            })
            .collect()
    }
}

/// Ce qu'il faut relire : des dossiers, dont seul le contenu direct a changé, et des
/// arborescences entières, apparues ou déplacées.
#[derive(Default, Debug)]
pub struct Changes {
    pub folders: Vec<PathBuf>,
    pub trees: Vec<PathBuf>,
}

/// Résultat d'une relecture, à appliquer d'un coup : tant qu'il ne l'est pas, l'ancien
/// index reste entier.
#[derive(Default)]
pub struct Update {
    pub added: Vec<Arc<Segment>>,
    killed: Vec<(u32, u32)>,
    /// Arborescences disparues ou remplacées.
    replaced: Vec<String>,
}

impl Update {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.killed.is_empty() && self.replaced.is_empty()
    }

    /// Retire ce qui a disparu. `segments` est la liste d'où vient cette relecture.
    pub fn retire(&self, segments: &[Arc<Segment>]) {
        for &(si, i) in &self.killed {
            segments[si as usize].kill(i);
        }
        kill_trees(segments, &self.replaced);
    }
}

/// Marque comme disparu tout ce que contiennent ces dossiers.
pub fn kill_trees(segments: &[Arc<Segment>], trees: &[String]) {
    if trees.is_empty() {
        return;
    }
    let mut wanted: FxHashMap<u64, Vec<&str>> = FxHashMap::default();
    for tree in trees {
        let tree = tree.trim_end_matches('\\');
        wanted.entry(hash_bytes(fold(tree).as_bytes())).or_default().push(tree);
    }
    segments.par_iter().for_each(|seg| {
        for d in &seg.dirs {
            let norm = seg.dir_norm(d);
            let ends = memchr::memchr_iter(b'\\', norm).chain(std::iter::once(norm.len()));
            let inside = ends.enumerate().any(|(level, end)| {
                wanted.get(&hash_bytes(&norm[..end])).is_some_and(|list| {
                    let path = seg.dir_path(d);
                    let cut = path.match_indices('\\').nth(level).map_or(path.len(), |(at, _)| at);
                    list.iter().any(|t| same_text(&path.as_bytes()[..cut], t))
                })
            });
            if inside {
                (d.first..d.first + d.count).for_each(|i| seg.kill(i));
            }
        }
    });
}

/// Conditions de lecture d'une racine.
pub struct Scope<'a> {
    pub root: &'a Path,
    pub cloud: bool,
    /// Dossiers ignorés, repliés et sans barre finale.
    pub excluded: &'a [String],
    pub threads: usize,
    pub cancel: &'a AtomicBool,
}

impl Scope<'_> {
    fn covers(&self, path: &Path) -> bool {
        if !path.starts_with(self.root) {
            return false;
        }
        let folded = fold(&platform::index_text(path));
        !self.excluded.iter().any(|x| path_within(&folded, x))
    }

    /// Répartit un travail sur plusieurs fils, chacun avec son propre état.
    fn spread<T: Send, S: Send>(&self, items: &[T], new: impl Fn() -> S + Sync, work: impl Fn(&mut S, &T) + Sync) -> Vec<S>
    where
        T: Sync,
    {
        const BATCH: usize = 16;
        let next = AtomicUsize::new(0);
        let states = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..self.threads.min(items.len().div_ceil(BATCH)) {
                scope.spawn(|| {
                    platform::lower_thread_priority(false);
                    let mut state = new();
                    loop {
                        let start = next.fetch_add(BATCH, Ordering::Relaxed);
                        if start >= items.len() || self.cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        for item in &items[start..(start + BATCH).min(items.len())] {
                            work(&mut state, item);
                        }
                    }
                    states.lock().push(state);
                });
            }
        });
        states.into_inner()
    }
}

/// Ce qu'un fil de relecture a constaté.
struct Findings {
    builder: SegmentBuilder,
    killed: Vec<(u32, u32)>,
    gone: Vec<String>,
    trees: Vec<PathBuf>,
}

struct Listed {
    name: Vec<u16>,
    attrs: u32,
    size: u64,
    mtime: u32,
    is_dir: bool,
    is_link: bool,
    disk: u64,
    id: u32,
}

impl Listed {
    fn as_item(&self) -> RawItem<'_> {
        let &Listed { ref name, attrs, size, mtime, is_dir, is_link, disk, id } = self;
        RawItem { name, attrs, size, mtime, is_dir, is_link, disk, id }
    }
}

/// Compare un dossier à ce que l'index en sait, et note les différences.
fn relist(scope: &Scope, segments: &[Arc<Segment>], map: &FolderMap, path: &Path, out: &mut Findings) {
    let wide = platform::index_wide(path);
    let mut items: Vec<Listed> = Vec::new();
    let listing = platform::list_dir(&wide, |i| {
        items.push(Listed {
            name: i.name.to_vec(),
            attrs: i.attrs,
            size: i.size,
            mtime: i.mtime,
            is_dir: i.is_dir,
            is_link: i.is_link,
            disk: i.disk,
            id: i.id,
        });
    });
    let text = platform::index_text(path);
    if let Err(e) = listing {
        // Disparu depuis : son contenu s'en va avec lui. Illisible : on garde ce qu'on sait.
        if e.kind() == std::io::ErrorKind::NotFound && path != scope.root {
            out.gone.push(text);
        }
        return;
    }

    let places = map.find(segments, &text);
    let mut known: FxHashMap<&[u8], (u32, u32)> = FxHashMap::default();
    for &(si, di) in &places {
        let seg = &segments[si as usize];
        let d = &seg.dirs[di as usize];
        for i in d.first..d.first + d.count {
            if seg.is_dead(i) {
                continue;
            }
            // Un nom qui n'est pas de l'Unicode valide n'est pas comparable : on le relit.
            let twin = if seg.exact_names.contains_key(&i) {
                Some((si, i))
            } else {
                known.insert(seg.name_bytes(&seg.entries[i as usize]), (si, i))
            };
            out.killed.extend(twin);
        }
    }

    let mut opened = false;
    for item in &items {
        let name = String::from_utf16(&item.name).ok();
        let old = name.as_ref().and_then(|n| known.remove(n.as_bytes()));
        let old_entry = old.map(|(si, i)| &segments[si as usize].entries[i as usize]);
        let same_place = old.is_some_and(|(si, i)| {
            let seg = &segments[si as usize];
            let disk = DiskSize::new(if scope.cloud { 0 } else { item.disk });
            seg.disk()[i as usize] == disk && seg.ids()[i as usize] == item.id
        });
        let was_folder = old_entry.is_some_and(|e| e.flags & F_DIR != 0 && e.flags & F_LINK == 0);
        let is_folder = item.is_dir && !item.is_link;
        if is_folder != was_folder {
            let child = path.join(platform::native_path(&item.name));
            if !is_folder {
                out.gone.push(platform::index_text(&child));
            } else if scope.covers(&child) {
                out.trees.push(child);
            }
        }
        let flags = flags_of(item.attrs, item.is_dir, item.is_link, scope.cloud);
        if let Some(e) = old_entry {
            if same_place && e.size == item.size && e.mtime == item.mtime && e.flags & !F_DECEPTIVE == flags {
                continue;
            }
        }
        out.killed.extend(old);
        if !opened {
            out.builder.begin_dir(&wide, depth_of(path));
            opened = true;
        }
        out.builder.push(&item.as_item());
    }
    for (name, (si, i)) in known {
        let e = &segments[si as usize].entries[i as usize];
        if e.flags & F_DIR != 0 && e.flags & F_LINK == 0 {
            let below = path.join(String::from_utf8_lossy(name).as_ref());
            out.gone.push(platform::index_text(&below));
        }
        out.killed.push((si, i));
    }
}

/// Vrai si `path` est l'un de ces dossiers ou se trouve dedans.
fn inside_any(path: &Path, trees: &FxHashSet<PathBuf>) -> bool {
    !trees.is_empty() && path.ancestors().any(|a| trees.contains(a))
}

/// Relit ce qui est signalé et le compare à l'index. Rien n'est encore modifié.
pub fn refresh(scope: &Scope, segments: &[Arc<Segment>], map: &FolderMap, changes: Changes) -> Update {
    let mut update = Update::default();
    // Un nom peut désigner un lien : on ne le suit jamais.
    let is_real_folder = |p: &Path| {
        let mut real = false;
        let _ = platform::stat_entry(p, |i| real = i.is_dir && !i.is_link);
        real
    };
    let mut trees: FxHashSet<PathBuf> =
        changes.trees.into_iter().filter(|p| p != scope.root && scope.covers(p) && is_real_folder(p)).collect();
    let folders: FxHashSet<PathBuf> =
        changes.folders.into_iter().filter(|p| scope.covers(p) && !inside_any(p, &trees)).collect();
    // Toucher à son contenu change aussi la date d'un dossier, notée dans son parent.
    let parents: FxHashSet<PathBuf> = folders
        .iter()
        .filter(|p| *p != scope.root)
        .filter_map(|p| p.parent().map(Path::to_owned))
        .filter(|p| !folders.contains(p) && scope.covers(p))
        .collect();

    let mut gone: Vec<String> = Vec::new();
    let mut listed: Vec<PathBuf> = folders.into_iter().chain(parents).collect();
    listed.sort_unstable();
    let new = || Findings {
        builder: SegmentBuilder::new(scope.cloud),
        killed: Vec::new(),
        gone: Vec::new(),
        trees: Vec::new(),
    };
    for mut found in scope.spread(&listed, new, |out, path| relist(scope, segments, map, path, out)) {
        if !found.builder.is_empty() {
            update.added.push(Arc::new(found.builder.freeze()));
        }
        update.killed.append(&mut found.killed);
        gone.append(&mut found.gone);
        trees.extend(found.trees);
    }

    let roots: Vec<PathBuf> =
        trees.iter().filter(|p| !p.parent().is_some_and(|up| inside_any(up, &trees))).cloned().collect();
    if !roots.is_empty() {
        let collected: Mutex<Vec<Arc<Segment>>> = Mutex::new(Vec::new());
        let cfg = WalkConfig {
            roots: &roots,
            threads: scope.threads,
            cloud: scope.cloud,
            excluded: scope.excluded,
        };
        walker::walk(&cfg, &WalkStats::default(), scope.cancel, &|seg| collected.lock().push(Arc::new(seg)));
        let roots: Vec<String> = roots.iter().map(|p| platform::index_text(p)).collect();
        // Un dossier signalé a pu être relu à part avant que son parent ne le découvre.
        kill_trees(&update.added, &roots);
        update.added.append(&mut collected.into_inner());
        update.replaced.extend(roots);
    }
    update.replaced.append(&mut gone);
    update
}

/// Pourquoi le journal ne suffit pas : il faudra tout reparcourir.
#[derive(Debug)]
pub enum Unusable {
    /// Trop ancien, recréé depuis, ou absent.
    Expired,
    TooMany,
    Failed(io::Error),
}

impl From<io::Error> for Unusable {
    fn from(e: io::Error) -> Self {
        Unusable::Failed(e)
    }
}

/// Position actuelle du journal qui couvre `root`, s'il y en a un.
pub fn position_now(root: &Path) -> Option<Position> {
    let state = Volume::open(root).ok()?.journal_state().ok()?;
    Some(Position { journal: state.id, usn: state.next })
}

/// Demande au journal ce qui a changé dans `scope` depuis `from`.
pub fn changes_since(scope: &Scope, from: Position) -> Result<(Changes, Position), Unusable> {
    let volume = Volume::open(scope.root)?;
    let state = volume.journal_state()?;
    if state.id != from.journal || from.usn < state.first || from.usn > state.next {
        return Err(Unusable::Expired);
    }
    let mut folders: FxHashSet<u64> = FxHashSet::default();
    let mut moved: FxHashSet<u64> = FxHashSet::default();
    let usn = volume.read_journal(from.journal, from.usn, |r| {
        folders.insert(r.parent);
        if r.is_dir && r.moved {
            moved.insert(r.file);
        }
        folders.len() + moved.len() <= MAX_FOLDERS && !scope.cancel.load(Ordering::Relaxed)
    })?;
    if folders.len() + moved.len() > MAX_FOLDERS {
        return Err(Unusable::TooMany);
    }

    // Un numéro sans chemin : le dossier a disparu, et celui qui le contenait est signalé.
    let locate = |ids: FxHashSet<u64>| -> Vec<PathBuf> {
        let ids: Vec<u64> = ids.into_iter().collect();
        scope
            .spread(&ids, Vec::new, |out: &mut Vec<PathBuf>, id| out.extend(volume.path_of(*id).ok()))
            .into_iter()
            .flatten()
            .collect()
    };
    let trees = locate(moved);
    // La racine elle-même a changé de place : ses chemins d'avant ne valent plus rien.
    if trees.iter().any(|t| scope.root.starts_with(t)) {
        return Err(Unusable::Expired);
    }
    Ok((Changes { folders: locate(folders), trees }, Position { journal: from.journal, usn }))
}

/// Fusionne les segments devenus trop petits ou presque vides, qui ralentissent chaque
/// recherche. `None` si l'index est déjà en bon état.
pub fn compact(segments: &[Arc<Segment>]) -> Option<Vec<Arc<Segment>>> {
    let worn = |seg: &Segment| {
        let live = seg.live_count();
        live < SMALL_SEGMENT || live * 4 < seg.entries.len() * 3
    };
    let (merge, mut keep): (Vec<Arc<Segment>>, Vec<Arc<Segment>>) = segments.iter().cloned().partition(|s| worn(s));
    if merge.len() <= MAX_SMALL_SEGMENTS {
        return None;
    }
    let mut builder = SegmentBuilder::new(false);
    for seg in merge {
        builder.append_live(&seg);
        if builder.len() >= MERGED_ENTRIES {
            keep.push(Arc::new(builder.freeze()));
        }
    }
    if !builder.is_empty() {
        keep.push(Arc::new(builder.freeze()));
    }
    Some(keep)
}

#[cfg(test)]
mod tests {
    use super::super::index::testkit::real;
    use super::*;
    use std::fs;

    struct Tree {
        root: PathBuf,
        segments: Vec<Arc<Segment>>,
        excluded: Vec<String>,
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn walk_all(root: &Path, excluded: &[String]) -> Vec<Arc<Segment>> {
        let out = Mutex::new(Vec::new());
        let roots = [root.to_owned()];
        let cfg = WalkConfig { roots: &roots, threads: 4, cloud: false, excluded };
        walker::walk(&cfg, &WalkStats::default(), &AtomicBool::new(false), &|s| out.lock().push(Arc::new(s)));
        out.into_inner()
    }

    /// Tout ce que l'index contient de vivant, sous une forme comparable.
    fn content(segments: &[Arc<Segment>]) -> Vec<(PathBuf, u64, u32, u16, u16)> {
        let mut out: Vec<_> = segments
            .iter()
            .flat_map(|s| {
                (0..s.entries.len() as u32).filter(|i| !s.is_dead(*i)).map(move |i| {
                    let e = &s.entries[i as usize];
                    (s.full_path(i), e.size, e.mtime, e.flags, s.dirs[e.dir as usize].depth)
                })
            })
            .collect();
        out.sort();
        out
    }

    impl Tree {
        fn new(tag: &str) -> Tree {
            let root = std::env::temp_dir().join(format!("deep_search_rattrapage_{tag}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            for d in ["a/b/c", "seul", "vide"] {
                fs::create_dir_all(root.join(d)).unwrap();
            }
            for f in ["a/un.txt", "a/b/deux.txt", "a/b/c/trois.txt", "seul/Été.txt", "seul/ete.txt", "racine.txt"] {
                fs::write(root.join(f), b"x").unwrap();
            }
            // La première lecture met à jour les dates que NTFS n'avait pas encore recopiées.
            walk_all(&root, &[]);
            let segments = walk_all(&root, &[]);
            Tree { root, segments, excluded: Vec::new() }
        }

        fn scope<'a>(&'a self, cancel: &'a AtomicBool) -> Scope<'a> {
            Scope { root: &self.root, cloud: false, excluded: &self.excluded, threads: 4, cancel }
        }

        fn apply(&mut self, changes: Changes) -> bool {
            let cancel = AtomicBool::new(false);
            let map = FolderMap::build(&self.segments);
            let update = refresh(&self.scope(&cancel), &self.segments, &map, changes);
            update.retire(&self.segments);
            let changed = !update.is_empty();
            self.segments.extend(update.added);
            changed
        }

        /// NTFS recopie en différé la date d'un dossier dans son parent : pour les dossiers,
        /// deux lectures du disque à la suite peuvent différer d'un instant.
        fn assert_fresh(&self) {
            let (mut ours, mut real) = (content(&self.segments), content(&walk_all(&self.root, &self.excluded)));
            for (a, b) in ours.iter_mut().zip(&mut real) {
                if a.3 & b.3 & F_DIR != 0 && a.2.abs_diff(b.2) <= 2 {
                    a.2 = b.2;
                }
            }
            assert_eq!(ours, real);
        }

        fn folders(&self, list: &[&str]) -> Changes {
            // `join("")` ajouterait une barre finale à la racine.
            let locate = |d: &&str| if d.is_empty() { self.root.clone() } else { self.root.join(d) };
            Changes { folders: list.iter().map(locate).collect(), trees: Vec::new() }
        }
    }

    #[test]
    fn an_unchanged_folder_costs_nothing() {
        let mut t = Tree::new("identique");
        let all = t.folders(&["", "a", "a/b", "a/b/c", "seul", "vide"]);
        assert!(!t.apply(all));
        t.assert_fresh();
    }

    #[test]
    fn additions_removals_and_edits_match_a_full_walk() {
        let mut t = Tree::new("modifs");
        fs::write(t.root.join("a/nouveau.txt"), b"abc").unwrap();
        fs::write(t.root.join("a/un.txt"), b"plus long").unwrap();
        fs::remove_file(t.root.join("a/b/deux.txt")).unwrap();
        let ch = t.folders(&["a", "a/b"]);
        assert!(t.apply(ch));
        t.assert_fresh();
    }

    #[test]
    fn accented_twins_do_not_erase_each_other() {
        let mut t = Tree::new("jumeaux");
        fs::write(t.root.join("seul/ete.txt"), b"autre contenu").unwrap();
        let ch = t.folders(&["seul"]);
        t.apply(ch);
        t.assert_fresh();
        let twins = content(&t.segments).iter().filter(|c| c.0.parent() == Some(&t.root.join("seul"))).count();
        assert_eq!(twins, 2);
    }

    #[test]
    fn whole_trees_come_and_go() {
        let mut t = Tree::new("arbres");
        fs::rename(t.root.join("a"), t.root.join("z")).unwrap();
        fs::create_dir_all(t.root.join("neuf/dedans")).unwrap();
        fs::write(t.root.join("neuf/dedans/f.txt"), b"x").unwrap();
        fs::remove_dir_all(t.root.join("seul")).unwrap();
        let ch = t.folders(&[""]);
        assert!(t.apply(ch));
        t.assert_fresh();
    }

    #[test]
    fn a_folder_discovered_through_its_parent_is_not_read_twice() {
        let mut t = Tree::new("decouvert");
        // Inconnus de l'index, comme sous un dossier que le parcours n'a pas pu lire : seul
        // leur contenu est signalé, et c'est la relecture du parent qui les découvre.
        fs::create_dir_all(t.root.join("neuf/fond")).unwrap();
        fs::write(t.root.join("neuf/un.txt"), b"x").unwrap();
        fs::write(t.root.join("neuf/fond/deux.txt"), b"x").unwrap();
        let folders = vec![t.root.join("neuf"), t.root.join("neuf/fond")];
        assert!(t.apply(Changes { folders: folders.clone(), trees: Vec::new() }));
        t.assert_fresh();
        assert!(!t.apply(Changes { folders, trees: Vec::new() }), "plus rien à changer");
    }

    #[test]
    fn swapped_folders_are_read_again() {
        let mut t = Tree::new("echange");
        fs::rename(t.root.join("a"), t.root.join("tmp")).unwrap();
        fs::rename(t.root.join("seul"), t.root.join("a")).unwrap();
        fs::rename(t.root.join("tmp"), t.root.join("seul")).unwrap();
        let mut ch = t.folders(&[""]);
        ch.trees = vec![t.root.join("a"), t.root.join("seul")];
        assert!(t.apply(ch));
        t.assert_fresh();
    }

    #[test]
    fn a_case_only_rename_is_seen() {
        let mut t = Tree::new("casse");
        fs::rename(t.root.join("seul"), t.root.join("SEUL")).unwrap();
        let ch = t.folders(&[""]);
        assert!(t.apply(ch));
        t.assert_fresh();
    }

    #[test]
    fn excluded_and_outside_folders_are_left_alone() {
        let mut t = Tree::new("exclus");
        t.excluded = vec![fold(&platform::index_text(&t.root.join("seul")))];
        fs::write(t.root.join("seul/secret.txt"), b"x").unwrap();
        let mut ch = t.folders(&["seul"]);
        ch.folders.push(real("C:\\Windows"));
        ch.trees.push(real("C:\\Windows"));
        t.apply(ch);
        assert!(!content(&t.segments).iter().any(|c| c.0.ends_with("secret.txt") || c.0.starts_with(real("C:\\Windows"))));
    }

    #[test]
    fn the_journal_brings_an_old_index_up_to_date() {
        let mut t = Tree::new("journal");
        // Tous les volumes n'ont pas de journal : ce test ne vaut que là où il y en a un.
        let Some(before) = position_now(&t.root) else { return };
        t.segments = walk_all(&t.root, &[]);

        fs::rename(t.root.join("a/b"), t.root.join("deplace")).unwrap();
        fs::create_dir_all(t.root.join("a/b")).unwrap();
        fs::write(t.root.join("a/b/remplacant.txt"), b"x").unwrap();
        fs::write(t.root.join("racine.txt"), b"beaucoup plus long").unwrap();
        fs::remove_dir_all(t.root.join("seul")).unwrap();
        fs::create_dir_all(t.root.join("x/y/z")).unwrap();
        fs::write(t.root.join("x/y/z/fond.txt"), b"x").unwrap();

        let cancel = AtomicBool::new(false);
        let (changes, after) = changes_since(&t.scope(&cancel), before).unwrap();
        assert!(after.usn > before.usn);
        assert!(t.apply(changes));
        t.assert_fresh();

        // Repartir de la nouvelle position ne trouve plus rien à changer ici.
        let (changes, _) = changes_since(&t.scope(&cancel), after).unwrap();
        assert!(!t.apply(changes));
        // Un journal recréé, ou une position impossible, impose un parcours complet.
        let other = Position { journal: before.journal ^ 1, ..before };
        assert!(matches!(changes_since(&t.scope(&cancel), other), Err(Unusable::Expired)));
        let future = Position { usn: i64::MAX, ..before };
        assert!(matches!(changes_since(&t.scope(&cancel), future), Err(Unusable::Expired)));
    }

    #[test]
    fn compaction_keeps_every_living_entry() {
        let mut t = Tree::new("fusion");
        for i in 0..MAX_SMALL_SEGMENTS + 5 {
            fs::write(t.root.join(format!("vide/f{i}.txt")), b"x").unwrap();
            let ch = t.folders(&["vide"]);
            t.apply(ch);
        }
        let before = content(&t.segments);
        let packed = compact(&t.segments).expect("beaucoup de petits segments");
        assert_eq!(packed.len(), 1);
        assert_eq!(content(&packed), before);
        assert!(compact(&packed).is_none());
    }
}
