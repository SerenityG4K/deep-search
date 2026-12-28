//! Petits composants dessinés à la main, pour une interface cohérente et un focus
//! clavier toujours visible.

use egui::{
    Align, Color32, CornerRadius, CursorIcon, Layout, Painter, Pos2, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};

use super::icons;
use super::theme::{Palette, body};

const RADIUS: CornerRadius = CornerRadius::same(7);
const TOGGLE_PAD: f32 = 10.0;

/// Dessine une icône centrée sur ce que l'on en voit. Le centrage par la hauteur de ligne
/// la fait glisser de quelques pixels dès que l'échelle d'affichage n'est pas de 100 %.
pub fn icon_at(painter: &Painter, center: Pos2, icon: &str, size: f32, color: Color32) {
    let galley = painter.layout_no_wrap(icon.to_owned(), body(size), color);
    let ink = galley.mesh_bounds;
    let middle = if ink.is_positive() { ink.center() } else { galley.rect.center() };
    painter.galley(center - middle.to_vec2(), galley, color);
}

/// Icône posée dans la mise en page, sur la même ligne que le texte voisin.
pub fn icon_label(ui: &mut Ui, icon: &str, size: f32, color: Color32) -> Response {
    let height = size.max(ui.spacing().interact_size.y);
    let (rect, resp) = ui.allocate_exact_size(vec2(size, height), Sense::hover());
    icon_at(ui.painter(), rect.center(), icon, size, color);
    resp
}

/// Contour de focus clavier, identique partout.
pub fn focus_ring(ui: &Ui, resp: &Response, pal: &Palette) {
    if resp.has_focus() {
        ui.painter().rect_stroke(resp.rect.expand(1.0), RADIUS, Stroke::new(2.0, pal.text), StrokeKind::Outside);
    }
}

/// Ligne de boutons dont le texte, et non le fond, s'aligne sur la marge.
pub fn hanging_row<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let area = ui.available_rect_before_wrap();
    let row = Rect::from_min_size(area.min, vec2(area.width(), height));
    let outer = Rect::from_min_max(row.min - vec2(TOGGLE_PAD, 0.0), row.max);
    let mut child = ui.new_child(UiBuilder::new().max_rect(outer).layout(Layout::left_to_right(Align::Center)));
    child.spacing_mut().item_spacing.x = 2.0;
    let out = add(&mut child);
    ui.advance_cursor_after_rect(row);
    out
}

/// Bouton texte discret, sur fond plein quand il est actif.
pub fn text_toggle(ui: &mut Ui, label: &str, on: bool, pal: &Palette) -> Response {
    toggle(ui, label, None, on, pal)
}

/// Bouton qui déroule une liste.
pub fn drop_button(ui: &mut Ui, label: &str, pal: &Palette) -> Response {
    toggle(ui, label, Some(icons::CARET_DOWN), false, pal)
}

fn toggle(ui: &mut Ui, label: &str, trailing: Option<&str>, on: bool, pal: &Palette) -> Response {
    let color = if on { pal.text } else { pal.muted };
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), body(13.5), color));
    let extra = if trailing.is_some() { 16.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 2.0 * TOGGLE_PAD + extra, 28.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, on, label));
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let color = if on || resp.hovered() { pal.text } else { pal.muted };
    if on {
        ui.painter().rect_filled(rect, RADIUS, pal.selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, RADIUS, pal.hover);
    }
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley_with_override_text_color(pos2(rect.left() + TOGGLE_PAD, y), galley, color);
    if let Some(icon) = trailing {
        icon_at(ui.painter(), pos2(rect.right() - 15.0, rect.center().y), icon, 11.0, color);
    }
    focus_ring(ui, &resp, pal);
    resp
}

/// Bouton carré ne portant qu'une icône, décrite pour les lecteurs d'écran et par une infobulle.
pub fn icon_button(ui: &mut Ui, icon: &str, tip: &str, on: bool, pal: &Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, on, tip));
    let resp = resp.on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() || on {
        ui.painter().rect_filled(rect, RADIUS, if on { pal.selected } else { pal.hover });
    }
    let color = if on || resp.hovered() { pal.text } else { pal.muted };
    icon_at(ui.painter(), rect.center(), icon, 18.0, color);
    focus_ring(ui, &resp, pal);
    resp
}

