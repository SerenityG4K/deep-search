//! Recherche en ligne de commande, avec le même moteur et le même index que l'interface.
//!
//! Exemples :
//!   dsq "facture edf 2024"
//!   dsq --limit 5 --root D:\ "gros pdf de la semaine dernière"
//!   dsq --contenu "mot de passe"
//!   dsq --espace C:\Users
//!   dsq --stats
//!
//! Les options ont un nom anglais et, pour certaines, un nom français. Les textes suivent la
//! langue choisie dans l'interface, ou celle du système.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deep_search::engine::content;
use deep_search::engine::export::format_datetime;
use deep_search::engine::query::format_size;
use deep_search::engine::search::SearchOptions;
use deep_search::engine::service::{Engine, EngineConfig, EngineEvent, RootPhase, SearchRequest, unix_now};
use deep_search::engine::space::{EVERYTHING, Family, Item, SpaceTree};
use deep_search::engine::text::display_safe;
use deep_search::engine::query::quoted;
use deep_search::lang::{Both, FILES, Noun};
use deep_search::platform;
use deep_search::ui::settings::Settings;
use deep_search::{t, tf};
use time::UtcOffset;

struct Args {
    query: Vec<String>,
    roots: Vec<PathBuf>,
    limit: usize,
    strict: bool,
    content: bool,
    stats: bool,
    bench: bool,
    /// Montrer ce qui prend de la place, dans ce dossier ou partout.
    space: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        query: Vec::new(),
        roots: Vec::new(),
        limit: 20,
        strict: false,
        content: false,
        stats: false,
        bench: false,
        space: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--root" => a.roots.push(PathBuf::from(it.next().ok_or(t!("--root attend un chemin", "--root needs a path"))?)),
            "--limit" => {
                a.limit = it.next().and_then(|v| v.parse().ok()).ok_or(t!("--limit attend un nombre", "--limit needs a number"))?;
            }
            "--strict" => a.strict = true,
            "--contenu" | "--content" => a.content = true,
            "--stats" => a.stats = true,
            "--bench" => a.bench = true,
            "--espace" | "--space" => a.space = Some(PathBuf::new()),
            "--help" | "-h" => return Err(String::new()),
            _ => a.query.push(arg),
        }
    }
    if a.space.is_some() {
        a.space = Some(PathBuf::from(a.query.join(" ")));
        a.query.clear();
    }
    Ok(a)
}

const USAGE: Both = Both(
    "Usage : dsq [--root CHEMIN]... [--limit N] [--strict] [--contenu] [--stats] [--bench] [REQUÊTE]\n        dsq --espace [--limit N] [DOSSIER]",
    "Usage: dsq [--root PATH]... [--limit N] [--strict] [--content] [--stats] [--bench] [QUERY]\n       dsq --space [--limit N] [FOLDER]",
);

const ITEMS: Noun = Noun(Both("élément", "item"), Both("éléments", "items"));
const FOLDERS: Noun = Noun(Both("dossier", "folder"), Both("dossiers", "folders"));

/// Un nombre et son nom, sans séparateur de milliers : un script peut relire ces lignes.
fn count(n: u64, noun: Noun) -> String {
    format!("{n} {}", noun.agreed(n))
}

fn main() {
    if let Some(path) = std::env::args().nth(2).filter(|_| std::env::args().nth(1).as_deref() == Some("--extract-pdf")) {
        std::process::exit(content::run_pdf_worker(std::path::Path::new(&path)));
    }
    let settings = Settings::load(&platform::data_dir().join("settings.json"));
    settings.language.apply();
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            eprintln!("{}", USAGE.text());
            std::process::exit(2);
        }
    };

    let started = Instant::now();
    let engine = Engine::start(
        EngineConfig {
            data_dir: platform::data_dir(),
            enabled: (!args.roots.is_empty()).then(|| args.roots.clone()),
            folders: args.roots.iter().filter(|r| r.as_os_str().len() > 3).cloned().collect(),
            // Mêmes dossiers ignorés que dans l'interface : les deux partagent leurs index.
            excluded: settings.excluded,
            pdf_worker: std::env::current_exe().ok(),
            autostart: true,
        },
        Arc::new(|| {}),
    );

    while !engine.roots_ready() {
        std::thread::sleep(Duration::from_millis(10));
    }
    // Attendre un index exploitable : celui du cache, ou la fin du premier parcours.
    loop {
        let roots = engine.roots();
        let usable = roots.iter().filter(|r| r.enabled && !r.covered).all(|r| {
            matches!(r.phase, RootPhase::Ready | RootPhase::Scanning { refreshing: true })
        });
        if usable {
            break;
        }
        eprint!(
            "{}",
            tf!(
                "\rIndexation : {}, {:.0} s   ",
                "\rIndexing: {}, {:.0} s   ",
                count(roots.iter().map(|r| r.scanned).sum(), ITEMS),
                started.elapsed().as_secs_f32()
            )
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    eprintln!("{}", tf!("\rIndex prêt en {:.2} s{:30}", "\rIndex ready in {:.2} s{:30}", started.elapsed().as_secs_f32(), ""));

    if let Some(folder) = &args.space {
        report_space(&engine, folder, args.limit);
        engine.wait_for_saves(Duration::from_secs(120));
        return;
    }

    // Le vocabulaire sert à corriger les fautes : on l'attend pour répondre comme l'interface.
    let deadline = Instant::now() + Duration::from_secs(120);
    while engine.snapshot().entry_count() > 0 && engine.snapshot().dict.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }

    if args.stats || args.bench {
        report_stats(&engine);
    }
    if args.bench {
        run_bench(&engine);
    } else if !args.query.is_empty() {
        run_query(&engine, &args);
    }
    engine.wait_for_saves(Duration::from_secs(120));
}

