//! Linux : énumération de dossiers, points de montage, bureau et Corbeille (freedesktop.org).
//!
//! Un nom de fichier y est une suite d'octets quelconques. Ceux qui ne sont pas de l'UTF-8, et
//! la barre inverse, qui sépare les dossiers dans l'index, y entrent sous la forme d'une
//! demi-paire isolée, `0xDC00 + octet`, qu'aucun texte valide ne produit : l'index garde alors
//! le nom exact à côté du nom lisible.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{File, Metadata};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;

use super::{
    DriveInfo, DriveKind, JournalRecord, JournalState, RawItem, Removal, RemoveError, ShellAction, ShellError, VolumeSpace,
    looks_like_cloud, refused,
};
use crate::engine::lexicon::{Kind, kind_of_ext};
use crate::lang::Both;
use crate::{t, tf};

/// Nom du système, tel qu'il se place dans une phrase.
pub const SYSTEM: &str = "Linux";
/// Le gestionnaire de fichiers, avec son article.
pub const FILE_MANAGER: Both = Both("le gestionnaire de fichiers", "the file manager");
/// Le nom anglais de la Corbeille.
pub const BIN: &str = "Trash";
/// Aucune commande commune à tous les bureaux ne demande avec quel programme ouvrir.
pub const CAN_OPEN_WITH: bool = false;

const ESCAPE: u16 = 0xDC00;
const ATTR_HIDDEN: u32 = 2;

// ---------------------------------------------------------------------------
// Chemins
// ---------------------------------------------------------------------------

fn push_name(name: &[u8], out: &mut Vec<u16>) {
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push(ESCAPE | b'\\' as u16),
                c => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
            }
        }
        out.extend(chunk.invalid().iter().map(|b| ESCAPE | *b as u16));
    }
}

/// Chemin sous la forme que garde l'index.
pub fn index_wide(path: &Path) -> Vec<u16> {
    let bytes = path.as_os_str().as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    for (i, name) in bytes.split(|b| *b == b'/').enumerate() {
        if i > 0 {
            out.push(b'\\' as u16);
        }
        push_name(name, &mut out);
    }
    out
}

