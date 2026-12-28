//! Recherche dans le texte des fichiers. Lecture bornée en taille et en mémoire ;
//! les fichiers distants ne sont jamais ouverts, pour ne déclencher aucun téléchargement.
//! Les PDF passent par un processus isolé : un fichier piégé ne peut ni faire tomber
//! l'application, ni saturer la mémoire.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use memchr::memmem::Finder;
use parking_lot::{Condvar, Mutex};
use quick_xml::events::Event;

use super::lexicon::{Kind, kind_of_ext};
use super::text::{fold_into, original_offset};
use crate::platform::{self, CLOUD_ONLY_ATTRS};

const MAX_TEXT_BYTES: u64 = 64 << 20;
const MAX_DOCUMENT_BYTES: u64 = 256 << 20;
const MAX_ZIP_ENTRIES: usize = 20_000;
const MAX_ZIP_DIRECTORY: u32 = 16 << 20;
/// Plafond après décompression : protège des bombes ZIP.
const MAX_INFLATED: u64 = 96 << 20;
const MAX_PDF_TEXT: usize = 32 << 20;
const PDF_TIMEOUT: Duration = Duration::from_secs(25);
const PDF_MEMORY: usize = 1 << 30;
const MAX_PDF_WORKERS: usize = 4;
const SNIPPET_CHARS: usize = 110;
const SNIFF_BYTES: u64 = 8192;

/// Raison pour laquelle un fichier n'a pas été lu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Cloud,
    TooBig,
    Binary,
    Unreadable,
    NoText,
}

#[derive(Default)]
pub struct ContentStats {
    pub total: AtomicU64,
    pub scanned: AtomicU64,
    pub matched: AtomicU64,
    pub cloud: AtomicU64,
    pub too_big: AtomicU64,
    pub unreadable: AtomicU64,
    pub done: AtomicBool,
}

impl ContentStats {
    pub fn note_skip(&self, skip: Skip) {
        match skip {
            Skip::Cloud => self.cloud.fetch_add(1, Ordering::Relaxed),
            Skip::TooBig => self.too_big.fetch_add(1, Ordering::Relaxed),
            Skip::Unreadable => self.unreadable.fetch_add(1, Ordering::Relaxed),
            Skip::Binary | Skip::NoText => 0,
        };
    }
}

/// Extrait trouvé dans un fichier.
#[derive(Clone, Debug, PartialEq)]
pub struct Snippet {
    pub line: u32,
    pub text: String,
}

/// Ouvre en lecture seule, sans bloquer les autres programmes ni rappeler un fichier distant.
fn open_shared(path: &Path) -> Result<(File, u64), Skip> {
    let (file, attrs) = platform::open_for_reading(path).map_err(|_| Skip::Unreadable)?;
    let meta = file.metadata().map_err(|_| Skip::Unreadable)?;
    if !meta.is_file() {
        return Err(Skip::Unreadable);
    }
    // L'index peut dater : on revérifie au moment de lire.
    if attrs & CLOUD_ONLY_ATTRS != 0 {
        return Err(Skip::Cloud);
    }
    Ok((file, meta.len()))
}

/// Peut-on chercher du texte dans ce type de fichier ?
pub fn is_searchable_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Text | Kind::Code | Kind::Document | Kind::Spreadsheet | Kind::Presentation | Kind::Pdf | Kind::Other
    )
}

