//! Polices. Atkinson Hyperlegible distingue `l`, `I`, `1`, `0` et `O` : c'est ce qui
//! compte le plus pour lire des noms de fichiers. Les titres prennent Sitka, livrée avec
//! Windows et dessinée pour la lecture à l'écran, ou son équivalent sous Linux. Les écritures
//! non latines utilisent les polices du système, chargées seulement quand un nom affiché en a
//! besoin.

use std::sync::Arc;

use egui::epaint::text::{FontData, FontInsert, FontPriority, FontTweak, InsertFontFamily, VariationCoords};
use egui::{FontDefinitions, FontFamily};

use super::theme::{bold, serif};

const REGULAR: &[u8] = include_bytes!("../../assets/fonts/AtkinsonHyperlegible-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../assets/fonts/AtkinsonHyperlegible-Bold.ttf");
const ICONS: &[u8] = include_bytes!("../../assets/fonts/Phosphor.ttf");

/// Une police du système : son fichier, et sa place dedans.
struct Found {
    bytes: Vec<u8>,
    index: u32,
}

impl Found {
    fn data(self) -> FontData {
        let mut data = FontData::from_owned(self.bytes);
        data.index = self.index;
        data
    }
}

/// Police livrée avec Windows, par le nom de son fichier.
#[cfg(windows)]
fn system_font(file: &str, _: &str) -> Option<Found> {
    let root = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let bytes = std::fs::read(std::path::Path::new(&root).join("Fonts").join(file)).ok()?;
    Some(Found { bytes, index: 0 })
}

/// Police que fontconfig, présent sur tous les bureaux Linux, juge la plus proche de ce motif.
#[cfg(not(windows))]
fn system_font(_: &str, pattern: &str) -> Option<Found> {
    if pattern.is_empty() {
        return None;
    }
    let found = std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}", pattern]).output().ok()?;
    let text = String::from_utf8(found.stdout).ok()?;
    let (file, index) = text.split_once('\n')?;
    let is_outline = [".ttf", ".otf", ".ttc", ".otc"].iter().any(|x| file.to_lowercase().ends_with(x));
    // Les seize bits du haut désignent une variante, pas une police du fichier.
    let index = index.trim().parse::<u32>().unwrap_or(0) & 0xFFFF;
    Some(Found { bytes: std::fs::read(file).ok().filter(|_| is_outline)?, index })
}

/// Caractère des titres : Sitka variable (Windows 11), sinon Sitka (Windows 10), sinon Georgia ;
/// sous Linux, la plus belle police à empattements installée.
fn title_font() -> Option<FontData> {
    if let Some(found) = system_font("SitkaVF.ttf", "") {
        let mut data = found.data();
        // Dessin prévu pour les grandes tailles, à peine renforcé : fin, mais net à l'écran.
        // Sitka garde beaucoup de place sous la ligne : un léger décalage la recentre.
        data.tweak.coords = VariationCoords::new([(b"opsz", 20.0), (b"wght", 420.0)]);
        data.tweak.y_offset_factor = 0.1;
        return Some(data);
    }
    system_font("Sitka.ttc", "Source Serif 4,Source Serif Pro,Noto Serif,Liberation Serif,DejaVu Serif,serif")
        .or_else(|| system_font("georgia.ttf", ""))
        .map(Found::data)
}

