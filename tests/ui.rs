//! Tests de la vraie application : rendu hors écran, clavier et souris simulés,
//! moteur réel sur une arborescence temporaire.
//!
//! Lancez `DEEPSEARCH_CAPTURE=dossier cargo test --test ui` pour enregistrer les captures.
//! `DEEPSEARCH_TEST_DIR` range les arborescences ailleurs, pour des captures dont les chemins
//! ne disent rien de l'ordinateur.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use deep_search::platform::{Removal, RemoveError, ShellAction, ShellError};
use deep_search::ui::{LanguageChoice, Remover, Settings, ShellRunner, build_app};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Créer plusieurs périphériques wgpu en parallèle fait planter le pilote, même sans
/// notre code (vérifié avec une sonde minimale). L'application n'en crée qu'un seul.
static GPU: Mutex<()> = Mutex::new(());

fn gpu() -> MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(|e| e.into_inner())
}

/// La langue vaut pour toute l'application : chaque essai choisit la sienne, sous `gpu()`.
fn french() -> Settings {
    Settings { language: LanguageChoice::French, ..Settings::default() }
}

fn english() -> Settings {
    Settings { language: LanguageChoice::English, ..Settings::default() }
}

struct Tree {
    base: PathBuf,
    root: PathBuf,
    data: PathBuf,
}

