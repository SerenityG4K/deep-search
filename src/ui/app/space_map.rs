//! La carte : dessin, survol et clics. Les cases sont peintes en un seul maillage, gardé
//! tant que rien ne change : même avec des milliers de cases, survoler ne coûte rien.

use egui::Vec2;
use egui::emath::GuiRounding;
use egui::epaint::{Mesh, Shape, Vertex, WHITE_UV};

use super::removal::Gone;
use super::space::{about, fate_label, share, space_menu};
use super::*;
use crate::engine::space::{Extension, Family, Item, NodeId};
use crate::ui::space::{Folder, SpaceView};
use crate::ui::treemap::{Map, Tile, What};

const ZOOM_TIME: f32 = 0.24;
/// Taille à partir de laquelle une case peut porter un nom.
const NAMED: Vec2 = Vec2 { x: 46.0, y: 18.0 };

#[derive(Clone, PartialEq)]
struct PaintKey {
    map: usize,
    rect: Rect,
    pal: Palette,
    spot: Option<Extension>,
    /// Suppressions déjà montrées.
    gone: u32,
}

struct Label {
    clip: Rect,
    at: egui::Pos2,
    job: LayoutJob,
    color: Color32,
}

/// Une carte prête à envoyer à la carte graphique.
pub(super) struct Painted {
    key: PaintKey,
    rect: Rect,
    mesh: Arc<Mesh>,
    labels: Vec<Label>,
}

/// Passage d'un dossier à l'autre : la case grandit jusqu'à remplir la carte, ou l'inverse.
pub(super) struct Motion {
    started: Instant,
    /// Case du dossier intérieur dans celui qui le contient, en part de la carte.
    tile: Rect,
    entering: bool,
    /// Ce qui était affiché avant.
    old: Painted,
}

impl Motion {
    pub(super) fn between(old: &SpaceView, new: &SpaceView, painted: Option<Painted>) -> Option<Motion> {
        let old_path = old.folder.tree.path(old.folder.node);
        let new_path = new.folder.tree.path(new.folder.node);
        let find = |inside: &Path, view: &SpaceView| {
            let id = view.folder.tree.find(inside)?;
            view.map.tile_of(Item::Folder(id)).map(|t| relative(t.rect, view.map.size))
        };
        let (tile, entering) = match find(&new_path, old) {
            Some(tile) => (tile, true),
            None => (find(&old_path, new)?, false),
        };
        Some(Motion { started: Instant::now(), tile, entering, old: painted? })
    }
}

fn relative(r: Rect, size: Vec2) -> Rect {
    Rect::from_min_max((r.min.to_vec2() / size).to_pos2(), (r.max.to_vec2() / size).to_pos2())
}

/// Applique à un point le passage du rectangle `from` au rectangle `to`.
fn carry(p: egui::Pos2, from: Rect, to: Rect) -> egui::Pos2 {
    to.min + (p - from.min) / from.size() * to.size()
}

impl App {
    /// Centre de la case d'un élément sur la carte, s'il en a une.
    pub fn space_tile(&self, path: &Path) -> Option<egui::Pos2> {
        let view = self.space.view.as_ref()?;
        let rect = self.space.painted.as_ref()?.rect;
        let tree = &view.folder.tree;
        let item = tree.find(path).map(Item::Folder).or_else(|| tree.find_file(path).map(Item::File))?;
        let tile = view.map.tile_of(item)?;
        // Sur un dossier, le bandeau du nom : le reste montre son contenu.
        let at = match tile.what {
            What::Folder { title, .. } if title > 0.0 => tile.rect.center_top() + vec2(0.0, title / 2.0),
            _ => tile.rect.center(),
        };
        Some(rect.min + at.to_vec2())
    }

