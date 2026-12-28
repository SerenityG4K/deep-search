//! Place occupée sur les disques, calculée d'après l'index, sans relire les disques.
//!
//! Chaque dossier reçoit la somme de ce qu'il contient, sous-dossiers compris. Un fichier qui
//! porte plusieurs noms (liens physiques, nombreux dans Windows) ne compte qu'une fois, et
//! les fichiers restés en ligne sont comptés à part : ils ne prennent rien sur le disque.

use std::cmp::Reverse;
use std::ops::{AddAssign, Range};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::index::{DirRec, Entry, F_CLOUD, F_DIR, F_LINK, Segment, hash_bytes};
use super::lexicon::Kind;
use super::search::Snapshot;
use super::text::fold;
use crate::platform::{index_text, path_key, same_path};
use crate::t;

/// Grandes familles de la carte : assez peu pour que leurs couleurs restent distinctes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Family {
    Media = 0,
    Images,
    Documents,
    Archives,
    Programs,
    Other,
}

impl Family {
    pub const ALL: [Family; 6] =
        [Family::Media, Family::Images, Family::Documents, Family::Archives, Family::Programs, Family::Other];

    pub fn of(kind: Kind, ext: &[u8]) -> Family {
        match kind {
            // Les gros fichiers de données des jeux : ils appartiennent à un programme.
            Kind::Other if is_program_data(ext) => Family::Programs,
            // Cinématiques de jeux : ce sont des vidéos.
            Kind::Other if matches!(ext, b"bk2" | b"bik" | b"usm") => Family::Media,
            Kind::Video | Kind::Audio => Family::Media,
            Kind::Image => Family::Images,
            Kind::Document | Kind::Pdf | Kind::Spreadsheet | Kind::Presentation | Kind::Text => Family::Documents,
            Kind::Archive => Family::Archives,
            Kind::Executable | Kind::System | Kind::Shortcut | Kind::Font => Family::Programs,
            Kind::Code | Kind::Database | Kind::Folder | Kind::Other => Family::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Family::Media => t!("Vidéos et sons", "Videos and sounds"),
            Family::Images => t!("Images", "Images"),
            Family::Documents => t!("Documents", "Documents"),
            Family::Archives => t!("Archives", "Archives"),
            Family::Programs => t!("Programmes et jeux", "Programs and games"),
            Family::Other => t!("Autres fichiers", "Other files"),
        }
    }
}

fn is_program_data(ext: &[u8]) -> bool {
    matches!(
        ext,
        b"ucas" | b"utoc" | b"rpf" | b"minizip" | b"vpk" | b"bsa" | b"ba2" | b"pck" | b"assets" | b"ress" | b"bundle"
            | b"wad" | b"forge" | b"arc" | b"archive" | b"rpkg" | b"bank" | b"wem" | b"bdt" | b"dcx" | b"txp" | b"ttpf"
            | b"w3speech" | b"mca" | b"rbxl" | b"nsp" | b"nsz" | b"xci" | b"nup" | b"nca" | b"3ds" | b"cia" | b"xvc"
            | b"msixvc" | b"whl" | b"node" | b"so" | b"dylib" | b"rlib" | b"rmeta"
    )
}

/// Ce que pèse un ensemble de fichiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Weight {
    /// Place réellement occupée sur le disque.
    pub disk: u64,
    /// Taille des fichiers qui ne sont qu'en ligne.
    pub online: u64,
    pub files: u64,
    pub folders: u64,
}

impl Weight {
    /// Taille à montrer, avec ou sans ce qui n'est qu'en ligne.
    #[inline]
    pub fn size(&self, with_online: bool) -> u64 {
        if with_online { self.disk.saturating_add(self.online) } else { self.disk }
    }
}

impl AddAssign for Weight {
    fn add_assign(&mut self, o: Weight) {
        self.disk = self.disk.saturating_add(o.disk);
        self.online = self.online.saturating_add(o.online);
        self.files += o.files;
        self.folders += o.folders;
    }
}

pub type NodeId = u32;

/// Le nœud qui réunit tous les emplacements indexés.
pub const EVERYTHING: NodeId = 0;

struct Node {
    parent: NodeId,
    /// Premier nœud après ses descendants : un dossier et son contenu se suivent.
    end: NodeId,
    /// Ses morceaux dans l'index : un dossier modifié en direct s'étale sur plusieurs segments.
    parts: Range<u32>,
    total: Weight,
    /// Emplacement choisi dans les réglages, plutôt que dossier d'un autre.
    root: Option<u32>,
}

/// Un fichier de l'index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileRef {
    pub seg: u32,
    pub idx: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    Folder(NodeId),
    File(FileRef),
}

/// Une ligne de la liste, ou une case de la carte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub item: Item,
    pub size: u64,
}

pub struct SpaceTree {
    snapshot: Arc<Snapshot>,
    roots: Vec<PathBuf>,
    nodes: Vec<Node>,
    parts: Vec<(u32, u32)>,
    /// Par segment : ce qui avait déjà disparu à la construction. L'index, lui, continue de
    /// vivre : sans cette copie, un fichier supprimé quitterait les listes mais pas les sommes.
    dead: Vec<Vec<u64>>,
    /// Par segment : les noms de trop d'un fichier déjà compté ailleurs.
    twins: Vec<Vec<u64>>,
    /// (empreinte du chemin replié, nœud), trié.
    by_hash: Vec<(u64, NodeId)>,
}

/// Longueur du chemin du dossier parent. Celui d'un lecteur garde sa barre : `C:\`, ou `\`
/// sous Linux.
fn parent_len(path: &[u8]) -> Option<usize> {
    let cut = memchr::memrchr(b'\\', path)?;
    if cut + 1 == path.len() {
        return None;
    }
    Some(if cut == 0 || path[cut - 1] == b':' { cut + 1 } else { cut })
}

