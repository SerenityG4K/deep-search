//! Vocabulaire du moteur : familles de fichiers, mots outils, synonymes
//! français et anglais. Tout est écrit sous forme repliée (sans accent).

use std::sync::OnceLock;

use rustc_hash::FxHashMap;

/// Famille d'un fichier, déduite de son extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kind {
    Other = 0,
    Folder,
    Document,
    Pdf,
    Spreadsheet,
    Presentation,
    Text,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Executable,
    Shortcut,
    Font,
    Database,
    System,
}

impl Kind {
    pub fn from_u8(v: u8) -> Kind {
        use Kind::*;
        const ALL: [Kind; 17] = [
            Other, Folder, Document, Pdf, Spreadsheet, Presentation, Text, Image, Video, Audio, Archive,
            Code, Executable, Shortcut, Font, Database, System,
        ];
        ALL.get(v as usize).copied().unwrap_or(Other)
    }

    /// Nom affiché dans le détail d'un résultat.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Other => "Fichier",
            Kind::Folder => "Dossier",
            Kind::Document => "Document",
            Kind::Pdf => "PDF",
            Kind::Spreadsheet => "Tableur",
            Kind::Presentation => "Présentation",
            Kind::Text => "Texte",
            Kind::Image => "Image",
            Kind::Video => "Vidéo",
            Kind::Audio => "Audio",
            Kind::Archive => "Archive",
            Kind::Code => "Code source",
            Kind::Executable => "Programme",
            Kind::Shortcut => "Raccourci",
            Kind::Font => "Police",
            Kind::Database => "Base de données",
            Kind::System => "Fichier système",
        }
    }

    /// Forme utilisée dans la phrase de reformulation : « Des images… ».
    pub fn plural(self) -> &'static str {
        match self {
            Kind::Other => "fichiers",
            Kind::Folder => "dossiers",
            Kind::Document => "documents",
            Kind::Pdf => "PDF",
            Kind::Spreadsheet => "tableurs",
            Kind::Presentation => "présentations",
            Kind::Text => "textes",
            Kind::Image => "images",
            Kind::Video => "vidéos",
            Kind::Audio => "fichiers audio",
            Kind::Archive => "archives",
            Kind::Code => "fichiers de code",
            Kind::Executable => "programmes",
            Kind::Shortcut => "raccourcis",
            Kind::Font => "polices",
            Kind::Database => "bases de données",
            Kind::System => "fichiers système",
        }
    }
}

/// Ensemble de familles, testable en une opération par fichier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KindSet(pub u32);

impl KindSet {
    pub fn of(kinds: &[Kind]) -> KindSet {
        KindSet(kinds.iter().fold(0, |m, &k| m | 1 << k as u32))
    }
    #[inline]
    pub fn contains(self, k: u8) -> bool {
        self.0 & (1 << k) != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

const EXTENSIONS: &[(Kind, &str)] = &[
    (Kind::Document, "doc docx docm dot dotx dotm odt ott rtf pages wps wpd epub mobi azw azw3 djvu"),
    (Kind::Pdf, "pdf"),
    (Kind::Spreadsheet, "xls xlsx xlsm xlsb xlt xltx ods ots numbers csv tsv"),
    (Kind::Presentation, "ppt pptx pptm pps ppsx pot potx odp otp key"),
    (Kind::Text, "txt md markdown rst log tex nfo text me adoc org"),
    (Kind::Image, "jpg jpeg jfif jpe png gif webp bmp dib tif tiff svg ico heic heif avif raw cr2 cr3 nef arw dng orf rw2 psd psb ai xcf eps indd"),
    (Kind::Video, "mp4 m4v mkv mov avi wmv webm flv mpg mpeg m2ts mts ts vob 3gp ogv prproj aep"),
    (Kind::Audio, "mp3 flac wav ogg oga opus m4a aac wma aiff aif alac mid midi amr ape"),
    (Kind::Archive, "zip rar 7z tar gz tgz bz2 tbz xz txz zst lz4 cab iso img dmg vhd vhdx wim"),
    (Kind::Code, "rs py pyw js mjs cjs jsx tsx c h cc cpp cxx hpp hh cs java kt kts go rb php swift scala lua pl pm r m mm sh bash zsh fish vue svelte sql html htm xhtml css scss sass less json jsonc json5 yaml yml toml xml ini cfg conf env ipynb gradle cmake makefile dockerfile gd zig dart hs ex exs clj nim"),
    (Kind::Executable, "exe msi msix appx bat cmd com scr ps1 psm1 vbs vbe jse wsf wsh hta cpl jar reg appimage deb rpm apk"),
    (Kind::Shortcut, "lnk url"),
    (Kind::Font, "ttf otf woff woff2 ttc fon"),
    (Kind::Database, "db db3 sqlite sqlite3 mdb accdb dbf parquet"),
    (Kind::System, "dll sys drv ocx mui cat manifest pdb etl evtx dmp tmp temp bak old cache lock obj o a lib exp pyc pyo class nls dat bin idx pak"),
];

fn extension_table() -> &'static FxHashMap<&'static str, Kind> {
    static TABLE: OnceLock<FxHashMap<&'static str, Kind>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = FxHashMap::default();
        for (kind, list) in EXTENSIONS {
            for ext in list.split(' ') {
                map.insert(ext, *kind);
            }
        }
        map
    })
}

