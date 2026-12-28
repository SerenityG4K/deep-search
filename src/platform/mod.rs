//! Accès au système : dossiers, lecteurs, ouverture et suppression sûres. Ici ce qui est commun
//! à tous, et un module par système. Tous les appels `unsafe` du projet sont dans ce dossier,
//! derrière des fonctions sûres.
//!
//! L'index garde ses chemins sous une seule forme, celle de Windows : de l'UTF-16 séparé par
//! des `\`. `index_wide`, `index_text` et `native_path` font le passage avec les vrais chemins.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use self::linux as system;
#[cfg(windows)]
use self::windows as system;

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::lang;
use crate::{t, tf};

pub use self::system::{
    BIN, CAN_OPEN_WITH, FILE_MANAGER, SYSTEM, Volume, animations_enabled, create_private, create_private_dir, index_wide, is_dangerous_type, list_dir, list_drives, lower_thread_priority,
    native_path, native_text, open_for_reading, path_key, shell_action, speaks_french, stat_entry, style_title_bar, user_folders, volume_space,
};

#[cfg(test)]
pub(crate) use self::system::exact_path;

/// Attributs indiquant que lire le fichier le téléchargerait depuis le cloud : `OFFLINE`,
/// `RECALL_ON_OPEN` et `RECALL_ON_DATA_ACCESS`.
pub const CLOUD_ONLY_ATTRS: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

/// Refuse d'ouvrir comme un dossier ce qui n'en est plus un.
fn check_folder(path: &Path) -> Result<(), ShellError> {
    match std::fs::metadata(path) {
        Ok(m) if !m.is_dir() => Err(ShellError::Failed(
            t!("Ce n'est plus un dossier. Relancez la recherche.", "This is no longer a folder. Search again.").to_owned(),
        )),
        _ => Ok(()),
    }
}

/// Un lien peut mener n'importe où, jusqu'à un partage réseau auquel Windows s'identifierait.
/// L'index peut dater : on le revérifie au moment de lire.
fn refuse_link(path: &Path) -> io::Result<()> {
    let mut is_link = false;
    stat_entry(path, |raw| is_link = raw.is_link)?;
    if is_link { Err(io::ErrorKind::InvalidInput.into()) } else { Ok(()) }
}

/// Chemin sous la forme que garde l'index. Ce qui n'est pas de l'Unicode valide y devient `�`.
pub fn index_text(path: &Path) -> String {
    String::from_utf16_lossy(&index_wide(path))
}

/// Même chemin pour le système : Windows ignore la casse mais pas les accents, Linux rien.
pub fn same_path(a: &str, b: &str) -> bool {
    a == b || path_key(a) == path_key(b)
}

/// Élément renvoyé par l'énumération d'un dossier.
pub struct RawItem<'a> {
    pub name: &'a [u16],
    pub attrs: u32,
    pub size: u64,
    /// Secondes Unix.
    pub mtime: u32,
    pub is_dir: bool,
    /// Lien vers un autre emplacement : à ne jamais suivre.
    pub is_link: bool,
    /// Place réservée sur le disque : nulle pour un fichier en ligne, réduite pour un
    /// fichier compressé.
    pub disk: u64,
    /// Numéro du fichier dans son volume : deux noms qui le partagent sont un seul et même
    /// fichier. Zéro s'il n'est pas connu.
    pub id: u32,
}

/// Place d'un fichier dont le système ne dit pas ce qu'il occupe.
pub fn estimated_disk(size: u64, attrs: u32) -> u64 {
    const CLUSTER: u64 = 4096;
    if attrs & CLOUD_ONLY_ATTRS != 0 { 0 } else { size.div_ceil(CLUSTER).saturating_mul(CLUSTER) }
}

/// Capacité d'un volume et place encore libre, en octets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeSpace {
    pub total: u64,
    pub free: u64,
    /// Deux emplacements qui le partagent sont sur le même volume, et partagent sa place.
    pub device: u64,
}

/// Où en est le journal des modifications d'un volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalState {
    pub id: u64,
    /// Plus ancienne position encore lisible.
    pub first: i64,
    /// Position du prochain changement.
    pub next: i64,
}