    pub(super) fn space_map(&mut self, ui: &mut Ui, rect: Rect) {
        let pal = self.pal;
        let scale = ui.ctx().pixels_per_point();
        let rect = rect.round_to_pixels(scale);
        if rect.width() < 20.0 || rect.height() < 20.0 {
            return;
        }
        self.space.fit(rect.size(), scale);
        let Some((folder, map)) = self.space.view.as_ref().map(|v| (v.folder.clone(), v.map.clone())) else { return };
        if map.tiles.is_empty() {
            if map.size != Vec2::ZERO {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                self.nothing_to_measure(&mut child, folder.node == crate::engine::space::EVERYTHING);
            }
            return;
        }
        let key = PaintKey { map: Arc::as_ptr(&map) as usize, rect, pal, spot: self.space.spot, gone: self.space.gone.edition };
        if self.relayout || self.space.painted.as_ref().is_none_or(|p| p.key != key) {
            self.space.painted = Some(self.paint_map(ui, &folder, &map, key));
        }

        let resp = ui.interact(rect, Id::unique("carte"), Sense::CLICK);
        resp.widget_info(|| {
            let label = t!(
                "Carte de l'espace : la surface de chaque case suit la taille du fichier",
                "Map of the space: the area of each tile follows the size of the file"
            );
            WidgetInfo::labeled(Role::Image, true, label)
        });
        if self.moving(ui, rect) {
            return;
        }
        if let Some(painted) = &self.space.painted {
            ui.painter().with_clip_rect(rect).add(Shape::mesh(painted.mesh.clone()));
            for label in &painted.labels {
                let galley = ui.fonts_mut(|f| f.layout_job(label.job.clone()));
                ui.painter().with_clip_rect(label.clip).galley(label.at, galley, label.color);
            }
        }

        // Pendant un redimensionnement, la carte affichée est étirée en attendant la suivante.
        let full = Rect::from_min_size(pos2(0.0, 0.0), map.size);
        let on_screen = |r: Rect| Rect::from_min_max(carry(r.min, full, rect), carry(r.max, full, rect));
        let menu_open = self.space.menu.is_some_and(|m| egui::Popup::is_id_open(ui.ctx(), m));
        let under = |p: egui::Pos2| map.at(carry(p, rect, full).to_vec2());
        let hovered = resp.hover_pos().filter(|_| !menu_open).and_then(under);

        let gone = &self.space.gone;
        let ring = |tile: &Tile, width: f32| {
            let r = on_screen(tile.rect);
            // Un liseré du fond autour du trait : il se voit sur toutes les couleurs.
            ui.painter().with_clip_rect(rect).rect_stroke(r, CornerRadius::ZERO, Stroke::new(width + 2.0, pal.bg), egui::StrokeKind::Inside);
            ui.painter().with_clip_rect(rect).rect_stroke(r, CornerRadius::ZERO, Stroke::new(width, pal.text), egui::StrokeKind::Inside);
            // Le cadre recouvrirait le contour rouge : il se redessine à l'intérieur.
            if tile_fate(gone, &folder, tile).is_some() {
                let inside = r.shrink(width + 1.0);
                ui.painter().with_clip_rect(rect).rect_stroke(inside, CornerRadius::ZERO, Stroke::new(2.0, pal.gone_edge), egui::StrokeKind::Inside);
            }
        };
        if let Some(tile) = self.space.selected.and_then(|item| map.tile_of(item)) {
            ring(tile, 2.5);
        }
        if let Some(tile) = hovered.or_else(|| self.space.hovered_row.and_then(|item| map.tile_of(item))) {
            ring(tile, 1.5);
        }

        let branch = hovered.and_then(|t| folder.tree.branch(folder.node, target(t)));
        if branch != self.space.hovered_branch {
            // La ligne correspondante de la liste s'allume à l'image suivante.
            self.space.hovered_branch = branch;
            ui.ctx().request_repaint();
        }
        if let Some(tile) = hovered {
            self.map_tooltip(ui, &folder, tile);
        }
        if let Some(tile) = resp.interact_pointer_pos().and_then(under) {
            if resp.clicked() || resp.secondary_clicked() {
                self.actions.push(Action::Space(SpaceAction::Select(target(tile))));
                self.space.menu_item = Some(target(tile));
            }
            if resp.double_clicked() {
                // Entrer là où se trouve la case, sans jamais ouvrir un fichier par mégarde.
                let place = match tile.what {
                    What::Folder { id, .. } => id,
                    _ => tile.folder,
                };
                self.actions.push(Action::Space(SpaceAction::Enter(place)));
            }
            if resp.secondary_clicked() {
                self.space.menu = Some(egui::Popup::default_response_id(&resp));
            }
        }
        if let Some(item) = self.space.menu_item {
            let fate = self.space.gone.fate(&folder.tree, item);
            let actions = &mut self.actions;
            resp.context_menu(|ui| space_menu(ui, &folder, item, fate, actions, &pal));
        }
    }