/// Volume d'un chemin replié : sa lettre, ou les deux premiers noms d'un partage réseau.
fn volume_of(norm: &[u8]) -> u64 {
    let end = if norm.starts_with(br"\\") {
        memchr::memchr_iter(b'\\', &norm[2..]).nth(1).map_or(norm.len(), |p| p + 2)
    } else if norm.starts_with(br"\") {
        // Sous Linux, le volume est déjà mêlé au numéro de chaque fichier.
        1
    } else {
        norm.len().min(2)
    };
    hash_bytes(&norm[..end])
}

/// Un dossier de l'index avant d'être rangé dans l'arbre.
struct Found {
    hash: u64,
    seg: u32,
    dir: u32,
}

impl SpaceTree {
    /// Range tous les dossiers de l'index sous ces emplacements et additionne ce qu'ils
    /// contiennent.
    pub fn build(snapshot: Arc<Snapshot>, roots: &[PathBuf]) -> SpaceTree {
        let segments = &snapshot.segments;
        let dead: Vec<Vec<u64>> = segments
            .par_iter()
            .map(|seg| (0..seg.entries.len().div_ceil(64)).map(|word| seg.dead_word(word)).collect())
            .collect();
        let twins = find_twins(segments, &dead);

        // Ce que chaque dossier contient directement. Ceux qui n'ont plus rien de vivant ont
        // disparu, ou sont vides : ils n'occupent rien.
        let own: Vec<Vec<Option<Weight>>> = segments
            .par_iter()
            .zip(&twins)
            .zip(&dead)
            .map(|((seg, twins), dead)| seg.dirs.iter().map(|d| weigh(seg, d, twins, dead)).collect())
            .collect();
        let mut found: Vec<Found> = segments
            .par_iter()
            .enumerate()
            .flat_map_iter(|(si, seg)| {
                let own = &own[si];
                let alive = move |di: &usize| own[*di].is_some();
                (0..seg.dirs.len())
                    .filter(alive)
                    .map(move |di| Found { hash: seg.dirs[di].hash, seg: si as u32, dir: di as u32 })
            })
            .collect();
        found.par_sort_unstable_by_key(|f| (f.hash, f.seg, f.dir));

        // Un brouillon par dossier : les morceaux d'un même chemin se suivent.
        let path_of = |f: &Found| {
            let seg = &segments[f.seg as usize];
            seg.dir_path(&seg.dirs[f.dir as usize])
        };
        let mut drafts: Vec<Draft> = Vec::with_capacity(found.len() + roots.len());
        let mut at = 0;
        while at < found.len() {
            let len = found[at..].iter().take_while(|f| f.hash == found[at].hash).count();
            let run = &mut found[at..at + len];
            if len > 1 {
                // Des chemins qui ne diffèrent que par les accents ont la même empreinte.
                run.sort_by_cached_key(|f| (path_key(&path_of(f)).into_owned(), f.seg, f.dir));
            }
            let mut start = at;
            for i in at + 1..=at + len {
                if i == at + len || !same_path(&path_of(&found[start]), &path_of(&found[i])) {
                    drafts.push(Draft { hash: found[at].hash, parts: start as u32..i as u32, root: None });
                    start = i;
                }
            }
            at += len;
        }

        // Les emplacements choisis existent toujours, même si leur contenu arrive encore.
        for (ri, root) in roots.iter().enumerate() {
            let text = index_text(root);
            let hash = hash_bytes(fold(&text).as_bytes());
            let from = drafts.partition_point(|d| d.hash < hash);
            let known = drafts[from..]
                .iter()
                .take_while(|d| d.hash == hash)
                .position(|d| d.parts.start == d.parts.end || same_path(&path_of(&found[d.parts.start as usize]), &text));
            match known {
                Some(i) => drafts[from + i].root = Some(ri as u32),
                None => drafts.insert(from, Draft { hash, parts: 0..0, root: Some(ri as u32) }),
            }
        }

        // Le dossier parent, retrouvé par l'empreinte du chemin raccourci. S'il manque encore
        // (parcours en cours), le plus proche ancêtre connu recueille ses enfants.
        let parents: Vec<Option<u32>> = drafts
            .par_iter()
            .map(|draft| {
                if draft.root.is_some() {
                    return None;
                }
                let first = &found[draft.parts.start as usize];
                let seg = &segments[first.seg as usize];
                let d = &seg.dirs[first.dir as usize];
                let norm = seg.dir_norm(d);
                let text = seg.dir_path(d);
                let (mut norm_len, mut text_len) = (norm.len(), text.len());
                while let Some(shorter) = parent_len(&norm[..norm_len]) {
                    norm_len = shorter;
                    text_len = parent_len(&text.as_bytes()[..text_len]).unwrap_or(0);
                    let hash = hash_bytes(&norm[..norm_len]);
                    let from = drafts.partition_point(|x| x.hash < hash);
                    let same = drafts[from..].iter().take_while(|x| x.hash == hash).count();
                    let matches = |x: &Draft| match x.root {
                        Some(ri) => same_path(&index_text(&roots[ri as usize]), &text[..text_len]),
                        None => same_path(&path_of(&found[x.parts.start as usize]), &text[..text_len]),
                    };
                    match same {
                        0 => {}
                        1 => return Some(from as u32),
                        _ => {
                            if let Some(i) = drafts[from..from + same].iter().position(matches) {
                                return Some((from + i) as u32);
                            }
                        }
                    }
                }
                None
            })
            .collect();

        let mut tree = SpaceTree {
            snapshot: Arc::clone(&snapshot),
            roots: roots.to_vec(),
            nodes: Vec::with_capacity(drafts.len() + 1),
            parts: found.iter().map(|f| (f.seg, f.dir)).collect(),
            dead,
            twins,
            by_hash: Vec::with_capacity(drafts.len()),
        };
        tree.arrange(&drafts, &parents, &own);
        tree
    }

