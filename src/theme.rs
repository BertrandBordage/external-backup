//! Apparence : palette claire/sombre, polices, et quelques widgets dessinés
//! sur mesure (boutons, case à cocher, interrupteur, icônes vectorielles).

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Frame, Margin, Pos2, Rect, Response, Role, Sense, Shape, Stroke, StrokeKind, TextStyle, Theme,
    Ui, Vec2, WidgetInfo, pos2, vec2,
};

// --------------------------------------------------------------------------
// Palette
// --------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub card: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub danger_hover: Color32,
    pub hover: Color32,
    pub track: Color32,
    pub sunken: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub const LIGHT: Palette = Palette {
    bg: hex(0xF3F5F8),
    card: hex(0xFFFFFF),
    border: hex(0xE1E5EB),
    text: hex(0x1A1F26),
    muted: hex(0x657080),
    accent: hex(0x2563EB),
    accent_hover: hex(0x1D4FD0),
    accent_soft: hex(0xE9F0FE),
    success: hex(0x17803D),
    success_soft: hex(0xE8F6ED),
    warning: hex(0xB25A06),
    warning_soft: hex(0xFDF4E4),
    danger: hex(0xC9372C),
    danger_hover: hex(0xAD2B21),
    hover: hex(0xF2F4F7),
    track: hex(0xE6EAF0),
    sunken: hex(0xF7F8FA),
};

pub const DARK: Palette = Palette {
    bg: hex(0x14161A),
    card: hex(0x1D2026),
    border: hex(0x2C3038),
    text: hex(0xE8EAED),
    muted: hex(0x9AA3AF),
    accent: hex(0x4A8BF5),
    accent_hover: hex(0x6A9FF7),
    accent_soft: hex(0x1C2940),
    success: hex(0x4CD486),
    success_soft: hex(0x16281E),
    warning: hex(0xF2AE4B),
    warning_soft: hex(0x2E2416),
    danger: hex(0xEF6B61),
    danger_hover: hex(0xF3887F),
    hover: hex(0x252930),
    track: hex(0x2C3038),
    sunken: hex(0x17191D),
};

pub fn pal(ui: &Ui) -> Palette {
    if ui.visuals().dark_mode { DARK } else { LIGHT }
}

// --------------------------------------------------------------------------
// Polices et style global
// --------------------------------------------------------------------------

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn setup(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "noto".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/NotoSans-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "noto-semibold".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/NotoSans-SemiBold.ttf"))),
    );
    // Pas de polices par défaut d'egui (1,4 Mo) : Noto Sans couvre le latin
    // (accents décomposés compris, comme dans les noms de fichiers macOS),
    // le grec, le cyrillique et le vietnamien. Le journal n'a pas besoin
    // d'une police à chasse fixe.
    let prop = vec!["noto".to_string()];
    let bold = vec!["noto-semibold".to_string(), "noto".to_string()];
    fonts.families.insert(FontFamily::Monospace, prop.clone());
    fonts.families.insert(FontFamily::Proportional, prop);
    fonts.families.insert(FontFamily::Name("semibold".into()), bold);
    ctx.set_fonts(fonts);

    for (theme, p) in [(Theme::Light, LIGHT), (Theme::Dark, DARK)] {
        ctx.style_mut_of(theme, |s| {
            s.text_styles = [
                (TextStyle::Small, regular(12.0)),
                (TextStyle::Body, regular(14.0)),
                (TextStyle::Button, regular(14.0)),
                (TextStyle::Heading, semibold(20.0)),
                (TextStyle::Monospace, FontId::monospace(12.0)),
            ]
            .into();
            s.spacing.item_spacing = vec2(8.0, 8.0);
            s.spacing.button_padding = vec2(12.0, 6.0);
            s.spacing.interact_size.y = 28.0;

            let v = &mut s.visuals;
            v.panel_fill = p.bg;
            v.window_fill = p.card;
            v.window_stroke = Stroke::new(1.0, p.border);
            v.window_corner_radius = CornerRadius::same(14);
            v.extreme_bg_color = p.sunken;
            v.faint_bg_color = p.hover;
            v.hyperlink_color = p.accent;
            v.weak_text_color = Some(p.muted);
            v.warn_fg_color = p.warning;
            v.error_fg_color = p.danger;
            v.selection.bg_fill = p.accent_soft;
            v.selection.stroke = Stroke::new(1.0, p.accent);
            for w in [
                &mut v.widgets.noninteractive,
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
                &mut v.widgets.open,
            ] {
                w.corner_radius = CornerRadius::same(8);
                w.fg_stroke.color = p.text;
            }
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
            v.widgets.inactive.weak_bg_fill = p.card;
            v.widgets.inactive.bg_fill = p.card;
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
            v.widgets.hovered.weak_bg_fill = p.hover;
            v.widgets.hovered.bg_fill = p.hover;
            v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
            v.widgets.hovered.expansion = 0.0;
            v.widgets.active.weak_bg_fill = p.accent_soft;
            v.widgets.active.bg_fill = p.accent_soft;
            v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
            v.widgets.active.expansion = 0.0;
        });
    }
}