/// Vrai chemin, ou vrai nom, tiré de l'index.
pub fn native_path(wide: &[u16]) -> PathBuf {
    let mut out: Vec<u8> = Vec::with_capacity(wide.len());
    for c in char::decode_utf16(wide.iter().copied()) {
        match c {
            Ok('\\') => out.push(b'/'),
            Ok(c) => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            Err(e) => match e.unpaired_surrogate() {
                s if s & 0xFF00 == ESCAPE => out.push(s as u8),
                _ => out.extend_from_slice("\u{FFFD}".as_bytes()),
            },
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Chemin de l'index tel qu'on l'écrit sur ce système.
pub fn native_text(text: String) -> String {
    text.replace('\\', "/")
}

/// Sous Linux, « Notes » et « notes » sont deux dossiers.
pub fn path_key(path: &str) -> Cow<'_, str> {
    Cow::Borrowed(path)
}

pub(crate) fn exact_path(path: &Path) -> PathBuf {
    path.to_owned()
}

// ---------------------------------------------------------------------------
// Points de montage
// ---------------------------------------------------------------------------

struct Mount {
    /// « majeur:mineur » du volume.
    device: String,
    /// Dossier du volume que montre ce montage : `/`, sauf pour un sous-volume ou un renvoi.
    shown: String,
    point: PathBuf,
    kind: String,
    /// Ce qui est monté : `/dev/sda2`. Plusieurs sous-volumes peuvent venir du même disque.
    source: String,
}

/// `\040` pour une espace : le noyau écrit ainsi ce qui gênerait la lecture.
fn unescape(field: &str) -> OsString {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = (bytes[i] == b'\\').then(|| field.get(i + 1..i + 4)).flatten().and_then(|o| u8::from_str_radix(o, 8).ok());
        out.push(octal.unwrap_or(bytes[i]));
        i += if octal.is_some() { 4 } else { 1 };
    }
    OsString::from_vec(out)
}

fn parse_mounts(table: &str) -> Vec<Mount> {
    let parse = |line: &str| {
        let (left, right) = line.split_once(" - ")?;
        let mut left = left.split(' ').skip(2);
        let (device, shown, point) = (left.next()?, left.next()?, left.next()?);
        let mut right = right.split(' ');
        let (kind, source) = (right.next()?, right.next()?);
        let own = str::to_owned;
        Some(Mount { device: own(device), shown: own(shown), point: unescape(point).into(), kind: own(kind), source: own(source) })
    };
    table.lines().filter_map(parse).collect()
}

fn mounts() -> Vec<Mount> {
    parse_mounts(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

/// Noms sous lesquels un autre volume est monté, par dossier. Le parcours ne les traverse
/// pas : chaque volume est un emplacement à part, et `/proc` ou `/sys` n'en sont pas.
type MountPoints = HashMap<PathBuf, HashSet<OsString>>;

fn mount_points() -> Arc<MountPoints> {
    const FRESH: Duration = Duration::from_secs(2);
    static KNOWN: Mutex<Option<(Instant, Arc<MountPoints>)>> = Mutex::new(None);
    let mut known = KNOWN.lock();
    if let Some((_, points)) = known.as_ref().filter(|(at, _)| at.elapsed() < FRESH) {
        return points.clone();
    }
    let mut points = MountPoints::new();
    for m in mounts() {
        if let (Some(parent), Some(name)) = (m.point.parent(), m.point.file_name()) {
            points.entry(parent.to_owned()).or_default().insert(name.to_owned());
        }
    }
    let points = Arc::new(points);
    *known = Some((Instant::now(), points.clone()));
    points
}

const LOCAL: &[&str] = &[
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "zfs", "bcachefs", "jfs", "nilfs2", "reiserfs", "ntfs", "ntfs3", "fuseblk",
    "vfat", "exfat", "hfsplus", "apfs",
];
const DISTANT: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "ceph", "davfs", "afs"];

/// Volumes à proposer : les disques, et ce qui vient du réseau. Ni les montages internes au
/// système, ni un même dossier montré une seconde fois.
fn choose_drives(mounts: Vec<Mount>) -> Vec<DriveInfo> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut drives = Vec::new();
    let mut mounts = mounts;
    mounts.sort_by_key(|m| m.point.as_os_str().len());
    for m in mounts {
        let text = m.point.to_string_lossy().into_owned();
        let under = |dir: &str| m.point.starts_with(dir);
        let is_root = text == "/";
        let removable = under("/media") || under("/run/media");
        let internal = ["/boot", "/efi", "/dev", "/proc", "/sys", "/snap", "/var/lib", "/var/snap", "/tmp"].iter().any(|d| under(d));
        if !is_root && (internal || (under("/run") && !removable)) {
            continue;
        }
        let distant = DISTANT.contains(&m.kind.as_str()) || (m.kind.starts_with("fuse.") && !is_root);
        // Un autre dossier du même disque, montré ici : ses fichiers sont déjà comptés là-bas.
        let is_view = m.shown != "/" && !matches!(m.kind.as_str(), "btrfs" | "zfs");
        if !is_root && !distant && (is_view || !LOCAL.contains(&m.kind.as_str())) {
            continue;
        }
        if !seen.insert((m.device, m.shown)) {
            continue;
        }
        let kind = match () {
            _ if distant => DriveKind::Network,
            _ if removable => DriveKind::Removable,
            _ => DriveKind::Fixed,
        };
        let cloud = distant || looks_like_cloud(&text);
        drives.push(DriveInfo { root: text, label: String::new(), filesystem: m.kind, kind, cloud, ready: true });
    }
    drives
}

pub fn list_drives() -> Vec<DriveInfo> {
    choose_drives(mounts())
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

/// Interroge le volume qui contient ce dossier. Peut attendre le disque.
pub fn volume_space(path: &Path) -> Option<VolumeSpace> {
    let name = c_path(path).ok()?;
    // SAFETY : structure C pure, valide une fois remplie de zéros.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY : `name` se termine par un zéro, et `stat` vit le temps de l'appel.
    if unsafe { libc::statvfs(name.as_ptr(), &raw mut stat) } != 0 {
        return None;
    }
    // Selon l'architecture, ces champs n'ont pas tous la même taille.
    #[allow(clippy::unnecessary_cast)]
    let (unit, total, free) = (stat.f_frsize as u64, stat.f_blocks as u64, stat.f_bavail as u64);
    let total = total.saturating_mul(unit);
    // Deux sous-volumes btrfs ont des numéros différents, mais viennent du même disque.
    let mount = mounts().into_iter().filter(|m| path.starts_with(&m.point)).max_by_key(|m| m.point.as_os_str().len());
    let device = match mount.filter(|m| m.source.starts_with('/')) {
        Some(m) => BuildHasherDefault::<DefaultHasher>::default().hash_one(m.source),
        None => std::fs::metadata(path).ok()?.dev(),
    };
    (total > 0).then_some(VolumeSpace { total, free: free.saturating_mul(unit).min(total), device })
}

/// Linux n'a pas de journal lisible des modifications d'un volume : un index enregistré est
/// remis à jour par un parcours.
pub struct Volume;

impl Volume {
    pub fn open(_: &Path) -> io::Result<Volume> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn journal_state(&self) -> io::Result<JournalState> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn read_journal(&self, _: u64, _: i64, _: impl FnMut(JournalRecord) -> bool) -> io::Result<i64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn path_of(&self, _: u64) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

// ---------------------------------------------------------------------------
// Dossiers et fichiers
// ---------------------------------------------------------------------------

/// Numéro commun aux noms d'un même fichier. Un numéro de fichier ne vaut que dans son volume :
/// seuls ceux qui ont plusieurs noms en reçoivent un, mêlé à celui du volume.
fn link_id(meta: &Metadata) -> u32 {
    if meta.nlink() < 2 || !meta.is_file() {
        return 0;
    }
    let mixed = (meta.ino() ^ meta.dev().rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mixed >> 32) as u32).max(1)
}

fn visit_entry(name: &OsStr, meta: Option<&Metadata>, is_dir: bool, is_link: bool, wide: &mut Vec<u16>, visit: &mut impl FnMut(&RawItem)) {
    wide.clear();
    push_name(name.as_bytes(), wide);
    let file = meta.filter(|m| m.is_file());
    visit(&RawItem {
        name: wide,
        attrs: if name.as_bytes().first() == Some(&b'.') { ATTR_HIDDEN } else { 0 },
        size: file.map_or(0, Metadata::len),
        mtime: meta.map_or(0, |m| m.mtime().clamp(0, u32::MAX as i64) as u32),
        is_dir,
        is_link,
        // Le noyau compte en blocs de 512 octets, quel que soit le volume.
        disk: file.map_or(0, |m| m.blocks().saturating_mul(512)),
        id: meta.map_or(0, link_id),
    });
}

/// Énumère un dossier, donné sous la forme de l'index.
pub fn list_dir(dir: &[u16], mut visit: impl FnMut(&RawItem)) -> io::Result<()> {
    let path = native_path(dir);
    let mounts = mount_points();
    let mounted = mounts.get(&path);
    let mut wide = Vec::new();
    for entry in std::fs::read_dir(&path)? {
        let entry = entry?;
        let name = entry.file_name();
        let meta = match entry.metadata() {
            Ok(meta) => Some(meta),
            // Disparu entre-temps.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => None,
        };
        let Some(kind) = meta.as_ref().map(Metadata::file_type).or_else(|| entry.file_type().ok()) else { continue };
        let is_link = kind.is_symlink() || mounted.is_some_and(|names| names.contains(&name));
        visit_entry(&name, meta.as_ref(), kind.is_dir(), is_link, &mut wide, &mut visit);
    }
    Ok(())
}

/// Métadonnées d'un seul chemin, comme les renvoie l'énumération.
pub fn stat_entry(path: &Path, mut visit: impl FnMut(&RawItem)) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    let name = path.file_name().unwrap_or(path.as_os_str());
    let is_mount = path.parent().is_some_and(|p| mount_points().get(p).is_some_and(|names| names.contains(name)));
    let kind = meta.file_type();
    visit_entry(name, Some(&meta), kind.is_dir(), kind.is_symlink() || is_mount, &mut Vec::new(), &mut visit);
    Ok(())
}

/// Ouvre un vrai fichier en lecture seule. Ouvrir un tube ou un périphérique pourrait attendre
/// sans fin, ou agir sur le matériel.
pub fn open_for_reading(path: &Path) -> io::Result<(File, u32)> {
    super::refuse_link(path)?;
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let flags = libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path)?;
    Ok((file, 0))
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

fn home() -> Option<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute())
}

