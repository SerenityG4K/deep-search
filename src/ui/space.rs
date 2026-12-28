//! Préparation de la vue « Espace » sur un fil dédié : l'arbre des tailles, le contenu du
//! dossier affiché et sa carte. L'interface ne reçoit que du prêt à dessiner.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::Vec2;
use rustc_hash::FxHashMap;

use super::theme::{SHADES, Shade};
use super::treemap::{Map, Mapper};
use crate::engine::index::hash_bytes;
use crate::engine::search::Snapshot;
use crate::engine::space::{EVERYTHING, Extension, ExtensionSum, NodeId, Row, SpaceTree, Survey};
use crate::platform::{self, VolumeSpace};

/// Longueur de la liste des plus gros fichiers.
const LARGEST: usize = 500;

pub struct SpaceJob {
    /// Change avec le dossier demandé, l'index ou le mode, mais pas avec la taille de la carte.
    pub epoch: u64,
    pub snapshot: Arc<Snapshot>,
    pub roots: Vec<PathBuf>,
    /// Un emplacement n'est pas encore lu, ou pas jusqu'au bout.
    pub partial: bool,
    /// `None` : tous les emplacements réunis.
    pub folder: Option<PathBuf>,
    pub with_online: bool,
    pub area: Vec2,
    pub scale: f32,
}

/// Couleur de chaque extension. Elle se décide d'après tous les emplacements réunis, pour
/// rester la même d'un dossier à l'autre.
#[derive(Default)]
pub struct Shades {
    own: FxHashMap<Extension, u8>,
}

impl Shades {
    /// Attribue les teintes aux plus encombrantes. Celles qui en avaient une la gardent : une
    /// actualisation ne repeint pas la carte.
    fn next(&self, ranking: &[ExtensionSum]) -> Shades {
        let leaders = &ranking[..ranking.len().min(SHADES)];
        let mut own: FxHashMap<Extension, u8> =
            leaders.iter().filter_map(|x| self.own.get(&x.ext).map(|slot| (x.ext, *slot))).collect();
        let mut taken = [false; SHADES];
        own.values().for_each(|slot| taken[*slot as usize] = true);
        let mut free = (0..SHADES as u8).filter(|slot| !taken[*slot as usize]);
        for x in leaders {
            if !own.contains_key(&x.ext) {
                own.extend(free.next().map(|slot| (x.ext, slot)));
            }
        }
        Shades { own }
    }

    pub fn of(&self, ext: Extension) -> Shade {
        match self.own.get(&ext) {
            Some(slot) => Shade::Own(*slot),
            None => Shade::Soft((hash_bytes(ext.text().as_bytes()) % SHADES as u64) as u8),
        }
    }
}

/// Contenu d'un dossier, tel qu'affiché.
pub struct Folder {
    pub tree: Arc<SpaceTree>,
    pub node: NodeId,
    pub with_online: bool,
    pub rows: Vec<Row>,
    pub survey: Survey,
    pub shades: Arc<Shades>,
}

/// Ce que le fil garde d'une demande à l'autre.
#[derive(Default)]
struct Kept {
    folder: Option<Arc<Folder>>,
    /// Survit à la fermeture de la vue : rouvrir ne change pas les couleurs.
    shades: Arc<Shades>,
    /// Ces couleurs datent d'une lecture inachevée.
    partial: bool,
}

pub struct SpaceView {
    pub epoch: u64,
    pub folder: Arc<Folder>,
    pub map: Arc<Map>,
}

enum Order {
    Show(SpaceJob),
    Volumes(Vec<PathBuf>),
    /// La vue est fermée : rendre la mémoire.
    Forget,
}

pub enum Answer {
    Ready(SpaceView),
    Volumes(Vec<(PathBuf, VolumeSpace)>),
    Failed { epoch: u64 },
}

pub struct SpaceWorker {
    orders: Sender<Order>,
    volume_orders: Sender<Order>,
    answers: Receiver<Answer>,
}