/// Carte : fond blanc (ou gris foncé), bordure fine, coins arrondis.
pub fn card(ui: &Ui) -> Frame {
    let p = pal(ui);
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}

/// Bandeau d'information coloré (succès, avertissement…).
pub fn banner(fill: Color32) -> Frame {
    Frame::new().fill(fill).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(14, 12))
}

// --------------------------------------------------------------------------
// Icônes vectorielles (tracées dans un carré `r`)
// --------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub enum Icon {
    Folder,
    Drive,
    Plus,
    Close,
    Check,
    Warning,
    Info,
    Journal,
    External,
    ChevronDown,
    ChevronRight,
    Refresh,
    Phone,
}

pub fn icon(painter: &egui::Painter, icon: Icon, r: Rect, color: Color32) {
    let s = r.width() / 16.0; // unité : 1/16 de l'icône
    let p = |x: f32, y: f32| pos2(r.left() + x * s, r.top() + y * s);
    let stroke = Stroke::new(1.5 * s.max(0.9), color);
    match icon {
        Icon::Folder => {
            let pts = vec![
                p(1.5, 4.0),
                p(1.5, 12.5),
                p(14.5, 12.5),
                p(14.5, 5.5),
                p(8.0, 5.5),
                p(6.5, 3.5),
                p(1.5, 3.5),
            ];
            painter.add(Shape::closed_line(pts, stroke));
        }
        Icon::Drive => {
            painter.rect_stroke(
                Rect::from_min_max(p(1.5, 8.5), p(14.5, 13.5)),
                CornerRadius::same((2.0 * s) as u8),
                stroke,
                StrokeKind::Middle,
            );
            painter.line(vec![p(3.0, 8.5), p(4.5, 3.0), p(11.5, 3.0), p(13.0, 8.5)], stroke);
            painter.circle_filled(p(11.5, 11.0), 1.0 * s, color);
        }
        Icon::Phone => {
            painter.rect_stroke(
                Rect::from_min_max(p(4.0, 1.2), p(12.0, 14.8)),
                CornerRadius::same((1.8 * s) as u8),
                stroke,
                StrokeKind::Middle,
            );
            painter.line_segment([p(7.0, 12.4), p(9.0, 12.4)], stroke);
        }
        Icon::Plus => {
            painter.line_segment([p(8.0, 3.0), p(8.0, 13.0)], stroke);
            painter.line_segment([p(3.0, 8.0), p(13.0, 8.0)], stroke);
        }
        Icon::Close => {
            painter.line_segment([p(4.0, 4.0), p(12.0, 12.0)], stroke);
            painter.line_segment([p(12.0, 4.0), p(4.0, 12.0)], stroke);
        }
        Icon::Check => {
            painter.line(vec![p(3.0, 8.5), p(6.5, 12.0), p(13.0, 4.5)], Stroke::new(2.0 * s, color));
        }
        Icon::Warning => {
            painter.add(Shape::closed_line(vec![p(8.0, 1.8), p(15.0, 14.0), p(1.0, 14.0)], stroke));
            painter.line_segment([p(8.0, 6.0), p(8.0, 9.8)], stroke);
            painter.circle_filled(p(8.0, 11.8), 0.9 * s, color);
        }
        Icon::Info => {
            painter.circle_stroke(r.center(), 6.5 * s, stroke);
            painter.line_segment([p(8.0, 7.2), p(8.0, 11.5)], stroke);
            painter.circle_filled(p(8.0, 5.0), 0.9 * s, color);
        }
        Icon::Journal => {
            painter.rect_stroke(
                Rect::from_min_max(p(3.0, 1.5), p(13.0, 14.5)),
                CornerRadius::same((1.5 * s) as u8),
                stroke,
                StrokeKind::Middle,
            );
            for y in [5.5, 8.5, 11.5] {
                painter.line_segment([p(5.5, y), p(10.5, y)], stroke);
            }
        }
        Icon::Refresh => {
            // arc parcouru dans le sens horaire (angles croissants, y vers le
            // bas), ouvert en haut à droite, terminé par une pointe pleine
            let c = r.center();
            let rad = 5.2 * s;
            let (a0, a1) = (15.0f32, 295.0f32);
            let at = |deg: f32| {
                let a = deg.to_radians();
                pos2(c.x + rad * a.cos(), c.y + rad * a.sin())
            };
            let pts: Vec<Pos2> = (0..=28).map(|i| at(a0 + (a1 - a0) * i as f32 / 28.0)).collect();
            painter.line(pts, stroke);
            let a = a1.to_radians();
            let end = at(a1);
            let tangent = vec2(-a.sin(), a.cos()); // sens de rotation
            let normal = vec2(a.cos(), a.sin());
            let tip = end + tangent * 2.8 * s;
            let back = end - tangent * 0.8 * s;
            painter.add(Shape::convex_polygon(
                vec![tip, back + normal * 2.7 * s, back - normal * 2.7 * s],
                color,
                Stroke::NONE,
            ));
        }
        Icon::ChevronDown => {
            painter.line(vec![p(4.0, 6.0), p(8.0, 10.0), p(12.0, 6.0)], stroke);
        }
        Icon::ChevronRight => {
            painter.line(vec![p(6.0, 4.0), p(10.0, 8.0), p(6.0, 12.0)], stroke);
        }
        Icon::External => {
            painter.line(vec![p(7.0, 3.0), p(3.0, 3.0), p(3.0, 13.0), p(13.0, 13.0), p(13.0, 9.0)], stroke);
            painter.line_segment([p(8.0, 8.0), p(13.5, 2.5)], stroke);
            painter.line(vec![p(9.5, 2.5), p(13.5, 2.5), p(13.5, 6.5)], stroke);
        }
    }
}

