//! Windows : énumération de dossiers, lecteurs, journal des volumes, Shell et Corbeille.

use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::rc::Rc;

use ::windows::Win32::Foundation::E_ABORT;
use ::windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use ::windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE,
    COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
    COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_E_SHARING_VIOLATION_SRC, FOF_ALLOWUNDO, FOF_NO_UI,
    FOF_WANTNUKEWARNING, FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_core::{HRESULT, PCWSTR, Ref, implement};
use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, INVALID_HANDLE_VALUE, MAX_PATH};
use windows_sys::Win32::Globalization::{GetLocaleInfoEx, GetUserDefaultUILanguage, LOCALE_SLIST};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN, FILE_ID_BOTH_DIR_INFO, FILE_ID_DESCRIPTOR,
    FILE_ID_DESCRIPTOR_0, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    FIND_FIRST_EX_LARGE_FETCH, FileIdBothDirectoryInfo, FileIdType, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetLogicalDrives, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING, OpenFileById, SYNCHRONIZE, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1, USN_JOURNAL_DATA_V0,
    USN_REASON_FILE_CREATE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows_sys::Win32::UI::Shell::{
    AssocIsDangerous,
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_Music,
    FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_SkyDrive, FOLDERID_Videos, FOLDERID_Windows, ILCreateFromPathW, ILFree, SEE_MASK_IDLIST,
    SEE_MASK_INVOKEIDLIST,
    SEE_MASK_NOASYNC, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, SHGetKnownFolderPath, SHOpenFolderAndSelectItems,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL, SystemParametersInfoW,
};
use windows_sys::core::GUID;

use super::{
    DriveInfo, DriveKind, JournalRecord, JournalState, RawItem, Removal, RemoveError, ShellAction, ShellError, VolumeSpace,
    estimated_disk, looks_like_cloud, refused,
};
use crate::lang::Both;
use crate::{t, tf};

/// Nom du système, tel qu'il se place dans une phrase.
pub const SYSTEM: &str = "Windows";
/// Le gestionnaire de fichiers, avec son article.
pub const FILE_MANAGER: Both = Both("l'Explorateur", "File Explorer");
/// Le nom anglais de la Corbeille.
pub const BIN: &str = "Recycle Bin";
/// Windows sait demander avec quel programme ouvrir un fichier.
pub const CAN_OPEN_WITH: bool = true;

/// Chemin sous la forme que garde l'index.
pub fn index_wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c }).collect()
}

/// Vrai chemin, ou vrai nom, tiré de l'index.
pub fn native_path(wide: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(wide))
}

/// Chemin de l'index tel qu'on l'écrit sur ce système.
pub fn native_text(text: String) -> String {
    text
}

/// Windows ignore la casse, mais pas les accents.
pub fn path_key(path: &str) -> Cow<'_, str> {
    Cow::Owned(path.to_lowercase())
}

/// Chemin que Windows ne réécrit pas : ni raccourci, ni privé du point qui le termine.
pub(crate) fn exact_path(path: &Path) -> PathBuf {
    native_path(&to_verbatim_wide(&path.as_os_str().encode_wide().collect::<Vec<u16>>()))
}

/// Ouvre en lecture seule, sans bloquer les autres programmes ni rappeler un fichier distant.
/// Renvoie aussi ses attributs : l'index peut dater, ils sont à revérifier au moment de lire.
pub fn open_for_reading(path: &Path) -> io::Result<(File, u32)> {
    super::refuse_link(path)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_NO_RECALL)
        .open(exact_path(path))?;
    let attrs = file.metadata()?.file_attributes();
    Ok((file, attrs))
}

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// Bit des étiquettes de lien (jonction, lien symbolique, point de montage).
/// Les fichiers OneDrive sont aussi des points d'analyse, mais on les parcourt :
/// leur étiquette n'a pas ce bit.
const REPARSE_NAME_SURROGATE: u32 = 0x2000_0000;

/// Encode un chemin en UTF-16 terminé par un zéro.
fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Préfixe un chemin UTF-16 pour dépasser la limite de 260 caractères.
fn to_verbatim_wide(path: &[u16]) -> Vec<u16> {
    let is_unc = path.len() >= 2 && path[0] == b'\\' as u16 && path[1] == b'\\' as u16;
    let is_verbatim = is_unc && path.len() >= 4 && path[2] == b'?' as u16;
    let mut out: Vec<u16> = Vec::with_capacity(path.len() + 10);
    if is_verbatim {
        out.extend_from_slice(path);
    } else if is_unc {
        out.extend(r"\\?\UNC\".encode_utf16());
        out.extend_from_slice(&path[2..]);
    } else {
        out.extend(r"\\?\".encode_utf16());
        out.extend_from_slice(path);
    }
    out
}

/// Numéro d'enregistrement tiré d'une référence de fichier NTFS. Les seize bits du haut y
/// comptent les réemplois et ne sont jamais nuls : d'autres systèmes de fichiers les laissent
/// à zéro, et leurs numéros ne disent rien des liens physiques.
fn record_number(reference: u64) -> u32 {
    if reference >> 48 == 0 { 0 } else { u32::try_from(reference & 0xFFFF_FFFF_FFFF).unwrap_or(0) }
}

fn filetime_to_unix(low: u32, high: u32) -> u32 {
    ticks_to_unix(((high as u64) << 32) | low as u64)
}

fn ticks_to_unix(ticks: u64) -> u32 {
    const TICKS_PER_SECOND: u64 = 10_000_000;
    const EPOCH_DIFF: u64 = 11_644_473_600;
    (ticks / TICKS_PER_SECOND).saturating_sub(EPOCH_DIFF).min(u32::MAX as u64) as u32
}

struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY : le handle vient de FindFirstFileExW et n'est fermé qu'ici.
        unsafe { FindClose(self.0) };
    }
}

const DIRECTORY: u32 = 0x10;
const REPARSE_POINT: u32 = 0x400;

fn is_dots(name: &[u16]) -> bool {
    name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16]
}

/// Tampon d'énumération, aligné comme l'exige Windows. La réserve de fin permet de lire
/// l'en-tête complet du dernier élément, même si son nom est très court.
const LIST_WORDS: usize = 8 * 1024;
const LIST_SPARE: usize = size_of::<FILE_ID_BOTH_DIR_INFO>().div_ceil(8);

