//! Lecture de la requête : syntaxe explicite (`ext:pdf`, `size:>1go`, `-brouillon`)
//! et français ou anglais courant (« gros pdf de la semaine dernière »).
//!
//! Un mot ambigu reste une alternative : `photos` désigne les images *ou* les noms
//! contenant « photos ». Seules les expressions sans ambiguïté, comme « hier »,
//! deviennent des filtres stricts, et chacune peut être annulée depuis l'interface.

use std::ops::Range;

use regex::bytes::{Regex, RegexBuilder};
use time::{Date, Duration, Month, OffsetDateTime, Time, UtcOffset};

use super::lexicon::{self, Kind, KindSet, Meaning};
use super::text::fold;
use crate::lang::{self, Both, Noun};
use crate::{t, tf};

/// Longueur maximale d'une requête. Au-delà, le texte est tronqué.
pub const MAX_QUERY_BYTES: usize = 512;
const MAX_TERMS: usize = 16;
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Dossier personnel reconnu dans « dans documents ».
#[derive(Clone, Debug)]
pub struct KnownFolder {
    pub names: &'static [&'static str],
    pub label: Both,
    /// Chemin replié.
    pub path: String,
}

#[derive(Clone, Debug)]
pub struct ParseContext {
    pub now: OffsetDateTime,
    pub known_folders: Vec<KnownFolder>,
    /// Mode exact : pas d'interprétation, chaque mot est pris à la lettre.
    pub strict: bool,
}

impl ParseContext {
    pub fn current(known_folders: Vec<KnownFolder>, strict: bool) -> Self {
        let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
        Self { now, known_folders, strict }
    }
}

/// Autre sens possible d'un mot de la requête.
#[derive(Clone, Debug, PartialEq)]
pub enum Soft {
    Kinds(KindSet),
    Exts(Vec<String>),
    Folder,
    /// Intervalle `[début, fin[` en secondes Unix.
    Date(u32, u32),
}

