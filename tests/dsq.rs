//! L'outil en ligne de commande, lancé pour de vrai sur de petits dossiers : il répond vite,
//! même quand aucun nom ne fournit de vocabulaire, et corrige quand il y en a un.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Large pour une machine chargée, mais loin des deux minutes que `dsq` peut accorder au moteur.
const PATIENCE: Duration = Duration::from_secs(30);

/// Un dossier à fouiller, et de quoi ranger son index, effacés à la fin.
struct Place(PathBuf);

impl Place {
    fn new(home: &Path, tag: &str, files: &[&str]) -> Place {
        let base = home.join(format!("dsq_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("dossier")).unwrap();
        std::fs::create_dir_all(base.join("donnees")).unwrap();
        std::fs::write(base.join("donnees/settings.json"), r#"{"language":"English"}"#).unwrap();
        for name in files {
            std::fs::write(base.join("dossier").join(name), b"x").unwrap();
        }
        Place(base)
    }

    /// Tout ce que dit `dsq`, réponses et messages.
    fn ask(&self, query: &str) -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dsq"))
            .arg("--root")
            .arg(self.0.join("dossier"))
            .arg(query)
            .env("DEEPSEARCH_DATA_DIR", self.0.join("donnees"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > PATIENCE {
                let _ = child.kill();
                panic!("dsq ne répond pas à « {query} »");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_folder_that_gives_no_vocabulary_is_answered_at_once() {
    // Le dossier temporaire compte parmi les emplacements bruyants, qui ne fournissent aucun mot.
    let noisy = Place::new(&std::env::temp_dir(), "bruyant", &["annual report.txt"]);
    let said = noisy.ask("report");
    assert!(said.contains("annual report.txt") && said.contains("1 result in"), "{said}");

    // Un dossier ordinaire, mais dont les noms ne contiennent aucun mot.
    let numbers = Place::new(Path::new(env!("CARGO_TARGET_TMPDIR")), "chiffres", &["2023-01-01", "2023-01-02"]);
    let said = numbers.ask("2023-01-02");
    assert!(said.contains("2023-01-02") && said.contains("1 result in"), "{said}");
}

#[test]
fn typos_are_corrected_from_the_first_answer() {
    let place = Place::new(Path::new(env!("CARGO_TARGET_TMPDIR")), "faute", &["annual report.txt"]);
    // La première fois en lisant le dossier, la seconde d'après l'index enregistré.
    for _ in 0..2 {
        let said = place.ask("reprot");
        assert!(said.contains("Did you mean “report” rather than “reprot”?") && said.contains("annual report.txt"), "{said}");
    }
}