/// Icône dans une pastille arrondie colorée.
pub fn icon_tile(ui: &mut Ui, ic: Icon, size: f32, fg: Color32, bg: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same((size * 0.28) as u8), bg);
    let inner = size * 0.5;
    icon(ui.painter(), ic, Rect::from_center_size(rect.center(), Vec2::splat(inner)), fg);
}

// --------------------------------------------------------------------------
// Widgets
// --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Primary,
    Secondary,
    Danger,
    Ghost,
}

/// Bouton dessiné sur mesure, avec icône facultative.
pub fn button(ui: &mut Ui, kind: Kind, ic: Option<Icon>, text: &str) -> Response {
    let p = pal(ui);
    let enabled = ui.is_enabled();
    let height = if kind == Kind::Ghost { 32.0 } else { 38.0 };
    let pad = if kind == Kind::Ghost { 10.0 } else { 16.0 };
    let font = semibold(14.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, Color32::PLACEHOLDER);
    let icon_w = if ic.is_some() { 16.0 + 8.0 } else { 0.0 };
    let size = vec2(galley.size().x + icon_w + pad * 2.0, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let label = text.to_string();
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &label));

    if ui.is_rect_visible(rect) {
        let hot = enabled && (resp.hovered() || resp.has_focus());
        let (fill, stroke, fg) = match kind {
            Kind::Primary if !enabled => (p.track, Stroke::NONE, p.muted),
            Kind::Primary => (if hot { p.accent_hover } else { p.accent }, Stroke::NONE, Color32::WHITE),
            Kind::Danger => (if hot { p.danger_hover } else { p.danger }, Stroke::NONE, Color32::WHITE),
            Kind::Secondary => (
                if hot { p.hover } else { p.card },
                Stroke::new(1.0, if hot { p.muted } else { p.border }),
                if enabled { p.text } else { p.muted },
            ),
            Kind::Ghost => (
                if hot { p.accent_soft } else { Color32::TRANSPARENT },
                Stroke::NONE,
                if enabled { p.accent } else { p.muted },
            ),
        };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(8), fill, stroke, StrokeKind::Inside);
        let mut x = rect.left() + pad;
        if let Some(ic) = ic {
            icon(painter, ic, Rect::from_center_size(pos2(x + 8.0, rect.center().y), Vec2::splat(16.0)), fg);
            x += icon_w;
        }
        painter.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
    }
    if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

