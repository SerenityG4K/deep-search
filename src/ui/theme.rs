//! Identité visuelle : une salle de lecture, le soir. Vert bouteille et ivoire, des titres à
//! empattements, et un surligneur. Le jaune est réservé à ce que vous avez trouvé et à
//! l'action principale ; tout le reste reste calme pour que les noms de fichiers ressortent.

use egui::epaint::{CornerRadius, Shadow};
use egui::{Color32, FontFamily, FontId, Stroke, TextStyle, Visuals};

use crate::engine::lexicon::Kind;

/// Teintes propres à une extension, sur la carte de l'espace.
pub const SHADES: usize = 30;

/// Couleur d'une extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shade {
    /// L'une des plus encombrantes : elle a sa teinte à elle.
    Own(u8),
    /// Les autres se partagent les mêmes teintes, adoucies.
    Soft(u8),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub hover: Color32,
    pub selected: Color32,
    /// Fond d'un texte sélectionné, opaque : il recouvre aussi les passages surlignés.
    pub picked: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub marker: Color32,
    pub on_marker: Color32,
    pub danger: Color32,
    /// Nom de ce qui vient d'être supprimé, puis contour de sa case.
    pub gone: Color32,
    pub gone_edge: Color32,
    pub ok: Color32,
    /// Teintes des cases de la carte. Chacune a été choisie la plus éloignée possible de
    /// celles qui la précèdent, daltonisme compris, et loin du surligneur : l'ordre compte.
    pub tiles: [Color32; SHADES],
    /// Tout ce qui n'a pas de couleur à soi.
    pub neutral: Color32,
    pub dark: bool,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const fn shades(hex: [u32; SHADES]) -> [Color32; SHADES] {
    let mut out = [Color32::BLACK; SHADES];
    let mut i = 0;
    while i < SHADES {
        out[i] = rgb(hex[i]);
        i += 1;
    }
    out
}

/// Lampe allumée sur une table verte.
pub const NIGHT: Palette = Palette {
    bg: Color32::from_rgb(0x0F, 0x1D, 0x19),
    panel: Color32::from_rgb(0x16, 0x28, 0x23),
    hover: Color32::from_rgb(0x1B, 0x30, 0x2A),
    selected: Color32::from_rgb(0x25, 0x40, 0x38),
    picked: Color32::from_rgb(0x35, 0x68, 0x58),
    line: Color32::from_rgb(0x2A, 0x43, 0x3B),
    text: Color32::from_rgb(0xF0, 0xF2, 0xE8),
    muted: Color32::from_rgb(0x9D, 0xB2, 0xA7),
    marker: Color32::from_rgb(0xF6, 0xD5, 0x5C),
    on_marker: Color32::from_rgb(0x14, 0x20, 0x1B),
    danger: Color32::from_rgb(0xFF, 0x95, 0x84),
    gone: Color32::from_rgb(0xFF, 0x84, 0x7A),
    gone_edge: Color32::from_rgb(0xFF, 0x4B, 0x41),
    ok: Color32::from_rgb(0x74, 0xD3, 0x9F),
    tiles: shades([
        0xB16CC6, 0x267A2A, 0x43CBAB, 0xE7A054, 0x8AB0FE, 0x525BB5, 0x9D3E74, 0x959100, 0xD76074, 0x0FA196,
        0x4E8CE6, 0xDE93D7, 0x0A6F98, 0xF69181, 0x4AA34C, 0xA63C50, 0x3BC2EA, 0x0D785B, 0xC365AE, 0x9B74D9,
        0xA54417, 0x0D747C, 0x14A47D, 0xF58E9C, 0x91438C, 0x9DBF64, 0x734FA9, 0xEB8FBF, 0xD76547, 0x159CB7,
    ]),
    neutral: rgb(0x74847C),
    dark: true,
};

/// La même salle, volets ouverts.
pub const DAY: Palette = Palette {
    bg: Color32::from_rgb(0xF0, 0xF4, 0xF0),
    panel: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    hover: Color32::from_rgb(0xE3, 0xEB, 0xE5),
    selected: Color32::from_rgb(0xCF, 0xDF, 0xD5),
    picked: Color32::from_rgb(0x9F, 0xCB, 0xB6),
    line: Color32::from_rgb(0xC8, 0xD5, 0xCC),
    text: Color32::from_rgb(0x14, 0x29, 0x21),
    muted: Color32::from_rgb(0x4C, 0x63, 0x58),
    marker: Color32::from_rgb(0xFF, 0xDC, 0x4F),
    on_marker: Color32::from_rgb(0x14, 0x29, 0x21),
    danger: Color32::from_rgb(0xAE, 0x30, 0x20),
    gone: Color32::from_rgb(0xB4, 0x1C, 0x1C),
    gone_edge: Color32::from_rgb(0xD0, 0x16, 0x16),
    ok: Color32::from_rgb(0x1B, 0x79, 0x4C),
    tiles: shades([
        0xAC64C2, 0x166E1E, 0x4FCDAE, 0xE8A45C, 0x8EB3FF, 0x484FA7, 0x903268, 0x8E8B0B, 0xD2576D, 0x0C9B90,
        0x4685E2, 0xDF98D9, 0x076388, 0xF79686, 0x409D43, 0x992F45, 0x49C5EB, 0x0B6B51, 0xBE5DA9, 0x956DD4,
        0x983803, 0x01676F, 0x0E9D78, 0xF693A0, 0x84377F, 0xA1C26B, 0x68449C, 0xED94C2, 0xD25D3E, 0x1296AF,
    ]),
    neutral: rgb(0xA3B1A9),
    dark: false,
};