/// Ce qui prend de la place dans un dossier : ses éléments, ses familles, ses gros fichiers.
fn report_space(engine: &Engine, folder: &Path, limit: usize) {
    let roots: Vec<PathBuf> =
        engine.roots().into_iter().filter(|r| r.enabled && !r.covered).map(|r| r.spec.path).collect();
    let started = Instant::now();
    let tree = SpaceTree::build(engine.snapshot(), &roots);
    let built = started.elapsed();
    let node = if folder.as_os_str().is_empty() {
        EVERYTHING
    } else {
        tree.find(folder).unwrap_or_else(|| {
            eprintln!("{}", tf!("Ce dossier n'est pas dans l'index : {}", "This folder is not in the index: {}", shown(folder)));
            std::process::exit(1);
        })
    };
    let started = Instant::now();
    let rows = tree.rows(node, false);
    let survey = tree.survey(node, false, limit);
    let read = started.elapsed();

    let total = tree.total(node);
    println!(
        "{}",
        tf!(
            "{} occupés par {} et {}, plus {} en ligne",
            "{} used by {} and {}, plus {} online",
            format_size(total.disk),
            count(total.files, FILES),
            count(total.folders, FOLDERS),
            format_size(total.online)
        )
    );
    let of = if node == EVERYTHING { None } else { tree.root_of(node) };
    if let Some(space) = of.filter(|r| **r == *tree.path(node)).and_then(platform::volume_space) {
        let used = space.total - space.free;
        println!(
            "{}",
            tf!(
                "Volume : {} occupés sur {} ; {} hors de portée de l'index",
                "Volume: {} used of {}; {} out of reach of the index",
                format_size(used),
                format_size(space.total),
                format_size(used.saturating_sub(total.disk))
            )
        );
    }
    for (family, size) in Family::ALL.iter().zip(survey.families) {
        println!("  {:<24}{:>10}", family.label(), format_size(size));
    }
    let path = |item: Item| match item {
        Item::Folder(id) => tree.path(id),
        Item::File(f) => tree.file_path(f),
    };
    println!("\n{}", t!("Contenu :", "Contents:"));
    rows.iter().take(limit).for_each(|r| println!("{:>10}  {}", format_size(r.size), shown(&path(r.item))));
    println!("\n{}", t!("Extensions :", "Extensions:"));
    for x in survey.extensions.iter().take(limit) {
        println!("{:>10}  .{} ({}, {})", format_size(x.size), display_safe(&x.ext.text()), count(x.files, FILES), x.family.label());
    }
    println!("\n{}", t!("Plus gros fichiers :", "Largest files:"));
    survey.largest.iter().for_each(|r| println!("{:>10}  {}", format_size(r.size), shown(&path(r.item))));
    let (built, read) = (built.as_secs_f64() * 1e3, read.as_secs_f64() * 1e3);
    eprintln!("{}", tf!("Calcul en {built:.0} ms, lecture du dossier en {read:.0} ms", "Computed in {built:.0} ms, folder read in {read:.0} ms"));
}

fn report_stats(engine: &Engine) {
    let snapshot = engine.snapshot();
    let memory: usize = snapshot.segments.iter().map(|s| s.memory_bytes()).sum();
    let dirs: usize = snapshot.segments.iter().map(|s| s.dirs.len()).sum();
    for r in engine.roots() {
        let phase = match r.phase {
            RootPhase::Idle => t!("désactivé", "off"),
            RootPhase::Loading => t!("chargement", "loading"),
            RootPhase::CatchingUp => t!("rattrapage en cours", "catching up"),
            RootPhase::Scanning { refreshing: true } => t!("mise à jour en cours", "updating"),
            RootPhase::Scanning { refreshing: false } => t!("parcours en cours", "reading"),
            RootPhase::Ready => t!("à jour", "up to date"),
        };
        println!(
            "{}",
            tf!(
                "{:<28} {:>11} éléments  {:<22} refusés: {:<6} direct: {}",
                "{:<28} {:>11} items  {:<22} denied: {:<6} live: {}",
                display_safe(&r.spec.label()),
                r.entries,
                phase,
                r.denied,
                if r.live { t!("oui", "yes") } else { t!("non", "no") }
            )
        );
    }
    println!(
        "{}",
        tf!(
            "Total : {} éléments, {} dossiers, {} segments, {} en mémoire",
            "Total: {} items, {} folders, {} segments, {} in memory",
            snapshot.entry_count(),
            dirs,
            snapshot.segments.len(),
            format_size(memory as u64)
        )
    );
}

