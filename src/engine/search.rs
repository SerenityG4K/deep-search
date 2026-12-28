//! Recherche : filtres stricts, puis correspondance mot à mot à plusieurs niveaux,
//! puis classement combinant qualité du match, emplacement, fraîcheur et habitudes.
//!
//! Deux paliers : d'abord tout ce qui correspond vraiment (nom exact, début de mot,
//! sous-chaîne, pluriel, synonyme, sigle) ; si cela donne peu de résultats, on ajoute
//! les correspondances approchées (fautes, son, lettres dans l'ordre).

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
use memchr::memmem::Finder;
use rayon::prelude::*;

use super::dict::{self, Source, TokenDict};
use super::index::{
    DirRec, Entry, F_CLOUD, F_DIR, F_HIDDEN, F_LINK, F_SYSTEM, SEVERAL_WORDS, Segment, entry_hash,
};
use super::learn::Learned;
use super::lexicon::{self, Kind};
use super::query::{self, Query, Soft, SortKey, Target};
use super::text::{self, fold_with_map, is_word_byte, is_word_start, letter_mask};

/// En dessous de ce nombre de résultats, on ajoute les correspondances approchées.
const FUZZY_THRESHOLD: u64 = 40;
const CHUNK: usize = 16 * 1024;
const MAX_EXPANSIONS: usize = 48;

/// Pourquoi un résultat est là : affiché dans le détail de chaque résultat.
pub mod why {
    pub const EXACT: u32 = 1 << 0;
    pub const PREFIX: u32 = 1 << 1;
    pub const WORD: u32 = 1 << 2;
    pub const SUBSTRING: u32 = 1 << 3;
    pub const PLURAL: u32 = 1 << 4;
    pub const SYNONYM: u32 = 1 << 5;
    pub const ACRONYM: u32 = 1 << 6;
    pub const TYPO: u32 = 1 << 7;
    pub const SOUND: u32 = 1 << 8;
    pub const LETTERS: u32 = 1 << 9;
    pub const PATH: u32 = 1 << 10;
    pub const FAMILY: u32 = 1 << 11;
    pub const DATE: u32 = 1 << 12;
    pub const EXTENSION: u32 = 1 << 13;
    pub const RECENT: u32 = 1 << 14;
    pub const HABIT: u32 = 1 << 15;
    pub const PERSONAL: u32 = 1 << 16;
    pub const CONTENT: u32 = 1 << 17;
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub seg: u32,
    pub idx: u32,
    pub rank: u64,
    pub score: i32,
    pub why: u32,
    /// Trouvé uniquement grâce à la correspondance approchée.
    pub fuzzy: bool,
}

/// État immuable partagé par les recherches.
pub struct Snapshot {
    pub segments: Vec<Arc<Segment>>,
    pub dict: Arc<TokenDict>,
    pub version: u64,
}

impl Snapshot {
    pub fn empty() -> Snapshot {
        Snapshot { segments: Vec::new(), dict: Arc::new(TokenDict::default()), version: 0 }
    }

    pub fn entry_count(&self) -> u64 {
        self.segments.iter().map(|s| s.entries.len() as u64).sum()
    }