impl Palette {
    /// Teinte de l'icône d'un type de fichier. Elle aide à parcourir une longue liste des
    /// yeux, sans jamais concurrencer le surligneur.
    pub fn tint(&self, kind: Kind) -> Color32 {
        let (night, day) = match kind {
            Kind::Folder => return self.text,
            Kind::Document | Kind::Text => (0xA9C8DA, 0x2F6480),
            Kind::Pdf => (0xE8A899, 0xA04030),
            Kind::Spreadsheet => (0xA3D3A6, 0x2E6E3E),
            Kind::Presentation => (0xE6B791, 0x95571C),
            Kind::Image => (0xC8B6E6, 0x684E9F),
            Kind::Video => (0xE5AFC8, 0x983B68),
            Kind::Audio => (0x95D2CD, 0x1F6D69),
            Kind::Archive => (0xCFC3A4, 0x6E5C2C),
            Kind::Code | Kind::Database => (0xA5BFEA, 0x345A98),
            Kind::Executable | Kind::Shortcut => (0xC4CEC8, 0x4A5A52),
            Kind::Font | Kind::System | Kind::Other => return self.muted,
        };
        rgb(if self.dark { night } else { day })
    }

    /// Couleur d'une extension sur la carte de l'espace.
    pub fn shade(&self, shade: Shade) -> Color32 {
        match shade {
            Shade::Own(i) => self.tiles[i as usize % SHADES],
            Shade::Soft(i) => self.tiles[i as usize % SHADES].lerp_to_gamma(self.neutral, 0.55),
        }
    }

    /// Couleur d'une case dont le fichier n'est plus là : un souvenir de la sienne.
    pub fn faded(&self, color: Color32) -> Color32 {
        self.bg.lerp_to_gamma(color, 0.2)
    }

    /// Encre lisible sur ce fond : la plus contrastée des deux.
    pub fn ink_on(&self, fill: Color32) -> Color32 {
        let (light, dark) = (Color32::WHITE, rgb(0x0B1512));
        if contrast(light, fill) >= contrast(dark, fill) { light } else { dark }
    }
}

/// Luminance relative selon WCAG.
fn luminance(c: Color32) -> f32 {
    let channel = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Titres et texte saisi : le caractère à empattements.
pub fn serif() -> FontFamily {
    FontFamily::Name("titre".into())
}

pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn body(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, bold())
}

