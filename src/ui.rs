//! Drawing helpers: glass panels, gradients, text, hand-drawn icons.

use egui::epaint::{Mesh, PathShape, PathStroke};
use egui::text::{LayoutJob, TextWrapping};
use egui::*;
use std::sync::Arc;

pub const R: u8 = 18;

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}
pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn white(a: u8) -> Color32 {
    // exact premultiplied white: egui's from_white_alpha/unmultiplied
    // premultiply with gamma correction, which makes faint white milky
    Color32::from_rgba_premultiplied(a, a, a, a)
}

pub fn shadow(p: &Painter, rect: Rect, r: u8, y: i8, blur: u8, alpha: u8) {
    p.add(epaint::Shadow { offset: [0, y], blur, spread: 0, color: Color32::from_black_alpha(alpha) }.as_shape(rect, CornerRadius::same(r)));
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    // both are premultiplied: lerping the raw channels stays premultiplied
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// Frosted panel: the background is already blurred, a light tint + hairline
/// border + soft top sheen sells the glass.
pub fn glass(p: &Painter, rect: Rect, r: u8) {
    p.rect_filled(rect, r, Color32::from_rgba_premultiplied(2, 2, 4, 34));
    p.rect_filled(rect, r, white(9));
    p.rect_stroke(rect, r, Stroke::new(1.0_f32, white(26)), StrokeKind::Inside);
}

pub fn vgradient(p: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    let mut m = Mesh::default();
    m.colored_vertex(rect.left_top(), top);
    m.colored_vertex(rect.right_top(), top);
    m.colored_vertex(rect.left_bottom(), bottom);
    m.colored_vertex(rect.right_bottom(), bottom);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 2, 3);
    p.add(Shape::mesh(m));
}