/// Énumère un dossier. `dir` est son chemin UTF-16, sans zéro final.
pub fn list_dir(dir: &[u16], mut visit: impl FnMut(&RawItem)) -> io::Result<()> {
    match list_with_places(dir, &mut visit) {
        Some(done) => done,
        None => list_by_name(dir, visit),
    }
}

/// Énumère un dossier avec la place réelle et le numéro de chaque fichier. `None`, sans avoir
/// rien rendu, si ce système de fichiers ne sait pas les donner.
fn list_with_places(dir: &[u16], visit: &mut impl FnMut(&RawItem)) -> Option<io::Result<()>> {
    thread_local! {
        static BUFFER: std::cell::Cell<Vec<u64>> = const { std::cell::Cell::new(Vec::new()) };
    }
    const FINAL: [i32; 3] = [2, 3, 5]; // introuvable, chemin introuvable, accès refusé
    const NO_MORE_FILES: i32 = 18;

    let mut path = to_verbatim_wide(dir);
    if path.last() != Some(&(b'\\' as u16)) {
        path.push(b'\\' as u16);
    }
    path.push(0);
    // SAFETY : `path` se termine par un zéro et vit le temps de l'appel.
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            SHARE_ALL,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        let err = io::Error::last_os_error();
        return err.raw_os_error().is_some_and(|c| FINAL.contains(&c)).then_some(Err(err));
    }
    let handle = OwnedHandle(raw);

    // Repris à chaque dossier, et rendu à la fin : un appel imbriqué en aurait un autre.
    let mut buf = BUFFER.take();
    buf.resize(LIST_WORDS + LIST_SPARE, 0);
    let mut started = false;
    let outcome = loop {
        // SAFETY : la taille annoncée ne dépasse pas celle du tampon.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.0,
                FileIdBothDirectoryInfo,
                buf.as_mut_ptr().cast::<c_void>(),
                (LIST_WORDS * 8) as u32,
            )
        };
        if ok == FALSE {
            let err = io::Error::last_os_error();
            break match err.raw_os_error() {
                Some(NO_MORE_FILES) => Some(Ok(())),
                Some(code) if !started && !FINAL.contains(&code) => None,
                _ => Some(Err(err)),
            };
        }
        started = true;
        if !each_item(&buf, visit) {
            let why = t!("énumération illisible", "unreadable listing");
            break Some(Err(io::Error::new(io::ErrorKind::InvalidData, why)));
        }
    };
    BUFFER.set(buf);
    outcome
}

/// Parcourt un bloc d'éléments rempli par Windows. Faux s'il est mal formé : un pilote de
/// système de fichiers fautif ne doit pas faire lire hors du tampon.
fn each_item(buf: &[u64], visit: &mut impl FnMut(&RawItem)) -> bool {
    const HEADER: usize = size_of::<FILE_ID_BOTH_DIR_INFO>();
    let base = buf.as_ptr().cast::<u8>();
    let len = size_of_val(buf);
    let mut at = 0usize;
    loop {
        if !at.is_multiple_of(8) || at + HEADER > len {
            return false;
        }
        // SAFETY : l'en-tête tient dans le tampon, à une adresse alignée sur huit octets, et
        // cette structure C pure accepte n'importe quels octets.
        let info = unsafe { &*base.add(at).cast::<FILE_ID_BOTH_DIR_INFO>() };
        let name_at = at + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
        let name_len = info.FileNameLength as usize;
        if name_len > len - name_at {
            return false;
        }
        // SAFETY : le nom tient dans le tampon, et son décalage est pair.
        let name = unsafe { std::slice::from_raw_parts(base.add(name_at).cast::<u16>(), name_len / 2) };
        if !is_dots(name) && !name.is_empty() {
            let attrs = info.FileAttributes;
            let is_dir = attrs & DIRECTORY != 0;
            // Pour un point d'analyse, ce champ contient son étiquette.
            let is_link = attrs & REPARSE_POINT != 0 && info.EaSize & REPARSE_NAME_SURROGATE != 0;
            let size = if is_dir { 0 } else { info.EndOfFile.max(0) as u64 };
            visit(&RawItem {
                name,
                attrs,
                size,
                mtime: ticks_to_unix(info.LastWriteTime.max(0) as u64),
                is_dir,
                is_link,
                disk: if is_dir || is_link { 0 } else { info.AllocationSize.max(0) as u64 },
                id: if is_dir { 0 } else { record_number(info.FileId as u64) },
            });
        }
        if info.NextEntryOffset == 0 {
            return true;
        }
        at += info.NextEntryOffset as usize;
    }
}

/// Énumération que tous les systèmes de fichiers connaissent, sans la place occupée.
fn list_by_name(dir: &[u16], mut visit: impl FnMut(&RawItem)) -> io::Result<()> {
    let mut pattern = to_verbatim_wide(dir);
    if pattern.last() != Some(&(b'\\' as u16)) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    // SAFETY : WIN32_FIND_DATAW est une structure C pure, valide une fois remplie de zéros.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY : `pattern` se termine par un zéro et `data` vit le temps de l'appel.
    let raw = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast::<c_void>(),
            FindExSearchNameMatch,
            null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let handle = FindHandle(raw);

    loop {
        let name_len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..name_len];
        if !is_dots(name) && !name.is_empty() {
            let attrs = data.dwFileAttributes;
            let is_link = attrs & REPARSE_POINT != 0 && data.dwReserved0 & REPARSE_NAME_SURROGATE != 0;
            let is_dir = attrs & DIRECTORY != 0;
            let size = if is_dir { 0 } else { ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64 };
            visit(&RawItem {
                name,
                attrs,
                size,
                mtime: filetime_to_unix(data.ftLastWriteTime.dwLowDateTime, data.ftLastWriteTime.dwHighDateTime),
                is_dir,
                is_link,
                disk: if is_link { 0 } else { estimated_disk(size, attrs) },
                id: 0,
            });
        }
        // SAFETY : le handle est valide et `data` vit le temps de l'appel.
        if unsafe { FindNextFileW(handle.0, &raw mut data) } == FALSE {
            let err = io::Error::last_os_error();
            const ERROR_NO_MORE_FILES: i32 = 18;
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                return Ok(());
            }
            return Err(err);
        }
    }
}