/// Dossier désigné par une variable d'environnement, sinon à sa place habituelle.
fn xdg_dir(variable: &str, usual: &str) -> PathBuf {
    let set = std::env::var_os(variable).map(PathBuf::from).filter(|p| p.is_absolute());
    set.or_else(|| home().map(|h| h.join(usual))).unwrap_or_else(std::env::temp_dir)
}

pub(super) fn default_data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("deep-search")
}

/// Lit `user-dirs.dirs`, où le bureau note les dossiers personnels : `XDG_MUSIC_DIR="$HOME/Musique"`.
fn parse_user_dirs(text: &str, home: &Path) -> Vec<(&'static str, PathBuf)> {
    let key_of = |name: &str| match name {
        "XDG_DESKTOP_DIR" => Some("desktop"),
        "XDG_DOCUMENTS_DIR" => Some("documents"),
        "XDG_DOWNLOAD_DIR" => Some("downloads"),
        "XDG_PICTURES_DIR" => Some("pictures"),
        "XDG_MUSIC_DIR" => Some("music"),
        "XDG_VIDEOS_DIR" => Some("videos"),
        _ => None,
    };
    let parse = |line: &str| {
        let (name, value) = line.trim().split_once('=')?;
        let value = value.trim().trim_matches('"');
        let path = match value.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(value),
        };
        // Un dossier désactivé désigne le dossier personnel lui-même.
        let path: PathBuf = path.components().collect();
        (path.is_absolute() && path != home).then_some((key_of(name)?, path))
    };
    text.lines().filter_map(parse).collect()
}

/// Dossiers personnels, avec leur emplacement réel s'ils ont été déplacés.
pub fn user_folders() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = home() else { return Vec::new() };
    let config = xdg_dir("XDG_CONFIG_HOME", ".config").join("user-dirs.dirs");
    let mut found = parse_user_dirs(&std::fs::read_to_string(config).unwrap_or_default(), &home);
    let usual = [
        ("desktop", "Desktop"),
        ("documents", "Documents"),
        ("downloads", "Downloads"),
        ("pictures", "Pictures"),
        ("music", "Music"),
        ("videos", "Videos"),
    ];
    for (key, name) in usual {
        if !found.iter().any(|(k, _)| *k == key) {
            found.push((key, home.join(name)));
        }
    }
    found
}