    pub fn resolve(&self, hit: &Hit) -> Option<(&Segment, &Entry)> {
        let seg = self.segments.get(hit.seg as usize)?;
        let e = seg.entries.get(hit.idx as usize)?;
        Some((seg, e))
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchOptions {
    pub limit: usize,
    pub hide_hidden: bool,
    pub strict: bool,
    pub sort: Option<SortKey>,
    /// Secondes Unix.
    pub now: u32,
    /// Écran d'accueil : seulement les fichiers de vos dossiers personnels.
    pub personal_only: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    Anywhere,
    WordStart,
    WholeWord,
}

struct Variant {
    needle: Box<[u8]>,
    finder: Finder<'static>,
    /// Pour mille : réduit le score des formes éloignées du mot tapé.
    weight: i32,
    rule: Rule,
    why: u32,
}

impl Variant {
    fn new(text: &str, weight: i32, rule: Rule, why: u32) -> Variant {
        Variant {
            needle: text.as_bytes().into(),
            finder: Finder::new(text.as_bytes()).into_owned(),
            weight,
            rule,
            why,
        }
    }
}

struct FuzzySet {
    ac: AhoCorasick,
    /// Lettres de chaque forme, sans les ensembles qui en contiennent un autre.
    masks: Vec<u32>,
    scores: Vec<(i32, u32)>,
}

pub struct CompiledTerm {
    pub text: String,
    variants: Vec<Variant>,
    soft: Option<Soft>,
    /// Ce mot désigne d'abord un type : les fichiers de ce type passent devant les noms.
    type_first: bool,
    acronym: bool,
    letters: bool,
    /// Lettres du mot : un nom qui n'en a pas certaines ne peut pas les donner dans l'ordre.
    mask: u32,
    fuzzy: Option<FuzzySet>,
}

/// Requête prête à exécuter ; sert aussi à placer le surlignage.
pub struct Compiled {
    pub query: Query,
    pub terms: Vec<CompiledTerm>,
    excludes: Vec<Finder<'static>>,
    in_paths: Vec<Finder<'static>>,
    exts: Vec<Vec<u8>>,
    folded_query: String,
    hide_hidden: bool,
    personal_only: bool,
    /// Un filtre sur le type, la taille ou la date peut écarter l'essentiel de l'index.
    narrow: bool,
    /// La requête décrit des fichiers sans les nommer : `pdf de la semaine dernière`.
    describes: bool,
    /// `dernières photos` : triés par date, des noms qui contiennent « photo » prendraient la
    /// tête de la liste. Seuls comptent les fichiers du type annoncé.
    only_types: bool,
    sort: SortKey,
    now: u32,
}

impl Compiled {
    /// Tri réellement appliqué : le choix de l'interface, sinon celui de la requête.
    pub fn sort(&self) -> SortKey {
        self.sort
    }

    pub fn new(query: Query, opts: &SearchOptions) -> Compiled {
        let mut terms: Vec<CompiledTerm> = query.terms.iter().map(|t| compile_term(t, opts.strict)).collect();
        let is_date = |t: &CompiledTerm| matches!(t.soft, Some(Soft::Date(..)));
        let bounded = query.date.is_some() || query.size.is_some() || terms.iter().any(is_date);
        let describes = bounded && terms.iter().all(|t| t.soft.is_some()) && !terms.iter().all(is_date);
        let ordered = query.sort.is_some_and(|s| s != SortKey::Relevance);
        let only_types = ordered && !terms.is_empty() && terms.iter().all(|t| t.soft.is_some() && !is_date(t));
        for term in &mut terms {
            term.type_first |= describes && !is_date(term);
        }
        let excludes = query.excludes.iter().map(|x| Finder::new(x.as_bytes()).into_owned()).collect();
        let in_paths = query.in_paths.iter().map(|x| Finder::new(x.as_bytes()).into_owned()).collect();
        let exts = query.exts.iter().map(|x| x.as_bytes().to_vec()).collect();
        let sort = opts.sort.or(query.sort).unwrap_or_default();
        let folded_query = text::fold(query.raw.trim());
        Compiled {
            terms,
            excludes,
            in_paths,
            exts,
            folded_query,
            hide_hidden: opts.hide_hidden && !query.include_hidden,
            personal_only: opts.personal_only,
            narrow: query.target != Target::Any || !query.kinds.is_empty() || query.size.is_some() || query.date.is_some(),
            describes,
            only_types,
            sort,
            now: opts.now,
            query,
        }
    }

    /// Plages du nom d'origine à surligner.
    pub fn highlight_name(&self, name: &str) -> Vec<Range<usize>> {
        let (folded, map) = fold_with_map(name);
        let norm = folded.as_bytes();
        let orig = (name.len() == folded.len()).then_some(name.as_bytes());
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for term in &self.terms {
            let found = direct_ranges(term, norm, orig);
            let found = if found.is_empty() { fuzzy_ranges(term, norm, orig) } else { found };
            ranges.extend(found);
        }
        finish_ranges(ranges, &map)
    }

    /// Plages à surligner dans un texte libre (extrait de contenu, aperçu).
    pub fn highlight_text(&self, text: &str) -> Vec<Range<usize>> {
        const MAX_MARKS: usize = 300;
        let (folded, map) = fold_with_map(text);
        let norm = folded.as_bytes();
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let needles = self.terms.iter().map(|t| t.text.as_str()).chain(self.query.content.iter().map(String::as_str));
        for needle in needles {
            if needle.is_empty() {
                continue;
            }
            let finder = Finder::new(needle.as_bytes());
            ranges.extend(finder.find_iter(norm).take(MAX_MARKS).map(|pos| pos..pos + needle.len()));
        }
        ranges.sort_by_key(|r| r.start);
        ranges.truncate(MAX_MARKS);
        finish_ranges(ranges, &map)
    }

    /// Plages du chemin de dossier à surligner.
    pub fn highlight_path(&self, path: &str) -> Vec<Range<usize>> {
        let (folded, map) = fold_with_map(path);
        let norm = folded.as_bytes();
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for term in &self.terms {
            ranges.extend(direct_ranges_only(term, norm));
        }
        for finder in &self.in_paths {
            for pos in finder.find_iter(norm).take(4) {
                ranges.push(pos..pos + finder.needle().len());
            }
        }
        finish_ranges(ranges, &map)
    }

    /// Filtres qui ne lisent que la fiche de l'élément, jamais son nom.
    #[inline]
    fn passes_cheap_filters(&self, e: &Entry) -> bool {
        let q = &self.query;
        if self.hide_hidden && e.flags & (F_HIDDEN | F_SYSTEM) != 0 {
            return false;
        }
        match q.target {
            Target::Files if e.flags & F_DIR != 0 => return false,
            Target::Folders if e.flags & F_DIR == 0 => return false,
            _ => {}
        }
        if !q.kinds.is_empty() && !q.kinds.contains(e.kind) {
            return false;
        }
        if let Some((lo, hi)) = q.size {
            if e.flags & F_DIR != 0 || e.size < lo || e.size > hi {
                return false;
            }
        }
        if let Some((from, to)) = q.date {
            if e.mtime < from || e.mtime >= to {
                return false;
            }
        }
        true
    }

    /// Filtres stricts, sans rien regarder au texte recherché. Sert aussi à la recherche dans le contenu.
    #[inline]
    fn passes_filters(&self, seg: &Segment, e: &Entry) -> bool {
        if !self.passes_cheap_filters(e) {
            return false;
        }
        if !self.exts.is_empty() {
            let ext = seg.ext_bytes(e);
            if !self.exts.iter().any(|x| x.as_slice() == ext) {
                return false;
            }
        }
        for pat in &self.query.patterns {
            let hay = if pat.on_folded { seg.norm_bytes(e) } else { seg.name_bytes(e) };
            if !pat.regex.is_match(hay) {
                return false;
            }
        }
        for x in &self.excludes {
            if x.find(seg.norm_bytes(e)).is_some() {
                return false;
            }
        }
        true
    }
}

fn compile_term(t: &query::Term, strict: bool) -> CompiledTerm {
    use why::*;
    let mut variants = vec![Variant::new(&t.text, 1000, Rule::Anywhere, 0)];
    for alt in &t.alts {
        if alt.as_bytes() != t.text.as_bytes() {
            variants.push(Variant::new(alt, 1000, Rule::Anywhere, 0));
        }
    }
    let plain = !strict && !t.literal;
    if plain {
        if let Some(st) = text::stem(&t.text) {
            // En début de mot seulement : `fotos` ne doit pas trouver `infotocap`.
            variants.push(Variant::new(&st, 960, Rule::WordStart, PLURAL));
        }
        let mut seen: Vec<&'static str> = Vec::new();
        let stem = text::stem(&t.text);
        let mut bases: Vec<&str> = vec![t.text.as_str()];
        if let Some(st) = stem.as_deref() {
            bases.push(st);
        }
        for base in bases {
            for syn in lexicon::synonyms_of(base) {
                if !seen.contains(&syn) {
                    seen.push(syn);
                    // Les synonymes courts (`car`, `bak`) ne valent que comme mots entiers.
                    let rule = if syn.len() <= 3 { Rule::WholeWord } else { Rule::WordStart };
                    variants.push(Variant::new(syn, 620, rule, SYNONYM));
                }
            }
        }
    }
    let alpha = t.text.bytes().all(|b| b.is_ascii_lowercase());
    CompiledTerm {
        text: t.text.clone(),
        variants,
        soft: if strict { None } else { t.soft.clone() },
        type_first: !strict && names_an_extension(t),
        acronym: plain && alpha && (2..=8).contains(&t.text.len()),
        letters: plain && alpha && t.text.len() >= 3,
        mask: letter_mask(t.text.as_bytes()),
        fuzzy: None,
    }
}

/// Meilleure correspondance directe de ce mot dans le nom.
#[inline]
fn score_direct(term: &CompiledTerm, norm: &[u8], orig: Option<&[u8]>, stem_len: usize) -> Option<(i32, u32)> {
    use why::*;
    let mut best: Option<(i32, u32)> = None;
    for v in &term.variants {
        if best.is_some() && v.weight < 1000 {
            break;
        }
        for pos in v.finder.find_iter(norm).take(4) {
            let end = pos + v.needle.len();
            let starts = is_word_start(norm, orig, pos);
            let ends = end >= norm.len() || !is_word_byte(norm[end]) || is_word_start(norm, orig, end);
            match v.rule {
                Rule::WordStart if !starts => continue,
                Rule::WholeWord if !(starts && ends) => continue,
                _ => {}
            }
            let cov = (v.needle.len() * 100 / stem_len.max(1)).min(100) as i32;
            let (s, w) = if pos >= stem_len && stem_len < norm.len() {
                (420, EXTENSION)
            } else if pos == 0 && end >= stem_len {
                (1000, EXACT)
            } else if pos == 0 && ends {
                // `cv` dans `CV_Dupont.pdf` : un mot entier en tête de nom.
                (860 + cov, PREFIX)
            } else if pos == 0 {
                (800 + cov, PREFIX)
            } else if starts && ends {
                (740 + cov / 2, WORD)
            } else if starts {
                (680 + cov / 2, WORD)
            } else {
                (500 + cov / 3, SUBSTRING)
            };
            let s = s * v.weight / 1000;
            if best.is_none_or(|(b, _)| s > b) {
                best = Some((s, w | v.why));
            }
        }
    }
    best
}

/// Les lettres correspondent-elles aux initiales des mots du nom ? (`gs` pour `gui_search`)
fn acronym_score(letters: &[u8], norm: &[u8], orig: Option<&[u8]>, stem_len: usize) -> Option<i32> {
    let mut j = 0;
    let mut initials = 0;
    let mut matched_first = false;
    for i in 0..stem_len.min(norm.len()) {
        if !is_word_byte(norm[i]) || !is_word_start(norm, orig, i) {
            continue;
        }
        if j < letters.len() && norm[i] == letters[j] {
            if j == 0 && initials == 0 {
                matched_first = true;
            }
            j += 1;
        }
        initials += 1;
    }
    if j < letters.len() || initials < 2 {
        return None;
    }
    let mut s = if initials == letters.len() { 690 } else { 600 };
    if matched_first {
        s += 20;
    }
    Some(s)
}

fn acronym_positions(letters: &[u8], norm: &[u8], orig: Option<&[u8]>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut j = 0;
    for i in 0..norm.len() {
        if j < letters.len() && is_word_byte(norm[i]) && is_word_start(norm, orig, i) && norm[i] == letters[j] {
            out.push(i);
            j += 1;
        }
    }
    if j == letters.len() { out } else { Vec::new() }
}

/// Lettres dans l'ordre, en récompensant les débuts de mots et les suites contiguës.
fn subsequence(needle: &[u8], hay: &[u8], orig: Option<&[u8]>, positions: Option<&mut Vec<usize>>) -> Option<i32> {
    let n = needle.len();
    if n == 0 || hay.len() < n {
        return None;
    }
    let mut j = 0;
    let mut end = 0;
    for (i, &c) in hay.iter().enumerate() {
        if c == needle[j] {
            j += 1;
            if j == n {
                end = i;
                break;
            }
        }
    }
    if j < n {
        return None;
    }
    let mut k = n;
    let mut start = end;
    for i in (0..=end).rev() {
        if hay[i] == needle[k - 1] {
            k -= 1;
            if k == 0 {
                start = i;
                break;
            }
        }
    }
    let mut score = if start == 0 { 6 } else { 0 };
    let mut boundary = 0;
    let mut contiguous = 0;
    let mut prev: Option<usize> = None;
    let mut out = positions;
    let mut j = 0;
    for i in start..=end {
        if hay[i] == needle[j] {
            if is_word_start(hay, orig, i) {
                score += 8;
                boundary += 1;
            }
            match prev {
                Some(p) if p + 1 == i => {
                    score += 6;
                    contiguous += 1;
                }
                Some(p) => score -= (i - p - 1).min(8) as i32,
                None => {}
            }
            prev = Some(i);
            if let Some(v) = out.as_deref_mut() {
                v.push(i);
            }
            j += 1;
            if j == n {
                break;
            }
        }
    }
    // Des lettres éparpillées au hasard ne valent pas un résultat.
    if (boundary + contiguous + 1) * 10 < n * 7 {
        return None;
    }
    Some(120 + (score * 260 / (n as i32 * 14 + 6)).clamp(0, 260))
}

fn score_fuzzy(
    term: &CompiledTerm,
    letters: u32,
    norm: &[u8],
    orig: Option<&[u8]>,
    stem_len: usize,
) -> Option<(i32, u32)> {
    let mut best: Option<(i32, u32)> = None;
    if let Some(f) = term.fuzzy.as_ref().filter(|f| f.masks.iter().any(|m| letters & m == *m)) {
        for m in f.ac.find_iter(norm) {
            let (start, end) = (m.start(), m.end());
            let ends = end >= norm.len() || !is_word_byte(norm[end]) || is_word_start(norm, orig, end);
            if is_word_start(norm, orig, start) && ends {
                let (s, w) = f.scores[m.pattern().as_usize()];
                // Comme pour un match exact, couvrir tout le nom vaut mieux qu'un mot au milieu.
                let s = s + if start == 0 && end >= stem_len {
                    120
                } else if start == 0 {
                    60
                } else {
                    0
                };
                if best.is_none_or(|(b, _)| s > b) {
                    best = Some((s, w));
                }
            }
        }
    }
    if best.is_none() && term.letters && letters & term.mask == term.mask {
        if let Some(s) = subsequence(term.text.as_bytes(), norm, orig, None) {
            best = Some((s, why::LETTERS));
        }
    }
    best
}

fn direct_ranges(term: &CompiledTerm, norm: &[u8], orig: Option<&[u8]>) -> Vec<Range<usize>> {
    let mut out = direct_ranges_only(term, norm);
    if out.is_empty() && term.acronym {
        out.extend(acronym_positions(term.text.as_bytes(), norm, orig).into_iter().map(|p| p..p + 1));
    }
    out
}

fn direct_ranges_only(term: &CompiledTerm, norm: &[u8]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for v in &term.variants {
        for pos in v.finder.find_iter(norm).take(8) {
            let end = pos + v.needle.len();
            let starts = is_word_start(norm, None, pos);
            let ends = end >= norm.len() || !is_word_byte(norm[end]);
            match v.rule {
                Rule::WordStart if !starts => continue,
                Rule::WholeWord if !(starts && ends) => continue,
                _ => {}
            }
            out.push(pos..end);
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn fuzzy_ranges(term: &CompiledTerm, norm: &[u8], orig: Option<&[u8]>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if let Some(f) = &term.fuzzy {
        for m in f.ac.find_iter(norm) {
            if is_word_start(norm, orig, m.start()) {
                out.push(m.start()..m.end());
            }
        }
    }
    if out.is_empty() && term.letters {
        let mut pos = Vec::new();
        if subsequence(term.text.as_bytes(), norm, orig, Some(&mut pos)).is_some() {
            out.extend(pos.into_iter().map(|p| p..p + 1));
        }
    }
    out
}

/// Fusionne les plages repliées puis les ramène sur le texte d'origine.
fn finish_ranges(mut ranges: Vec<Range<usize>>, map: &[(u32, u32)]) -> Vec<Range<usize>> {
    ranges.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        let (Some(first), Some(last)) = (map.get(r.start), r.end.checked_sub(1).and_then(|e| map.get(e))) else {
            continue;
        };
        let (s, e) = (first.0 as usize, last.1 as usize);
        match out.last_mut() {
            Some(prev) if s <= prev.end => prev.end = prev.end.max(e),
            _ => out.push(s..e),
        }
    }
    out
}

/// `pdf` ou `mp4` : le mot est lui-même l'extension du type qu'il désigne.
fn names_an_extension(t: &query::Term) -> bool {
    match &t.soft {
        Some(Soft::Kinds(kinds)) => {
            let kind = lexicon::kind_of_ext(&t.text);
            kind != Kind::Other && kinds.contains(kind as u8)
        }
        Some(Soft::Exts(list)) => list.contains(&t.text),
        _ => false,
    }
}

/// Note d'un nom qui contient un mot désignant d'abord un type. Un fichier d'un autre type
/// reste proposé, mais plus bas.
fn weigh_by_type(name_score: i32, right_type: bool, is_dir: bool, describes: bool) -> i32 {
    match right_type {
        true => TYPE_SCORE + name_score / 10,
        false if describes => name_score / 2,
        false if is_dir => name_score,
        false => name_score * 4 / 5,
    }
}

#[inline]
fn soft_matches(soft: &Soft, seg: &Segment, e: &Entry) -> Option<u32> {
    match soft {
        Soft::Kinds(k) if k.contains(e.kind) => Some(why::FAMILY),
        Soft::Exts(list) => {
            let ext = seg.ext_bytes(e);
            list.iter().any(|x| x.as_bytes() == ext).then_some(why::FAMILY)
        }
        Soft::Folder if e.flags & F_DIR != 0 => Some(why::FAMILY),
        Soft::Date(from, to) if e.mtime >= *from && e.mtime < *to => Some(why::DATE),
        _ => None,
    }
}

/// Signaux indépendants du texte : emplacement, profondeur, fraîcheur, famille.
#[inline]
fn signals(e: &Entry, dir: &DirRec, now: u32) -> (i32, u32) {
    use why::*;
    let mut flags = 0;
    let mut s = dir.prior as i32;
    if dir.prior >= 40 {
        flags |= PERSONAL;
    }
    s -= (dir.depth.saturating_sub(3) as i32 * 4).min(40);
    let age = now.saturating_sub(e.mtime);
    const DAY: u32 = 86_400;
    s += if age < DAY {
        flags |= RECENT;
        60
    } else if age < 7 * DAY {
        flags |= RECENT;
        45
    } else if age < 30 * DAY {
        30
    } else if age < 365 * DAY {
        12
    } else {
        0
    };
    s += match Kind::from_u8(e.kind) {
        Kind::System => -50,
        Kind::Other => -5,
        Kind::Folder => 10,
        Kind::Document | Kind::Pdf | Kind::Spreadsheet | Kind::Presentation => 20,
        Kind::Image | Kind::Video | Kind::Audio | Kind::Text | Kind::Archive => 10,
        _ => 0,
    };
    if e.flags & (F_HIDDEN | F_SYSTEM) != 0 {
        s -= 80;
    }
    if e.flags & F_LINK != 0 {
        s -= 10;
    }
    (s, flags)
}

/// Un bit par élément.
struct Bits(Vec<u64>);

impl Bits {
    fn new(len: usize) -> Bits {
        Bits(vec![0; len.div_ceil(64)])
    }

    #[inline]
    fn set(&mut self, i: usize) {
        self.0[i >> 6] |= 1 << (i & 63);
    }

    #[inline]
    fn get(&self, i: usize) -> bool {
        self.0[i >> 6] & (1 << (i & 63)) != 0
    }

    fn set_range(&mut self, range: Range<usize>) {
        for i in range {
            self.set(i);
        }
    }
}

/// Signale chaque élément d'un bloc de texte où `find` trouve quelque chose. Chercher
/// dans le bloc entier évite de relancer la recherche sur chaque nom : c'est ce qui rend
/// une requête instantanée sur des millions de fichiers.
///
/// `find` donne la position suivante à partir d'un décalage, `count` et `end_of`
/// décrivent les éléments, rangés dans l'ordre du texte. Une occurrence à cheval sur deux
/// noms est signalée aussi : c'est à l'appelant de vérifier chaque candidat.
fn mark_hits(
    mut at: usize,
    count: usize,
    find: impl Fn(usize) -> Option<usize>,
    end_of: impl Fn(usize) -> usize,
    mut mark: impl FnMut(usize),
) {
    const NEARBY: usize = 8;
    let mut i = 0;
    while let Some(pos) = find(at) {
        // Les occurrences fréquentes sont voisines ; les rares demandent un grand saut.
        let near = (i + NEARBY).min(count);
        while i < near && end_of(i) <= pos {
            i += 1;
        }
        if i == near {
            let (mut lo, mut hi) = (i, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if end_of(mid) <= pos {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            i = lo;
        }
        if i >= count {
            return;
        }
        mark(i);
        at = end_of(i);
        i += 1;
    }
}

/// Pré-calcul par segment : ce que chaque dossier apporte, une seule fois par requête.
struct SegCtx {
    /// Par dossier : mots trouvés dans le chemin, mots trouvés dans le dernier composant.
    masks: Vec<(u16, u16)>,
    /// Par mot : les éléments dont le chemin contient ce mot.
    in_path: Vec<Option<Bits>>,
    allowed: Vec<bool>,
}

/// Note d'un fichier du type demandé par un mot qui désigne d'abord un type.
const TYPE_SCORE: i32 = 900;

/// Nombre de mots suivis dans les chemins : la taille d'un masque de dossier.
const PATH_TERMS: usize = 16;

fn variant_in_path(v: &Variant, hay: &[u8]) -> bool {
    v.finder.find_iter(hay).take(4).any(|pos| match v.rule {
        Rule::Anywhere => true,
        Rule::WordStart => is_word_start(hay, None, pos),
        Rule::WholeWord => {
            let end = pos + v.needle.len();
            is_word_start(hay, None, pos) && (end >= hay.len() || !is_word_byte(hay[end]))
        }
    })
}

/// Un dossier de la personne, et non d'un outil qui range ses affaires chez elle : par
/// convention, ceux-là commencent par un point (`.cargo`, `.vscode`).
fn is_personal(prior: i16, path: &[u8]) -> bool {
    prior >= 20 && !path.windows(2).any(|w| w == b"\\.")
}

fn prepare_segment(seg: &Segment, c: &Compiled) -> SegCtx {
    let mut masks = Vec::new();
    let mut in_path = Vec::new();
    if !c.terms.is_empty() {
        masks = vec![(0u16, 0u16); seg.dirs.len()];
        let dir_end = |i: usize| {
            let d = &seg.dirs[i];
            d.norm_off as usize + d.norm_len as usize
        };
        for (t, term) in c.terms.iter().enumerate().take(PATH_TERMS) {
            let bit = 1u16 << t;
            let mut bits: Option<Bits> = None;
            for v in &term.variants {
                let find = |at: usize| v.finder.find(&seg.dir_text[at..]).map(|p| at + p);
                mark_hits(0, seg.dirs.len(), find, dir_end, |i| {
                    // La première forme trouvée dans le chemin décide.
                    if masks[i].0 & bit != 0 {
                        return;
                    }
                    let d = &seg.dirs[i];
                    let path = seg.dir_norm(d);
                    if !variant_in_path(v, path) {
                        return;
                    }
                    masks[i].0 |= bit;
                    let leaf_start = memchr::memrchr(b'\\', path).map_or(0, |p| p + 1);
                    if variant_in_path(v, &path[leaf_start..]) {
                        masks[i].1 |= bit;
                    }
                    bits.get_or_insert_with(|| Bits::new(seg.entries.len()))
                        .set_range(d.first as usize..(d.first + d.count) as usize);
                });
            }
            in_path.push(bits);
        }
    }
    let allowed = if c.in_paths.is_empty() && c.excludes.is_empty() && !c.personal_only {
        Vec::new()
    } else {
        seg.dirs
            .iter()
            .map(|d| {
                let path = seg.dir_norm(d);
                (!c.personal_only || is_personal(d.prior, path))
                    && c.in_paths.iter().all(|f| f.find(path).is_some())
                    && !c.excludes.iter().any(|f| f.find(path).is_some())
            })
            .collect()
    };
    SegCtx { masks, in_path, allowed }
}

/// Éléments d'un bloc qui peuvent correspondre, avant tout calcul de note : tous ceux
/// qu'`evaluate` retiendrait, et quelques autres qu'elle écartera.
struct Candidates {
    all: Bits,
    /// Par mot : là où une correspondance directe est possible. Vide si rien n'a été
    /// examiné mot par mot.
    direct: Vec<Bits>,
}

impl Candidates {
    /// Faux si ce mot ne peut pas correspondre directement à cet élément.
    #[inline]
    fn may_be_direct(&self, term: usize, i: usize) -> bool {
        self.direct.get(term).is_none_or(|bits| bits.get(i))
    }
}

/// Ajoute les éléments dont le masque contient toutes les lettres de `needed`.
#[inline]
fn add_matching_masks(bits: &mut Bits, masks: &[u32], needed: u32) {
    for (word, chunk) in bits.0.iter_mut().zip(masks.chunks(64)) {
        let mut found = 0;
        for (i, m) in chunk.iter().enumerate() {
            found |= u64::from(m & needed == needed) << i;
        }
        *word |= found;
    }
}

fn candidates(c: &Compiled, seg: &Segment, ctx: &SegCtx, range: Range<usize>, tier: Tier) -> Candidates {
    let len = range.len();
    let first_word = range.start / 64;
    let mut out = Bits::new(len);
    out.0.iter_mut().enumerate().for_each(|(w, bits)| *bits = !seg.dead_word(first_word + w));
    if !len.is_multiple_of(64) {
        let last = out.0.len() - 1;
        out.0[last] &= (1 << (len % 64)) - 1;
    }
    let items = &seg.entries[range.clone()];
    if c.narrow {
        let mut left = 0;
        for (word, chunk) in out.0.iter_mut().zip(items.chunks(64)) {
            let mut kept = 0;
            for (i, e) in chunk.iter().enumerate() {
                kept |= u64::from(c.passes_cheap_filters(e)) << i;
            }
            *word &= kept;
            left += word.count_ones() as usize;
        }
        // Peu d'éléments restent : les noter tout de suite coûte moins que lire tous les noms.
        if left < len / 16 {
            return Candidates { all: out, direct: Vec::new() };
        }
    }
    if c.terms.is_empty() {
        return Candidates { all: out, direct: Vec::new() };
    }

    let text_start = items[0].name_off as usize;
    let text = &seg.text[..Segment::text_end(&items[len - 1])];
    let end_of = |i: usize| Segment::text_end(&items[i]);
    let mut direct = Vec::new();

    for (t, term) in c.terms.iter().enumerate() {
        let mut bits = match ctx.in_path.get(t) {
            Some(Some(paths)) => Bits(paths.0[first_word..first_word + out.0.len()].to_vec()),
            _ => Bits::new(len),
        };
        for v in &term.variants {
            mark_hits(text_start, len, |at| v.finder.find(&text[at..]).map(|p| at + p), end_of, |i| bits.set(i));
        }
        if term.acronym {
            add_matching_masks(&mut bits, &seg.initials()[range.clone()], term.mask | SEVERAL_WORDS);
        }
        if let Some(soft) = &term.soft {
            for (i, e) in items.iter().enumerate() {
                if out.get(i) && !bits.get(i) && soft_matches(soft, seg, e).is_some() {
                    bits.set(i);
                }
            }
        }
        if tier == Tier::Approx {
            direct.push(Bits(bits.0.clone()));
            let letters = &seg.letters()[range.clone()];
            for mask in term.fuzzy.iter().flat_map(|f| &f.masks) {
                add_matching_masks(&mut bits, letters, *mask);
            }
            if term.letters {
                add_matching_masks(&mut bits, letters, term.mask);
            }
        }
        let mut left = 0;
        out.0.iter_mut().zip(&bits.0).for_each(|(a, b)| {
            *a &= b;
            left |= *a;
        });
        if left == 0 {
            break;
        }
    }
    Candidates { all: out, direct }
}

#[derive(Clone, Copy, PartialEq)]
enum Tier {
    Direct,
    Approx,
}

/// Note un élément. `None` s'il ne correspond pas. `may_be_direct` évite de chercher de
/// nouveau, dans le nom et le chemin, un mot dont on sait qu'il n'y est pas.
#[inline]
fn evaluate(
    c: &Compiled,
    seg: &Segment,
    ctx: &SegCtx,
    idx: usize,
    tier: Tier,
    learned: &Learned,
    may_be_direct: impl Fn(usize) -> bool,
) -> Option<(i32, u32, bool)> {
    let e = &seg.entries[idx];
    let dir_id = e.dir as usize;
    if ctx.allowed.get(dir_id).is_some_and(|ok| !ok) {
        return None;
    }
    if !c.passes_filters(seg, e) {
        return None;
    }
    let dir = &seg.dirs[dir_id];
    let norm = seg.norm_bytes(e);
    if c.personal_only && (norm.first() == Some(&b'.') || e.flags & (F_DIR | F_HIDDEN | F_SYSTEM) != 0) {
        return None;
    }
    let orig = seg.aligned_name(e);
    let stem_len = seg.stem_len(e);

    let mut sum = 0i32;
    let mut flags = 0u32;
    let mut used_fuzzy = false;
    let mut all_in_name = !c.terms.is_empty();
    let masks = ctx.masks.get(dir_id).copied().unwrap_or((0, 0));

    for (t, term) in c.terms.iter().enumerate() {
        if c.only_types && !term.soft.as_ref().is_some_and(|soft| soft_matches(soft, seg, e).is_some()) {
            return None;
        }
        if may_be_direct(t) {
            let hit = score_direct(term, norm, orig, stem_len).or_else(|| {
                if term.acronym {
                    acronym_score(term.text.as_bytes(), norm, orig, stem_len).map(|s| (s, why::ACRONYM))
                } else {
                    None
                }
            });
            if let Some((mut s, w)) = hit {
                if term.type_first {
                    let family = term.soft.as_ref().and_then(|soft| soft_matches(soft, seg, e));
                    s = weigh_by_type(s, family.is_some(), e.flags & F_DIR != 0, c.describes);
                    flags |= family.unwrap_or(0);
                } else if w & why::EXTENSION != 0 && c.terms.len() > 1 && seg.ext_bytes(e) == term.text.as_bytes() {
                    // `readme md` : l'extension entière vaut un mot du nom.
                    s = s.max(780);
                }
                sum += s;
                flags |= w;
                continue;
            }
        }
        all_in_name = false;
        if may_be_direct(t) {
            if let Some(w) = term.soft.as_ref().and_then(|soft| soft_matches(soft, seg, e)) {
                sum += if term.type_first {
                    TYPE_SCORE
                } else if c.describes {
                    700
                } else {
                    320
                };
                flags |= w;
                continue;
            }
            let bit = 1u16.checked_shl(t as u32).unwrap_or(0);
            if masks.1 & bit != 0 {
                sum += 300;
                flags |= why::PATH;
                continue;
            }
            if masks.0 & bit != 0 {
                sum += 230;
                flags |= why::PATH;
                continue;
            }
        }
        if tier == Tier::Approx {
            if let Some((s, w)) = score_fuzzy(term, seg.letters()[idx], norm, orig, stem_len) {
                sum += s;
                flags |= w;
                used_fuzzy = true;
                continue;
            }
        }
        return None;
    }
    if tier == Tier::Approx && !used_fuzzy {
        // Déjà compté au palier précédent.
        return None;
    }

    let base = if c.terms.is_empty() {
        500
    } else {
        sum / c.terms.len() as i32 + if all_in_name && c.terms.len() > 1 { 40 } else { 0 }
    };
    let (sig, sig_flags) = signals(e, dir, c.now);
    let mut score = base + sig;
    flags |= sig_flags;
    if !learned.is_empty() {
        let bonus = learned.boost(entry_hash(dir.hash, norm), &c.folded_query, c.now as u64);
        if bonus > 0 {
            score += bonus;
            flags |= why::HABIT;
        }
    }
    Some((score, flags, used_fuzzy))
}

#[inline]
fn rank_of(c: &Compiled, seg: &Segment, e: &Entry, score: i32, fuzzy: bool) -> u64 {
    match c.sort {
        SortKey::Relevance => {
            let tier_bonus: u64 = if fuzzy { 0 } else { 1 << 40 };
            tier_bonus + (score as i64 + (1 << 32)) as u64
        }
        SortKey::DateDesc => e.mtime as u64,
        SortKey::DateAsc => u64::MAX - e.mtime as u64,
        SortKey::SizeDesc => e.size,
        SortKey::SizeAsc => u64::MAX - e.size,
        SortKey::NameAsc => {
            let norm = seg.norm_bytes(e);
            let mut buf = [0u8; 8];
            let n = norm.len().min(8);
            buf[..n].copy_from_slice(&norm[..n]);
            u64::MAX - u64::from_be_bytes(buf)
        }
    }
}

fn prune(hits: &mut Vec<Hit>, limit: usize) {
    if hits.len() > limit {
        hits.select_nth_unstable_by(limit, |a, b| b.rank.cmp(&a.rank).then(a.seg.cmp(&b.seg)).then(a.idx.cmp(&b.idx)));
        hits.truncate(limit);
    }
}

fn scan(
    c: &Compiled,
    snap: &Snapshot,
    tier: Tier,
    limit: usize,
    learned: &Learned,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<(Vec<Hit>, u64)> {
    let contexts: Vec<SegCtx> = snap.segments.par_iter().map(|s| prepare_segment(s, c)).collect();
    if cancel() {
        return None;
    }
    let tasks: Vec<(usize, usize)> = snap
        .segments
        .iter()
        .enumerate()
        .flat_map(|(si, s)| (0..s.entries.len()).step_by(CHUNK).map(move |start| (si, start)))
        .collect();
    let results: Option<Vec<(Vec<Hit>, u64)>> = tasks
        .par_iter()
        .map(|&(si, start)| {
            if cancel() {
                return None;
            }
            let seg = &snap.segments[si];
            let ctx = &contexts[si];
            let end = (start + CHUNK).min(seg.entries.len());
            let mut hits: Vec<Hit> = Vec::new();
            let mut total = 0u64;
            let found = candidates(c, seg, ctx, start..end, tier);
            for (word, &bits) in found.all.0.iter().enumerate() {
                let mut bits = bits;
                while bits != 0 {
                    let i = word * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let idx = start + i;
                    let scored = evaluate(c, seg, ctx, idx, tier, learned, |t| found.may_be_direct(t, i));
                    let Some((score, why, fuzzy)) = scored else { continue };
                    total += 1;
                    let rank = rank_of(c, seg, &seg.entries[idx], score, fuzzy);
                    hits.push(Hit { seg: si as u32, idx: idx as u32, rank, score, why, fuzzy });
                    if hits.len() >= limit.saturating_mul(2).max(1024) {
                        prune(&mut hits, limit);
                    }
                }
            }
            prune(&mut hits, limit);
            Some((hits, total))
        })
        .collect();
    let results = results?;
    let total = results.iter().map(|r| r.1).sum();
    let mut merged: Vec<Hit> = Vec::with_capacity(results.iter().map(|r| r.0.len()).sum());
    for (hits, _) in results {
        merged.extend(hits);
        if merged.len() >= limit.saturating_mul(4).max(4096) {
            prune(&mut merged, limit);
        }
    }
    prune(&mut merged, limit);
    Some((merged, total))
}

fn sort_hits(c: &Compiled, snap: &Snapshot, hits: &mut [Hit]) {
    if c.sort == SortKey::NameAsc {
        hits.par_sort_unstable_by(|a, b| {
            let name = |h: &Hit| {
                let s = &snap.segments[h.seg as usize];
                s.norm_bytes(&s.entries[h.idx as usize])
            };
            name(a).cmp(name(b)).then(a.seg.cmp(&b.seg)).then(a.idx.cmp(&b.idx))
        });
    } else {
        hits.par_sort_unstable_by(|a, b| b.rank.cmp(&a.rank).then(a.seg.cmp(&b.seg)).then(a.idx.cmp(&b.idx)));
    }
}

fn prepare_fuzzy(c: &mut Compiled, dict: &TokenDict) -> Vec<(String, String)> {
    let mut corrections = Vec::new();
    for term in &mut c.terms {
        if !term.letters {
            continue;
        }
        let misspelt = dict::looks_misspelt(dict, &term.text);
        let found = dict.expand(&term.text, MAX_EXPANSIONS);
        if found.is_empty() {
            continue;
        }
        if misspelt {
            corrections.push((term.text.clone(), found[0].token.clone()));
        }
        let mut scores = Vec::with_capacity(found.len());
        let mut tokens = Vec::with_capacity(found.len());
        for x in found {
            let (score, flag) = match x.source {
                Source::Phonetic => (410, why::SOUND),
                Source::Typo => (450 - x.cost as i32 * 30, why::TYPO),
            };
            scores.push((score, flag));
            tokens.push(x.token);
        }
        let all: Vec<u32> = tokens.iter().map(|t| letter_mask(t.as_bytes())).collect();
        let mut masks: Vec<u32> = Vec::new();
        for m in &all {
            if !masks.contains(m) && !all.iter().any(|other| other != m && other & m == *other) {
                masks.push(*m);
            }
        }
        let ac = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .kind(Some(AhoCorasickKind::DFA))
            .build(&tokens);
        if let Ok(ac) = ac {
            term.fuzzy = Some(FuzzySet { ac, masks, scores });
        }
    }
    corrections
}

pub struct SearchOutcome {
    pub hits: Vec<Hit>,
    /// Nombre total de correspondances, même au-delà de la limite d'affichage.
    pub total: u64,
    /// Nombre de résultats exacts, avant ceux du palier approché.
    pub direct_total: u64,
    /// Corrections proposées : (mot tapé, mot probable).
    pub corrections: Vec<(String, String)>,
    /// Synonymes qui ont réellement produit des résultats.
    pub synonyms: Vec<String>,
    pub elapsed: Duration,
    pub compiled: Arc<Compiled>,
}

/// Exécute la recherche. `None` si elle est annulée en cours de route.
pub fn run(
    query: Query,
    opts: &SearchOptions,
    snap: &Snapshot,
    learned: &Learned,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<SearchOutcome> {
    let started = Instant::now();
    let limit = opts.limit.max(1);
    let mut compiled = Compiled::new(query, opts);
    if compiled.query.error.is_some() {
        return Some(SearchOutcome {
            hits: Vec::new(),
            total: 0,
            direct_total: 0,
            corrections: Vec::new(),
            synonyms: Vec::new(),
            elapsed: started.elapsed(),
            compiled: Arc::new(compiled),
        });
    }
    let (mut hits, direct_total) = scan(&compiled, snap, Tier::Direct, limit, learned, cancel)?;
    let mut total = direct_total;
    let mut corrections = Vec::new();

    let can_approx = !opts.strict && compiled.terms.iter().any(|t| t.letters);
    if direct_total < FUZZY_THRESHOLD && can_approx {
        corrections = prepare_fuzzy(&mut compiled, &snap.dict);
        if cancel() {
            return None;
        }
        let (extra, extra_total) = scan(&compiled, snap, Tier::Approx, limit, learned, cancel)?;
        total += extra_total;
        hits.extend(extra);
        prune(&mut hits, limit);
    }
    sort_hits(&compiled, snap, &mut hits);

    let mut synonyms = Vec::new();
    if hits.iter().any(|h| h.why & why::SYNONYM != 0) {
        for term in &compiled.terms {
            for v in &term.variants {
                if v.why & why::SYNONYM != 0 {
                    synonyms.push(String::from_utf8_lossy(&v.needle).into_owned());
                }
            }
        }
    }

    Some(SearchOutcome {
        hits,
        total,
        direct_total,
        corrections,
        synonyms,
        elapsed: started.elapsed(),
        compiled: Arc::new(compiled),
    })
}

/// Fichiers à inspecter pour la recherche dans le contenu : ceux qui passent les filtres
/// stricts, les plus prometteurs d'abord. Les fichiers distants ne sont jamais retenus.
pub fn content_candidates(c: &Compiled, snap: &Snapshot, max: usize, cancel: &(dyn Fn() -> bool + Sync)) -> Vec<Hit> {
    let learned = Learned::default();
    let contexts: Vec<SegCtx> = snap.segments.par_iter().map(|s| prepare_segment(s, c)).collect();
    let mut hits: Vec<Hit> = snap
        .segments
        .par_iter()
        .enumerate()
        .flat_map_iter(|(si, seg)| {
            let ctx = &contexts[si];
            let learned = &learned;
            seg.entries.iter().enumerate().filter_map(move |(i, e)| {
                if e.flags & (F_DIR | F_LINK) != 0 || seg.is_dead(i as u32) || cancel() {
                    return None;
                }
                // Lire les caches et le système coûte cher et n'apporte rien, sauf demande explicite.
                if c.in_paths.is_empty() && seg.dirs[e.dir as usize].prior <= lexicon::NOISE_PRIOR {
                    return None;
                }
                let (score, why, fuzzy) = evaluate(c, seg, ctx, i, Tier::Direct, learned, |_| true)?;
                Some(Hit { seg: si as u32, idx: i as u32, rank: rank_of(c, seg, e, score, fuzzy), score, why, fuzzy })
            })
        })
        .collect();
    hits.par_sort_unstable_by(|a, b| b.rank.cmp(&a.rank).then(a.seg.cmp(&b.seg)).then(a.idx.cmp(&b.idx)));
    hits.truncate(max);
    hits
}

/// Le fichier est-il hors de portée de toute lecture ?
#[inline]
pub fn is_remote(e: &Entry) -> bool {
    e.flags & F_CLOUD != 0
}

#[cfg(test)]
mod tests {
    use super::super::index::testkit::{segment, written};
    use super::super::query::{ParseContext, parse};
    use super::*;
    use time::macros::datetime;

    const NOW: u32 = 1_794_000_000;

    fn ctx(strict: bool) -> ParseContext {
        ParseContext { now: datetime!(2026-11-04 15:30 +1), known_folders: Vec::new(), strict }
    }

    fn snapshot(items: &[(&str, &str, u64, u32)]) -> Snapshot {
        let segs = vec![Arc::new(segment(items))];
        let dict = Arc::new(TokenDict::build(&segs));
        Snapshot { segments: segs, dict, version: 1 }
    }

    fn opts() -> SearchOptions {
        SearchOptions { limit: 100, now: NOW, ..SearchOptions::default() }
    }

    fn names(snap: &Snapshot, q: &str) -> Vec<String> {
        names_with(snap, q, &opts(), &Learned::default())
    }

    fn names_with(snap: &Snapshot, q: &str, o: &SearchOptions, learned: &Learned) -> Vec<String> {
        let query = parse(q, &ctx(o.strict));
        let out = run(query, o, snap, learned, &|| false).unwrap();
        out.hits
            .iter()
            .map(|h| {
                let (s, e) = snap.resolve(h).unwrap();
                s.name(e)
            })
            .collect()
    }

    fn corpus() -> Snapshot {
        snapshot(&[
            ("C:\\Users\\me\\Documents", "rapport.pdf", 1000, NOW - 400 * 86_400),
            ("C:\\Users\\me\\Documents", "Rapport_Final_2024.docx", 2000, NOW - 100 * 86_400),
            ("C:\\Users\\me\\Documents", "brouillon rapport.txt", 3, NOW - 10 * 86_400),
            ("C:\\Users\\me\\Documents", "supportrapporteur.txt", 3, NOW - 500 * 86_400),
            ("C:\\Users\\me\\Documents", "monthly report.xlsx", 3, NOW - 500 * 86_400),
            ("C:\\Users\\me\\Documents\\rapport", "annexe.png", 90, NOW - 500 * 86_400),
            ("C:\\Windows\\System32", "rapport.dll", 5, NOW),
            ("C:\\Users\\me\\Pictures", "Été à Nice.jpg", 5_000_000, NOW - 86_400 / 2),
            ("C:\\Users\\me\\Pictures", "gui_search.png", 10, NOW - 900 * 86_400),
            ("C:\\Users\\me\\Pictures", "photos_vacances.zip", 900_000_000, NOW - 3 * 86_400),
            ("C:\\Users\\me\\Videos", "film.mkv", 2_000_000_000, NOW - 2 * 86_400),
            ("C:\\Users\\me\\Documents", "contrat.pdf", 10, NOW - 700 * 86_400),
            ("C:\\Users\\me\\Documents", "facture_edf.pdf", 10, NOW - 700 * 86_400),
            ("C:\\Users\\me", "Projets\\", 0, NOW - 700 * 86_400),
        ])
    }

    #[test]
    fn a_described_type_comes_before_names_that_mention_it() {
        let day = 86_400;
        let snap = snapshot(&[
            ("C:\\Users\\me\\Desktop\\outil", "pdf.rs", 10, NOW - 6 * day),
            ("C:\\Users\\me\\Desktop", "PDF downloader\\", 0, NOW - 6 * day),
            ("C:\\Users\\me\\Downloads", "releve.pdf", 10, NOW - 6 * day),
            ("C:\\Users\\me\\Pictures", "IMG_0001.jpg", 10, NOW - 400 * day),
            ("C:\\Users\\me\\Documents", "photos 2025.txt", 10, NOW - 400 * day),
            ("C:\\Users\\me\\Documents", "python.exe", 10, NOW),
            ("C:\\Users\\me\\Documents", "essai.py", 10, NOW),
        ]);
        let found = names(&snap, "pdf date:30j");
        assert_eq!(found[0], "releve.pdf", "{found:?}");
        assert_eq!(found.len(), 3, "les autres restent proposés : {found:?}");
        assert_eq!(names(&snap, "pdf")[0], "releve.pdf");
        assert_eq!(names(&snap, "photos de 2025")[0], "IMG_0001.jpg");
        // Triés par date, seuls les fichiers du type annoncé comptent.
        assert_eq!(names(&snap, "dernières photos"), ["IMG_0001.jpg"]);
        assert_eq!(names(&snap, "derniers pdf"), ["releve.pdf"]);
        // Un mot qui n'est pas une extension reste d'abord un nom.
        assert_eq!(names(&snap, "python")[0], "python.exe");
    }

    #[test]
    fn a_whole_extension_counts_as_a_word_of_the_name() {
        let snap = snapshot(&[
            ("C:\\Users\\me\\Desktop\\site", "README.md.tmpl", 10, NOW),
            ("C:\\Users\\me\\Desktop\\site", "README.md", 10, NOW - 900 * 86_400),
        ]);
        assert_eq!(names(&snap, "readme md")[0], "README.md");
    }

    #[test]
    fn the_home_screen_only_shows_the_users_own_files() {
        let snap = snapshot(&[
            ("C:\\Users\\me\\Documents", "lettre.odt", 10, NOW - 60),
            ("C:\\Users\\me", "notes.txt", 10, NOW - 120),
            ("C:\\Users\\me", ".claude.json", 10, NOW),
            ("C:\\Users\\me\\.cargo", "cache.bin", 10, NOW),
            ("C:\\Users\\me\\Desktop\\site\\.vscode", "settings.json", 10, NOW),
            ("C:\\Users\\me\\Documents", "Archives\\", 0, NOW),
            ("C:\\Windows\\System32", "journal.log", 10, NOW),
        ]);
        let home = SearchOptions { personal_only: true, sort: Some(SortKey::DateDesc), ..opts() };
        assert_eq!(names_with(&snap, "", &home, &Learned::default()), ["lettre.odt", "notes.txt"]);
    }

    /// Noms variés mais reproductibles : mots, accents, casse, chiffres, noms très courts.
    fn assorted_names(count: usize) -> Vec<(String, String, u64, u32)> {
        const WORDS: &[&str] = &[
            "rapport", "Rapport", "raport", "facture", "Été", "ete", "Contrat", "photo", "Photos", "vacances",
            "gui", "search", "XMLFile", "invoice", "a", "z", "2024", "2023", "IMG", "été", "日本", "ß", "contrat",
            "report", "readme", "cv", "CV", "notes", "projet", "mp3", "œuvre", "fotos",
        ];
        const EXTS: &[&str] = &["pdf", "txt", "jpg", "docx", "", "py", "7z", "tar.gz", "MP3"];
        const SEPARATORS: &[&str] = &["_", " ", "-", "", ".", "("];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut roll = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        (0..count)
            .map(|i| {
                let folder = format!("C:\\Users\\me\\{}\\{}{}", WORDS[roll(WORDS.len())], WORDS[roll(8)], i / 40);
                let mut name = String::new();
                for k in 0..1 + roll(4) {
                    if k > 0 {
                        name.push_str(SEPARATORS[roll(SEPARATORS.len())]);
                    }
                    name.push_str(WORDS[roll(WORDS.len())]);
                }
                let ext = EXTS[roll(EXTS.len())];
                if !ext.is_empty() {
                    name = format!("{name}.{ext}");
                }
                (folder, name, roll(9_000_000) as u64, NOW - roll(90_000_000) as u32)
            })
            .collect()
    }

    /// Le préfiltre n'est qu'un raccourci : il doit donner exactement ce que donnerait
    /// l'examen de chaque élément.
    #[test]
    fn the_shortcut_never_loses_nor_adds_a_result() {
        let items = assorted_names(CHUNK + 5000);
        let mut sorted: Vec<(&str, &str, u64, u32)> =
            items.iter().map(|(d, n, s, m)| (d.as_str(), n.as_str(), *s, *m)).collect();
        sorted.sort_unstable();
        let snap = snapshot(&sorted);
        for i in (0..snap.segments[0].entries.len()).step_by(17) {
            snap.segments[0].kill(i as u32);
        }
        let learned = Learned::default();
        let queries = [
            "rapport", "raport", "a", "z", "gs", "cv", "ete", "facture 2024", "fotos vacances", "photos 2023", "xf",
            "xmlfile", "dossier rapport", "pdf rapport", "oeuvre", "日本", "ss", "kontrat", "7z", "mp3", "contrat -photo",
            "rapprot", "invoice", "images de 2023", "rapport de plus de 5 mo", "fichiers txt notes", "projet readme cv",
        ];
        for q in queries {
            for strict in [false, true] {
                let o = SearchOptions { limit: 1_000_000, strict, ..opts() };
                let mut c = Compiled::new(parse(q, &ctx(strict)), &o);
                for tier in [Tier::Direct, Tier::Approx] {
                    if tier == Tier::Approx {
                        prepare_fuzzy(&mut c, &snap.dict);
                    }
                    let (hits, total) = scan(&c, &snap, tier, o.limit, &learned, &|| false).unwrap();
                    let mut found: Vec<(u32, i32, u32, bool)> =
                        hits.iter().map(|h| (h.idx, h.score, h.why, h.fuzzy)).collect();
                    found.sort_unstable();
                    let seg = &snap.segments[0];
                    let seg_ctx = prepare_segment(seg, &c);
                    let expected: Vec<(u32, i32, u32, bool)> = (0..seg.entries.len())
                        .filter(|i| !seg.is_dead(*i as u32))
                        .filter_map(|i| {
                            evaluate(&c, seg, &seg_ctx, i, tier, &learned, |_| true).map(|(s, w, f)| (i as u32, s, w, f))
                        })
                        .collect();
                    assert_eq!(total as usize, expected.len(), "« {q} », strict {strict}");
                    assert!(found == expected, "« {q} », strict {strict} : résultats différents");
                }
            }
        }
    }

    #[test]
    fn exact_names_beat_everything_and_noise_sinks() {
        let got = names(&corpus(), "rapport");
        assert_eq!(got[0], "rapport.pdf");
        let pos = |n: &str| got.iter().position(|x| x == n).unwrap_or_else(|| panic!("{n} absent: {got:?}"));
        assert!(pos("Rapport_Final_2024.docx") < pos("supportrapporteur.txt"));
        assert!(pos("supportrapporteur.txt") < pos("annexe.png"), "le nom passe devant le chemin");
        assert!(pos("rapport.pdf") < pos("rapport.dll"), "le système passe après");
    }

    #[test]
    fn accents_and_case_never_matter() {
        assert_eq!(names(&corpus(), "ETE")[0], "Été à Nice.jpg");
        assert_eq!(names(&corpus(), "nice été")[0], "Été à Nice.jpg");
    }

    #[test]
    fn words_match_in_any_order_across_name_and_path() {
        assert!(names(&corpus(), "final rapport").contains(&"Rapport_Final_2024.docx".to_owned()));
        assert_eq!(names(&corpus(), "documents contrat")[0], "contrat.pdf");
    }

    #[test]
    fn plurals_and_synonyms_are_found() {
        assert!(names(&corpus(), "contrats").contains(&"contrat.pdf".to_owned()));
        let got = names(&corpus(), "report");
        assert!(got.contains(&"rapport.pdf".to_owned()), "{got:?}");
        assert_eq!(got[0], "monthly report.xlsx", "le mot exact passe devant le synonyme");
    }

    #[test]
    fn synonyms_require_word_boundaries() {
        let snap = snapshot(&[("C:\\x", "carte.txt", 0, 0), ("C:\\x", "my car.txt", 0, 0)]);
        let got = names(&snap, "voiture");
        assert_eq!(got, ["my car.txt"]);
    }

    #[test]
    fn typos_and_sounds_are_rescued() {
        let c = corpus();
        assert_eq!(names(&c, "raport")[0], "rapport.pdf");
        assert_eq!(names(&c, "kontrat")[0], "contrat.pdf");
        assert!(names(&c, "fotos").contains(&"photos_vacances.zip".to_owned()));
        assert!(names(&c, "facutre").contains(&"facture_edf.pdf".to_owned()));
    }

    #[test]
    fn approximate_results_are_marked_and_ranked_after_exact_ones() {
        let query = parse("raport", &ctx(false));
        let c = corpus();
        let out = run(query, &opts(), &c, &Learned::default(), &|| false).unwrap();
        assert!(out.hits.iter().all(|h| h.fuzzy));
        assert_eq!(out.corrections[0], ("raport".to_owned(), "rapport".to_owned()));

        // Un mot présent n'est pas corrigé.
        let exact = run(parse("rapport", &ctx(false)), &opts(), &c, &Learned::default(), &|| false).unwrap();
        assert!(exact.corrections.is_empty());
        let first_fuzzy = exact.hits.iter().position(|h| h.fuzzy).unwrap_or(exact.hits.len());
        assert!(exact.hits[..first_fuzzy].iter().all(|h| !h.fuzzy));
        assert!(exact.hits[first_fuzzy..].iter().all(|h| h.fuzzy));
    }

    #[test]
    fn a_singular_form_only_counts_at_the_start_of_a_word() {
        let c = snapshot(&[
            ("C:\\x", "infotocap.exe", 0, 0),
            ("C:\\x", "photos_plage.zip", 0, 0),
            ("C:\\x", "foto_mariage.png", 0, 0),
        ]);
        let got = names(&c, "fotos");
        assert!(!got.contains(&"infotocap.exe".to_owned()), "{got:?}");
        assert!(got.contains(&"photos_plage.zip".to_owned()), "{got:?}");
        assert_eq!(got[0], "foto_mariage.png");
    }

    #[test]
    fn scattered_letters_and_acronyms_work() {
        let c = corpus();
        assert_eq!(names(&c, "gs")[0], "gui_search.png");
        assert!(names(&c, "guisearch").contains(&"gui_search.png".to_owned()));
        assert!(names(&c, "rptfin").contains(&"Rapport_Final_2024.docx".to_owned()));
    }

    #[test]
    fn gibberish_finds_nothing() {
        assert!(names(&corpus(), "xqzwvk").is_empty());
    }

    #[test]
    fn strict_mode_is_literal_only() {
        let o = SearchOptions { strict: true, ..opts() };
        let got = names_with(&corpus(), "raport", &o, &Learned::default());
        assert!(got.is_empty());
        let got = names_with(&corpus(), "report", &o, &Learned::default());
        assert_eq!(got, ["monthly report.xlsx"]);
    }

    #[test]
    fn soft_family_matches_kind_or_name() {
        let got = names(&corpus(), "photos");
        assert_eq!(got[0], "photos_vacances.zip", "le nom passe devant la famille");
        assert!(got.contains(&"Été à Nice.jpg".to_owned()));
        assert!(!got.contains(&"film.mkv".to_owned()));
    }

    #[test]
    fn year_matches_date_or_name() {
        let c = snapshot(&[
            ("C:\\x", "bilan_2024.pdf", 0, 1_600_000_000),
            ("C:\\x", "dated.pdf", 0, 1_710_000_000),
            ("C:\\x", "autre.pdf", 0, 1_600_000_000),
        ]);
        let got = names(&c, "2024");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], "bilan_2024.pdf");
        assert!(got.contains(&"dated.pdf".to_owned()));
    }

    #[test]
    fn strict_filters_apply() {
        let c = corpus();
        assert_eq!(names(&c, "ext:mkv"), ["film.mkv"]);
        assert_eq!(names(&c, "size:>1go"), ["film.mkv"]);
        assert!(names(&c, "rapport -brouillon").iter().all(|n| !n.contains("brouillon")));
        assert!(names(&c, "rapport dans:system32").iter().all(|n| n == "rapport.dll"));
        assert_eq!(names(&c, "is:dossier"), ["Projets"]);
        assert!(!names(&c, "is:fichier").contains(&"Projets".to_owned()));
    }

    #[test]
    fn natural_query_combines_everything() {
        let c = corpus();
        // 1 794 000 000 secondes tombent le 4 novembre 2026 : « hier » doit y correspondre.
        let got = names(&c, "gros fichiers");
        assert_eq!(got, ["film.mkv", "photos_vacances.zip"]);
    }

    #[test]
    fn sort_modes_order_results() {
        let c = corpus();
        assert_eq!(names(&c, "pdf les plus gros")[0], "rapport.pdf");
        assert_eq!(names(&c, "sort:date ext:pdf")[0], "rapport.pdf");
        assert_eq!(names(&c, "sort:nom ext:pdf")[0], "contrat.pdf");
    }

    #[test]
    fn learning_lifts_what_you_open() {
        let c = snapshot(&[
            ("C:\\Users\\me\\Documents", "facture_a.pdf", 0, NOW),
            ("C:\\Users\\me\\Documents", "facture_b.pdf", 0, NOW),
        ]);
        let baseline = names(&c, "facture");
        let other = if baseline[0] == "facture_a.pdf" { "facture_b.pdf" } else { "facture_a.pdf" };
        let mut learned = Learned::default();
        learned.record_open(&written(&format!("C:\\Users\\me\\Documents\\{other}")), "facture", NOW as u64);
        let got = names_with(&c, "facture", &opts(), &learned);
        assert_eq!(got[0], other);
    }

    #[test]
    fn removed_entries_disappear() {
        let c = corpus();
        let seg = &c.segments[0];
        let idx = seg.entries.iter().position(|e| seg.name(e) == "contrat.pdf").unwrap();
        seg.kill(idx as u32);
        assert!(!names(&c, "contrat").contains(&"contrat.pdf".to_owned()));
    }

    #[test]
    fn hidden_items_can_be_filtered() {
        let mut b = super::super::index::SegmentBuilder::new(false);
        let d: Vec<u16> = "C:\\x".encode_utf16().collect();
        b.begin_dir(&d, 1);
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        b.push_plain(&w("cache.txt"), 0x2, 0, 0, false, false);
        b.push_plain(&w("visible.txt"), 0, 0, 0, false, false);
        let snap = Snapshot { segments: vec![Arc::new(b.freeze())], dict: Arc::default(), version: 1 };
        assert_eq!(names(&snap, "txt").len(), 2);
        let o = SearchOptions { hide_hidden: true, ..opts() };
        assert_eq!(names_with(&snap, "txt", &o, &Learned::default()), ["visible.txt"]);
    }

    #[test]
    fn cancellation_stops_the_search() {
        let c = corpus();
        assert!(run(parse("rapport", &ctx(false)), &opts(), &c, &Learned::default(), &|| true).is_none());
    }

    #[test]
    fn invalid_query_returns_its_error_without_results() {
        let out = run(parse("re:(", &ctx(false)), &opts(), &corpus(), &Learned::default(), &|| false).unwrap();
        assert!(out.hits.is_empty());
        assert!(out.compiled.query.error.is_some());
    }

    #[test]
    fn limit_caps_hits_but_total_stays_true() {
        let items: Vec<(String, u64)> = (0..5000).map(|i| (format!("fichier_{i}.txt"), i)).collect();
        let refs: Vec<(&str, &str, u64, u32)> =
            items.iter().map(|(n, s)| ("C:\\x", n.as_str(), *s, 0)).collect();
        let snap = snapshot(&refs);
        let o = SearchOptions { limit: 10, sort: Some(SortKey::SizeDesc), ..opts() };
        let out = run(parse("fichier", &ctx(false)), &o, &snap, &Learned::default(), &|| false).unwrap();
        assert_eq!(out.hits.len(), 10);
        assert_eq!(out.total, 5000);
        let (s, e) = snap.resolve(&out.hits[0]).unwrap();
        assert_eq!(s.name(e), "fichier_4999.txt");
    }

    #[test]
    fn highlights_land_on_the_original_text() {
        let query = parse("ete nice", &ctx(false));
        let c = Compiled::new(query, &opts());
        let name = "Été à Nice.jpg";
        let ranges = c.highlight_name(name);
        let parts: Vec<&str> = ranges.iter().map(|r| &name[r.clone()]).collect();
        assert_eq!(parts, ["Été", "Nice"]);

        let c2 = Compiled::new(parse("gs", &ctx(false)), &opts());
        let name = "gui_search.png";
        let parts: Vec<String> = c2.highlight_name(name).iter().map(|r| name[r.clone()].to_owned()).collect();
        assert_eq!(parts, ["g", "s"]);
    }

    #[test]
    fn highlighting_covers_corrected_words() {
        let c = corpus();
        let out = run(parse("raport", &ctx(false)), &opts(), &c, &Learned::default(), &|| false).unwrap();
        let name = "Rapport_Final_2024.docx";
        let parts: Vec<&str> = out.compiled.highlight_name(name).iter().map(|r| &name[r.clone()]).collect();
        assert_eq!(parts, ["Rapport"]);
    }

    #[test]
    fn subsequence_rejects_scattered_noise() {
        assert!(subsequence(b"abc", b"xxaxxxbxxxcxx", None, None).is_none());
        assert!(subsequence(b"gsr", b"gui_search_report", None, None).is_some());
    }

    #[test]
    fn survives_every_hostile_name() {
        let hostile: Vec<String> = vec![
            String::new(),
            ".".into(),
            "..".into(),
            ".hidden".into(),
            "a.".into(),
            "é".into(),
            "日本語のファイル名.txt".into(),
            "🎉🎉🎉.png".into(),
            "x".repeat(255),
            "\u{202E}gnp.exe".into(),
            "a\u{0301}\u{0301}\u{0301}.txt".into(),
            "ß".repeat(100),
        ];
        let items: Vec<(&str, &str, u64, u32)> =
            hostile.iter().map(|n| ("C:\\é\\日本語", n.as_str(), u64::MAX, u32::MAX)).collect();
        let snap = snapshot(&items);
        for q in ["a", "é", "日本", "🎉", "x", "exe", "ss", "sort:nom", "sort:taille", ".", "*", "a*", "re:.*"] {
            let out = run(parse(q, &ctx(false)), &opts(), &snap, &Learned::default(), &|| false).unwrap();
            for h in &out.hits {
                let (s, e) = snap.resolve(h).unwrap();
                let name = s.name(e);
                for r in out.compiled.highlight_name(&name) {
                    assert!(name.is_char_boundary(r.start) && name.is_char_boundary(r.end));
                }
                let _ = out.compiled.highlight_path(&s.dir_path(&s.dirs[e.dir as usize]));
            }
        }
    }
}