/// Famille d'une extension repliée, sans le point.
#[inline]
pub fn kind_of_ext(ext: &str) -> Kind {
    extension_table().get(ext).copied().unwrap_or(Kind::Other)
}

pub fn is_known_ext(ext: &str) -> bool {
    extension_table().contains_key(ext)
}

/// Sous ce score d'emplacement (caches, système), un dossier est du bruit : il ne fournit
/// pas de vocabulaire, n'est pas suivi en direct et n'est pas lu dans le contenu.
pub const NOISE_PRIOR: i16 = -140;

/// Extensions qui lancent du code quand on les ouvre : à confirmer avant ouverture.
pub fn is_risky_to_open(ext: &str) -> bool {
    // Tout ce que l'application appelle elle-même un programme ou un raccourci, et le reste.
    if matches!(kind_of_ext(ext), Kind::Executable | Kind::Shortcut) {
        return true;
    }
    matches!(
        ext,
        "exe" | "msi" | "msix" | "msp" | "appx" | "appxbundle" | "bat" | "cmd" | "com" | "scr" | "pif"
            | "ps1" | "psm1" | "psd1" | "vbs" | "vbe" | "js" | "jse" | "wsf" | "wsh" | "hta" | "cpl"
            | "jar" | "reg" | "lnk" | "url" | "inf" | "scf" | "dll" | "sys" | "gadget" | "application"
            | "appref-ms" | "settingcontent-ms" | "library-ms" | "search-ms" | "py" | "pyw" | "rb" | "pl"
            | "docm" | "dotm" | "xlsm" | "xltm" | "xlam" | "pptm" | "potm" | "ppam" | "sldm" | "xll" | "iqy"
            | "chm" | "msc" | "wsc" | "sct" | "ppkg" | "diagcab" | "mht" | "mhtml"
            | "xlsb" | "pyc" | "pyo" | "pyz" | "pyzw" | "jnlp" | "vb" | "ws" | "msu" | "mst" | "xbap" | "website"
            | "msixbundle" | "appinstaller" | "vsto" | "rdp" | "theme" | "themepack"
            | "deskthemepack" | "searchconnector-ms" | "slk" | "dqy" | "oqy" | "rqy" | "wsb" | "ahk" | "diagcfg" | "diagpkg" | "ppsm" | "xlm" | "ps1xml"
            | "mdb" | "accdb" | "accde" | "accda" | "accdr" | "mde" | "mda" | "ade" | "adp" | "xla" | "ppa" | "wll"
            // Un disque qui s'ouvre échappe aux protections contre les fichiers téléchargés.
            | "iso" | "img" | "vhd" | "vhdx"
            // Linux
            | "desktop" | "sh" | "bash" | "zsh" | "ksh" | "csh" | "fish" | "run" | "bin" | "appimage" | "deb" | "rpm"
            | "snap" | "flatpak" | "flatpakref" | "flatpakrepo"
    )
}

/// Ce qu'un mot courant peut désigner, en plus de lui-même.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    Kinds(&'static [Kind]),
    Exts(&'static [&'static str]),
    Folder,
}