/// Métadonnées d'un seul chemin, comme les renvoie l'énumération.
pub fn stat_entry(path: &Path, mut visit: impl FnMut(&RawItem)) -> io::Result<()> {
    let wide = to_verbatim_wide(&path.as_os_str().encode_wide().collect::<Vec<u16>>());
    let mut z = wide;
    z.push(0);
    // SAFETY : voir `list_dir`.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY : `z` se termine par un zéro et `data` vit le temps de l'appel.
    let raw = unsafe {
        FindFirstFileExW(
            z.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast::<c_void>(),
            FindExSearchNameMatch,
            null(),
            0,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let _handle = FindHandle(raw);
    let name_len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
    let attrs = data.dwFileAttributes;
    let is_dir = attrs & DIRECTORY != 0;
    let is_link = attrs & REPARSE_POINT != 0 && data.dwReserved0 & REPARSE_NAME_SURROGATE != 0;
    let size = if is_dir { 0 } else { ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64 };
    visit(&RawItem {
        name: &data.cFileName[..name_len],
        attrs,
        size,
        mtime: filetime_to_unix(data.ftLastWriteTime.dwLowDateTime, data.ftLastWriteTime.dwHighDateTime),
        is_dir,
        is_link,
        disk: if is_link { 0 } else { estimated_disk(size, attrs) },
        id: 0,
    });
    Ok(())
}

/// Interroge le volume qui contient ce dossier. Peut attendre le disque.
pub fn volume_space(path: &Path) -> Option<VolumeSpace> {
    let wide = to_wide(path.as_os_str());
    let (mut total, mut free) = (0u64, 0u64);
    // SAFETY : `wide` se termine par un zéro, et les deux compteurs vivent le temps de l'appel.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), null_mut(), &raw mut total, &raw mut free) };
    // Une lettre par volume : elle suffit à les distinguer.
    let device = wide.first().map_or(0, |c| *c as u64);
    (ok != FALSE && total > 0).then_some(VolumeSpace { total, free: free.min(total), device })
}

/// Handle fermé avec son propriétaire.
struct OwnedHandle(HANDLE);

// SAFETY : un handle du noyau s'utilise depuis n'importe quel fil.
unsafe impl Send for OwnedHandle {}
// SAFETY : les appels faits avec ce handle ne modifient aucun état partagé de ce programme.
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY : le handle a été ouvert par ce module et n'est fermé qu'ici.
        unsafe { CloseHandle(self.0) };
    }
}

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Ouvre un volume ou un dossier sans aucun droit de lecture sur son contenu.
fn open_handle(path: &OsStr, access: u32, flags: u32) -> io::Result<OwnedHandle> {
    let wide = to_wide(path);
    // SAFETY : `wide` se termine par un zéro et vit le temps de l'appel.
    let raw = unsafe { CreateFileW(wide.as_ptr(), access, SHARE_ALL, null(), OPEN_EXISTING, flags, null_mut()) };
    if raw == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(OwnedHandle(raw)) }
}

/// Chemin actuel d'un fichier ouvert, sans le préfixe `\\?\`.
fn final_path(handle: &OwnedHandle) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY : la taille annoncée est celle du tampon.
        let len = unsafe { GetFinalPathNameByHandleW(handle.0, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len <= buf.len() {
            let wide = &buf[..len];
            let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
            let is_drive = wide.starts_with(&prefix) && wide.get(5) == Some(&(b':' as u16));
            let path = if is_drive { &wide[prefix.len()..] } else { wide };
            return Ok(PathBuf::from(OsString::from_wide(path)));
        }
        buf.resize(len + 1, 0);
    }
}

/// Volume NTFS dont on lit le journal, sans droits d'administrateur.
pub struct Volume {
    journal: OwnedHandle,
    root: OwnedHandle,
}

impl Volume {
    /// Ouvre le volume qui contient `path`. Échoue s'il n'a pas de journal (FAT, réseau),
    /// ou si `path` n'est qu'un autre nom pour un dossier situé ailleurs : les chemins du
    /// journal ne correspondraient pas.
    pub fn open(path: &Path) -> io::Result<Volume> {
        let unsupported = || io::Error::from(io::ErrorKind::Unsupported);
        let text = path.to_str().ok_or_else(unsupported)?;
        let drive = text.get(..2).filter(|d| d.as_bytes()[0].is_ascii_alphabetic() && d.ends_with(':'));
        let drive = drive.ok_or_else(unsupported)?;
        let folder = open_handle(path.as_os_str(), 0, FILE_FLAG_BACKUP_SEMANTICS)?;
        let real = final_path(&folder)?;
        let plain = |p: &str| p.trim_end_matches('\\').to_lowercase();
        if real.to_str().map(plain) != Some(plain(text)) {
            return Err(unsupported());
        }
        let root = open_handle(OsStr::new(&format!("{drive}\\")), 0, FILE_FLAG_BACKUP_SEMANTICS)?;
        let journal = open_handle(OsStr::new(&format!(r"\\.\{drive}")), FILE_TRAVERSE | SYNCHRONIZE, 0)?;
        Ok(Volume { journal, root })
    }

    pub fn journal_state(&self) -> io::Result<JournalState> {
        let mut data = USN_JOURNAL_DATA_V0::default();
        let mut got = 0u32;
        // SAFETY : le tampon de sortie est `data`, dont la taille est exacte.
        let ok = unsafe {
            DeviceIoControl(
                self.journal.0,
                FSCTL_QUERY_USN_JOURNAL,
                null(),
                0,
                (&raw mut data).cast::<c_void>(),
                size_of::<USN_JOURNAL_DATA_V0>() as u32,
                &raw mut got,
                null_mut(),
            )
        };
        if ok == FALSE || (got as usize) < size_of::<USN_JOURNAL_DATA_V0>() {
            return Err(io::Error::last_os_error());
        }
        Ok(JournalState { id: data.UsnJournalID, first: data.FirstUsn.max(data.LowestValidUsn), next: data.NextUsn })
    }

