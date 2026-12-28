//! Sauvegarde de l'index sur disque, pour un démarrage instantané. Le fichier est
//! traité comme une donnée non fiable : tout écart le fait ignorer, sans panique.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::index::{DirRec, DiskSize, Entry, F_CLOUD, Segment, hash_bytes};
use super::text::fold;

const MAGIC: &[u8; 4] = b"DSIX";
const VERSION: u32 = 3;
/// Cette version ne notait ni la place occupée ni le numéro des fichiers. Elle reste lisible :
/// chercher marche aussitôt, pendant qu'un nouveau parcours relève ce qui manque.
const VERSION_WITHOUT_PLACES: u32 = 2;
/// Plafond d'un segment décompressé : au-delà, le fichier est forcément altéré.
const MAX_SEGMENT_BYTES: u64 = 8 << 30;
const MAX_SEGMENTS: u32 = 1 << 24;

/// Position dans le journal du volume : tout changement ultérieur s'y retrouve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub journal: u64,
    pub usn: i64,
}

/// D'où vient un index, pour savoir ce qu'il peut avoir manqué.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Provenance {
    pub saved_at: u64,
    /// Dernier parcours complet ; zéro si la place occupée n'a encore jamais été relevée.
    pub walked_at: u64,
    /// État du volume que cet index reflète ; `None` s'il n'a pas de journal.
    pub position: Option<Position>,
    /// Empreinte des dossiers ignorés au moment du parcours.
    pub exclusions: u64,
    /// Dossiers que ce parcours n'a pas pu lire.
    pub denied: u64,
}

pub struct CachedIndex {
    pub segments: Vec<Arc<Segment>>,
    pub provenance: Provenance,
}

/// Fichier de cache d'une racine.
pub fn cache_path(data_dir: &Path, root: &Path) -> PathBuf {
    let key = hash_bytes(fold(&root.to_string_lossy()).as_bytes());
    data_dir.join(format!("index-{key:016x}.dsi"))
}

fn write_entries(out: &mut Vec<u8>, entries: &[Entry]) {
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    out.reserve(entries.len() * 32);
    for e in entries {
        out.extend_from_slice(&e.name_off.to_le_bytes());
        out.extend_from_slice(&e.norm_off.to_le_bytes());
        out.extend_from_slice(&e.name_len.to_le_bytes());
        out.extend_from_slice(&e.norm_len.to_le_bytes());
        out.extend_from_slice(&e.dir.to_le_bytes());
        out.extend_from_slice(&e.size.to_le_bytes());
        out.extend_from_slice(&e.mtime.to_le_bytes());
        out.push(e.ext_len);
        out.push(e.kind);
        out.extend_from_slice(&e.flags.to_le_bytes());
    }
}

fn write_dirs(out: &mut Vec<u8>, dirs: &[DirRec]) {
    out.extend_from_slice(&(dirs.len() as u64).to_le_bytes());
    for d in dirs {
        out.extend_from_slice(&d.path_off.to_le_bytes());
        out.extend_from_slice(&d.path_len.to_le_bytes());
        out.extend_from_slice(&d.norm_off.to_le_bytes());
        out.extend_from_slice(&d.norm_len.to_le_bytes());
        out.extend_from_slice(&d.first.to_le_bytes());
        out.extend_from_slice(&d.count.to_le_bytes());
        out.extend_from_slice(&d.hash.to_le_bytes());
        out.extend_from_slice(&d.prior.to_le_bytes());
        out.extend_from_slice(&d.depth.to_le_bytes());
    }
}

fn write_blob(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
}

