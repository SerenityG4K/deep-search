//! Repliement du texte : casse, accents, ligatures, découpage en mots,
//! distance d'édition pondérée par le clavier et clé phonétique.

use std::sync::OnceLock;

use unicode_normalization::char::{decompose_compatible, is_combining_mark};

/// Replie un caractère vers sa forme de comparaison (minuscule, sans accent).
#[inline]
fn fold_char(c: char, sink: &mut impl FnMut(char)) {
    if c.is_ascii() {
        sink(c.to_ascii_lowercase());
        return;
    }
    match c {
        'œ' | 'Œ' => {
            sink('o');
            sink('e');
        }
        'æ' | 'Æ' => {
            sink('a');
            sink('e');
        }
        'ß' | 'ẞ' => {
            sink('s');
            sink('s');
        }
        'ø' | 'Ø' => sink('o'),
        'đ' | 'Đ' => sink('d'),
        'ł' | 'Ł' => sink('l'),
        'ı' => sink('i'),
        '\u{2018}' | '\u{2019}' | '\u{02BC}' => sink('\''),
        '\u{2013}' | '\u{2014}' | '\u{2212}' => sink('-'),
        '\u{00A0}' | '\u{202F}' | '\u{2009}' => sink(' '),
        _ => decompose_compatible(c, |d| {
            if !is_combining_mark(d) {
                d.to_lowercase().for_each(&mut *sink);
            }
        }),
    }
}

/// Ajoute à `out` la forme repliée de `s`.
pub fn fold_into(s: &str, out: &mut String) {
    out.reserve(s.len());
    if s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase() as char));
    } else {
        for c in s.chars() {
            fold_char(c, &mut |f| out.push(f));
        }
    }
}

pub fn fold(s: &str) -> String {
    let mut out = String::new();
    fold_into(s, &mut out);
    out
}

/// Replie `s` et indique, pour chaque octet replié, la plage d'origine
/// correspondante. Sert à placer le surlignage sur le nom affiché.
pub fn fold_with_map(s: &str) -> (String, Vec<(u32, u32)>) {
    let mut out = String::with_capacity(s.len());
    let mut map = Vec::with_capacity(s.len());
    for (start, c) in s.char_indices() {
        let end = (start + c.len_utf8()) as u32;
        let before = out.len();
        fold_char(c, &mut |f| out.push(f));
        for _ in before..out.len() {
            map.push((start as u32, end));
        }
    }
    (out, map)
}

/// Position dans `s` de l'octet `folded_pos` de sa forme repliée, sans rien allouer :
/// une table de correspondance coûterait 8 octets par octet sur une ligne de 64 Mo.
pub fn original_offset(s: &str, folded_pos: usize) -> usize {
    if s.is_ascii() {
        return folded_pos.min(s.len());
    }
    let mut folded = 0;
    for (i, c) in s.char_indices() {
        let mut width = 0;
        fold_char(c, &mut |f| width += f.len_utf8());
        if folded + width > folded_pos {
            return i;
        }
        folded += width;
    }
    s.len()
}

/// `path` est-il `dir` ou l'un de ses descendants ? Chemins repliés. `D:\jeux-video`
/// n'est pas dans `D:\jeux`.
pub fn path_within(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('\\');
    path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Octet appartenant à un mot : alphanumérique ou non ASCII.
#[inline]
pub fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b >= 0x80
}

/// La position `i` commence-t-elle un mot ? `orig` n'est fourni que s'il est
/// aligné octet par octet sur `norm` ; il permet de voir les frontières camelCase.
#[inline]
pub fn is_word_start(norm: &[u8], orig: Option<&[u8]>, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let (Some(&prev), Some(&cur)) = (norm.get(i - 1), norm.get(i)) else {
        return false;
    };
    if !is_word_byte(prev) {
        return true;
    }
    if prev.is_ascii_digit() != cur.is_ascii_digit() {
        return true;
    }
    match orig {
        Some(o) => o.get(i).is_some_and(u8::is_ascii_uppercase) && o.get(i - 1).is_some_and(u8::is_ascii_lowercase),
        None => false,
    }
}

/// Parcourt les mots repliés d'un nom : séparateurs, camelCase, passages
/// lettre/chiffre et fins de sigle (`XMLFile` donne `xml`, `file`).
pub fn for_each_token(orig: &str, mut f: impl FnMut(&str)) {
    let mut cur = String::with_capacity(16);
    let mut chars = orig.chars().peekable();
    let mut prev: Option<char> = None;
    while let Some(c) = chars.next() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                f(&cur);
                cur.clear();
            }
            prev = None;
            continue;
        }
        if let Some(p) = prev {
            let camel = p.is_lowercase() && c.is_uppercase();
            let digit = p.is_numeric() != c.is_numeric();
            let acronym_end =
                p.is_uppercase() && c.is_uppercase() && chars.peek().is_some_and(|n| n.is_lowercase());
            if (camel || digit || acronym_end) && !cur.is_empty() {
                f(&cur);
                cur.clear();
            }
        }
        fold_char(c, &mut |x| cur.push(x));
        prev = Some(c);
    }
    if !cur.is_empty() {
        f(&cur);
    }
}

