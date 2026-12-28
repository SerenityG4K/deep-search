//! Intègre l'icône et le manifeste Windows à l'exécutable.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/deep_search.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set_manifest_file("assets/deep_search.manifest");
    res.set("FileDescription", "Deep Search");
    res.set("ProductName", "Deep Search");
    // Sans ressources, l'application fonctionne ; on prévient sans bloquer la compilation.
    if let Err(e) = res.compile() {
        println!("cargo:warning=Ressources Windows non intégrées : {e}");
    }
}