fn write_exact(out: &mut Vec<u8>, map: &FxHashMap<u32, Box<[u16]>>) {
    out.extend_from_slice(&(map.len() as u64).to_le_bytes());
    for (k, v) in map {
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&(v.len() as u32).to_le_bytes());
        for u in v.iter() {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
}

fn encode_segment(s: &Segment) -> Vec<u8> {
    let mut raw = Vec::with_capacity(s.memory_bytes() + 256);
    write_entries(&mut raw, &s.entries);
    write_blob(&mut raw, &s.text);
    write_dirs(&mut raw, &s.dirs);
    write_blob(&mut raw, &s.dir_text);
    write_exact(&mut raw, &s.exact_names);
    write_exact(&mut raw, &s.exact_dirs);
    raw.reserve(s.entries.len() * 9);
    s.disk().iter().for_each(|d| raw.extend_from_slice(&d.0.to_le_bytes()));
    s.ids().iter().for_each(|id| raw.extend_from_slice(&id.to_le_bytes()));
    // Sans ces marques, les fichiers disparus reviendraient au prochain lancement.
    for word in 0..s.entries.len().div_ceil(64) {
        raw.extend_from_slice(&s.dead_word(word).to_le_bytes());
    }
    raw
}

/// Lecteur borné : toute lecture hors limites renvoie `None`.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.b.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn count(&mut self, item_size: usize) -> Option<usize> {
        let n = usize::try_from(self.u64()?).ok()?;
        // Le nombre annoncé doit tenir dans ce qui reste à lire.
        (n.checked_mul(item_size)? <= self.b.len() - self.at).then_some(n)
    }
}

fn decode_segment(raw: &[u8], version: u32) -> Option<Segment> {
    let mut c = Cursor { b: raw, at: 0 };
    let n = c.count(32)?;
    let mut entries = Vec::with_capacity(n);
    for _ in 0..n {
        let name_off = c.u32()?;
        let norm_off = c.u32()?;
        let name_len = c.u16()?;
        let norm_len = c.u16()?;
        let dir = c.u32()?;
        let size = c.u64()?;
        let mtime = c.u32()?;
        let tail = c.take(2)?;
        let flags = c.u16()?;
        entries.push(Entry { name_off, norm_off, name_len, norm_len, dir, size, mtime, ext_len: tail[0], kind: tail[1], flags });
    }
    let len = c.count(1)?;
    let text = c.take(len)?.to_vec();
    let n = c.count(36)?;
    let mut dirs = Vec::with_capacity(n);
    for _ in 0..n {
        let path_off = c.u32()?;
        let path_len = c.u32()?;
        let norm_off = c.u32()?;
        let norm_len = c.u32()?;
        let first = c.u32()?;
        let count = c.u32()?;
        let hash = c.u64()?;
        let prior = c.u16()? as i16;
        let depth = c.u16()?;
        dirs.push(DirRec { path_off, path_len, norm_off, norm_len, first, count, hash, prior, depth });
    }
    let len = c.count(1)?;
    let dir_text = c.take(len)?.to_vec();
    let exact_names = read_exact(&mut c)?;
    let exact_dirs = read_exact(&mut c)?;
    let count = entries.len();
    let (disk, ids) = if version == VERSION_WITHOUT_PLACES {
        let attrs = |e: &Entry| if e.flags & F_CLOUD != 0 { crate::platform::CLOUD_ONLY_ATTRS } else { 0 };
        let guess = |e: &Entry| DiskSize::new(crate::platform::estimated_disk(e.size, attrs(e)));
        (entries.iter().map(guess).collect(), vec![0; count])
    } else {
        let disk = c.take(count.checked_mul(4)?)?;
        let ids = c.take(count.checked_mul(4)?)?;
        let words = |b: &[u8]| -> Vec<u32> {
            b.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect()
        };
        (words(disk).into_iter().map(DiskSize).collect(), words(ids))
    };
    let segment = Segment::assemble(entries, text, dirs, dir_text, exact_names, exact_dirs, disk, ids)?;
    for word in 0..count.div_ceil(64) {
        segment.kill_word(word, c.u64()?);
    }
    Some(segment)
}

fn read_exact(c: &mut Cursor) -> Option<FxHashMap<u32, Box<[u16]>>> {
    let n = c.count(8)?;
    let mut map = FxHashMap::default();
    for _ in 0..n {
        let key = c.u32()?;
        let len = c.u32()? as usize;
        let bytes = c.take(len.checked_mul(2)?)?;
        let wide: Box<[u16]> = bytes.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        map.insert(key, wide);
    }
    Some(map)
}

