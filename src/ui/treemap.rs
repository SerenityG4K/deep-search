//! Géométrie de la carte : chaque fichier devient une case dont la surface suit la taille,
//! rangée dans celle de son dossier. Rien n'est dessiné ici, pour que le calcul se fasse sur
//! un autre fil et se vérifie sans écran.

use egui::{Rect, Vec2, pos2, vec2};

use crate::engine::space::{Extension, FileRef, Item, NodeId, Row, SpaceTree};

/// En dessous de cette surface, un fichier n'a plus de case à lui : il rejoint ses voisins.
const MIN_AREA: f32 = 12.0;
/// Niveaux de dossiers dont le nom est écrit sur la carte.
const TITLED_LEVELS: u16 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    /// Fond d'un dossier. `title` : hauteur du bandeau qui porte son nom, ou zéro.
    Folder { id: NodeId, title: f32 },
    File { file: FileRef, ext: Extension },
    /// Tout ce qui est trop petit pour être montré un par un.
    Small { count: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    /// En points, depuis le coin de la carte.
    pub rect: Rect,
    pub what: What,
    pub size: u64,
    /// Dossier qui contient directement cette case.
    pub folder: NodeId,
    pub level: u16,
}

/// Une carte prête à dessiner. Un dossier précède toujours son contenu.
#[derive(Default)]
pub struct Map {
    pub size: Vec2,
    pub tiles: Vec<Tile>,
}

impl Map {
    /// Case la plus précise à cet endroit.
    pub fn at(&self, p: Vec2) -> Option<&Tile> {
        let p = p.to_pos2();
        // Les cases d'un même niveau se touchent : la dernière qui contient le point est la
        // plus profonde.
        self.tiles.iter().rev().find(|t| t.rect.min.x <= p.x && p.x < t.rect.max.x && t.rect.min.y <= p.y && p.y < t.rect.max.y)
    }

    /// Case de cet élément, s'il est assez gros pour en avoir une.
    pub fn tile_of(&self, item: Item) -> Option<&Tile> {
        self.tiles.iter().find(|t| match (t.what, item) {
            (What::Folder { id, .. }, Item::Folder(wanted)) => id == wanted,
            (What::File { file, .. }, Item::File(wanted)) => file == wanted,
            _ => false,
        })
    }
}

pub struct Mapper<'a> {
    pub tree: &'a SpaceTree,
    pub with_online: bool,
    /// Points physiques par point : les bords tombent sur de vrais pixels.
    pub scale: f32,
}

impl Mapper<'_> {
    pub fn map(&self, node: NodeId, size: Vec2) -> Map {
        let mut map = Map { size, tiles: Vec::new() };
        if size.x >= 1.0 && size.y >= 1.0 && size.is_finite() {
            self.fill(node, Rect::from_min_size(pos2(0.0, 0.0), size), 0, &mut map.tiles);
        }
        map
    }

    fn snap(&self, r: Rect) -> Rect {
        let on_pixel = |v: f32| (v * self.scale).round() / self.scale;
        Rect::from_min_max(pos2(on_pixel(r.min.x), on_pixel(r.min.y)), pos2(on_pixel(r.max.x), on_pixel(r.max.y)))
    }

    fn fill(&self, node: NodeId, rect: Rect, level: u16, out: &mut Vec<Tile>) {
        let area = rect.area();
        let total = self.tree.total(node).size(self.with_online);
        if total == 0 || area < 1.0 {
            return;
        }
        // Seul ce qui aura une case est trié : un dossier peut contenir des milliers de fichiers.
        let floor = (MIN_AREA as f64 / area as f64 * total as f64) as u64;
        let mut shown: Vec<Row> = Vec::new();
        let (mut small, mut count) = (0u64, 0u64);
        for id in self.tree.subfolders(node) {
            let weight = self.tree.total(id);
            let size = weight.size(self.with_online);
            if size > floor {
                shown.push(Row { item: Item::Folder(id), size });
            } else {
                small += size;
                count += weight.files;
            }
        }
        for (file, size) in self.tree.files(node, self.with_online) {
            if size > floor {
                shown.push(Row { item: Item::File(file), size });
            } else {
                small += size;
                count += 1;
            }
        }
        shown.sort_unstable_by(|a, b| b.size.cmp(&a.size).then_with(|| order(a.item).cmp(&order(b.item))));
        let mut sizes: Vec<f64> = shown.iter().map(|r| r.size as f64).collect();
        // Les petits fichiers réunis ferment la marche, quelle que soit leur somme.
        let with_small = small > floor / 4;
        if with_small {
            sizes.push(small as f64);
        }
        for (i, cell) in squarify(&sizes, rect).into_iter().enumerate() {
            let cell = self.snap(cell);
            if cell.width() <= 0.0 || cell.height() <= 0.0 {
                continue;
            }
            let Some(row) = shown.get(i) else {
                out.push(Tile { rect: cell, what: What::Small { count }, size: small, folder: node, level });
                continue;
            };
            match row.item {
                Item::File(file) => {
                    let what = What::File { file, ext: self.tree.extension(file) };
                    out.push(Tile { rect: cell, what, size: row.size, folder: node, level });
                }
                Item::Folder(id) => {
                    let title = title_height(cell, level);
                    out.push(Tile { rect: cell, what: What::Folder { id, title }, size: row.size, folder: node, level });
                    let pad = match cell.width().min(cell.height()) {
                        side if side >= 28.0 && level == 0 => 2.0,
                        side if side >= 14.0 => 1.0,
                        _ => 0.0,
                    };
                    let inner = Rect::from_min_max(cell.min + vec2(pad, pad.max(title)), cell.max - vec2(pad, pad));
                    self.fill(id, inner, level.saturating_add(1), out);
                }
            }
        }
    }
}