impl Tree {
    fn new(tag: &str) -> Tree {
        // Pas dans le dossier temporaire de Windows : le moteur le classe parmi les emplacements bruyants.
        let tree = Tree::empty(tag, "Disque");
        let files: &[(&str, &[u8])] = &[
            ("Documents/Compta/Facture_EDF_mars_2024.pdf", b"%PDF-1.4"),
            ("Documents/Compta/facture_free.pdf", b"%PDF-1.4"),
            ("Documents/Compta/Relevé bancaire été.csv", b"date;montant\n"),
            ("Documents/Rapports/Rapport_Final_2024.docx", b"PK"),
            ("Documents/Rapports/rapport annuel.txt", b"Le rapport annuel parle du budget.\nDeuxieme ligne."),
            ("Documents/Rapports/brouillon rapport.txt", b"notes\n"),
            ("Documents/Contrats/contrat_bail.pdf", b"%PDF-1.4"),
            ("Images/Vacances/Été à Nice.jpg", b"x"),
            ("Images/Vacances/photo_plage.png", b"x"),
            ("Videos/mariage.mkv", b"x"),
            ("Projets/deep_search/gui_search.py", b"import os\n"),
            ("Projets/deep_search/README.md", b"# Deep Search\n"),
            ("Telechargements/installateur.exe", b"MZ"),
            ("Telechargements/script_suspect.ps1", b"Write-Host"),
            ("Telechargements/facture\u{202E}fdp.exe", b"MZ"),
            ("Telechargements/日本語のファイル.txt", b"x"),
        ];
        for (name, body) in files {
            let path = tree.root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        tree
    }

    fn empty(tag: &str, disk: &str) -> Tree {
        let home = std::env::var_os("DEEPSEARCH_TEST_DIR").map_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), PathBuf::from);
        let base = home.join(format!("ui_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, data) = (base.join(disk), base.join("donnees"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        Tree { base, root, data }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn capture(h: &mut Harness<'_, deep_search::ui::App>, name: &str) {
    let Some(dir) = std::env::var_os("DEEPSEARCH_CAPTURE") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let image = h.render().expect("rendu");
    image.save(dir.join(format!("{name}.png"))).unwrap();
}

/// Laisse tourner l'interface jusqu'à ce que `ok` soit vrai.
fn settle(h: &mut Harness<'_, deep_search::ui::App>, what: &str, ok: impl Fn(&Harness<'_, deep_search::ui::App>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        h.step();
        if ok(h) {
            // Quelques images de plus pour laisser retomber les animations.
            for _ in 0..4 {
                h.step();
            }
            return;
        }
        assert_eq!(h.state().panic_count(), 0, "incident de dessin en attendant : {what}");
        if Instant::now() >= deadline {
            capture(h, &format!("delai-{what}"));
            panic!("délai dépassé : {what}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Actions demandées au Shell pendant un essai, sans ouvrir de vraie fenêtre.
#[derive(Clone, Default)]
struct ShellLog(Arc<Mutex<Vec<(ShellAction, PathBuf)>>>);

impl ShellLog {
    fn calls(&self) -> Vec<(ShellAction, PathBuf)> {
        self.0.lock().unwrap().clone()
    }
    fn runner(&self, answer: Result<(), ShellError>) -> ShellRunner {
        let log = self.0.clone();
        Arc::new(move |action, path| {
            log.lock().unwrap().push((action, path.to_owned()));
            answer.clone()
        })
    }
}

fn shell_harness(tree: &Tree, log: &ShellLog, answer: Result<(), ShellError>) -> Harness<'static, deep_search::ui::App> {
    let data = tree.data.clone();
    let root = tree.root.clone();
    let mut settings = french();
    settings.folders = vec![root.clone()];
    settings.enabled_roots = Some(vec![root]);
    let runner = log.runner(answer);
    Harness::builder()
        .allow_missing_glyphs()
        .with_size(egui::vec2(1100.0, 700.0))
        .with_step_dt(0.05)
        .with_max_steps(400)
        .wgpu()
        .build_eframe(move |cc| build_app(cc, data, settings, None, true).with_shell(runner))
}

fn app_harness(tree: &Tree, size: egui::Vec2, settings: Settings) -> Harness<'static, deep_search::ui::App> {
    let data = tree.data.clone();
    let root = tree.root.clone();
    let mut settings = settings;
    settings.folders = vec![root.clone()];
    settings.enabled_roots = Some(vec![root]);
    // Les polices arrivent à la demande ; leur couverture est vérifiée à part.
    Harness::builder()
        .allow_missing_glyphs()
        .with_size(size)
        .with_step_dt(0.05)
        .with_max_steps(400)
        .wgpu()
        .build_eframe(move |cc| build_app(cc, data, settings, None, true))
}

fn has_text(h: &Harness<'_, deep_search::ui::App>, text: &str) -> bool {
    h.query_all_by_label_contains(text).next().is_some()
}

fn wait_index(h: &mut Harness<'static, deep_search::ui::App>) {
    settle(h, "indexation", |h| has_text(h, "Rapport_Final_2024.docx"));
}

fn type_query(h: &mut Harness<'static, deep_search::ui::App>, text: &str) {
    h.state_mut().set_query(text.to_owned());
}

#[test]
fn full_journey_with_captures() {
    let _gpu = gpu();
    let tree = Tree::new("journey");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());

    // Accueil : les fichiers récents des dossiers personnels.
    settle(&mut h, "accueil", |h| has_text(h, "Modifiés récemment"));
    capture(&mut h, "00-accueil");
    assert!(has_text(&h, "Essayez"));

    type_query(&mut h, "rapport");
    wait_index(&mut h);
    settle(&mut h, "aperçu", |h| has_text(h, "Le rapport annuel parle"));
    capture(&mut h, "01-rapport");
    assert!(has_text(&h, "rapport annuel.txt"));

    // Faute de frappe : la correction est proposée et les résultats arrivent quand même.
    type_query(&mut h, "raport");
    settle(&mut h, "correction", |h| has_text(h, "Vouliez-vous dire"));
    capture(&mut h, "02-faute");
    assert!(has_text(&h, "Rapport_Final_2024.docx"));

    // Langage courant : la reformulation s'affiche.
    type_query(&mut h, "pdf facture de plus de 1 octet");
    settle(&mut h, "reformulation", |h| has_text(h, "Des PDF"));
    // Jamais l'aperçu d'un autre fichier : le texte du précédent ne doit plus être là.
    settle(&mut h, "aperçu retiré", |h| !has_text(h, "Le rapport annuel parle"));
    capture(&mut h, "03-langage-courant");
    assert!(has_text(&h, "Facture_EDF_mars_2024.pdf"));
    assert!(!has_text(&h, "rapport annuel.txt"));

    // Accents, écritures non latines.
    type_query(&mut h, "ete");
    settle(&mut h, "accents", |h| has_text(h, "Été à Nice.jpg"));
    type_query(&mut h, "日本語");
    settle(&mut h, "japonais", |h| has_text(h, "日本語のファイル.txt"));
    capture(&mut h, "04-unicode");

    // Rien trouvé : l'écran propose une suite.
    type_query(&mut h, "xqzwvkjh");
    settle(&mut h, "aucun résultat", |h| has_text(h, "Rien ne correspond"));
    capture(&mut h, "05-aucun-resultat");
    assert!(has_text(&h, "Chercher ces mots dans le texte des fichiers"));
    h.get_by_label("Chercher ces mots dans le texte des fichiers").click();
    settle(&mut h, "bascule vers le contenu", |h| h.state().content_mode());
    // Recherche dans le contenu, résultats et extrait compris.
    type_query(&mut h, "budget");
    settle(&mut h, "contenu trouvé", |h| has_text(h, "contient ces mots"));
    capture(&mut h, "12-contenu");
    assert!(has_text(&h, "rapport annuel.txt"));
    h.get_by_label("Dans le texte").click();
    h.step();

    // Liste des lecteurs et dossiers.
    h.get_by_label_contains("Lecteurs et dossiers : Disque").click();
    settle(&mut h, "lecteurs", |h| has_text(h, "Lecteurs et dossiers indexés"));
    capture(&mut h, "13-lecteurs");
    h.key_press(Key::Escape);
    for _ in 0..3 {
        h.step();
    }

    // Filtres rapides : la requête reste la source unique de vérité.
    type_query(&mut h, "facture");
    settle(&mut h, "facture", |h| has_text(h, "contrat_bail").eq(&false) && has_text(h, "facture_free.pdf"));
    h.get_by_label("Images").click();
    settle(&mut h, "filtre image", |h| !has_text(h, "facture_free.pdf"));
    h.get_by_label("Tout").click();
    settle(&mut h, "retour à tout", |h| has_text(h, "facture_free.pdf"));

    // Aide et réglages.
    h.key_press(Key::F1);
    settle(&mut h, "aide", |h| has_text(h, "Chercher comme vous parlez"));
    capture(&mut h, "06-aide");
    h.key_press(Key::Escape);
    settle(&mut h, "fermeture de l'aide", |h| !has_text(h, "Chercher comme vous parlez"));

    h.get_by_label("Réglages").click();
    settle(&mut h, "réglages", |h| has_text(h, "Vie privée"));
    capture(&mut h, "07-reglages");
    h.key_press(Key::Escape);
    settle(&mut h, "fermeture des réglages", |h| !has_text(h, "Vie privée"));

    // Thème clair.
    let mut light = french();
    light.theme = deep_search::ui::ThemeChoice::Light;
    let tree2 = Tree::new("journey_light");
    let mut h2 = app_harness(&tree2, egui::vec2(1180.0, 760.0), light);
    type_query(&mut h2, "rapport");
    wait_index(&mut h2);
    settle(&mut h2, "aperçu", |h| has_text(h, "Le rapport annuel parle"));
    capture(&mut h2, "08-theme-clair");
    h2.get_by_label("Réglages").click();
    settle(&mut h2, "réglages", |h| has_text(h, "Vie privée"));
    capture(&mut h2, "22-reglages-clair");
    assert_eq!(h.state().panic_count(), 0);
    assert_eq!(h2.state().panic_count(), 0);
}

#[test]
fn risky_files_ask_before_opening_and_default_to_cancel() {
    let _gpu = gpu();
    let tree = Tree::new("risky");
    let mut h = app_harness(&tree, egui::vec2(1000.0, 680.0), french());
    type_query(&mut h, "installateur");
    settle(&mut h, "résultat", |h| has_text(h, "installateur.exe"));

    h.key_press(Key::Enter);
    settle(&mut h, "confirmation", |h| has_text(h, "Ce fichier peut lancer un programme"));
    capture(&mut h, "09-confirmation");
    // Entrée sur le bouton qui a le focus : annule, n'ouvre pas.
    h.key_press(Key::Enter);
    settle(&mut h, "annulation", |h| !has_text(h, "Ce fichier peut lancer un programme"));
    assert!(has_text(&h, "installateur.exe"));
}

#[test]
fn enter_opens_the_selection_and_the_opening_is_remembered() {
    let _gpu = gpu();
    let tree = Tree::new("ouvrir");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    type_query(&mut h, "annuel");
    settle(&mut h, "résultat", |h| has_text(h, "rapport annuel.txt"));

    h.key_press(Key::Enter);
    let deadline = Instant::now() + Duration::from_secs(10);
    while log.calls().is_empty() && Instant::now() < deadline {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, ShellAction::Open);
    assert!(calls[0].1.ends_with("rapport annuel.txt"));

    // L'ouverture réussie arrive dans le fichier d'historique, avec la requête.
    let history = tree.data.join("learning.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while Instant::now() < deadline {
        h.step();
        text = std::fs::read_to_string(&history).unwrap_or_default();
        if text.contains("annuel.txt") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(text.contains("rapport annuel.txt"), "historique : {text:?}");
    assert!(text.contains("\"annuel\""), "la requête doit être retenue : {text:?}");
}

#[test]
fn ctrl_enter_shows_the_file_in_its_folder_without_opening_it() {
    let _gpu = gpu();
    let tree = Tree::new("reveler");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    type_query(&mut h, "installateur");
    settle(&mut h, "résultat", |h| has_text(h, "installateur.exe"));
    h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    let deadline = Instant::now() + Duration::from_secs(10);
    while log.calls().is_empty() && Instant::now() < deadline {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, ShellAction::Reveal, "un programme affiché n'est pas lancé");
    assert!(!has_text(&h, "Ce fichier peut lancer un programme"));
}

#[test]
fn a_risky_file_only_runs_after_an_explicit_confirmation() {
    let _gpu = gpu();
    let tree = Tree::new("confirmer");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    type_query(&mut h, "installateur");
    settle(&mut h, "résultat", |h| has_text(h, "installateur.exe"));

    h.key_press(Key::Enter);
    settle(&mut h, "confirmation", |h| has_text(h, "Ce fichier peut lancer un programme"));
    for _ in 0..20 {
        h.step();
    }
    assert!(log.calls().is_empty(), "rien ne doit s'exécuter avant la confirmation");

    // Entrée sur le bouton par défaut annule.
    h.key_press(Key::Enter);
    settle(&mut h, "annulation", |h| !has_text(h, "Ce fichier peut lancer un programme"));
    for _ in 0..20 {
        h.step();
    }
    assert!(log.calls().is_empty(), "annuler ne doit rien exécuter");

    h.key_press(Key::Enter);
    settle(&mut h, "nouvelle confirmation", |h| has_text(h, "Ce fichier peut lancer un programme"));
    h.get_by_label("Ouvrir quand même").click();
    let deadline = Instant::now() + Duration::from_secs(10);
    while log.calls().is_empty() && Instant::now() < deadline {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, ShellAction::OpenAnyway);
    assert!(calls[0].1.ends_with("installateur.exe"));
}

#[test]
fn a_file_gone_since_indexing_is_reported_and_removed_from_the_list() {
    let _gpu = gpu();
    let tree = Tree::new("disparu");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Err(ShellError::Missing));
    type_query(&mut h, "annuel");
    settle(&mut h, "résultat", |h| has_text(h, "rapport annuel.txt"));
    h.key_press(Key::Enter);
    settle(&mut h, "message", |h| has_text(h, "n'existe plus"));
    capture(&mut h, "14-fichier-disparu");
    // Resté sur le disque, il serait retrouvé à la prochaine relecture de son dossier.
    std::fs::remove_file(tree.root.join("Documents/Rapports/rapport annuel.txt")).unwrap();
    settle(&mut h, "retiré de la liste", |h| !has_text(h, "rapport annuel.txt"));
    assert!(!tree.data.join("learning.json").exists(), "un échec n'entre pas dans l'historique");
}

#[test]
fn deceptive_names_are_defused_and_flagged() {
    let _gpu = gpu();
    let tree = Tree::new("spoof");
    let mut h = app_harness(&tree, egui::vec2(1000.0, 680.0), french());
    type_query(&mut h, "fdp.exe");
    // Le nom cherché figure déjà dans la barre de recherche : c'est la ligne qu'il faut attendre.
    settle(&mut h, "résultat", |h| has_text(h, "fdp.exe, ") && has_text(h, "caractères invisibles"));
    // Le caractère d'inversion n'est jamais rendu tel quel.
    assert!(h.query_all_by_label_contains("\u{202E}").next().is_none());
    assert!(has_text(&h, "caractères invisibles"));
    capture(&mut h, "10-nom-trompeur");
    // L'avertissement passe à la ligne au lieu d'écraser la liste des résultats.
    let row = h.get_by_label_contains("fdp.exe, ").rect();
    assert!(row.width() >= 400.0, "liste écrasée : {} px de large", row.width());

    h.key_press(Key::Enter);
    settle(&mut h, "confirmation", |h| has_text(h, "Ce nom de fichier est suspect"));
    assert!(!has_text(&h, "Ne plus demander"), "aucune exemption pour un nom trompeur");
}

#[test]
fn keyboard_moves_through_results_and_escape_clears() {
    let _gpu = gpu();
    let tree = Tree::new("keys");
    let mut h = app_harness(&tree, egui::vec2(1000.0, 680.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    let selected = |h: &Harness<'_, deep_search::ui::App>| h.state().selected_path();
    let first = selected(&h);
    assert!(first.is_some());
    h.key_press(Key::ArrowDown);
    for _ in 0..3 {
        h.step();
    }
    let second = selected(&h);
    assert!(second.is_some());
    assert_ne!(first, second);
    h.key_press(Key::ArrowUp);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(selected(&h), first);

    h.key_press(Key::Escape);
    settle(&mut h, "effacement", |h| has_text(h, "Essayez"));
    assert_eq!(h.state().selected_path(), None, "rien n'est présélectionné à l'accueil");
}

#[test]
fn narrow_window_stays_usable() {
    let _gpu = gpu();
    let tree = Tree::new("narrow");
    let mut h = app_harness(&tree, egui::vec2(640.0, 420.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    capture(&mut h, "11-fenetre-etroite");
}

#[test]
fn hostile_input_never_breaks_the_interface() {
    let _gpu = gpu();
    let tree = Tree::new("hostile");
    let mut h = app_harness(&tree, egui::vec2(1000.0, 680.0), french());
    wait_ready_any(&mut h);
    for q in [
        "\"", "«", "re:(", "size:", "date:", "ext:", "****", "???", "\\", "C:", "-", "--", "il y a", "plus de",
        "\u{202E}\u{202E}", "🎉🎉🎉", "é".repeat(600).as_str(), "a b c d e f g h i j k l m n o p q r s t u v w x y z",
    ] {
        type_query(&mut h, q);
        for _ in 0..6 {
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(h.state().panic_count(), 0, "incident de dessin avec {q:?}");
    }
}

#[test]
fn every_script_on_disk_has_a_font() {
    let _gpu = gpu();
    let tree = Tree::new("glyphs");
    let mut h = app_harness(&tree, egui::vec2(900.0, 600.0), french());
    let samples = "Été Ñandú Привет Γειά مرحبا שלום 日本語 ひらがな カタカナ 中文 한국어 ไทย हिन्दी 🎉 ★ →";
    type_query(&mut h, samples);
    for _ in 0..10 {
        h.step();
    }
    let ctx = h.ctx.clone();
    for word in samples.split_whitespace() {
        let ok = ctx.fonts_mut(|f| f.has_glyphs(&egui::FontId::proportional(14.0), word));
        assert!(ok, "pas de police pour {word}");
    }
    assert_eq!(h.state().panic_count(), 0);
}

fn wait_ready_any(h: &mut Harness<'static, deep_search::ui::App>) {
    type_query(h, "rapport");
    wait_index(h);
}

type App<'a> = Harness<'a, deep_search::ui::App>;

fn steps(h: &mut App<'_>, n: usize) {
    for _ in 0..n {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Texte envoyé au presse-papiers par la dernière image.
fn copied(h: &App<'_>) -> Option<String> {
    h.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(t) => Some(t.clone()),
        _ => None,
    })
}

/// Avance jusqu'à ce que quelque chose soit copié.
fn wait_copy(h: &mut App<'_>) -> String {
    for _ in 0..40 {
        h.step();
        if let Some(text) = copied(h) {
            return text;
        }
    }
    panic!("rien n'a été copié");
}

fn row_top(h: &App<'_>, name: &str) -> f32 {
    h.get_by_label_contains(&format!("{name}, ")).rect().top()
}

fn type_text(h: &mut App<'_>, text: &str) {
    h.event(egui::Event::Text(text.to_owned()));
    steps(h, 3);
}

#[test]
fn a_menu_acts_on_the_file_it_was_opened_on_even_if_the_list_changes() {
    let _gpu = gpu();
    let tree = Tree::new("menu");
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    settle(&mut h, "lecture finie", |h| !has_text(h, "lecture en cours") && !has_text(h, "mise à jour"));
    // Laisse passer les dernières actualisations de la première lecture.
    steps(&mut h, 40);
    let row = h.get_by_label_contains("Rapport_Final_2024.docx, ");
    let before = row.rect();
    row.click_secondary();
    steps(&mut h, 4);
    assert!(has_text(&h, "Copier le chemin"), "le menu doit s'ouvrir");

    // Un fichier mieux classé apparaît sur le disque pendant que le menu est ouvert.
    std::fs::write(tree.root.join("rapport"), b"x").unwrap();
    std::fs::write(tree.root.join("rapport.txt"), b"x").unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < until {
        steps(&mut h, 4);
    }
    assert!(has_text(&h, "Copier le chemin"), "le menu reste ouvert");
    assert_eq!(h.get_by_label_contains("Rapport_Final_2024.docx, ").rect(), before, "la liste ne bouge pas sous un menu");
    capture(&mut h, "15-menu");
    h.get_by_label("Copier le chemin").click();
    assert!(wait_copy(&mut h).ends_with("Rapport_Final_2024.docx"));

    // Menu fermé : la liste rattrape son retard.
    settle(&mut h, "nouveau fichier", |h| has_text(h, "rapport.txt, "));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn a_double_click_opens_the_file_under_the_pointer_from_the_home_screen() {
    let _gpu = gpu();
    let tree = Tree::new("double");
    // Le plus récent, donc le premier de l'accueil : tous les autres datent du même instant.
    let photo = std::fs::File::options().write(true).open(tree.root.join("Images/Vacances/photo_plage.png")).unwrap();
    photo.set_modified(std::time::SystemTime::now() + Duration::from_secs(3)).unwrap();
    drop(photo);
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    settle(&mut h, "accueil", |h| has_text(h, "photo_plage.png"));
    steps(&mut h, 30);
    let before = h.get_by_label_contains("photo_plage.png, ").rect();
    h.get_by_label_contains("photo_plage.png, ").click();
    h.step();
    h.step();
    let after = h.get_by_label_contains("photo_plage.png, ").rect();
    assert_eq!(before, after, "le premier clic ne doit rien déplacer");
    h.get_by_label_contains("photo_plage.png, ").click();
    let deadline = Instant::now() + Duration::from_secs(8);
    while log.calls().is_empty() && Instant::now() < deadline {
        steps(&mut h, 2);
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].1.ends_with("photo_plage.png"));
}

#[test]
fn typing_always_reaches_the_search_field() {
    let _gpu = gpu();
    let tree = Tree::new("focus");
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    for button in ["Exact", "Dans le texte", "Images", "Tout"] {
        h.get_by_label(button).click();
        steps(&mut h, 3);
        type_text(&mut h, "s");
        assert!(h.state().query().contains('s'), "frappe perdue après {button} : {:?}", h.state().query());
        type_query(&mut h, "rapport");
        steps(&mut h, 3);
    }
    // Les deux modes se combinent, sans que l'un éteigne l'autre.
    assert!(h.state().content_mode());

    // Même quand un clic dans le vide a retiré le focus.
    h.ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    type_text(&mut h, "é");
    assert_eq!(h.state().query(), "rapporté");
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn a_new_search_selects_its_best_result() {
    let _gpu = gpu();
    let tree = Tree::new("meilleur");
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    h.key_press(Key::ArrowDown);
    steps(&mut h, 3);
    h.key_press(Key::ArrowDown);
    steps(&mut h, 3);
    let chosen = h.state().selected_path().unwrap();
    // Une actualisation, elle, garde le fichier choisi.
    std::fs::write(tree.root.join("rapport.txt"), b"x").unwrap();
    settle(&mut h, "nouveau fichier", |h| has_text(h, "rapport.txt, "));
    assert_eq!(h.state().selected_path(), Some(chosen));

    type_query(&mut h, "rapport final");
    settle(&mut h, "nouvelle sélection", |h| {
        h.state().selected_path().is_some_and(|p| p.ends_with("Rapport_Final_2024.docx"))
    });
}

#[test]
fn filters_leave_quoted_text_alone() {
    let _gpu = gpu();
    let tree = Tree::new("guillemets");
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    let quoted = "\"note type:image jointe\"";
    type_query(&mut h, quoted);
    steps(&mut h, 4);
    h.get_by_label("Images").click();
    steps(&mut h, 4);
    assert_eq!(h.state().query(), format!("{quoted} type:image"));
    h.get_by_label("Documents").click();
    steps(&mut h, 4);
    assert_eq!(h.state().query(), format!("{quoted} type:document"), "un seul type à la fois");
    h.get_by_label("Tout").click();
    steps(&mut h, 4);
    assert_eq!(h.state().query(), quoted);
}

#[test]
fn content_results_follow_the_chosen_order() {
    let _gpu = gpu();
    let tree = Tree::new("tri");
    let dir = tree.root.join("Documents/Tri");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, size) in [("moyen.txt", 40_000), ("petit.txt", 200), ("grand.txt", 900_000), ("mini.txt", 20)] {
        std::fs::write(dir.join(name), format!("girafe {}", "x ".repeat(size / 2))).unwrap();
    }
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    settle(&mut h, "lecture finie", |h| !has_text(h, "lecture en cours"));
    // Le raccourci annoncé par l'aide, que Ctrl+F interceptait.
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F);
    settle(&mut h, "mode contenu", |h| h.state().content_mode());
    for (query, order) in [
        ("girafe sort:taille", ["grand.txt", "moyen.txt", "petit.txt", "mini.txt"]),
        ("girafe sort:nom", ["grand.txt", "mini.txt", "moyen.txt", "petit.txt"]),
    ] {
        type_query(&mut h, query);
        // L'ordre fait partie de l'attente : la réponse précédente contient les mêmes fichiers.
        settle(&mut h, "quatre fichiers dans l'ordre", |h| {
            has_text(h, "4 fichiers")
                && has_text(h, "contiennent ces mots")
                && order.iter().all(|n| has_text(h, &format!("{n}, ")))
                && order.iter().map(|n| row_top(h, n)).is_sorted()
        });
        assert!(h.state().selected_path().unwrap().ends_with(order[0]), "{query} : le premier est proposé");
    }
    capture(&mut h, "16-contenu-trie");
}

#[test]
fn everything_stays_reachable_in_the_smallest_window() {
    let _gpu = gpu();
    let tree = Tree::new("petite");
    let size = egui::vec2(640.0, 420.0);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let mut h = app_harness(&tree, size, french());
    type_query(&mut h, "installateur");
    settle(&mut h, "résultat", |h| has_text(h, "installateur.exe"));
    let inside = |h: &App<'_>, label: &str| {
        let rect = h.get_by_label(label).rect();
        assert!(screen.contains_rect(rect), "« {label} » dépasse de la fenêtre : {rect:?}");
    };

    h.key_press(Key::Enter);
    settle(&mut h, "confirmation", |h| has_text(h, "Ce fichier peut lancer un programme"));
    capture(&mut h, "17-petite-confirmation");
    for label in ["Annuler", "Voir dans le dossier", "Ouvrir quand même"] {
        inside(&h, label);
    }
    h.key_press(Key::Escape);
    settle(&mut h, "annulation", |h| !has_text(h, "Ouvrir quand même"));

    h.key_press(Key::F1);
    settle(&mut h, "aide", |h| has_text(h, "Chercher comme vous parlez"));
    capture(&mut h, "18-petite-aide");
    inside(&h, "Fermer (Échap)");
    h.get_by_label("Fermer (Échap)").click();
    settle(&mut h, "aide fermée", |h| !has_text(h, "Chercher comme vous parlez"));

    h.get_by_label("Réglages").click();
    settle(&mut h, "réglages", |h| has_text(h, "Taille de l'interface"));
    capture(&mut h, "19-petite-reglages");
    inside(&h, "Fermer (Échap)");
    h.key_press(Key::Escape);
    settle(&mut h, "réglages fermés", |h| !has_text(h, "Taille de l'interface"));

    h.get_by_label_contains("Lecteurs et dossiers : Disque").click();
    settle(&mut h, "lecteurs", |h| has_text(h, "Lecteurs et dossiers indexés"));
    capture(&mut h, "20-petite-lecteurs");
    inside(&h, "Ajouter un dossier");
    // La case se nomme d'après ce qu'elle active.
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, &format!("{}  Disque", '\u{E260}'));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn zooming_keeps_the_text_readable() {
    let _gpu = gpu();
    let tree = Tree::new("zoom");
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    settle(&mut h, "aperçu", |h| has_text(h, "Le rapport annuel parle"));
    h.key_press_modifiers(Modifiers::COMMAND, Key::Plus);
    steps(&mut h, 6);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Plus);
    steps(&mut h, 6);
    assert!(h.ctx.zoom_factor() > 1.1, "zoom : {}", h.ctx.zoom_factor());
    capture(&mut h, "21-zoom");
    h.ctx.set_zoom_factor(1.5);
    steps(&mut h, 6);
    capture(&mut h, "23-zoom-150");
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn enter_waits_for_the_results_of_what_was_just_typed() {
    let _gpu = gpu();
    let tree = Tree::new("presse");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    settle(&mut h, "sélection", |h| h.state().selected_path().is_some());

    // Tout arrive d'un coup : le nouveau texte et Entrée dans la même image.
    h.key_press_modifiers(Modifiers::COMMAND, Key::L);
    steps(&mut h, 3);
    h.event(egui::Event::Text("photo_plage".to_owned()));
    h.key_press(Key::Enter);
    let deadline = Instant::now() + Duration::from_secs(5);
    while log.calls().is_empty() && Instant::now() < deadline {
        steps(&mut h, 1);
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].1.ends_with("photo_plage.png"), "ouvert à la place : {:?}", calls[0].1);
}

#[test]
fn ctrl_c_copies_the_selected_preview_text_or_else_the_path() {
    let _gpu = gpu();
    let tree = Tree::new("copie");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    type_query(&mut h, "rapport annuel");
    settle(&mut h, "aperçu", |h| has_text(h, "Le rapport annuel parle"));
    h.event(egui::Event::Copy);
    assert!(wait_copy(&mut h).ends_with("rapport annuel.txt"));

    // Une sélection à la souris dans l'aperçu.
    let text = h.get_by_label_contains("Le rapport annuel parle").rect();
    let (from, to) = (text.left_top() + egui::vec2(1.0, 8.0), text.left_top() + egui::vec2(150.0, 8.0));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(button(from, true));
    h.step();
    for i in 1..=5 {
        h.event(egui::Event::PointerMoved(from.lerp(to, i as f32 / 5.0)));
        h.step();
    }
    h.event(button(to, false));
    steps(&mut h, 3);
    capture(&mut h, "24-selection");
    h.event(egui::Event::Copy);
    let copied = wait_copy(&mut h);
    assert!(copied.starts_with("Le rapport"), "copié : {copied:?}");
}

#[test]
fn fast_typing_never_loses_a_letter() {
    let _gpu = gpu();
    let tree = Tree::new("frappe");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    settle(&mut h, "accueil", |h| has_text(h, "Modifiés récemment"));
    // Une lettre par image, avec les touches enfoncées et relâchées comme sur un vrai clavier.
    for (key, letter) in [(Key::F, "f"), (Key::A, "a"), (Key::C, "c"), (Key::T, "t"), (Key::U, "u"), (Key::R, "r")] {
        h.key_down(key);
        h.event(egui::Event::Text(letter.to_owned()));
        h.step();
        h.key_up(key);
        h.step();
        std::thread::sleep(Duration::from_millis(15));
    }
    settle(&mut h, "résultats", |h| has_text(h, "facture_free.pdf"));
    // La fenêtre perd puis reprend le premier plan : la recherche en cours continue.
    h.event(egui::Event::WindowFocused(false));
    steps(&mut h, 2);
    h.event(egui::Event::WindowFocused(true));
    steps(&mut h, 2);
    type_text(&mut h, "e free");
    assert_eq!(h.state().query(), "facture free");
    settle(&mut h, "résultats", |h| has_text(h, "Correspondances approchées"));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn new_results_only_close_the_menu_of_a_file() {
    let _gpu = gpu();
    let tree = Tree::new("menus");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    type_query(&mut h, "rapport");
    wait_index(&mut h);
    settle(&mut h, "fin de lecture", |h| !has_text(h, "lecture en cours") && !has_text(h, "mise à jour"));

    // La liste des lecteurs ne dépend pas des résultats : elle reste ouverte.
    h.get_by_label_contains("Lecteurs et dossiers : Disque").click();
    settle(&mut h, "lecteurs", |h| has_text(h, "Lecteurs et dossiers indexés"));
    type_query(&mut h, "photo");
    settle(&mut h, "nouvelle recherche", |h| has_text(h, "photo_plage.png, "));
    assert!(has_text(&h, "Lecteurs et dossiers indexés"));
    h.key_press(Key::Escape);
    settle(&mut h, "menu fermé", |h| !has_text(h, "Lecteurs et dossiers indexés"));

    // Le menu d'un fichier, lui, viserait une autre ligne.
    h.get_by_label_contains("photo_plage.png, ").click_secondary();
    settle(&mut h, "menu du fichier", |h| has_text(h, "Copier le nom"));
    type_query(&mut h, "contrat");
    settle(&mut h, "autre recherche", |h| has_text(h, "contrat_bail.pdf, "));
    assert!(!has_text(&h, "Copier le nom"));
    assert_eq!(h.state().panic_count(), 0);
}

// ---------------------------------------------------------------------------
// Espace occupé
// ---------------------------------------------------------------------------

const MB: u64 = 1 << 20;

/// Réserve la place d'un fichier sans en écrire le contenu. Sous Linux, l'allonger simplement
/// donnerait un fichier creux, qui n'occupe rien.
fn reserve(file: &std::fs::File, size: u64) {
    #[cfg(windows)]
    file.set_len(size).unwrap();
    #[cfg(not(windows))]
    {
        use std::os::fd::AsRawFd;
        // SAFETY : le descripteur est ouvert, et l'appel ne prend que des entiers.
        assert_eq!(unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, size as libc::off_t) }, 0);
    }
}

/// Des fichiers qui occupent vraiment de la place, sans avoir à en écrire le contenu.
fn heavy_tree(tag: &str) -> Tree {
    let tree = Tree::new(tag);
    let _ = std::fs::remove_dir_all(&tree.root);
    let mut files: Vec<(String, u64)> = [
        ("Jeux/Aventure/niveaux.pak", 46),
        ("Jeux/Aventure/sons.bank", 12),
        ("Jeux/Aventure/aventure.exe", 5),
        ("Jeux/Course/circuits.ucas", 21),
        ("Vidéos/Mariage/cérémonie.mp4", 34),
        ("Vidéos/Mariage/soirée.mp4", 19),
        ("Vidéos/Tutoriel.mkv", 9),
        ("Photos/panorama.tif", 8),
        ("Documents/thèse.pdf", 6),
        ("Documents/données.csv", 3),
        ("Archives/sauvegarde 2023.zip", 28),
        ("Archives/vieux projets.7z", 7),
        ("modèle.safetensors", 24),
    ]
    .iter()
    .map(|(name, mb)| ((*name).to_owned(), mb * MB))
    .collect();
    files.extend((0..60).map(|i| (format!("Photos/Vacances/IMG_{i:03}.jpg"), 200_000 + 9_000 * i)));
    files.extend((0..300).map(|i| (format!("Documents/Notes/note {i}.txt"), 900)));
    for (name, size) in files {
        let path = tree.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        reserve(&std::fs::File::create(path).unwrap(), size);
    }
    tree
}

/// Les 373 fichiers et leurs 10 dossiers sont tous dans l'index.
fn wait_heavy(h: &mut App<'static>) {
    settle(h, "indexation", |h| has_text(h, "Disque : 383 éléments"));
}

fn open_space(h: &mut Harness<'static, deep_search::ui::App>) {
    h.key_press_modifiers(Modifiers::COMMAND, Key::D);
    settle(h, "vue de l'espace", |h| h.state().space_ready());
    std::thread::sleep(Duration::from_millis(260));
    steps(h, 4);
}

fn wait_folder(h: &mut App<'static>, folder: &std::path::Path) {
    let wanted = folder.to_owned();
    settle(h, "changement de dossier", move |h| h.state().space_ready() && h.state().space_folder() == Some(wanted.clone()));
    std::thread::sleep(Duration::from_millis(260));
    steps(h, 4);
}

#[test]
fn the_space_view_shows_what_fills_the_disk() {
    let _gpu = gpu();
    let tree = heavy_tree("espace");
    for (theme, zoom, size, name) in [
        (deep_search::ui::ThemeChoice::Dark, 1.0, egui::vec2(1180.0, 760.0), "sombre"),
        (deep_search::ui::ThemeChoice::Light, 1.0, egui::vec2(1180.0, 760.0), "clair"),
        (deep_search::ui::ThemeChoice::Dark, 1.5, egui::vec2(1500.0, 900.0), "150"),
        (deep_search::ui::ThemeChoice::Light, 1.0, egui::vec2(640.0, 420.0), "petite"),
    ] {
        let settings = Settings { theme, zoom, ..french() };
        let mut h = app_harness(&tree, size, settings);
        wait_heavy(&mut h);
        open_space(&mut h);
        capture(&mut h, &format!("espace-{name}"));
        assert_eq!(h.state().panic_count(), 0);
    }
}

/// Presse deux fois de suite au même endroit, comme une vraie souris.
fn double_click(h: &mut App<'static>, at: egui::Pos2) {
    h.hover_at(at);
    h.step();
    for pressed in [true, false, true, false] {
        let button = egui::PointerButton::Primary;
        h.event(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
}

fn tile(h: &App<'static>, path: &std::path::Path) -> egui::Pos2 {
    h.state().space_tile(path).unwrap_or_else(|| panic!("{} n'a pas de case", path.display()))
}

#[test]
fn the_map_is_explored_with_the_mouse_and_never_opens_a_file_by_accident() {
    let _gpu = gpu();
    let tree = heavy_tree("carte");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    wait_heavy(&mut h);
    open_space(&mut h);
    assert_eq!(h.state().space_folder(), Some(tree.root.clone()));
    let games = tree.root.join("Jeux");
    let adventure = games.join("Aventure");

    // Le bandeau d'un dossier y fait entrer.
    let at = tile(&h, &games);
    double_click(&mut h, at);
    wait_folder(&mut h, &games);
    capture(&mut h, "espace-dossier");

    // Un fichier rangé plus bas mène à son dossier, sans s'ouvrir.
    let program = adventure.join("aventure.exe");
    let at = tile(&h, &program);
    double_click(&mut h, at);
    wait_folder(&mut h, &adventure);
    let at = tile(&h, &program);
    double_click(&mut h, at);
    steps(&mut h, 10);
    assert_eq!(h.state().space_folder(), Some(adventure.clone()));
    assert_eq!(h.state().space_selected(), Some(program.clone()));
    assert!(log.calls().is_empty(), "la carte n'ouvre jamais un fichier : {:?}", log.calls());

    // En remontant, le dossier quitté reste désigné.
    h.key_press(Key::Backspace);
    wait_folder(&mut h, &games);
    assert_eq!(h.state().space_selected(), Some(adventure));

    // Dans la liste, un programme demande confirmation avant de s'ouvrir.
    h.get_by_label("Plus gros fichiers").click();
    settle(&mut h, "plus gros fichiers", |h| has_text(h, "aventure.exe, "));
    h.get_by_label_contains("aventure.exe, ").click();
    settle(&mut h, "choix du programme", |h| h.state().space_selected() == Some(program.clone()));
    h.key_press(Key::Enter);
    settle(&mut h, "confirmation", |h| has_text(h, "Ce fichier peut lancer un programme"));
    assert!(log.calls().is_empty());
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn the_space_view_follows_the_keyboard_and_gives_way_to_a_new_search() {
    let _gpu = gpu();
    let tree = heavy_tree("clavier");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Ok(()));
    wait_heavy(&mut h);
    type_query(&mut h, "panorama");
    settle(&mut h, "recherche", |h| has_text(h, "panorama.tif, "));
    open_space(&mut h);

    // Du plus gros au plus petit : Jeux, Vidéos.
    h.key_press(Key::ArrowDown);
    steps(&mut h, 3);
    assert_eq!(h.state().space_selected(), Some(tree.root.join("Jeux")));
    h.key_press(Key::ArrowDown);
    steps(&mut h, 3);
    let videos = tree.root.join("Vidéos");
    assert_eq!(h.state().space_selected(), Some(videos.clone()));
    h.key_press(Key::Enter);
    wait_folder(&mut h, &videos);
    h.key_press(Key::End);
    steps(&mut h, 3);
    let film = videos.join("Tutoriel.mkv");
    assert_eq!(h.state().space_selected(), Some(film.clone()));
    h.key_press(Key::Enter);
    settle(&mut h, "ouverture", |_| !log.calls().is_empty());
    assert_eq!(log.calls(), [(ShellAction::Open, film)]);
    assert_eq!(h.state().query(), "panorama", "l'ancienne recherche attend");

    // Fermer rend les résultats, inchangés.
    h.key_press(Key::Escape);
    settle(&mut h, "retour aux résultats", |h| h.state().space_folder().is_none() && has_text(h, "panorama.tif, "));

    // Écrire dans la vue commence une autre recherche, sans perdre de lettre.
    open_space(&mut h);
    type_text(&mut h, "mariage");
    settle(&mut h, "nouvelle recherche", |h| h.state().query() == "mariage" && has_text(h, "Mariage, "));
    assert!(h.state().space_folder().is_none());
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn sizes_are_right_and_follow_the_disk() {
    let _gpu = gpu();
    let tree = heavy_tree("tailles");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    wait_heavy(&mut h);
    open_space(&mut h);
    assert!(has_text(&h, "dans 373 fichiers"));
    for line in ["Jeux, 84 Mo", "Vidéos, 62 Mo", "Archives, 35 Mo", "modèle.safetensors, 24 Mo"] {
        assert!(has_text(&h, line), "{line}");
    }
    h.get_by_label("Plus gros fichiers").click();
    settle(&mut h, "plus gros fichiers", |h| has_text(h, "niveaux.pak, 46 Mo"));
    assert!(row_top(&h, "niveaux.pak") < row_top(&h, "cérémonie.mp4"));
    capture(&mut h, "espace-plus-gros");
    h.get_by_label("Extensions").click();
    settle(&mut h, "extensions", |h| has_text(h, ".tif, 8 Mo"));
    capture(&mut h, "espace-extensions");

    // Un fichier disparaît : le compte suit à la demande.
    std::fs::remove_file(tree.root.join("Jeux/Aventure/niveaux.pak")).unwrap();
    settle(&mut h, "index à jour", |h| has_text(h, "Disque : 382 éléments"));
    h.key_press(Key::F5);
    settle(&mut h, "tailles à jour", |h| has_text(h, "dans 372 fichiers"));
    h.get_by_label("Contenu").click();
    settle(&mut h, "contenu à jour", |h| has_text(h, "Jeux, 38 Mo"));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn a_result_leads_to_its_place_on_the_map() {
    let _gpu = gpu();
    let tree = heavy_tree("depuis");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    wait_heavy(&mut h);
    type_query(&mut h, "soirée");
    settle(&mut h, "recherche", |h| has_text(h, "soirée.mp4, "));
    h.get_by_label_contains("soirée.mp4, ").click_secondary();
    settle(&mut h, "menu", |h| has_text(h, "Voir la place occupée"));
    h.get_by_label_contains("Voir la place occupée").click();
    wait_folder(&mut h, &tree.root.join("Vidéos/Mariage"));
    assert_eq!(h.state().space_selected(), Some(tree.root.join("Vidéos/Mariage/soirée.mp4")));

    // Le menu de la carte, puis le retour à une recherche dans ce dossier.
    let at = tile(&h, &tree.root.join("Vidéos/Mariage/cérémonie.mp4"));
    h.hover_at(at);
    h.step();
    for pressed in [true, false] {
        let button = egui::PointerButton::Secondary;
        h.event(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    settle(&mut h, "menu de la carte", |h| has_text(h, "Chercher dans le même dossier"));
    capture(&mut h, "espace-menu");
    h.get_by_label_contains("Chercher dans le même dossier").click();
    settle(&mut h, "recherche dans le dossier", |h| h.state().query().starts_with("dans:"));
    settle(&mut h, "résultats du dossier", |h| has_text(h, "cérémonie.mp4, "));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn the_space_view_survives_every_window_size() {
    let _gpu = gpu();
    let tree = heavy_tree("dimensions");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    wait_heavy(&mut h);
    open_space(&mut h);
    for size in [egui::vec2(640.0, 420.0), egui::vec2(900.0, 430.0), egui::vec2(700.0, 900.0), egui::vec2(1600.0, 1000.0)] {
        h.set_size(size);
        settle(&mut h, "nouvelle taille", |h| h.state().space_ready());
        assert!(h.state().space_tile(&tree.root.join("Jeux")).is_some(), "{size:?}");
        if size.y >= 560.0 {
            // Moins d'extensions nommées quand la place manque, mais toujours une seule ligne.
            let (main, others) = (h.get_by_label(".mp4, 53 Mo").rect(), h.get_by_label_contains(" autres").rect());
            assert!((main.center().y - others.center().y).abs() < 4.0, "{size:?} : {main:?} {others:?}");
            assert!(others.right() < size.x, "{size:?} : {others:?}");
            capture(&mut h, &format!("espace-{}", size.x));
        }
        if size.x < 760.0 {
            for tab in ["Contenu", "Plus gros fichiers", "Extensions", "Carte"] {
                h.get_by_label(tab).click();
                steps(&mut h, 4);
            }
        }
        assert_eq!(h.state().panic_count(), 0, "{size:?}");
    }
}

#[test]
fn an_extension_stands_out_then_leads_to_its_files() {
    let _gpu = gpu();
    let tree = heavy_tree("extensions");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    wait_heavy(&mut h);
    open_space(&mut h);
    // Sous la barre, sans rien ouvrir : les extensions les plus lourdes, puis les autres.
    for line in [".mp4, 53 Mo", ".pak, 46 Mo", ".zip, 28 Mo"] {
        assert!(has_text(&h, line), "{line}");
    }
    h.get_by_label(".mp4, 53 Mo").click();
    settle(&mut h, "résumé de l'extension", |h| has_text(h, "53 Mo dans 2 fichiers, 21"));
    capture(&mut h, "espace-extension");
    let games = tile(&h, &tree.root.join("Jeux/Aventure"));
    double_click(&mut h, games);
    wait_folder(&mut h, &tree.root.join("Jeux/Aventure"));

    // Échap remontre tout avant de fermer.
    h.get_by_label(".pak, 46 Mo").click();
    settle(&mut h, "autre extension", |h| has_text(h, "Tout montrer"));
    h.key_press(Key::Escape);
    settle(&mut h, "tout est remontré", |h| !has_text(h, "Tout montrer"));
    assert_eq!(h.state().space_folder(), Some(tree.root.join("Jeux/Aventure")));

    h.key_press(Key::Backspace);
    wait_folder(&mut h, &tree.root.join("Jeux"));
    h.key_press(Key::Backspace);
    wait_folder(&mut h, &tree.root);
    h.get_by_label(".mp4, 53 Mo").click();
    settle(&mut h, "lien vers les fichiers", |h| has_text(h, "Voir ces fichiers"));
    h.get_by_label("Voir ces fichiers").click();
    settle(&mut h, "les deux films", |h| h.state().space_folder().is_none() && has_text(h, "cérémonie.mp4, ") && has_text(h, "soirée.mp4, "));
    assert!(row_top(&h, "cérémonie.mp4") < row_top(&h, "soirée.mp4"), "la plus lourde d'abord");
    assert!(!has_text(&h, "Tutoriel.mkv"));
    assert_eq!(h.state().panic_count(), 0);
}

/// Suppressions demandées pendant un essai. Rien ne part dans la vraie Corbeille : ce qui
/// doit y aller est rangé à côté de l'arborescence.
#[derive(Clone, Default)]
struct Bin(Arc<Mutex<Vec<(Removal, PathBuf)>>>);

impl Bin {
    fn calls(&self) -> Vec<(Removal, PathBuf)> {
        self.0.lock().unwrap().clone()
    }
    fn remover(&self, tree: &Tree, refuse: Option<RemoveError>) -> Remover {
        let (log, bin) = (self.0.clone(), tree.base.join("corbeille"));
        std::fs::create_dir_all(&bin).unwrap();
        Arc::new(move |how, path, is_dir| {
            log.lock().unwrap().push((how, path.to_owned()));
            assert_eq!(path.is_dir(), is_dir);
            match (how, &refuse) {
                (Removal::Recycle, Some(error)) => return Err(error.clone()),
                (Removal::Recycle, None) => std::fs::rename(path, bin.join(path.file_name().unwrap())).unwrap(),
                (Removal::Erase, _) if is_dir => std::fs::remove_dir_all(path).unwrap(),
                (Removal::Erase, _) => std::fs::remove_file(path).unwrap(),
            }
            Ok(how)
        })
    }
}

fn bin_harness(tree: &Tree, bin: &Bin, refuse: Option<RemoveError>, settings: Settings) -> App<'static> {
    let (data, root, remover) = (tree.data.clone(), tree.root.clone(), bin.remover(tree, refuse));
    let settings = Settings { folders: vec![root.clone()], enabled_roots: Some(vec![root]), ..settings };
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .with_size(egui::vec2(1180.0, 760.0))
        .with_step_dt(0.05)
        .with_max_steps(400)
        .wgpu()
        .build_eframe(move |cc| build_app(cc, data, settings, None, true).with_remover(remover));
    wait_heavy(&mut h);
    open_space(&mut h);
    h
}

fn pick(h: &mut App<'static>, label: &str, path: PathBuf) {
    h.get_by_label_contains(label).click();
    settle(h, "choix", move |h| h.state().space_selected() == Some(path.clone()));
}

#[test]
fn removed_files_are_struck_out_and_the_map_stays_still() {
    let _gpu = gpu();
    for (theme, name) in [(deep_search::ui::ThemeChoice::Dark, "sombre"), (deep_search::ui::ThemeChoice::Light, "clair")] {
        let tree = heavy_tree("supprimer");
        let bin = Bin::default();
        let mut h = bin_harness(&tree, &bin, None, Settings { theme, ..french() });
        let adventure = tree.root.join("Jeux/Aventure");
        let level = adventure.join("niveaux.pak");
        let places = [&level, &tree.root.join("Archives"), &tree.root.join("Vidéos/Mariage/soirée.mp4")].map(|p| tile(&h, p));

        // Un fichier part tout de suite, sans question : la Corbeille le garde.
        h.get_by_label("Plus gros fichiers").click();
        settle(&mut h, "plus gros fichiers", |h| has_text(h, "niveaux.pak, 46 Mo"));
        pick(&mut h, "niveaux.pak, 46 Mo", level.clone());
        h.key_press(Key::Delete);
        settle(&mut h, "fichier barré", |h| has_text(h, "niveaux.pak, 46 Mo, supprimé"));
        assert!(!level.exists());
        assert_eq!(bin.calls(), [(Removal::Recycle, level.clone())]);
        assert!(has_text(&h, "46 Mo supprimés") && has_text(&h, "Dans la Corbeille"));
        capture(&mut h, &format!("suppression-{name}"));

        // Une seconde fois : il n'y a plus rien à supprimer, ni à ouvrir.
        h.key_press(Key::Delete);
        h.key_press(Key::Enter);
        settle(&mut h, "refus d'ouvrir", |h| has_text(h, "Cet élément a été supprimé."));
        assert_eq!(bin.calls().len(), 1);

        // L'index suit le disque, la vue ne bouge pas, même en changeant de taille ou de dossier.
        settle(&mut h, "index à jour", |h| has_text(h, "Disque : 382 éléments"));
        std::thread::sleep(Duration::from_millis(900));
        steps(&mut h, 6);
        assert_eq!([&level, &tree.root.join("Archives"), &tree.root.join("Vidéos/Mariage/soirée.mp4")].map(|p| tile(&h, p)), places);
        assert!(has_text(&h, "dans 373 fichiers"));
        h.get_by_label("Contenu").click();
        // Assez longtemps pour que ce clic ne compte pas dans le double-clic qui suit.
        steps(&mut h, 20);
        let at = tile(&h, &adventure);
        double_click(&mut h, at);
        wait_folder(&mut h, &adventure);
        assert!(has_text(&h, "niveaux.pak, 46 Mo, supprimé") && has_text(&h, "sons.bank, 12 Mo"));
        assert!(!has_text(&h, "sons.bank, 12 Mo, supprimé"));
        capture(&mut h, &format!("suppression-dossier-{name}"));

        // Actualiser recalcule tout sans lui.
        h.key_press(Key::F5);
        settle(&mut h, "carte recalculée", |h| !has_text(h, "niveaux.pak") && !has_text(h, "supprimés"));
        assert!(has_text(&h, "dans 2 fichiers"));
        assert_eq!(h.state().panic_count(), 0);
    }
}

#[test]
fn removing_a_folder_or_for_good_is_confirmed_first() {
    let _gpu = gpu();
    let tree = heavy_tree("confirmer");
    let bin = Bin::default();
    let mut h = bin_harness(&tree, &bin, None, french());
    let videos = tree.root.join("Vidéos");
    pick(&mut h, "Vidéos, 62 Mo", videos.clone());
    h.key_press(Key::Delete);
    settle(&mut h, "question", |h| has_text(h, "Mettre ce dossier à la Corbeille ?"));
    assert!(has_text(&h, "Il contient 3 fichiers, 62 Mo en tout."));
    capture(&mut h, "suppression-question");
    // Entrée presse le bouton qui a le focus : elle annule.
    h.key_press(Key::Enter);
    settle(&mut h, "annulation", |h| !has_text(h, "Mettre ce dossier"));
    assert!(bin.calls().is_empty() && videos.exists());

    h.key_press(Key::Delete);
    settle(&mut h, "question", |h| has_text(h, "Mettre ce dossier à la Corbeille ?"));
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Mettre à la Corbeille").click();
    settle(&mut h, "dossier barré", |h| has_text(h, "Vidéos, 62 Mo, supprimé"));
    assert!(!videos.exists());
    // Ce qu'il contenait est parti avec lui.
    h.get_by_label("Plus gros fichiers").click();
    settle(&mut h, "contenu barré", |h| has_text(h, "cérémonie.mp4, 34 Mo, supprimé") && has_text(h, "niveaux.pak, 46 Mo"));
    assert!(!has_text(&h, "niveaux.pak, 46 Mo, supprimé"));
    capture(&mut h, "suppression-contenu");

    // Pour de bon : toujours une question, y compris quand Windows transforme Maj+Suppr en « couper ».
    let backup = tree.root.join("Archives/sauvegarde 2023.zip");
    pick(&mut h, "sauvegarde 2023.zip, 28 Mo", backup.clone());
    h.event(egui::Event::Cut);
    steps(&mut h, 3);
    assert!(!has_text(&h, "Supprimer définitivement ?"), "Ctrl+X ne supprime rien");
    h.key_press_modifiers(Modifiers::SHIFT, Key::Delete);
    settle(&mut h, "question", |h| has_text(h, "Supprimer définitivement ?"));
    assert!(has_text(&h, "Vous ne pourrez pas le récupérer.") && backup.exists());
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Supprimer définitivement").click();
    settle(&mut h, "fichier barré", |h| has_text(h, "sauvegarde 2023.zip, 28 Mo, supprimé"));
    assert_eq!(bin.calls(), [(Removal::Recycle, videos), (Removal::Erase, backup)]);
    assert!(has_text(&h, "90 Mo supprimés"));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn what_the_bin_refuses_stays_until_the_user_decides() {
    let _gpu = gpu();
    let tree = heavy_tree("refus");
    let bin = Bin::default();
    let mut h = bin_harness(&tree, &bin, Some(RemoveError::NoBin), french());
    let model = tree.root.join("modèle.safetensors");
    pick(&mut h, "modèle.safetensors, 24 Mo", model.clone());
    h.get_by_label("Mettre à la Corbeille").click();
    settle(&mut h, "refus", |h| has_text(h, "La Corbeille ne peut pas le garder"));
    capture(&mut h, "suppression-refus");
    h.key_press(Key::Escape);
    settle(&mut h, "abandon", |h| !has_text(h, "La Corbeille ne peut pas le garder"));
    assert!(model.exists() && !has_text(&h, "supprimé"));
    assert_eq!(h.state().space_folder(), Some(tree.root.clone()), "Échap ne ferme que la question");

    // Le menu de la carte mène au même endroit.
    let at = tile(&h, &model);
    h.hover_at(at);
    h.step();
    for pressed in [true, false] {
        let button = egui::PointerButton::Secondary;
        h.event(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    settle(&mut h, "menu", |h| has_text(h, "Supprimer définitivement…"));
    capture(&mut h, "suppression-menu");
    h.get_by_label_contains("Supprimer définitivement…").click();
    settle(&mut h, "question", |h| has_text(h, "Supprimer définitivement ?"));
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Supprimer définitivement").click();
    settle(&mut h, "fichier barré", |h| has_text(h, "modèle.safetensors, 24 Mo, supprimé"));
    assert!(!model.exists());
    assert_eq!(h.state().panic_count(), 0);

    // Un fichier occupé reste là, et la raison est dite.
    let tree = heavy_tree("occupe");
    let busy = RemoveError::Failed("Un programme s'en sert.".to_owned());
    let mut h = bin_harness(&tree, &Bin::default(), Some(busy), french());
    pick(&mut h, "modèle.safetensors, 24 Mo", tree.root.join("modèle.safetensors"));
    h.key_press(Key::Delete);
    settle(&mut h, "raison", |h| has_text(h, "Un programme s'en sert."));
    assert!(!has_text(&h, "24 Mo, supprimé"));
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn an_empty_list_fills_up_even_while_the_window_is_in_the_background() {
    let _gpu = gpu();
    let tree = Tree::new("arriere_plan");
    let mut h = app_harness(&tree, egui::vec2(1100.0, 700.0), french());
    // La recherche part avant que l'index soit prêt, dans une fenêtre qui n'a pas le focus.
    let in_background = |h: &mut App<'_>| {
        let viewport = h.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.focused = Some(false);
    };
    in_background(&mut h);
    type_query(&mut h, "arrivé après");
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        in_background(&mut h);
        h.step();
        std::thread::sleep(Duration::from_millis(15));
    }
    std::fs::write(tree.root.join("Documents/arrivé après.txt"), b"x").unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while !has_text(&h, "arrivé après.txt") {
        assert!(Instant::now() < deadline, "la liste est restée vide");
        in_background(&mut h);
        h.step();
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn a_program_only_its_content_betrays_still_needs_an_agreement() {
    let _gpu = gpu();
    let tree = Tree::new("consentement");
    let log = ShellLog::default();
    let mut h = shell_harness(&tree, &log, Err(ShellError::NeedsConsent));
    type_query(&mut h, "annuel");
    settle(&mut h, "résultat", |h| has_text(h, "rapport annuel.txt"));
    h.key_press(Key::Enter);
    settle(&mut h, "question", |h| has_text(h, "Ouvrir quand même"));
    h.get_by_label("Ouvrir quand même").click();
    settle(&mut h, "accord", |_| log.calls().len() == 2);
    let asked: Vec<ShellAction> = log.calls().iter().map(|c| c.0).collect();
    assert_eq!(asked, [ShellAction::Open, ShellAction::OpenAnyway]);
}

// ---------------------------------------------------------------------------
// En anglais
// ---------------------------------------------------------------------------

/// Une arborescence anglaise : le moindre accent à l'écran trahit un texte oublié.
fn english_tree(tag: &str) -> Tree {
    const MB: u64 = 1 << 20;
    let tree = Tree::empty(tag, "Disk");
    let texts: &[(&str, &[u8])] = &[
        ("Documents/Accounting/Invoice_ACME_2024.pdf", b"%PDF-1.4"),
        ("Documents/Accounting/invoice_hosting.pdf", b"%PDF-1.4"),
        ("Documents/Reports/Final_Report_2024.docx", b"PK"),
        ("Documents/Reports/annual report.txt", b"The annual report covers the budget.\nSecond line."),
        ("Documents/Reports/draft report.txt", b"notes\n"),
        ("Projects/deep_search/gui_search.py", b"import os\n"),
        ("Downloads/installer.exe", b"MZ"),
    ];
    for (name, body) in texts {
        let path = tree.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let mut heavy: Vec<(String, u64)> = [
        ("Games/Odyssey/levels.pak", 46),
        ("Games/Odyssey/sounds.bank", 12),
        ("Games/Odyssey/odyssey.exe", 5),
        ("Games/Racing/tracks.ucas", 21),
        ("Videos/Wedding/ceremony.mp4", 34),
        ("Videos/Wedding/evening.mp4", 19),
        ("Videos/Tutorial.mkv", 9),
        ("Pictures/panorama.tif", 8),
        ("Documents/thesis.pdf", 6),
        ("Documents/measurements.csv", 3),
        ("Archives/backup 2023.zip", 28),
        ("Archives/old projects.7z", 7),
        ("model.safetensors", 24),
    ]
    .iter()
    .map(|(name, mb)| ((*name).to_owned(), mb * MB))
    .collect();
    heavy.extend((0..60).map(|i| (format!("Pictures/Holidays/IMG_{i:03}.jpg"), 200_000 + 9_000 * i)));
    for (name, size) in heavy {
        let path = tree.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        reserve(&std::fs::File::create(path).unwrap(), size);
    }
    tree
}

/// Aucun texte de cet écran n'est resté en français.
fn assert_english(h: &App<'_>, screen: &str) {
    const WORDS: [&str; 12] = ["le", "la", "les", "des", "du", "dans", "de", "une", "est", "sur", "et", "aucun"];
    let nodes: Vec<String> = h
        .query_all_by_label_contains("")
        .filter_map(|n| n.accesskit_node().label())
        .filter(|label| label != "Français")
        .collect();
    assert!(nodes.len() > 10, "{screen} : écran presque vide, {nodes:?}");
    for label in nodes {
        let accented = label.chars().any(|c| "éèêëàâçùûôîïœÉÈÀÇ«»".contains(c));
        let french = label.to_lowercase().split(|c: char| !c.is_alphabetic()).any(|w| WORDS.contains(&w));
        assert!(!accented && !french, "{screen} : « {label} »");
    }
}

/// Le premier de ce nom : la phrase comprise, plus bas, peut porter le même mot.
fn click_filter(h: &App<'_>, name: &str) {
    h.get_all_by_label(name).next().unwrap().click();
}

fn check(h: &mut App<'static>, screen: &str) {
    capture(h, &format!("en-{screen}"));
    assert_english(h, screen);
}

#[test]
fn the_search_speaks_english_from_start_to_finish() {
    let _gpu = gpu();
    let tree = english_tree("english");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), english());
    settle(&mut h, "accueil", |h| has_text(h, "Recently modified in your folders") && has_text(h, "Disk: 94 items"));
    check(&mut h, "home");

    type_query(&mut h, "reprot");
    settle(&mut h, "correction", |h| has_text(h, "Did you mean"));
    assert!(has_text(&h, "Final_Report_2024.docx"));
    check(&mut h, "typo");

    type_query(&mut h, "annual report");
    settle(&mut h, "aperçu", |h| has_text(h, "The annual report covers"));
    check(&mut h, "results");
    h.get_by_label_contains("annual report.txt, ").click_secondary();
    settle(&mut h, "menu", |h| has_text(h, "Copy the path"));
    check(&mut h, "menu");
    h.key_press(Key::Escape);
    steps(&mut h, 4);

    type_query(&mut h, "pdf invoice over 1 byte");
    settle(&mut h, "reformulation", |h| has_text(h, "PDFs") && has_text(h, "over 1 B") && has_text(h, "whose name contains “invoice”"));
    assert!(has_text(&h, "Invoice_ACME_2024.pdf") && !has_text(&h, "thesis.pdf"));
    check(&mut h, "plain-words");

    // Le filtre des dossiers écrit un mot anglais dans la recherche, et le retire.
    type_query(&mut h, "games");
    settle(&mut h, "dossier trouvé", |h| has_text(h, "Games, "));
    click_filter(&h, "Folders");
    settle(&mut h, "filtre", |h| h.state().query() == "games type:folder");
    h.get_by_label("All").click();
    settle(&mut h, "sans filtre", |h| h.state().query() == "games");

    type_query(&mut h, "size:huge");
    settle(&mut h, "erreur", |h| has_text(h, "Unreadable size"));
    check(&mut h, "error");

    type_query(&mut h, "xqzwvkjh type:image");
    settle(&mut h, "aucun résultat", |h| has_text(h, "Nothing matches “xqzwvkjh"));
    check(&mut h, "nothing");
    h.get_by_label("Search for these words inside files").click();
    settle(&mut h, "contenu", |h| h.state().content_mode());
    type_query(&mut h, "budget");
    settle(&mut h, "contenu trouvé", |h| has_text(h, "read contains these words") && has_text(h, "annual report.txt, "));
    check(&mut h, "inside-files");
    h.get_by_label("Inside files").click();
    steps(&mut h, 2);

    h.get_by_label_contains("Drives and folders: Disk").click();
    settle(&mut h, "lecteurs", |h| has_text(h, "Indexed drives and folders"));
    capture(&mut h, "en-drives");
    h.key_press(Key::Escape);
    steps(&mut h, 3);

    type_query(&mut h, "installer");
    settle(&mut h, "programme", |h| has_text(h, "installer.exe, "));
    h.key_press(Key::Enter);
    settle(&mut h, "question", |h| has_text(h, "This file can run a program"));
    check(&mut h, "risky");
    h.key_press(Key::Enter);
    settle(&mut h, "annulation", |h| !has_text(h, "This file can run a program"));

    h.key_press(Key::F1);
    settle(&mut h, "aide", |h| has_text(h, "Search the way you speak"));
    capture(&mut h, "en-help");
    h.key_press(Key::Escape);
    settle(&mut h, "fermeture", |h| !has_text(h, "Search the way you speak"));
    h.get_by_label("Settings").click();
    settle(&mut h, "réglages", |h| has_text(h, "Privacy"));
    check(&mut h, "settings");
    h.key_press(Key::Escape);
    settle(&mut h, "fermeture des réglages", |h| !has_text(h, "Privacy"));
    h.set_size(egui::vec2(640.0, 420.0));
    steps(&mut h, 6);
    check(&mut h, "small");
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn the_disk_map_speaks_english_from_start_to_finish() {
    let _gpu = gpu();
    let tree = english_tree("english_map");
    let bin = Bin::default();
    let bin_name = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
    let to_bin = format!("Move to the {bin_name}");
    let (data, root, remover) = (tree.data.clone(), tree.root.clone(), bin.remover(&tree, None));
    let settings = Settings { folders: vec![root.clone()], enabled_roots: Some(vec![root]), ..english() };
    let mut h: App<'static> = Harness::builder()
        .allow_missing_glyphs()
        .with_size(egui::vec2(1180.0, 760.0))
        .with_step_dt(0.05)
        .with_max_steps(400)
        .wgpu()
        .build_eframe(move |cc| build_app(cc, data, settings, None, true).with_remover(remover));
    settle(&mut h, "indexation", |h| has_text(h, "Disk: 94 items"));
    open_space(&mut h);
    check(&mut h, "map");

    h.get_by_label("Largest files").click();
    settle(&mut h, "plus gros fichiers", |h| has_text(h, "levels.pak, 46 MB"));
    pick(&mut h, "levels.pak, 46 MB", tree.root.join("Games/Odyssey/levels.pak"));
    h.key_press(Key::Delete);
    settle(&mut h, "fichier barré", |h| has_text(h, "levels.pak, 46 MB, deleted"));
    assert!(has_text(&h, "46 MB deleted") && has_text(&h, &format!("In the {bin_name}")));
    pick(&mut h, "ceremony.mp4, 34 MB", tree.root.join("Videos/Wedding/ceremony.mp4"));
    h.key_press(Key::Delete);
    settle(&mut h, "second fichier barré", |h| has_text(h, "ceremony.mp4, 34 MB, deleted"));
    h.get_by_label_contains("backup 2023.zip, 28 MB").click_secondary();
    settle(&mut h, "menu", |h| has_text(h, "Delete for good…"));
    check(&mut h, "map-menu");
    h.key_press(Key::Escape);
    steps(&mut h, 4);
    check(&mut h, "deleted");

    // Un dossier se confirme, et la question dit ce qu'il contient.
    h.get_by_label("Contents").click();
    settle(&mut h, "contenu", |h| has_text(h, "Archives, 35 MB"));
    pick(&mut h, "Archives, 35 MB", tree.root.join("Archives"));
    h.key_press(Key::Delete);
    settle(&mut h, "question", |h| has_text(h, "It contains 2 files, 35 MB in all."));
    check(&mut h, "map-question");
    h.get_by_role_and_label(egui::accesskit::Role::Button, &to_bin).click();
    settle(&mut h, "dossier barré", |h| has_text(h, "Archives, 35 MB, deleted"));

    h.get_by_label("Extensions").click();
    settle(&mut h, "extensions", |h| has_text(h, "Highlight") || has_text(h, ".mp4  ") || has_text(h, ".mp4, 53 MB"));
    check(&mut h, "map-extensions");
    h.set_size(egui::vec2(640.0, 420.0));
    steps(&mut h, 6);
    check(&mut h, "map-small");
    assert_eq!(h.state().panic_count(), 0);
}

#[test]
fn the_language_changes_on_the_spot_and_is_remembered() {
    let _gpu = gpu();
    let tree = english_tree("language");
    let mut h = app_harness(&tree, egui::vec2(1180.0, 760.0), french());
    type_query(&mut h, "pdf invoice");
    settle(&mut h, "résultats", |h| has_text(h, "Des PDF") && has_text(h, "Invoice_ACME_2024.pdf"));
    let chosen = h.state().selected_path();
    assert!(chosen.is_some() && has_text(&h, "Taille"));

    h.get_by_label("Réglages").click();
    settle(&mut h, "réglages", |h| has_text(h, "Vie privée"));
    h.get_by_label("English").click();
    // La fenêtre reste ouverte, et tout ce qui était déjà écrit se traduit.
    settle(&mut h, "réglages en anglais", |h| has_text(h, "Privacy") && has_text(h, "PDFs") && !has_text(h, "Des PDF"));
    steps(&mut h, 10);
    assert_english(&h, "après le changement");
    assert_eq!(h.state().selected_path(), chosen, "le fichier choisi reste choisi");
    let saved = || std::fs::read_to_string(tree.data.join("settings.json")).unwrap_or_default();
    settle(&mut h, "enregistrement", |_| saved().contains("\"language\": \"English\""));

    // Un filtre posé dans une langue se retire dans l'autre.
    h.key_press(Key::Escape);
    settle(&mut h, "fermeture", |h| !has_text(h, "Privacy"));
    type_query(&mut h, "games type:dossier");
    settle(&mut h, "filtre français", |h| has_text(h, "Games, "));
    click_filter(&h, "Folders");
    settle(&mut h, "filtre retiré", |h| h.state().query() == "games");

    h.get_by_label("Settings").click();
    settle(&mut h, "réglages", |h| has_text(h, "Privacy"));
    h.get_by_label("Français").click();
    settle(&mut h, "retour au français", |h| has_text(h, "Vie privée") && !has_text(h, "Privacy"));
    assert_eq!(h.state().panic_count(), 0);
}
