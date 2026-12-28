//! Index en mémoire : des segments immuables, à 32 octets par fichier, faciles à
//! parcourir en parallèle et à publier pendant que l'indexation continue.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::{FxHashMap, FxHasher};

use super::lexicon::{self, Kind};
use super::text::{fold_into, is_deceptive_char, is_word_byte, is_word_start, letter_mask};
use crate::platform::{self, RawItem};

pub const F_DIR: u16 = 1 << 0;
pub const F_HIDDEN: u16 = 1 << 1;
pub const F_SYSTEM: u16 = 1 << 2;
pub const F_LINK: u16 = 1 << 3;
/// Lire ce fichier le téléchargerait : préversion et contenu lui sont interdits.
pub const F_CLOUD: u16 = 1 << 4;
/// Le nom contient des caractères qui peuvent déguiser son extension.
pub const F_DECEPTIVE: u16 = 1 << 5;

/// Place occupée par un fichier, réduite à 32 bits : en demi-kilooctets jusqu'à 1 To, en
/// mégaoctets au-delà. Les disques comptent en blocs plus gros : rien n'est perdu, sauf les
/// quelques octets des fichiers rangés dans la table du volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSize(pub u32);

impl DiskSize {
    const LARGE: u32 = 1 << 31;

    pub fn new(bytes: u64) -> DiskSize {
        let fine = bytes >> 9;
        if fine < Self::LARGE as u64 {
            DiskSize(fine as u32)
        } else {
            DiskSize(Self::LARGE | (bytes >> 20).min(Self::LARGE as u64 - 1) as u32)
        }
    }

    #[inline]
    pub fn bytes(self) -> u64 {
        if self.0 & Self::LARGE == 0 { (self.0 as u64) << 9 } else { ((self.0 & !Self::LARGE) as u64) << 20 }
    }
}

const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub name_off: u32,
    pub norm_off: u32,
    pub name_len: u16,
    pub norm_len: u16,
    pub dir: u32,
    pub size: u64,
    pub mtime: u32,
    pub ext_len: u8,
    pub kind: u8,
    pub flags: u16,
}

const _: () = assert!(size_of::<Entry>() == 32);

/// Un dossier énuméré. Ses éléments sont contigus dans `Segment::entries`.
#[derive(Clone, Copy, Debug)]
pub struct DirRec {
    pub path_off: u32,
    pub path_len: u32,
    pub norm_off: u32,
    pub norm_len: u32,
    pub first: u32,
    pub count: u32,
    pub hash: u64,
    pub prior: i16,
    pub depth: u16,
}

pub struct Segment {
    pub entries: Vec<Entry>,
    /// Noms d'origine et repliés. Un nom déjà replié partage ses octets.
    pub text: Vec<u8>,
    pub dirs: Vec<DirRec>,
    pub dir_text: Vec<u8>,
    /// Noms et chemins dont l'UTF-16 n'est pas valide : forme exacte, pour pouvoir les rouvrir.
    pub exact_names: FxHashMap<u32, Box<[u16]>>,
    pub exact_dirs: FxHashMap<u32, Box<[u16]>>,
    /// Par élément : lettres présentes dans le nom, et initiales de ses mots. Ces masques
    /// écartent d'un coup presque tous les noms sans rapport avec le mot cherché.
    letters: Vec<u32>,
    initials: Vec<u32>,
    /// Par élément : place occupée, et numéro du fichier dans son volume (zéro si inconnu).
    disk: Vec<DiskSize>,
    ids: Vec<u32>,
    dead: Vec<AtomicU64>,
}

/// Dans le masque des initiales : le nom compte au moins deux mots.
pub const SEVERAL_WORDS: u32 = 1 << 26;