/// Décode un texte : BOM, puis UTF-8, puis Windows-1252. `None` s'il s'agit de binaire.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(String::from_utf8_lossy(rest).into_owned());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some(encoding_rs::UTF_16LE.decode_without_bom_handling(rest).0.into_owned());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some(encoding_rs::UTF_16BE.decode_without_bom_handling(rest).0.into_owned());
    }
    let probe = &bytes[..bytes.len().min(8192)];
    let zeros = probe.iter().filter(|&&b| b == 0).count();
    if zeros > 0 {
        // Un quart de zéros aux positions impaires : de l'UTF-16 sans BOM.
        let odd = probe.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
        if probe.len() >= 4 && odd * 2 >= probe.len() / 2 && odd == zeros {
            return Some(encoding_rs::UTF_16LE.decode_without_bom_handling(bytes).0.into_owned());
        }
        return None;
    }
    let controls = probe.iter().filter(|&&b| b < 8 || (14..27).contains(&b)).count();
    if controls * 20 > probe.len() {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Some(s.to_owned()),
        // Un caractère coupé par la fin de la lecture n'invalide pas tout le fichier.
        Err(e) if e.error_len().is_none() => Some(String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()),
        Err(_) => Some(encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned()),
    }
}

fn zip_parts(ext: &str) -> Option<(fn(&str) -> bool, &'static str)> {
    Some(match ext {
        "docx" | "docm" | "dotx" | "dotm" => (
            |n| n == "word/document.xml" || (n.starts_with("word/") && (n.contains("header") || n.contains("footer") || n.ends_with("footnotes.xml"))),
            "p",
        ),
        "xlsx" | "xlsm" | "xltx" | "xltm" => (
            |n| n == "xl/sharedStrings.xml" || (n.starts_with("xl/worksheets/") && n.ends_with(".xml")),
            "si",
        ),
        "pptx" | "pptm" | "potx" | "ppsx" => (
            |n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"),
            "p",
        ),
        "odt" | "ods" | "odp" | "ott" | "ots" | "otp" => (|n| n == "content.xml", "p"),
        "epub" => (|n| n.ends_with(".xhtml") || n.ends_with(".html") || n.ends_with(".htm"), "p"),
        _ => return None,
    })
}

/// Contrôle le répertoire de l'archive avant de l'analyser : celui d'une archive piégée
/// occuperait beaucoup de mémoire une fois chargé. Tout ce qui permettrait au lecteur d'en
/// charger un autre que celui-ci est refusé : ZIP64, dont un document bureautique n'a pas
/// besoin, données après la fin, répertoire qui ne la touche pas.
///
/// Renvoie la place où il commence.
fn check_zip_directory(file: &mut File) -> Result<u64, Skip> {
    const EOCD_MIN: usize = 22;
    const TAIL: u64 = EOCD_MIN as u64 + u16::MAX as u64;
    const ZIP64_LOCATOR: usize = 20;
    let inner = |file: &mut File| -> io::Result<Option<(u16, u32, u64)>> {
        let len = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
        let mut tail = Vec::new();
        file.by_ref().take(TAIL).read_to_end(&mut tail)?;
        file.seek(SeekFrom::Start(0))?;
        let Some(pos) = memchr::memmem::rfind(&tail, b"PK\x05\x06") else { return Ok(None) };
        let Some(eocd) = tail.get(pos..pos + EOCD_MIN) else { return Ok(None) };
        let short = |at: usize| u16::from_le_bytes([eocd[at], eocd[at + 1]]);
        let long = |at: usize| u32::from_le_bytes([eocd[at], eocd[at + 1], eocd[at + 2], eocd[at + 3]]);
        let (here, entries, size, offset, comment) = (short(8), short(10), long(12), long(16), short(20));
        let end = len.saturating_sub(TAIL) + pos as u64;
        let is_plain = here == entries
            && pos + EOCD_MIN + comment as usize == tail.len()
            && offset as u64 + size as u64 == end
            && !pos.checked_sub(ZIP64_LOCATOR).is_some_and(|at| tail[at..].starts_with(b"PK\x06\x07"));
        Ok(is_plain.then_some((entries, size, offset as u64)))
    };
    match inner(file) {
        Ok(Some((entries, size, start))) if entries as usize <= MAX_ZIP_ENTRIES && size <= MAX_ZIP_DIRECTORY => {
            // Aucune autre fin d'archive, ordinaire ou ZIP64, ne doit se cacher dans le répertoire.
            let mut directory = Vec::new();
            let read = file.seek(SeekFrom::Start(start)).and_then(|_| file.by_ref().take(size as u64).read_to_end(&mut directory));
            let hides_another = [b"PK\x05\x06", b"PK\x06\x06", b"PK\x06\x07"].iter().any(|s| memchr::memmem::find(&directory, *s).is_some());
            let back = file.seek(SeekFrom::Start(0));
            if read.is_ok() && back.is_ok() && !hides_another { Ok(start) } else { Err(Skip::Unreadable) }
        }
        _ => Err(Skip::Unreadable),
    }
}