/// Abaisse la priorité du fil courant, et celle de ses lectures en mode arrière-plan :
/// l'indexation ne gêne plus le reste de la machine.
pub fn lower_thread_priority(background: bool) {
    const IOPRIO_WHO_PROCESS: libc::c_int = 1;
    const IOPRIO_IDLE: libc::c_int = 3 << 13;
    // SAFETY : ces appels ne prennent que des entiers ; zéro désigne le fil courant.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, if background { 19 } else { 5 });
        if background {
            libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, IOPRIO_IDLE);
        }
    }
}

/// Aucun réglage commun à tous les bureaux ne le dit.
pub fn animations_enabled() -> bool {
    true
}

/// Le bureau est-il en français ?
pub fn speaks_french() -> bool {
    prefers_french(|name| std::env::var(name).ok())
}

/// `LANGUAGE`, une liste par ordre de préférence, passe devant les autres, sauf en langue « C ».
fn prefers_french(variable: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| variable(name).filter(|v| !v.is_empty());
    let Some(locale) = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set) else { return false };
    let code = |locale: &str| locale.split(['_', '.', '@']).next().unwrap_or_default().to_ascii_lowercase();
    if matches!(code(&locale).as_str(), "c" | "posix") {
        return false;
    }
    let wished = set("LANGUAGE").unwrap_or(locale);
    wished.split(':').map(code).find(|l| l == "fr" || l == "en").is_some_and(|l| l == "fr")
}

/// Le bureau n'en a pas : c'est la langue qui décide.
pub(super) fn list_separator() -> Option<char> {
    None
}

/// La barre de titre appartient au bureau, qui suit son propre thème.
pub fn style_title_bar(_: isize, _: bool, _: [u8; 4], _: [u8; 4]) {}

/// Borne la mémoire d'un processus et le tue, avec tous ceux qu'il a lancés, si l'application
/// disparaît ou cesse de s'y intéresser.
pub(super) struct Leash(AtomicI32);