    /// Dessine le passage d'un dossier à l'autre. Vrai tant qu'il dure.
    fn moving(&mut self, ui: &Ui, rect: Rect) -> bool {
        let Some(motion) = &self.space.motion else { return false };
        let t = motion.started.elapsed().as_secs_f32() / ZOOM_TIME;
        let Some(new) = self.space.painted.as_ref().filter(|_| t < 1.0) else {
            self.space.motion = None;
            return false;
        };
        let eased = 1.0 - (1.0 - t).powi(3);
        let z = if motion.entering { eased } else { 1.0 - eased };
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let tile = Rect::from_min_max(carry(motion.tile.min, whole, rect), carry(motion.tile.max, whole, rect));
        let now = Rect::from_min_max(tile.min.lerp(rect.min, z), tile.max.lerp(rect.max, z));
        let (inner, outer) = if motion.entering { (new, &motion.old) } else { (&motion.old, new) };
        let painter = ui.painter().with_clip_rect(rect);
        let mut around = Mesh::clone(&outer.mesh);
        for v in &mut around.vertices {
            v.pos = carry(carry(v.pos, outer.rect, rect), tile, now);
        }
        painter.add(Shape::mesh(around));
        painter.rect_filled(now, CornerRadius::ZERO, self.pal.bg);
        let mut inside = Mesh::clone(&inner.mesh);
        for v in &mut inside.vertices {
            v.pos = carry(v.pos, inner.rect, now);
        }
        painter.add(Shape::mesh(inside));
        ui.ctx().request_repaint();
        true
    }

    fn paint_map(&mut self, ui: &Ui, folder: &Folder, map: &Map, key: PaintKey) -> Painted {
        let pal = self.pal;
        let rect = key.rect;
        let full = Rect::from_min_size(pos2(0.0, 0.0), map.size);
        let pixel = 1.0 / ui.ctx().pixels_per_point();
        let mut mesh = Mesh::default();
        mesh.reserve_vertices(4 * map.tiles.len());
        mesh.reserve_triangles(2 * map.tiles.len());
        let mut labels = Vec::new();
        // Les contours rouges se posent par-dessus toutes les cases.
        let mut crossed = Vec::new();
        for tile in &map.tiles {
            let r = Rect::from_min_max(carry(tile.rect.min, full, rect), carry(tile.rect.max, full, rect));
            let side = r.width().min(r.height());
            let (fill, lit) = match tile.what {
                What::Folder { .. } => (frame_color(&pal, tile.level), true),
                What::Small { .. } => (small_color(&pal), self.space.spot.is_none()),
                What::File { ext, .. } => {
                    let lit = self.space.spot.is_none_or(|wanted| wanted == ext);
                    let color = pal.shade(folder.shades.of(ext));
                    (if lit { color } else { pal.bg.lerp_to_gamma(color, 0.22) }, lit)
                }
            };
            let fate = tile_fate(&self.space.gone, folder, tile);
            let fill = if fate.is_some() { pal.faded(fill) } else { fill };
            // L'écart entre deux cases laisse voir leur dossier.
            let gap = match side {
                s if s >= 26.0 => (1.5 / pixel).round() * pixel,
                s if s >= 4.0 * pixel => pixel,
                _ => 0.0,
            };
            let r = Rect::from_min_max(r.min, r.max - Vec2::splat(gap));
            // Un rien de lumière en haut, pour que chaque case se détache de ses voisines.
            let flat = matches!(tile.what, What::Folder { .. }) || side < 8.0;
            let (top, bottom) = if flat {
                (fill, fill)
            } else {
                (fill.lerp_to_gamma(Color32::WHITE, 0.05), fill.lerp_to_gamma(Color32::BLACK, 0.06))
            };
            add_tile(&mut mesh, r, top, bottom);
            if fate.is_some() {
                crossed.push(r);
            }
            if lit && r.width() >= NAMED.x && r.height() >= NAMED.y {
                self.label_tile(ui, folder, tile, r, fill, &mut labels);
            }
        }
        for r in crossed {
            add_outline(&mut mesh, r, if r.width().min(r.height()) >= 12.0 { 2.0 } else { pixel }, pal.gone_edge);
        }
        Painted { rect, key, mesh: Arc::new(mesh), labels }
    }