    /// Range les dossiers de façon qu'un dossier soit suivi de tout ce qu'il contient, puis
    /// fait remonter les sommes.
    fn arrange(&mut self, drafts: &[Draft], parents: &[Option<u32>], own: &[Vec<Option<Weight>>]) {
        // Enfants de chaque brouillon, dans un seul tableau.
        let mut starts = vec![0u32; drafts.len() + 1];
        let mut tops: Vec<u32> = Vec::new();
        for (i, parent) in parents.iter().enumerate() {
            match parent {
                Some(p) => starts[*p as usize + 1] += 1,
                // Hors de tout emplacement choisi : un reste d'une racine désactivée.
                None if drafts[i].root.is_some() => tops.push(i as u32),
                None => {}
            }
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut next = starts.clone();
        let mut children = vec![0u32; *starts.last().unwrap_or(&0) as usize];
        for (i, parent) in parents.iter().enumerate() {
            if let Some(p) = parent {
                children[next[*p as usize] as usize] = i as u32;
                next[*p as usize] += 1;
            }
        }
        tops.sort_unstable_by_key(|i| Reverse(drafts[*i as usize].root));

        self.nodes.push(Node { parent: 0, end: 0, parts: 0..0, total: Weight::default(), root: None });
        // Un dossier ne peut avoir qu'un parent plus court que lui : aucun cycle possible.
        let mut stack: Vec<(u32, NodeId)> = tops.into_iter().map(|i| (i, EVERYTHING)).collect();
        while let Some((i, parent)) = stack.pop() {
            let id = self.nodes.len() as NodeId;
            let draft = &drafts[i as usize];
            let mut total = Weight::default();
            for &(seg, dir) in &self.parts[draft.parts.start as usize..draft.parts.end as usize] {
                total += own[seg as usize][dir as usize].unwrap_or_default();
            }
            self.nodes.push(Node { parent, end: 0, parts: draft.parts.clone(), total, root: draft.root });
            self.by_hash.push((draft.hash, id));
            let range = starts[i as usize] as usize..starts[i as usize + 1] as usize;
            stack.extend(children[range].iter().map(|c| (*c, id)));
        }
        for id in (0..self.nodes.len()).rev() {
            if self.nodes[id].end == 0 {
                self.nodes[id].end = id as NodeId + 1;
            }
            if id > 0 {
                let (end, total, parent) = (self.nodes[id].end, self.nodes[id].total, self.nodes[id].parent as usize);
                self.nodes[parent].total += total;
                self.nodes[parent].end = self.nodes[parent].end.max(end);
            }
        }
        self.by_hash.par_sort_unstable();
    }

    pub fn version(&self) -> u64 {
        self.snapshot.version
    }

    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.snapshot
    }

    /// Vrai si cet arbre est déjà celui de cet index et de ces emplacements.
    pub fn covers(&self, snapshot: &Snapshot, roots: &[PathBuf]) -> bool {
        self.snapshot.version == snapshot.version && self.roots == roots
    }

