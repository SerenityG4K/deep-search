use super::*;

/// Dossier jetable d'un essai.
pub(super) fn playground(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deep_search_suppr_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// L'interpréteur de commandes du système, et de quoi lui faire exécuter une ligne.
fn shell_line<'a>(windows: &'a str, unix: &'a str) -> (PathBuf, [&'a OsStr; 2]) {
    if cfg!(windows) {
        (PathBuf::from(std::env::var_os("ComSpec").expect("ComSpec")), [OsStr::new("/c"), OsStr::new(windows)])
    } else {
        (PathBuf::from("/bin/sh"), [OsStr::new("-c"), OsStr::new(unix)])
    }
}

#[test]
fn cloud_drives_are_recognised_by_name() {
    assert!(looks_like_cloud("Google Drive"));
    assert!(looks_like_cloud("OneDrive - Perso"));
    assert!(!looks_like_cloud("Kioxia Exceria"));
}

#[test]
fn shell_actions_on_missing_paths_report_a_clear_message() {
    let missing = Path::new(r"C:\ce_dossier_n_existe_pas_12345\fichier.txt");
    let opened = shell_action(ShellAction::Open, missing);
    assert!(opened.is_err_and(|m| m.contains("n'existe plus")));
    assert!(shell_action(ShellAction::Reveal, missing).is_err());
}

#[test]
fn folders_the_system_needs_are_never_removed() {
    let (home, system) = if cfg!(windows) { ("USERPROFILE", std::env::var_os("SystemRoot").unwrap()) } else { ("HOME", "/usr".into()) };
    let home = PathBuf::from(std::env::var_os(home).unwrap());
    let mut vital = vec![PathBuf::from(system), data_dir()];
    vital.extend(home.ancestors().map(Path::to_path_buf));
    vital.extend(user_folders().into_iter().map(|(_, p)| p));
    for path in vital {
        assert!(is_vital(&path), "{}", path.display());
        if cfg!(windows) {
            assert!(is_vital(Path::new(&path.to_string_lossy().to_uppercase())), "{}", path.display());
        }
    }
    assert!(!is_vital(&home.join("un dossier à moi")));
    assert!(matches!(remove(Removal::Erase, Path::new("relatif.txt"), false), Err(RemoveError::Failed(_))));
}

/// Laisse un fichier dans la vraie Corbeille : à lancer à la main.
#[test]
#[ignore = "utilise la vraie Corbeille"]
fn a_small_file_goes_to_the_bin() {
    let dir = playground("corbeille");
    let file = dir.join("essai de Deep Search.txt");
    std::fs::write(&file, b"x").unwrap();
    assert_eq!(remove(Removal::Recycle, &file, false), Ok(Removal::Recycle));
    assert!(!file.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn isolated_process_returns_its_output() {
    let (cmd, args) = shell_line("echo bonjour", "echo bonjour");
    let out = run_isolated(&cmd, &args, Duration::from_secs(20), 1 << 30, 1 << 16, &|| false).unwrap();
    assert!(String::from_utf8_lossy(&out).contains("bonjour"));
}

#[test]
fn isolated_process_is_killed_at_the_deadline() {
    let (cmd, args) = shell_line("ping -n 30 127.0.0.1", "sleep 30");
    let t = Instant::now();
    let err = run_isolated(&cmd, &args, Duration::from_millis(300), 1 << 30, 1 << 16, &|| false).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[test]
fn isolated_process_stops_as_soon_as_it_is_cancelled() {
    let (cmd, args) = shell_line("ping -n 30 127.0.0.1", "sleep 30");
    let t = Instant::now();
    let err = run_isolated(&cmd, &args, Duration::from_secs(25), 1 << 30, 1 << 16, &|| {
        t.elapsed() > Duration::from_millis(200)
    })
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[test]
fn temporary_names_never_collide() {
    let p = Path::new(r"C:\x\index.dsi");
    assert_ne!(temp_sibling(p), temp_sibling(p));
    let name = temp_sibling(p);
    assert!(name.extension().unwrap().to_string_lossy().starts_with("tmp"));
}

#[test]
fn isolated_process_output_is_capped() {
    let (cmd, args) = shell_line("for /L %i in (1,1,400) do @echo ligne de sortie assez longue", "yes ligne de sortie assez longue | head -400");
    let out = run_isolated(&cmd, &args, Duration::from_secs(30), 1 << 30, 100, &|| false).unwrap();
    assert!(out.len() <= 100);
}
