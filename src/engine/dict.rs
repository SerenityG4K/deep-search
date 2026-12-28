//! Dictionnaire des mots présents dans vos noms de fichiers. Il permet de corriger
//! une faute en quelques millisecondes : on compare le mot tapé aux mots réellement
//! présents sur vos disques, et non à chaque fichier.

use std::sync::Arc;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::index::{Segment, hash_bytes};
use super::lexicon::NOISE_PRIOR;
use super::text::{self, EDIT, for_each_token, letter_mask, phonetic, typo_budget, typo_distance};

const MIN_TOKEN: usize = 3;
const MAX_TOKEN: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Typo,
    Phonetic,
}

#[derive(Clone, Debug)]
pub struct Expansion {
    pub token: String,
    pub cost: u32,
    pub source: Source,
    pub freq: u32,
}

#[derive(Default)]
pub struct TokenDict {
    arena: Vec<u8>,
    offs: Vec<u32>,
    masks: Vec<u32>,
    phon: Vec<u64>,
    freq: Vec<u32>,
}

fn keep_token(t: &str) -> bool {
    (MIN_TOKEN..=MAX_TOKEN).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_lowercase())
}

fn add_segment(map: &mut FxHashMap<Box<str>, u32>, seg: &Segment) {
    for dir in &seg.dirs {
        if dir.prior <= NOISE_PRIOR {
            continue;
        }
        let range = dir.first as usize..(dir.first + dir.count) as usize;
        for e in &seg.entries[range] {
            let name = String::from_utf8_lossy(seg.name_bytes(e));
            let stem = match name.rfind('.') {
                Some(dot) if dot > 0 && e.ext_len > 0 => &name[..dot],
                _ => &name[..],
            };
            for_each_token(stem, |t| {
                if keep_token(t) {
                    match map.get_mut(t) {
                        Some(n) => *n = n.saturating_add(1),
                        None => {
                            map.insert(t.into(), 1);
                        }
                    }
                }
            });
        }
    }
}

impl TokenDict {
    pub fn build(segments: &[Arc<Segment>]) -> TokenDict {
        let merged = segments
            .par_iter()
            .fold(FxHashMap::default, |mut map, seg| {
                add_segment(&mut map, seg);
                map
            })
            .reduce(FxHashMap::default, |mut a, mut b| {
                if a.len() < b.len() {
                    std::mem::swap(&mut a, &mut b);
                }
                for (k, v) in b {
                    *a.entry(k).or_insert(0) += v;
                }
                a
            });
        let mut tokens: Vec<(Box<str>, u32)> = merged.into_iter().collect();
        tokens.par_sort_unstable_by(|a, b| a.0.cmp(&b.0));

        let phon: Vec<u64> = tokens.par_iter().map(|(t, _)| hash_bytes(phonetic(t).as_bytes())).collect();
        let masks: Vec<u32> = tokens.par_iter().map(|(t, _)| letter_mask(t.as_bytes())).collect();
        let total: usize = tokens.iter().map(|(t, _)| t.len()).sum();
        let mut arena = Vec::with_capacity(total);
        let mut offs = Vec::with_capacity(tokens.len() + 1);
        let mut freq = Vec::with_capacity(tokens.len());
        for (t, n) in &tokens {
            offs.push(arena.len() as u32);
            arena.extend_from_slice(t.as_bytes());
            freq.push(*n);
        }
        offs.push(arena.len() as u32);
        TokenDict { arena, offs, masks, phon, freq }
    }

    pub fn len(&self) -> usize {
        self.freq.len()
    }

    pub fn is_empty(&self) -> bool {
        self.freq.is_empty()
    }

    #[inline]
    fn token(&self, i: usize) -> &[u8] {
        &self.arena[self.offs[i] as usize..self.offs[i + 1] as usize]
    }