/// Retire la marque du pluriel français ou anglais. `None` si le mot ne change pas.
pub fn stem(term: &str) -> Option<String> {
    if term.len() < 4 || !term.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if term.ends_with("eaux") {
        return Some(term[..term.len() - 1].to_owned());
    }
    if let Some(s) = term.strip_suffix("aux") {
        return Some(format!("{s}al"));
    }
    if let Some(s) = term.strip_suffix("ies") {
        return Some(format!("{s}y"));
    }
    if term.ends_with("ss") {
        return None;
    }
    term.strip_suffix('s').or_else(|| term.strip_suffix('x')).map(str::to_owned)
}

/// Voisins de chaque lettre sur un clavier AZERTY ou QWERTY.
fn neighbours() -> &'static [u32; 26] {
    static TABLE: OnceLock<[u32; 26]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 26];
        for layout in [
            ["azertyuiop", "qsdfghjklm", "wxcvbn"],
            ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
        ] {
            for (r, row) in layout.iter().enumerate() {
                for (c, a) in row.bytes().enumerate() {
                    let mut link = |other: Option<u8>| {
                        if let Some(b) = other {
                            table[(a - b'a') as usize] |= 1 << (b - b'a');
                            table[(b - b'a') as usize] |= 1 << (a - b'a');
                        }
                    };
                    link(row.as_bytes().get(c + 1).copied());
                    if let Some(below) = layout.get(r + 1) {
                        let below = below.as_bytes();
                        link(below.get(c).copied());
                        if c > 0 {
                            link(below.get(c - 1).copied());
                        }
                    }
                }
            }
        }
        table
    })
}

#[inline]
fn keys_adjacent(a: u8, b: u8) -> bool {
    a.is_ascii_lowercase()
        && b.is_ascii_lowercase()
        && neighbours()[(a - b'a') as usize] & (1 << (b - b'a')) != 0
}

/// Coût d'une faute franche. Les fautes courantes (touche voisine, lettres
/// inversées, lettre doublée ou oubliée) coûtent moitié moins.
pub const EDIT: u32 = 2;
const SLIP: u32 = 1;

/// Distance d'édition pondérée, limitée à `max`. `None` si elle est dépassée.
pub fn typo_distance(a: &[u8], b: &[u8], max: u32) -> Option<u32> {
    let (n, m) = (a.len(), b.len());
    if n.abs_diff(m) as u32 * SLIP > max || n > 64 || m > 64 {
        return None;
    }
    let width = m + 1;
    // La ligne 0 du calcul occupe rows[0] : c'est elle qui fait payer les insertions initiales.
    let mut rows = [[0u32; 65]; 3];
    for (j, cell) in rows[0].iter_mut().enumerate().take(width) {
        *cell = j as u32 * EDIT;
    }
    for i in 1..=n {
        let (cur, prev, prev2) = (i % 3, (i + 2) % 3, (i + 1) % 3);
        rows[cur][0] = i as u32 * EDIT;
        let mut best = rows[cur][0];
        for j in 1..=m {
            let (x, y) = (a[i - 1], b[j - 1]);
            let subst = if x == y {
                0
            } else if keys_adjacent(x, y) {
                SLIP
            } else {
                EDIT
            };
            // Lettre en trop ou en moins : moins chère si elle double sa voisine.
            let del = if i >= 2 && a[i - 2] == x { SLIP } else { EDIT };
            let ins = if j >= 2 && b[j - 2] == y { SLIP } else { EDIT };
            let mut v = (rows[prev][j - 1] + subst).min(rows[prev][j] + del).min(rows[cur][j - 1] + ins);
            if i >= 2 && j >= 2 && x == b[j - 2] && a[i - 2] == y {
                v = v.min(rows[prev2][j - 2] + SLIP);
            }
            rows[cur][j] = v;
            best = best.min(v);
        }
        if best > max {
            return None;
        }
    }
    let d = rows[n % 3][m];
    (d <= max).then_some(d)
}

/// Budget de fautes accepté pour un mot de cette longueur.
pub fn typo_budget(len: usize) -> u32 {
    match len {
        0..=2 => 0,
        3 | 4 => EDIT,
        5..=7 => EDIT + SLIP,
        _ => 2 * EDIT,
    }
}