impl SpaceWorker {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> SpaceWorker {
        let (tx, orders) = unbounded::<Order>();
        let (volume_tx, volume_orders) = unbounded::<Order>();
        let (answer_tx, answers) = unbounded();
        let (sender, waker) = (answer_tx.clone(), wake.clone());
        let _ = std::thread::Builder::new().name("espace".into()).spawn(move || {
            let mut kept = Kept::default();
            while let Ok(mut order) = orders.recv() {
                // Pendant un redimensionnement, seule la dernière taille compte.
                while let Ok(newer) = orders.try_recv() {
                    order = newer;
                }
                let job = match order {
                    Order::Show(job) => job,
                    _ => {
                        kept.folder = None;
                        continue;
                    }
                };
                let epoch = job.epoch;
                let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| prepare(job, &mut kept)));
                let answer = made.map_or(Answer::Failed { epoch }, Answer::Ready);
                if sender.send(answer).is_err() {
                    return;
                }
                waker();
            }
        });
        // À part : un disque endormi met des secondes à répondre, la carte n'a pas à l'attendre.
        let _ = std::thread::Builder::new().name("volumes".into()).spawn(move || {
            while let Ok(order) = volume_orders.recv() {
                let Order::Volumes(roots) = order else { continue };
                let found = roots.into_iter().filter_map(|r| platform::volume_space(&r).map(|v| (r, v))).collect();
                if answer_tx.send(Answer::Volumes(found)).is_err() {
                    return;
                }
                wake();
            }
        });
        SpaceWorker { orders: tx, volume_orders: volume_tx, answers }
    }

    pub fn show(&self, job: SpaceJob) {
        let _ = self.orders.send(Order::Show(job));
    }

    pub fn ask_volumes(&self, roots: Vec<PathBuf>) {
        let _ = self.volume_orders.send(Order::Volumes(roots));
    }

    pub fn forget(&self) {
        let _ = self.orders.send(Order::Forget);
    }

    pub fn poll(&self) -> Option<Answer> {
        self.answers.try_recv().ok()
    }
}

fn prepare(job: SpaceJob, kept: &mut Kept) -> SpaceView {
    let previous = kept.folder.take();
    let mut overall = None;
    let tree = match &previous {
        Some(f) if f.tree.covers(&job.snapshot, &job.roots) => f.tree.clone(),
        _ => {
            let tree = Arc::new(SpaceTree::build(job.snapshot, &job.roots));
            // Un disque lu avant l'autre aurait pris les teintes les plus distinctes : une fois
            // tout lu, elles sont redistribuées, puis ne changent plus.
            if std::mem::replace(&mut kept.partial, job.partial) && !job.partial {
                kept.shades = Arc::default();
            }
            let survey = tree.survey(EVERYTHING, false, LARGEST);
            kept.shades = Arc::new(kept.shades.next(&survey.extensions));
            overall = Some(survey);
            tree
        }
    };
    let node = locate(&tree, job.folder.as_deref());
    // Vue d'ensemble : le relevé qui vient de classer les extensions sert tel quel.
    let is_whole = node == EVERYTHING || (tree.is_root(node) && tree.subfolders(EVERYTHING).nth(1).is_none());
    let overall = overall.filter(|_| is_whole && !job.with_online);
    let folder = match previous {
        Some(f) if Arc::ptr_eq(&f.tree, &tree) && f.node == node && f.with_online == job.with_online => f,
        _ => Arc::new(Folder {
            rows: tree.rows(node, job.with_online),
            survey: overall.unwrap_or_else(|| tree.survey(node, job.with_online, LARGEST)),
            tree,
            node,
            with_online: job.with_online,
            shades: kept.shades.clone(),
        }),
    };
    let mapper = Mapper { tree: &folder.tree, with_online: folder.with_online, scale: job.scale };
    let map = Arc::new(mapper.map(folder.node, job.area));
    kept.folder = Some(folder.clone());
    SpaceView { epoch: job.epoch, folder, map }
}