    /// Lit les changements depuis `from` et renvoie la position atteinte. `visit` renvoie
    /// faux pour s'arrêter là.
    pub fn read_journal(
        &self,
        journal: u64,
        from: i64,
        mut visit: impl FnMut(JournalRecord) -> bool,
    ) -> io::Result<i64> {
        // Un tampon de mots de 64 bits garantit l'alignement voulu par Windows.
        let mut buf = vec![0u64; 128 * 1024];
        let mut at = from;
        loop {
            let ask = READ_USN_JOURNAL_DATA_V1 {
                StartUsn: at,
                ReasonMask: u32::MAX,
                UsnJournalID: journal,
                MinMajorVersion: 2,
                MaxMajorVersion: 2,
                ..Default::default()
            };
            let mut got = 0u32;
            // SAFETY : les deux tampons vivent le temps de l'appel et leurs tailles sont exactes.
            let ok = unsafe {
                DeviceIoControl(
                    self.journal.0,
                    FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                    (&raw const ask).cast::<c_void>(),
                    size_of::<READ_USN_JOURNAL_DATA_V1>() as u32,
                    buf.as_mut_ptr().cast::<c_void>(),
                    size_of_val(buf.as_slice()) as u32,
                    &raw mut got,
                    null_mut(),
                )
            };
            if ok == FALSE {
                return Err(io::Error::last_os_error());
            }
            let words = &buf[..(got as usize / 8).min(buf.len())];
            let Some((&next, records)) = words.split_first() else { return Ok(at) };
            let next = next as i64;
            if !visit_records(records, &mut visit) || records.is_empty() || next <= at {
                return Ok(next.max(at));
            }
            at = next;
        }
    }

    /// Chemin actuel d'un dossier, d'après son numéro. Échoue s'il n'existe plus.
    pub fn path_of(&self, file: u64) -> io::Result<PathBuf> {
        let id = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: file as i64 },
        };
        // Sans accès aux données, et sans suivre les liens : ouvrir ainsi ne télécharge rien.
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        // SAFETY : `id` vit le temps de l'appel et sa taille est exacte.
        let raw = unsafe { OpenFileById(self.root.0, &raw const id, 0, SHARE_ALL, null(), flags) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        final_path(&OwnedHandle(raw))
    }
}

/// Décode un bloc d'enregistrements du journal (`USN_RECORD_V2`, alignés sur 8 octets).
/// Un bloc incohérent s'arrête à la première anomalie, sans jamais lire hors limites.
fn visit_records(words: &[u64], visit: &mut impl FnMut(JournalRecord) -> bool) -> bool {
    const DIRECTORY: u64 = 0x10;
    const HEADER_WORDS: usize = 7;
    const MOVED: u64 =
        (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME | USN_REASON_RENAME_OLD_NAME) as u64;
    let mut at = 0;
    while let Some(r) = words.get(at..at + HEADER_WORDS) {
        let (len, major) = ((r[0] & 0xFFFF_FFFF) as usize, (r[0] >> 32) & 0xFFFF);
        if len < HEADER_WORDS * 8 || !len.is_multiple_of(8) {
            break;
        }
        if major == 2 {
            let (reason, attributes) = (r[5] & 0xFFFF_FFFF, r[6] >> 32);
            let is_dir = attributes & DIRECTORY != 0;
            if !visit(JournalRecord { file: r[1], parent: r[2], is_dir, moved: reason & MOVED != 0 }) {
                return false;
            }
        }
        at += len / 8;
    }
    true
}

fn wide_buf_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Liste les lecteurs, sans jamais afficher de boîte « insérez un disque ».
pub fn list_drives() -> Vec<DriveInfo> {
    // SAFETY : ces appels ne prennent aucun pointeur et n'échouent pas.
    let mask = unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS);
        GetLogicalDrives()
    };
    let mut drives = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i) as char);
        let wide = to_wide(OsStr::new(&root));
        // SAFETY : `wide` se termine par un zéro.
        let kind = match unsafe { GetDriveTypeW(wide.as_ptr()) } {
            DRIVE_FIXED => DriveKind::Fixed,
            DRIVE_REMOVABLE => DriveKind::Removable,
            DRIVE_REMOTE => DriveKind::Network,
            DRIVE_CDROM => DriveKind::Optical,
            DRIVE_RAMDISK => DriveKind::Ram,
            _ => DriveKind::Unknown,
        };
        let mut label = [0u16; 261];
        let mut fs = [0u16; 261];
        // Interroger un lecteur réseau injoignable peut bloquer de longues secondes.
        // SAFETY : les tampons vivent le temps de l'appel et leurs tailles sont exactes.
        let ready = kind == DriveKind::Network
            || unsafe {
                GetVolumeInformationW(
                    wide.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    fs.as_mut_ptr(),
                    fs.len() as u32,
                )
            } != FALSE;
        let label = wide_buf_to_string(&label);
        let cloud = kind == DriveKind::Network || looks_like_cloud(&label);
        drives.push(DriveInfo { root, label, filesystem: wide_buf_to_string(&fs), kind, cloud, ready });
    }
    drives
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut out: *mut u16 = null_mut();
    // SAFETY : `id` est un GUID valide ; `out` reçoit une chaîne à libérer avec CoTaskMemFree.
    let hr = unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut out) };
    if hr != 0 || out.is_null() {
        return None;
    }
    // SAFETY : en cas de succès, `out` pointe vers une chaîne terminée par un zéro.
    let path = unsafe {
        let mut len = 0;
        while *out.add(len) != 0 {
            len += 1;
        }
        OsString::from_wide(std::slice::from_raw_parts(out, len))
    };
    // SAFETY : la chaîne a été allouée par SHGetKnownFolderPath.
    unsafe { CoTaskMemFree(out.cast::<c_void>()) };
    Some(PathBuf::from(path))
}

pub(super) fn default_data_dir() -> PathBuf {
    let base = known_folder(&FOLDERID_LocalAppData)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    base.join("DeepSearch")
}

