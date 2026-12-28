//! Langue de l'interface. Chaque texte s'écrit là où il sert, en français puis en anglais :
//! aucune clé à chercher ailleurs, aucune traduction oubliée, et le compilateur vérifie que
//! les deux versions emploient les mêmes valeurs.
//!
//! `t!` donne un texte fixe, `tf!` un texte à composer comme avec `format!`, `Both` et `Noun`
//! servent aux tables et aux accords. Les noms de fichiers et ce qui est tapé ne se traduisent pas.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    French,
    English,
}

static ENGLISH: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static FORCED: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

pub fn current() -> Lang {
    #[cfg(test)]
    if let Some(lang) = FORCED.get() {
        return lang;
    }
    if ENGLISH.load(Ordering::Relaxed) { Lang::English } else { Lang::French }
}

pub fn is_french() -> bool {
    current() == Lang::French
}

pub fn set(lang: Lang) {
    ENGLISH.store(lang == Lang::English, Ordering::Relaxed);
}

/// La langue du système si l'application la parle, l'anglais sinon.
pub fn of_system() -> Lang {
    if platform::speaks_french() { Lang::French } else { Lang::English }
}

/// Exécute `f` dans une langue, sans gêner les essais qui tournent en même temps.
#[cfg(test)]
pub fn within<R>(lang: Lang, f: impl FnOnce() -> R) -> R {
    let before = FORCED.replace(Some(lang));
    let out = f();
    FORCED.set(before);
    out
}

/// Un texte dans les deux langues : français, anglais.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Both(pub &'static str, pub &'static str);

impl Both {
    pub fn text(self) -> &'static str {
        if is_french() { self.0 } else { self.1 }
    }
}

/// Un nom, au singulier puis au pluriel.
#[derive(Clone, Copy, Debug)]
pub struct Noun(pub Both, pub Both);

impl Noun {
    /// La forme qui suit ce nombre : « 0 fichier », mais « 0 files ».
    pub fn agreed(self, n: u64) -> &'static str {
        let one = if is_french() { n <= 1 } else { n == 1 };
        if one { self.0.text() } else { self.1.text() }
    }
}

pub const FILES: Noun = Noun(Both("fichier", "file"), Both("fichiers", "files"));

/// Un nombre mis en forme par Rust, avec la virgule du français.
pub fn decimal(number: String) -> String {
    if is_french() { number.replace('.', ",") } else { number }
}

/// Un texte fixe : `t!("Ouvrir", "Open")`.
#[macro_export]
macro_rules! t {
    ($french:expr, $english:expr $(,)?) => {
        $crate::lang::Both($french, $english).text()
    };
}

/// Un texte à composer : `tf!("dans {name}", "in {name}")`.
#[macro_export]
macro_rules! tf {
    ($french:literal, $english:literal $(, $value:expr)* $(,)?) => {
        match $crate::lang::current() {
            $crate::lang::Lang::French => format!($french $(, $value)*),
            $crate::lang::Lang::English => format!($english $(, $value)*),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_agree_in_both_languages() {
        let forms = |lang| within(lang, || [0, 1, 2].map(|n| FILES.agreed(n)));
        assert_eq!(forms(Lang::French), ["fichier", "fichier", "fichiers"]);
        assert_eq!(forms(Lang::English), ["files", "file", "files"]);
        assert_eq!(within(Lang::French, || decimal("1.5".to_owned())), "1,5");
        assert_eq!(within(Lang::English, || decimal("1.5".to_owned())), "1.5");
    }

    #[test]
    fn texts_follow_the_language() {
        let name = "a.txt";
        let say = |lang| within(lang, || (t!("Ouvrir", "Open"), tf!("{1} dans {name}, {0}", "{0} in {name}, {1}", 1, 2)));
        assert_eq!(say(Lang::French), ("Ouvrir", "2 dans a.txt, 1".to_owned()));
        assert_eq!(say(Lang::English), ("Open", "1 in a.txt, 2".to_owned()));
        assert_eq!(current(), Lang::French, "la langue précédente revient");
    }
}