/// Le dossier demandé, ou le plus proche qui existe encore. Avec un seul emplacement, le
/// niveau qui les réunit tous n'apprendrait rien.
fn locate(tree: &SpaceTree, folder: Option<&Path>) -> NodeId {
    let node = folder.map_or(EVERYTHING, |f| tree.find_nearest(f));
    if node != EVERYTHING {
        return node;
    }
    let mut places = tree.subfolders(EVERYTHING);
    match (places.next(), places.next()) {
        (Some(only), None) => only,
        _ => EVERYTHING,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::index::testkit::{real, segment};

    fn snapshot(version: u64) -> Arc<Snapshot> {
        let c = segment(&[(r"C:\jeux", "a.pak", 5 << 20, 0), (r"C:\jeux\niveaux", "b.pak", 3 << 20, 0)]);
        let d = segment(&[(r"D:\films", "c.mkv", 9 << 20, 0)]);
        Arc::new(Snapshot { segments: vec![Arc::new(c), Arc::new(d)], version, ..Snapshot::empty() })
    }

    fn job(snapshot: &Arc<Snapshot>, roots: &[&str], folder: Option<&str>) -> SpaceJob {
        SpaceJob {
            epoch: 1,
            snapshot: snapshot.clone(),
            roots: roots.iter().map(|r| real(r)).collect(),
            partial: false,
            folder: folder.map(real),
            with_online: false,
            area: egui::vec2(300.0, 200.0),
            scale: 1.0,
        }
    }

    #[test]
    fn one_place_opens_on_itself_and_several_on_their_sum() {
        let s = snapshot(1);
        let one = prepare(job(&s, &[r"C:\"], None), &mut Kept::default());
        assert_eq!(one.folder.tree.path(one.folder.node), real(r"C:\"));
        let two = prepare(job(&s, &[r"C:\", r"D:\"], None), &mut Kept::default());
        assert_eq!(two.folder.node, EVERYTHING);
        assert_eq!(two.folder.rows.len(), 2);
    }

    #[test]
    fn a_deleted_folder_falls_back_to_its_closest_ancestor() {
        let s = snapshot(1);
        let v = prepare(job(&s, &[r"C:\", r"D:\"], Some(r"C:\jeux\disparu\plus loin")), &mut Kept::default());
        assert_eq!(v.folder.tree.path(v.folder.node), real(r"C:\jeux"));
    }

    #[test]
    fn an_extension_keeps_its_color_everywhere_and_after_a_refresh() {
        let sum = |name: &str, size| {
            let ext = Extension::new(name.as_bytes());
            ExtensionSum { ext, family: crate::engine::space::Family::Other, size, files: 1 }
        };
        let of = |s: &Shades, name: &str| s.of(Extension::new(name.as_bytes()));
        let first = Shades::default().next(&[sum("pak", 9), sum("mp4", 5), sum("", 2)]);
        assert_eq!((of(&first, "pak"), of(&first, "mp4"), of(&first, "")), (Shade::Own(0), Shade::Own(1), Shade::Own(2)));
        assert!(matches!(of(&first, "zip"), Shade::Soft(_)));
        // Une nouvelle venue prend une place libre, même si elle passe en tête.
        let second = first.next(&[sum("zip", 20), sum("mp4", 10), sum("pak", 9)]);
        assert_eq!((of(&second, "pak"), of(&second, "mp4"), of(&second, "zip")), (Shade::Own(0), Shade::Own(1), Shade::Own(2)));
        // Jamais deux extensions pour une même teinte.
        let many: Vec<_> = (0..200).map(|i| sum(&format!("x{i}"), 1000 - i)).collect();
        let mut slots: Vec<u8> = second.next(&many).own.into_values().collect();
        slots.sort_unstable();
        assert_eq!(slots, (0..SHADES as u8).collect::<Vec<_>>());

        // Dans un dossier, la couleur reste celle de l'ensemble.
        let s = snapshot(1);
        let mut kept = Kept::default();
        let all = prepare(job(&s, &[r"C:\", r"D:\"], None), &mut kept);
        let inside = prepare(job(&s, &[r"C:\", r"D:\"], Some(r"C:\jeux")), &mut kept);
        assert_eq!(of(&all.folder.shades, "mkv"), Shade::Own(0));
        assert_eq!(of(&inside.folder.shades, "pak"), of(&all.folder.shades, "pak"));
    }

    #[test]
    fn colors_settle_once_every_place_has_been_read() {
        let of = |v: &SpaceView, name: &str| v.folder.shades.of(Extension::new(name.as_bytes()));
        let s = snapshot(1);
        let mut kept = Kept::default();
        // C: seul d'abord, D: et son film bien plus lourd ensuite.
        let early = prepare(SpaceJob { partial: true, ..job(&s, &[r"C:\"], None) }, &mut kept);
        assert_eq!(of(&early, "pak"), Shade::Own(0));
        let whole = prepare(job(&s, &[r"C:\", r"D:\"], None), &mut kept);
        assert_eq!(of(&whole, "mkv"), Shade::Own(0));
        // Ensuite, retirer puis remettre un emplacement ne redistribue rien.
        let pak = of(&whole, "pak");
        assert_eq!(of(&prepare(job(&s, &[r"C:\"], None), &mut kept), "pak"), pak);
        assert_eq!(of(&prepare(job(&s, &[r"C:\", r"D:\"], None), &mut kept), "pak"), pak);
    }

    #[test]
    fn only_what_changed_is_computed_again() {
        let s = snapshot(1);
        let mut kept = Kept::default();
        let first = prepare(job(&s, &[r"C:\", r"D:\"], None), &mut kept);
        let resized = prepare(SpaceJob { area: egui::vec2(400.0, 300.0), ..job(&s, &[r"C:\", r"D:\"], None) }, &mut kept);
        assert!(Arc::ptr_eq(&first.folder, &resized.folder), "changer de taille ne recalcule que la carte");
        assert_eq!(resized.map.size, egui::vec2(400.0, 300.0));
        let entered = prepare(job(&s, &[r"C:\", r"D:\"], Some(r"C:\jeux")), &mut kept);
        assert!(Arc::ptr_eq(&first.folder.tree, &entered.folder.tree), "entrer dans un dossier garde l'arbre");
        let fewer = prepare(job(&s, &[r"C:\"], Some(r"C:\jeux")), &mut kept);
        assert!(!Arc::ptr_eq(&entered.folder.tree, &fewer.folder.tree), "un lecteur de moins change l'arbre");
        let newer = prepare(job(&snapshot(2), &[r"C:\"], Some(r"C:\jeux")), &mut kept);
        assert!(!Arc::ptr_eq(&fewer.folder.tree, &newer.folder.tree), "un index plus récent change l'arbre");
    }
}