/// Dossiers personnels, avec leur emplacement réel s'ils ont été déplacés.
pub fn user_folders() -> Vec<(&'static str, PathBuf)> {
    let list: [(&'static str, &GUID); 7] = [
        ("desktop", &FOLDERID_Desktop),
        ("documents", &FOLDERID_Documents),
        ("downloads", &FOLDERID_Downloads),
        ("pictures", &FOLDERID_Pictures),
        ("music", &FOLDERID_Music),
        ("videos", &FOLDERID_Videos),
        ("onedrive", &FOLDERID_SkyDrive),
    ];
    list.into_iter().filter_map(|(name, id)| known_folder(id).map(|p| (name, p))).collect()
}

/// Abaisse la priorité du fil courant. En mode arrière-plan, Windows réduit aussi
/// sa priorité disque : l'indexation ne gêne plus le reste de la machine.
pub fn lower_thread_priority(background: bool) {
    // SAFETY : GetCurrentThread renvoie un pseudo-handle toujours valide.
    unsafe {
        let priority = if background { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_PRIORITY_BELOW_NORMAL };
        SetThreadPriority(GetCurrentThread(), priority);
    }
}

/// Windows est-il affiché en français, quel que soit le pays ?
pub fn speaks_french() -> bool {
    const PRIMARY: u16 = 0x3FF;
    const FRENCH: u16 = 0x0C;
    // SAFETY : cet appel ne prend aucun argument et n'échoue jamais.
    unsafe { GetUserDefaultUILanguage() & PRIMARY == FRENCH }
}

/// Séparateur de liste des réglages régionaux.
pub(super) fn list_separator() -> Option<char> {
    let mut text = [0u16; 4];
    // SAFETY : la taille annoncée est celle du tampon ; un nom nul désigne les réglages de l'utilisateur.
    let len = unsafe { GetLocaleInfoEx(null(), LOCALE_SLIST, text.as_mut_ptr(), text.len() as i32) };
    // Le zéro final est compté : un seul caractère en donne deux.
    if len == 2 { char::from_u32(text[0] as u32) } else { None }
}

/// Faux si l'utilisateur a désactivé les animations de Windows.
pub fn animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    // SAFETY : le pointeur désigne un BOOL local, comme l'exige cette action.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast::<c_void>(), 0)
    };
    ok == FALSE || enabled != 0
}

/// Accorde la barre de titre de Windows au thème de l'application. Sans effet avant
/// Windows 11 : l'appel échoue simplement et la barre garde sa couleur.
pub fn style_title_bar(hwnd: isize, dark: bool, bg: [u8; 4], text: [u8; 4]) {
    let colorref = |c: [u8; 4]| (c[0] as u32) | ((c[1] as u32) << 8) | ((c[2] as u32) << 16);
    let dark_flag: i32 = dark.into();
    let caption = colorref(bg);
    let title = colorref(text);
    let window = hwnd as *mut c_void;
    // SAFETY : `window` est la fenêtre vivante de l'application et chaque pointeur
    // désigne une variable locale de la taille annoncée.
    unsafe {
        DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&raw const dark_flag).cast(), 4);
        DwmSetWindowAttribute(window, DWMWA_CAPTION_COLOR as u32, (&raw const caption).cast(), 4);
        DwmSetWindowAttribute(window, DWMWA_TEXT_COLOR as u32, (&raw const title).cast(), 4);
    }
}

/// Borne la mémoire d'un processus et le tue si l'application disparaît.
pub(super) struct Leash(JobHandle);

