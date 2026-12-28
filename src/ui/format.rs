//! Mise en forme des valeurs et du texte surligné.

use std::ops::Range;

use egui::epaint::text::{FontsView, LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, FontId, Stroke};
use time::{OffsetDateTime, UtcOffset};

use super::theme::Palette;
use crate::lang::{self, Both, Noun};
use crate::{t, tf};

const MONTHS: [Both; 12] = [
    Both("janv.", "Jan"),
    Both("févr.", "Feb"),
    Both("mars", "Mar"),
    Both("avr.", "Apr"),
    Both("mai", "May"),
    Both("juin", "Jun"),
    Both("juil.", "Jul"),
    Both("août", "Aug"),
    Both("sept.", "Sep"),
    Both("oct.", "Oct"),
    Both("nov.", "Nov"),
    Both("déc.", "Dec"),
];

/// Date lisible : « il y a 5 min », « hier », « 12 mars », « 12 mars 2023 » ou « Mar 12, 2023 ».
pub fn relative_date(unix: u32, now: u64, offset: UtcOffset) -> String {
    if unix == 0 {
        return String::new();
    }
    let unix = unix as u64;
    if unix > now + 60 {
        return absolute_date(unix as u32, offset, true);
    }
    let age = now.saturating_sub(unix);
    let date_of = |t: u64| OffsetDateTime::from_unix_timestamp(t as i64).ok().map(|d| d.to_offset(offset).date());
    let (Some(then), Some(today)) = (date_of(unix), date_of(now)) else {
        return String::new();
    };
    let days = (today - then).whole_days();
    match () {
        _ if age < 60 => t!("à l'instant", "just now").to_owned(),
        _ if age < 3600 => tf!("il y a {} min", "{} min ago", age / 60),
        _ if days == 0 => tf!("il y a {} h", "{} h ago", age / 3600),
        _ if days == 1 => t!("hier", "yesterday").to_owned(),
        _ if days < 7 => tf!("il y a {days} j", "{days} days ago"),
        _ => absolute_date(unix as u32, offset, then.year() != today.year()),
    }
}

fn absolute_date(unix: u32, offset: UtcOffset, with_year: bool) -> String {
    let Ok(d) = OffsetDateTime::from_unix_timestamp(unix as i64) else {
        return String::new();
    };
    let d = d.to_offset(offset);
    let (day, month) = (d.day(), MONTHS[d.month() as usize - 1].text());
    if with_year { with_year_of(d) } else { tf!("{day} {month}", "{month} {day}") }
}

fn with_year_of(d: OffsetDateTime) -> String {
    let (day, month, year) = (d.day(), MONTHS[d.month() as usize - 1].text(), d.year());
    tf!("{day} {month} {year}", "{month} {day}, {year}")
}

/// Date complète, pour les infobulles et le détail.
pub fn full_date(unix: u32, offset: UtcOffset) -> String {
    let Ok(d) = OffsetDateTime::from_unix_timestamp(unix as i64) else {
        return String::new();
    };
    if unix == 0 {
        return String::new();
    }
    let d = d.to_offset(offset);
    tf!("{} à {:02}:{:02}", "{} at {:02}:{:02}", with_year_of(d), d.hour(), d.minute())
}

/// Compteur compact : `2,2 M`, `606 k`, ou `2.2M` et `606k` en anglais.
pub fn compact_count(n: u64) -> String {
    match n {
        0..=9_999 => grouped(n),
        10_000..=999_999 => tf!("{} k", "{}k", n / 1000),
        _ => {
            let millions = lang::decimal(format!("{:.1}", n as f64 / 1_000_000.0));
            tf!("{millions} M", "{millions}M")
        },
    }
}

/// `1 248 503`, avec l'espace insécable fine du français, ou `1,248,503`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(if lang::is_french() { '\u{202F}' } else { ',' });
        }
        out.push(c);
    }
    out
}

/// Accorde un nom avec son nombre : « 1 résultat », « 3 résultats ».
pub fn plural(n: u64, noun: Noun) -> String {
    format!("{} {}", grouped(n), noun.agreed(n))
}

/// Part d'un tout, déjà en pour cent : « 12 % », ou « 12% » en anglais.
pub fn percent(number: &str) -> String {
    tf!("{number}\u{202F}%", "{number}%")
}

/// Coupe un texte trop long en son milieu, au caractère près.
pub fn shorten(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let kept = max.saturating_sub(1);
    let head: String = text.chars().take(kept - kept / 3).collect();
    let tail: String = text.chars().skip(count - kept / 3).collect();
    format!("{head}…{tail}")
}