/// Archive dont on ne voit d'abord que le répertoire contrôlé ; ce qui le précède se lit comme
/// des zéros. Sinon, un répertoire illisible ferait chercher au lecteur, plus haut dans le
/// fichier, un autre répertoire que personne n'a contrôlé.
struct DirectoryFirst<R> {
    inner: R,
    at: u64,
    start: u64,
    opened: Rc<Cell<bool>>,
}

impl<R: Read> Read for DirectoryFirst<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if !self.opened.get() {
            let hidden = self.start.saturating_sub(self.at).min(n as u64) as usize;
            buf[..hidden].fill(0);
        }
        self.at += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for DirectoryFirst<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = self.inner.seek(to)?;
        Ok(self.at)
    }
}

/// Texte d'un document bureautique (une archive ZIP de XML).
fn zip_text(mut file: File, ext: &str) -> Result<String, Skip> {
    let (wanted, paragraph) = zip_parts(ext).ok_or(Skip::NoText)?;
    let start = check_zip_directory(&mut file)?;
    let opened = Rc::new(Cell::new(false));
    let guarded = DirectoryFirst { inner: io::BufReader::new(file), at: 0, start, opened: opened.clone() };
    let mut archive = zip::ZipArchive::new(guarded).map_err(|_| Skip::Unreadable)?;
    opened.set(true);
    let names: Vec<String> = archive.file_names().filter(|n| wanted(n)).map(str::to_owned).collect();
    let mut text = String::new();
    let mut budget = MAX_INFLATED;
    let mut xml = Vec::new();
    for name in names {
        if budget == 0 {
            break;
        }
        let Ok(entry) = archive.by_name(&name) else { continue };
        xml.clear();
        let mut limited = entry.take(budget);
        let outcome = limited.read_to_end(&mut xml);
        // Même une partie illisible a coûté sa décompression : elle compte dans le budget.
        budget = budget.saturating_sub(xml.len() as u64);
        if outcome.is_ok() {
            xml_text(&xml, paragraph, &mut text);
        }
    }
    Ok(text)
}

/// Extrait les nœuds de texte d'un XML, avec un saut de ligne par paragraphe.
fn xml_text(xml: &[u8], paragraph: &str, out: &mut String) {
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(t)) => out.push_str(&t),
            Ok(Event::CData(t)) => out.push_str(&t),
            Ok(Event::GeneralRef(r)) => match &*r {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ => {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        out.push(c);
                    }
                }
            },
            Ok(Event::End(e)) => {
                if e.local_name().into_inner() == paragraph {
                    out.push('\n');
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        buf.clear();
    }
    out.push('\n');
}

/// Limite le nombre de processus PDF simultanés.
struct Gate {
    used: Mutex<usize>,
    freed: Condvar,
}

static PDF_GATE: Gate = Gate { used: Mutex::new(0), freed: Condvar::new() };

