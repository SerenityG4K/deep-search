//! Interface graphique. Le fil d'interface n'attend jamais le disque : recherche,
//! aperçus, dialogues et actions Windows passent tous par des fils de travail.

mod app;
mod fonts;
mod format;
mod icons;
mod preview;
pub mod settings;
mod space;
mod theme;
mod treemap;
mod widgets;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub use app::{App, AppConfig, Remover, ShellRunner};
pub use settings::{LanguageChoice, Settings, ThemeChoice};

use crate::engine::service::{Engine, EngineConfig};
use crate::platform;

/// Temps laissé au moteur, fenêtre fermée, pour finir de lire les disques et enregistrer.
const FINISH_WITHIN: Duration = Duration::from_secs(120);

const ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");

fn window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(ICON_PNG).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData { rgba: img.into_raw(), width, height })
}

/// Construit le moteur et l'application.
pub fn build_app(cc: &eframe::CreationContext<'_>, data_dir: PathBuf, settings: Settings, pdf_worker: Option<PathBuf>, autostart: bool) -> App {
    settings.language.apply();
    let ctx = cc.egui_ctx.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
    let engine = Engine::start(
        EngineConfig {
            data_dir: data_dir.clone(),
            enabled: settings.enabled_roots.clone(),
            folders: settings.folders.clone(),
            excluded: settings.excluded.clone(),
            pdf_worker: pdf_worker.clone(),
            autostart,
        },
        wake.clone(),
    );
    App::new(cc, AppConfig { engine: Arc::new(engine), settings, data_dir, pdf_worker, wake })
}

/// Lance la fenêtre. Essaie OpenGL puis, s'il manque (machine virtuelle, bureau à
/// distance), le rendu wgpu, qui peut fonctionner sans carte graphique.
pub fn run(initial_query: Option<String>) -> Result<(), String> {
    let data_dir = platform::data_dir();
    let settings = Settings::load(&data_dir.join("settings.json"));
    settings.language.apply();
    let pdf_worker = std::env::current_exe().ok();

    // Le premier échec est souvent la vraie cause des suivants.
    let mut errors: Vec<String> = Vec::new();
    for renderer in [eframe::Renderer::Glow, eframe::Renderer::Wgpu] {
        let mut viewport = egui::ViewportBuilder::default()
            .with_title("Deep Search")
            .with_app_id("DeepSearch")
            .with_inner_size(settings.window)
            .with_maximized(settings.maximized)
            .with_min_inner_size([640.0, 420.0])
            .with_drag_and_drop(false);
        if let Some(icon) = window_icon() {
            viewport = viewport.with_icon(icon);
        }
        let options = eframe::NativeOptions { viewport, renderer, centered: true, ..eframe::NativeOptions::default() };
        let (dir, set, worker, query) = (data_dir.clone(), settings.clone(), pdf_worker.clone(), initial_query.clone());
        let engine: Arc<OnceLock<Arc<Engine>>> = Arc::default();
        let kept = engine.clone();
        let outcome = eframe::run_native(
            "Deep Search",
            options,
            Box::new(move |cc| {
                let mut app = build_app(cc, dir, set, worker, true);
                let _ = kept.set(app.engine());
                if let Some(q) = query {
                    app.set_query(q);
                }
                Ok(Box::new(app))
            }),
        );
        match outcome {
            Ok(()) => {
                // La fenêtre a déjà disparu : personne n'attend.
                if let Some(engine) = engine.get() {
                    engine.finish(FINISH_WITHIN);
                }
                return Ok(());
            }
            Err(e) => errors.push(format!("{renderer}: {e}")),
        }
    }
    Err(errors.join("\n"))
}