/// Un nom de fichier peut contenir des séquences qui commandent le terminal : elles s'y voient,
/// mais n'y font rien. Vers un autre programme, le chemin reste exact.
fn shown(path: &Path) -> String {
    let path = path.to_string_lossy();
    if std::io::stdout().is_terminal() { display_safe(&path) } else { path.into_owned() }
}

fn request(id: u64, text: &str, limit: usize, strict: bool, content_mode: bool) -> SearchRequest {
    SearchRequest {
        id,
        text: text.to_owned(),
        opts: SearchOptions { limit, strict, now: unix_now() as u32, ..SearchOptions::default() },
        content_mode,
    }
}

fn run_query(engine: &Engine, args: &Args) {
    let text = args.query.join(" ");
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    engine.submit(request(1, &text, args.limit, args.strict, args.content));
    let mut snapshot = None;
    loop {
        match engine.wait_event(Duration::from_secs(600)) {
            Some(EngineEvent::Results(r)) => {
                if let Some(err) = &r.outcome.compiled.query.error {
                    eprintln!("{err}");
                    std::process::exit(2);
                }
                let reading: Vec<&str> = r.outcome.compiled.query.reading.iter().map(|p| p.text.as_str()).collect();
                if !reading.is_empty() {
                    eprintln!("{}", tf!("Compris : {}", "Understood: {}", reading.join(" ")));
                }
                for (typed, fixed) in &r.outcome.corrections {
                    eprintln!("{}", tf!("Vouliez-vous dire {} plutôt que {} ?", "Did you mean {} rather than {}?", quoted(fixed), quoted(typed)));
                }
                for h in &r.outcome.hits {
                    let (s, e) = r.snapshot.resolve(h).expect("résultat valide");
                    println!(
                        "{:>6} {}{:>10}  {:<16}  {}",
                        h.score,
                        if h.fuzzy { '~' } else { ' ' },
                        format_size(e.size),
                        format_datetime(e.mtime, offset),
                        shown(&s.full_path(h.idx))
                    );
                }
                let results = Noun(Both("résultat", "result"), Both("résultats", "results"));
                let ms = r.outcome.elapsed.as_secs_f64() * 1000.0;
                eprintln!("{}", tf!("{} en {ms:.1} ms", "{} in {ms:.1} ms", count(r.outcome.total, results)));
                if r.content.is_none() {
                    return;
                }
                snapshot = Some(r.snapshot.clone());
            }
            Some(EngineEvent::ContentHit { hit, snippet, .. }) => {
                if let Some((s, _)) = snapshot.as_ref().and_then(|sn| sn.resolve(&hit)) {
                    println!("{}:{}: {}", shown(&s.full_path(hit.idx)), snippet.line, display_safe(&snippet.text));
                }
            }
            Some(EngineEvent::ContentDone { .. }) => return,
            Some(EngineEvent::Failed { message, .. }) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
            Some(_) => {}
            None => {
                eprintln!("{}", t!("Aucune réponse du moteur.", "The engine did not answer."));
                std::process::exit(1);
            }
        }
    }
}

fn run_bench(engine: &Engine) {
    const QUERIES: &[&str] = &[
        "a",
        "readme",
        "rapport",
        "facture 2024",
        "raport",
        "kontrat",
        "fotos vacances",
        "gs",
        ".pdf",
        "pdf de la semaine dernière",
        "gros fichiers",
        "photos de 2023 de plus de 5 mo",
        "sort:date ext:txt",
        "re:^[a-z]+_[0-9]{4}\\.pdf$",
        "*.d?l",
        "dans:windows dll",
    ];
    println!("{:<34} {:>12} {:>11} {:>11}", t!("requête", "query"), t!("résultats", "results"), t!("1re (ms)", "first (ms)"), t!("médiane (ms)", "median (ms)"));
    let mut id = 10;
    for q in QUERIES {
        let mut times = Vec::new();
        let mut total = 0;
        for _ in 0..7 {
            id += 1;
            let t = Instant::now();
            engine.submit(request(id, q, 2000, false, false));
            loop {
                match engine.wait_event(Duration::from_secs(120)) {
                    Some(EngineEvent::Results(r)) if r.id == id => {
                        total = r.outcome.total;
                        break;
                    }
                    Some(_) => {}
                    None => panic!("pas de réponse pour {q}"),
                }
            }
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let first = times[0];
        times.sort_by(f64::total_cmp);
        println!("{q:<34} {total:>12} {first:>11.1} {:>11.1}", times[times.len() / 2]);
    }
}