/// Masque des lettres présentes : écarte vite les mots sans rapport.
#[inline]
pub fn letter_mask(s: &[u8]) -> u32 {
    s.iter().fold(0, |m, &b| {
        if b.is_ascii_lowercase() { m | 1 << (b - b'a') } else { m }
    })
}

/// Clé phonétique, pensée pour le français et correcte en anglais courant.
/// `fotos` et `photos`, `kontrat` et `contrat` y reçoivent la même clé.
pub fn phonetic(s: &str) -> String {
    let b = s.as_bytes();
    let at = |k: usize| b.get(k).copied().unwrap_or(0);
    let vowel = |c: u8| matches!(c, b'a' | b'e' | b'i' | b'o' | b'u' | b'y');
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let (c, n, n2) = (b[i], at(i + 1), at(i + 2));
        let nasal = matches!(n, b'n' | b'm') && !vowel(n2) && n2 != n;
        let (emit, advance): (&[u8], usize) = match c {
            b'p' if n == b'h' => (b"f", 2),
            b'q' if n == b'u' => (b"k", 2),
            b'q' => (b"k", 1),
            b'c' => match n {
                b'h' => (b"s", 2),
                b'k' => (b"k", 2),
                b'e' | b'i' | b'y' => (b"s", 1),
                _ => (b"k", 1),
            },
            b'g' => match n {
                b'u' if matches!(n2, b'e' | b'i') => (b"g", 2),
                b'e' | b'i' | b'y' => (b"j", 1),
                b'h' => (b"g", 2),
                _ => (b"g", 1),
            },
            b's' if n == b'h' => (b"s", 2),
            b's' if n == b'c' && matches!(n2, b'e' | b'i') => (b"s", 2),
            b'z' => (b"s", 1),
            b'x' => (b"ks", 1),
            b'w' => (b"v", 1),
            b'h' => (b"", 1),
            b'y' => (b"i", 1),
            b't' if n == b'i' && n2 == b'o' && at(i + 3) == b'n' => (b"s", 1),
            b'e' if n == b'a' && n2 == b'u' => (b"o", 3),
            b'a' if n == b'u' => (b"o", 2),
            b'a' if n == b'i' => (b"e", 2),
            b'e' if n == b'i' => (b"e", 2),
            b'o' if n == b'u' => (b"u", 2),
            b'o' if n == b'i' => (b"wa", 2),
            b'a' | b'e' if nasal => (b"A", 2),
            b'i' if nasal => (b"I", 2),
            b'o' if nasal => (b"O", 2),
            _ => (&b[i..=i], 1),
        };
        for &e in emit {
            if out.last() != Some(&e) {
                out.push(e);
            }
        }
        i += advance;
    }
    // Lettres finales muettes.
    for _ in 0..2 {
        if out.len() > 2 && matches!(out.last(), Some(b'e' | b's' | b't' | b'd' | b'p')) {
            out.pop();
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Caractère à ne jamais afficher tel quel : contrôle ou inversion bidirectionnelle.
/// Ce sont eux qui permettent de déguiser `facture\u{202E}fdp.exe` en PDF.
#[inline]
pub fn is_deceptive_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            | '\u{061C}' | '\u{FEFF}' | '\u{200B}'..='\u{200D}' | '\u{2060}')
}

