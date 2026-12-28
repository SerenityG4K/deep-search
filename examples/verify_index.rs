//! Démarre le moteur sur un index enregistré, attend qu'il soit à jour, puis compare
//! chaque racine au contenu réel du disque : le rattrapage par le journal doit donner ce
//! que donnerait un parcours complet, aux fichiers modifiés entre les deux près.
//!
//! Usage : DEEPSEARCH_DATA_DIR=<dossier> cargo run --release --example verify_index -- C:\ D:\

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deep_search::engine::index::Segment;
use deep_search::engine::service::{Engine, EngineConfig, RootPhase};
use deep_search::engine::walker::{WalkConfig, WalkStats, walk};
use deep_search::platform;

type Row = (String, u64, u32, u16);

fn rows(seg: &Segment) -> impl Iterator<Item = Row> + '_ {
    (0..seg.entries.len() as u32).filter(|i| !seg.is_dead(*i)).map(|i| {
        let e = &seg.entries[i as usize];
        (seg.full_path(i).to_string_lossy().into_owned(), e.size, e.mtime, e.flags)
    })
}

fn main() {
    let wanted: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let started = Instant::now();
    let engine = Engine::start(
        EngineConfig {
            data_dir: platform::data_dir(),
            enabled: Some(wanted.clone()),
            folders: Vec::new(),
            excluded: Vec::new(),
            pdf_worker: None,
            autostart: true,
        },
        Arc::new(|| {}),
    );
    while !engine.roots_ready() || engine.roots().iter().any(|r| r.enabled && r.phase != RootPhase::Ready) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let walked: u64 = engine.roots().iter().map(|r| r.scanned).sum();
    println!("À jour en {:.2} s, dont {walked} éléments par parcours complet", started.elapsed().as_secs_f32());
    for root in wanted {
        let prefix = root.to_string_lossy().into_owned();
        let found: Mutex<Vec<Row>> = Mutex::new(Vec::new());
        let roots = [root.clone()];
        let cfg = WalkConfig { roots: &roots, threads: 16, cloud: false, excluded: &[] };
        walk(&cfg, &WalkStats::default(), &AtomicBool::new(false), &|seg| {
            let batch: Vec<Row> = rows(&seg).collect();
            found.lock().unwrap().extend(batch);
        });
        let mut disk = found.into_inner().unwrap();
        // Le temps que les derniers changements du parcours arrivent dans l'index.
        std::thread::sleep(Duration::from_secs(3));
        let saved = engine.snapshot();
        let mut index: Vec<Row> = saved.segments.iter().flat_map(|s| rows(s).collect::<Vec<_>>()).filter(|r| r.0.starts_with(&prefix)).collect();
        disk.sort_unstable();
        index.sort_unstable();
        println!("{} : {} éléments indexés, {} sur le disque", root.display(), index.len(), disk.len());
        // Un nom illisible en Unicode peut en cacher un autre : le disque sert de témoin.
        let twice = |rows: &[Row]| -> Vec<String> { rows.windows(2).filter(|w| w[0].0 == w[1].0).map(|w| w[0].0.clone()).collect() };
        let (in_index, on_disk) = (twice(&index), twice(&disk));
        println!("  en double : {} dans l'index, {} sur le disque", in_index.len(), on_disk.len());
        in_index.iter().filter(|p| !on_disk.contains(p)).take(12).for_each(|p| println!("  double {p}"));

        // Écarts entre les deux listes triées.
        let mut suspects: BTreeSet<String> = BTreeSet::new();
        let (mut i, mut j) = (0, 0);
        while i < index.len() || j < disk.len() {
            let order = match (index.get(i), disk.get(j)) {
                (Some(a), Some(b)) => a.0.cmp(&b.0),
                (Some(_), None) => Ordering::Less,
                _ => Ordering::Greater,
            };
            if order == Ordering::Equal && index[i] == disk[j] {
                i += 1;
                j += 1;
                continue;
            }
            if order != Ordering::Greater {
                suspects.insert(index[i].0.clone());
                i += 1;
            }
            if order != Ordering::Less {
                suspects.insert(disk[j].0.clone());
                j += 1;
            }
        }
        // Un disque vivant change pendant la mesure : seul compte ce qui reste faux ensuite.
        std::thread::sleep(Duration::from_secs(3));
        let now = engine.snapshot();
        let mut known: BTreeMap<String, (u64, u32)> = BTreeMap::new();
        for seg in &now.segments {
            for (path, size, mtime, _) in rows(seg) {
                if suspects.contains(&path) {
                    known.insert(path, (size, mtime));
                }
            }
        }
        let (mut extra, mut missing, mut stale) = (Vec::new(), Vec::new(), Vec::new());
        for path in &suspects {
            let meta = std::fs::symlink_metadata(path);
            match (known.get(path), meta) {
                (Some(_), Err(e)) if e.kind() == std::io::ErrorKind::NotFound => extra.push(path),
                (None, Ok(_)) => missing.push(path),
                (Some((size, _)), Ok(m)) if m.is_file() && m.len() != *size => stale.push(path),
                _ => {}
            }
        }
        println!(
            "  {} écarts pendant la mesure ; ensuite : {} en trop, {} manquants, {} tailles différentes",
            suspects.len(),
            extra.len(),
            missing.len(),
            stale.len()
        );
        for (label, list) in [("en trop", extra), ("manquant", missing), ("taille", stale)] {
            list.iter().take(8).for_each(|path| println!("  {label} {path}"));
        }
    }
    engine.finish(Duration::from_secs(60));
}
