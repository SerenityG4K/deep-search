//! Export des résultats. Écriture atomique ; en CSV, les cellules qui ressemblent à
//! une formule sont neutralisées, car un nom de fichier peut être choisi par un tiers.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use time::{OffsetDateTime, UtcOffset};

use super::lexicon::Kind;
use super::search::{Hit, Snapshot};
use super::text::display_safe;
use crate::platform::native_text;
use crate::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// Avec son séparateur : voir `platform::csv_separator`.
    Csv(char),
    Txt,
}

/// Empêche un tableur d'interpréter une cellule comme une formule.
fn neutralize(cell: &str) -> String {
    if cell.starts_with(['=', '+', '-', '@', '\t', '\r', '\'']) {
        format!("'{cell}")
    } else {
        cell.to_owned()
    }
}

fn csv_cell(cell: &str) -> String {
    let safe = neutralize(cell);
    if safe.contains(['"', ';', ',', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Date locale au format `2026-11-04 15:30`.
pub fn format_datetime(unix: u32, offset: UtcOffset) -> String {
    match OffsetDateTime::from_unix_timestamp(unix as i64) {
        Ok(d) if unix > 0 => {
            let d = d.to_offset(offset);
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                d.year(),
                d.month() as u8,
                d.day(),
                d.hour(),
                d.minute()
            )
        }
        _ => String::new(),
    }
}

/// Écrit la liste. Le fichier final n'apparaît qu'une fois complet.
pub fn write_results(path: &Path, format: ExportFormat, snap: &Snapshot, hits: &[Hit]) -> io::Result<()> {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let tmp = crate::platform::temp_sibling(path);
    let result = (|| -> io::Result<()> {
        let mut w = BufWriter::new(File::create(&tmp)?);
        match format {
            ExportFormat::Csv(sep) => {
                // Sans le BOM ni le séparateur attendu, Excel mélange les accents et les colonnes.
                let titles = [
                    t!("Nom", "Name"),
                    t!("Dossier", "Folder"),
                    t!("Taille (octets)", "Size (bytes)"),
                    t!("Modifié", "Modified"),
                    t!("Type", "Type"),
                ];
                write!(w, "\u{FEFF}{}\r\n", titles.join(&sep.to_string()))?;
                for h in hits {
                    let Some((seg, e)) = snap.resolve(h) else { continue };
                    let dir = seg.dir_path(&seg.dirs[e.dir as usize]);
                    writeln!(
                        w,
                        "{}{sep}{}{sep}{}{sep}{}{sep}{}\r",
                        csv_cell(&seg.name(e)),
                        csv_cell(&native_text(dir)),
                        e.size,
                        format_datetime(e.mtime, offset),
                        Kind::from_u8(e.kind).label(),
                    )?;
                }
            }
            ExportFormat::Txt => {
                for h in hits {
                    let Some((seg, e)) = snap.resolve(h) else { continue };
                    let mut path = seg.dir_path(&seg.dirs[e.dir as usize]);
                    if !path.ends_with('\\') {
                        path.push('\\');
                    }
                    let line_end = if cfg!(windows) { "\r\n" } else { "\n" };
                    write!(w, "{}{}{line_end}", display_safe(&native_text(path)), display_safe(&seg.name(e)))?;
                }
            }
        }
        let file = w.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::super::index::testkit::{real, segment, written};
    use super::*;
    use crate::lang::{Lang, within};
    use std::sync::Arc;

    fn snap(items: &[(&str, &str, u64, u32)]) -> (Snapshot, Vec<Hit>) {
        let seg = Arc::new(segment(items));
        let hits = (0..seg.entries.len() as u32)
            .map(|idx| Hit { seg: 0, idx, rank: 0, score: 0, why: 0, fuzzy: false })
            .collect();
        (Snapshot { segments: vec![seg], dict: Arc::default(), version: 1 }, hits)
    }

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("deep_search_export_{name}_{}", std::process::id()))
    }

    #[test]
    fn formulas_are_defused() {
        assert_eq!(neutralize("=HYPERLINK(\"http://x\")"), "'=HYPERLINK(\"http://x\")");
        assert_eq!(neutralize("+1"), "'+1");
        assert_eq!(neutralize("-rm"), "'-rm");
        assert_eq!(neutralize("@a"), "'@a");
        assert_eq!(neutralize("normal.txt"), "normal.txt");
    }

    #[test]
    fn csv_quotes_separators_and_quotes() {
        assert_eq!(csv_cell("a;b"), "\"a;b\"");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_cell("=a;b"), "\"'=a;b\"");
    }

    #[test]
    fn csv_export_is_excel_ready() {
        let p = temp("a.csv");
        let (s, h) = snap(&[("C:\\Été", "=danger;.txt", 12, 1_700_000_000)]);
        write_results(&p, ExportFormat::Csv(';'), &s, &h).unwrap();
        let french = fs::read_to_string(&p).unwrap();
        within(Lang::English, || write_results(&p, ExportFormat::Csv(','), &s, &h)).unwrap();
        let english = fs::read_to_string(&p).unwrap();
        fs::remove_file(&p).unwrap();
        assert!(french.starts_with("\u{FEFF}Nom;Dossier;Taille (octets);Modifié;Type\r\n"));
        assert!(french.contains(&format!("\"'=danger;.txt\";{};12;", written("C:\\Été"))));
        assert!(english.starts_with("\u{FEFF}Name,Folder,Size (bytes),Modified,Type\r\n"));
        assert!(english.contains(&format!("\"'=danger;.txt\",{},12,", written("C:\\Été"))));
    }

    #[test]
    fn txt_export_lists_safe_paths() {
        let p = temp("b.txt");
        let (s, h) = snap(&[("D:\\x", "a\u{202E}b.txt", 0, 0), ("D:\\", "c.txt", 0, 0)]);
        write_results(&p, ExportFormat::Txt, &s, &h).unwrap();
        let text = fs::read_to_string(&p).unwrap();
        fs::remove_file(&p).unwrap();
        assert!(text.contains(&written("D:\\x\\a\u{FFFD}b.txt")));
        assert!(text.contains(&written("D:\\c.txt")));
    }

    #[test]
    fn failure_leaves_nothing_behind() {
        let (s, h) = snap(&[("C:\\x", "a", 0, 0)]);
        assert!(write_results(&real("Z:\\nexiste\\pas\\a.csv"), ExportFormat::Csv(';'), &s, &h).is_err());
    }

    #[test]
    fn dates_format_in_the_given_offset() {
        let plus_one = UtcOffset::from_hms(1, 0, 0).unwrap();
        assert_eq!(format_datetime(1_700_000_000, plus_one), "2023-11-14 23:13");
        assert_eq!(format_datetime(0, plus_one), "");
    }
}