/// Un changement. Sans droits d'administrateur, Windows ne donne pas de nom, seulement
/// des numéros, à convertir avec `Volume::path_of`.
#[derive(Clone, Copy, Debug)]
pub struct JournalRecord {
    pub file: u64,
    pub parent: u64,
    pub is_dir: bool,
    /// Créé, renommé ou déplacé, par opposition à un simple changement de contenu.
    pub moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Ram,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct DriveInfo {
    /// Chemin racine : `C:\`, ou `/home`.
    pub root: String,
    pub label: String,
    pub filesystem: String,
    pub kind: DriveKind,
    /// Lecteur dont les fichiers sont téléchargés à la demande.
    pub cloud: bool,
    /// Faux si le support n'est pas prêt (lecteur optique vide, clé retirée).
    pub ready: bool,
}

/// Les lecteurs virtuels de stockage en ligne imitent souvent un disque ordinaire ;
/// seul leur nom les trahit.
fn looks_like_cloud(label: &str) -> bool {
    let l = label.to_lowercase();
    ["google drive", "drive fs", "dropbox", "onedrive", "icloud", "pcloud", "box drive", "mega", "nextcloud", "tresorit", "sync.com"]
        .iter()
        .any(|n| l.contains(n))
}

/// Dossier de données de l'application (index, réglages, journal).
/// `DEEPSEARCH_DATA_DIR` le remplace : usage portable, ou essais qui ne doivent pas
/// toucher aux données réelles.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("DEEPSEARCH_DATA_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => system::default_data_dir(),
    }
}

/// Nom temporaire pour une écriture atomique à côté de `path`, unique même si deux
/// enregistrements du même fichier se chevauchent.
pub fn temp_sibling(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("tmp{}-{n}", std::process::id()))
}

/// Lance un programme sous surveillance : mémoire et sortie bornées, durée limitée,
/// aucune fenêtre, arrêt immédiat si `cancel` devient vrai. Renvoie sa sortie standard
/// s'il se termine normalement.
pub fn run_isolated(
    exe: &Path,
    args: &[&OsStr],
    timeout: Duration,
    memory: usize,
    max_output: usize,
    cancel: &(dyn Fn() -> bool + Sync),
) -> io::Result<Vec<u8>> {
    let mut command = Command::new(exe);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let leash = system::Leash::new(&mut command, memory)?;
    let mut child = command.spawn()?;
    if let Err(e) = leash.hold(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let mut stdout = child.stdout.take().ok_or_else(|| io::Error::other("sortie indisponible"))?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = (&mut stdout).take(max_output as u64).read_to_end(&mut out);
        // Vider le reste pour que le processus ne reste pas bloqué sur un tube plein.
        let _ = io::copy(&mut stdout, &mut io::sink());
        out
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let cancelled = cancel();
        if cancelled || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            drop(leash);
            let _ = reader.join();
            let (kind, why) = if cancelled {
                (io::ErrorKind::Interrupted, "annulé")
            } else {
                (io::ErrorKind::TimedOut, "délai dépassé")
            };
            return Err(io::Error::new(kind, why));
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    drop(leash);
    let out = reader.join().map_err(|_| io::Error::other("lecture interrompue"))?;
    if !status.success() {
        return Err(io::Error::other("échec du processus isolé"));
    }
    Ok(out)
}

/// Action sur un fichier, confiée au système.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellAction {
    /// Échoue avec `ShellError::NeedsConsent` si le fichier se révèle être un programme.
    Open,
    /// Ouvrir malgré l'avertissement.
    OpenAnyway,
    /// Ouvrir ce que l'on croit être un dossier, et rien d'autre : un programme a pu le remplacer.
    OpenFolder,
    OpenWith,
    Properties,
    Reveal,
    /// Montre la Corbeille ; le chemin ne sert pas.
    ShowBin,
}

/// Pourquoi une action n'a pas abouti.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellError {
    /// Seul le contenu a trahi un programme : c'est à l'utilisateur de décider.
    NeedsConsent,
    /// Il n'est plus à cet emplacement.
    Missing,
    Failed(String),
}