    pub fn total(&self, node: NodeId) -> Weight {
        self.nodes[node as usize].total
    }

    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        (node != EVERYTHING).then(|| self.nodes[node as usize].parent)
    }

    /// Vrai pour un emplacement choisi dans les réglages : un lecteur, le plus souvent.
    pub fn is_root(&self, node: NodeId) -> bool {
        self.nodes[node as usize].root.is_some()
    }

    /// L'emplacement auquel appartient ce dossier.
    pub fn root_of(&self, node: NodeId) -> Option<&Path> {
        let mut at = node;
        while at != EVERYTHING {
            let n = &self.nodes[at as usize];
            if let Some(ri) = n.root {
                return Some(&self.roots[ri as usize]);
            }
            at = n.parent;
        }
        None
    }

    pub fn path(&self, node: NodeId) -> PathBuf {
        let n = &self.nodes[node as usize];
        if let Some(ri) = n.root {
            return self.roots[ri as usize].clone();
        }
        let Some(&(seg, dir)) = self.parts.get(n.parts.start as usize).filter(|_| !n.parts.is_empty()) else {
            return PathBuf::new();
        };
        let seg = &self.snapshot.segments[seg as usize];
        seg.exact_dir_path(dir)
    }

    /// Dernier composant du chemin, ou l'emplacement entier pour une racine.
    pub fn name(&self, node: NodeId) -> String {
        let path = self.path(node);
        match path.file_name() {
            Some(name) if !self.is_root(node) => name.to_string_lossy().into_owned(),
            _ => path.to_string_lossy().into_owned(),
        }
    }

    pub fn find(&self, path: &Path) -> Option<NodeId> {
        self.find_text(&index_text(path))
    }

    /// Dossier dont voici le chemin, sous la forme de l'index.
    fn find_text(&self, text: &str) -> Option<NodeId> {
        let hash = hash_bytes(fold(text).as_bytes());
        let from = self.by_hash.partition_point(|x| x.0 < hash);
        self.by_hash[from..]
            .iter()
            .take_while(|x| x.0 == hash)
            .map(|x| x.1)
            .find(|id| same_path(&index_text(&self.path(*id)), text))
    }

    /// Le dossier demandé, sinon le plus proche qui existe encore.
    pub fn find_nearest(&self, path: &Path) -> NodeId {
        let mut text = index_text(path);
        loop {
            if let Some(id) = self.find_text(&text) {
                return id;
            }
            match parent_len(text.as_bytes()) {
                Some(len) => text.truncate(len),
                None => return EVERYTHING,
            }
        }
    }

    /// Dossier où ce fichier est rangé.
    pub fn folder_of(&self, file: FileRef) -> Option<NodeId> {
        let (seg, e) = self.entry(file);
        self.find_text(&seg.dir_path(&seg.dirs[e.dir as usize]))
    }

    pub fn find_file(&self, path: &Path) -> Option<FileRef> {
        let wanted = index_text(path);
        let folder = self.find_text(&wanted[..parent_len(wanted.as_bytes())?])?;
        let mut files = self.files(folder, false);
        files.find(|(f, _)| same_path(&index_text(&self.file_path(*f)), &wanted)).map(|(f, _)| f)
    }

    /// L'élément rangé directement dans `node` qui contient celui-ci, ou qui l'est.
    pub fn branch(&self, node: NodeId, item: Item) -> Option<Item> {
        let mut at = match item {
            Item::Folder(id) => id,
            Item::File(file) => match self.folder_of(file)? {
                folder if folder == node => return Some(item),
                folder => folder,
            },
        };
        while let Some(parent) = self.parent(at) {
            if parent == node {
                return Some(Item::Folder(at));
            }
            at = parent;
        }
        None
    }

    /// Ce dossier et tous ceux qu'il contient, à toute profondeur.
    pub fn span(&self, node: NodeId) -> Range<NodeId> {
        node..self.nodes[node as usize].end
    }

    pub fn subfolders(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let end = self.nodes[node as usize].end;
        let mut at = node + 1;
        std::iter::from_fn(move || {
            let id = at;
            (id < end).then(|| {
                at = self.nodes[id as usize].end;
                id
            })
        })
    }

    pub fn entry(&self, file: FileRef) -> (&Segment, &Entry) {
        let seg = &self.snapshot.segments[file.seg as usize];
        (seg, &seg.entries[file.idx as usize])
    }

    pub fn file_path(&self, file: FileRef) -> PathBuf {
        self.snapshot.segments[file.seg as usize].full_path(file.idx)
    }

    /// Vrai si ce nom désigne un fichier déjà compté ailleurs.
    pub fn is_twin(&self, file: FileRef) -> bool {
        is_marked(&self.twins[file.seg as usize], file.idx)
    }

    pub fn family(&self, file: FileRef) -> Family {
        let (seg, e) = self.entry(file);
        Family::of(Kind::from_u8(e.kind), seg.ext_bytes(e))
    }

    pub fn extension(&self, file: FileRef) -> Extension {
        let (seg, e) = self.entry(file);
        Extension::new(seg.ext_bytes(e))
    }

    /// Place prise par un fichier.
    pub fn file_size(&self, file: FileRef, with_online: bool) -> u64 {
        weight_of(&self.snapshot.segments[file.seg as usize], file.idx, &self.twins[file.seg as usize]).size(with_online)
    }

    /// Fichiers rangés directement dans ce dossier, avec leur taille.
    pub fn files(&self, node: NodeId, with_online: bool) -> impl Iterator<Item = (FileRef, u64)> + '_ {
        let parts = self.nodes[node as usize].parts.clone();
        self.files_of(parts, with_online)
    }

    fn files_of(&self, parts: Range<u32>, with_online: bool) -> impl Iterator<Item = (FileRef, u64)> + '_ {
        self.parts[parts.start as usize..parts.end as usize].iter().flat_map(move |&(si, di)| {
            let seg = &self.snapshot.segments[si as usize];
            let twins = &self.twins[si as usize];
            let dead = &self.dead[si as usize];
            let d = &seg.dirs[di as usize];
            (d.first..d.first + d.count).filter(|i| counts(seg, dead, *i)).map(move |i| {
                (FileRef { seg: si, idx: i }, weight_of(seg, i, twins).size(with_online))
            })
        })
    }

    /// Contenu direct d'un dossier, du plus gros au plus petit. Ce qui n'occupe rien reste
    /// listé, à la fin.
    pub fn rows(&self, node: NodeId, with_online: bool) -> Vec<Row> {
        let folders = self
            .subfolders(node)
            .map(|id| Row { item: Item::Folder(id), size: self.total(id).size(with_online) });
        let files = self.files(node, with_online).map(|(f, size)| Row { item: Item::File(f), size });
        let mut rows: Vec<Row> = folders.chain(files).collect();
        self.sort(&mut rows);
        rows
    }

    /// Du plus gros au plus petit ; à taille égale, par nom, pour que l'ordre ne dépende pas
    /// de celui de l'index.
    fn sort(&self, rows: &mut [Row]) {
        rows.par_sort_unstable_by(|a, b| {
            b.size.cmp(&a.size).then_with(|| match (a.item, b.item) {
                (Item::File(x), Item::File(y)) => {
                    let name = |f: FileRef| {
                        let (seg, e) = self.entry(f);
                        (seg.norm_bytes(e), f.seg, f.idx)
                    };
                    name(x).cmp(&name(y))
                }
                (Item::Folder(x), Item::Folder(y)) => self.name(x).cmp(&self.name(y)).then(x.cmp(&y)),
                (Item::Folder(_), Item::File(_)) => std::cmp::Ordering::Less,
                (Item::File(_), Item::Folder(_)) => std::cmp::Ordering::Greater,
            })
        });
    }

    /// Place prise par chaque famille et chaque extension dans un dossier et ses
    /// sous-dossiers, et ses `count` plus gros fichiers.
    pub fn survey(&self, node: NodeId, with_online: bool, count: usize) -> Survey {
        let ids: Vec<NodeId> = (node..self.nodes[node as usize].end).collect();
        let merged = ids
            .par_chunks(512)
            .map(|chunk| {
                let mut found = Survey::default();
                for &id in chunk {
                    for (file, size) in self.files(id, with_online) {
                        let family = self.family(file);
                        found.families[family as usize] += size;
                        let kind = found.by_ext.entry(self.extension(file)).or_insert((family, 0, 0));
                        kind.1 += size;
                        kind.2 += 1;
                        if size > found.floor {
                            found.largest.push(Row { item: Item::File(file), size });
                        }
                    }
                    if found.largest.len() >= 4 * count.max(256) {
                        found.trim(count);
                    }
                }
                found.trim(count);
                found
            })
            .reduce(Survey::default, |mut a, b| {
                a.families.iter_mut().zip(b.families).for_each(|(x, y)| *x += y);
                for (ext, (family, size, files)) in b.by_ext {
                    let kind = a.by_ext.entry(ext).or_insert((family, 0, 0));
                    kind.1 += size;
                    kind.2 += files;
                }
                a.largest.extend(b.largest);
                a.trim(count);
                a
            });
        let mut survey = merged;
        self.sort(&mut survey.largest);
        survey.extensions = std::mem::take(&mut survey.by_ext)
            .into_iter()
            .map(|(ext, (family, size, files))| ExtensionSum { ext, family, size, files })
            .collect();
        survey.extensions.sort_unstable_by_key(|x| (Reverse(x.size), Reverse(x.files), x.ext));
        survey
    }
}