/// Écrit l'index de façon atomique : un arrêt brutal laisse l'ancien fichier intact.
pub fn save(path: &Path, root: &Path, segments: &[Arc<Segment>], provenance: &Provenance) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        crate::platform::create_private_dir(parent)?;
    }
    let compressed: Vec<(u64, u32, Vec<u8>)> = segments
        .par_iter()
        .filter(|s| s.live_count() > 0)
        .map(|s| {
            let raw = encode_segment(s);
            let crc = crc32fast::hash(&raw);
            (raw.len() as u64, crc, lz4_flex::block::compress(&raw))
        })
        .collect();

    let tmp = crate::platform::temp_sibling(path);
    let result = (|| -> io::Result<()> {
        let mut w = BufWriter::with_capacity(1 << 20, crate::platform::create_private(&tmp)?);
        w.write_all(MAGIC)?;
        w.write_all(&VERSION.to_le_bytes())?;
        let root_bytes = root.to_string_lossy();
        w.write_all(&(root_bytes.len() as u32).to_le_bytes())?;
        w.write_all(root_bytes.as_bytes())?;
        w.write_all(&provenance.saved_at.to_le_bytes())?;
        w.write_all(&provenance.walked_at.to_le_bytes())?;
        w.write_all(&provenance.exclusions.to_le_bytes())?;
        w.write_all(&provenance.denied.to_le_bytes())?;
        w.write_all(&u32::from(provenance.position.is_some()).to_le_bytes())?;
        let at = provenance.position.unwrap_or(Position { journal: 0, usn: 0 });
        w.write_all(&at.journal.to_le_bytes())?;
        w.write_all(&at.usn.to_le_bytes())?;
        w.write_all(&(compressed.len() as u32).to_le_bytes())?;
        for (raw_len, crc, data) in &compressed {
            w.write_all(&raw_len.to_le_bytes())?;
            w.write_all(&crc.to_le_bytes())?;
            w.write_all(&(data.len() as u64).to_le_bytes())?;
            w.write_all(data)?;
        }
        let file = w.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Relit un index. `None` si le fichier est absent, d'une autre version ou altéré.
pub fn load(path: &Path, root: &Path) -> Option<CachedIndex> {
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let mut c = Cursor { b: &bytes, at: 0 };
    if c.take(4)? != MAGIC {
        return None;
    }
    let version = c.u32()?;
    if version != VERSION && version != VERSION_WITHOUT_PLACES {
        return None;
    }
    let root_len = c.u32()? as usize;
    let stored_root = c.take(root_len)?;
    if stored_root != root.to_string_lossy().as_bytes() {
        return None;
    }
    let (saved_at, mut walked_at, exclusions, denied) = (c.u64()?, c.u64()?, c.u64()?, c.u64()?);
    if version == VERSION_WITHOUT_PLACES {
        // Comme s'il n'avait jamais été parcouru : il le sera en arrière-plan.
        walked_at = 0;
    }
    let has_position = c.u32()? == 1;
    let position = Position { journal: c.u64()?, usn: c.u64()? as i64 };
    let provenance = Provenance { saved_at, walked_at, exclusions, denied, position: has_position.then_some(position) };
    let count = c.u32()?;
    // Chaque bloc annonce 20 octets d'en-tête : le nombre doit tenir dans le fichier.
    if count > MAX_SEGMENTS || count as usize > (c.b.len() - c.at) / 20 {
        return None;
    }
    let mut blocks = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let raw_len = c.u64()?;
        let crc = c.u32()?;
        let len = usize::try_from(c.u64()?).ok()?;
        let data = c.take(len)?;
        // LZ4 ne compresse pas au-delà de 255:1. Sans ce contrôle, quelques octets
        // altérés feraient allouer des gigaoctets, à chaque démarrage.
        if raw_len > MAX_SEGMENT_BYTES || raw_len > (len as u64).saturating_mul(256).saturating_add(64) {
            return None;
        }
        blocks.push((raw_len as usize, crc, data));
    }
    let segments: Option<Vec<Arc<Segment>>> = blocks
        .par_iter()
        .map(|(raw_len, crc, data)| {
            let raw = lz4_flex::block::decompress(data, *raw_len).ok()?;
            if crc32fast::hash(&raw) != *crc {
                return None;
            }
            decode_segment(&raw, version).map(Arc::new)
        })
        .collect();
    Some(CachedIndex { segments: segments?, provenance })
}

#[cfg(test)]
mod tests {
    use super::super::index::testkit::{real, segment};
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("deep_search_cache_{name}_{}.dsi", std::process::id()))
    }

    const PROVENANCE: Provenance = Provenance {
        saved_at: 123,
        walked_at: 100,
        position: Some(Position { journal: 77, usn: 4096 }),
        exclusions: 9,
        denied: 3,
    };

    fn sample() -> Vec<Arc<Segment>> {
        vec![
            Arc::new(segment(&[("C:\\Été", "Résumé.pdf", 42, 1000), ("C:\\Été", "b.txt", 7, 2000)])),
            Arc::new(segment(&[("C:\\x", "c.mkv", u64::MAX / 2, u32::MAX)])),
        ]
    }

    #[test]
    fn roundtrip_preserves_everything() {
        let p = temp("roundtrip");
        let root = &real("C:\\");
        save(&p, root, &sample(), &PROVENANCE).unwrap();
        let back = load(&p, root).unwrap();
        fs::remove_file(&p).unwrap();
        assert_eq!(back.provenance, PROVENANCE);
        assert_eq!(back.segments.len(), 2);
        let s = &back.segments[0];
        assert_eq!(s.entries.len(), 2);
        assert_eq!(s.name(&s.entries[0]), "Résumé.pdf");
        assert_eq!(s.norm_bytes(&s.entries[0]), b"resume.pdf");
        assert_eq!(s.entries[0].size, 42);
        assert_eq!(s.full_path(1), real("C:\\Été\\b.txt"));
        assert_eq!(back.segments[1].entries[0].mtime, u32::MAX);
    }

    #[test]
    fn an_index_from_the_previous_version_is_still_readable() {
        let now = segment(&[("C:\\Été", "Résumé.pdf", 5000, 1000), ("C:\\Été", "b.txt", 7, 2000)]);
        now.kill(1);
        // L'ancien format s'arrêtait aux noms exacts, puis donnait les fichiers disparus.
        let raw = encode_segment(&now);
        let marks = raw.len() - now.entries.len().div_ceil(64) * 8;
        let names = marks - now.entries.len() * 8;
        let old = [&raw[..names], &raw[marks..]].concat();
        let back = decode_segment(&old, VERSION_WITHOUT_PLACES).unwrap();
        assert_eq!(back.full_path(0), real("C:\\Été\\Résumé.pdf"));
        assert_eq!(back.entries[0].size, 5000);
        assert_eq!(back.disk()[0].bytes(), 8192, "place estimée, faute de mieux");
        assert_eq!(back.live_count(), 1);
        assert!(decode_segment(&old, VERSION).is_none(), "les deux formats ne se confondent pas");
    }

    #[test]
    fn exact_names_survive_the_roundtrip() {
        let mut b = super::super::index::SegmentBuilder::new(false);
        let d: Vec<u16> = "C:\\d".encode_utf16().collect();
        b.begin_dir(&d, 1);
        b.push_plain(&[b'a' as u16, 0xD800], 0, 0, 0, false, false);
        let segs = vec![Arc::new(b.freeze())];
        let p = temp("exact");
        save(&p, &real("C:\\"), &segs, &PROVENANCE).unwrap();
        let back = load(&p, &real("C:\\")).unwrap();
        fs::remove_file(&p).unwrap();
        assert_eq!(back.segments[0].exact_names.get(&0).unwrap().as_ref(), &[b'a' as u16, 0xD800]);
    }

    #[test]
    fn vanished_files_stay_gone_after_a_restart() {
        let segs = sample();
        segs[0].kill(0);
        segs[1].kill(0);
        let p = temp("dead");
        save(&p, &real("C:\\"), &segs, &PROVENANCE).unwrap();
        let back = load(&p, &real("C:\\")).unwrap();
        fs::remove_file(&p).unwrap();
        // Le deuxième segment n'a plus rien de vivant : il n'est pas écrit.
        assert_eq!(back.segments.len(), 1);
        assert!(back.segments[0].is_dead(0));
        assert!(!back.segments[0].is_dead(1));
    }

    #[test]
    fn another_root_is_rejected() {
        let p = temp("root");
        save(&p, &real("C:\\"), &sample(), &PROVENANCE).unwrap();
        assert!(load(&p, &real("D:\\")).is_none());
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn missing_file_is_just_absent() {
        assert!(load(&real("Z:\\rien\\du\\tout.dsi"), &real("C:\\")).is_none());
    }

    /// Un cache altéré à n'importe quel octet doit être refusé ou relu sans danger.
    #[test]
    fn corruption_anywhere_never_panics() {
        let p = temp("corrupt");
        let root = &real("C:\\");
        save(&p, root, &sample(), &PROVENANCE).unwrap();
        let good = fs::read(&p).unwrap();
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0xFF;
            fs::write(&p, &bad).unwrap();
            if let Some(idx) = load(&p, root) {
                // S'il est accepté, il doit rester sûr à lire.
                for s in &idx.segments {
                    assert!(s.validate());
                }
            }
        }
        for cut in (0..good.len()).step_by(7) {
            fs::write(&p, &good[..cut]).unwrap();
            assert!(load(&p, root).is_none());
        }
        fs::remove_file(&p).unwrap();
    }

    fn crafted_header(raw_len: u64, count: u32, payload: &[u8]) -> Vec<u8> {
        let root = b"C:\\";
        let mut f = Vec::new();
        f.extend_from_slice(MAGIC);
        f.extend_from_slice(&VERSION.to_le_bytes());
        f.extend_from_slice(&(root.len() as u32).to_le_bytes());
        f.extend_from_slice(root);
        f.extend_from_slice(&1u64.to_le_bytes());
        f.extend_from_slice(&count.to_le_bytes());
        f.extend_from_slice(&raw_len.to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        f.extend_from_slice(payload);
        f
    }

    #[test]
    fn announced_sizes_cannot_trigger_huge_allocations() {
        let p = temp("craft");
        let root = &real("C:\\");
        // Une taille décompressée absurde pour un bloc de 4 octets.
        fs::write(&p, crafted_header(7 << 30, 1, b"abcd")).unwrap();
        assert!(load(&p, root).is_none());
        // Un nombre de blocs sans rapport avec la taille du fichier.
        fs::write(&p, crafted_header(4, 15_000_000, b"abcd")).unwrap();
        assert!(load(&p, root).is_none());
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn the_size_bound_accepts_what_lz4_really_produces() {
        let zeros = vec![0u8; 20 << 20];
        let packed = lz4_flex::block::compress(&zeros);
        assert!(zeros.len() as u64 <= (packed.len() as u64) * 256 + 64);
    }

    #[test]
    fn simultaneous_saves_do_not_corrupt_each_other() {
        let p = temp("simultane");
        let root = &real("C:\\");
        let segs = sample();
        std::thread::scope(|s| {
            for i in 0..8 {
                let (p, segs) = (&p, &segs);
                s.spawn(move || save(p, root, segs, &Provenance { saved_at: i, ..PROVENANCE }).unwrap());
            }
        });
        let back = load(&p, root).expect("fichier valide");
        assert_eq!(back.segments.len(), 2);
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn saving_leaves_no_temporary_behind() {
        let dir = std::env::temp_dir().join(format!("deep_search_cache_dir_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = dir.join("i.dsi");
        save(&p, &real("C:\\"), &sample(), &PROVENANCE).unwrap();
        let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from("i.dsi")]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