/// Sens d'un mot de la requête (`photos`, `word`, `dossier`…).
pub fn meaning_of(word: &str) -> Option<(Meaning, &'static str)> {
    use Kind::*;
    Some(match word {
        "image" | "images" | "photo" | "photos" | "picture" | "pictures" | "pic" | "pics" | "img" => {
            (Meaning::Kinds(&[Image]), "des images")
        }
        "video" | "videos" | "film" | "films" | "movie" | "movies" => (Meaning::Kinds(&[Video]), "des vidéos"),
        "musique" | "musiques" | "music" | "audio" | "chanson" | "chansons" | "song" | "songs" => {
            (Meaning::Kinds(&[Audio]), "de l'audio")
        }
        "document" | "documents" | "doc" | "docs" => {
            (Meaning::Kinds(&[Document, Pdf, Spreadsheet, Presentation, Text]), "des documents")
        }
        "texte" | "textes" | "text" => (Meaning::Kinds(&[Text]), "des textes"),
        "tableur" | "tableurs" | "classeur" | "classeurs" | "spreadsheet" | "spreadsheets" => {
            (Meaning::Kinds(&[Spreadsheet]), "des tableurs")
        }
        "excel" => (Meaning::Exts(&["xls", "xlsx", "xlsm", "xlsb"]), "des fichiers Excel"),
        "word" => (Meaning::Exts(&["doc", "docx", "docm"]), "des fichiers Word"),
        "powerpoint" | "presentation" | "presentations" | "diaporama" | "diaporamas" | "slides" => {
            (Meaning::Kinds(&[Presentation]), "des présentations")
        }
        "pdf" | "pdfs" => (Meaning::Kinds(&[Pdf]), "des PDF"),
        "archive" | "archives" => (Meaning::Kinds(&[Archive]), "des archives"),
        "code" | "script" | "scripts" => (Meaning::Kinds(&[Code]), "du code"),
        "programme" | "programmes" | "logiciel" | "logiciels" | "executable" | "executables" | "installateur"
        | "installer" => (Meaning::Kinds(&[Executable]), "des programmes"),
        "raccourci" | "raccourcis" | "shortcut" | "shortcuts" => (Meaning::Kinds(&[Shortcut]), "des raccourcis"),
        "police" | "polices" | "font" | "fonts" => (Meaning::Kinds(&[Font]), "des polices"),
        "dossier" | "dossiers" | "folder" | "folders" | "repertoire" | "repertoires" => {
            (Meaning::Folder, "des dossiers")
        }
        _ => return None,
    })
}

/// Mots sans valeur de recherche quand d'autres mots les accompagnent.
pub fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "de" | "du" | "des" | "d" | "la" | "le" | "les" | "l" | "un" | "une" | "et" | "ou" | "a" | "au" | "aux"
            | "en" | "dans" | "sur" | "pour" | "avec" | "sans" | "par" | "que" | "qui" | "dont" | "mon" | "ma"
            | "mes" | "ton" | "ta" | "tes" | "son" | "sa" | "ses" | "notre" | "nos" | "votre" | "vos" | "ce"
            | "cet" | "cette" | "ces" | "j" | "je" | "me" | "moi" | "m" | "c" | "s" | "n" | "qu"
            | "tous" | "toutes" | "tout" | "toute" | "fichier" | "fichiers" | "the" | "of" | "my" | "an" | "in"
            | "on" | "for" | "with" | "and" | "or" | "to" | "all" | "file" | "files" | "from" | "modifie"
            | "modifies" | "modifiee" | "modifiees" | "modified" | "cree" | "crees"
    )
}

/// Verbe de commande : sans valeur en tête de requête (« cherche mes factures »),
/// mais un vrai mot ailleurs (`gui search` vise `gui_search.py`).
pub fn is_command_word(w: &str) -> bool {
    matches!(
        w,
        "cherche" | "chercher" | "recherche" | "rechercher" | "trouve" | "trouver" | "montre" | "montrer"
            | "affiche" | "afficher" | "donne" | "liste" | "find" | "show" | "search" | "list"
    )
}