/// Bouton encadré avec une icône facultative. `primary` : l'action principale, en surligneur.
pub fn action_button(ui: &mut Ui, icon: Option<&str>, label: &str, primary: bool, pal: &Palette) -> Response {
    let fg = if primary { pal.on_marker } else { pal.text };
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), body(14.0), fg));
    let lead = if icon.is_some() { 23.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + lead + 24.0, 34.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let (fill, stroke) = match (primary, resp.hovered()) {
        (true, false) => (pal.marker, Stroke::NONE),
        (true, true) => (pal.marker.lerp_to_gamma(Color32::WHITE, 0.25), Stroke::NONE),
        (false, false) => (Color32::TRANSPARENT, Stroke::new(1.0, pal.line)),
        (false, true) => (pal.hover, Stroke::new(1.0, pal.muted)),
    };
    ui.painter().rect(rect, RADIUS, fill, stroke, StrokeKind::Inside);
    if let Some(icon) = icon {
        icon_at(ui.painter(), pos2(rect.left() + 21.0, rect.center().y), icon, 16.0, fg);
    }
    ui.painter().galley(pos2(rect.left() + 12.0 + lead, rect.center().y - galley.size().y / 2.0), galley, fg);
    focus_ring(ui, &resp, pal);
    resp
}

/// Lien d'action dans une phrase, souligné d'un trait fin.
pub fn inline_link(ui: &mut Ui, label: &str, tip: Option<&str>, pal: &Palette) -> Response {
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), body(14.0), pal.text));
    // Autant de place au-dessus qu'en dessous : le texte reste sur la ligne de ses voisins.
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(0.0, 6.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Link, true, label));
    let mut resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if let Some(t) = tip {
        resp = resp.on_hover_text(t);
    }
    ui.painter().galley(rect.min + vec2(0.0, 3.0), galley, pal.text);
    let y = rect.bottom() - 1.0;
    let color = if resp.hovered() { pal.text } else { pal.muted.gamma_multiply(0.6) };
    ui.painter().line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, color));
    focus_ring(ui, &resp, pal);
    resp
}

/// Morceau de la requête tel qu'il a été compris. Un clic l'annule, ce que dit la croix.
pub fn chip(ui: &mut Ui, label: &str, tip: &str, pal: &Palette) -> Response {
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), body(13.5), pal.text));
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 32.0, 24.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    let resp = resp.on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand);
    ui.painter().rect_filled(rect, RADIUS, if resp.hovered() { pal.selected } else { pal.hover });
    ui.painter().galley(pos2(rect.left() + 9.0, rect.center().y - galley.size().y / 2.0), galley, pal.text);
    let color = if resp.hovered() { pal.text } else { pal.muted };
    icon_at(ui.painter(), pos2(rect.right() - 13.0, rect.center().y), icons::CLOSE, 11.0, color);
    focus_ring(ui, &resp, pal);
    resp
}

/// Touche de clavier, dessinée comme telle.
pub fn key_cap(ui: &mut Ui, keys: &str, pal: &Palette) {
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(keys.to_owned(), body(12.0), pal.text));
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 20.0), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, keys));
    ui.painter().rect_stroke(rect, CornerRadius::same(5), Stroke::new(1.0, pal.line), StrokeKind::Inside);
    ui.painter().galley(pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0), galley, pal.text);
}

/// Ligne de menu : icône, libellé et raccourci. `on` : choix actuel.
pub fn menu_item(ui: &mut Ui, icon: Option<&str>, label: &str, keys: &str, on: bool, pal: &Palette) -> Response {
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), body(14.0), pal.text));
    let hint = ui.fonts_mut(|f| f.layout_no_wrap(keys.to_owned(), body(12.0), pal.muted));
    let lead = if icon.is_some() { 36.0 } else { 12.0 };
    let gap = if keys.is_empty() { 12.0 } else { 40.0 };
    let wanted = lead + galley.size().x + gap + hint.size().x + 10.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(wanted.max(ui.available_width()), 30.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::MenuItem, true, on, label));
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if on || resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, RADIUS, if on { pal.selected } else { pal.hover });
    }
    let y = rect.center().y;
    if let Some(icon) = icon {
        icon_at(ui.painter(), pos2(rect.left() + 19.0, y), icon, 16.0, pal.muted);
    }
    ui.painter().galley(pos2(rect.left() + lead, y - galley.size().y / 2.0), galley, pal.text);
    ui.painter().galley(pos2(rect.right() - 10.0 - hint.size().x, y - hint.size().y / 2.0), hint, pal.muted);
    resp
}