/// À taille égale, un ordre qui ne change pas d'un calcul à l'autre.
fn order(item: Item) -> (u32, u32) {
    match item {
        Item::Folder(id) => (0, id),
        Item::File(f) => (f.seg + 1, f.idx),
    }
}

fn title_height(cell: Rect, level: u16) -> f32 {
    let (wide, high, title) = if level == 0 { (52.0, 40.0, 20.0) } else { (74.0, 52.0, 17.0) };
    if level < TITLED_LEVELS && cell.width() >= wide && cell.height() >= high { title } else { 0.0 }
}

/// Découpe `rect` en cases de surfaces proportionnelles à `sizes`, aussi carrées que possible
/// (Bruls, Huizing et van Wijk, 2000). Les cases se touchent et couvrent tout le rectangle.
pub fn squarify(sizes: &[f64], rect: Rect) -> Vec<Rect> {
    let mut out = Vec::with_capacity(sizes.len());
    let mut left: f64 = sizes.iter().sum();
    if left <= 0.0 {
        return sizes.iter().map(|_| Rect::from_min_size(rect.min, Vec2::ZERO)).collect();
    }
    let (mut x, mut y) = (rect.min.x as f64, rect.min.y as f64);
    let (mut w, mut h) = (rect.width().max(0.0) as f64, rect.height().max(0.0) as f64);
    let mut at = 0;
    while at < sizes.len() {
        // Une rangée le long du petit côté, allongée tant que ses cases deviennent plus carrées.
        let scale = if left > 0.0 { w * h / left } else { 0.0 };
        let side = w.min(h);
        let (mut end, mut row, mut worst) = (at, 0.0, f64::INFINITY);
        while end < sizes.len() {
            let sum = row + sizes[end];
            let (largest, smallest) = (sizes[at].max(sizes[end]), sizes[end]);
            let depth = if side > 0.0 { sum * scale / side } else { 0.0 };
            let ratio = |size: f64| {
                let length = if depth > 0.0 { size * scale / depth } else { 0.0 };
                if length > 0.0 && depth > 0.0 { (length / depth).max(depth / length) } else { f64::INFINITY }
            };
            let next = ratio(largest).max(ratio(smallest));
            if end > at && next > worst {
                break;
            }
            (row, worst) = (sum, next);
            end += 1;
        }
        let last = end == sizes.len();
        let across = w >= h;
        let depth = match (last, across) {
            // La dernière rangée va jusqu'au bord : aucun liseré vide par arrondi.
            (true, true) => w,
            (true, false) => h,
            _ if left > 0.0 => (if across { w } else { h }) * row / left,
            _ => 0.0,
        };
        let mut along = 0.0;
        for (i, size) in sizes[at..end].iter().enumerate() {
            let start = if row > 0.0 { along / row } else { 0.0 };
            along += size;
            let stop = if at + i + 1 == end || row <= 0.0 { 1.0 } else { along / row };
            let cell = if across {
                [x, y + h * start, x + depth, y + h * stop]
            } else {
                [x + w * start, y, x + w * stop, y + depth]
            };
            let [x0, y0, x1, y1] = cell.map(|v| v as f32);
            out.push(Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)));
        }
        if across {
            x += depth;
            w = (w - depth).max(0.0);
        } else {
            y += depth;
            h = (h - depth).max(0.0);
        }
        left -= row;
        at = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::engine::index::testkit::{real, segment};
    use crate::engine::search::Snapshot;
    use crate::engine::space::EVERYTHING;

    const AREA: Rect = Rect { min: egui::Pos2 { x: 10.0, y: 20.0 }, max: egui::Pos2 { x: 610.0, y: 420.0 } };

    #[test]
    fn cells_cover_the_rectangle_in_proportion() {
        let mut sizes: Vec<f64> = (1..=60).map(|i| f64::from(i * i % 97 + 1)).collect();
        sizes.sort_by(|a, b| b.total_cmp(a));
        let cells = squarify(&sizes, AREA);
        let total: f64 = sizes.iter().sum();
        let mut covered = 0.0;
        for (size, cell) in sizes.iter().zip(&cells) {
            let expected = size / total * AREA.area() as f64;
            assert!((cell.area() as f64 - expected).abs() < 0.5, "{size} : {} au lieu de {expected}", cell.area());
            assert!(AREA.expand(0.01).contains_rect(*cell));
            covered += cell.area() as f64;
        }
        assert!((covered - AREA.area() as f64).abs() < 1.0);
        for (i, a) in cells.iter().enumerate() {
            for b in &cells[i + 1..] {
                let shared = a.intersect(*b);
                assert!(!shared.is_positive() || shared.area() < 0.1, "{a:?} et {b:?} se recouvrent");
            }
        }
    }

    #[test]
    fn equal_sizes_give_nearly_square_cells() {
        for cell in squarify(&[1.0; 24], AREA) {
            let ratio = (cell.width() / cell.height()).max(cell.height() / cell.width());
            assert!(ratio < 2.0, "{cell:?}");
        }
    }

    #[test]
    fn degenerate_inputs_do_not_break_the_layout() {
        assert!(squarify(&[], AREA).is_empty());
        assert_eq!(squarify(&[0.0, 0.0], AREA).len(), 2);
        assert_eq!(squarify(&[5.0], AREA), [AREA]);
        for rect in [Rect::from_min_size(AREA.min, Vec2::ZERO), Rect::from_min_size(AREA.min, vec2(300.0, 0.0))] {
            let cells = squarify(&[3.0, 2.0, 0.0, 1e18], rect);
            assert_eq!(cells.len(), 4);
            assert!(cells.iter().all(|c| c.is_finite()));
        }
        // Les petits réunis en dernier peuvent peser plus que tout le reste.
        let cells = squarify(&[2.0, 1.0, 50.0], AREA);
        assert!((cells[2].area() / AREA.area() - 50.0 / 53.0).abs() < 0.01);
    }

    fn tree(items: &[(&str, &str, u64, u32)]) -> SpaceTree {
        let snapshot = Snapshot { segments: vec![Arc::new(segment(items))], ..Snapshot::empty() };
        SpaceTree::build(Arc::new(snapshot), &[real(r"C:\")])
    }

    #[test]
    fn every_file_large_enough_gets_a_tile_inside_its_folder() {
        const M: u64 = 1 << 20;
        let t = tree(&[
            (r"C:\", "films\\", 0, 0),
            (r"C:\", "seul.zip", 200 * M, 0),
            (r"C:\films", "a.mp4", 500 * M, 0),
            (r"C:\films", "b.mp4", 300 * M, 0),
            (r"C:\films", "miette.txt", 4096, 0),
        ]);
        let mapper = Mapper { tree: &t, with_online: false, scale: 1.5 };
        let root = t.find(&real(r"C:\")).unwrap();
        let map = mapper.map(root, vec2(600.0, 400.0));
        let films = Item::Folder(t.find(&real(r"C:\films")).unwrap());
        let folder = map.tile_of(films).unwrap();
        let files: Vec<&Tile> = map.tiles.iter().filter(|x| matches!(x.what, What::File { .. })).collect();
        assert_eq!(files.len(), 3, "la miette est trop petite pour une case");
        for file in files.iter().filter(|f| f.level == 1) {
            assert!(folder.rect.contains_rect(file.rect));
            assert_eq!(map.at(file.rect.center().to_vec2()), Some(*file));
        }
        for tile in &map.tiles {
            for edge in [tile.rect.min.x, tile.rect.min.y, tile.rect.max.x, tile.rect.max.y] {
                assert!((edge * 1.5 - (edge * 1.5).round()).abs() < 0.01, "bord entre deux pixels : {edge}");
            }
        }
        assert!(map.at(vec2(-1.0, 5.0)).is_none());
        assert!(map.at(vec2(600.0, 400.0)).is_none());
    }

    #[test]
    fn many_small_files_share_one_tile() {
        let names: Vec<String> = (0..5000).map(|i| format!("f{i}.txt")).collect();
        let items: Vec<(&str, &str, u64, u32)> = names.iter().map(|n| (r"C:\petits", n.as_str(), 4096, 0)).collect();
        let t = tree(&items);
        let map = Mapper { tree: &t, with_online: false, scale: 1.0 }.map(EVERYTHING, vec2(150.0, 100.0));
        let small: Vec<&Tile> = map.tiles.iter().filter(|x| matches!(x.what, What::Small { .. })).collect();
        assert_eq!(small.len(), 1);
        assert_eq!(small[0].what, What::Small { count: 5000 });
        assert_eq!(small[0].size, 5000 * 4096);
    }

    #[test]
    fn an_empty_folder_gives_an_empty_map() {
        let t = tree(&[(r"C:\", "vide.txt", 0, 0)]);
        let mapper = Mapper { tree: &t, with_online: false, scale: 1.0 };
        assert!(mapper.map(EVERYTHING, vec2(300.0, 200.0)).tiles.iter().all(|x| matches!(x.what, What::Folder { .. })));
        assert!(mapper.map(EVERYTHING, Vec2::ZERO).tiles.is_empty());
    }
}