pub fn definitions() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    defs.font_data.insert("atkinson".into(), Arc::new(FontData::from_static(REGULAR)));
    defs.font_data.insert("atkinson-bold".into(), Arc::new(FontData::from_static(BOLD)));
    let mut icons = FontData::from_static(ICONS);
    icons.tweak = FontTweak { y_offset_factor: 0.08, ..FontTweak::default() };
    defs.font_data.insert("icons".into(), Arc::new(icons));

    // Couvre le grec, le cyrillique, l'arabe et l'hébreu pour un coût mémoire minime.
    if let Some(found) = system_font("segoeui.ttf", "DejaVu Sans,Noto Sans,sans") {
        defs.font_data.insert("systeme".into(), Arc::new(found.data()));
    }
    let has_system = defs.font_data.contains_key("systeme");

    let existing = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let compose = |lead: &str| -> Vec<String> {
        let mut list = vec![lead.to_owned(), "icons".to_owned()];
        if has_system {
            list.push("systeme".to_owned());
        }
        list.extend(existing.iter().cloned());
        list
    };
    defs.families.insert(FontFamily::Proportional, compose("atkinson"));
    defs.families.insert(bold(), compose("atkinson-bold"));
    let mut titles = compose("atkinson");
    if let Some(data) = title_font() {
        defs.font_data.insert("titre".into(), Arc::new(data));
        titles.insert(0, "titre".to_owned());
    }
    defs.families.insert(serif(), titles);
    if let Some(mono) = defs.families.get_mut(&FontFamily::Monospace) {
        mono.push("icons".to_owned());
        if has_system {
            mono.push("systeme".to_owned());
        }
    }
    defs
}

/// Polices chargées à la demande, par écriture : fichier sous Windows, motif sous Linux.
const SCRIPTS: &[(u32, &str, &str, &str, fn(char) -> bool)] = &[
    (1, "yahei", "msyh.ttc", "Noto Sans CJK SC,sans:lang=zh-cn", |c| matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}')),
    (2, "yugothic", "YuGothM.ttc", "Noto Sans CJK JP,sans:lang=ja", |c| matches!(c, '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF65}'..='\u{FF9F}')),
    (4, "malgun", "malgun.ttf", "Noto Sans CJK KR,sans:lang=ko", |c| matches!(c, '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}')),
    (8, "leelawadee", "LeelawUI.ttf", "Noto Sans Thai,sans:lang=th", |c| matches!(c, '\u{0E00}'..='\u{0EFF}')),
    (16, "nirmala", "Nirmala.ttc", "Noto Sans Devanagari,sans:lang=hi", |c| matches!(c, '\u{0900}'..='\u{0DFF}')),
    (32, "emoji", "seguiemj.ttf", ":charset=1f389:color=false", |c| matches!(c, '\u{1F000}'..='\u{1FAFF}' | '\u{2600}'..='\u{27BF}' | '\u{FE0F}')),
    (64, "symbols", "seguisym.ttf", "DejaVu Sans,Noto Sans Symbols2,sans", |c| matches!(c, '\u{2190}'..='\u{25FF}' | '\u{2B00}'..='\u{2BFF}' | '\u{2800}'..='\u{28FF}')),
];

#[derive(Default)]
pub struct LazyFonts {
    loaded: u32,
}

impl LazyFonts {
    /// Charge les polices nécessaires à ce texte, une seule fois par écriture.
    /// Renvoie vrai si une police s'ajoute : le texte déjà mis en page est à refaire.
    pub fn ensure(&mut self, ctx: &egui::Context, text: &str) -> bool {
        if text.is_ascii() {
            return false;
        }
        let mut added = false;
        for c in text.chars() {
            if c.is_ascii() {
                continue;
            }
            for (bit, name, file, pattern, covers) in SCRIPTS {
                if self.loaded & bit == 0 && covers(c) {
                    self.loaded |= bit;
                    if let Some(found) = system_font(file, pattern) {
                        ctx.add_font(FontInsert::new(
                            name,
                            found.data(),
                            vec![
                                InsertFontFamily { family: FontFamily::Proportional, priority: FontPriority::Lowest },
                                InsertFontFamily { family: bold(), priority: FontPriority::Lowest },
                                InsertFontFamily { family: serif(), priority: FontPriority::Lowest },
                                InsertFontFamily { family: FontFamily::Monospace, priority: FontPriority::Lowest },
                            ],
                        ));
                        added = true;
                    }
                }
            }
        }
        if added {
            ctx.request_repaint();
        }
        added
    }
}