/// Petit bouton carré avec une seule icône.
/// Petit lien cliquable (texte coloré, fond au survol).
pub fn link(ui: &mut Ui, text: &str) -> Response {
    let p = pal(ui);
    let galley = ui.painter().layout_no_wrap(text.to_string(), semibold(12.5), p.accent);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(12.0, 6.0), Sense::click());
    let label = text.to_string();
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &label));
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(6), p.accent_soft);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().galley(rect.min + vec2(6.0, 3.0), galley, p.accent);
    resp
}

pub fn icon_button(ui: &mut Ui, ic: Icon, a11y_label: &str, visible: bool) -> Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    let label = a11y_label.to_string();
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &label));
    if visible || resp.hovered() {
        let hot = resp.hovered();
        if hot {
            ui.painter().rect_filled(rect, CornerRadius::same(8), p.hover);
        }
        let color = if hot { p.danger } else { p.muted };
        icon(ui.painter(), ic, Rect::from_center_size(rect.center(), Vec2::splat(14.0)), color);
    }
    resp.on_hover_text(a11y_label)
}

/// Case à cocher dessinée (sans interaction propre : la ligne entière est cliquable).
pub fn paint_checkbox(ui: &Ui, id: egui::Id, rect: Rect, checked: bool, hot: bool) {
    let p = pal(ui);
    let t = ui.ctx().animate_bool_responsive(id.with("chk"), checked);
    let painter = ui.painter();
    if t > 0.0 {
        let fill = lerp_color(p.card, if hot { p.accent_hover } else { p.accent }, t);
        painter.rect_filled(rect, CornerRadius::same(5), fill);
        let c = lerp_color(fill, Color32::WHITE, t);
        icon(painter, Icon::Check, rect.shrink(2.0), c);
    } else {
        painter.rect(
            rect,
            CornerRadius::same(5),
            p.card,
            Stroke::new(1.5, if hot { p.accent } else { p.muted }),
            StrokeKind::Inside,
        );
    }
}