const SYNONYMS: &[&[&str]] = &[
    &["facture", "invoice"],
    &["devis", "quote", "quotation", "estimate"],
    &["contrat", "contract", "agreement"],
    &["rapport", "report"],
    &["cv", "resume", "curriculum"],
    &["lettre", "letter", "courrier"],
    &["impot", "impots", "tax", "taxes", "fiscal", "fiscale"],
    &["banque", "bank"],
    &["releve", "statement"],
    &["salaire", "paie", "paye", "payslip", "salary", "bulletin"],
    &["assurance", "insurance"],
    &["passeport", "passport"],
    &["identite", "identity", "cni"],
    &["permis", "license", "licence"],
    &["vacances", "holiday", "holidays", "vacation"],
    &["mariage", "wedding"],
    &["anniversaire", "birthday"],
    &["ecole", "school"],
    &["cours", "course", "lesson"],
    &["recette", "recipe"],
    &["voiture", "car", "auto"],
    &["maison", "house", "home"],
    &["loyer", "rent"],
    &["bail", "lease"],
    &["quittance", "receipt", "recu", "ticket"],
    &["compta", "comptabilite", "accounting"],
    &["sauvegarde", "backup", "bak"],
    &["telechargement", "telechargements", "download", "downloads"],
    &["bureau", "desktop"],
    &["image", "photo", "picture", "img"],
    &["video", "film", "movie"],
    &["capture", "screenshot", "screen"],
    &["presentation", "slides", "diaporama"],
    &["projet", "project"],
    &["client", "customer"],
    &["fournisseur", "supplier", "vendor"],
    &["commande", "order"],
    &["livraison", "delivery", "shipping"],
    &["reunion", "meeting"],
    &["note", "memo"],
    &["journal", "log"],
    &["erreur", "error"],
    &["configuration", "config", "settings", "parametres"],
    &["motdepasse", "password", "mdp"],
    &["cle", "key"],
    &["certificat", "certificate", "cert"],
    &["modele", "template"],
    &["brouillon", "draft"],
    &["nouveau", "new"],
    &["ancien", "old"],
    &["signature", "signed", "signe"],
    &["sante", "health", "medical"],
    &["ordonnance", "prescription"],
    &["analyse", "analysis"],
    &["famille", "family"],
    &["enfant", "child", "kids"],
    &["travail", "work", "job"],
    &["entreprise", "company", "societe"],
    &["vente", "sale", "sales"],
    &["achat", "purchase"],
    &["prix", "price"],
    &["tarif", "pricing"],
    &["catalogue", "catalog"],
    &["manuel", "manual", "guide", "notice"],
    &["tutoriel", "tutorial", "tuto"],
    &["formation", "training"],
    &["livre", "book", "ebook"],
    &["jeu", "jeux", "game", "games"],
    &["musique", "music"],
    &["son", "sound"],
    &["voix", "voice"],
    &["soustitre", "subtitle", "srt"],
    &["logiciel", "software"],
    &["fond", "wallpaper"],
];

/// Synonymes d'un mot replié, sans le mot lui-même.
pub fn synonyms_of(word: &str) -> Vec<&'static str> {
    static TABLE: OnceLock<FxHashMap<&'static str, Vec<u16>>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut map: FxHashMap<&'static str, Vec<u16>> = FxHashMap::default();
        for (g, group) in SYNONYMS.iter().enumerate() {
            for w in *group {
                map.entry(w).or_default().push(g as u16);
            }
        }
        map
    });
    let mut out = Vec::new();
    if let Some(groups) = table.get(word) {
        for &g in groups {
            for w in SYNONYMS[g as usize] {
                if *w != word && !out.contains(w) {
                    out.push(*w);
                }
            }
        }
    }
    out
}

/// Ce que Linux range à la racine. Un chemin complet, et non un nom qui peut resservir.
const LINUX_SYSTEM: &[(&str, i16)] = &[
    ("\\usr\\", -200),
    ("\\lib", -200),
    ("\\bin\\", -200),
    ("\\sbin\\", -200),
    ("\\boot\\", -200),
    ("\\proc\\", -300),
    ("\\sys\\", -300),
    ("\\dev\\", -300),
    ("\\run\\user\\", -300),
    ("\\tmp\\", -220),
    ("\\var\\", -200),
    ("\\nix\\", -200),
    ("\\snap\\", -200),
    ("\\etc\\", -60),
    ("\\opt\\", -60),
];

const LINUX_NOISE: &[(&str, i16)] = &[
    ("\\.local\\share\\trash\\", -300),
    ("\\.trash", -300),
    ("\\.cache\\", -200),
    ("\\.var\\app\\", -160),
    ("\\.cargo\\", -160),
    ("\\.npm\\", -160),
    ("\\.mozilla\\", -160),
    ("\\.config\\", -100),
    ("\\.local\\", -100),
];

