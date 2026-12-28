// Pas de console en version finale ; elle reste utile pendant le développement.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;
use std::process::ExitCode;

use deep_search::engine::content;
use deep_search::engine::service::unix_now;
use deep_search::{platform, tf, ui};

/// Consigne chaque panique dans un journal local, sans contenu de fichier.
fn install_panic_log() {
    let log_path = platform::data_dir().join("journal.log");
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = log_path.parent() {
            let _ = platform::create_private_dir(dir);
        }
        // Le journal ne grossit pas indéfiniment.
        if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > 1 << 20) {
            let _ = std::fs::remove_file(&log_path);
        }
        if !log_path.exists() {
            let _ = platform::create_private(&log_path);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
            let thread = std::thread::current();
            let _ = writeln!(f, "[{}] fil {:?} : {info}", unix_now(), thread.name().unwrap_or("?"));
        }
        default_hook(info);
    }));
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    // Processus isolé d'extraction de texte : voir `engine::content`.
    if first.as_deref() == Some(std::ffi::OsStr::new("--extract-pdf")) {
        let Some(path) = args.next() else { return ExitCode::from(2) };
        return ExitCode::from(content::run_pdf_worker(std::path::Path::new(&path)) as u8);
    }

    install_panic_log();
    let query = first.map(|q| q.to_string_lossy().into_owned());
    match ui::run(query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let text = tf!(
                "Deep Search n'a pas pu ouvrir sa fenêtre : aucun moteur graphique disponible.\n\nDétail : {message}\n\nMettez à jour le pilote de votre carte graphique, puis relancez.",
                "Deep Search could not open its window: no graphics driver is available.\n\nDetails: {message}\n\nUpdate the driver of your graphics card, then try again."
            );
            // Lancé d'un terminal, ou sans bureau pour montrer une fenêtre.
            eprintln!("{text}");
            rfd::MessageDialog::new()
                .set_title("Deep Search")
                .set_description(text)
                .set_level(rfd::MessageLevel::Error)
                .show();
            ExitCode::FAILURE
        }
    }
}
