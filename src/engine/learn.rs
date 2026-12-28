//! Apprentissage local : les fichiers que vous ouvrez remontent, surtout pour la
//! recherche qui vous y a menés. Rien ne quitte la machine, et tout s'efface d'un clic.

use std::fs;
use std::io::Write;
use std::path::Path;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use super::index::{entry_hash, hash_bytes};
use super::text::fold;
use crate::platform::{self, index_text};

const MAX_ITEMS: usize = 2000;
const MAX_QUERIES_PER_ITEM: usize = 12;
const HALF_LIFE_DAYS: f32 = 30.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LearnedItem {
    pub path: String,
    pub count: u32,
    pub last: u64,
    #[serde(default)]
    pub queries: Vec<(String, u32)>,
}

#[derive(Clone, Default)]
pub struct Learned {
    items: Vec<LearnedItem>,
    by_hash: FxHashMap<u64, u32>,
}

/// Empreinte d'un chemin complet, identique à celle calculée pendant le parcours de l'index.
pub fn path_hash(full_path: &str) -> u64 {
    let folded = fold(&index_text(Path::new(full_path)));
    match folded.rfind('\\') {
        Some(pos) => {
            let (dir, name) = (&folded[..pos], &folded[pos + 1..]);
            let dir = if dir.len() == 2 && dir.ends_with(':') { &folded[..=pos] } else { dir };
            entry_hash(hash_bytes(dir.as_bytes()), name.as_bytes())
        }
        None => hash_bytes(folded.as_bytes()),
    }
}

impl Learned {
    /// Charge l'historique. Un fichier absent ou illisible donne un historique vide.
    pub fn load(path: &Path) -> Learned {
        let items: Vec<LearnedItem> =
            fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut l = Learned { items, by_hash: FxHashMap::default() };
        l.items.truncate(MAX_ITEMS);
        l.reindex();
        l
    }

    fn reindex(&mut self) {
        self.by_hash = self.items.iter().enumerate().map(|(i, it)| (path_hash(&it.path), i as u32)).collect();
    }

    /// Écriture atomique : un arrêt brutal ne perd jamais tout l'historique.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            platform::create_private_dir(parent)?;
        }
        let tmp = platform::temp_sibling(path);
        platform::create_private(&tmp)?.write_all(&serde_json::to_vec(&self.items).map_err(std::io::Error::other)?)?;
        fs::rename(&tmp, path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.by_hash.clear();
    }

    pub fn record_open(&mut self, full_path: &str, query: &str, now: u64) {
        let h = path_hash(full_path);
        let idx = match self.by_hash.get(&h) {
            Some(&i) => i as usize,
            None => {
                if self.items.len() >= MAX_ITEMS {
                    // Oublier l'élément le moins utile.
                    if let Some(worst) = (0..self.items.len()).min_by(|&a, &b| {
                        let (x, y) = (&self.items[a], &self.items[b]);
                        decayed(x.count, x.last, now).total_cmp(&decayed(y.count, y.last, now))
                    }) {
                        self.items.swap_remove(worst);
                        self.reindex();
                    }
                }
                self.items.push(LearnedItem { path: full_path.to_owned(), count: 0, last: now, queries: Vec::new() });
                let i = self.items.len() - 1;
                self.by_hash.insert(h, i as u32);
                i
            }
        };
        let it = &mut self.items[idx];
        it.count = it.count.saturating_add(1);
        it.last = now;
        let q = fold(query.trim());
        if !q.is_empty() {
            match it.queries.iter_mut().find(|(k, _)| *k == q) {
                Some((_, n)) => *n = n.saturating_add(1),
                None => {
                    if it.queries.len() >= MAX_QUERIES_PER_ITEM {
                        if let Some(pos) = it.queries.iter().enumerate().min_by_key(|(_, (_, n))| *n).map(|(p, _)| p) {
                            it.queries.swap_remove(pos);
                        }
                    }
                    it.queries.push((q, 1));
                }
            }
        }
    }

    /// Bonus de classement d'un élément pour cette requête repliée.
    #[inline]
    pub fn boost(&self, hash: u64, folded_query: &str, now: u64) -> i32 {
        let Some(&i) = self.by_hash.get(&hash) else {
            return 0;
        };
        let it = &self.items[i as usize];
        let mut score = (40.0 * decayed(it.count, it.last, now)).min(200.0) as i32;
        if !folded_query.is_empty() {
            for (q, n) in &it.queries {
                let weight = if q == folded_query {
                    300
                } else if q.starts_with(folded_query) || folded_query.starts_with(q.as_str()) {
                    150
                } else {
                    continue;
                };
                score += weight + (*n as i32 - 1).clamp(0, 10) * 15;
                break;
            }
        }
        score
    }

    /// Fichiers ouverts récemment, du plus récent au plus ancien.
    pub fn recent(&self, n: usize) -> Vec<LearnedItem> {
        let mut v = self.items.clone();
        v.sort_unstable_by_key(|it| std::cmp::Reverse(it.last));
        v.truncate(n);
        v
    }

    pub fn forget(&mut self, full_path: &str) {
        if let Some(i) = self.by_hash.remove(&path_hash(full_path)) {
            self.items.swap_remove(i as usize);
            self.reindex();
        }
    }
}

