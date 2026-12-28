//! Réglages persistants. Un fichier absent ou illisible redonne les valeurs par défaut.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lang::{self, Lang};
use crate::platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LanguageChoice {
    /// Celle du système, ou l'anglais si l'application ne la parle pas.
    #[default]
    System,
    French,
    English,
}

impl LanguageChoice {
    /// Fait parler cette langue à toute l'application.
    pub fn apply(self) {
        lang::set(match self {
            LanguageChoice::System => lang::of_system(),
            LanguageChoice::French => Lang::French,
            LanguageChoice::English => Lang::English,
        });
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: LanguageChoice,
    pub theme: ThemeChoice,
    pub hide_hidden: bool,
    pub show_preview: bool,
    /// Racines actives ; `None` jusqu'au premier changement (disques internes par défaut).
    pub enabled_roots: Option<Vec<PathBuf>>,
    pub folders: Vec<PathBuf>,
    pub excluded: Vec<String>,
    /// Extensions dont l'ouverture ne demande plus confirmation.
    pub trusted_exts: Vec<String>,
    pub zoom: f32,
    pub window: [f32; 2],
    pub maximized: bool,
    pub preview_width: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: LanguageChoice::System,
            theme: ThemeChoice::System,
            hide_hidden: false,
            show_preview: true,
            enabled_roots: None,
            folders: Vec::new(),
            excluded: Vec::new(),
            trusted_exts: Vec::new(),
            zoom: 1.0,
            window: [1180.0, 760.0],
            maximized: false,
            preview_width: 380.0,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        let mut s: Settings =
            std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Des valeurs extrêmes rendraient la fenêtre inutilisable.
        s.zoom = if s.zoom.is_finite() { s.zoom.clamp(0.6, 2.5) } else { 1.0 };
        s.window[0] = if s.window[0].is_finite() { s.window[0].clamp(640.0, 8000.0) } else { 1180.0 };
        s.window[1] = if s.window[1].is_finite() { s.window[1].clamp(420.0, 6000.0) } else { 760.0 };
        s.preview_width = if s.preview_width.is_finite() { s.preview_width.clamp(320.0, 900.0) } else { 380.0 };
        s
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            platform::create_private_dir(parent)?;
        }
        let tmp = platform::temp_sibling(path);
        platform::create_private(&tmp)?.write_all(&serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("deep_search_settings_{name}_{}.json", std::process::id()))
    }

    #[test]
    fn roundtrip_and_defaults() {
        let p = temp("a");
        let mut s = Settings::default();
        s.theme = ThemeChoice::Light;
        s.language = LanguageChoice::English;
        s.excluded.push("D:\\jeux".to_owned());
        s.save(&p).unwrap();
        let back = Settings::load(&p);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(back.theme, ThemeChoice::Light);
        assert_eq!(back.language, LanguageChoice::English);
        assert_eq!(back.excluded, ["D:\\jeux"]);
        assert!(Settings::load(Path::new("Z:\\rien.json")).show_preview);
    }

    #[test]
    fn corrupt_or_extreme_values_are_tamed() {
        let p = temp("b");
        std::fs::write(&p, b"{pas du json").unwrap();
        assert_eq!(Settings::load(&p).theme, ThemeChoice::System);
        std::fs::write(&p, br#"{"zoom": 500.0, "window": [1.0, 99999.0], "preview_width": -4.0}"#).unwrap();
        let s = Settings::load(&p);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(s.zoom, 2.5);
        assert_eq!(s.window, [640.0, 6000.0]);
        assert_eq!(s.preview_width, 320.0);
    }

    #[test]
    fn unknown_fields_from_a_newer_version_are_ignored() {
        let p = temp("c");
        std::fs::write(&p, br#"{"theme":"Dark","champ_futur":42}"#).unwrap();
        let s = Settings::load(&p);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(s.theme, ThemeChoice::Dark);
        assert_eq!(s.language, LanguageChoice::System, "absente des réglages d'une version passée");
    }
}