#[derive(Clone, Debug)]
pub struct Term {
    /// Texte replié.
    pub text: String,
    /// Autres formes acceptées (`a|b`, variantes d'écriture d'une date).
    pub alts: Vec<String>,
    /// Entre guillemets : ni variantes ni autre sens.
    pub literal: bool,
    pub soft: Option<Soft>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Relevance,
    DateDesc,
    DateAsc,
    SizeDesc,
    SizeAsc,
    NameAsc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Target {
    #[default]
    Any,
    Files,
    Folders,
}

/// Effet d'un clic sur un morceau de la reformulation.
#[derive(Clone, Debug, PartialEq)]
pub enum ReadingAction {
    /// Mettre ce passage entre guillemets pour le prendre à la lettre.
    Literalize(Range<usize>),
    /// Retirer ce passage de la requête.
    Remove(Range<usize>),
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReadingPart {
    pub text: String,
    pub action: ReadingAction,
}

/// Motif appliqué au nom : expression régulière ou joker.
#[derive(Clone, Debug)]
pub struct NamePattern {
    pub regex: Regex,
    /// Vrai si le motif s'applique au nom replié (jokers), faux pour le nom d'origine.
    pub on_folded: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub raw: String,
    pub terms: Vec<Term>,
    pub excludes: Vec<String>,
    pub exts: Vec<String>,
    pub kinds: KindSet,
    pub target: Target,
    pub size: Option<(u64, u64)>,
    pub date: Option<(u32, u32)>,
    pub in_paths: Vec<String>,
    pub patterns: Vec<NamePattern>,
    /// Mots à trouver dans le texte des fichiers.
    pub content: Vec<String>,
    pub sort: Option<SortKey>,
    pub include_hidden: bool,
    pub reading: Vec<ReadingPart>,
    pub error: Option<String>,
}

impl Query {
    /// Vrai si la requête ne demande rien du tout.
    pub fn is_blank(&self) -> bool {
        self.terms.is_empty()
            && self.excludes.is_empty()
            && self.exts.is_empty()
            && self.kinds.is_empty()
            && self.target == Target::Any
            && self.size.is_none()
            && self.date.is_none()
            && self.in_paths.is_empty()
            && self.patterns.is_empty()
            && self.content.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Découpage
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Tok {
    raw: String,
    folded: String,
    span: Range<usize>,
    quoted: bool,
    negated: bool,
    prop: Option<(String, String)>,
}

fn closing_quote(c: char) -> Option<char> {
    match c {
        '"' => Some('"'),
        '«' => Some('»'),
        '“' => Some('”'),
        _ => None,
    }
}

fn known_prop(name: &str) -> bool {
    matches!(
        name,
        "ext" | "extension" | "type" | "kind" | "genre" | "size" | "taille" | "poids" | "date" | "modif"
            | "modifie" | "modified" | "in" | "dans" | "dir" | "path" | "chemin" | "dossier" | "folder" | "re"
            | "regex" | "content" | "contenu" | "texte" | "is" | "est" | "sort" | "tri" | "order"
    )
}

fn lex(s: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some(&(start, c)) = it.peek() {
        if c.is_whitespace() {
            it.next();
            continue;
        }
        let mut negated = false;
        if c == '-' {
            let mut probe = it.clone();
            probe.next();
            if probe.peek().is_some_and(|&(_, n)| !n.is_whitespace() && !n.is_ascii_digit()) {
                negated = true;
                it.next();
            }
        }
        let Some(&(body, first)) = it.peek() else { break };
        if let Some(close) = closing_quote(first) {
            it.next();
            let inner = body + first.len_utf8();
            let mut end = s.len();
            let mut after = s.len();
            for (i, ch) in it.by_ref() {
                if ch == close {
                    end = i;
                    after = i + ch.len_utf8();
                    break;
                }
            }
            let raw = s[inner..end].trim().to_owned();
            if !raw.is_empty() {
                let folded = fold(&raw);
                toks.push(Tok { raw, folded, span: start..after, quoted: true, negated, prop: None });
            }
            continue;
        }

        let mut prop: Option<(String, String)> = None;
        let mut end = s.len();
        while let Some(&(i, ch)) = it.peek() {
            if ch.is_whitespace() {
                end = i;
                break;
            }
            it.next();
            if ch == ':' && prop.is_none() {
                let name = fold(&s[body..i]);
                if known_prop(&name) {
                    let value_start = i + 1;
                    if let Some(close) = it.peek().and_then(|&(_, q)| closing_quote(q)) {
                        let (q_at, q) = *it.peek().expect("présence vérifiée");
                        it.next();
                        let inner = q_at + q.len_utf8();
                        let mut value_end = s.len();
                        let mut after = s.len();
                        for (j, ch2) in it.by_ref() {
                            if ch2 == close {
                                value_end = j;
                                after = j + ch2.len_utf8();
                                break;
                            }
                        }
                        prop = Some((name, s[inner..value_end].to_owned()));
                        end = after;
                        break;
                    }
                    let mut value_end = s.len();
                    while let Some(&(j, ch2)) = it.peek() {
                        if ch2.is_whitespace() {
                            value_end = j;
                            break;
                        }
                        it.next();
                    }
                    prop = Some((name, s[value_start..value_end].to_owned()));
                    end = value_end;
                    break;
                }
            }
        }
        let raw = s[body..end].to_owned();
        if raw.is_empty() {
            continue;
        }
        let folded = fold(raw.trim_end_matches([',', ';', '!']));
        if folded.is_empty() {
            continue;
        }
        toks.push(Tok { raw, folded, span: start..end, quoted: false, negated, prop });
    }
    split_elisions(toks)
}

/// Sépare `d'hier` en `d'` et `hier`, sans toucher à `aujourd'hui`.
fn split_elisions(toks: Vec<Tok>) -> Vec<Tok> {
    let mut out = Vec::with_capacity(toks.len());
    for t in toks {
        if t.quoted || t.prop.is_some() || t.folded.starts_with("aujourd") {
            out.push(t);
            continue;
        }
        let Some(pos) = t.folded.find('\'') else {
            out.push(t);
            continue;
        };
        let head = &t.folded[..pos];
        let tail = &t.folded[pos + 1..];
        if !matches!(head, "d" | "l" | "j" | "n" | "s" | "c" | "qu" | "m" | "t") || tail.is_empty() {
            out.push(t);
            continue;
        }
        let raw_pos = t.raw.find(['\'', '’']).unwrap_or(0);
        let apostrophe = t.raw[raw_pos..].chars().next().map_or(1, char::len_utf8);
        let split = t.span.end - t.raw.len() + raw_pos + apostrophe;
        out.push(Tok {
            raw: t.raw[..raw_pos].to_owned(),
            folded: head.to_owned(),
            span: t.span.start..split,
            quoted: false,
            negated: t.negated,
            prop: None,
        });
        out.push(Tok {
            raw: t.raw[raw_pos + apostrophe..].to_owned(),
            folded: tail.to_owned(),
            span: split..t.span.end,
            quoted: false,
            negated: false,
            prop: None,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Tailles
// ---------------------------------------------------------------------------

fn unit_factor(unit: &str) -> Option<u64> {
    const K: u64 = 1024;
    Some(match unit {
        "o" | "b" | "octet" | "octets" | "byte" | "bytes" => 1,
        "k" | "ko" | "kb" | "kio" | "kib" => K,
        "m" | "mo" | "mb" | "mio" | "mib" | "mega" | "megas" => K * K,
        "g" | "go" | "gb" | "gio" | "gib" | "giga" | "gigas" => K * K * K,
        "t" | "to" | "tb" | "tio" | "tib" | "tera" | "teras" => K * K * K * K,
        _ => return None,
    })
}

fn parse_number(s: &str) -> Option<f64> {
    let v: f64 = s.replace(',', ".").parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

fn to_bytes(value: f64, factor: u64) -> u64 {
    (value * factor as f64).min(u64::MAX as f64) as u64
}

/// `10mo`, `1,5go`. L'unité est obligatoire si `require_unit`.
fn parse_size_token(s: &str, require_unit: bool) -> Option<u64> {
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(s.len());
    let value = parse_number(&s[..split])?;
    let unit = s[split..].trim();
    if unit.is_empty() {
        return (!require_unit).then(|| to_bytes(value, 1));
    }
    Some(to_bytes(value, unit_factor(unit)?))
}

/// Valeur de `size:` : `>10mo`, `<=1go`, `1mo..5mo`, `vide`.
fn parse_size_expr(v: &str) -> Option<(u64, u64)> {
    let v = fold(v);
    if matches!(v.as_str(), "vide" | "empty" | "0") {
        return Some((0, 0));
    }
    if let Some((a, b)) = v.split_once("..") {
        return Some((parse_size_token(a, false)?, parse_size_token(b, false)?));
    }
    if let Some(r) = v.strip_prefix(">=") {
        return Some((parse_size_token(r, false)?, u64::MAX));
    }
    if let Some(r) = v.strip_prefix('>') {
        return Some((parse_size_token(r, false)?.saturating_add(1), u64::MAX));
    }
    if let Some(r) = v.strip_prefix("<=") {
        return Some((0, parse_size_token(r, false)?));
    }
    if let Some(r) = v.strip_prefix('<') {
        return Some((0, parse_size_token(r, false)?.saturating_sub(1)));
    }
    let exact = parse_size_token(&v, false)?;
    Some((exact, exact))
}

/// Taille lisible : `1,5 Mo`, ou `1.5 MB` en anglais.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [Both; 5] = [Both("o", "B"), Both("Ko", "KB"), Both("Mo", "MB"), Both("Go", "GB"), Both("To", "TB")];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 || v >= 100.0 || v.fract() < 0.05 {
        format!("{v:.0} {}", UNITS[u].text())
    } else {
        format!("{} {}", lang::decimal(format!("{v:.1}")), UNITS[u].text())
    }
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

fn month_of(word: &str) -> Option<Month> {
    use Month::*;
    Some(match word {
        "janvier" | "janv" | "january" | "jan" => January,
        "fevrier" | "fev" | "february" | "feb" => February,
        "mars" | "march" => March,
        "avril" | "avr" | "april" | "apr" => April,
        "mai" | "may" => May,
        "juin" | "june" | "jun" => June,
        "juillet" | "juil" | "july" | "jul" => July,
        "aout" | "august" | "aug" => August,
        "septembre" | "sept" | "september" | "sep" => September,
        "octobre" | "oct" | "october" => October,
        "novembre" | "nov" | "november" => November,
        "decembre" | "dec" | "december" => December,
        _ => return None,
    })
}

fn month_name(m: Month) -> &'static str {
    use Month::*;
    match m {
        January => t!("janvier", "January"),
        February => t!("février", "February"),
        March => t!("mars", "March"),
        April => t!("avril", "April"),
        May => t!("mai", "May"),
        June => t!("juin", "June"),
        July => t!("juillet", "July"),
        August => t!("août", "August"),
        September => t!("septembre", "September"),
        October => t!("octobre", "October"),
        November => t!("novembre", "November"),
        December => t!("décembre", "December"),
    }
}

/// « de mars 2024 », mais « d'avril 2024 ».
fn from_month(m: Month, y: i32) -> String {
    let name = month_name(m);
    match m {
        Month::April | Month::August | Month::October => tf!("d'{name} {y}", "from {name} {y}"),
        _ => tf!("de {name} {y}", "from {name} {y}"),
    }
}

fn from_day(d: u8, m: Month, y: i32) -> String {
    let name = month_name(m);
    tf!("du {d} {name} {y}", "from {name} {d}, {y}")
}

fn weekday_of(word: &str) -> Option<u8> {
    Some(match word {
        "lundi" | "monday" => 0,
        "mardi" | "tuesday" => 1,
        "mercredi" | "wednesday" => 2,
        "jeudi" | "thursday" => 3,
        "vendredi" | "friday" => 4,
        "samedi" | "saturday" => 5,
        "dimanche" | "sunday" => 6,
        _ => return None,
    })
}

fn weekday_name(day: u8) -> &'static str {
    match day {
        0 => t!("lundi", "Monday"),
        1 => t!("mardi", "Tuesday"),
        2 => t!("mercredi", "Wednesday"),
        3 => t!("jeudi", "Thursday"),
        4 => t!("vendredi", "Friday"),
        5 => t!("samedi", "Saturday"),
        _ => t!("dimanche", "Sunday"),
    }
}

fn number_word(word: &str) -> Option<i64> {
    if let Ok(n) = word.parse::<i64>() {
        return (0..=100_000).contains(&n).then_some(n);
    }
    Some(match word {
        "un" | "une" | "one" | "a" | "an" => 1,
        "deux" | "two" => 2,
        "trois" | "three" => 3,
        "quatre" | "four" => 4,
        "cinq" | "five" => 5,
        "six" => 6,
        "sept" | "seven" => 7,
        "huit" | "eight" => 8,
        "neuf" | "nine" => 9,
        "dix" | "ten" => 10,
        "douze" | "twelve" => 12,
        "quinze" | "fifteen" => 15,
        "trente" | "thirty" => 30,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Span {
    Day,
    Week,
    Month,
    Year,
}

fn span_of(word: &str) -> Option<Span> {
    Some(match word {
        "j" | "jour" | "jours" | "day" | "days" => Span::Day,
        "sem" | "semaine" | "semaines" | "week" | "weeks" => Span::Week,
        "mois" | "month" | "months" => Span::Month,
        "an" | "ans" | "annee" | "annees" | "year" | "years" => Span::Year,
        _ => return None,
    })
}

struct Clock {
    now: OffsetDateTime,
    offset: UtcOffset,
    today: Date,
}

impl Clock {
    fn new(now: OffsetDateTime) -> Self {
        Self { now, offset: now.offset(), today: now.date() }
    }

    fn at(&self, d: Date) -> u32 {
        d.with_time(Time::MIDNIGHT).assume_offset(self.offset).unix_timestamp().clamp(0, u32::MAX as i64) as u32
    }

    fn day(&self, d: Date) -> (u32, u32) {
        (self.at(d), self.at(d.next_day().unwrap_or(d)))
    }

    fn month(&self, y: i32, m: Month) -> Option<(u32, u32)> {
        let start = Date::from_calendar_date(y, m, 1).ok()?;
        let (ny, nm) = if m == Month::December { (y + 1, Month::January) } else { (y, m.next()) };
        Some((self.at(start), self.at(Date::from_calendar_date(ny, nm, 1).ok()?)))
    }

    fn year(&self, y: i32) -> Option<(u32, u32)> {
        let start = Date::from_calendar_date(y, Month::January, 1).ok()?;
        let end = Date::from_calendar_date(y + 1, Month::January, 1).ok()?;
        Some((self.at(start), self.at(end)))
    }

    /// Lundi de la semaine en cours.
    fn monday(&self) -> Date {
        self.today - Duration::days(self.today.weekday().number_days_from_monday() as i64)
    }

    fn end(&self) -> u32 {
        // Un peu de marge pour les fichiers horodatés quelques instants plus tard.
        (self.now.unix_timestamp() + 86_400).clamp(0, u32::MAX as i64) as u32
    }

    fn months_ago(&self, n: i64) -> (i32, Month) {
        let total = self.today.year() as i64 * 12 + self.today.month() as i64 - 1 - n;
        let year = total.div_euclid(12) as i32;
        let idx = total.rem_euclid(12) as u8 + 1;
        (year, Month::try_from(idx).unwrap_or(Month::January))
    }

    fn span_days(span: Span, n: i64) -> i64 {
        match span {
            Span::Day => n,
            Span::Week => n * 7,
            Span::Month => n * 30,
            Span::Year => n * 365,
        }
    }
}

fn plural_span(span: Span, n: i64) -> String {
    let unit = match span {
        Span::Day => Noun(Both("jour", "day"), Both("jours", "days")),
        Span::Week => Noun(Both("semaine", "week"), Both("semaines", "weeks")),
        Span::Month => Noun(Both("mois", "month"), Both("mois", "months")),
        Span::Year => Noun(Both("an", "year"), Both("ans", "years")),
    };
    format!("{n} {}", unit.agreed(n.unsigned_abs()))
}

/// « des 7 derniers jours », « des 3 dernières semaines ».
fn from_last(span: Span, n: i64) -> String {
    match (span, n) {
        (Span::Day, 1) => t!("du dernier jour", "from the last day").to_owned(),
        (Span::Week, 1) => t!("des 7 derniers jours", "from the last 7 days").to_owned(),
        (Span::Month, 1) => t!("des 30 derniers jours", "from the last 30 days").to_owned(),
        (Span::Year, 1) => t!("des 12 derniers mois", "from the last 12 months").to_owned(),
        (Span::Day, _) => tf!("des {n} derniers jours", "from the last {n} days"),
        (Span::Week, _) => tf!("des {n} dernières semaines", "from the last {n} weeks"),
        (Span::Month, _) => tf!("des {n} derniers mois", "from the last {n} months"),
        (Span::Year, _) => tf!("des {n} dernières années", "from the last {n} years"),
    }
}

/// Résultat de la lecture d'une expression de date.
struct DateHit {
    consumed: usize,
    range: (u32, u32),
    label: String,
    /// La date peut aussi figurer dans les noms de fichiers.
    soft_forms: Option<Vec<String>>,
}

fn hard(consumed: usize, range: (u32, u32), label: impl Into<String>) -> Option<DateHit> {
    Some(DateHit { consumed, range, label: label.into(), soft_forms: None })
}

fn soft(consumed: usize, range: (u32, u32), label: impl Into<String>, forms: Vec<String>) -> Option<DateHit> {
    Some(DateHit { consumed, range, label: label.into(), soft_forms: Some(forms) })
}

fn is_year(word: &str) -> Option<i32> {
    if word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit()) {
        let y: i32 = word.parse().ok()?;
        return (1970..=2100).contains(&y).then_some(y);
    }
    None
}

/// Lit `2024-03-15`, `15/03/2024`, `03/2024`, `2024-03`.
fn parse_numeric_date(word: &str) -> Option<(i32, u8, Option<u8>)> {
    let parts: Vec<&str> = word.split(['-', '/', '.']).collect();
    let num = |s: &str| -> Option<i32> {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
    };
    match parts.as_slice() {
        [y, m, d] if y.len() == 4 => Some((num(y)?, num(m)? as u8, Some(num(d)? as u8))),
        [d, m, y] if y.len() == 4 => Some((num(y)?, num(m)? as u8, Some(num(d)? as u8))),
        [y, m] if y.len() == 4 && m.len() <= 2 => Some((num(y)?, num(m)? as u8, None)),
        [m, y] if y.len() == 4 && m.len() <= 2 && !word.contains('.') => Some((num(y)?, num(m)? as u8, None)),
        _ => None,
    }
}

/// Reconnaît une expression de date à la position `i` de `w`.
fn try_date(w: &[&str], i: usize, clock: &Clock) -> Option<DateHit> {
    let at = |k: usize| w.get(k).copied().unwrap_or("");
    let (a, b, c) = (at(i), at(i + 1), at(i + 2));
    let today = clock.today;

    match a {
        "aujourd'hui" | "aujourdhui" | "today" => return hard(1, clock.day(today), t!("d'aujourd'hui", "from today")),
        "hier" | "yesterday" => return hard(1, clock.day(today - Duration::days(1)), t!("d'hier", "from yesterday")),
        "avant-hier" => return hard(1, clock.day(today - Duration::days(2)), t!("d'avant-hier", "from two days ago")),
        "avant" if b == "hier" => return hard(2, clock.day(today - Duration::days(2)), t!("d'avant-hier", "from two days ago")),
        "recent" | "recents" | "recente" | "recentes" | "recemment" | "recently" => {
            return hard(1, (clock.at(today - Duration::days(30)), clock.end()), t!("des 30 derniers jours", "from the last 30 days"));
        }
        _ => {}
    }

    let this_week = (clock.at(clock.monday()), clock.end());
    let last_week = {
        let monday = clock.monday();
        (clock.at(monday - Duration::days(7)), clock.at(monday))
    };
    let this_month = clock.month(today.year(), today.month())?;
    let last_month = {
        let (y, m) = clock.months_ago(1);
        clock.month(y, m)?
    };
    let this_year = clock.year(today.year())?;
    let last_year = clock.year(today.year() - 1)?;

    match (a, b) {
        ("ce", "matin") | ("cette", "nuit") | ("this", "morning") => {
            return hard(2, clock.day(today), t!("d'aujourd'hui", "from today"));
        }
        ("cette", "semaine") | ("this", "week") => return hard(2, this_week, t!("de cette semaine", "from this week")),
        ("semaine", "derniere" | "passee") | ("derniere", "semaine") | ("last", "week") => {
            return hard(2, last_week, t!("de la semaine dernière", "from last week"));
        }
        ("ce", "mois" | "mois-ci") | ("this", "month") => {
            let extra = usize::from(b == "mois" && c == "ci");
            return hard(2 + extra, this_month, t!("de ce mois-ci", "from this month"));
        }
        ("mois", "dernier" | "passe") | ("dernier", "mois") | ("last", "month") => {
            return hard(2, last_month, t!("du mois dernier", "from last month"));
        }
        ("cette", "annee") | ("this", "year") => return hard(2, this_year, t!("de cette année", "from this year")),
        ("annee", "derniere" | "passee") | ("an", "dernier" | "passe") | ("derniere", "annee") | ("last", "year") => {
            return hard(2, last_year, t!("de l'an dernier", "from last year"));
        }
        _ => {}
    }

    // « il y a 3 jours », « 3 days ago »
    if a == "il" && b == "y" && c == "a" {
        let n = number_word(at(i + 3))?;
        let span = span_of(at(i + 4))?;
        let days = Clock::span_days(span, n);
        let margin = match span {
            Span::Day => 0,
            Span::Week => 3,
            Span::Month => 15,
            Span::Year => 182,
        };
        let center = today - Duration::days(days);
        let range = (clock.at(center - Duration::days(margin)), clock.at(center + Duration::days(margin + 1)));
        return hard(5, range, tf!("d'il y a {}", "from {} ago", plural_span(span, n)));
    }
    if let (Some(n), Some(span)) = (number_word(a), span_of(b)) {
        if c == "ago" {
            let days = Clock::span_days(span, n);
            let center = today - Duration::days(days);
            return hard(3, clock.day(center), tf!("d'il y a {}", "from {} ago", plural_span(span, n)));
        }
        // « 7 derniers jours » se lit à partir du nombre.
    }

    // « les 7 derniers jours », « last 7 days », « depuis 3 semaines »
    if let (Some(n), "derniers" | "dernieres", Some(span)) = (number_word(a), b, span_of(c)) {
        let from = today - Duration::days(Clock::span_days(span, n));
        return hard(3, (clock.at(from), clock.end()), from_last(span, n));
    }
    if matches!(a, "last" | "past") {
        if let (Some(n), Some(span)) = (number_word(b), span_of(c)) {
            let from = today - Duration::days(Clock::span_days(span, n));
            return hard(3, (clock.at(from), clock.end()), from_last(span, n));
        }
    }
    if matches!(a, "depuis" | "since") {
        if let (Some(n), Some(span)) = (number_word(b), span_of(c)) {
            let from = today - Duration::days(Clock::span_days(span, n));
            return hard(3, (clock.at(from), clock.end()), from_last(span, n));
        }
        if let Some(wd) = weekday_of(b) {
            let back = (today.weekday().number_days_from_monday() as i64 - wd as i64).rem_euclid(7);
            let from = today - Duration::days(back);
            return hard(2, (clock.at(from), clock.end()), tf!("depuis {}", "since {}", weekday_name(wd)));
        }
        if let Some(y) = is_year(b) {
            return hard(2, (clock.year(y)?.0, clock.end()), tf!("depuis {y}", "since {y}"));
        }
    }
    if matches!(a, "avant" | "before") {
        if let Some(y) = is_year(b) {
            return hard(2, (0, clock.year(y)?.0), tf!("d'avant {y}", "from before {y}"));
        }
    }
    if matches!(a, "apres" | "after") {
        if let Some(y) = is_year(b) {
            return hard(2, (clock.year(y)?.1, clock.end()), tf!("d'après {y}", "from after {y}"));
        }
    }
    // « lundi dernier », « last monday »
    let past_day = match (a, b) {
        (day, "dernier" | "passe") | ("last", day) => weekday_of(day),
        _ => None,
    };
    if let Some(wd) = past_day {
        let back = (today.weekday().number_days_from_monday() as i64 - wd as i64).rem_euclid(7);
        let back = if back == 0 { 7 } else { back };
        return hard(2, clock.day(today - Duration::days(back)), tf!("de {} dernier", "from last {}", weekday_name(wd)));
    }

    // « 15 mars 2024 » ou « march 15 2024 », « mars 2024 », « en mars »
    let (day, month) = if month_of(a).is_some() { (b, a) } else { (a, b) };
    if let (Ok(d), Some(m), Some(y)) = (day.parse::<u8>(), month_of(month), is_year(c)) {
        if let Ok(date) = Date::from_calendar_date(y, m, d) {
            let iso = format!("{y:04}-{:02}-{d:02}", m as u8);
            let compact = format!("{y:04}{:02}{d:02}", m as u8);
            return soft(3, clock.day(date), from_day(d, m, y), vec![iso, compact]);
        }
    }
    if let (Some(m), Some(y)) = (month_of(a), is_year(b)) {
        let forms = vec![format!("{y:04}-{:02}", m as u8), format!("{y:04}{:02}", m as u8)];
        return soft(2, clock.month(y, m)?, from_month(m, y), forms);
    }
    if matches!(a, "en" | "in") {
        if let Some(m) = month_of(b) {
            if let Some(y) = is_year(c) {
                return hard(3, clock.month(y, m)?, from_month(m, y));
            }
            let y = if (m as u8) <= today.month() as u8 { today.year() } else { today.year() - 1 };
            return hard(2, clock.month(y, m)?, from_month(m, y));
        }
    }

    // Année seule, et dates chiffrées : elles figurent souvent dans les noms.
    if let Some(y) = is_year(a) {
        return soft(1, clock.year(y)?, tf!("de {y}", "from {y}"), vec![a.to_owned()]);
    }
    if let Some((y, m, d)) = parse_numeric_date(a) {
        let month = Month::try_from(m).ok()?;
        return match d {
            Some(d) => {
                let date = Date::from_calendar_date(y, month, d).ok()?;
                let forms = vec![
                    format!("{y:04}-{m:02}-{d:02}"),
                    format!("{y:04}{m:02}{d:02}"),
                    format!("{d:02}-{m:02}-{y:04}"),
                    format!("{d:02}_{m:02}_{y:04}"),
                ];
                soft(1, clock.day(date), from_day(d, month, y), forms)
            }
            None => {
                let forms = vec![format!("{y:04}-{m:02}"), format!("{y:04}{m:02}")];
                soft(1, clock.month(y, month)?, from_month(month, y), forms)
            }
        };
    }
    None
}

/// Valeur de `date:` : mêmes expressions, plus `>`, `<` et `a..b`.
fn parse_date_expr(value: &str, clock: &Clock) -> Option<((u32, u32), String)> {
    let v = fold(value);
    if let Some((a, b)) = v.split_once("..") {
        let from = single_date(a, clock)?.0;
        let to = single_date(b, clock)?.1;
        return Some(((from, to), tf!("entre {a} et {b}", "between {a} and {b}")));
    }
    if let Some(r) = v.strip_prefix(">=").or_else(|| v.strip_prefix('>')) {
        return Some(((single_date(r, clock)?.0, clock.end()), tf!("depuis {r}", "since {r}")));
    }
    if let Some(r) = v.strip_prefix("<=").or_else(|| v.strip_prefix('<')) {
        return Some(((0, single_date(r, clock)?.0), tf!("d'avant {r}", "from before {r}")));
    }
    // Forme courte `7j`, `2sem`, `3mois`, `1an`, ou `7d`, `2w`, `1y` : les N dernières unités.
    let split = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    if split > 0 && split < v.len() {
        if let (Ok(n), Some(span)) = (v[..split].parse::<i64>(), short_span(&v[split..])) {
            let from = clock.today - Duration::days(Clock::span_days(span, n));
            return Some(((clock.at(from), clock.end()), from_last(span, n)));
        }
    }
    let words: Vec<&str> = v.split_whitespace().collect();
    let hit = try_date(&words, 0, clock)?;
    Some((hit.range, hit.label))
}

/// Une lettre anglaise ne vaut qu'ici, après un nombre : ailleurs, « d » est un mot élidé.
fn short_span(unit: &str) -> Option<Span> {
    span_of(match unit {
        "d" => "day",
        "w" => "week",
        "y" => "year",
        _ => unit,
    })
}

fn single_date(word: &str, clock: &Clock) -> Option<(u32, u32)> {
    let words = [word.trim()];
    try_date(&words, 0, clock).map(|h| h.range)
}

// ---------------------------------------------------------------------------
// Tailles et tris en langage courant
// ---------------------------------------------------------------------------

struct SizeHit {
    consumed: usize,
    range: (u64, u64),
    label: String,
}

fn larger_than(bytes: u64) -> String {
    tf!("de plus de {}", "over {}", format_size(bytes))
}

fn smaller_than(bytes: u64) -> String {
    tf!("de moins de {}", "under {}", format_size(bytes))
}

fn size_between(low: u64, high: u64) -> String {
    tf!("entre {} et {}", "between {} and {}", format_size(low), format_size(high))
}

fn number_and_unit(w: &[&str], i: usize) -> Option<(u64, usize)> {
    let a = w.get(i).copied().unwrap_or("");
    if let Some(bytes) = parse_size_token(a, true) {
        return Some((bytes, 1));
    }
    let n = parse_number(a)?;
    let factor = unit_factor(w.get(i + 1).copied().unwrap_or(""))?;
    Some((to_bytes(n, factor), 2))
}

fn try_size(w: &[&str], i: usize) -> Option<SizeHit> {
    let at = |k: usize| w.get(k).copied().unwrap_or("");
    let (a, b) = (at(i), at(i + 1));

    let prefix = match (a, b) {
        ("plus", "de" | "que") | ("more" | "larger" | "bigger" | "greater", "than") | ("over", _) | ("superieur", _) => {
            let skip = if a == "over" { 1 } else { 2 };
            let (v, n) = number_and_unit(w, i + skip)?;
            return Some(SizeHit {
                consumed: skip + n,
                range: (v, u64::MAX),
                label: larger_than(v),
            });
        }
        ("moins", "de" | "que") | ("less" | "smaller", "than") | ("under", _) | ("inferieur", _) => {
            let skip = if a == "under" { 1 } else { 2 };
            let (v, n) = number_and_unit(w, i + skip)?;
            return Some(SizeHit {
                consumed: skip + n,
                range: (0, v),
                label: smaller_than(v),
            });
        }
        _ => a,
    };

    if prefix == "entre" || prefix == "between" {
        let first = at(i + 1);
        let sep = at(i + 2);
        if matches!(sep, "et" | "and") {
            let low = parse_number(first)?;
            let (high, n) = number_and_unit(w, i + 3)?;
            let unit_bytes = {
                let last = at(i + 3 + n - 1);
                let split = last.find(|c: char| c.is_alphabetic()).unwrap_or(0);
                unit_factor(&last[split..]).unwrap_or(1)
            };
            let lo = to_bytes(low, unit_bytes);
            return Some(SizeHit {
                consumed: 3 + n,
                range: (lo, high),
                label: size_between(lo, high),
            });
        }
    }

    if let Some(rest) = a.strip_prefix(['>', '<']) {
        let greater = a.starts_with('>');
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        let (v, used) = if rest.is_empty() {
            let (v, n) = number_and_unit(w, i + 1)?;
            (v, 1 + n)
        } else {
            (parse_size_token(rest, true)?, 1)
        };
        return Some(if greater {
            SizeHit { consumed: used, range: (v, u64::MAX), label: larger_than(v) }
        } else {
            SizeHit { consumed: used, range: (0, v), label: smaller_than(v) }
        });
    }
    None
}

/// Un ordre, tel qu'il se lit à la fin de la reformulation.
fn order_label(key: SortKey) -> &'static str {
    match key {
        SortKey::DateDesc => t!("du plus récent au plus ancien", "newest first"),
        SortKey::DateAsc => t!("du plus ancien au plus récent", "oldest first"),
        SortKey::SizeDesc => t!("du plus gros au plus petit", "largest first"),
        SortKey::SizeAsc => t!("du plus petit au plus gros", "smallest first"),
        SortKey::NameAsc => t!("par nom", "by name"),
        SortKey::Relevance => t!("par pertinence", "by relevance"),
    }
}

fn try_sort(w: &[&str], i: usize) -> Option<(usize, SortKey)> {
    let at = |k: usize| w.get(k).copied().unwrap_or("");
    let (a, b) = (at(i), at(i + 1));
    let key = |word: &str| -> Option<SortKey> {
        Some(match word {
            "gros" | "grosse" | "grosses" | "lourd" | "lourds" | "lourde" | "lourdes" | "volumineux" | "volumineuse"
            | "volumineuses" => SortKey::SizeDesc,
            "petit" | "petits" | "petite" | "petites" | "legers" | "legeres" => SortKey::SizeAsc,
            "recent" | "recents" | "recente" | "recentes" | "nouveau" | "nouveaux" | "nouvelle" | "nouvelles" => {
                SortKey::DateDesc
            }
            "ancien" | "anciens" | "ancienne" | "anciennes" | "vieux" | "vieille" | "vieilles" => SortKey::DateAsc,
            _ => return None,
        })
    };
    if a == "plus" {
        if let Some(k) = key(b) {
            return Some((2, k));
        }
    }
    Some(match a {
        "most" if b == "recent" => (2, SortKey::DateDesc),
        "biggest" | "largest" => (1, SortKey::SizeDesc),
        "smallest" => (1, SortKey::SizeAsc),
        "newest" | "latest" => (1, SortKey::DateDesc),
        "oldest" => (1, SortKey::DateAsc),
        _ => return None,
    })
}

const BIG_FILE: u64 = 100 * 1024 * 1024;

fn sort_from_prop(value: &str) -> Option<SortKey> {
    Some(match fold(value).as_str() {
        "date" | "recent" | "recents" | "newest" => SortKey::DateDesc,
        "ancien" | "anciens" | "oldest" => SortKey::DateAsc,
        "taille" | "size" | "gros" | "biggest" => SortKey::SizeDesc,
        "petit" | "petits" | "smallest" => SortKey::SizeAsc,
        "nom" | "name" => SortKey::NameAsc,
        "pertinence" | "relevance" => SortKey::Relevance,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Assemblage
// ---------------------------------------------------------------------------

/// Morceaux de reformulation, classés par rôle pour former une phrase naturelle.
#[derive(Default)]
struct Notes {
    subject: Vec<(String, ReadingAction)>,
    date: Vec<(String, ReadingAction)>,
    size: Vec<(String, ReadingAction)>,
    place: Vec<(String, ReadingAction)>,
    content: Vec<(String, ReadingAction)>,
    excluded: Vec<(String, ReadingAction)>,
    sort: Vec<(String, ReadingAction)>,
    interpreted: bool,
}

/// Chemin complet écrit tel quel : `D:`, `C:\Users`, ou `/home` sous Linux.
fn drive_path(word: &str) -> Option<String> {
    let b = word.as_bytes();
    if cfg!(not(windows)) && b.len() >= 2 && b[0] == b'/' && b[1] != b'/' {
        return Some(word.replace('/', "\\"));
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() == 2 {
            return Some(format!("{word}\\"));
        }
        if b[2] == b'\\' || b[2] == b'/' {
            return Some(word.replace('/', "\\"));
        }
    }
    None
}

fn glob_to_regex(pattern: &str) -> Option<Regex> {
    let mut re = String::from("(?s)^");
    let mut buf = [0u8; 4];
    for c in pattern.chars() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            _ => re.push_str(&regex::escape(c.encode_utf8(&mut buf))),
        }
    }
    re.push('$');
    RegexBuilder::new(&re).size_limit(REGEX_SIZE_LIMIT).build().ok()
}

/// Analyse une requête. Ne panique jamais : une expression invalide est signalée dans `error`.
pub fn parse(raw: &str, ctx: &ParseContext) -> Query {
    let mut end = raw.len().min(MAX_QUERY_BYTES);
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    let raw = &raw[..end];
    let mut q = Query { raw: raw.to_owned(), ..Query::default() };
    let toks = lex(raw);
    let clock = Clock::new(ctx.now);
    let mut notes = Notes::default();

    // Les mots exploitables par les expressions naturelles ; une entrée vide bloque l'expression.
    let words: Vec<&str> = toks
        .iter()
        .map(|t| if t.quoted || t.negated || t.prop.is_some() || ctx.strict { "" } else { t.folded.as_str() })
        .collect();
    let mut stops: Vec<usize> = Vec::new();
    let mut type_term: Option<usize> = None;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        if t.negated {
            q.excludes.push(t.folded.clone());
            notes.excluded.push((quoted(&t.raw), ReadingAction::Remove(t.span.clone())));
            i += 1;
            continue;
        }
        if t.quoted {
            q.terms.push(Term { text: t.folded.clone(), alts: Vec::new(), literal: true, soft: None });
            i += 1;
            continue;
        }
        if let Some((name, value)) = &t.prop {
            apply_prop(&mut q, &mut notes, name, value, t.span.clone(), &clock, ctx);
            i += 1;
            continue;
        }

        let word = t.folded.as_str();

        // Chemins et lecteurs.
        if let Some(path) = drive_path(word) {
            let label = in_place(t.raw.trim_end_matches('\\'));
            notes.place.push((label, ReadingAction::Remove(t.span.clone())));
            q.in_paths.push(path);
            i += 1;
            continue;
        }

        // Jokers.
        if word.contains(['*', '?']) && word.trim_matches(['*', '?']).len() > 0 {
            if let Some(ext) = word.strip_prefix("*.") {
                if !ext.contains(['*', '?']) {
                    q.exts.push(ext.to_owned());
                    notes.subject.push((with_extension(ext), ReadingAction::Remove(t.span.clone())));
                    i += 1;
                    continue;
                }
            }
            if let Some(regex) = glob_to_regex(word) {
                q.patterns.push(NamePattern { regex, on_folded: true });
                notes.place.push((tf!("nommés {}", "named {}", quoted(&t.raw)), ReadingAction::Remove(t.span.clone())));
                notes.interpreted = true;
                i += 1;
                continue;
            }
        }

        // `.pdf`
        if let Some(ext) = word.strip_prefix('.') {
            if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
                q.exts.push(ext.to_owned());
                notes.subject.push((with_extension(ext), ReadingAction::Remove(t.span.clone())));
                i += 1;
                continue;
            }
        }

        if !ctx.strict {
            if let Some((n, key)) = try_sort(&words, i) {
                q.sort = Some(key);
                notes.sort.push((order_label(key).to_owned(), ReadingAction::Remove(span_of_toks(&toks, i, n))));
                notes.interpreted = true;
                if matches!(key, SortKey::SizeDesc | SortKey::SizeAsc) && !q.terms.is_empty() {
                    // Le tri suffit ; pas de filtre de taille implicite.
                }
                i += n;
                continue;
            }
            if let Some(hit) = try_date(&words, i, &clock) {
                let span = span_of_toks(&toks, i, hit.consumed);
                notes.interpreted = true;
                match hit.soft_forms {
                    Some(forms) => {
                        for tok in &toks[i..i + hit.consumed] {
                            let mut alts = Vec::new();
                            let mut text = tok.folded.clone();
                            if hit.consumed == 1 {
                                let mut f = forms.clone();
                                if !f.contains(&text) {
                                    text = f.remove(0);
                                }
                                alts = f.into_iter().filter(|x| *x != text).collect();
                            } else if tok.folded.bytes().all(|b| b.is_ascii_digit()) {
                                alts = forms.clone();
                            }
                            q.terms.push(Term {
                                text,
                                alts,
                                literal: false,
                                soft: Some(Soft::Date(hit.range.0, hit.range.1)),
                            });
                        }
                        notes.date.push((hit.label, ReadingAction::Literalize(span)));
                    }
                    None => {
                        q.date = Some(intersect_dates(q.date, hit.range));
                        notes.date.push((hit.label, ReadingAction::Literalize(span)));
                    }
                }
                i += hit.consumed;
                continue;
            }
            if let Some(hit) = try_size(&words, i) {
                q.size = Some(intersect_sizes(q.size, hit.range));
                notes.size.push((hit.label, ReadingAction::Remove(span_of_toks(&toks, i, hit.consumed))));
                notes.interpreted = true;
                i += hit.consumed;
                continue;
            }
            if let Some((n, path, label)) = try_location(&words, i, ctx) {
                q.in_paths.push(path);
                notes.place.push((label, ReadingAction::Remove(span_of_toks(&toks, i, n))));
                notes.interpreted = true;
                i += n;
                continue;
            }
            // « gros fichiers » : filtre et tri ; tout seul, `gros` reste un mot.
            if matches!(word, "gros" | "grosse" | "grosses" | "volumineux" | "volumineuse" | "volumineuses" | "lourd" | "lourds")
                && (toks.len() > 1)
            {
                q.size = Some(intersect_sizes(q.size, (BIG_FILE, u64::MAX)));
                q.sort.get_or_insert(SortKey::SizeDesc);
                notes.size.push((
                    larger_than(BIG_FILE),
                    ReadingAction::Literalize(t.span.clone()),
                ));
                notes.interpreted = true;
                i += 1;
                continue;
            }
            if matches!(word, "big" | "large" | "huge") && matches!(words.get(i + 1), Some(&("file" | "files"))) {
                q.size = Some(intersect_sizes(q.size, (BIG_FILE, u64::MAX)));
                q.sort.get_or_insert(SortKey::SizeDesc);
                notes.size.push((
                    larger_than(BIG_FILE),
                    ReadingAction::Remove(span_of_toks(&toks, i, 2)),
                ));
                notes.interpreted = true;
                i += 2;
                continue;
            }
            if matches!(word, "vide" | "vides" | "empty") && toks.len() > 1 {
                q.size = Some((0, 0));
                notes.size.push((empty_label(), ReadingAction::Literalize(t.span.clone())));
                notes.interpreted = true;
                i += 1;
                continue;
            }

            // « dernier téléchargement » : le plus récent d'abord. Tout seul, c'est peut-être un nom.
            if matches!(word, "dernier" | "derniers" | "derniere" | "dernieres" | "latest") && toks.len() > 1 {
                q.sort.get_or_insert(SortKey::DateDesc);
                notes.sort.push((
                    order_label(SortKey::DateDesc).to_owned(),
                    ReadingAction::Literalize(t.span.clone()),
                ));
                notes.interpreted = true;
                i += 1;
                continue;
            }

            if lexicon::is_stopword(word) || (lexicon::is_command_word(word) && i == 0 && toks.len() > 1) {
                stops.push(i);
                i += 1;
                continue;
            }

            if let Some((meaning, label)) = lexicon::meaning_of(word) {
                add_meaning_term(&mut q, &mut notes, &mut type_term, word, meaning, label, t.span.clone());
                i += 1;
                continue;
            }
            if lexicon::is_known_ext(word) && word.len() >= 2 && lexicon::kind_of_ext(word) != Kind::Other {
                let kind = lexicon::kind_of_ext(word);
                if !matches!(kind, Kind::System | Kind::Code | Kind::Text) {
                    q.terms.push(Term {
                        text: word.to_owned(),
                        alts: Vec::new(),
                        literal: false,
                        soft: Some(Soft::Exts(vec![word.to_owned()])),
                    });
                    notes
                        .subject
                        .push((with_extension(word), ReadingAction::Literalize(t.span.clone())));
                    notes.interpreted = true;
                    i += 1;
                    continue;
                }
            }
        }

        // Mot ordinaire, éventuellement `a|b`.
        let mut parts = word.split('|').filter(|p| !p.is_empty()).map(str::to_owned);
        if let Some(text) = parts.next() {
            q.terms.push(Term { text, alts: parts.collect(), literal: false, soft: None });
        }
        i += 1;
    }

    // Des mots outils seuls sont ce qu'on cherche : « le », « de ».
    if !stops.is_empty() && q.is_blank() {
        for &s in &stops {
            q.terms.push(Term { text: toks[s].folded.clone(), alts: Vec::new(), literal: false, soft: None });
        }
    }
    q.terms.truncate(MAX_TERMS);
    q.reading = build_reading(&q, notes);
    q
}

fn span_of_toks(toks: &[Tok], i: usize, n: usize) -> Range<usize> {
    let last = (i + n).min(toks.len()).saturating_sub(1);
    toks[i].span.start..toks[last].span.end
}

fn intersect_dates(cur: Option<(u32, u32)>, new: (u32, u32)) -> (u32, u32) {
    match cur {
        Some((a, b)) => (a.max(new.0), b.min(new.1)),
        None => new,
    }
}

fn intersect_sizes(cur: Option<(u64, u64)>, new: (u64, u64)) -> (u64, u64) {
    match cur {
        Some((a, b)) => (a.max(new.0), b.min(new.1)),
        None => new,
    }
}

#[allow(clippy::too_many_arguments)]
fn add_meaning_term(
    q: &mut Query,
    notes: &mut Notes,
    type_term: &mut Option<usize>,
    word: &str,
    meaning: Meaning,
    label: Both,
    span: Range<usize>,
) {
    let soft = match meaning {
        Meaning::Kinds(kinds) => Soft::Kinds(KindSet::of(kinds)),
        Meaning::Exts(exts) => Soft::Exts(exts.iter().map(|e| (*e).to_owned()).collect()),
        Meaning::Folder => Soft::Folder,
    };
    notes.subject.push((label.text().to_owned(), ReadingAction::Literalize(span)));
    notes.interpreted = true;
    // « photos et vidéos » : plusieurs familles s'additionnent au lieu de s'exclure.
    if let Some(idx) = *type_term {
        let existing = &mut q.terms[idx];
        existing.alts.push(word.to_owned());
        existing.soft = merge_soft(existing.soft.take(), soft);
        return;
    }
    *type_term = Some(q.terms.len());
    q.terms.push(Term { text: word.to_owned(), alts: Vec::new(), literal: false, soft: Some(soft) });
}

fn merge_soft(a: Option<Soft>, b: Soft) -> Option<Soft> {
    match (a, b) {
        (Some(Soft::Kinds(x)), Soft::Kinds(y)) => Some(Soft::Kinds(KindSet(x.0 | y.0))),
        (Some(Soft::Exts(mut x)), Soft::Exts(y)) => {
            x.extend(y);
            Some(Soft::Exts(x))
        }
        (Some(Soft::Kinds(x)), Soft::Exts(_)) => Some(Soft::Kinds(x)),
        (Some(Soft::Exts(x)), Soft::Kinds(_)) => Some(Soft::Exts(x)),
        (Some(other), _) => Some(other),
        (None, b) => Some(b),
    }
}

fn try_location(w: &[&str], i: usize, ctx: &ParseContext) -> Option<(usize, String, String)> {
    let at = |k: usize| w.get(k).copied().unwrap_or("");
    if !matches!(at(i), "dans" | "in" | "sur" | "on" | "depuis" | "from") {
        return None;
    }
    let mut k = i + 1;
    while matches!(at(k), "le" | "la" | "les" | "l" | "mon" | "ma" | "mes" | "the" | "my") {
        k += 1;
    }
    let mut explicit = false;
    if matches!(at(k), "dossier" | "repertoire" | "folder" | "directory") {
        explicit = true;
        k += 1;
    } else if matches!(at(k), "disque" | "lecteur" | "drive") {
        let d = at(k + 1).trim_end_matches([':', '\\']);
        if d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic() {
            return Some((k + 2 - i, format!("{d}:\\"), tf!("sur le lecteur {}:", "on drive {}:", d.to_uppercase())));
        }
        return None;
    }
    let target = at(k);
    if target.is_empty() {
        return None;
    }
    if let Some(p) = drive_path(target) {
        return Some((k + 1 - i, p, in_place(&target.to_uppercase())));
    }
    for folder in &ctx.known_folders {
        if folder.names.contains(&target) {
            return Some((k + 1 - i, folder.path.clone(), in_place(folder.label.text())));
        }
    }
    if explicit {
        return Some((k + 1 - i, target.to_owned(), tf!("dans le dossier {}", "in the {} folder", quoted(target))));
    }
    None
}

fn apply_prop(
    q: &mut Query,
    notes: &mut Notes,
    name: &str,
    value: &str,
    span: Range<usize>,
    clock: &Clock,
    ctx: &ParseContext,
) {
    let remove = ReadingAction::Remove(span);
    match name {
        "ext" | "extension" => {
            for e in fold(value).split([',', ';', '|']) {
                let e = e.trim().trim_start_matches(['*', '.']);
                if !e.is_empty() {
                    q.exts.push(e.to_owned());
                    notes.subject.push((with_extension(e), remove.clone()));
                }
            }
        }
        "type" | "kind" | "genre" => {
            let folded = fold(value);
            match lexicon::meaning_of(&folded) {
                Some((Meaning::Kinds(k), label)) => {
                    q.kinds = KindSet(q.kinds.0 | KindSet::of(k).0);
                    notes.subject.push((label.text().to_owned(), remove));
                }
                Some((Meaning::Exts(e), label)) => {
                    q.exts.extend(e.iter().map(|x| (*x).to_owned()));
                    notes.subject.push((label.text().to_owned(), remove));
                }
                Some((Meaning::Folder, label)) => {
                    q.target = Target::Folders;
                    notes.subject.push((label.text().to_owned(), remove));
                }
                None => q.error = Some(tf!(
                    "Type inconnu : {value}. Essayez image, vidéo, audio, document, archive ou code.",
                    "Unknown type: {value}. Try image, video, audio, document, archive or code."
                )),
            }
        }
        "size" | "taille" | "poids" => match parse_size_expr(value) {
            Some(range) => {
                q.size = Some(intersect_sizes(q.size, range));
                let label = match range {
                    (0, 0) => empty_label(),
                    (a, u64::MAX) => larger_than(a),
                    (0, b) => smaller_than(b),
                    (a, b) => size_between(a, b),
                };
                notes.size.push((label, remove));
            }
            None => q.error = Some(tf!(
                "Taille illisible : {value}. Exemples : >10mo, <1go, 5mo..20mo.",
                "Unreadable size: {value}. Examples: >10mb, <1gb, 5mb..20mb."
            )),
        },
        "date" | "modif" | "modifie" | "modified" => match parse_date_expr(value, clock) {
            Some((range, label)) => {
                q.date = Some(intersect_dates(q.date, range));
                notes.date.push((label, remove));
            }
            None => q.error = Some(tf!(
                "Date illisible : {value}. Exemples : hier, 2024, 2024-03, >2023-06-01, 7j.",
                "Unreadable date: {value}. Examples: yesterday, 2024, 2024-03, >2023-06-01, 7d."
            )),
        },
        "in" | "dans" | "dir" | "path" | "chemin" | "dossier" | "folder" => {
            let folded = fold(value).replace('/', "\\");
            if folded.is_empty() {
                return;
            }
            let known = ctx.known_folders.iter().find(|f| f.names.contains(&folded.as_str()));
            match known {
                Some(f) => {
                    q.in_paths.push(f.path.clone());
                    notes.place.push((in_place(f.label.text()), remove));
                }
                None => {
                    notes.place.push((in_place(&quoted(value)), remove));
                    q.in_paths.push(folded);
                }
            }
        }
        "re" | "regex" => {
            match RegexBuilder::new(value)
                .case_insensitive(true)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(REGEX_SIZE_LIMIT * 4)
                .build()
            {
                Ok(regex) => {
                    q.patterns.push(NamePattern { regex, on_folded: false });
                    let label = t!("selon votre expression régulière", "matching your regular expression");
                    notes.place.push((label.to_owned(), remove));
                }
                Err(_) => {
                    let text = t!("Expression régulière invalide ou trop complexe.", "This regular expression is invalid or too complex.");
                    q.error = Some(text.to_owned());
                }
            }
        }
        "content" | "contenu" | "texte" => {
            let folded = fold(value);
            if !folded.is_empty() {
                q.content.push(folded);
                notes.content.push((tf!("contenant {} dans leur texte", "with {} in their text", quoted(value)), remove));
            }
        }
        "is" | "est" => match fold(value).as_str() {
            "dossier" | "dir" | "folder" | "directory" => {
                q.target = Target::Folders;
                notes.subject.push((t!("des dossiers", "folders").to_owned(), remove));
            }
            "fichier" | "file" => {
                q.target = Target::Files;
                notes.subject.push((t!("des fichiers", "files").to_owned(), remove));
            }
            "cache" | "caches" | "hidden" => {
                q.include_hidden = true;
                notes.place.push((t!("y compris cachés", "including hidden ones").to_owned(), remove));
            }
            _ => q.error = Some(tf!(
                "Valeur inconnue : {value}. Essayez dossier, fichier ou caché.",
                "Unknown value: {value}. Try folder, file or hidden."
            )),
        },
        "sort" | "tri" | "order" => match sort_from_prop(value) {
            Some(key) => {
                q.sort = Some(key);
                notes.sort.push((order_label(key).to_owned(), remove));
            }
            None => q.error = Some(tf!(
                "Tri inconnu : {value}. Essayez date, taille, nom ou pertinence.",
                "Unknown order: {value}. Try date, size, name or relevance."
            )),
        },
        _ => {}
    }
}

/// Entre les guillemets de la langue.
pub fn quoted(text: &str) -> String {
    tf!("« {text} »", "“{text}”")
}

fn in_place(place: &str) -> String {
    tf!("dans {place}", "in {place}")
}

fn with_extension(ext: &str) -> String {
    tf!("des .{ext}", ".{ext} files")
}

fn empty_label() -> String {
    t!("vides", "that are empty").to_owned()
}

/// Compose la reformulation : « Des PDF de la semaine dernière dont le nom contient « edf » ».
fn build_reading(q: &Query, mut notes: Notes) -> Vec<ReadingPart> {
    let has_filter = !notes.subject.is_empty()
        || !notes.date.is_empty()
        || !notes.size.is_empty()
        || !notes.place.is_empty()
        || !notes.content.is_empty()
        || !notes.excluded.is_empty()
        || !notes.sort.is_empty();
    if !has_filter && !notes.interpreted {
        return Vec::new();
    }
    let mut parts: Vec<ReadingPart> = Vec::new();
    let mut push = |text: String, action: ReadingAction| parts.push(ReadingPart { text, action });

    if notes.subject.is_empty() {
        push(t!("Des fichiers", "Files").to_owned(), ReadingAction::None);
    } else {
        for (n, (text, action)) in notes.subject.drain(..).enumerate() {
            let text = if n == 0 { capitalize(&text) } else { text };
            if n > 0 {
                push(t!("ou", "or").to_owned(), ReadingAction::None);
            }
            push(text, action);
        }
    }
    for (text, action) in notes.date.drain(..) {
        push(text, action);
    }
    for (text, action) in notes.size.drain(..) {
        push(text, action);
    }
    for (text, action) in notes.place.drain(..) {
        push(text, action);
    }
    let names: Vec<String> = q
        .terms
        .iter()
        .filter(|t| t.soft.is_none())
        .map(|t| quoted(&t.text))
        .collect();
    if !names.is_empty() {
        let joined = names.join(t!(" et ", " and "));
        push(tf!("dont le nom contient {joined}", "whose name contains {joined}"), ReadingAction::None);
    }
    for (text, action) in notes.content.drain(..) {
        push(text, action);
    }
    for (n, (text, action)) in notes.excluded.drain(..).enumerate() {
        let text = if n == 0 { tf!("sans {text}", "without {text}") } else { text };
        push(text, action);
    }
    for (text, action) in notes.sort.drain(..) {
        push(text, action);
    }
    parts
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Met le passage entre guillemets, mot par mot, pour le prendre à la lettre.
pub fn literalize(raw: &str, span: &Range<usize>) -> String {
    let Some(piece) = raw.get(span.clone()) else {
        return raw.to_owned();
    };
    let quoted: Vec<String> = piece.split_whitespace().map(|w| format!("\"{w}\"")).collect();
    format!("{}{}{}", &raw[..span.start], quoted.join(" "), &raw[span.end..])
}

/// Retire le passage de la requête.
pub fn remove_span(raw: &str, span: &Range<usize>) -> String {
    let Some(before) = raw.get(..span.start) else {
        return raw.to_owned();
    };
    let Some(after) = raw.get(span.end..) else {
        return raw.to_owned();
    };
    format!("{} {}", before.trim_end(), after.trim_start()).trim().to_owned()
}

/// Passages de la requête qui valent exactement ce mot, hors guillemets.
fn word_spans(raw: &str, word: &str) -> Vec<Range<usize>> {
    let wanted = fold(word);
    lex(raw)
        .into_iter()
        .filter(|t| !t.quoted && !t.negated && raw.get(t.span.clone()).is_some_and(|s| fold(s) == wanted))
        .map(|t| t.span)
        .collect()
}

/// La requête contient-elle ce mot, tel quel et hors guillemets ?
pub fn has_word(raw: &str, word: &str) -> bool {
    !word_spans(raw, word).is_empty()
}

/// Retire ce mot partout où il figure seul, sans toucher aux passages entre guillemets.
pub fn without_word(raw: &str, word: &str) -> String {
    word_spans(raw, word).iter().rev().fold(raw.to_owned(), |q, span| remove_span(&q, span))
}

/// Remplace un mot, reconnu sans tenir compte des accents ni des majuscules.
pub fn replace_word(raw: &str, word: &str, by: &str) -> String {
    word_spans(raw, word).iter().rev().fold(raw.to_owned(), |mut q, span| {
        q.replace_range(span.clone(), by);
        q
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn words_are_edited_without_touching_quotes() {
        let q = "facture \"mon type:image à moi\" TYPE:Image 2024";
        assert!(has_word(q, "type:image"));
        assert_eq!(without_word(q, "type:image"), "facture \"mon type:image à moi\" 2024");
        assert!(!has_word("\"type:image\"", "type:image"));
        assert_eq!(without_word("type:image", "type:image"), "");
        assert_eq!(without_word("a  b", "type:image"), "a  b");
        // La correction s'applique au mot tapé, même accentué ou en majuscules.
        assert_eq!(replace_word("Raport été", "raport", "rapport"), "rapport été");
        assert_eq!(replace_word("Vacànces rapportées", "vacances", "vacance"), "vacance rapportées");
        assert_eq!(replace_word("raportage", "raport", "rapport"), "raportage");
        for odd in ["", " ", "\"", "«", "-", "type:", "é"] {
            let _ = (has_word(odd, "é"), without_word(odd, "é"), replace_word(odd, "é", "e"));
        }
    }

    fn ctx() -> ParseContext {
        ParseContext {
            // Un mercredi.
            now: datetime!(2026-11-04 15:30 +1),
            known_folders: vec![KnownFolder {
                names: &["documents", "docs"],
                label: Both("Documents", "Documents"),
                path: "c:\\users\\me\\documents".to_owned(),
            }],
            strict: false,
        }
    }

    fn q(s: &str) -> Query {
        parse(s, &ctx())
    }

    fn day(y: i32, m: u8, d: u8) -> u32 {
        Clock::new(ctx().now).at(Date::from_calendar_date(y, Month::try_from(m).unwrap(), d).unwrap())
    }

    fn sentence(q: &Query) -> String {
        q.reading.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    fn texts(q: &Query) -> Vec<&str> {
        q.terms.iter().map(|t| t.text.as_str()).collect()
    }

    #[test]
    fn plain_words_stay_plain() {
        let r = q("rapport budget");
        assert_eq!(texts(&r), ["rapport", "budget"]);
        assert!(r.reading.is_empty());
        assert!(r.terms.iter().all(|t| t.soft.is_none()));
    }

    #[test]
    fn accents_and_case_are_folded() {
        assert_eq!(texts(&q("RÉSUMÉ Été")), ["resume", "ete"]);
    }

    #[test]
    fn quotes_keep_phrases_literal() {
        let r = q("\"photos de vacances\" «hier soir»");
        assert_eq!(texts(&r), ["photos de vacances", "hier soir"]);
        assert!(r.terms.iter().all(|t| t.literal && t.soft.is_none()));
        assert!(r.date.is_none());
    }

    #[test]
    fn negation_excludes() {
        let r = q("rapport -brouillon -\"vieux truc\"");
        assert_eq!(texts(&r), ["rapport"]);
        assert_eq!(r.excludes, ["brouillon", "vieux truc"]);
    }

    #[test]
    fn explicit_properties_parse() {
        let r = q("ext:pdf,docx size:>10mo date:2024 in:compta -old sort:taille");
        assert_eq!(r.exts, ["pdf", "docx"]);
        assert_eq!(r.size, Some((10 * 1024 * 1024 + 1, u64::MAX)));
        let y = Clock::new(ctx().now).year(2024).unwrap();
        assert_eq!(r.date, Some(y));
        assert_eq!(r.in_paths, ["compta"]);
        assert_eq!(r.sort, Some(SortKey::SizeDesc));
        assert!(r.error.is_none());
    }

    #[test]
    fn quoted_property_values_keep_spaces() {
        let r = q("contenu:\"mot de passe\" dans:\"Mes Projets\"");
        assert_eq!(r.content, ["mot de passe"]);
        assert_eq!(r.in_paths, ["mes projets"]);
    }

    #[test]
    fn unknown_prefixes_stay_literal() {
        assert_eq!(texts(&q("note:2")), ["note:2"]);
    }

    #[test]
    fn bad_values_report_a_clear_error() {
        assert!(q("re:(unclosed").error.is_some());
        assert!(q("size:beaucoup").error.is_some());
        assert!(q("date:jamais").error.is_some());
        assert!(q("type:truc").error.is_some());
    }

    #[test]
    fn extension_shortcuts() {
        assert_eq!(q(".pdf").exts, ["pdf"]);
        assert_eq!(q("*.docx").exts, ["docx"]);
        assert!(q("rap*t?.doc").patterns[0].regex.is_match(b"rapport1.doc"));
        assert!(!q("rap*t?.doc").patterns[0].regex.is_match(b"rapport.doc"));
    }

    #[test]
    fn natural_french_dates() {
        assert_eq!(q("hier").date, Some((day(2026, 11, 3), day(2026, 11, 4))));
        assert_eq!(q("aujourd'hui").date, Some((day(2026, 11, 4), day(2026, 11, 5))));
        assert_eq!(q("d'hier").date, Some((day(2026, 11, 3), day(2026, 11, 4))));
        assert_eq!(q("avant-hier").date, Some((day(2026, 11, 2), day(2026, 11, 3))));
        assert_eq!(q("la semaine dernière").date, Some((day(2026, 10, 26), day(2026, 11, 2))));
        assert_eq!(q("le mois dernier").date, Some((day(2026, 10, 1), day(2026, 11, 1))));
        assert_eq!(q("l'an dernier").date, Some((day(2025, 1, 1), day(2026, 1, 1))));
        assert_eq!(q("il y a 3 jours").date, Some((day(2026, 11, 1), day(2026, 11, 2))));
        assert_eq!(q("les 7 derniers jours").date.unwrap().0, day(2026, 10, 28));
        assert_eq!(q("lundi dernier").date, Some((day(2026, 11, 2), day(2026, 11, 3))));
        assert_eq!(q("depuis lundi").date.unwrap().0, day(2026, 11, 2));
        assert_eq!(q("avant 2020").date, Some((0, day(2020, 1, 1))));
        assert_eq!(q("en mars").date, Some((day(2026, 3, 1), day(2026, 4, 1))));
        assert_eq!(q("en décembre").date, Some((day(2025, 12, 1), day(2026, 1, 1))));
    }

    #[test]
    fn natural_english_dates() {
        assert_eq!(q("yesterday").date, Some((day(2026, 11, 3), day(2026, 11, 4))));
        assert_eq!(q("last week").date, Some((day(2026, 10, 26), day(2026, 11, 2))));
        assert_eq!(q("last 7 days").date.unwrap().0, day(2026, 10, 28));
        for (english, french) in [("date:7d", "date:7j"), ("date:2w", "date:2sem"), ("date:1y", "date:1an")] {
            assert!(q(english).date.is_some());
            assert_eq!(q(english).date, q(french).date, "{english}");
        }
        assert_eq!(q("3 days ago").date, Some((day(2026, 11, 1), day(2026, 11, 2))));
        assert_eq!(q("last monday").date, q("lundi dernier").date);
        assert_eq!(q("this morning").date, q("aujourd'hui").date);
        assert_eq!(q("in march").date, q("en mars").date);
        assert_eq!(q("march 15 2024").terms[1].soft, q("15 mars 2024").terms[0].soft);
    }

    #[test]
    fn years_and_dated_forms_are_soft() {
        let r = q("facture 2023");
        assert_eq!(texts(&r), ["facture", "2023"]);
        assert!(r.date.is_none());
        assert_eq!(r.terms[1].soft, Some(Soft::Date(day(2023, 1, 1), day(2024, 1, 1))));

        let r = q("mars 2024");
        assert_eq!(texts(&r), ["mars", "2024"]);
        for term in &r.terms {
            assert_eq!(term.soft, Some(Soft::Date(day(2024, 3, 1), day(2024, 4, 1))));
        }

        let r = q("15/03/2024");
        assert_eq!(r.terms[0].text, "2024-03-15");
        assert!(r.terms[0].alts.contains(&"20240315".to_owned()));
    }

    #[test]
    fn natural_sizes() {
        assert_eq!(q("plus de 1 go").size, Some((1 << 30, u64::MAX)));
        assert_eq!(q("plus de 1,5go").size, Some((1_610_612_736, u64::MAX)));
        assert_eq!(q("moins de 10 Mo").size, Some((0, 10 << 20)));
        assert_eq!(q(">500ko").size, Some((500 << 10, u64::MAX)));
        assert_eq!(q("< 2 mo").size, Some((0, 2 << 20)));
        assert_eq!(q("entre 1 et 5 mo").size, Some((1 << 20, 5 << 20)));
        assert_eq!(q("more than 2 gb").size, Some((2 << 30, u64::MAX)));
        assert_eq!(q("bigger than 2 gb").size, Some((2 << 30, u64::MAX)));
        assert_eq!(q("smaller than 10 mb").size, Some((0, 10 << 20)));
    }

    #[test]
    fn big_files_filter_and_sort() {
        let r = q("gros fichiers");
        assert_eq!(r.size, Some((BIG_FILE, u64::MAX)));
        assert_eq!(r.sort, Some(SortKey::SizeDesc));
        assert!(r.terms.is_empty());
        // Tout seul, c'est peut-être un nom.
        assert_eq!(texts(&q("gros")), ["gros"]);
    }

    #[test]
    fn natural_sorts() {
        assert_eq!(q("les plus gros").sort, Some(SortKey::SizeDesc));
        assert_eq!(q("pdf les plus récents").sort, Some(SortKey::DateDesc));
        assert_eq!(q("oldest").sort, Some(SortKey::DateAsc));
        assert_eq!(q("most recent pdf").sort, Some(SortKey::DateDesc));
    }

    #[test]
    fn type_words_mean_both_family_and_word() {
        let r = q("photos vacances");
        assert_eq!(texts(&r), ["photos", "vacances"]);
        assert!(matches!(r.terms[0].soft, Some(Soft::Kinds(k)) if k.contains(Kind::Image as u8)));
        assert!(r.terms[1].soft.is_none());
    }

    #[test]
    fn several_families_add_up() {
        let r = q("photos et vidéos");
        assert_eq!(r.terms.len(), 1);
        let Some(Soft::Kinds(k)) = r.terms[0].soft else { panic!() };
        assert!(k.contains(Kind::Image as u8) && k.contains(Kind::Video as u8));
    }

    #[test]
    fn bare_extensions_are_soft() {
        let r = q("vacances mp4");
        assert_eq!(r.terms[1].soft, Some(Soft::Exts(vec!["mp4".to_owned()])));
    }

    #[test]
    fn stopwords_go_away_unless_alone() {
        assert_eq!(texts(&q("le rapport de la mairie")), ["rapport", "mairie"]);
        assert_eq!(texts(&q("le")), ["le"]);
        assert_eq!(texts(&q("cherche mes fichiers budget")), ["budget"]);
    }

    #[test]
    fn command_words_only_vanish_at_the_start() {
        assert_eq!(texts(&q("gui search")), ["gui", "search"]);
        assert_eq!(texts(&q("search report")), ["report"]);
        assert_eq!(texts(&q("search")), ["search"]);
    }

    #[test]
    fn latest_sorts_by_date_without_filtering() {
        let r = q("dernier téléchargement");
        assert_eq!(r.sort, Some(SortKey::DateDesc));
        assert_eq!(texts(&r), ["telechargement"]);
        assert_eq!(texts(&q("dernier")), ["dernier"]);
    }

    #[test]
    fn locations_resolve_known_folders_and_drives() {
        assert_eq!(q("rapport dans documents").in_paths, ["c:\\users\\me\\documents"]);
        assert_eq!(q("rapport dans le dossier compta").in_paths, ["compta"]);
        assert_eq!(q("D:").in_paths, ["d:\\"]);
        let linux: &[&str] = if cfg!(windows) { &[] } else { &["\\home\\me"] };
        assert_eq!(q("/home/me").in_paths, linux);
        assert_eq!(q("C:\\Users\\me").in_paths, ["c:\\users\\me"]);
        assert_eq!(q("sur le lecteur d").in_paths, ["d:\\"]);
        // « dans » suivi d'un mot quelconque n'est pas un lieu.
        assert_eq!(texts(&q("dans vacances")), ["vacances"]);
    }

    #[test]
    fn strict_mode_takes_words_literally() {
        let mut c = ctx();
        c.strict = true;
        let r = parse("photos de hier", &c);
        assert_eq!(texts(&r), ["photos", "de", "hier"]);
        assert!(r.date.is_none());
        assert!(r.terms.iter().all(|t| t.soft.is_none()));
        // La syntaxe explicite reste valable.
        assert_eq!(parse("ext:pdf", &c).exts, ["pdf"]);
    }

    #[test]
    fn reading_sounds_like_a_sentence() {
        assert_eq!(
            sentence(&q("pdf edf de la semaine dernière de plus de 1 mo")),
            "Des PDF de la semaine dernière de plus de 1 Mo dont le nom contient « edf »"
        );
        assert_eq!(sentence(&q("gros fichiers")), "Des fichiers de plus de 100 Mo");
        assert_eq!(sentence(&q("hier -brouillon")), "Des fichiers d'hier sans « Brouillon »".replace("Brouillon", "brouillon"));
    }

    #[test]
    fn reading_sounds_like_an_english_sentence_too() {
        lang::within(lang::Lang::English, || {
            for (typed, understood) in [
                ("pdf from last week", "PDFs from last week"),
                ("photos from 2023 over 5 mb", "Images from 2023 over 5 MB"),
                ("big files", "Files over 100 MB"),
                ("report in documents", "Files in Documents whose name contains “report”"),
                ("most recent videos", "Videos newest first"),
                ("invoice acme -draft", "Files whose name contains “invoice” and “acme” without “draft”"),
                ("ext:pdf,docx size:1mb..5mb sort:size", ".pdf files or .docx files between 1 MB and 5 MB largest first"),
                ("in:projects type:folder", "Folders in “projects”"),
                ("size:empty is:hidden", "Files that are empty including hidden ones"),
                ("march 15 2024", "Files from March 15, 2024"),
                ("date:7d", "Files from the last 7 days"),
                ("since monday", "Files since Monday"),
                ("last friday", "Files from last Friday"),
                ("3 days ago", "Files from 3 days ago"),
                ("content:budget", "Files with “budget” in their text"),
            ] {
                assert_eq!(sentence(&q(typed)), understood, "{typed}");
            }
            assert!(q("size:huge").error.is_some_and(|e| e.starts_with("Unreadable size: huge")));
        });
    }

    #[test]
    fn french_labels_agree_with_what_they_count() {
        for (typed, understood) in [
            ("date:1sem", "Des fichiers des 7 derniers jours"),
            ("date:3sem", "Des fichiers des 3 dernières semaines"),
            ("les 2 derniers ans", "Des fichiers des 2 dernières années"),
            ("en avril 2024", "Des fichiers d'avril 2024"),
            ("since monday", "Des fichiers depuis lundi"),
        ] {
            assert_eq!(sentence(&q(typed)), understood, "{typed}");
        }
    }

    #[test]
    fn reading_actions_undo_the_interpretation() {
        let raw = "pdf hier";
        let r = q(raw);
        let date = r.reading.iter().find(|p| p.text == "d'hier").unwrap();
        let ReadingAction::Literalize(span) = &date.action else { panic!() };
        let fixed = literalize(raw, span);
        assert_eq!(fixed, "pdf \"hier\"");
        let again = q(&fixed);
        assert!(again.date.is_none());
        assert_eq!(texts(&again), ["pdf", "hier"]);

        let raw = "rapport ext:pdf";
        let r = q(raw);
        let ext = r.reading.iter().find(|p| p.text.contains(".pdf")).unwrap();
        let ReadingAction::Remove(span) = &ext.action else { panic!() };
        assert_eq!(remove_span(raw, span), "rapport");
    }

    #[test]
    fn hostile_input_never_panics() {
        for s in [
            "", " ", "\"", "«", "-", "--", "- -", ":", "ext:", "size:", "date:", "re:", "\"\"", "'", "d'", "''",
            "il y a", "il y a x jours", "plus de", "entre", "entre 1 et", "entre 1 et 2", ">", "<", ">=", "..",
            "date:..", "size:..", "*", "?", "*?*", "**.*", "\\", "C:", "1:", "é:", "日本語:値", "\u{202E}",
            "99999999999999999999 go", "plus de 99999999999999999999999 to", "date:9999-99-99", "32/13/2024",
            "2024-13-45", "0/0/0000", "dans", "dans le", "dans le dossier", "sur le lecteur", "sur le lecteur ééé",
        ] {
            let _ = q(s);
        }
        let long = "é".repeat(5000);
        assert!(q(&long).raw.len() <= MAX_QUERY_BYTES);
        let many = "mot ".repeat(200);
        assert!(q(&many).terms.len() <= MAX_TERMS);
    }

    #[test]
    fn sizes_follow_the_language() {
        lang::within(lang::Lang::English, || {
            assert_eq!([format_size(0), format_size(1536 * 1024), format_size(3 << 30)], ["0 B", "1.5 MB", "3 GB"]);
        });
        assert_eq!(format_size(0), "0 o");
        assert_eq!(format_size(1024), "1 Ko");
        assert_eq!(format_size(1536 * 1024), "1,5 Mo");
        assert_eq!(format_size(150 * 1024 * 1024), "150 Mo");
    }
}