/// Version affichable d'un nom : les caractères trompeurs deviennent visibles.
pub fn display_safe(s: &str) -> String {
    if s.chars().any(is_deceptive_char) {
        s.chars().map(|c| if is_deceptive_char(c) { '\u{FFFD}' } else { c }).collect()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_removes_case_accents_and_ligatures() {
        assert_eq!(fold("Résumé_ÉTÉ"), "resume_ete");
        assert_eq!(fold("Cœur d’Œuvre"), "coeur d'oeuvre");
        assert_eq!(fold("STRAẞE"), "strasse");
        assert_eq!(fold("ﬁchier"), "fichier");
        assert_eq!(fold("日本語.txt"), "日本語.txt");
    }

    #[test]
    fn fold_map_points_back_to_original_bytes() {
        let (folded, map) = fold_with_map("Été.pdf");
        assert_eq!(folded, "ete.pdf");
        assert_eq!(map[0], (0, 2));
        assert_eq!(map[1], (2, 3));
        assert_eq!(map[2], (3, 5));
        assert_eq!(map[3], (5, 6));
    }

    #[test]
    fn original_offset_agrees_with_the_map() {
        for s in ["abc", "Été à Nice", "œuvre ßeta 日本語", "ﬁn", ""] {
            let (folded, map) = fold_with_map(s);
            for pos in 0..folded.len() {
                assert_eq!(original_offset(s, pos), map[pos].0 as usize, "{s} à {pos}");
            }
            assert_eq!(original_offset(s, folded.len()), s.len());
        }
    }

    #[test]
    fn path_within_respects_folder_boundaries() {
        assert!(path_within("d:\\jeux", "d:\\jeux"));
        assert!(path_within("d:\\jeux\\a", "d:\\jeux"));
        assert!(path_within("d:\\jeux\\a", "d:\\jeux\\"));
        assert!(path_within("d:\\a", "d:\\"));
        assert!(!path_within("d:\\jeux-video", "d:\\jeux"));
        assert!(!path_within("d:\\jeu", "d:\\jeux"));
    }

    #[test]
    fn tokens_split_on_every_kind_of_boundary() {
        let mut got = Vec::new();
        for_each_token("MonRapport_FINAL-v2 XMLFile.PDF", |t| got.push(t.to_owned()));
        assert_eq!(got, ["mon", "rapport", "final", "v", "2", "xml", "file", "pdf"]);
    }

    #[test]
    fn word_starts_use_separators_digits_and_camel_case() {
        let orig = b"gui_SearchEngine2";
        let norm = orig.to_ascii_lowercase();
        assert!(is_word_start(&norm, Some(orig), 0));
        assert!(is_word_start(&norm, Some(orig), 4));
        assert!(is_word_start(&norm, Some(orig), 10));
        assert!(is_word_start(&norm, Some(orig), 16));
        assert!(!is_word_start(&norm, Some(orig), 5));
    }

    #[test]
    fn stem_handles_plurals_without_touching_short_words() {
        assert_eq!(stem("factures").as_deref(), Some("facture"));
        assert_eq!(stem("journaux").as_deref(), Some("journal"));
        assert_eq!(stem("gateaux").as_deref(), Some("gateau"));
        assert_eq!(stem("class"), None);
        assert_eq!(stem("gas"), None);
    }

    #[test]
    fn common_slips_cost_less_than_real_mistakes() {
        assert_eq!(typo_distance(b"raport", b"rapport", 4), Some(SLIP));
        assert_eq!(typo_distance(b"rapprot", b"rapport", 4), Some(SLIP));
        // `q` et `a` sont voisins en AZERTY, `e` et `r` sur tous les claviers.
        assert_eq!(typo_distance(b"qvion", b"avion", 4), Some(SLIP));
        assert_eq!(typo_distance(b"rapxort", b"rapport", 4), Some(EDIT));
        assert_eq!(typo_distance(b"banane", b"rapport", 4), None);
    }

    #[test]
    fn every_position_in_the_word_pays_for_its_edits() {
        // Insertions et suppressions au début, au milieu et à la fin.
        assert_eq!(typo_distance(b"port", b"export", 8), Some(2 * EDIT));
        assert_eq!(typo_distance(b"export", b"port", 8), Some(2 * EDIT));
        assert_eq!(typo_distance(b"abcd", b"abXYcd", 8), Some(2 * EDIT));
        assert_eq!(typo_distance(b"abcd", b"abcdef", 8), Some(2 * EDIT));
        assert_eq!(typo_distance(b"", b"ab", 8), Some(2 * EDIT));
        assert_eq!(typo_distance(b"ab", b"", 8), Some(2 * EDIT));
        assert_eq!(typo_distance(b"abc", b"abc", 8), Some(0));
        // `r` et `e` sont voisins, mais le `s` initial reste une vraie faute.
        assert_eq!(typo_distance(b"raport", b"seaport", 8), Some(EDIT + SLIP));
        assert_eq!(typo_distance(b"raport", b"rapport", 8), Some(SLIP));
    }

    #[test]
    fn phonetic_key_groups_french_spellings() {
        for (a, b) in [
            ("fotos", "photos"),
            ("kontrat", "contrat"),
            ("factur", "factures"),
            ("rapor", "rapport"),
            ("sinema", "cinema"),
            ("impo", "impots"),
            ("oto", "auto"),
            ("documant", "document"),
        ] {
            assert_eq!(phonetic(a), phonetic(b), "{a} / {b}");
        }
        assert_ne!(phonetic("facture"), phonetic("voiture"));
    }

    #[test]
    fn deceptive_names_are_made_visible() {
        let spoof = "facture\u{202E}fdp.exe";
        assert!(spoof.chars().any(is_deceptive_char));
        assert_eq!(display_safe(spoof), "facture\u{FFFD}fdp.exe");
        assert_eq!(display_safe("été.pdf"), "été.pdf");
    }
}