struct Draft {
    hash: u64,
    parts: Range<u32>,
    root: Option<u32>,
}

/// Une extension repliée, sans le point. L'index n'en retient jamais de plus longue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Extension([u8; 16]);

impl Extension {
    pub fn new(ext: &[u8]) -> Extension {
        let mut out = [0; 16];
        let len = ext.len().min(16);
        out[..len].copy_from_slice(&ext[..len]);
        Extension(out)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0).trim_end_matches('\0').to_owned()
    }
}

/// Ce que pèsent tous les fichiers d'une même extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionSum {
    pub ext: Extension,
    pub family: Family,
    pub size: u64,
    pub files: u64,
}

/// Contenu d'un dossier vu de haut.
#[derive(Default)]
pub struct Survey {
    pub families: [u64; Family::ALL.len()],
    pub largest: Vec<Row>,
    /// Les plus encombrantes d'abord.
    pub extensions: Vec<ExtensionSum>,
    by_ext: FxHashMap<Extension, (Family, u64, u64)>,
    /// Taille à dépasser pour entrer dans la liste.
    floor: u64,
}

impl Survey {
    fn trim(&mut self, count: usize) {
        if count > 0 && self.largest.len() > count {
            self.largest.select_nth_unstable_by_key(count - 1, |r| Reverse(r.size));
            self.largest.truncate(count);
            self.floor = self.largest.iter().map(|r| r.size).min().unwrap_or(0);
        }
    }
}

/// Un fichier présent, et non un dossier ou un lien vers ailleurs.
#[inline]
fn counts(seg: &Segment, dead: &[u64], idx: u32) -> bool {
    seg.entries[idx as usize].flags & (F_DIR | F_LINK) == 0 && !is_marked(dead, idx)
}

#[inline]
fn is_marked(marks: &[u64], idx: u32) -> bool {
    marks.get((idx >> 6) as usize).is_some_and(|w| w & (1 << (idx & 63)) != 0)
}

#[inline]
fn weight_of(seg: &Segment, idx: u32, twins: &[u64]) -> Weight {
    let e = &seg.entries[idx as usize];
    if is_marked(twins, idx) {
        return Weight { files: 1, ..Weight::default() };
    }
    let disk = seg.disk()[idx as usize].bytes();
    // Un fichier en ligne peut être en partie sur le disque : on ne compte que le reste.
    let online = if e.flags & F_CLOUD != 0 { e.size.saturating_sub(disk) } else { 0 };
    Weight { disk, online, files: 1, folders: 0 }
}

/// Contenu direct d'un dossier ; `None` s'il n'a plus rien de vivant.
fn weigh(seg: &Segment, d: &DirRec, twins: &[u64], dead: &[u64]) -> Option<Weight> {
    let mut sum = Weight::default();
    let mut alive = false;
    for i in d.first..d.first + d.count {
        if is_marked(dead, i) {
            continue;
        }
        alive = true;
        let flags = seg.entries[i as usize].flags;
        if flags & F_LINK != 0 {
            continue;
        }
        sum += if flags & F_DIR != 0 { Weight { folders: 1, ..Weight::default() } } else { weight_of(seg, i, twins) };
    }
    alive.then_some(sum)
}