impl Drop for Leash {
    fn drop(&mut self) {
        let group = self.0.load(Ordering::Relaxed);
        if group > 0 {
            // SAFETY : cet appel ne prend que des entiers. Le groupe est celui que `new` a créé.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
}

impl Leash {
    pub(super) fn new(command: &mut Command, memory: usize) -> io::Result<Leash> {
        let limit = libc::rlimit { rlim_cur: memory as libc::rlim_t, rlim_max: memory as libc::rlim_t };
        let bound = move || {
            // SAFETY : entre la copie du processus et son remplacement, seuls des appels directs
            // au noyau sont permis ; ceux-ci ne touchent à aucune mémoire partagée.
            let ok = unsafe {
                libc::setrlimit(libc::RLIMIT_AS, &raw const limit) == 0
                    && libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == 0
            };
            if ok { Ok(()) } else { Err(io::Error::last_os_error()) }
        };
        // SAFETY : `bound` respecte la règle ci-dessus.
        unsafe { command.pre_exec(bound) };
        command.process_group(0);
        Ok(Leash(AtomicI32::new(0)))
    }

    pub(super) fn hold(&self, child: &Child) -> io::Result<()> {
        self.0.store(child.id() as i32, Ordering::Relaxed);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bureau
// ---------------------------------------------------------------------------

/// Lance une commande du bureau. Certaines ne rendent la main qu'à la fermeture du programme
/// ouvert : passé un court délai, elles ont réussi.
fn run_desktop(command: &mut Command) -> io::Result<bool> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Sans personne pour l'attendre, il resterait dans la liste des processus.
    let _ = std::thread::Builder::new().name("attente".into()).spawn(move || child.wait());
    Ok(true)
}

/// Adresse `file://` d'un chemin. Tout ce qui n'est pas anodin y est codé, y compris la virgule,
/// qui séparerait deux éléments d'une liste.
fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.as_os_str().as_bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => out.push(*b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Demande au gestionnaire de fichiers, quel qu'il soit, de montrer un élément.
fn ask_file_manager(method: &str, path: &Path) -> bool {
    let mut command = Command::new("dbus-send");
    command.args(["--session", "--print-reply", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1"]);
    command.arg(format!("org.freedesktop.FileManager1.{method}"));
    command.arg(format!("array:string:{}", file_uri(path))).arg("string:");
    run_desktop(&mut command).unwrap_or(false)
}

/// Le bureau reconnaît un fichier sans extension connue à son contenu, et peut donc lancer un
/// programme dont le nom ne dit rien. Le droit d'exécution ne prouve rien : sur un disque
/// Windows, tous les fichiers l'ont.
fn looks_runnable(path: &Path) -> bool {
    let ext = path.extension().map_or_else(String::new, |e| e.to_string_lossy().to_lowercase());
    if kind_of_ext(&ext) != Kind::Other {
        return false;
    }
    let mut start = Vec::new();
    let read = open_for_reading(path).and_then(|(file, _)| file.take(4096).read_to_end(&mut start));
    let begins = |magic: &[u8]| start.starts_with(magic);
    read.is_ok() && (begins(b"\x7FELF") || begins(b"#!") || begins(b"MZ") || memchr::memmem::find(&start, b"[Desktop Entry]").is_some())
}

/// Aucune commande commune à tous les bureaux ne le dit : la liste du moteur fait foi.
pub fn is_dangerous_type(_: &str) -> bool {
    false
}

/// Exécute une action du bureau. Bloquant : à lancer hors du fil d'interface.
/// Aucune ligne de commande n'est construite : un nom de fichier ne peut rien injecter.
pub fn shell_action(action: ShellAction, path: &Path) -> Result<(), ShellError> {
    let failed = |why: &str| Err(ShellError::Failed(why.to_owned()));
    let open = |what: &OsStr| match run_desktop(Command::new("xdg-open").arg(what)) {
        Ok(true) => Ok(()),
        Ok(false) => failed(t!("Aucune application n'est associée à ce type de fichier.", "No app is associated with this type of file.")),
        Err(_) => failed(t!(
            "La commande xdg-open est introuvable. Installez le paquet xdg-utils.",
            "The xdg-open command was not found. Install the xdg-utils package."
        )),
    };
    if action == ShellAction::ShowBin {
        return open(OsStr::new("trash:///"));
    }
    // Un chemin relatif pourrait passer pour une option.
    if !path.is_absolute() || std::fs::symlink_metadata(path).is_err() {
        return Err(ShellError::Missing);
    }
    if action == ShellAction::OpenFolder {
        super::check_folder(path)?;
    }
    if action == ShellAction::Open && looks_runnable(path) {
        return Err(ShellError::NeedsConsent);
    }
    let parent = path.parent().unwrap_or(path);
    match action {
        ShellAction::Reveal if ask_file_manager("ShowItems", path) => Ok(()),
        ShellAction::Reveal => open(parent.as_os_str()),
        ShellAction::Properties if ask_file_manager("ShowItemProperties", path) => Ok(()),
        ShellAction::Properties => failed(t!(
            "Votre gestionnaire de fichiers ne sait pas montrer les propriétés.",
            "Your file manager cannot show properties."
        )),
        _ => open(path.as_os_str()),
    }
}

// ---------------------------------------------------------------------------
// Corbeille
// ---------------------------------------------------------------------------

pub(super) fn vital_folders() -> Vec<PathBuf> {
    let fixed = ["/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/opt", "/proc", "/root", "/run", "/sbin", "/srv", "/sys", "/usr", "/var"];
    fixed.iter().map(PathBuf::from).chain(home()).collect()
}

/// Un volume est-il monté dans ce dossier, à n'importe quelle profondeur ? Sans la liste des
/// montages, on ne peut pas l'exclure.
pub(super) fn holds_volume(path: &Path) -> bool {
    // Le noyau note les vrais chemins : un dossier atteint par un lien en a un autre.
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let mounts = mounts();
    mounts.is_empty() || mounts.iter().any(|m| m.point.starts_with(&real))
}

/// Dit à l'utilisateur pourquoi rien n'a été supprimé.
pub(super) fn removal_failure(err: &io::Error) -> RemoveError {
    refused(match err.kind() {
        io::ErrorKind::NotFound => return RemoveError::Missing,
        io::ErrorKind::PermissionDenied => t!(
            "Linux refuse de le supprimer : il ne vous appartient pas, ou il est protégé.",
            "Linux refuses to delete it: it does not belong to you, or it is protected."
        ),
        io::ErrorKind::ReadOnlyFilesystem => t!("Ce volume est en lecture seule.", "This volume is read-only."),
        io::ErrorKind::ResourceBusy => t!(
            "Un volume est monté à cet endroit, ou un programme s'en sert.",
            "A volume is mounted there, or a program is using it."
        ),
        io::ErrorKind::DirectoryNotEmpty => super::left_behind(),
        _ => return RemoveError::Failed(tf!("Linux n'a pas pu le supprimer : {err}", "Linux could not delete it: {err}")),
    })
}

/// Crée un dossier où personne d'autre que l'utilisateur ne peut lire.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Crée un fichier que lui seul peut lire : l'index dit le nom de tout ce qu'il possède.
pub fn create_private(path: &Path) -> io::Result<File> {
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    // Déjà là, il aurait gardé ses droits.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Vrai dossier, à nous, où personne d'autre ne peut écrire. Sur un volume partagé, quelqu'un
/// aurait pu mettre à sa place un lien vers ailleurs.
fn is_private(dir: &Path) -> bool {
    // SAFETY : cet appel ne prend aucun argument et n'échoue jamais.
    let user = unsafe { libc::getuid() };
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == user && m.permissions().mode() & 0o022 == 0)
}

/// La Corbeille d'un volume, et le dossier à partir duquel elle note les chemins ; aucun pour
/// celle du dossier personnel, qui les note en entier.
struct Trash {
    dir: PathBuf,
    top: Option<PathBuf>,
}

/// Un fichier part dans la Corbeille de son volume : il n'est jamais copié d'un disque à l'autre.
fn trash_for(path: &Path) -> io::Result<Trash> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let device = std::fs::symlink_metadata(parent)?.dev();
    let own = xdg_dir("XDG_DATA_HOME", ".local/share");
    let _ = create_private_dir(&own);
    if std::fs::metadata(&own).is_ok_and(|m| m.dev() == device) {
        return Ok(Trash { dir: own.join("Trash"), top: None });
    }
    let same = |p: &&Path| std::fs::metadata(p).is_ok_and(|m| m.dev() == device);
    let top = parent.ancestors().take_while(same).last().ok_or(io::ErrorKind::NotFound)?;
    // SAFETY : cet appel ne prend aucun argument et n'échoue jamais.
    let user = unsafe { libc::getuid() };
    // Une Corbeille commune doit être un vrai dossier où chacun ne touche qu'à ses fichiers.
    let shared = top.join(".Trash");
    let is_safe = std::fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0);
    if is_safe && create_private_dir(&shared.join(user.to_string())).is_ok() {
        return Ok(Trash { dir: shared.join(user.to_string()), top: Some(top.to_owned()) });
    }
    Ok(Trash { dir: top.join(format!(".Trash-{user}")), top: Some(top.to_owned()) })
}

/// Chemin noté dans la Corbeille : tout ce qui n'est pas anodin y est codé, sauf les `/`.
fn trash_note(path: &Path, top: Option<&Path>) -> String {
    let path = top.and_then(|t| path.strip_prefix(t).ok()).unwrap_or(path);
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::from(SystemTime::now()));
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        file_uri(path).trim_start_matches("file://"),
        now.year(),
        now.month() as u8,
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// Range un élément dans une Corbeille : d'abord la note qui permettra de le restaurer, puis
/// l'élément lui-même, sous un nom que personne d'autre n'a pris.
fn put_in(trash: &Trash, path: &Path) -> io::Result<()> {
    let (files, notes) = (trash.dir.join("files"), trash.dir.join("info"));
    create_private_dir(&files)?;
    create_private_dir(&notes)?;
    // Celle du dossier personnel peut avoir été déplacée par son propriétaire, avec un lien.
    if trash.top.is_some() && ![&trash.dir, &files, &notes].into_iter().all(|d| is_private(d)) {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    for n in 1..10_000 {
        let mut free = name.to_owned();
        if n > 1 {
            free.push(format!(".{n}"));
        }
        let mut noted = free.clone();
        noted.push(".trashinfo");
        let note = notes.join(noted);
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&note) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let place = files.join(&free);
        let moved = if std::fs::symlink_metadata(&place).is_ok() {
            // Un reste sans sa note : ne pas l'écraser.
            Err(io::ErrorKind::AlreadyExists.into())
        } else {
            file.write_all(trash_note(path, trash.top.as_deref()).as_bytes()).and_then(|()| std::fs::rename(path, &place))
        };
        match moved {
            Ok(()) => return Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(&note);
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Envoie à la Corbeille, si ce volume peut en avoir une.
pub(super) fn recycle(path: &Path, _is_folder: bool, _size: u64) -> Result<Removal, RemoveError> {
    let trash = trash_for(path).map_err(|e| removal_failure(&e))?;
    // Déjà dedans : l'y remettre ne ferait que changer son nom.
    if path.starts_with(&trash.dir) || trash.dir.starts_with(path) {
        return Err(RemoveError::NoBin);
    }
    match put_in(&trash, path) {
        Ok(()) => Ok(Removal::Recycle),
        // Le fichier est à nous mais la racine du volume ne l'est pas, ou le volume ne sait pas faire.
        Err(e) if create_private_dir(&trash.dir.join("files")).is_err() || e.kind() == io::ErrorKind::CrossesDevices => Err(RemoveError::NoBin),
        Err(e) => Err(removal_failure(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::playground;
    use super::*;

    #[test]
    fn the_language_follows_the_desktop() {
        let french = |vars: &[(&str, &str)]| prefers_french(|name| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned()));
        for vars in [
            &[("LANG", "fr_FR.UTF-8")][..],
            &[("LANG", "fr")],
            &[("LANG", "en_US.UTF-8"), ("LC_ALL", "fr_CA")],
            &[("LANG", "en_US.UTF-8"), ("LANGUAGE", "fr:en")],
            &[("LANG", "de_DE.UTF-8"), ("LANGUAGE", "de:fr:en")],
            &[("LC_ALL", ""), ("LANG", "fr_BE@euro")],
        ] {
            assert!(french(vars), "{vars:?}");
        }
        for vars in [
            &[][..],
            &[("LANG", "en_GB.UTF-8")],
            &[("LANG", "de_DE.UTF-8")],
            &[("LANG", "C.UTF-8"), ("LANGUAGE", "fr")],
            &[("LANG", "fr_FR.UTF-8"), ("LC_ALL", "POSIX")],
            &[("LANG", "fr_FR.UTF-8"), ("LANGUAGE", "en:fr")],
            &[("LANG", "fur_IT.UTF-8")],
        ] {
            assert!(!french(vars), "{vars:?}");
        }
    }

    #[test]
    fn any_file_name_survives_the_trip_through_the_index() {
        for name in [&b"/home/\xC3\xA9t\xC3\xA9/a.txt"[..], b"/", b"/x/caf\xE9.txt", b"/etc/dev-disk\\x2dlabel", b"/\xF0\x9F\x8E\x89/\xFF\xFE", b"/a//b"] {
            let path = PathBuf::from(OsString::from_vec(name.to_vec()));
            assert_eq!(native_path(&index_wide(&path)).as_os_str(), path.as_os_str());
        }
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(index_wide(Path::new("/home/été")), wide("\\home\\été"));
        assert_eq!(index_wide(Path::new("a\\b")), [b'a' as u16, 0xDC5C, b'b' as u16]);
        assert_eq!(native_text("\\usr\\bin".to_owned()), "/usr/bin");
    }

    const TABLE: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
23 22 0:21 / /proc rw,nosuid shared:5 - proc proc rw
24 22 0:22 / /sys rw,nosuid shared:6 - sysfs sysfs rw
30 22 259:1 / /boot/efi rw - vfat /dev/nvme0n1p1 rw
31 22 259:3 / /home rw - ext4 /dev/nvme0n1p3 rw
32 22 259:3 /moi/projets /srv/projets rw - ext4 /dev/nvme0n1p3 rw
33 22 8:1 / /run/media/moi/Cl\\303\\251\\040USB rw - exfat /dev/sda1 rw
34 22 7:1 / /snap/core/1 ro - squashfs /dev/loop1 ro
35 22 0:50 / /mnt/partage rw - cifs //serveur/partage rw
36 22 0:60 / /run/user/1000/doc rw - fuse.portal portal rw
37 22 0:61 / /home/moi/Distant rw - fuse.rclone distant: rw
ligne illisible";

    #[test]
    fn only_real_volumes_are_offered() {
        let drives = choose_drives(parse_mounts(TABLE));
        let list: Vec<(&str, DriveKind, bool)> = drives.iter().map(|d| (d.root.as_str(), d.kind, d.cloud)).collect();
        assert_eq!(
            list,
            [
                ("/", DriveKind::Fixed, false),
                ("/home", DriveKind::Fixed, false),
                ("/mnt/partage", DriveKind::Network, true),
                ("/home/moi/Distant", DriveKind::Network, true),
                ("/run/media/moi/Clé USB", DriveKind::Removable, false),
            ]
        );
        let btrfs = "1 0 0:30 /@ / rw - btrfs /dev/sda2 rw\n2 1 0:31 /@home /home rw - btrfs /dev/sda2 rw\n3 1 0:31 /@home /autre rw - btrfs /dev/sda2 rw";
        assert_eq!(choose_drives(parse_mounts(btrfs)).iter().map(|d| d.root.as_str()).collect::<Vec<_>>(), ["/", "/home"]);
    }

    #[test]
    fn the_real_system_is_described() {
        assert!(list_drives().iter().any(|d| d.root == "/"));
        let space = volume_space(Path::new("/")).unwrap();
        assert!(space.total > 0 && space.free <= space.total);
        let mut proc = None;
        list_dir(&index_wide(Path::new("/")), |i| {
            if String::from_utf16_lossy(i.name) == "proc" {
                proc = Some(i.is_link);
            }
        })
        .unwrap();
        assert_eq!(proc, Some(true), "un autre système de fichiers ne se traverse pas");
        // `/dev` contient toujours au moins `/dev/pts` ou `/dev/shm`.
        assert!(holds_volume(Path::new("/dev")) && holds_volume(Path::new("/")));
        let dir = playground("volume");
        assert!(!holds_volume(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn personal_folders_follow_the_desktop_settings() {
        let text = "# commentaire\nXDG_DESKTOP_DIR=\"$HOME/Bureau\"\nXDG_MUSIC_DIR=\"/donnees/Musique\"\nXDG_VIDEOS_DIR=\"$HOME/\"\nXDG_TEMPLATES_DIR=\"$HOME/x\"\n";
        let found = parse_user_dirs(text, Path::new("/home/moi"));
        assert_eq!(found, [("desktop", PathBuf::from("/home/moi/Bureau")), ("music", PathBuf::from("/donnees/Musique"))]);
    }

    #[test]
    fn sizes_links_and_hidden_files_are_reported() {
        let dir = playground("enumeration");
        std::fs::write(dir.join("plein.bin"), vec![1; 10_000]).unwrap();
        File::create(dir.join("creux.bin")).unwrap().set_len(50 << 20).unwrap();
        std::fs::hard_link(dir.join("plein.bin"), dir.join("jumeau.bin")).unwrap();
        std::os::unix::fs::symlink("/usr", dir.join("lien")).unwrap();
        std::fs::write(dir.join(".cache"), b"x").unwrap();
        let mut found = HashMap::new();
        list_dir(&index_wide(&dir), |i| {
            found.insert(String::from_utf16_lossy(i.name), (i.size, i.disk, i.id, i.is_dir, i.is_link, i.attrs));
        })
        .unwrap();
        assert_eq!(found.len(), 5);
        assert!(found["plein.bin"].0 == 10_000 && found["plein.bin"].1 >= 10_000);
        assert!(found["creux.bin"].0 == 50 << 20 && found["creux.bin"].1 < 1 << 20, "un fichier creux n'occupe presque rien");
        assert!(found["plein.bin"].2 != 0 && found["plein.bin"].2 == found["jumeau.bin"].2);
        assert_eq!(found["creux.bin"].2, 0);
        assert!(found["lien"].4 && !found["lien"].3 && found["lien"].0 == 0);
        assert_eq!(found[".cache"].5, ATTR_HIDDEN);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_real_files_are_opened_and_ours_stay_private() {
        let dir = playground("tube");
        let pipe = dir.join("tube");
        let name = c_path(&pipe).unwrap();
        // SAFETY : `name` se termine par un zéro.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(open_for_reading(&pipe).is_err());
        std::fs::write(dir.join("vrai.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("vrai.txt"), dir.join("lien.txt")).unwrap();
        assert!(open_for_reading(&dir.join("vrai.txt")).is_ok() && open_for_reading(&dir.join("lien.txt")).is_err());
        create_private(&dir.join("vrai.txt")).unwrap();
        assert_eq!(std::fs::metadata(dir.join("vrai.txt")).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_trash_keeps_everything_needed_to_restore() {
        let dir = playground("corbeille_linux");
        let trash = Trash { dir: dir.join("Trash"), top: None };
        let file = dir.join("été, 100 %.txt");
        for content in ["un", "deux"] {
            std::fs::write(&file, content).unwrap();
            put_in(&trash, &file).unwrap();
            assert!(!file.exists());
        }
        let kept = |name: &str| std::fs::read_to_string(dir.join("Trash/files").join(name)).unwrap();
        assert_eq!((kept("été, 100 %.txt").as_str(), kept("été, 100 %.txt.2").as_str()), ("un", "deux"));
        let note = std::fs::read_to_string(dir.join("Trash/info/été, 100 %.txt.trashinfo")).unwrap();
        assert!(note.starts_with("[Trash Info]\nPath=/") && note.contains("/%C3%A9t%C3%A9%2C%20100%20%25.txt\nDeletionDate=20"), "{note}");
        // Sur un volume partagé, une Corbeille qui mène ailleurs ne reçoit rien.
        let trap = dir.join(".Trash-piege");
        std::os::unix::fs::symlink(dir.join("Trash"), &trap).unwrap();
        std::fs::write(&file, "trois").unwrap();
        assert!(put_in(&Trash { dir: trap, top: Some(dir.clone()) }, &file).is_err() && file.exists());
        put_in(&Trash { dir: dir.join(".Trash-1"), top: Some(dir.clone()) }, &file).unwrap();
        // Relatif à la racine du volume quand la Corbeille n'est pas celle du dossier personnel.
        assert!(trash_note(Path::new("/mnt/cle/a/b.txt"), Some(Path::new("/mnt/cle"))).contains("\nPath=a/b.txt\n"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_program_is_recognised_without_its_extension() {
        let dir = playground("programme");
        for (name, content, runnable) in [
            ("outil", &b"#!/bin/sh\necho"[..], true),
            ("binaire.inconnu", b"\x7FELF\x02", true),
            ("lanceur.xyz", b"# x\n[Desktop Entry]\nExec=x", true),
            ("LISEZMOI", b"bonjour", false),
            ("notes.txt", b"#!/bin/sh", false),
        ] {
            std::fs::write(dir.join(name), content).unwrap();
            assert_eq!(looks_runnable(&dir.join(name)), runnable, "{name}");
        }
        assert_eq!(shell_action(ShellAction::Open, &dir.join("outil")), Err(ShellError::NeedsConsent));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_removed_through_a_link() {
        let dir = playground("lien_suppr");
        std::fs::create_dir_all(dir.join("vrai")).unwrap();
        std::fs::write(dir.join("vrai/garde.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("vrai"), dir.join("dossier")).unwrap();
        for how in [Removal::Erase, Removal::Recycle] {
            let refused = super::super::remove(how, &dir.join("dossier/garde.txt"), false);
            assert!(matches!(refused, Err(RemoveError::Failed(m)) if m.contains("ailleurs")));
        }
        assert!(dir.join("vrai/garde.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn addresses_cannot_be_mistaken_for_anything_else() {
        assert_eq!(file_uri(Path::new("/a b/c,d;$(x).txt")), "file:///a%20b/c%2Cd%3B%24%28x%29.txt");
    }
}