/// Réunit des constats en une phrase : « Le nom contient ce texte, modifié récemment ».
pub fn sentence(parts: &[&str]) -> String {
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            out.push_str(part);
            continue;
        }
        out.push_str(", ");
        let mut chars = part.chars();
        out.extend(chars.next().into_iter().flat_map(char::to_lowercase));
        out.push_str(chars.as_str());
    }
    out
}

/// Raccourcit en gardant le début et la fin. `tail_share` : part de la largeur laissée
/// à la fin, importante pour garder visibles une extension ou le dernier dossier.
pub fn elide_middle(
    fonts: &mut FontsView<'_>,
    text: &str,
    ranges: &[Range<usize>],
    font: &FontId,
    max_width: f32,
    tail_share: f32,
) -> (String, Vec<Range<usize>>) {
    let widths: Vec<(usize, char, f32)> = text
        .char_indices()
        .map(|(i, c)| (i, c, fonts.glyph_width(font, c)))
        .collect();
    let total: f32 = widths.iter().map(|w| w.2).sum();
    if total <= max_width {
        return (text.to_owned(), ranges.to_vec());
    }
    let budget = (max_width - fonts.glyph_width(font, '…')).max(0.0);
    let tail_budget = budget * tail_share;
    let mut tail_start = text.len();
    let mut used = 0.0;
    for (i, _, w) in widths.iter().rev() {
        if used + w > tail_budget {
            break;
        }
        used += w;
        tail_start = *i;
    }
    let head_budget = budget - used;
    let mut head_end = 0;
    let mut used = 0.0;
    for (i, c, w) in &widths {
        if used + w > head_budget || *i >= tail_start {
            break;
        }
        used += w;
        head_end = i + c.len_utf8();
    }
    let out = format!("{}…{}", &text[..head_end], &text[tail_start..]);
    let shift = head_end + '…'.len_utf8();
    let mut mapped = Vec::with_capacity(ranges.len());
    for r in ranges {
        if r.start < head_end {
            mapped.push(r.start..r.end.min(head_end));
        }
        if r.end > tail_start {
            let s = r.start.max(tail_start);
            mapped.push(s - tail_start + shift..r.end - tail_start + shift);
        }
    }
    (out, mapped)
}

/// Sépare les dossiers d'un emplacement affiché.
pub const STEP: &str = " › ";

/// Raccourcit un emplacement en retirant des dossiers entiers, juste après le premier :
/// le lecteur et les derniers dossiers situent mieux un fichier qu'un nom coupé en deux.
pub fn elide_steps(
    fonts: &mut FontsView<'_>,
    place: &str,
    ranges: &[Range<usize>],
    font: &FontId,
    max_width: f32,
) -> (String, Vec<Range<usize>>) {
    let mut width = |s: &str| s.chars().map(|c| fonts.glyph_width(font, c)).sum::<f32>();
    if width(place) <= max_width {
        return (place.to_owned(), ranges.to_vec());
    }
    let head = place.find(STEP).map_or(0, |i| i + STEP.len());
    let lead = format!("{}…{STEP}", &place[..head]);
    let room = max_width - width(&lead);
    let mut tail = head;
    while let Some(next) = place[tail..].find(STEP) {
        tail += next + STEP.len();
        if width(&place[tail..]) <= room {
            let shown = format!("{lead}{}", &place[tail..]);
            let mapped = ranges
                .iter()
                .filter_map(|r| match r {
                    r if r.start < head => Some(r.start..r.end.min(head)),
                    r if r.end > tail => Some(r.start.max(tail) - tail + lead.len()..r.end - tail + lead.len()),
                    _ => None,
                })
                .collect();
            return (shown, mapped);
        }
    }
    elide_middle(fonts, place, ranges, font, max_width, 0.7)
}

