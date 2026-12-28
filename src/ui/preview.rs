//! Aperçu du résultat sélectionné, préparé sur un fil dédié. Lectures bornées, décodage
//! d'image limité, et jamais de lecture d'un fichier distant.

use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::ColorImage;

use crate::engine::content::{self, Skip};
use crate::lang::Both;
use crate::platform;
use crate::{t, tf};

const MAX_IMAGE_FILE: u64 = 128 << 20;
const THUMB_EDGE: u32 = 900;
const MAX_FOLDER_ITEMS: usize = 200;

pub struct PreviewJob {
    pub id: u64,
    pub path: PathBuf,
    pub ext: String,
    pub is_dir: bool,
    pub is_image: bool,
    pub is_text_like: bool,
    pub remote: bool,
    pub size: u64,
}

pub enum PreviewContent {
    Message(String),
    Text(String),
    Image(ColorImage),
    Folder { items: Vec<(String, bool)>, more: bool },
}

pub struct PreviewResult {
    pub id: u64,
    pub content: PreviewContent,
}

pub struct PreviewWorker {
    jobs: Sender<PreviewJob>,
    results: Receiver<PreviewResult>,
}

impl PreviewWorker {
    pub fn start(pdf_worker: Option<PathBuf>, wake: Arc<dyn Fn() + Send + Sync>) -> PreviewWorker {
        let (job_tx, job_rx) = unbounded::<PreviewJob>();
        let (res_tx, res_rx) = unbounded();
        let _ = std::thread::Builder::new().name("apercu".into()).spawn(move || {
            platform::lower_thread_priority(false);
            while let Ok(mut job) = job_rx.recv() {
                // Seule la sélection la plus récente mérite d'être préparée.
                while let Ok(newer) = job_rx.try_recv() {
                    job = newer;
                }
                let id = job.id;
                // Si une autre sélection arrive, un long PDF n'a plus à être lu jusqu'au bout.
                let content = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    build(&job, pdf_worker.as_deref(), &|| !job_rx.is_empty())
                }))
                .unwrap_or_else(|_| say(t!("Ce fichier n'a pas pu être lu pour l'aperçu.", "This file could not be read for the preview.")));
                if res_tx.send(PreviewResult { id, content }).is_err() {
                    return;
                }
                wake();
            }
        });
        PreviewWorker { jobs: job_tx, results: res_rx }
    }

    pub fn request(&self, job: PreviewJob) {
        let _ = self.jobs.send(job);
    }

    pub fn poll(&self) -> Option<PreviewResult> {
        self.results.try_recv().ok()
    }
}

const NO_PREVIEW: Both = Both("Pas d'aperçu pour ce type de fichier.", "No preview for this type of file.");

fn say(text: &str) -> PreviewContent {
    PreviewContent::Message(text.to_owned())
}

fn build(job: &PreviewJob, pdf_worker: Option<&std::path::Path>, cancel: &(dyn Fn() -> bool + Sync)) -> PreviewContent {
    if job.is_dir {
        return folder(job);
    }
    if job.remote {
        return say(t!(
            "Fichier en ligne : pas d'aperçu, pour ne pas le télécharger. Ouvrez-le si vous en avez besoin.",
            "Online file: no preview, to avoid downloading it. Open it if you need it."
        ));
    }
    if job.is_image {
        return image_preview(job);
    }
    if job.is_text_like {
        return match content::preview_text(&job.path, &job.ext, pdf_worker, cancel) {
            Ok(text) if text.trim().is_empty() => say(t!("Ce fichier ne contient pas de texte.", "This file contains no text.")),
            Ok(text) => PreviewContent::Text(text),
            Err(Skip::Binary | Skip::NoText) => say(NO_PREVIEW.text()),
            Err(Skip::TooBig) => say(t!("Fichier trop volumineux pour un aperçu.", "This file is too big for a preview.")),
            Err(Skip::Cloud) => say(t!(
                "Fichier en ligne : pas d'aperçu, pour ne pas le télécharger.",
                "Online file: no preview, to avoid downloading it."
            )),
            Err(Skip::Unreadable) => say(t!(
                "Lecture impossible : le fichier est peut-être verrouillé, déplacé ou protégé.",
                "This file cannot be read: it may be locked, moved or protected."
            )),
        };
    }
    say(NO_PREVIEW.text())
}

fn folder(job: &PreviewJob) -> PreviewContent {
    if job.remote {
        return say(t!("Dossier en ligne : pas d'aperçu.", "Online folder: no preview."));
    }
    let mut is_link = true;
    let _ = platform::stat_entry(&job.path, |raw| is_link = raw.is_link);
    if is_link {
        return say(t!("Lien vers un autre emplacement : pas d'aperçu.", "Link to another location: no preview."));
    }
    let wide = platform::index_wide(&job.path);
    let mut items: Vec<(String, bool)> = Vec::new();
    let mut more = false;
    let listed = platform::list_dir(&wide, |item| {
        if items.len() < MAX_FOLDER_ITEMS {
            items.push((String::from_utf16_lossy(item.name), item.is_dir));
        } else {
            more = true;
        }
    });
    if listed.is_err() {
        return PreviewContent::Message(tf!(
            "{} refuse l'accès à ce dossier, ou il n'existe plus.",
            "{} denies access to this folder, or it no longer exists.",
            platform::SYSTEM
        ));
    }
    if items.is_empty() {
        return say(t!("Ce dossier est vide.", "This folder is empty."));
    }
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    PreviewContent::Folder { items, more }
}

fn image_preview(job: &PreviewJob) -> PreviewContent {
    if job.size > MAX_IMAGE_FILE {
        return say(t!("Image trop volumineuse pour un aperçu.", "This image is too big for a preview."));
    }
    match decode_image(job) {
        Some(image) => PreviewContent::Image(image),
        None => say(t!("Format d'image non pris en charge pour l'aperçu.", "This image format has no preview.")),
    }
}

fn decode_image(job: &PreviewJob) -> Option<ColorImage> {
    let file = content::open_for_preview(&job.path).ok()?;
    let mut reader = image::ImageReader::new(std::io::BufReader::new(file)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let thumb = img.thumbnail(THUMB_EDGE, THUMB_EDGE).to_rgba8();
    let size = [thumb.width() as usize, thumb.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, thumb.as_raw()))
}