/// Repère les noms de trop : deux noms du même volume qui portent le même numéro sont un
/// seul fichier. Celui qui compte est choisi par son chemin, pas par l'ordre de l'index :
/// d'un calcul à l'autre, la place ne saute pas d'un dossier à un autre.
fn find_twins(segments: &[Arc<Segment>], dead: &[Vec<u64>]) -> Vec<Vec<u64>> {
    let entries: usize = segments.iter().map(|s| s.entries.len()).sum();
    // Deux passages : un filtre grossier qui ne garde que les numéros vus deux fois, puis une
    // comparaison exacte, sur les seuls candidats.
    let slots = (entries.max(1) * 8).next_power_of_two().clamp(1 << 16, 1 << 28);
    let mask = slots - 1;
    let bits = |n: usize| -> Vec<AtomicU64> { (0..n / 64).map(|_| AtomicU64::new(0)).collect() };
    let (seen, again) = (bits(slots), bits(slots));
    let slot = |volume: u64, id: u32| (id as usize).wrapping_add(volume as usize) & mask;
    let numbered = |seg: &Segment, dead: &[u64], i: u32| {
        let id = seg.ids()[i as usize];
        (id != 0 && counts(seg, dead, i)).then_some(id)
    };
    segments.par_iter().zip(dead).for_each(|(seg, dead)| {
        for d in &seg.dirs {
            let volume = volume_of(seg.dir_norm(d));
            for i in d.first..d.first + d.count {
                if let Some(id) = numbered(seg, dead, i) {
                    let at = slot(volume, id);
                    let bit = 1u64 << (at & 63);
                    if seen[at >> 6].fetch_or(bit, Ordering::Relaxed) & bit != 0 {
                        again[at >> 6].fetch_or(bit, Ordering::Relaxed);
                    }
                }
            }
        }
    });

    struct Name {
        file: (u64, u32, u64),
        order: (bool, u16, u64, u64),
        at: FileRef,
    }
    let mut names: Vec<Name> = segments
        .par_iter()
        .enumerate()
        .flat_map_iter(|(si, seg)| {
            let mut found = Vec::new();
            for d in &seg.dirs {
                let norm = seg.dir_norm(d);
                let volume = volume_of(norm);
                // Windows range dans WinSxS un second nom de ses propres fichiers.
                let store = memchr::memmem::find(norm, br"\windows\winsxs").is_some();
                for i in d.first..d.first + d.count {
                    let Some(id) = numbered(seg, &dead[si], i) else { continue };
                    let at = slot(volume, id);
                    if again[at >> 6].load(Ordering::Relaxed) & (1 << (at & 63)) != 0 {
                        let e = &seg.entries[i as usize];
                        found.push(Name {
                            file: (volume, id, e.size),
                            order: (store, d.depth, d.hash, hash_bytes(seg.norm_bytes(e))),
                            at: FileRef { seg: si as u32, idx: i },
                        });
                    }
                }
            }
            found
        })
        .collect();
    names.par_sort_unstable_by_key(|n| (n.file, n.order));

    let mut twins: Vec<Vec<u64>> = vec![Vec::new(); segments.len()];
    for pair in names.windows(2) {
        if pair[0].file == pair[1].file {
            let FileRef { seg, idx } = pair[1].at;
            let marks = &mut twins[seg as usize];
            if marks.is_empty() {
                marks.resize(segments[seg as usize].entries.len().div_ceil(64), 0);
            }
            marks[(idx >> 6) as usize] |= 1 << (idx & 63);
        }
    }
    twins
}

#[cfg(test)]
mod tests {
    use super::super::index::SegmentBuilder;
    use super::super::index::testkit::{real, segment, written};
    use super::*;
    use crate::platform::{CLOUD_ONLY_ATTRS, RawItem};

    fn tree(segments: Vec<Segment>, roots: &[&str]) -> SpaceTree {
        let segments = segments.into_iter().map(Arc::new).collect();
        let snapshot = Snapshot { segments, ..Snapshot::empty() };
        SpaceTree::build(Arc::new(snapshot), &roots.iter().map(|r| real(r)).collect::<Vec<_>>())
    }

    fn at(t: &SpaceTree, path: &str) -> NodeId {
        t.find(&real(path)).unwrap_or_else(|| panic!("{path} absent"))
    }

    fn names(t: &SpaceTree, node: NodeId) -> Vec<(String, u64)> {
        t.rows(node, false)
            .iter()
            .map(|r| match r.item {
                Item::Folder(id) => (t.name(id), r.size),
                Item::File(f) => {
                    let (seg, e) = t.entry(f);
                    (seg.name(e), r.size)
                }
            })
            .collect()
    }

    const K: u64 = 4096;