/// Séparateur d'un CSV : celui qu'attend le tableur, d'après les réglages régionaux.
pub fn csv_separator() -> char {
    let usual = if lang::is_french() { ';' } else { ',' };
    system::list_separator().filter(|c| matches!(c, ';' | ',')).unwrap_or(usual)
}

/// Façon de supprimer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// Vers la Corbeille, d'où tout peut revenir.
    Recycle,
    /// Pour de bon.
    Erase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoveError {
    /// La Corbeille ne peut pas le garder. Rien n'a été supprimé.
    NoBin,
    /// Il n'était déjà plus là.
    Missing,
    Failed(String),
}

/// Dossier dont le système ou la session ont besoin, ou qui en contient un.
fn is_vital(path: &Path) -> bool {
    let folded = |p: &Path| PathBuf::from(path_key(&p.to_string_lossy()).into_owned());
    let wanted = folded(path);
    let own = [data_dir()].into_iter().chain(user_folders().into_iter().map(|(_, p)| p));
    path.parent().is_none() || system::vital_folders().into_iter().chain(own).any(|p| folded(&p).starts_with(&wanted))
}

/// Un dossier n'a été vidé qu'en partie.
fn left_behind() -> &'static str {
    t!(
        "Une partie de ce dossier n'a pas pu être supprimée. Actualisez avec F5 pour voir ce qui reste.",
        "Part of this folder could not be deleted. Refresh with F5 to see what is left."
    )
}

fn refused(why: &str) -> RemoveError {
    RemoveError::Failed(why.to_owned())
}

/// Supprime un fichier, ou un dossier avec tout ce qu'il contient. Bloquant : à lancer hors du
/// fil d'interface. `is_dir` : ce que l'on croit supprimer ; s'il a été remplacé, rien n'est fait.
/// Renvoie ce qui s'est vraiment passé.
pub fn remove(how: Removal, path: &Path, is_dir: bool) -> Result<Removal, RemoveError> {
    // Un chemin relatif échapperait à la Corbeille.
    if !path.is_absolute() || is_vital(path) {
        return Err(RemoveError::Failed(tf!(
            "{SYSTEM} ou votre session ont besoin de ce dossier. Il n'a pas été supprimé.",
            "{SYSTEM} or your session needs this folder. It was not deleted."
        )));
    }
    // Le parcours ne suit aucun lien : s'il y en a un sur ce chemin, un dossier a été remplacé
    // depuis, et l'élément qu'on y trouverait n'est pas celui qui est affiché.
    let is_link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    if path.ancestors().skip(1).any(is_link) {
        return Err(refused(t!(
            "Un dossier de ce chemin mène ailleurs. Supprimez l'élément depuis son vrai emplacement.",
            "A folder on this path leads elsewhere. Delete the item from its real location."
        )));
    }
    let mut found = None;
    stat_entry(path, |raw| found = Some((raw.is_dir, raw.is_link, raw.size))).map_err(|e| system::removal_failure(&e))?;
    let (dir_now, is_link, size) = found.ok_or(RemoveError::Missing)?;
    if dir_now != is_dir {
        return Err(refused(t!(
            "Cet élément a changé depuis. Actualisez avec F5 avant de le supprimer.",
            "This item has changed since. Refresh with F5 before deleting it."
        )));
    }
    // Il partirait avec tout son contenu, qui n'est ni montré ni compté ici.
    if is_dir && !is_link && system::holds_volume(path) {
        return Err(refused(t!(
            "Un autre volume est monté dans ce dossier. Éjectez-le d'abord.",
            "Another volume is mounted in this folder. Eject it first."
        )));
    }
    match how {
        Removal::Recycle => system::recycle(path, is_dir && !is_link, size),
        Removal::Erase => {
            let exact = system::exact_path(path);
            let done = match (is_dir, is_link) {
                (false, _) => std::fs::remove_file(&exact),
                // Un lien vers un dossier part seul : ce qu'il montre est rangé ailleurs.
                (true, true) => std::fs::remove_dir(&exact),
                (true, false) => std::fs::remove_dir_all(&exact),
            };
            done.map(|()| Removal::Erase).map_err(|e| system::removal_failure(&e))
        }
    }
}

#[cfg(test)]
mod tests;