    fn label_tile(&mut self, ui: &Ui, folder: &Folder, tile: &Tile, r: Rect, fill: Color32, labels: &mut Vec<Label>) {
        let pal = self.pal;
        let room = r.width() - 10.0;
        let mut put = |text: String, font: egui::FontId, at: egui::Pos2, color: Color32| {
            labels.push(Label { clip: r, at, job: LayoutJob::simple_singleline(text, font, color), color });
        };
        let name = match tile.what {
            What::Folder { title: 0.0, .. } => return,
            What::Folder { id, .. } => super::space::place_name(&folder.tree, id),
            What::File { file, .. } => about(folder, Item::File(file)).name,
            What::Small { count } => {
                let n = grouped(count);
                let options = [tf!("{n} petits fichiers", "{n} small files"), tf!("{n} petits", "{n} small"), format!("+{n}")];
                let fits = |text: &String| {
                    ui.fonts_mut(|f| f.layout_no_wrap(text.clone(), body(12.0), pal.text)).size().x <= room
                };
                let Some(text) = options.into_iter().find(fits) else { return };
                text
            }
        };
        self.relayout |= self.lazy_fonts.ensure(ui.ctx(), &name);
        if let What::Folder { title: height, .. } = tile.what {
            let font = if tile.level == 0 { strong(13.0) } else { body(12.0) };
            let y = r.top() + (height - font.size * 1.25) / 2.0;
            let size = format_size(tile.size);
            let wide = ui.fonts_mut(|f| f.layout_no_wrap(size.clone(), body(12.0), pal.muted)).size().x;
            let with_size = room > wide + 70.0;
            let left = if with_size { room - wide - 10.0 } else { room };
            let name = ui.fonts_mut(|f| elide_middle(f, &name, &[], &font, left, tail(left))).0;
            put(name, font, pos2(r.left() + 5.0, y), pal.text);
            if with_size {
                put(size, body(12.0), pos2(r.right() - 5.0 - wide, r.top() + (height - 15.0) / 2.0), pal.muted);
            }
            return;
        }
        let ink = pal.ink_on(fill);
        let font = if r.width() >= 150.0 && r.height() >= 60.0 { body(14.0) } else { body(12.0) };
        let line = font.size * 1.3;
        let name = ui.fonts_mut(|f| elide_middle(f, &name, &[], &font, room, tail(room))).0;
        put(name, font, r.min + vec2(5.0, 2.0), ink);
        if r.height() >= 2.0 * line + 6.0 {
            put(format_size(tile.size), body(12.0), r.min + vec2(5.0, 3.0 + line), ink);
        }
    }