    #[test]
    fn folders_add_up_everything_below_them() {
        let t = tree(
            vec![segment(&[
                (r"C:\", "a\\", 0, 0),
                (r"C:\", "racine.txt", K, 0),
                (r"C:\a", "b\\", 0, 0),
                (r"C:\a", "x.mp4", 3 * K, 0),
                (r"C:\a\b", "y.zip", 5 * K, 0),
            ])],
            &[r"C:\"],
        );
        let root = at(&t, r"C:\");
        assert_eq!(t.total(root), Weight { disk: 9 * K, online: 0, files: 3, folders: 2 });
        assert_eq!(t.total(EVERYTHING), t.total(root));
        assert_eq!(t.total(at(&t, r"C:\a")).disk, 8 * K);
        assert_eq!(names(&t, root), [("a".into(), 8 * K), ("racine.txt".into(), K)]);
        assert_eq!(names(&t, at(&t, r"C:\a")), [("b".into(), 5 * K), ("x.mp4".into(), 3 * K)]);
        assert_eq!(names(&t, EVERYTHING), [(written(r"C:\"), 9 * K)]);
        assert_eq!(t.parent(at(&t, r"C:\a\b")), Some(at(&t, r"C:\a")));
        assert_eq!(t.path(at(&t, r"C:\a\b")), real(r"C:\a\b"));
    }

    #[test]
    fn a_folder_split_between_segments_is_one_folder() {
        let first = segment(&[(r"C:\", "a\\", 0, 0), (r"C:\a", "x.txt", K, 0), (r"C:\a", "parti.txt", 9 * K, 0)]);
        first.kill(2);
        let t = tree(vec![first, segment(&[(r"C:\a", "y.txt", 2 * K, 0)])], &[r"C:\"]);
        assert_eq!(names(&t, at(&t, r"C:\a")), [("y.txt".into(), 2 * K), ("x.txt".into(), K)]);
        assert_eq!(t.total(EVERYTHING).files, 2);
    }

    #[test]
    fn folders_that_differ_only_by_accents_stay_apart() {
        let t = tree(
            vec![segment(&[
                (r"C:\", "été\\", 0, 0),
                (r"C:\", "ete\\", 0, 0),
                (r"C:\été", "a.txt", K, 0),
                (r"C:\ete", "sous\\", 0, 0),
                (r"C:\ete\sous", "b.txt", 2 * K, 0),
            ])],
            &[r"C:\"],
        );
        assert_eq!(t.total(at(&t, r"C:\été")).disk, K);
        assert_eq!(t.total(at(&t, r"C:\ete")).disk, 2 * K);
        assert_eq!(t.parent(at(&t, r"C:\ete\sous")), Some(at(&t, r"C:\ete")));
    }

    #[test]
    fn a_linux_tree_hangs_from_the_root() {
        let t = tree(
            vec![segment(&[
                (r"\", "home\\", 0, 0),
                (r"\", "vmlinuz", K, 0),
                (r"\home", "moi\\", 0, 0),
                (r"\home\moi", "film.mkv", 5 * K, 0),
            ])],
            &[r"\"],
        );
        let root = at(&t, r"\");
        assert_eq!(t.total(root), Weight { disk: 6 * K, online: 0, files: 2, folders: 2 });
        assert_eq!(t.parent(at(&t, r"\home")), Some(root));
        assert_eq!(t.parent(at(&t, r"\home\moi")), Some(at(&t, r"\home")));
        assert_eq!(volume_of(br"\home\moi"), volume_of(br"\"), "un seul espace de numéros");
        // Un disque monté dans /home est un emplacement à part, compté une seule fois.
        let t = tree(vec![segment(&[(r"\", "a", K, 0), (r"\home", "b", 2 * K, 0)])], &[r"\", r"\home"]);
        assert_eq!((t.total(at(&t, r"\")).disk, t.total(at(&t, r"\home")).disk, t.total(EVERYTHING).disk), (K, 2 * K, 3 * K));
    }

    #[test]
    fn vanished_and_empty_folders_leave_no_trace() {
        let seg = segment(&[(r"C:\", "a.txt", K, 0), (r"C:\", "mort\\", 0, 0), (r"C:\mort", "x.txt", K, 0)]);
        seg.kill(1);
        seg.kill(2);
        let t = tree(vec![seg], &[r"C:\"]);
        assert_eq!(t.find(&real(r"C:\mort")), None);
        assert_eq!(t.find_nearest(&real(r"C:\mort\x")), at(&t, r"C:\"));
        assert_eq!(names(&t, at(&t, r"C:\")), [("a.txt".into(), K)]);
    }

    #[test]
    fn content_whose_parent_is_not_known_yet_is_still_counted() {
        let t = tree(vec![segment(&[(r"C:\a\b\c", "x.txt", K, 0)])], &[r"C:\"]);
        assert_eq!(t.total(at(&t, r"C:\")).disk, K);
        assert_eq!(t.parent(at(&t, r"C:\a\b\c")), Some(at(&t, r"C:\")));
    }

    #[test]
    fn anything_can_be_found_again_by_its_path() {
        let seg = segment(&[
            (r"C:\", "Jeux\\", 0, 0),
            (r"C:\Jeux", "Été\\", 0, 0),
            (r"C:\Jeux\Été", "carte.PAK", 9000, 0),
            (r"C:\", "seul.txt", 10, 0),
        ]);
        let t = tree(vec![seg], &[r"C:\"]);
        let root = t.find(&real(r"C:\")).unwrap();
        let games = t.find(&real(r"C:\Jeux")).unwrap();
        let deep = t.find_file(&real(r"C:\Jeux\Été\carte.PAK")).unwrap();
        // Windows ignore la casse ; sous Linux, ce seraient deux autres noms.
        let ignored = cfg!(windows);
        assert_eq!(t.find(&real(r"C:\jeux")), Some(games).filter(|_| ignored));
        assert_eq!(t.find_file(&real(r"C:\Jeux\Été\Carte.pak")), Some(deep).filter(|_| ignored));
        assert_eq!(t.find_file(Path::new("C:/Jeux/Été/carte.PAK")), Some(deep));
        assert_eq!(t.file_path(deep), real(r"C:\Jeux\Été\carte.PAK"));
        assert_eq!(t.folder_of(deep), t.find(&real(r"C:\Jeux\Été")));
        assert_eq!(t.branch(root, Item::File(deep)), Some(Item::Folder(games)));
        assert_eq!(t.branch(root, Item::Folder(games)), Some(Item::Folder(games)));
        let alone = Item::File(t.find_file(&real(r"C:\seul.txt")).unwrap());
        assert_eq!(t.branch(root, alone), Some(alone));
        assert_eq!(t.branch(games, alone), None);
        assert!(t.find_file(&real(r"C:\Jeux\absent.txt")).is_none());
    }

    #[test]
    fn several_places_are_kept_apart_and_in_order() {
        let t = tree(
            vec![segment(&[(r"D:\", "d.txt", 2 * K, 0), (r"C:\", "c.txt", K, 0), (r"E:\x", "e.txt", K, 0)])],
            &[r"C:\", r"D:\"],
        );
        let tops: Vec<String> = t.subfolders(EVERYTHING).map(|id| t.name(id)).collect();
        assert_eq!(tops, [r"C:\", r"D:\"].map(written));
        assert_eq!(t.total(EVERYTHING).disk, 3 * K, "E: n'est pas un emplacement choisi");
        assert_eq!(t.root_of(at(&t, r"D:\")), Some(real(r"D:\").as_path()));
        assert_eq!(t.root_of(EVERYTHING), None);
    }

    fn numbered(b: &mut SegmentBuilder, name: &str, size: u64, id: u32, attrs: u32) {
        let name: Vec<u16> = name.encode_utf16().collect();
        let disk = crate::platform::estimated_disk(size, attrs);
        b.push(&RawItem { name: &name, attrs, size, mtime: 0, is_dir: false, is_link: false, disk, id });
    }

    fn open(b: &mut SegmentBuilder, dir: &str) {
        let wide: Vec<u16> = dir.encode_utf16().collect();
        b.begin_dir(&wide, dir.matches('\\').count() as u16);
    }

    #[test]
    fn a_file_with_several_names_counts_once_whatever_the_index_order() {
        let store = || {
            let mut b = SegmentBuilder::new(false);
            open(&mut b, r"C:\Windows\WinSxS\amd64");
            numbered(&mut b, "a.dll", 10 * K, 7, 0);
            b.freeze()
        };
        let system = || {
            let mut b = SegmentBuilder::new(false);
            open(&mut b, r"C:\Windows\System32");
            numbered(&mut b, "a.dll", 10 * K, 7, 0);
            numbered(&mut b, "b.dll", K, 8, 0);
            // Même numéro sur un autre volume : un autre fichier.
            open(&mut b, r"D:\Windows\System32");
            numbered(&mut b, "a.dll", 10 * K, 7, 0);
            // Sans numéro, rien ne prouve que ce sont les mêmes.
            numbered(&mut b, "c.dll", K, 0, 0);
            numbered(&mut b, "d.dll", K, 0, 0);
            b.freeze()
        };
        for segments in [vec![store(), system()], vec![system(), store()]] {
            let t = tree(segments, &[r"C:\", r"D:\"]);
            assert_eq!(t.total(at(&t, r"C:\")), Weight { disk: 11 * K, online: 0, files: 3, folders: 0 });
            assert_eq!(t.total(at(&t, r"C:\Windows\WinSxS\amd64")).disk, 0, "le second nom est celui de WinSxS");
            assert_eq!(t.total(at(&t, r"D:\")).disk, 12 * K);
        }
    }

    #[test]
    fn online_files_take_no_room_but_are_reported() {
        let mut b = SegmentBuilder::new(false);
        open(&mut b, r"C:\");
        numbered(&mut b, "ici.mp4", K, 1, 0);
        numbered(&mut b, "nuage.mp4", 100 * K, 2, CLOUD_ONLY_ATTRS);
        let t = tree(vec![b.freeze()], &[r"C:\"]);
        let total = t.total(EVERYTHING);
        assert_eq!((total.disk, total.online), (K, 100 * K));
        assert_eq!(names(&t, at(&t, r"C:\"))[0], ("ici.mp4".into(), K));
        let with = t.rows(at(&t, r"C:\"), true);
        assert_eq!(with[0].size, 100 * K);
    }

    #[test]
    fn the_survey_groups_families_and_keeps_the_largest() {
        let items: Vec<(String, u64)> = (1..=900u64).map(|i| (format!("f{i:03}.mp4"), i * K)).collect();
        let mut list: Vec<(&str, &str, u64, u32)> =
            items.iter().map(|(n, s)| (r"C:\v", n.as_str(), *s, 0)).collect();
        list.push((r"C:\w", "a.pdf", 5000 * K, 0));
        let t = tree(vec![segment(&list)], &[r"C:\"]);
        let s = t.survey(EVERYTHING, false, 3);
        assert_eq!(s.families[Family::Media as usize], K * (900 * 901 / 2));
        assert_eq!(s.families[Family::Documents as usize], 5000 * K);
        assert_eq!(s.families.iter().sum::<u64>(), t.total(EVERYTHING).disk);
        let sizes: Vec<u64> = s.largest.iter().map(|r| r.size / K).collect();
        assert_eq!(sizes, [5000, 900, 899]);
        let kinds: Vec<(String, u64)> = s.extensions.iter().map(|x| (x.ext.text(), x.files)).collect();
        assert_eq!(kinds, [("mp4".into(), 900), ("pdf".into(), 1)]);
    }

    #[test]
    fn a_tree_does_not_change_when_files_disappear_from_the_index() {
        let seg = segment(&[(r"C:\", "a\\", 0, 0), (r"C:\a", "x.txt", K, 0), (r"C:\a", "y.txt", 2 * K, 0)]);
        let t = tree(vec![seg], &[r"C:\"]);
        let before = names(&t, at(&t, r"C:\a"));
        t.snapshot().segments[0].kill(1);
        assert_eq!(names(&t, at(&t, r"C:\a")), before);
        assert!(t.find_file(&real(r"C:\a\x.txt")).is_some());
        assert_eq!(t.survey(EVERYTHING, false, 9).largest.len(), 2);
        let next = SpaceTree::build(t.snapshot().clone(), &[real(r"C:\")]);
        assert_eq!(names(&next, at(&next, r"C:\a")), [("y.txt".into(), 2 * K)]);
        assert!(t.span(at(&t, r"C:\")).contains(&at(&t, r"C:\a")));
    }

    #[test]
    fn an_empty_index_is_an_empty_tree() {
        let t = tree(Vec::new(), &[]);
        assert_eq!(t.total(EVERYTHING), Weight::default());
        assert!(t.rows(EVERYTHING, true).is_empty());
        assert!(t.survey(EVERYTHING, false, 10).largest.is_empty());
        let t = tree(Vec::new(), &[r"C:\"]);
        assert_eq!(names(&t, EVERYTHING), [(written(r"C:\"), 0)]);
    }
}