/// Influence de l'emplacement sur le classement : les dossiers personnels
/// passent devant, les caches et le système derrière. `path` est replié.
pub fn location_prior(path: &str) -> i16 {
    const NOISE: &[(&str, i16)] = &[
        ("\\$recycle.bin", -300),
        ("\\system volume information", -300),
        ("\\windows\\winsxs", -280),
        ("\\windows\\", -200),
        ("\\appdata\\local\\temp", -220),
        ("\\node_modules", -180),
        ("\\.git\\", -180),
        ("\\__pycache__", -180),
        ("\\site-packages", -160),
        ("\\.venv", -160),
        ("\\venv\\", -160),
        ("\\target\\debug", -160),
        ("\\target\\release", -160),
        ("\\.cargo\\registry", -160),
        ("\\.rustup\\", -160),
        ("\\cache", -140),
        ("\\appdata\\", -100),
        ("\\programdata\\", -100),
        ("\\program files", -60),
    ];
    const WARM: &[(&str, i16)] = &[
        ("\\desktop", 80),
        ("\\bureau", 80),
        ("\\documents", 70),
        ("\\onedrive", 60),
        ("\\downloads", 60),
        ("\\telechargements", 60),
        ("\\pictures", 50),
        ("\\images", 50),
        ("\\music", 40),
        ("\\videos", 40),
    ];
    let probe = if path.ends_with('\\') { path.to_owned() } else { format!("{path}\\") };
    if cfg!(target_os = "linux") {
        if let Some((_, score)) = LINUX_SYSTEM.iter().find(|(start, _)| probe.starts_with(start)) {
            return *score;
        }
        if let Some((_, score)) = LINUX_NOISE.iter().find(|(needle, _)| probe.contains(needle)) {
            return *score;
        }
    }
    for (needle, score) in NOISE {
        if probe.contains(needle) {
            return *score;
        }
    }
    for (needle, score) in WARM {
        if probe.contains(needle) {
            return *score;
        }
    }
    if probe.contains("\\users\\") || probe.starts_with("\\home\\") { 20 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_map_to_their_family() {
        assert_eq!(kind_of_ext("pdf"), Kind::Pdf);
        assert_eq!(kind_of_ext("mkv"), Kind::Video);
        assert_eq!(kind_of_ext("xyz123"), Kind::Other);
        assert!(!KindSet::of(&[Kind::Pdf]).contains(Kind::Video as u8));
    }

    #[test]
    fn kind_roundtrips_through_its_byte() {
        for v in 0..=16u8 {
            assert_eq!(Kind::from_u8(v) as u8, v);
        }
        assert_eq!(Kind::from_u8(200), Kind::Other);
    }

    #[test]
    fn synonyms_cross_languages_both_ways() {
        assert!(synonyms_of("facture").contains(&"invoice"));
        assert!(synonyms_of("invoice").contains(&"facture"));
        assert!(!synonyms_of("facture").contains(&"facture"));
        assert!(synonyms_of("zzz").is_empty());
    }

    #[test]
    fn locations_rank_personal_folders_above_noise() {
        assert!(location_prior("c:\\users\\me\\desktop\\compta") > location_prior("c:\\users\\me\\projets"));
        assert!(location_prior("c:\\users\\me\\projets") > location_prior("c:\\program files\\app"));
        assert!(location_prior("c:\\program files\\app") > location_prior("c:\\windows\\system32"));
        assert!(location_prior("d:\\code\\node_modules\\x") < 0);
        if cfg!(target_os = "linux") {
            assert!(location_prior("\\home\\me\\documents") > location_prior("\\home\\me\\projets"));
            assert!(location_prior("\\home\\me\\projets") >= 20);
            for noisy in ["\\usr\\share", "\\lib64", "\\var\\log", "\\home\\me\\.cache\\x", "\\tmp", "\\home\\me\\.local\\share\\trash"] {
                assert!(location_prior(noisy) <= NOISE_PRIOR, "{noisy}");
            }
        }
    }

    #[test]
    fn risky_extensions_include_macros_and_scripts() {
        for ext in ["dotm", "xltm", "xlam", "pptm", "potm", "ppsm", "ppam", "sldm", "slk", "settingcontent-ms", "apk", "xlsb", "pyz", "desktop", "sh", "run", "appimage", "deb", "exe", "ps1", "lnk", "docm", "xlsm"] {
            assert!(is_risky_to_open(ext), "{ext}");
        }
        for ext in ["pdf", "docx", "png"] {
            assert!(!is_risky_to_open(ext), "{ext}");
        }
    }
}