/// Texte avec ses passages surlignés.
pub fn highlight_job(
    text: &str,
    ranges: &[Range<usize>],
    font: &FontId,
    color: Color32,
    pal: &Palette,
    width: Option<f32>,
) -> LayoutJob {
    let plain = TextFormat::simple(font.clone(), color);
    let marked = TextFormat {
        font_id: font.clone(),
        color: pal.on_marker,
        background: pal.marker,
        expand_bg: 0.0,
        underline: Stroke::NONE,
        ..TextFormat::default()
    };
    let mut job = LayoutJob::default();
    let mut at = 0;
    for r in ranges {
        let (Some(before), Some(hit)) = (text.get(at..r.start), text.get(r.clone())) else {
            continue;
        };
        if !before.is_empty() {
            job.append(before, 0.0, plain.clone());
        }
        if !hit.is_empty() {
            job.append(hit, 0.0, marked.clone());
        }
        at = r.end;
    }
    if let Some(rest) = text.get(at..) {
        if !rest.is_empty() {
            job.append(rest, 0.0, plain);
        }
    }
    match width {
        Some(w) => {
            job.wrap = TextWrapping { max_width: w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        }
        None => job.wrap = TextWrapping::default(),
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_794_000_000;

    fn rel(age: u64) -> String {
        relative_date((NOW - age) as u32, NOW, UtcOffset::UTC)
    }

    #[test]
    fn dates_read_naturally() {
        assert_eq!(rel(5), "à l'instant");
        assert_eq!(rel(300), "il y a 5 min");
        assert_eq!(rel(3 * 86_400), "il y a 3 j");
        assert!(rel(40 * 86_400).contains("sept.") || rel(40 * 86_400).contains("oct."));
        assert!(rel(800 * 86_400).contains("2024"));
        assert_eq!(relative_date(0, NOW, UtcOffset::UTC), "");
    }

    #[test]
    fn future_dates_show_their_year() {
        assert!(relative_date((NOW + 400 * 86_400) as u32, NOW, UtcOffset::UTC).contains("2027")
            || relative_date((NOW + 400 * 86_400) as u32, NOW, UtcOffset::UTC).contains("2028"));
    }

    #[test]
    fn counts_stay_compact_and_french() {
        assert_eq!(compact_count(950), "950");
        assert_eq!(compact_count(606_343), "606 k");
        assert_eq!(compact_count(2_212_258), "2,2 M");
        assert_eq!(grouped(1_248_503), "1\u{202F}248\u{202F}503");
        assert_eq!(grouped(999), "999");
        assert_eq!(plural(1, lang::FILES), "1 fichier");
        assert_eq!(plural(0, lang::FILES), "0 fichier");
        assert_eq!(plural(3, lang::FILES), "3 fichiers");
    }

    #[test]
    fn dates_and_counts_read_naturally_in_english() {
        lang::within(lang::Lang::English, || {
            assert_eq!(rel(5), "just now");
            assert_eq!(rel(300), "5 min ago");
            assert_eq!(rel(3 * 86_400), "3 days ago");
            // 1 700 000 000 : le 14 novembre 2023 à 22 h 13, temps universel.
            assert_eq!(relative_date(1_700_000_000, NOW, UtcOffset::UTC), "Nov 14, 2023");
            assert_eq!(relative_date(1_700_000_000, 1_702_000_000, UtcOffset::UTC), "Nov 14");
            assert_eq!(full_date(1_700_000_000, UtcOffset::UTC), "Nov 14, 2023 at 22:13");
            assert_eq!(compact_count(606_343), "606k");
            assert_eq!(compact_count(2_212_258), "2.2M");
            assert_eq!(grouped(1_248_503), "1,248,503");
            assert_eq!(plural(0, lang::FILES), "0 files");
            assert_eq!(plural(1_200, lang::FILES), "1,200 files");
            assert_eq!(percent("12"), "12%");
        });
        assert_eq!(full_date(1_700_000_000, UtcOffset::UTC), "14 nov. 2023 à 22:13");
    }

    #[test]
    fn long_texts_keep_both_ends() {
        assert_eq!(shorten("été", 10), "été");
        assert_eq!(shorten("abcdefghij", 10), "abcdefghij");
        assert_eq!(shorten("abcdefghijk", 10), "abcdef…ijk");
        assert_eq!(shorten("ééééééé", 4).chars().count(), 4);
        assert_eq!(shorten("abc", 0), "…");
    }

    #[test]
    fn reasons_become_one_sentence() {
        assert_eq!(sentence(&[]), "");
        assert_eq!(sentence(&["Du type demandé"]), "Du type demandé");
        assert_eq!(sentence(&["Du type demandé", "Élément récent"]), "Du type demandé, élément récent");
    }

    #[test]
    fn highlight_tolerates_ranges_outside_the_text() {
        let pal = super::super::theme::NIGHT;
        let font = FontId::proportional(14.0);
        let job = highlight_job("été", &[1..2, 100..200], &font, pal.text, &pal, None);
        assert!(!job.text.is_empty());
    }
}