/// Interrupteur marche/arrêt avec libellé et description.
pub fn toggle_row(ui: &mut Ui, on: &mut bool, title: &str, desc: &str, desc_color: Color32) -> Response {
    let p = pal(ui);
    let enabled = ui.is_enabled();
    let width = ui.available_width();
    let desc_galley = ui.painter().layout(desc.to_string(), regular(13.0), desc_color, width - 56.0);
    let title_galley = ui.painter().layout_no_wrap(title.to_string(), semibold(14.0), p.text);
    let h = (title_galley.size().y + 2.0 + desc_galley.size().y).max(24.0);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let label = title.to_string();
    let state = *on;
    resp.widget_info(|| WidgetInfo::selected(Role::Switch, enabled, state, &label));

    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let sw = Rect::from_min_size(pos2(rect.left(), rect.top() + 1.0), vec2(38.0, 22.0));
    let painter = ui.painter();
    let track = lerp_color(p.track, p.accent, t);
    painter.rect_filled(sw, CornerRadius::same(11), track);
    let knob_x = egui::lerp(sw.left() + 11.0..=sw.right() - 11.0, t);
    painter.circle_filled(pos2(knob_x, sw.center().y), 8.0, Color32::WHITE);
    if resp.hovered() && enabled {
        painter.rect_stroke(sw.expand(2.0), CornerRadius::same(13), Stroke::new(1.0, p.accent_soft), StrokeKind::Outside);
    }
    let x = rect.left() + 54.0;
    let th = title_galley.size().y;
    painter.galley(pos2(x, rect.top()), title_galley, p.text);
    painter.galley(pos2(x, rect.top() + th + 2.0), desc_galley, desc_color);
    if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

/// Interrupteur compact avec libellé sur une ligne (barre d'action).
pub fn toggle_inline(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let p = pal(ui);
    let enabled = ui.is_enabled();
    let galley = ui.painter().layout_no_wrap(label.to_string(), semibold(14.0), p.text);
    let size = vec2(34.0 + 10.0 + galley.size().x, 38.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let name = label.to_string();
    let state = *on;
    resp.widget_info(|| WidgetInfo::selected(Role::Switch, enabled, state, &name));
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let sw = Rect::from_min_size(pos2(rect.left(), rect.center().y - 10.0), vec2(34.0, 20.0));
    let painter = ui.painter();
    painter.rect_filled(sw, CornerRadius::same(10), lerp_color(p.track, p.accent, t));
    let knob_x = egui::lerp(sw.left() + 10.0..=sw.right() - 10.0, t);
    painter.circle_filled(pos2(knob_x, sw.center().y), 7.0, Color32::WHITE);
    let color = if *on { p.accent } else { p.text };
    painter.galley(pos2(sw.right() + 10.0, rect.center().y - galley.size().y / 2.0), galley, color);
    if enabled { resp.on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

/// Barre de progression fine et arrondie. `None` : animation d'attente.
pub fn progress_bar(ui: &mut Ui, frac: Option<f32>) {
    let p = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), p.track);
    match frac {
        Some(frac) => {
            let frac = frac.clamp(0.0, 1.0);
            if frac > 0.0 {
                let w = (rect.width() * frac).max(8.0);
                let fill = Rect::from_min_size(rect.min, vec2(w, rect.height()));
                painter.rect_filled(fill, CornerRadius::same(4), p.accent);
            }
        }
        None => {
            let t = (ui.input(|i| i.time) * 0.6).fract() as f32;
            let seg = rect.width() * 0.3;
            let x0 = rect.left() - seg + (rect.width() + seg) * t;
            let r = Rect::from_x_y_ranges(x0.max(rect.left())..=(x0 + seg).min(rect.right()), rect.y_range());
            painter.rect_filled(r, CornerRadius::same(4), p.accent);
            ui.ctx().request_repaint();
        }
    }
}

/// Texte sur une ligne, coupé avec « … » s'il dépasse `max_width`.
pub fn paint_text(ui: &Ui, pos: Pos2, text: &str, font: FontId, color: Color32, max_width: f32) -> Vec2 {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(10.0));
    let galley = ui.painter().layout_job(job);
    let size = galley.size();
    ui.painter().galley(pos, galley, color);
    size
}

/// Pastille dessinée, alignée à droite sur `right_center` ; renvoie sa largeur.
pub fn paint_badge(ui: &Ui, right_center: Pos2, text: &str, fg: Color32, bg: Color32) -> f32 {
    let galley = ui.painter().layout_no_wrap(text.to_string(), semibold(11.5), fg);
    let size = galley.size() + vec2(16.0, 6.0);
    let rect = Rect::from_min_size(pos2(right_center.x - size.x, right_center.y - size.y / 2.0), size);
    ui.painter().rect_filled(rect, CornerRadius::same((size.y / 2.0) as u8), bg);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
    size.x
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// Icône de la fenêtre : pixels RGBA 128×128 rendus depuis `assets/icon/icon.svg`.
pub fn app_icon() -> egui::IconData {
    egui::IconData { rgba: include_bytes!("../assets/icon/icon-128.rgba").to_vec(), width: 128, height: 128 }
}

/// Texte sur une ligne aligné à droite sur `right_top`, coupé avec « … » si besoin.
pub fn paint_text_right(ui: &Ui, right_top: Pos2, text: &str, font: FontId, color: Color32, max_width: f32) -> f32 {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(10.0));
    let galley = ui.painter().layout_job(job);
    let w = galley.size().x;
    ui.painter().galley(pos2(right_top.x - w, right_top.y), galley, color);
    w
}

/// Petite roue d'attente dessinée (tourne tant qu'elle est affichée).
pub fn paint_spinner(ui: &Ui, center: Pos2, radius: f32, color: Color32) {
    let t = ui.input(|i| i.time) as f32;
    let start = t * 5.0;
    let pts: Vec<Pos2> = (0..=20)
        .map(|i| {
            let a = start + 4.4 * i as f32 / 20.0;
            pos2(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect();
    ui.painter().line(pts, Stroke::new(1.8, color));
    ui.ctx().request_repaint();
}