impl Segment {
    /// `None` si les pièces ne vont pas ensemble : un fichier altéré ne doit jamais faire paniquer.
    pub(crate) fn assemble(
        entries: Vec<Entry>,
        text: Vec<u8>,
        dirs: Vec<DirRec>,
        dir_text: Vec<u8>,
        exact_names: FxHashMap<u32, Box<[u16]>>,
        exact_dirs: FxHashMap<u32, Box<[u16]>>,
        disk: Vec<DiskSize>,
        ids: Vec<u32>,
    ) -> Option<Segment> {
        let dead = (0..entries.len().div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        let mut seg = Segment {
            entries,
            text,
            dirs,
            dir_text,
            exact_names,
            exact_dirs,
            letters: Vec::new(),
            initials: Vec::new(),
            disk,
            ids,
            dead,
        };
        if !seg.validate() {
            return None;
        }
        seg.letters = seg.entries.iter().map(|e| letter_mask(seg.norm_bytes(e))).collect();
        seg.initials = seg.entries.iter().map(|e| seg.initials_of(e)).collect();
        Some(seg)
    }

    fn initials_of(&self, e: &Entry) -> u32 {
        let norm = self.norm_bytes(e);
        let orig = self.aligned_name(e);
        let (mut mask, mut words) = (0, 0);
        for i in 0..self.stem_len(e) {
            if is_word_byte(norm[i]) && is_word_start(norm, orig, i) {
                mask |= letter_mask(&norm[i..=i]);
                words += 1;
            }
        }
        if words >= 2 { mask | SEVERAL_WORDS } else { mask }
    }

    /// Le nom d'origine, s'il correspond octet par octet au nom replié.
    #[inline]
    pub fn aligned_name(&self, e: &Entry) -> Option<&[u8]> {
        (e.name_len == e.norm_len).then(|| self.name_bytes(e))
    }

    /// Longueur du nom replié sans son extension.
    #[inline]
    pub fn stem_len(&self, e: &Entry) -> usize {
        let len = e.norm_len as usize;
        if e.ext_len > 0 { len - e.ext_len as usize - 1 } else { len }
    }

    #[inline]
    pub fn letters(&self) -> &[u32] {
        &self.letters
    }

    #[inline]
    pub fn initials(&self) -> &[u32] {
        &self.initials
    }

    /// Place occupée par chaque élément.
    #[inline]
    pub fn disk(&self) -> &[DiskSize] {
        &self.disk
    }

    /// Numéro de chaque fichier dans son volume, ou zéro.
    #[inline]
    pub fn ids(&self) -> &[u32] {
        &self.ids
    }

    /// Fin, dans `text`, des octets de cet élément.
    #[inline]
    pub fn text_end(e: &Entry) -> usize {
        e.norm_off as usize + e.norm_len as usize
    }

    /// Relit les marques d'un segment enregistré. Celles qui débordent sont ignorées.
    pub(crate) fn kill_word(&self, word: usize, marks: u64) {
        let left = self.entries.len() - word * 64;
        let valid = if left >= 64 { u64::MAX } else { (1 << left) - 1 };
        self.dead[word].fetch_or(marks & valid, Ordering::Relaxed);
    }

    /// Soixante-quatre marques « disparu », à partir de l'élément `word * 64`.
    #[inline]
    pub fn dead_word(&self, word: usize) -> u64 {
        self.dead[word].load(Ordering::Relaxed)
    }

    /// Éléments encore présents.
    pub fn live_count(&self) -> usize {
        self.entries.len() - self.dead.iter().map(|w| w.load(Ordering::Relaxed).count_ones() as usize).sum::<usize>()
    }

    #[inline]
    pub fn name_bytes(&self, e: &Entry) -> &[u8] {
        &self.text[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    #[inline]
    pub fn norm_bytes(&self, e: &Entry) -> &[u8] {
        &self.text[e.norm_off as usize..e.norm_off as usize + e.norm_len as usize]
    }

    /// Extension repliée, sans le point.
    #[inline]
    pub fn ext_bytes(&self, e: &Entry) -> &[u8] {
        let norm = self.norm_bytes(e);
        &norm[norm.len() - e.ext_len as usize..]
    }

    pub fn name(&self, e: &Entry) -> String {
        String::from_utf8_lossy(self.name_bytes(e)).into_owned()
    }

    #[inline]
    pub fn dir_norm(&self, d: &DirRec) -> &[u8] {
        &self.dir_text[d.norm_off as usize..d.norm_off as usize + d.norm_len as usize]
    }

    pub fn dir_path(&self, d: &DirRec) -> String {
        let bytes = &self.dir_text[d.path_off as usize..d.path_off as usize + d.path_len as usize];
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Chemin réel d'un dossier, y compris s'il n'est pas de l'Unicode valide.
    pub fn exact_dir_path(&self, dir: u32) -> PathBuf {
        match self.exact_dirs.get(&dir) {
            Some(wide) => platform::native_path(wide),
            None => PathBuf::from(platform::native_text(self.dir_path(&self.dirs[dir as usize]))),
        }
    }

    /// Chemin réel de l'élément, y compris si son nom n'est pas de l'Unicode valide.
    pub fn full_path(&self, idx: u32) -> PathBuf {
        let e = &self.entries[idx as usize];
        let mut path = self.exact_dir_path(e.dir);
        match self.exact_names.get(&idx) {
            Some(wide) => path.push(platform::native_path(wide)),
            None => path.push(self.name(e)),
        }
        path
    }

    #[inline]
    pub fn is_dead(&self, idx: u32) -> bool {
        self.dead[(idx >> 6) as usize].load(Ordering::Relaxed) & (1 << (idx & 63)) != 0
    }

    /// Marque un élément comme disparu sans toucher aux lecteurs en cours.
    pub fn kill(&self, idx: u32) {
        self.dead[(idx >> 6) as usize].fetch_or(1 << (idx & 63), Ordering::Relaxed);
    }

    /// Vérifie que tous les décalages sont dans les bornes et dans l'ordre. Indispensable
    /// pour un segment relu depuis le disque.
    pub(crate) fn validate(&self) -> bool {
        let text = self.text.len() as u64;
        let dir_text = self.dir_text.len() as u64;
        let mut text_at = 0u64;
        let mut path_at = 0u64;
        let mut first = 0u64;
        let columns = self.disk.len() == self.entries.len() && self.ids.len() == self.entries.len();
        columns && self.entries.iter().all(|e| {
            let name_end = e.name_off as u64 + e.name_len as u64;
            let norm_end = e.norm_off as u64 + e.norm_len as u64;
            let shared = e.norm_off == e.name_off && e.norm_len == e.name_len;
            let ordered = e.name_off as u64 >= text_at && (shared || e.norm_off as u64 >= name_end);
            text_at = norm_end;
            ordered
                && norm_end <= text
                && (e.dir as usize) < self.dirs.len()
                && (e.ext_len == 0 || (e.ext_len as u16) < e.norm_len)
                && e.kind <= Kind::System as u8
        }) && self.dirs.iter().enumerate().all(|(id, d)| {
            let path_end = d.path_off as u64 + d.path_len as u64;
            let norm_end = d.norm_off as u64 + d.norm_len as u64;
            let shared = d.norm_off == d.path_off && d.norm_len == d.path_len;
            let ordered = d.path_off as u64 >= path_at && (shared || d.norm_off as u64 >= path_end);
            path_at = norm_end;
            // Les éléments d'un dossier se suivent, et les dossiers aussi.
            let contiguous = d.first as u64 == first;
            first += d.count as u64;
            ordered
                && norm_end <= dir_text
                && contiguous
                && self
                    .entries
                    .get(d.first as usize..first as usize)
                    .is_some_and(|items| items.iter().all(|e| e.dir as usize == id))
        }) && first == self.entries.len() as u64
    }

    pub fn memory_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>()
            + self.text.capacity()
            + self.dirs.capacity() * size_of::<DirRec>()
            + self.dir_text.capacity()
            + (self.letters.capacity() + self.initials.capacity()) * size_of::<u32>()
            + (self.disk.capacity() + self.ids.capacity()) * size_of::<u32>()
    }
}

#[inline]
pub fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = FxHasher::default();
    b.hash(&mut h);
    h.finish()
}

/// Empreinte d'un élément, à partir de son dossier et de son nom repliés.
#[inline]
pub fn entry_hash(dir_hash: u64, norm_name: &[u8]) -> u64 {
    dir_hash.rotate_left(17) ^ hash_bytes(norm_name)
}

/// Drapeaux d'un élément, sauf `F_DECEPTIVE`, qui dépend de son nom.
pub fn flags_of(attrs: u32, is_dir: bool, is_link: bool, cloud: bool) -> u16 {
    let mut flags = 0;
    if is_dir {
        flags |= F_DIR;
    }
    if attrs & ATTR_HIDDEN != 0 {
        flags |= F_HIDDEN;
    }
    if attrs & ATTR_SYSTEM != 0 {
        flags |= F_SYSTEM;
    }
    if is_link {
        flags |= F_LINK;
    }
    if cloud || attrs & crate::platform::CLOUD_ONLY_ATTRS != 0 {
        flags |= F_CLOUD;
    }
    flags
}

/// Longueur de l'extension repliée (sans le point), dans la limite d'un `u8`.
fn ext_len_of(norm: &str) -> u8 {
    match norm.rfind('.') {
        Some(0) | None => 0,
        Some(dot) => {
            let len = norm.len() - dot - 1;
            if len <= 16 && norm[dot + 1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                len as u8
            } else {
                0
            }
        }
    }
}

/// Construit un segment dossier par dossier.
pub struct SegmentBuilder {
    entries: Vec<Entry>,
    text: Vec<u8>,
    dirs: Vec<DirRec>,
    dir_text: Vec<u8>,
    exact_names: FxHashMap<u32, Box<[u16]>>,
    exact_dirs: FxHashMap<u32, Box<[u16]>>,
    disk: Vec<DiskSize>,
    ids: Vec<u32>,
    name_buf: String,
    norm_buf: String,
    cloud: bool,
}

impl SegmentBuilder {
    pub fn new(cloud: bool) -> Self {
        Self {
            entries: Vec::new(),
            text: Vec::new(),
            dirs: Vec::new(),
            dir_text: Vec::new(),
            exact_names: FxHashMap::default(),
            exact_dirs: FxHashMap::default(),
            disk: Vec::new(),
            ids: Vec::new(),
            name_buf: String::with_capacity(128),
            norm_buf: String::with_capacity(128),
            cloud,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.dirs.is_empty()
    }

    /// Ouvre un nouveau dossier, dont les éléments vont suivre. `wide` est son chemin UTF-16.
    pub fn begin_dir(&mut self, wide: &[u16], depth: u16) -> u32 {
        let id = self.dirs.len() as u32;
        self.name_buf.clear();
        let mut lossy = false;
        for c in char::decode_utf16(wide.iter().copied()) {
            match c {
                Ok(c) => self.name_buf.push(c),
                Err(_) => {
                    lossy = true;
                    self.name_buf.push('\u{FFFD}');
                }
            }
        }
        if lossy {
            self.exact_dirs.insert(id, wide.into());
        }
        self.norm_buf.clear();
        fold_into(&self.name_buf, &mut self.norm_buf);
        let path_off = self.dir_text.len() as u32;
        self.dir_text.extend_from_slice(self.name_buf.as_bytes());
        let norm_off = if self.norm_buf == self.name_buf {
            path_off
        } else {
            let off = self.dir_text.len() as u32;
            self.dir_text.extend_from_slice(self.norm_buf.as_bytes());
            off
        };
        self.dirs.push(DirRec {
            path_off,
            path_len: self.name_buf.len() as u32,
            norm_off,
            norm_len: self.norm_buf.len() as u32,
            first: self.entries.len() as u32,
            count: 0,
            hash: hash_bytes(self.norm_buf.as_bytes()),
            prior: lexicon::location_prior(&self.norm_buf),
            depth,
        });
        id
    }

    /// Ajoute un élément au dossier ouvert.
    pub fn push(&mut self, item: &RawItem) {
        let &RawItem { name: wide, attrs, size, mtime, is_dir, is_link, .. } = item;
        let idx = self.entries.len() as u32;
        self.name_buf.clear();
        let mut lossy = false;
        let mut deceptive = false;
        for c in char::decode_utf16(wide.iter().copied()) {
            match c {
                Ok(c) => {
                    deceptive |= !c.is_ascii() && is_deceptive_char(c) || c.is_ascii_control();
                    self.name_buf.push(c);
                }
                Err(_) => {
                    lossy = true;
                    deceptive = true;
                    self.name_buf.push('\u{FFFD}');
                }
            }
        }
        if lossy {
            self.exact_names.insert(idx, wide.into());
        }
        self.norm_buf.clear();
        fold_into(&self.name_buf, &mut self.norm_buf);

        // Par sécurité : ces longueurs tiennent dans 16 bits pour tout nom valide.
        let name_len = self.name_buf.len().min(u16::MAX as usize);
        let norm_len = self.norm_buf.len().min(u16::MAX as usize);

        let name_off = self.text.len() as u32;
        self.text.extend_from_slice(&self.name_buf.as_bytes()[..name_len]);
        let norm_off = if self.norm_buf == self.name_buf {
            name_off
        } else {
            let off = self.text.len() as u32;
            self.text.extend_from_slice(&self.norm_buf.as_bytes()[..norm_len]);
            off
        };

        let ext_len = ext_len_of(&self.norm_buf);
        let kind = if is_dir {
            Kind::Folder
        } else if ext_len == 0 {
            Kind::Other
        } else {
            lexicon::kind_of_ext(&self.norm_buf[self.norm_buf.len() - ext_len as usize..])
        };

        let mut flags = flags_of(attrs, is_dir, is_link, self.cloud);
        if deceptive {
            flags |= F_DECEPTIVE;
        }

        let dir = self.dirs.len() as u32 - 1;
        self.dirs[dir as usize].count += 1;
        // Un lecteur en ligne ne prend rien sur cet ordinateur, quoi qu'il en dise.
        self.disk.push(DiskSize::new(if self.cloud { 0 } else { item.disk }));
        self.ids.push(item.id);
        self.entries.push(Entry {
            name_off,
            norm_off,
            name_len: name_len as u16,
            norm_len: norm_len as u16,
            dir,
            size,
            mtime,
            ext_len,
            kind: kind as u8,
            flags,
        });
    }

    /// Recopie ce qui reste vivant d'un segment, sans rien recalculer.
    pub fn append_live(&mut self, seg: &Segment) {
        for (di, d) in seg.dirs.iter().enumerate() {
            let range = d.first..d.first + d.count;
            if range.clone().all(|i| seg.is_dead(i)) {
                continue;
            }
            let id = self.dirs.len() as u32;
            let base = self.dir_text.len() as u32;
            let bytes = d.path_off as usize..(d.norm_off + d.norm_len) as usize;
            self.dir_text.extend_from_slice(&seg.dir_text[bytes]);
            if let Some(wide) = seg.exact_dirs.get(&(di as u32)) {
                self.exact_dirs.insert(id, wide.clone());
            }
            let first = self.entries.len() as u32;
            for i in range.filter(|i| !seg.is_dead(*i)) {
                let e = &seg.entries[i as usize];
                let at = self.text.len() as u32;
                self.text.extend_from_slice(&seg.text[e.name_off as usize..Segment::text_end(e)]);
                if let Some(wide) = seg.exact_names.get(&i) {
                    self.exact_names.insert(self.entries.len() as u32, wide.clone());
                }
                self.disk.push(seg.disk[i as usize]);
                self.ids.push(seg.ids[i as usize]);
                self.entries.push(Entry { name_off: at, norm_off: at + (e.norm_off - e.name_off), dir: id, ..*e });
            }
            let count = self.entries.len() as u32 - first;
            let norm_off = base + (d.norm_off - d.path_off);
            self.dirs.push(DirRec { path_off: base, norm_off, first, count, ..*d });
        }
    }

    /// Fige le segment et remet le constructeur à zéro.
    pub fn freeze(&mut self) -> Segment {
        self.entries.shrink_to_fit();
        self.text.shrink_to_fit();
        self.dirs.shrink_to_fit();
        self.dir_text.shrink_to_fit();
        self.disk.shrink_to_fit();
        self.ids.shrink_to_fit();
        Segment::assemble(
            std::mem::take(&mut self.entries),
            std::mem::take(&mut self.text),
            std::mem::take(&mut self.dirs),
            std::mem::take(&mut self.dir_text),
            std::mem::take(&mut self.exact_names),
            std::mem::take(&mut self.exact_dirs),
            std::mem::take(&mut self.disk),
            std::mem::take(&mut self.ids),
        )
        .expect("segment construit dans l'ordre")
    }
}

#[cfg(test)]
pub(crate) mod testkit {
    use super::*;

    impl SegmentBuilder {
        /// Ajoute un élément sans numéro de fichier, à la place habituelle pour sa taille.
        pub fn push_plain(&mut self, name: &[u16], attrs: u32, size: u64, mtime: u32, is_dir: bool, is_link: bool) {
            let disk = crate::platform::estimated_disk(size, attrs);
            self.push(&RawItem { name, attrs, size, mtime, is_dir, is_link, disk, id: 0 });
        }
    }

    /// Les essais écrivent leurs chemins comme l'index ; voici le vrai chemin correspondant.
    pub fn real(text: &str) -> PathBuf {
        PathBuf::from(written(text))
    }

    /// Le même, tel qu'on l'écrit sur ce système.
    pub fn written(text: &str) -> String {
        platform::native_text(text.to_owned())
    }

    /// Segment de test à partir de (dossier, nom, taille, date).
    pub fn segment(items: &[(&str, &str, u64, u32)]) -> Segment {
        let mut b = SegmentBuilder::new(false);
        let mut current: Option<&str> = None;
        for (dir, name, size, mtime) in items {
            if current != Some(*dir) {
                let w: Vec<u16> = dir.encode_utf16().collect();
                b.begin_dir(&w, dir.matches('\\').count() as u16);
                current = Some(*dir);
            }
            let w: Vec<u16> = name.encode_utf16().collect();
            let is_dir = name.ends_with('\\');
            let w = if is_dir { w[..w.len() - 1].to_vec() } else { w };
            b.push_plain(&w, 0, *size, *mtime, is_dir, false);
        }
        b.freeze()
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::{real, segment};
    use super::*;

    impl SegmentBuilder {
        /// Un premier dossier, pour que les copies ne partent pas de zéro.
        fn push_test_prefix(&mut self) {
            let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
            self.begin_dir(&wide("D:\\Avant"), 1);
            self.push_plain(&wide("Premier.txt"), 0, 0, 0, false, false);
        }
    }

    #[test]
    fn folded_names_share_storage_with_originals() {
        let s = segment(&[("C:\\d", "deja_plie.txt", 1, 1), ("C:\\d", "Été.PDF", 2, 2)]);
        let (a, b) = (&s.entries[0], &s.entries[1]);
        assert_eq!(a.name_off, a.norm_off);
        assert_ne!(b.name_off, b.norm_off);
        assert_eq!(s.name(b), "Été.PDF");
        assert_eq!(s.norm_bytes(b), b"ete.pdf");
        assert_eq!(s.ext_bytes(b), b"pdf");
        assert_eq!(Kind::from_u8(b.kind), Kind::Pdf);
    }

    #[test]
    fn full_path_joins_folder_and_name() {
        let s = segment(&[("D:\\Compta", "a.txt", 0, 0), ("D:\\", "b.txt", 0, 0)]);
        assert_eq!(s.full_path(0), real("D:\\Compta\\a.txt"));
        assert_eq!(s.full_path(1), real("D:\\b.txt"));
    }

    #[test]
    fn extensions_ignore_dotfiles_and_long_tails() {
        for (name, ext) in [("a.tar.gz", 2), (".gitignore", 0), ("sans_ext", 0), ("x.pas une ext", 0), ("y.", 0)] {
            assert_eq!(ext_len_of(name), ext, "{name}");
        }
    }

    #[test]
    fn copying_what_is_alive_keeps_names_paths_and_exact_forms() {
        let mut b = SegmentBuilder::new(false);
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        b.begin_dir(&wide("C:\\Été"), 1);
        b.push_plain(&wide("Mort.txt"), 0, 1, 1, false, false);
        b.push_plain(&[b'a' as u16, 0xDCE9], 0, 2, 2, false, false);
        b.begin_dir(&wide("C:\\vide"), 1);
        b.push_plain(&wide("mort aussi"), 0, 3, 3, false, false);
        b.begin_dir(&wide("C:\\z"), 1);
        b.push_plain(&wide("Été.PDF"), 2, 4, 4, false, false);
        let old = b.freeze();
        old.kill(0);
        old.kill(2);

        b.push_test_prefix();
        b.append_live(&old);
        let s = b.freeze();
        assert_eq!(s.entries.len(), 3);
        assert_eq!(s.dirs.len(), 3);
        let exact = platform::native_path(&[b'a' as u16, 0xDCE9]);
        assert_eq!(s.full_path(1), real("C:\\Été").join(exact));
        assert_eq!(s.full_path(2), real("C:\\z\\Été.PDF"));
        assert_eq!(s.norm_bytes(&s.entries[2]), b"ete.pdf");
        assert_eq!((s.entries[2].size, s.entries[2].mtime, s.entries[2].flags), (4, 4, F_HIDDEN));
    }

    #[test]
    fn letter_masks_describe_names_and_initials() {
        let s = segment(&[("C:\\d", "gui_Search.py", 0, 0), ("C:\\d", "seul.txt", 0, 0)]);
        assert_eq!(s.letters()[0], letter_mask(b"guisearchpy"));
        assert_eq!(s.initials()[0], letter_mask(b"gs") | SEVERAL_WORDS);
        assert_eq!(s.initials()[1], letter_mask(b"s"));
    }

    #[test]
    fn invalid_utf16_names_keep_their_exact_form() {
        let mut b = SegmentBuilder::new(false);
        let dir: Vec<u16> = "C:\\d".encode_utf16().collect();
        b.begin_dir(&dir, 1);
        // Demi-paire de surrogates isolée : légale sur NTFS, invalide en Unicode.
        let name = [b'a' as u16, 0xDCE9, b'b' as u16];
        b.push_plain(&name, 0, 0, 0, false, false);
        let s = b.freeze();
        assert_eq!(s.name(&s.entries[0]), "a\u{FFFD}b");
        assert!(s.entries[0].flags & F_DECEPTIVE != 0);
        let expected = platform::native_path(&name);
        assert_eq!(s.full_path(0).file_name().unwrap(), expected.as_os_str());
    }

    #[test]
    fn spoofed_names_are_flagged() {
        let s = segment(&[("C:\\d", "facture\u{202E}fdp.exe", 0, 0), ("C:\\d", "propre.pdf", 0, 0)]);
        assert!(s.entries[0].flags & F_DECEPTIVE != 0);
        assert!(s.entries[1].flags & F_DECEPTIVE == 0);
    }

    #[test]
    fn tombstones_hide_only_their_target() {
        let s = segment(&[("C:\\d", "a", 0, 0), ("C:\\d", "b", 0, 0)]);
        s.kill(1);
        assert!(!s.is_dead(0));
        assert!(s.is_dead(1));
    }

    #[test]
    fn validation_rejects_out_of_bounds_offsets() {
        let mut s = segment(&[("C:\\d", "a", 0, 0)]);
        assert!(s.validate());
        s.entries[0].name_len = 500;
        assert!(!s.validate());
    }

    #[test]
    fn validation_rejects_impossible_extensions_and_kinds() {
        let mut s = segment(&[("C:\\d", "a.txt", 0, 0)]);
        s.entries[0].ext_len = s.entries[0].norm_len as u8;
        assert!(!s.validate());
        let mut s = segment(&[("C:\\d", "a.txt", 0, 0)]);
        s.entries[0].kind = 200;
        assert!(!s.validate());
    }
}
