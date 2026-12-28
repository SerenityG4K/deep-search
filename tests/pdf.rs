//! Le texte des PDF passe par un processus isolé : vérification de bout en bout,
//! avec le vrai exécutable, sur un PDF valide et sur des fichiers piégés.

use std::path::{Path, PathBuf};

use deep_search::engine::content::{Skip, read_text};

fn worker() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_deep_search"))
}

/// Fichier d'essai, effacé dès qu'il ne sert plus.
struct Sample(PathBuf);

impl Sample {
    fn new(name: &str, body: &[u8]) -> Sample {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("pdf_{}_{name}", std::process::id()));
        std::fs::write(&path, body).unwrap();
        Sample(path)
    }
}

impl Drop for Sample {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Un PDF minimal, avec une table de références exacte.
fn minimal_pdf(text: &str) -> Vec<u8> {
    let stream = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
    );
    out
}

#[test]
fn text_is_extracted_through_the_isolated_process() {
    let p = Sample::new("valide.pdf", &minimal_pdf("Une aiguille dans le document"));
    let text = read_text(&p.0, "pdf", Some(&worker())).unwrap();
    assert!(text.contains("aiguille"), "texte extrait : {text:?}");
}

#[test]
fn trapped_files_fail_quietly_without_touching_this_process() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("vide.pdf", Vec::new()),
        ("texte.pdf", b"ceci n'est pas un pdf".to_vec()),
        ("tronque.pdf", minimal_pdf("x")[..60].to_vec()),
        ("xref-fausse.pdf", b"%PDF-1.4\n1 0 obj\n<< /Kids [1 0 R] /Parent 1 0 R >>\nendobj\nxref\n0 1\nstartxref\n999999\n%%EOF".to_vec()),
        ("bruit.pdf", (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect()),
    ];
    for (name, bytes) in cases {
        let p = Sample::new(name, &bytes);
        let got = read_text(&p.0, "pdf", Some(&worker()));
        assert!(
            matches!(got, Err(Skip::Unreadable | Skip::NoText)) || got.as_ref().is_ok_and(|t| !t.contains("aiguille")),
            "{name} : {got:?}"
        );
    }
}

#[test]
fn without_a_worker_pdfs_are_simply_skipped() {
    let p = Sample::new("sans_worker.pdf", &minimal_pdf("x"));
    assert_eq!(read_text(&p.0, "pdf", None), Err(Skip::NoText));
    assert_eq!(read_text(Path::new("Z:\\nexiste\\pas.pdf"), "pdf", Some(&worker())), Err(Skip::Unreadable));
}