fn decayed(count: u32, last: u64, now: u64) -> f32 {
    let days = now.saturating_sub(last) as f32 / 86_400.0;
    (1.0 + count as f32).ln() * 0.5f32.powf(days / HALF_LIFE_DAYS)
}

#[cfg(test)]
mod tests {
    use super::super::index::testkit::written;
    use super::*;

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn opening_a_file_boosts_it_most_for_the_same_query() {
        let mut l = Learned::default();
        let path = &written("D:\\Compta\\Facture_EDF.pdf");
        l.record_open(path, "fact", NOW);
        let h = path_hash(path);
        let exact = l.boost(h, "fact", NOW);
        let related = l.boost(h, "facture", NOW);
        let other = l.boost(h, "voiture", NOW);
        assert!(exact > related && related > other && other > 0);
        assert_eq!(l.boost(path_hash(&written("D:\\autre.pdf")), "fact", NOW), 0);
    }

    #[test]
    fn hash_matches_the_index_computation() {
        let dir = fold("D:\\Compta");
        let expect = entry_hash(hash_bytes(dir.as_bytes()), b"facture.pdf");
        assert_eq!(path_hash(&written("D:\\Compta\\FACTURE.pdf")), expect);
        let root = entry_hash(hash_bytes(b"d:\\"), b"a.txt");
        assert_eq!(path_hash(&written("D:\\a.txt")), root);
    }

    #[test]
    fn habits_fade_over_time() {
        let mut l = Learned::default();
        l.record_open(&written("C:\\a.txt"), "", NOW);
        let h = path_hash(&written("C:\\a.txt"));
        assert!(l.boost(h, "", NOW) > l.boost(h, "", NOW + 90 * 86_400));
    }

    #[test]
    fn survives_a_save_and_a_corrupt_file() {
        let p = std::env::temp_dir().join(format!("deep_search_learn_{}.json", std::process::id()));
        let mut l = Learned::default();
        l.record_open(&written("C:\\a.txt"), "abc", NOW);
        l.save(&p).unwrap();
        let back = Learned::load(&p);
        assert_eq!(back.boost(path_hash(&written("C:\\a.txt")), "abc", NOW), l.boost(path_hash(&written("C:\\a.txt")), "abc", NOW));
        fs::write(&p, b"{pas du json").unwrap();
        assert!(Learned::load(&p).is_empty());
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn stays_bounded() {
        let mut l = Learned::default();
        for i in 0..(MAX_ITEMS + 50) {
            l.record_open(&written(&format!("C:\\f{i}.txt")), "", NOW + i as u64);
        }
        assert!(l.items.len() <= MAX_ITEMS);
        for _ in 0..100 {
            for q in 0..40 {
                l.record_open(&written("C:\\f1.txt"), &format!("q{q}"), NOW);
            }
        }
        let i = l.by_hash[&path_hash(&written("C:\\f1.txt"))] as usize;
        assert!(l.items[i].queries.len() <= MAX_QUERIES_PER_ITEM);
    }

    #[test]
    fn forgetting_removes_only_that_item() {
        let mut l = Learned::default();
        l.record_open(&written("C:\\a.txt"), "", NOW);
        l.record_open(&written("C:\\b.txt"), "", NOW);
        l.forget(&written("C:\\a.txt"));
        assert_eq!(l.boost(path_hash(&written("C:\\a.txt")), "", NOW), 0);
        assert!(l.boost(path_hash(&written("C:\\b.txt")), "", NOW) > 0);
    }
}