impl Leash {
    pub(super) fn new(command: &mut Command, memory: usize) -> io::Result<Leash> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        limited_job(memory).map(Leash)
    }

    pub(super) fn hold(&self, child: &Child) -> io::Result<()> {
        // SAFETY : les deux handles sont valides ; le Job survit au processus.
        let assigned = unsafe { AssignProcessToJobObject(self.0.0, child.as_raw_handle().cast()) };
        if assigned == FALSE { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

/// Handle de Job : sa fermeture tue le processus qui y est rattaché.
struct JobHandle(HANDLE);

impl Drop for JobHandle {
    fn drop(&mut self) {
        // SAFETY : le handle vient de CreateJobObjectW et n'est fermé qu'ici.
        unsafe { CloseHandle(self.0) };
    }
}

/// Crée un Job qui borne la mémoire et tue ses processus à la fermeture.
fn limited_job(memory: usize) -> io::Result<JobHandle> {
    // SAFETY : aucun attribut ni nom : c'est une création anonyme.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = JobHandle(raw);
    // SAFETY : structure C pure, valide une fois remplie de zéros.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    info.ProcessMemoryLimit = memory;
    // SAFETY : le pointeur et la taille décrivent exactement `info`.
    let ok = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast::<c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Aucune erreur à montrer si l'utilisateur a lui-même renoncé.
fn error_for(err: io::Error, path: &Path) -> Option<ShellError> {
    let too_long = path.as_os_str().len() >= MAX_PATH as usize;
    Some(ShellError::Failed(match err.raw_os_error() {
        Some(2 | 3) => return Some(ShellError::Missing),
        Some(1223) => return None,
        Some(5) => t!("Windows refuse l'accès à ce fichier.", "Windows denies access to this file.").to_owned(),
        Some(1155) => t!(
            "Aucune application n'est associée à ce type de fichier. Utilisez « Ouvrir avec ».",
            "No app is associated with this type of file. Use “Open with”."
        )
        .to_owned(),
        _ if too_long => t!(
            "Ce chemin dépasse la longueur que l'Explorateur sait ouvrir. Affichez le dossier parent.",
            "This path is longer than File Explorer can open. Show the parent folder instead."
        )
        .to_owned(),
        _ => tf!("Windows n'a pas pu ouvrir ce fichier : {err}", "Windows could not open this file: {err}"),
    }))
}

/// Exécute une action du Shell. Bloquant : à lancer hors du fil d'interface.
/// Aucune ligne de commande n'est construite : un nom de fichier ne peut rien injecter.
pub fn shell_action(action: ShellAction, path: &Path) -> Result<(), ShellError> {
    // Il ouvrirait le voisin sans point, peut-être un programme, à la place du fichier choisi.
    if action != ShellAction::ShowBin && is_rewritten(path) {
        return Err(ShellError::Failed(
            t!(
                "Windows ne sait pas ouvrir un nom qui finit par un point ou une espace.",
                "Windows cannot open a name that ends with a dot or a space."
            )
            .to_owned(),
        ));
    }
    if action == ShellAction::OpenFolder {
        super::check_folder(path)?;
    }
    // SAFETY : COM est initialisé puis libéré sur ce même fil, à la fin de la fonction.
    let com = unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
    let result = match action {
        ShellAction::Reveal => reveal(path),
        ShellAction::Open | ShellAction::OpenAnyway | ShellAction::OpenFolder => execute(path, None),
        ShellAction::OpenWith => execute(path, Some("openas")),
        ShellAction::Properties => execute(path, Some("properties")),
        ShellAction::ShowBin => execute_named("shell:RecycleBinFolder"),
    };
    if com >= 0 {
        // SAFETY : équilibre le CoInitializeEx réussi ci-dessus.
        unsafe { CoUninitialize() };
    }
    result.or_else(|e| error_for(e, path).map_or(Ok(()), Err))
}

/// Identifiant d'un élément pour le Shell. Contrairement à un nom, il ne se réinterprète pas.
struct ItemId(*mut ITEMIDLIST);

impl ItemId {
    fn of(path: &Path) -> io::Result<ItemId> {
        // L'absence se dit mieux ainsi que par le code qu'en donne le Shell.
        stat_entry(path, |_| {})?;
        let wide = to_wide(path.as_os_str());
        // SAFETY : `wide` se termine par un zéro.
        let id = unsafe { ILCreateFromPathW(wide.as_ptr()) };
        if id.is_null() { Err(io::Error::last_os_error()) } else { Ok(ItemId(id)) }
    }
}

impl Drop for ItemId {
    fn drop(&mut self) {
        // SAFETY : l'identifiant vient de ILCreateFromPathW et n'est libéré qu'ici.
        unsafe { ILFree(self.0) };
    }
}

/// Exécute une action sur un élément désigné par son identifiant. Par son nom, « photos » pourrait
/// lancer « photos.exe », rangé à côté : Windows complète lui-même les noms sans extension.
fn execute(path: &Path, verb: Option<&str>) -> io::Result<()> {
    let item = ItemId::of(path)?;
    let verb_w = verb.map(|v| to_wide(OsStr::new(v)));
    let dir = path.parent().map(|p| to_wide(p.as_os_str()));
    // SAFETY : SHELLEXECUTEINFOW est une structure C pure, valide une fois remplie de zéros.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.fMask |= if verb == Some("properties") { SEE_MASK_INVOKEIDLIST } else { SEE_MASK_IDLIST };
    info.lpVerb = verb_w.as_ref().map_or(null(), |v| v.as_ptr());
    info.lpIDList = item.0.cast::<c_void>();
    info.lpDirectory = dir.as_ref().map_or(null(), |d| d.as_ptr());
    info.nShow = SW_SHOWNORMAL;
    // SAFETY : les pointeurs référencent des tampons locaux terminés par un zéro, et `item`.
    if unsafe { ShellExecuteExW(&raw mut info) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Ouvre un emplacement du Shell. Seulement pour un nom écrit dans ce programme.
fn execute_named(name: &'static str) -> io::Result<()> {
    let file = to_wide(OsStr::new(name));
    // SAFETY : SHELLEXECUTEINFOW est une structure C pure, valide une fois remplie de zéros.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpFile = file.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // SAFETY : `file` se termine par un zéro et vit le temps de l'appel.
    if unsafe { ShellExecuteExW(&raw mut info) } == FALSE { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn reveal(path: &Path) -> io::Result<()> {
    let item = ItemId::of(path)?;
    // SAFETY : l'identifiant est valide ; aucun élément enfant n'est transmis.
    let hr = unsafe { SHOpenFolderAndSelectItems(item.0, 0, null(), 0) };
    if hr < 0 {
        return Err(io::Error::from_raw_os_error(hr & 0xFFFF));
    }
    Ok(())
}

pub(super) fn vital_folders() -> Vec<PathBuf> {
    let list = [&FOLDERID_Windows, &FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86, &FOLDERID_ProgramData, &FOLDERID_Profile];
    list.into_iter().filter_map(known_folder).collect()
}

/// Sous Windows, un volume monté dans un dossier est un lien : il ne se traverse pas.
pub(super) fn holds_volume(_: &Path) -> bool {
    false
}

/// Dit à l'utilisateur pourquoi rien n'a été supprimé.
pub(super) fn removal_failure(err: &io::Error) -> RemoveError {
    failure_message(err.raw_os_error().unwrap_or(0), err)
}

fn failure_message(code: i32, detail: &dyn std::fmt::Display) -> RemoveError {
    refused(match code {
        2 | 3 => return RemoveError::Missing,
        5 => t!(
            "Windows refuse de le supprimer : il est protégé, ou un programme s'en sert.",
            "Windows refuses to delete it: it is protected, or a program is using it."
        ),
        32 | 33 => t!("Un programme s'en sert. Fermez-le, puis réessayez.", "A program is using it. Close that program, then try again."),
        145 => super::left_behind(),
        _ => return RemoveError::Failed(tf!("Windows n'a pas pu le supprimer : {detail}", "Windows could not delete it: {detail}")),
    })
}

/// Ce que la Corbeille de ce volume peut contenir, en octets. `None` si elle est désactivée.
/// Un fichier plus gros serait effacé pour de bon par Windows, qui annoncerait un succès.
fn bin_capacity(path: &Path) -> Option<u64> {
    const MB: u64 = 1 << 20;
    let wide = to_wide(path.as_os_str());
    let mut mount = [0u16; 1024];
    let mut volume = [0u16; 64];
    // SAFETY : les tampons vivent le temps des appels, et leur vraie taille est annoncée.
    let named = unsafe {
        GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) != FALSE
            && GetVolumeNameForVolumeMountPointW(mount.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) != FALSE
    };
    if named {
        let volume = wide_buf_to_string(&volume);
        let id = volume.trim_start_matches(r"\\?\Volume").trim_end_matches('\\');
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{id}");
        if user_setting(&key, "NukeOnDelete") == Some(1) {
            return None;
        }
        if let Some(capacity) = user_setting(&key, "MaxCapacity") {
            return Some(capacity as u64 * MB);
        }
    }
    // Jamais servie sur ce volume : la part que Windows lui donnera, un dixième des quarante
    // premiers gigaoctets et un vingtième du reste.
    let total = volume_space(Path::new(&wide_buf_to_string(&mount)))?.total;
    let first = total.min(40 << 30);
    Some(first / 10 + (total - first) / 20)
}

fn user_setting(key: &str, name: &str) -> Option<u32> {
    let (key, name) = (to_wide(OsStr::new(key)), to_wide(OsStr::new(name)));
    let (mut value, mut len) = (0u32, 4u32);
    // SAFETY : les deux noms se terminent par un zéro ; `value` a la taille annoncée.
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut value).cast(), &raw mut len)
    };
    (status == 0).then_some(value)
}

/// Taille d'un dossier, sans suivre les liens. S'arrête dès que `limit` est atteint.
fn size_up_to(path: &Path, limit: u64) -> u64 {
    let mut total = 0u64;
    let mut todo: Vec<Vec<u16>> = vec![path.as_os_str().encode_wide().collect()];
    while let Some(dir) = todo.pop().filter(|_| total < limit) {
        // Un dossier illisible ne pourra pas être supprimé non plus : Windows le dira.
        let _ = list_dir(&to_verbatim_wide(&dir), |raw| {
            total += raw.size;
            if raw.is_dir && !raw.is_link {
                let mut inside = dir.clone();
                inside.push(b'\\' as u16);
                inside.extend_from_slice(raw.name);
                todo.push(inside);
            }
        });
    }
    total
}

/// Arrête la suppression quand le volume n'a pas de Corbeille, et retient ce que Windows a fait.
#[implement(IFileOperationProgressSink)]
struct OnlyToBin {
    refused: Rc<Cell<bool>>,
    outcome: Rc<Cell<HRESULT>>,
    kept: Rc<Cell<bool>>,
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for OnlyToBin_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> windows_core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        self.refused.set(true);
        Err(E_ABORT.into())
    }
    fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, hr: HRESULT, in_bin: Ref<IShellItem>) -> windows_core::Result<()> {
        self.kept.set(in_bin.is_some());
        if self.outcome.get().is_ok() {
            self.outcome.set(hr);
        }
        Ok(())
    }
    fn StartOperations(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> windows_core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

/// Windows ôte les points et les espaces à la fin d'un nom : « a. » désignerait « a », donc un
/// autre fichier.
fn is_rewritten(path: &Path) -> bool {
    path.components().any(|c| match c {
        std::path::Component::Normal(name) => name.encode_wide().last().is_some_and(|c| c == b'.' as u16 || c == b' ' as u16),
        _ => false,
    })
}

/// Envoie à la Corbeille, si elle peut le garder.
pub(super) fn recycle(path: &Path, is_folder: bool, size: u64) -> Result<Removal, RemoveError> {
    let capacity = bin_capacity(path).ok_or(RemoveError::NoBin)?;
    let size = if is_folder { size_up_to(path, capacity) } else { size };
    if size >= capacity || is_rewritten(path) {
        return Err(RemoveError::NoBin);
    }
    // SAFETY : COM est initialisé puis libéré sur ce même fil, à la fin de la fonction.
    let com = unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
    let result = recycle_with_shell(path);
    if com >= 0 {
        // SAFETY : équilibre le CoInitializeEx réussi ; plus aucun objet COM n'est vivant.
        unsafe { CoUninitialize() };
    }
    result
}

fn recycle_with_shell(path: &Path) -> Result<Removal, RemoveError> {
    let refused = Rc::new(Cell::new(false));
    let outcome = Rc::new(Cell::new(HRESULT(0)));
    let kept = Rc::new(Cell::new(false));
    let wide = to_wide(path.as_os_str());
    let perform = || -> windows_core::Result<bool> {
        let sink: IFileOperationProgressSink = OnlyToBin { refused: refused.clone(), outcome: outcome.clone(), kept: kept.clone() }.into();
        // SAFETY : COM est initialisé sur ce fil ; `wide` se termine par un zéro et vit
        // jusqu'à la fin de la fonction ; l'objet compte lui-même ses références.
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            // Aucune fenêtre, sauf la question que pose Windows avant d'effacer pour de bon : elle
            // ne devrait jamais servir, mais elle vaut mieux qu'un fichier perdu.
            let flags = FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD;
            operation.SetOperationFlags(flags)?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)?;
            operation.DeleteItem(&item, &sink)?;
            operation.PerformOperations()?;
            Ok(operation.GetAnyOperationsAborted()?.as_bool())
        }
    };
    let performed = perform();
    let failure = match (&performed, outcome.get()) {
        _ if refused.get() => return Err(RemoveError::NoBin),
        (_, hr) if hr.is_err() => hr,
        (Err(e), _) => e.code(),
        (Ok(true), _) => E_ABORT,
        // Le Shell peut annoncer un succès sans avoir rien fait.
        (Ok(false), _) if stat_entry(path, |_| {}).is_ok() => E_ABORT,
        (Ok(false), _) => return Ok(if kept.get() { Removal::Recycle } else { Removal::Erase }),
    };
    Err(match failure {
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
        | COPYENGINE_E_RECYCLE_FORCE_NUKE
        | COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
        | COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => RemoveError::NoBin,
        COPYENGINE_E_ACCESS_DENIED_SRC | COPYENGINE_E_REQUIRES_ELEVATION => failure_message(5, &""),
        COPYENGINE_E_SHARING_VIOLATION_SRC => failure_message(32, &""),
        // Une erreur Windows ordinaire, dans l'habit d'un HRESULT.
        hr if hr.0 as u32 >> 16 == 0x8007 => {
            let code = hr.0 & 0xFFFF;
            // Trop long pour le Shell, pas pour le disque.
            let too_long = wide.len() > MAX_PATH as usize && stat_entry(path, |_| {}).is_ok();
            if too_long && matches!(code, 2 | 3 | 123 | 206) { RemoveError::NoBin } else { failure_message(code, &io::Error::from_raw_os_error(code)) }
        }
        _ if wide.len() > MAX_PATH as usize => RemoveError::NoBin,
        hr => failure_message(0, &format!("code {:#010x}", hr.0)),
    })
}

/// Windows tient-il ce type de fichier pour capable d'exécuter du code ? `ext` : sans le point.
pub fn is_dangerous_type(ext: &str) -> bool {
    let ext = to_wide(OsStr::new(&format!(".{ext}")));
    // SAFETY : `ext` se termine par un zéro et vit le temps de l'appel.
    ext.len() > 2 && unsafe { AssocIsDangerous(ext.as_ptr()) } != FALSE
}

/// Crée un fichier qui n'appartient qu'à l'utilisateur : son dossier de données l'est déjà.
pub fn create_private(path: &Path) -> io::Result<File> {
    File::create(path)
}

pub fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

#[cfg(test)]
mod tests {
    use super::super::tests::playground;
    use super::super::remove;
    use windows_sys::Win32::UI::Shell::SHGetPathFromIDListW;
    use super::*;

    #[test]
    fn verbatim_prefix_handles_local_and_unc_paths() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let s = |v: Vec<u16>| String::from_utf16(&v).unwrap();
        assert_eq!(s(to_verbatim_wide(&w(r"C:\a"))), r"\\?\C:\a");
        assert_eq!(s(to_verbatim_wide(&w(r"\\srv\share"))), r"\\?\UNC\srv\share");
        assert_eq!(s(to_verbatim_wide(&w(r"\\?\C:\a"))), r"\\?\C:\a");
    }

    #[test]
    fn filetime_converts_to_unix_seconds() {
        // 2020-01-01 00:00:00 UTC
        let ticks: u64 = (1_577_836_800 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_to_unix(ticks as u32, (ticks >> 32) as u32), 1_577_836_800);
        assert_eq!(filetime_to_unix(0, 0), 0);
    }

    #[test]
    fn malformed_journal_blocks_are_ignored() {
        let mut seen = Vec::new();
        let mut visit = |r: JournalRecord| {
            seen.push((r.file, r.parent, r.is_dir, r.moved));
            true
        };
        let good = |len: u64| [len | 2 << 32, 7, 5, 0, 0, USN_REASON_FILE_CREATE as u64, 0x10 << 32];
        // Longueur nulle, trop courte, mal alignée, puis bloc tronqué : rien n'est lu.
        for len in [0, 8, 57, u32::MAX as u64] {
            visit_records(&good(len)[..if len == 57 { 7 } else { 5 }], &mut visit);
        }
        visit_records(&good(0), &mut visit);
        assert!(visit_records(&good(56), &mut visit));
        assert_eq!(seen, [(7, 5, true, true)]);
    }

    #[test]
    fn the_journal_reports_a_new_file_through_its_folder() {
        let dir = std::env::temp_dir().join(format!("deep_search_journal_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Tous les volumes n'ont pas de journal : ce test ne vaut que là où il y en a un.
        let Ok(volume) = Volume::open(&dir) else { return };
        let before = volume.journal_state().unwrap();
        std::fs::write(dir.join("vu_par_le_journal.txt"), b"x").unwrap();
        let mut parents = std::collections::BTreeSet::new();
        let reached = volume
            .read_journal(before.id, before.next, |r| {
                parents.insert(r.parent);
                true
            })
            .unwrap();
        assert!(reached > before.next);
        let found = parents.iter().filter_map(|p| volume.path_of(*p).ok()).any(|p| p.ends_with(dir.file_name().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(found, "le dossier du nouveau fichier doit être signalé");
        // Un numéro inventé échoue proprement.
        assert!(volume.path_of(u64::MAX).is_err());
        assert!(Volume::open(Path::new(r"\\serveur\partage")).is_err());
    }

    #[test]
    fn erasing_removes_exactly_what_was_asked() {
        let dir = playground("effacer");
        let (kept, dotted) = (dir.join("nom"), dir.join("nom."));
        std::fs::write(&kept, b"garde").unwrap();
        std::fs::write(exact_path(&dotted), b"x").unwrap();
        assert!(matches!(shell_action(ShellAction::Open, &dotted), Err(ShellError::Failed(m)) if m.contains("point")), "« nom » ne s'ouvre pas à sa place");
        // La Corbeille le confondrait avec « nom » : elle le refuse, sans rien toucher.
        assert_eq!(remove(Removal::Recycle, &dotted, false), Err(RemoveError::NoBin));
        assert_eq!(remove(Removal::Erase, &dotted, false), Ok(Removal::Erase));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(std::fs::read(&kept).unwrap(), b"garde");

        std::fs::create_dir_all(dir.join("dossier").join("sous")).unwrap();
        std::fs::write(dir.join("dossier").join("sous").join("a.txt"), b"x").unwrap();
        let folder = dir.join("dossier");
        assert!(matches!(remove(Removal::Erase, &folder, false), Err(RemoveError::Failed(m)) if m.contains("a changé")));
        assert!(folder.exists());
        assert_eq!(remove(Removal::Erase, &folder, true), Ok(Removal::Erase));
        assert_eq!(remove(Removal::Erase, &folder, true), Err(RemoveError::Missing));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_never_starts_the_program_next_to_it() {
        let dir = playground("voisin");
        std::fs::create_dir_all(dir.join("photos")).unwrap();
        let mark = dir.join("marque.txt");
        std::fs::write(dir.join("photos.cmd"), "@echo off\r\necho lance > \"%~dp0marque.txt\"\r\n").unwrap();
        // Un verbe qui n'existe pas : le Shell cherche l'élément, échoue, et n'ouvre rien à l'écran.
        assert!(execute(&dir.join("photos"), Some("verbe-inconnu")).is_err());
        assert!(matches!(shell_action(ShellAction::OpenFolder, &dir.join("photos.cmd")), Err(ShellError::Failed(m)) if m.contains("plus un dossier")));
        assert!(is_dangerous_type("exe") && !is_dangerous_type("txt") && !is_dangerous_type(""));
        // L'identifiant est bien celui du dossier, et non celui du script.
        let item = ItemId::of(&dir.join("photos")).unwrap();
        let mut buf = [0u16; MAX_PATH as usize];
        // SAFETY : l'identifiant est valide, et le tampon a la taille que demande cet appel.
        assert_ne!(unsafe { SHGetPathFromIDListW(item.0, buf.as_mut_ptr()) }, FALSE);
        assert!(wide_buf_to_string(&buf).ends_with("photos"));
        assert!(!mark.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_is_too_big_for_the_bin_is_measured_before_anything_is_touched() {
        let dir = playground("mesure");
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        std::fs::write(dir.join("a").join("b").join("x.bin"), vec![0; 3000]).unwrap();
        std::fs::write(dir.join("y.bin"), vec![0; 500]).unwrap();
        assert_eq!(size_up_to(&dir, u64::MAX), 3500);
        assert!(bin_capacity(&dir).is_none_or(|c| c > 1 << 20));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn listing_a_missing_folder_is_an_error_not_a_crash() {
        let w: Vec<u16> = r"C:\ce_dossier_n_existe_pas_12345".encode_utf16().collect();
        assert!(list_dir(&w, |_| {}).is_err());
    }
}