    fn lower_bound(&self, needle: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.token(mid) < needle {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    pub fn contains(&self, word: &str) -> bool {
        let i = self.lower_bound(word.as_bytes());
        i < self.len() && self.token(i) == word.as_bytes()
    }

    /// Vrai si un mot du dictionnaire commence par `prefix` : l'utilisateur est sans doute
    /// en train de taper, ce n'est pas une faute.
    pub fn has_prefix(&self, prefix: &str) -> bool {
        let i = self.lower_bound(prefix.as_bytes());
        i < self.len() && self.token(i).starts_with(prefix.as_bytes())
    }

    /// Mots proches de `term` par l'écriture ou par le son, du plus probable au moins probable.
    pub fn expand(&self, term: &str, limit: usize) -> Vec<Expansion> {
        let bytes = term.as_bytes();
        if bytes.len() < MIN_TOKEN || bytes.len() > MAX_TOKEN || !bytes.iter().all(u8::is_ascii_lowercase) {
            return Vec::new();
        }
        let budget = typo_budget(bytes.len());
        let mask = letter_mask(bytes);
        let phon = hash_bytes(phonetic(term).as_bytes());
        let phonetic_ok = bytes.len() >= 4;
        // Une faute change au plus deux lettres de l'alphabet utilisé.
        let max_mask_diff = (budget / EDIT + 1) * 2;
        let short = bytes.len() <= 4;

        let mut found: Vec<Expansion> = (0..self.len())
            .into_par_iter()
            .filter_map(|i| {
                let tok = self.token(i);
                if tok == bytes {
                    return None;
                }
                if phonetic_ok && self.phon[i] == phon {
                    return Some(self.expansion(i, 1, Source::Phonetic));
                }
                let same_start = tok[0] == bytes[0];
                if tok.len().abs_diff(bytes.len()) as u32 > budget
                    || (self.masks[i] ^ mask).count_ones() > max_mask_diff
                    || (short && !same_start)
                {
                    return None;
                }
                // On se trompe rarement sur la première lettre : moins d'indulgence dans ce cas.
                let allowed = if same_start { budget } else { budget.min(EDIT) };
                typo_distance(bytes, tok, allowed).map(|cost| self.expansion(i, cost, Source::Typo))
            })
            .collect();
        // À coût égal, le mot de longueur la plus proche, puis le plus fréquent sur ces disques.
        let gap = |e: &Expansion| e.token.len().abs_diff(bytes.len());
        found.sort_unstable_by(|a, b| {
            a.cost.cmp(&b.cost).then(gap(a).cmp(&gap(b))).then(b.freq.cmp(&a.freq)).then(a.token.cmp(&b.token))
        });
        found.truncate(limit);
        found
    }

    fn expansion(&self, i: usize, cost: u32, source: Source) -> Expansion {
        Expansion {
            token: String::from_utf8_lossy(self.token(i)).into_owned(),
            cost,
            source,
            freq: self.freq[i],
        }
    }
}

/// Vrai si le mot n'existe pas tel quel et ne peut pas être le début d'un autre mot.
pub fn looks_misspelt(dict: &TokenDict, word: &str) -> bool {
    !dict.is_empty() && !dict.contains(word) && !dict.has_prefix(word) && text::stem(word).is_none_or(|s| !dict.contains(&s))
}

#[cfg(test)]
mod tests {
    use super::super::index::testkit::segment;
    use super::*;

    fn dict(names: &[&str]) -> TokenDict {
        let items: Vec<(&str, &str, u64, u32)> = names.iter().map(|n| ("C:\\Users\\x", *n, 0, 0)).collect();
        TokenDict::build(&[Arc::new(segment(&items))])
    }

    #[test]
    fn collects_alphabetic_words_with_their_frequency() {
        let d = dict(&["Rapport_Final.pdf", "rapport-2024.docx", "MonContrat.txt", "ab.txt"]);
        assert!(d.contains("rapport") && d.contains("final") && d.contains("contrat"));
        assert!(!d.contains("ab"));
        assert!(!d.contains("pdf"), "les extensions ne sont pas du vocabulaire");
        assert!(!d.contains("2024"));
        let e = d.expand("rapprot", 5);
        assert_eq!(e[0].token, "rapport");
        assert_eq!(e[0].freq, 2);
    }

    #[test]
    fn corrects_typos_and_sounds() {
        let d = dict(&["photos_vacances.zip", "contrat.pdf", "factures.xlsx", "voiture.png"]);
        assert_eq!(d.expand("fotos", 3)[0].token, "photos");
        assert_eq!(d.expand("fotos", 3)[0].source, Source::Phonetic);
        assert_eq!(d.expand("kontrat", 3)[0].token, "contrat");
        assert_eq!(d.expand("facutres", 3)[0].token, "factures");
    }

    #[test]
    fn the_best_correction_is_the_closest_word() {
        let d = dict(&["seaport.txt", "export.rs", "tetrapod.bin", "rapport.pdf", "report.py"]);
        let found = d.expand("raport", 10);
        assert_eq!(found[0].token, "rapport");
        let names: Vec<&str> = found.iter().map(|e| e.token.as_str()).collect();
        assert!(names.contains(&"report"));
        for noise in ["seaport", "export", "tetrapod"] {
            assert!(!names.contains(&noise), "{noise} ne ressemble pas à raport : {names:?}");
        }
    }

    #[test]
    fn the_closest_length_wins_between_words_that_sound_alike() {
        let d = dict(&["contrast.txt", "contrast_2.txt", "contrast_3.txt", "contrat.pdf"]);
        assert_eq!(d.expand("kontrat", 3)[0].token, "contrat");
    }

    #[test]
    fn short_words_keep_their_first_letter() {
        let d = dict(&["chat.txt", "plat.txt"]);
        let got: Vec<String> = d.expand("chot", 5).into_iter().map(|e| e.token).collect();
        assert!(got.contains(&"chat".to_owned()));
        assert!(!got.contains(&"plat".to_owned()));
    }

    #[test]
    fn numbers_and_foreign_scripts_are_not_corrected() {
        let d = dict(&["rapport_2024.pdf"]);
        assert!(d.expand("2023", 3).is_empty());
        assert!(d.expand("日本語", 3).is_empty());
    }

    #[test]
    fn typing_in_progress_is_not_a_typo() {
        let d = dict(&["rapport.pdf"]);
        assert!(!looks_misspelt(&d, "rapp"));
        assert!(!looks_misspelt(&d, "rapport"));
        assert!(!looks_misspelt(&d, "rapports"));
        assert!(looks_misspelt(&d, "raport"));
    }

    #[test]
    fn noise_locations_do_not_feed_the_vocabulary() {
        let seg = segment(&[("C:\\Windows\\WinSxS\\x", "junkword.dll", 0, 0), ("C:\\Users\\me", "propre.txt", 0, 0)]);
        let d = TokenDict::build(&[Arc::new(seg)]);
        assert!(d.contains("propre"));
        assert!(!d.contains("junkword"));
    }
}
