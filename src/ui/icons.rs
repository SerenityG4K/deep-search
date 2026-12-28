//! Icônes Phosphor utilisées par l'interface.

use crate::engine::lexicon::Kind;

pub const SEARCH: &str = "\u{E30C}";
pub const FOLDER: &str = "\u{E24A}";
pub const FOLDER_OPEN: &str = "\u{E256}";
pub const FOLDERS: &str = "\u{E260}";
pub const FILE: &str = "\u{E230}";
pub const FILE_TEXT: &str = "\u{E23A}";
pub const FILE_PDF: &str = "\u{E702}";
pub const FILE_DOC: &str = "\u{EB1E}";
pub const FILE_XLS: &str = "\u{EB22}";
pub const FILE_PPT: &str = "\u{EB20}";
pub const FILE_ZIP: &str = "\u{E958}";
pub const FILE_CODE: &str = "\u{E914}";
pub const IMAGE: &str = "\u{E2CA}";
pub const FILM: &str = "\u{E792}";
pub const MUSIC: &str = "\u{E340}";
pub const APP: &str = "\u{E5DA}";
pub const LINK: &str = "\u{E2E6}";
pub const FONT: &str = "\u{E6EE}";
pub const DATABASE: &str = "\u{E1DE}";
pub const CPU: &str = "\u{E610}";
pub const SETTINGS: &str = "\u{E272}";
pub const COPY: &str = "\u{E1CA}";
pub const OPEN: &str = "\u{E5DE}";
pub const WARNING: &str = "\u{E4E0}";
pub const SHIELD: &str = "\u{E412}";
pub const CLOUD: &str = "\u{E1AA}";
pub const DRIVE: &str = "\u{E29E}";
pub const CLOSE: &str = "\u{E4F6}";
pub const HELP: &str = "\u{E3E8}";
pub const SIDEBAR: &str = "\u{EC24}";
pub const EXPORT: &str = "\u{EAF0}";
pub const CARET_DOWN: &str = "\u{E136}";
pub const REFRESH: &str = "\u{E094}";
pub const HISTORY: &str = "\u{E1A0}";
pub const SPACE: &str = "\u{E6D6}";
pub const UP: &str = "\u{E08E}";
pub const PLUS: &str = "\u{E3D4}";
pub const MINUS: &str = "\u{E32A}";
pub const TRASH: &str = "\u{E4A6}";
pub const TEXT_SEARCH: &str = "\u{EBE0}";
pub const INFO: &str = "\u{E2CE}";
pub const CHECK: &str = "\u{E182}";

pub fn for_kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Folder => FOLDER,
        Kind::Document => FILE_DOC,
        Kind::Pdf => FILE_PDF,
        Kind::Spreadsheet => FILE_XLS,
        Kind::Presentation => FILE_PPT,
        Kind::Text => FILE_TEXT,
        Kind::Image => IMAGE,
        Kind::Video => FILM,
        Kind::Audio => MUSIC,
        Kind::Archive => FILE_ZIP,
        Kind::Code => FILE_CODE,
        Kind::Executable => APP,
        Kind::Shortcut => LINK,
        Kind::Font => FONT,
        Kind::Database => DATABASE,
        Kind::System => CPU,
        Kind::Other => FILE,
    }
}
