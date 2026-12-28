//! Dessine l'icône de l'application : une loupe sur fond vert bouteille, avec le trait de
//! surligneur de l'interface. Lancer une fois : `cargo run --example make_icon`.

use std::fs::File;
use std::io::BufWriter;

use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::{ExtendedColorType, ImageBuffer, Rgba, RgbaImage, imageops};

// Les couleurs du thème de nuit, voir `src/ui/theme.rs`.
const DEEP: [f32; 3] = [0x0F as f32, 0x1D as f32, 0x19 as f32];
const GLASS: [f32; 3] = [0x2F as f32, 0x55 as f32, 0x49 as f32];
const IVORY: [f32; 3] = [0xF0 as f32, 0xF2 as f32, 0xE8 as f32];
const MARKER: [f32; 3] = [0xF6 as f32, 0xD5 as f32, 0x5C as f32];

fn mix(a: [f32; 4], b: [f32; 3], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    let alpha = a[3] + t * (1.0 - a[3]);
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    let c = |i: usize| (a[i] * a[3] * (1.0 - t) + b[i] * t) / alpha;
    [c(0), c(1), c(2), alpha]
}

/// Couverture anti-crénelée à partir d'une distance signée.
fn cover(d: f32, px: f32) -> f32 {
    (0.5 - d / px).clamp(0.0, 1.0)
}

fn rounded_rect(x: f32, y: f32, half: f32, radius: f32) -> f32 {
    let qx = x.abs() - (half - radius);
    let qy = y.abs() - (half - radius);
    qx.max(qy).min(0.0) + (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() - radius
}

fn segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
}

fn draw(size: u32) -> RgbaImage {
    let s = size as f32;
    let px = 1.0 / s;
    ImageBuffer::from_fn(size, size, |ix, iy| {
        let x = (ix as f32 + 0.5) / s;
        let y = (iy as f32 + 0.5) / s;
        let mut c = [0.0f32; 4];

        // Fond arrondi, avec un léger dégradé vertical.
        let shade = [
            DEEP[0] + (GLASS[0] - DEEP[0]) * (1.0 - y),
            DEEP[1] + (GLASS[1] - DEEP[1]) * (1.0 - y),
            DEEP[2] + (GLASS[2] - DEEP[2]) * (1.0 - y),
        ];
        c = mix(c, shade, cover(rounded_rect(x - 0.5, y - 0.5, 0.47, 0.11), px));

        // Le trait de surligneur, sous le verre de la loupe.
        let (lx, ly) = (0.43, 0.43);
        let lens = ((x - lx).powi(2) + (y - ly).powi(2)).sqrt();
        let band = segment(x, y, 0.27, 0.46, 0.59, 0.46) - 0.075;
        c = mix(c, MARKER, cover(band.max(lens - 0.205), px));

        // La loupe : anneau et manche.
        c = mix(c, IVORY, cover((lens - 0.235).abs() - 0.045, px));
        c = mix(c, IVORY, cover(segment(x, y, 0.61, 0.61, 0.78, 0.78) - 0.058, px));

        Rgba([c[0] as u8, c[1] as u8, c[2] as u8, (c[3] * 255.0) as u8])
    })
}

fn main() {
    std::fs::create_dir_all("assets").expect("création du dossier assets");
    // Grand format réduit : le rendu reste net aux petites tailles.
    let master = draw(1024);
    master
        .save("assets/icon-preview.png")
        .expect("écriture de l'aperçu");
    imageops::resize(&master, 256, 256, imageops::FilterType::Lanczos3)
        .save("assets/icon.png")
        .expect("écriture de icon.png");

    let frames: Vec<IcoFrame> = [16u32, 24, 32, 48, 64, 128, 256]
        .iter()
        .map(|&edge| {
            let img = imageops::resize(&master, edge, edge, imageops::FilterType::Lanczos3);
            IcoFrame::as_png(img.as_raw(), edge, edge, ExtendedColorType::Rgba8).expect("image d'icône")
        })
        .collect();
    let out = BufWriter::new(File::create("assets/icon.ico").expect("création de icon.ico"));
    IcoEncoder::new(out).encode_images(&frames).expect("écriture de icon.ico");
    std::fs::remove_file("assets/icon-preview.png").ok();
}