fn pdf_text(path: &Path, worker: &Path, cancel: &(dyn Fn() -> bool + Sync)) -> Result<String, Skip> {
    {
        let mut used = PDF_GATE.used.lock();
        while *used >= MAX_PDF_WORKERS {
            if cancel() {
                return Err(Skip::NoText);
            }
            PDF_GATE.freed.wait_for(&mut used, Duration::from_millis(50));
        }
        *used += 1;
    }
    let result = platform::run_isolated(
        worker,
        &["--extract-pdf".as_ref(), path.as_os_str()],
        PDF_TIMEOUT,
        PDF_MEMORY,
        MAX_PDF_TEXT,
        cancel,
    );
    {
        *PDF_GATE.used.lock() -= 1;
        PDF_GATE.freed.notify_one();
    }
    match result {
        Ok(bytes) if bytes.is_empty() => Err(Skip::NoText),
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(_) => Err(Skip::Unreadable),
    }
}

/// Point d'entrée du processus isolé : écrit le texte d'un PDF sur la sortie standard.
pub fn run_pdf_worker(path: &Path) -> i32 {
    use std::io::Write;
    std::panic::set_hook(Box::new(|_| {}));
    // Les mêmes contrôles qu'au premier passage : le fichier a pu être remplacé entre-temps.
    let mut bytes = Vec::new();
    let read = open_shared(path).ok().filter(|(_, len)| *len <= MAX_DOCUMENT_BYTES);
    if read.is_none_or(|(file, _)| file.take(MAX_DOCUMENT_BYTES).read_to_end(&mut bytes).is_err()) {
        return 2;
    }
    match pdf_extract::extract_text_from_mem(&bytes) {
        Ok(text) => {
            let mut out = io::stdout().lock();
            match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        Err(_) => 2,
    }
}

/// Lit le texte d'un fichier, quel que soit son format.
pub fn read_text(path: &Path, ext: &str, pdf_worker: Option<&Path>) -> Result<String, Skip> {
    read_text_cancellable(path, ext, pdf_worker, &|| false)
}

/// Comme `read_text` ; `cancel` interrompt aussitôt une extraction de PDF en cours,
/// pour que la recherche suivante n'ait pas à l'attendre.
pub fn read_text_cancellable(
    path: &Path,
    ext: &str,
    pdf_worker: Option<&Path>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<String, Skip> {
    let (file, len) = open_shared(path)?;
    if ext == "pdf" {
        if len > MAX_DOCUMENT_BYTES {
            return Err(Skip::TooBig);
        }
        let worker = pdf_worker.ok_or(Skip::NoText)?;
        drop(file);
        return pdf_text(path, worker, cancel);
    }
    if zip_parts(ext).is_some() {
        if len > MAX_DOCUMENT_BYTES {
            return Err(Skip::TooBig);
        }
        return catch_unwind(AssertUnwindSafe(|| zip_text(file, ext))).unwrap_or(Err(Skip::Unreadable));
    }
    let known_binary = !ext.is_empty() && !is_searchable_kind(kind_of_ext(ext));
    if known_binary || matches!(ext, "doc" | "xls" | "ppt" | "rtf" | "mobi" | "azw" | "azw3" | "djvu" | "pages" | "numbers" | "key" | "wps" | "wpd" | "xlsb") {
        return Err(Skip::Binary);
    }
    if len > MAX_TEXT_BYTES {
        return Err(Skip::TooBig);
    }
    // Regarder le début suffit à écarter un binaire, sans lire jusqu'à 64 Mo pour rien.
    let mut reader = file.take(MAX_TEXT_BYTES);
    let mut bytes = vec![0u8; len.min(SNIFF_BYTES) as usize];
    reader.read_exact(&mut bytes).map_err(|_| Skip::Unreadable)?;
    if decode_text(&bytes).is_none() {
        return Err(Skip::Binary);
    }
    reader.read_to_end(&mut bytes).map_err(|_| Skip::Unreadable)?;
    decode_text(&bytes).ok_or(Skip::Binary)
}

/// Ouvre un fichier pour l'aperçu, avec les mêmes garanties que la recherche.
pub fn open_for_preview(path: &Path) -> Result<File, Skip> {
    open_shared(path).map(|(file, _)| file)
}

/// Début du texte d'un fichier, pour l'aperçu.
pub fn preview_text(
    path: &Path,
    ext: &str,
    pdf_worker: Option<&Path>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<String, Skip> {
    const HEAD: u64 = 96 << 10;
    let is_plain = ext != "pdf" && zip_parts(ext).is_none();
    let mut text = if is_plain {
        let known_binary = !ext.is_empty() && !is_searchable_kind(kind_of_ext(ext));
        if known_binary {
            return Err(Skip::Binary);
        }
        let (file, _) = open_shared(path)?;
        let mut bytes = Vec::with_capacity(HEAD as usize);
        file.take(HEAD).read_to_end(&mut bytes).map_err(|_| Skip::Unreadable)?;
        decode_text(&bytes).ok_or(Skip::Binary)?
    } else {
        read_text_cancellable(path, ext, pdf_worker, cancel)?
    };
    if text.len() as u64 > HEAD {
        let mut end = HEAD as usize;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    Ok(text)
}

/// Mots à chercher dans un texte, tous obligatoires.
pub struct TextMatcher {
    finders: Vec<Finder<'static>>,
    needles: Vec<String>,
}

impl TextMatcher {
    pub fn new(terms: &[String]) -> TextMatcher {
        TextMatcher {
            finders: terms.iter().map(|t| Finder::new(t.as_bytes()).into_owned()).collect(),
            needles: terms.to_vec(),
        }
    }

    pub fn needles(&self) -> &[String] {
        &self.needles
    }

    /// Renvoie l'extrait de la première ligne utile si tous les mots sont présents.
    pub fn find(&self, text: &str) -> Option<Snippet> {
        if self.finders.is_empty() {
            return None;
        }
        let mut pending: u64 = if self.finders.len() >= 64 { u64::MAX } else { (1u64 << self.finders.len()) - 1 };
        let mut snippet: Option<Snippet> = None;
        let mut buf = String::new();
        for (n, line) in text.lines().enumerate() {
            buf.clear();
            fold_into(line, &mut buf);
            let mut seen_here = false;
            for (i, f) in self.finders.iter().enumerate().take(64) {
                if f.find(buf.as_bytes()).is_some() {
                    pending &= !(1u64 << i);
                    seen_here = true;
                }
            }
            if seen_here && snippet.is_none() {
                snippet = Some(Snippet { line: n as u32 + 1, text: self.excerpt(line, &buf) });
            }
            if pending == 0 {
                return snippet;
            }
        }
        None
    }

    /// Une ligne courte, centrée sur le premier mot trouvé.
    fn excerpt(&self, line: &str, folded: &str) -> String {
        let mut at = 0;
        for f in &self.finders {
            if let Some(pos) = f.find(folded.as_bytes()) {
                at = original_offset(line, pos);
                break;
            }
        }
        let start_chars = line[..at].chars().count().saturating_sub(SNIPPET_CHARS / 3);
        let body: String = line.chars().skip(start_chars).take(SNIPPET_CHARS).collect();
        let clean: String = body.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let clean = clean.trim();
        let prefix = if start_chars > 0 { "…" } else { "" };
        let suffix = if line.chars().count() > start_chars + SNIPPET_CHARS { "…" } else { "" };
        format!("{prefix}{clean}{suffix}")
    }
}

/// Ce que l'on sait d'un fichier avant de l'ouvrir.
pub struct ContentJob {
    pub path: PathBuf,
    pub ext: String,
    pub remote: bool,
}

/// Lit un fichier et y cherche les mots, en ne laissant échapper aucune panique.
pub fn inspect(
    job: &ContentJob,
    matcher: &TextMatcher,
    stats: &ContentStats,
    pdf_worker: Option<&Path>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<Snippet> {
    if job.remote {
        stats.note_skip(Skip::Cloud);
        return None;
    }
    let found = catch_unwind(AssertUnwindSafe(|| {
        read_text_cancellable(&job.path, &job.ext, pdf_worker, cancel).map(|t| matcher.find(&t))
    }));
    stats.scanned.fetch_add(1, Ordering::Relaxed);
    match found {
        Ok(Ok(Some(snippet))) => {
            stats.matched.fetch_add(1, Ordering::Relaxed);
            Some(snippet)
        }
        Ok(Ok(None)) => None,
        Ok(Err(skip)) => {
            stats.note_skip(skip);
            None
        }
        Err(_) => {
            stats.note_skip(Skip::Unreadable);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("deep_search_content_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn matcher(words: &[&str]) -> TextMatcher {
        TextMatcher::new(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>())
    }

    fn make_zip(path: &Path, files: &[(&str, &str)]) {
        let mut z = zip::ZipWriter::new(File::create(path).unwrap());
        let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
        for (name, body) in files {
            z.start_file(*name, opts).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn decodes_common_encodings() {
        assert_eq!(decode_text("été".as_bytes()).unwrap(), "été");
        assert_eq!(decode_text(b"\xEF\xBB\xBFabc").unwrap(), "abc");
        assert_eq!(decode_text(b"\xFF\xFEa\0b\0").unwrap(), "ab");
        assert_eq!(decode_text(b"\xFE\xFF\0a\0b").unwrap(), "ab");
        assert_eq!(decode_text(b"caf\xE9 cr\xE8me").unwrap(), "café crème");
        assert_eq!(decode_text(b"a\0b\0c\0d\0").unwrap(), "abcd");
    }

    #[test]
    fn a_character_cut_by_the_end_of_a_read_keeps_the_encoding() {
        let cut = &"привет".as_bytes()[..11];
        assert_eq!(decode_text(cut).unwrap(), "приве");
    }

    #[test]
    fn previews_of_long_non_latin_files_stay_readable() {
        let d = temp_dir("apercu");
        let p = d.join("russe.txt");
        fs::write(&p, "привет ".repeat(40_000)).unwrap();
        let t = preview_text(&p, "txt", None, &|| false).unwrap();
        assert!(t.starts_with("привет привет"), "{}", &t[..40]);
        assert!(t.chars().all(|c| c == ' ' || ('а'..='я').contains(&c)));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn binary_data_is_recognised() {
        assert!(decode_text(&[0x4D, 0x5A, 0x90, 0, 3, 0, 0, 0, 4, 0, 0, 0, 0xFF, 0xFF, 0, 0]).is_none());
        let noise: Vec<u8> = (0..4000u32).map(|i| (i % 7) as u8 + 1).collect();
        assert!(decode_text(&noise).is_none());
    }

    #[test]
    fn matching_ignores_case_and_accents_and_reports_the_line() {
        let m = matcher(&["ete"]);
        let s = m.find("première ligne\nEn plein ÉTÉ il fait chaud\nfin").unwrap();
        assert_eq!(s.line, 2);
        assert!(s.text.contains("ÉTÉ"));
        assert!(m.find("rien à voir").is_none());
    }

    #[test]
    fn all_words_are_required_across_lines() {
        let m = matcher(&["budget", "2024"]);
        let s = m.find("Le budget\nest prêt\npour 2024").unwrap();
        assert_eq!(s.line, 1);
        assert!(m.find("Le budget seulement").is_none());
    }

    #[test]
    fn long_lines_give_a_short_excerpt_around_the_match() {
        let m = matcher(&["aiguille"]);
        let long = format!("{}aiguille{}", "é".repeat(5000), "z".repeat(5000));
        let s = m.find(&long).unwrap();
        assert!(s.text.chars().count() <= SNIPPET_CHARS + 2);
        assert!(s.text.contains("aiguille"));
        assert!(s.text.starts_with('…') && s.text.ends_with('…'));
    }

    #[test]
    fn reads_word_excel_powerpoint_and_opendocument() {
        let d = temp_dir("office");
        let docx = d.join("a.docx");
        make_zip(&docx, &[("word/document.xml", "<w:document><w:p><w:r><w:t>Contrat de bail &amp; annexes</w:t></w:r></w:p><w:p><w:t>Deuxième</w:t></w:p></w:document>")]);
        let t = read_text(&docx, "docx", None).unwrap();
        assert!(t.contains("Contrat de bail & annexes"), "{t}");
        assert!(t.contains("Deuxième"));

        let xlsx = d.join("a.xlsx");
        make_zip(&xlsx, &[("xl/sharedStrings.xml", "<sst><si><t>Facture EDF</t></si></sst>")]);
        assert!(read_text(&xlsx, "xlsx", None).unwrap().contains("Facture EDF"));

        let pptx = d.join("a.pptx");
        make_zip(&pptx, &[("ppt/slides/slide1.xml", "<p:sld><a:p><a:t>Bilan annuel</a:t></a:p></p:sld>")]);
        assert!(read_text(&pptx, "pptx", None).unwrap().contains("Bilan annuel"));

        let odt = d.join("a.odt");
        make_zip(&odt, &[("content.xml", "<office:text><text:p>Lettre</text:p></office:text>")]);
        assert!(read_text(&odt, "odt", None).unwrap().contains("Lettre"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn corrupt_documents_are_skipped_not_fatal() {
        let d = temp_dir("corrupt");
        let p = d.join("faux.docx");
        fs::write(&p, b"ceci n'est pas une archive zip").unwrap();
        assert_eq!(read_text(&p, "docx", None), Err(Skip::Unreadable));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn inflation_is_capped_against_zip_bombs() {
        let d = temp_dir("bomb");
        let p = d.join("bombe.docx");
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        z.start_file("word/document.xml", opts).unwrap();
        let block = vec![b'a'; 1 << 20];
        for _ in 0..200 {
            z.write_all(&block).unwrap();
        }
        z.finish().unwrap();
        // 200 Mo décompressés pour un fichier minuscule : la lecture s'arrête au plafond.
        assert!(fs::metadata(&p).unwrap().len() < 2 << 20);
        let t = read_text(&p, "docx", None).unwrap();
        assert!((t.len() as u64) <= MAX_INFLATED + 16);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn archives_announcing_too_many_entries_are_refused_before_parsing() {
        let d = temp_dir("entrees");
        let p = d.join("immense.docx");
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for i in 0..(MAX_ZIP_ENTRIES + 10) {
            z.start_file(format!("x{i}"), opts).unwrap();
        }
        z.finish().unwrap();
        assert_eq!(read_text(&p, "docx", None), Err(Skip::Unreadable));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_archive_with_two_possible_directories_is_refused() {
        let d = temp_dir("double");
        let p = d.join("double.docx");
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b"<w:p>bonjour</w:p>").unwrap();
        z.finish().unwrap();
        assert!(read_text(&p, "docx", None).unwrap().contains("bonjour"));
        let good = fs::read(&p).unwrap();
        let end = good.len() - 22;
        let refused = |bytes: Vec<u8>| {
            fs::write(&p, bytes).unwrap();
            assert_eq!(read_text(&p, "docx", None), Err(Skip::Unreadable));
        };
        // Une autre fin après la fin, un décalage inventé, un répertoire ZIP64 annoncé.
        refused([&good[..], b"reste"].concat());
        let mut moved = good.clone();
        moved[end + 16..end + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        refused(moved);
        let mut counted = good.clone();
        counted[end + 8] = 9;
        refused(counted);
        let mut wide = [&good[..end], b"PK\x06\x07", &[0; 16][..], &good[end..]].concat();
        let size = u32::from_le_bytes(good[end + 12..end + 16].try_into().unwrap()) + 20;
        wide[end + 20 + 12..end + 20 + 16].copy_from_slice(&size.to_le_bytes());
        refused(wide);
        // Une archive saine, puis une fin d'apparence correcte dont le répertoire est illisible :
        // le lecteur ne doit pas se rabattre sur la première.
        let mut fallback = good.clone();
        let start = fallback.len() as u32;
        fallback.extend_from_slice(b"PK\x01\x02illisible");
        let size = fallback.len() as u32 - start;
        let mut second = good[end..].to_vec();
        second[12..16].copy_from_slice(&size.to_le_bytes());
        second[16..20].copy_from_slice(&start.to_le_bytes());
        fallback.extend_from_slice(&second);
        refused(fallback);
        // Une autre fin, ordinaire puis ZIP64, cachée dans le répertoire annoncé.
        for hidden in [b"PK\x05\x06", b"PK\x06\x06", b"PK\x06\x07"] {
            let start = u32::from_le_bytes(good[end + 16..end + 20].try_into().unwrap()) as usize;
            let mut nested = [&good[..start], hidden, &[0; 60][..], &good[start..end]].concat();
            let size = (nested.len() - start) as u32;
            let mut last = good[end..].to_vec();
            last[12..16].copy_from_slice(&size.to_le_bytes());
            nested.extend_from_slice(&last);
            refused(nested);
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_giant_single_line_needs_no_position_table() {
        let m = matcher(&["aiguille"]);
        let line = format!("{}AIGUILLE{}", "é".repeat(4 << 20), "é".repeat(4 << 20));
        let s = m.find(&line).unwrap();
        assert!(s.text.contains("AIGUILLE"));
        assert!(s.text.chars().count() <= SNIPPET_CHARS + 2);
    }

    #[test]
    fn binary_formats_are_not_opened_as_text() {
        let d = temp_dir("binary");
        let p = d.join("a.exe");
        fs::write(&p, b"MZ texte").unwrap();
        assert_eq!(read_text(&p, "exe", None), Err(Skip::Binary));
        let v = d.join("b.mkv");
        fs::write(&v, b"x").unwrap();
        assert_eq!(read_text(&v, "mkv", None), Err(Skip::Binary));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unknown_binary_files_are_rejected_without_reading_everything() {
        let d = temp_dir("sniff");
        let p = d.join("donnees.xyz");
        let mut body = vec![0u8; 256];
        body.extend(std::iter::repeat_n(b'a', 1 << 20));
        fs::write(&p, &body).unwrap();
        assert_eq!(read_text(&p, "xyz", None), Err(Skip::Binary));
        let empty = d.join("vide.xyz");
        fs::write(&empty, b"").unwrap();
        assert_eq!(read_text(&empty, "xyz", None).unwrap(), "");
        let text = d.join("notes.xyz");
        fs::write(&text, "é".repeat(20_000)).unwrap();
        assert_eq!(read_text(&text, "xyz", None).unwrap().chars().count(), 20_000);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn remote_files_are_never_opened() {
        let stats = ContentStats::default();
        let job = ContentJob { path: PathBuf::from("G:\\Mon Drive\\a.txt"), ext: "txt".into(), remote: true };
        assert!(inspect(&job, &matcher(&["a"]), &stats, None, &|| false).is_none());
        assert_eq!(stats.cloud.load(Ordering::Relaxed), 1);
        assert_eq!(stats.scanned.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_locked_file_is_counted_not_fatal() {
        let stats = ContentStats::default();
        let job = ContentJob { path: PathBuf::from("C:\\pagefile.sys"), ext: "txt".into(), remote: false };
        assert!(inspect(&job, &matcher(&["a"]), &stats, None, &|| false).is_none());
        assert_eq!(stats.unreadable.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn files_being_written_can_still_be_read() {
        let d = temp_dir("shared");
        let p = d.join("en_cours.txt");
        let mut w = File::create(&p).unwrap();
        w.write_all(b"contenu visible").unwrap();
        w.flush().unwrap();
        assert!(read_text(&p, "txt", None).unwrap().contains("visible"));
        drop(w);
        fs::remove_dir_all(&d).unwrap();
    }
}