pub fn title(size: f32) -> FontId {
    FontId::new(size, serif())
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Applique la palette et les proportions à toute l'interface.
pub fn apply(ctx: &egui::Context, p: &Palette, animate: bool) {
    let mut v = if p.dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = p.bg;
    v.window_fill = p.panel;
    v.extreme_bg_color = p.panel;
    v.faint_bg_color = p.panel;
    v.code_bg_color = p.panel;
    v.hyperlink_color = p.text;
    v.warn_fg_color = p.danger;
    v.error_fg_color = p.danger;
    v.override_text_color = Some(p.text);
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    let shade = |dark, light| Color32::from_black_alpha(if p.dark { dark } else { light });
    v.window_shadow = Shadow { offset: [0, 18], blur: 48, spread: 0, color: shade(120, 50) };
    v.popup_shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: shade(100, 40) };
    v.selection.bg_fill = p.picked;
    v.selection.stroke = Stroke::new(1.0, p.text);
    v.text_cursor.stroke = Stroke::new(2.0, p.text);
    v.striped = false;
    v.slider_trailing_fill = true;

    let rounding = CornerRadius::same(6);
    let w = &mut v.widgets;
    for (state, fill, text) in [
        (&mut w.noninteractive, p.bg, p.text),
        (&mut w.inactive, p.panel, p.text),
        (&mut w.hovered, p.hover, p.text),
        (&mut w.active, p.selected, p.text),
        (&mut w.open, p.hover, p.text),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.fg_stroke = Stroke::new(1.0, text);
        state.corner_radius = rounding;
        state.expansion = 0.0;
        state.bg_stroke = Stroke::NONE;
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    // Sert surtout aux cases à cocher, qui doivent se voir avant d'être survolées.
    w.inactive.bg_stroke = Stroke::new(1.0, p.muted);
    w.hovered.bg_stroke = Stroke::new(1.0, p.text);
    w.active.bg_stroke = Stroke::new(1.0, p.text);

    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, body(12.5)),
            (TextStyle::Body, body(14.5)),
            (TextStyle::Button, body(14.0)),
            (TextStyle::Heading, title(20.0)),
            (TextStyle::Monospace, mono(13.0)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.spacing.icon_width = 16.0;
        s.spacing.icon_spacing = 9.0;
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = true;
        s.animation_time = if animate { 0.12 } else { 0.0 };
        s.interaction.tooltip_delay = 0.35;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_palettes_meet_wcag_aa() {
        for p in [NIGHT, DAY] {
            for surface in [p.bg, p.panel, p.hover, p.selected] {
                assert!(contrast(p.text, surface) >= 7.0, "texte sur {surface:?} : {}", contrast(p.text, surface));
                assert!(contrast(p.muted, surface) >= 4.5, "secondaire sur {surface:?} : {}", contrast(p.muted, surface));
                assert!(contrast(p.gone, surface) >= 4.5, "supprimé sur {surface:?} : {}", contrast(p.gone, surface));
            }
            assert!(contrast(p.text, p.picked) >= 4.5, "sélection : {}", contrast(p.text, p.picked));
            assert!(contrast(p.on_marker, p.marker) >= 7.0, "texte surligné : {}", contrast(p.on_marker, p.marker));
            assert!(contrast(p.danger, p.bg) >= 4.5, "danger : {}", contrast(p.danger, p.bg));
            assert!(contrast(p.danger, p.panel) >= 4.5, "danger : {}", contrast(p.danger, p.panel));
            for kind in (0..=u8::MAX).map(Kind::from_u8) {
                for surface in [p.bg, p.panel, p.hover, p.selected] {
                    let ratio = contrast(p.tint(kind), surface);
                    assert!(ratio >= 3.0, "icône {kind:?} sur {surface:?} : {ratio}");
                }
            }
            for shade in (0..SHADES as u8).flat_map(|i| [Shade::Own(i), Shade::Soft(i)]) {
                let fill = p.shade(shade);
                let ratio = contrast(p.ink_on(fill), fill);
                assert!(ratio >= 4.5, "nom sur une case {shade:?} : {ratio}");
                let faded = p.faded(fill);
                let (edge, ink) = (contrast(p.gone_edge, faded), contrast(p.ink_on(faded), faded));
                assert!(edge >= 3.0 && ink >= 4.5, "case supprimée {shade:?} : contour {edge}, nom {ink}");
            }
        }
    }

    /// Coordonnées OKLab d'une couleur, vue avec ou sans daltonisme (matrices de Machado et
    /// coll., 2009, à la sévérité la plus forte).
    fn oklab(c: Color32, eye: Option<[[f32; 3]; 3]>) -> [f32; 3] {
        let linear = |v: u8| {
            let s = v as f32 / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        let mix = |m: [[f32; 3]; 3], v: [f32; 3]| m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2]);
        let mut rgb = [linear(c.r()), linear(c.g()), linear(c.b())];
        if let Some(eye) = eye {
            rgb = mix(eye, rgb).map(|x| x.clamp(0.0, 1.0));
        }
        let lms = mix(
            [
                [0.412_221_47, 0.536_332_54, 0.051_445_995],
                [0.211_903_5, 0.680_699_55, 0.107_396_96],
                [0.088_302_46, 0.281_718_84, 0.629_978_7],
            ],
            rgb,
        );
        mix(
            [
                [0.210_454_26, 0.793_617_8, -0.004_072_047],
                [1.977_998_5, -2.428_592_2, 0.450_593_7],
                [0.025_904_037, 0.782_771_77, -0.808_675_77],
            ],
            lms.map(f32::cbrt),
        )
    }

    #[test]
    fn the_heaviest_extensions_get_the_most_distinct_colors() {
        const PROTAN: [[f32; 3]; 3] = [
            [0.152_286, 1.052_583, -0.204_868],
            [0.114_503, 0.786_281, 0.099_216],
            [-0.003_882, -0.048_116, 1.051_998],
        ];
        const DEUTAN: [[f32; 3]; 3] = [
            [0.367_322, 0.860_646, -0.227_968],
            [0.280_085, 0.672_501, 0.047_413],
            [-0.011_82, 0.042_94, 0.968_881],
        ];
        for p in [NIGHT, DAY] {
            let gap = |a: Color32, b: Color32, eye| {
                let (x, y) = (oklab(a, eye), oklab(b, eye));
                100.0 * (0..3).map(|k| (x[k] - y[k]).powi(2)).sum::<f32>().sqrt()
            };
            // Sur une carte, n'importe quelles couleurs peuvent se toucher.
            for (i, a) in p.tiles.iter().enumerate() {
                assert!(gap(*a, p.marker, None) >= 12.0, "{a:?} se prendrait pour le surligneur");
                for b in &p.tiles[..i] {
                    let floor = if i < 8 { 14.0 } else if i < 12 { 12.0 } else { 3.5 };
                    assert!(gap(*a, *b, None) >= floor, "{a:?} et {b:?} se confondent : {}", gap(*a, *b, None));
                    for eye in [PROTAN, DEUTAN].into_iter().filter(|_| i < 8) {
                        assert!(gap(*a, *b, Some(eye)) >= 8.0, "{a:?} et {b:?}, daltonisme : {}", gap(*a, *b, Some(eye)));
                    }
                }
            }
        }
    }
}