    fn map_tooltip(&mut self, ui: &Ui, folder: &Folder, tile: &Tile) {
        let pal = self.pal;
        let tree = &folder.tree;
        let whole = tree.total(folder.node).size(folder.with_online);
        let (heading, detail) = match tile.what {
            What::Folder { id, .. } => {
                let total = tree.total(id);
                (super::space::place_name(tree, id), plural(total.files, FILES))
            }
            What::File { file, .. } => {
                let a = about(folder, Item::File(file));
                let online = if a.flags & F_CLOUD != 0 { t!(", en ligne", ", online") } else { "" };
                let family = tree.family(file);
                let kind = if family == Family::Other { "" } else { family.label() };
                (a.name, format!("{kind}{online}").trim_start_matches(", ").to_owned())
            }
            What::Small { count } => {
                let tiny = Noun(
                    Both("fichier trop petit pour la carte", "file too small for the map"),
                    Both("fichiers trop petits pour la carte", "files too small for the map"),
                );
                (plural(count, tiny), String::new())
            }
        };
        let fate = tile_fate(&self.space.gone, folder, tile);
        let place = match tile.what {
            What::Folder { id, .. } => tree.parent(id).unwrap_or(id),
            _ => tile.folder,
        };
        let place = if place == crate::engine::space::EVERYTHING {
            String::new()
        } else {
            place_of(&display_safe(&platform::index_text(&tree.path(place))), self.engine.known_folders())
        };
        self.relayout |= self.lazy_fonts.ensure(ui.ctx(), &heading);
        self.relayout |= self.lazy_fonts.ensure(ui.ctx(), &place);
        let mut tip = egui::Tooltip::always_open(ui.ctx().clone(), ui.layer_id(), Id::unique("info-carte"), egui::PopupAnchor::Pointer);
        tip.popup = tip.popup.gap(18.0).width(360.0);
        tip.show(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.add(egui::Label::new(strong(14.0).into_text(format::shorten(&heading, 120))).wrap());
            let mut line = tf!("{}, {} du dossier affiché", "{}, {} of the folder shown", format_size(tile.size), share(tile.size, whole));
            if !detail.is_empty() {
                line.push_str(&format!(", {}", lower_first(&detail)));
            }
            ui.label(egui::RichText::new(line).size(13.0));
            if let Some(how) = fate {
                ui.label(egui::RichText::new(fate_label(how)).size(13.0).color(pal.gone));
            }
            if !place.is_empty() {
                let place = ui.fonts_mut(|f| elide_steps(f, &place, &[], &body(12.5), 350.0)).0;
                ui.label(egui::RichText::new(place).size(12.5).color(pal.muted));
            }
        });
    }
}

/// Ce que désigne une case : les petits fichiers réunis désignent leur dossier.
fn target(tile: &Tile) -> Item {
    match tile.what {
        What::Folder { id, .. } => Item::Folder(id),
        What::File { file, .. } => Item::File(file),
        What::Small { .. } => Item::Folder(tile.folder as NodeId),
    }
}

/// Comment ce que montre cette case a été supprimé.
fn tile_fate(gone: &Gone, folder: &Folder, tile: &Tile) -> Option<Removal> {
    match tile.what {
        What::File { file, .. } => gone.file_fate(file, tile.folder),
        _ => gone.fate(&folder.tree, target(tile)),
    }
}

/// Dans une case étroite, seul le début d'un nom reste reconnaissable.
fn tail(room: f32) -> f32 {
    if room < 110.0 { 0.0 } else { 0.3 }
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().into_iter().flat_map(char::to_lowercase).chain(chars).collect()
}

/// Fond d'un dossier : un ton de plus à chaque niveau, puis toujours le même.
fn frame_color(pal: &Palette, level: u16) -> Color32 {
    match level {
        0 => pal.selected,
        1 => pal.hover,
        _ => pal.panel,
    }
}

fn small_color(pal: &Palette) -> Color32 {
    pal.line
}

fn add_tile(mesh: &mut Mesh, r: Rect, top: Color32, bottom: Color32) {
    let base = mesh.vertices.len() as u32;
    for (pos, color) in [(r.left_top(), top), (r.right_top(), top), (r.right_bottom(), bottom), (r.left_bottom(), bottom)] {
        mesh.vertices.push(Vertex { pos, uv: WHITE_UV, color });
    }
    mesh.add_triangle(base, base + 1, base + 2);
    mesh.add_triangle(base, base + 2, base + 3);
}

/// Contour d'une case, tracé vers l'intérieur.
fn add_outline(mesh: &mut Mesh, r: Rect, width: f32, color: Color32) {
    let inner = r.shrink(width.min(r.width() / 2.0).min(r.height() / 2.0));
    for side in [
        r.with_max_y(inner.top()),
        r.with_min_y(inner.bottom()),
        Rect::from_min_max(pos2(r.left(), inner.top()), inner.left_bottom()),
        Rect::from_min_max(inner.right_top(), pos2(r.right(), inner.bottom())),
    ] {
        add_tile(mesh, side, color, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carrying_a_point_there_and_back_changes_nothing() {
        let a = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 200.0));
        let b = Rect::from_min_size(pos2(0.0, 0.0), vec2(1.0, 1.0));
        for p in [a.min, a.max, a.center(), pos2(37.0, 91.0)] {
            assert!((carry(carry(p, a, b), b, a) - p).length() < 1e-3);
        }
        assert_eq!(carry(a.min, a, b), b.min);
        assert_eq!(carry(a.max, a, b), b.max);
    }
}