pub fn galley(ui: &Ui, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping { max_width: max_w.max(1.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    ui.fonts(|f| f.layout_job(job))
}

/// Draw single-line text, elided to max_w. `align` picks which point `pos` is.
pub fn text(ui: &Ui, pos: Pos2, align: Align2, s: &str, font: FontId, color: Color32, max_w: f32) -> Rect {
    let g = galley(ui, s, font, color, max_w);
    let rect = align.anchor_size(pos, g.size());
    ui.painter().galley(rect.min, g, color);
    rect
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn pts(c: Pos2, s: f32, v: &[(f32, f32)]) -> Vec<Pos2> {
    v.iter().map(|(x, y)| c + vec2(x * s, y * s)).collect()
}

pub enum Icon {
    Play,
    Pause,
    Next,
    Prev,
    Shuffle,
    Repeat,
    RepeatOne,
    Volume(f32),
    Search,
    Minimize,
    Maximize,
    Close,
    Plus,
    Heart(bool),
}

pub fn icon(p: &Painter, c: Pos2, s: f32, icon: Icon, col: Color32) {
    let st = Stroke::new((s * 0.11).clamp(1.4, 2.2), col);
    let fill = |v: &[(f32, f32)]| {
        p.add(Shape::Path(PathShape::convex_polygon(pts(c, s, v), col, Stroke::NONE)));
    };
    let line = |v: &[(f32, f32)]| {
        p.add(Shape::Path(PathShape::line(pts(c, s, v), PathStroke::new(st.width, col))));
    };
    match icon {
        Icon::Play => fill(&[(-0.32, -0.42), (0.44, 0.0), (-0.32, 0.42)]),
        Icon::Pause => {
            p.rect_filled(Rect::from_center_size(c + vec2(-0.2 * s, 0.0), vec2(0.22 * s, 0.78 * s)), 2, col);
            p.rect_filled(Rect::from_center_size(c + vec2(0.2 * s, 0.0), vec2(0.22 * s, 0.78 * s)), 2, col);
        }
        Icon::Next | Icon::Prev => {
            let m = if matches!(icon, Icon::Next) { 1.0 } else { -1.0 };
            fill(&[(-0.38 * m, -0.38), (0.24 * m, 0.0), (-0.38 * m, 0.38)]);
            p.rect_filled(Rect::from_center_size(c + vec2(0.33 * m * s, 0.0), vec2(0.13 * s, 0.76 * s)), 1, col);
        }
        Icon::Shuffle => {
            line(&[(-0.48, -0.28), (-0.2, -0.28), (0.12, 0.28), (0.36, 0.28)]);
            line(&[(-0.48, 0.28), (-0.2, 0.28), (0.12, -0.28), (0.36, -0.28)]);
            fill(&[(0.32, -0.42), (0.52, -0.28), (0.32, -0.14)]);
            fill(&[(0.32, 0.14), (0.52, 0.28), (0.32, 0.42)]);
        }
        Icon::Repeat | Icon::RepeatOne => {
            let r = Rect::from_center_size(c, vec2(0.86 * s, 0.56 * s));
            p.rect_stroke(r, (0.2 * s) as u8, st, StrokeKind::Middle);
            fill(&[(0.0, -0.42), (0.2, -0.28), (0.0, -0.14)]);
            if matches!(icon, Icon::RepeatOne) {
                p.circle_filled(c + vec2(0.0, 0.02 * s), 0.15 * s, col);
            }
        }
        Icon::Volume(v) => {
            fill(&[(-0.48, -0.16), (-0.24, -0.16), (0.02, -0.4), (0.02, 0.4), (-0.24, 0.16), (-0.48, 0.16)]);
            let arc = |rad: f32| {
                let v: Vec<(f32, f32)> =
                    (0..=10).map(|i| -0.8 + 1.6 * i as f32 / 10.0).map(|a: f32| (0.04 + rad * a.cos(), rad * a.sin())).collect();
                line(&v);
            };
            if v <= 0.001 {
                line(&[(0.2, -0.18), (0.52, 0.18)]);
                line(&[(0.2, 0.18), (0.52, -0.18)]);
            } else {
                arc(0.24);
                if v > 0.45 {
                    arc(0.44);
                }
            }
        }
        Icon::Search => {
            p.circle_stroke(c + vec2(-0.08 * s, -0.08 * s), 0.3 * s, st);
            line(&[(0.15, 0.15), (0.42, 0.42)]);
        }
        Icon::Minimize => line(&[(-0.35, 0.0), (0.35, 0.0)]),
        Icon::Maximize => {
            p.rect_stroke(Rect::from_center_size(c, vec2(0.62 * s, 0.62 * s)), 2, st, StrokeKind::Middle);
        }
        Icon::Close => {
            line(&[(-0.32, -0.32), (0.32, 0.32)]);
            line(&[(-0.32, 0.32), (0.32, -0.32)]);
        }
        Icon::Heart(_) => {
            // always drawn solid (a thin outline looked broken at this size);
            // liked vs not is shown by colour. Star-shaped around its centre, so a fan fills it
            let v: Vec<Pos2> = (0..48)
                .map(|i| i as f32 / 48.0 * std::f32::consts::TAU)
                .map(|t| {
                    let x = 16.0 * t.sin().powi(3);
                    let y = 13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
                    c + vec2(x, -y - 2.0) * (s * 0.034)
                })
                .collect();
            let mut m = Mesh::default();
            m.colored_vertex(c, col);
            for p in &v {
                m.colored_vertex(*p, col);
            }
            for i in 0..v.len() as u32 {
                m.add_triangle(0, 1 + i, 1 + (i + 1) % v.len() as u32);
            }
            p.add(Shape::mesh(m));
        }
        Icon::Plus => {
            line(&[(-0.36, 0.0), (0.36, 0.0)]);
            line(&[(0.0, -0.36), (0.0, 0.36)]);
        }
    }
}

/// Clickable round icon button with a hover disc.
pub fn icon_button(ui: &mut Ui, c: Pos2, size: f32, ic: Icon, col: Color32, id: &str) -> Response {
    let rect = Rect::from_center_size(c, Vec2::splat(size));
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    if h > 0.0 {
        ui.painter().circle_filled(c, size * 0.5, white((18.0 * h) as u8));
    }
    let col = lerp_color(col, Color32::WHITE, h * 0.6);
    icon(ui.painter(), c, size * 0.42, ic, col);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// Three bouncing bars for the playing row.
pub fn eq_bars(p: &Painter, c: Pos2, t: f64, col: Color32, live: bool) {
    for i in 0..3 {
        let ph = i as f64 * 1.7;
        let h = if live { 0.35 + 0.65 * (((t * (5.0 + i as f64 * 1.3) + ph).sin() * 0.5 + 0.5) as f32) } else { 0.3 };
        let x = c.x + (i as f32 - 1.0) * 4.5;
        let r = Rect::from_min_max(pos2(x - 1.5, c.y + 7.0 - 14.0 * h), pos2(x + 1.5, c.y + 7.0));
        p.rect_filled(r, 1, col);
    }
}

pub fn spinner(p: &Painter, c: Pos2, r: f32, t: f64, col: Color32) {
    let a0 = (t * 5.0) as f32;
    let v: Vec<Pos2> = (0..=16).map(|i| a0 + i as f32 / 16.0 * 4.4).map(|a| c + vec2(a.cos(), a.sin()) * r).collect();
    p.add(Shape::Path(PathShape::line(v, PathStroke::new(1.8_f32, col))));
}
