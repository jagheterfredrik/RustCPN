//! Drawing shared by the desktop panel and the phone layout: the route,
//! its ends and saved places on the chart, the house / star / compass
//! symbols, and egui's look.

use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke, Vec2};

use crate::orient::{Mode, Ring};
use crate::route::{self, DepthGrid};
use crate::state::{RouteState, Tools, View};

pub(crate) const ROUTE: Color32 = Color32::from_rgb(200, 0, 160);
pub(crate) const A_COL: Color32 = Color32::from_rgb(20, 150, 60);
pub(crate) const B_COL: Color32 = Color32::from_rgb(210, 40, 40);
pub(crate) const BM_COL: Color32 = Color32::from_rgb(240, 170, 0);
pub(crate) const HL_COL: Color32 = Color32::from_rgb(0, 120, 255);
pub(crate) const WARN_COL: Color32 = Color32::from_rgb(220, 120, 0);

impl Tools {
    pub(crate) fn paint_grid(&self, painter: &egui::Painter, v: &View) {
        let cs = DepthGrid::cell_size();
        let px = (cs * v.cam.scale) as f32;
        if px < 2.0 {
            return;
        }
        let need = route::depth_code(self.min_depth).max(1);
        let r = v.cam.view_rect(v.vp, 0.0);
        let (c0, c1) = (DepthGrid::to_cell([r[0], r[1]]), DepthGrid::to_cell([r[2], r[3]]));
        let blocked = Color32::from_rgba_unmultiplied(255, 0, 0, 70);
        let way = Color32::from_rgba_unmultiplied(0, 160, 0, 60);
        let lock = Color32::from_rgba_unmultiplied(0, 90, 255, 90);
        let narrow = Color32::from_rgba_unmultiplied(255, 200, 0, 110);
        for y in c0.1..=c1.1 {
            for x in c0.0..=c1.0 {
                let c = self.grid.at(x, y);
                let col = if self.grid.is_lock(x, y) {
                    lock
                } else if c & route::DEPTH < need && self.grid.candidate(x, y) {
                    narrow
                } else if c & route::DEPTH < need {
                    blocked
                } else if c & route::WATERWAY != 0 {
                    way
                } else {
                    continue;
                };
                let p = v.project([x as f64 * cs, y as f64 * cs]);
                if v.cam.rot == 0.0 {
                    painter.rect_filled(egui::Rect::from_min_size(p, Vec2::splat(px)), 0.0, col);
                } else {
                    let q = |dx: f64, dy: f64| v.project([(x as f64 + dx) * cs, (y as f64 + dy) * cs]);
                    painter.add(egui::Shape::convex_polygon(vec![p, q(1.0, 0.0), q(1.0, 1.0), q(0.0, 1.0)], col, Stroke::NONE));
                }
            }
        }
    }

    pub(crate) fn paint_overlay(&self, ctx: &egui::Context, v: &View) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        // The point "What's here?" describes.
        if let Some((w, _, _)) = &self.panel.what {
            let c = v.project(*w);
            painter.circle_stroke(c, 9.0, Stroke::new(4.0_f32, Color32::from_white_alpha(200)));
            painter.circle_stroke(c, 9.0, Stroke::new(2.0_f32, HL_COL));
        }
        let halo = if *v.night { Color32::from_black_alpha(200) } else { Color32::from_white_alpha(220) };
        let text_col = if *v.night { Color32::from_gray(220) } else { Color32::from_gray(20) };
        let font = FontId::proportional(12.0);
        let label = |p: Pos2, s: &str, col: Color32| {
            let off = p + Vec2::new(9.0, 0.0);
            for d in [Vec2::new(-1.0, 0.0), Vec2::new(1.0, 0.0), Vec2::new(0.0, -1.0), Vec2::new(0.0, 1.0)] {
                painter.text(off + d, Align2::LEFT_CENTER, s, font.clone(), halo);
            }
            painter.text(off, Align2::LEFT_CENTER, s, font.clone(), col);
        };

        if self.debug_grid {
            self.paint_grid(&painter, v);
        }

        // The other route on offer, thin, under the route itself.
        if let RouteState::Done { alt: Some(alt), .. } = &self.route {
            let pts: Vec<Pos2> = alt.world.iter().map(|&p| v.project(p)).collect();
            if pts.len() >= 2 {
                painter.add(egui::Shape::line(pts.clone(), Stroke::new(4.0_f32, halo)));
                painter.add(egui::Shape::line(pts, Stroke::new(1.5_f32, self.route_col.gamma_multiply(0.75))));
            }
        }
        // Route line.
        if let RouteState::Done { plan, world, .. } = &self.route {
            let pts: Vec<Pos2> = world.iter().map(|&p| v.project(p)).collect();
            if pts.len() >= 2 {
                // Connector legs from A / B to the graph are dashed.
                let sa = plan.connect_m.0 > 1.0 && pts.len() > 2;
                let sb = plan.connect_m.1 > 1.0 && pts.len() > 2;
                let dash = |a: Pos2, b: Pos2| {
                    painter.extend(egui::Shape::dashed_line(&[a, b], Stroke::new(2.0_f32, self.route_col), 6.0, 5.0));
                };
                if sa {
                    dash(pts[0], pts[1]);
                }
                if sb {
                    dash(pts[pts.len() - 2], pts[pts.len() - 1]);
                }
                let main = pts[sa as usize..pts.len() - sb as usize].to_vec();
                painter.add(egui::Shape::line(main.clone(), Stroke::new(6.0_f32, halo)));
                painter.add(egui::Shape::line(main, Stroke::new(3.0_f32, self.route_col)));
                // Locks and bridges on the way.
                for c in &plan.locks {
                    let p = v.project(self.proj.to_world(c.lon, c.lat));
                    let col = if c.wait_s > 0.0 { WARN_COL } else { self.route_col };
                    painter.rect(
                        egui::Rect::from_center_size(p, Vec2::splat(9.0)),
                        2.0,
                        halo,
                        Stroke::new(2.0_f32, col),
                        egui::StrokeKind::Middle,
                    );
                }
            }
        } else if let (Some(a), Some(b)) = (&self.a, &self.b) {
            // Busy or failed: dashed straight line for reference.
            let (pa, pb) = (v.project(a.world), v.project(b.world));
            painter.extend(egui::Shape::dashed_line(&[pa, pb], Stroke::new(2.0_f32, self.route_col.gamma_multiply(0.7)), 8.0, 6.0));
        }

        // Saved positions.
        for bm in &self.bookmarks {
            let p = v.project(crate::lonlat_to_world(v.scene, bm.lon, bm.lat));
            if !ctx.screen_rect().expand(50.0).contains(p) {
                continue;
            }
            if bm.home {
                house(&painter, p, 8.0, BM_COL, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
            } else {
                star(&painter, p, 7.0, BM_COL, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
            }
            label(p, &bm.name, text_col);
        }

        // Search pick.
        if let Some(h) = &self.panel.highlight {
            let p = v.project(h.world);
            painter.circle_stroke(p, 11.0, Stroke::new(4.0_f32, halo));
            painter.circle_stroke(p, 11.0, Stroke::new(2.5_f32, HL_COL));
            label(p + Vec2::new(6.0, 0.0), &h.name, text_col);
        }

        // A and B.
        for (m, col, t) in [(&self.a, A_COL, "A"), (&self.b, B_COL, "B")] {
            if let Some(m) = m {
                let p = v.project(m.world);
                painter.circle(p, 9.0, col, Stroke::new(2.0_f32, Color32::WHITE));
                painter.text(p, Align2::CENTER_CENTER, t, FontId::proportional(11.0), Color32::WHITE);
            }
        }

        // Menu target.
        if let Some((_, w)) = self.panel.menu {
            let p = v.project(w);
            painter.circle_stroke(p, 5.0, Stroke::new(2.0_f32, text_col));
        }
    }
}

/// A house (the home port) of half-width `r` centred on `c`.
pub(crate) fn house(p: &egui::Painter, c: Pos2, r: f32, fill: Color32, stroke: Stroke) {
    use egui::pos2;
    let (w, top, eave, base) = (r * 0.75, c.y - r * 1.05, c.y - r * 0.1, c.y + r * 0.85);
    let pts = vec![
        pos2(c.x, top),
        pos2(c.x + r * 1.1, eave),
        pos2(c.x + w, eave),
        pos2(c.x + w, base),
        pos2(c.x - w, base),
        pos2(c.x - w, eave),
        pos2(c.x - r * 1.1, eave),
    ];
    p.add(egui::Shape::convex_polygon(vec![pts[0], pts[1], pts[6]], fill, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(pts[2..6].to_vec(), fill, Stroke::NONE));
    p.add(egui::Shape::closed_line(pts, stroke));
    // The door.
    let door = Rect::from_min_max(pos2(c.x - r * 0.22, c.y + r * 0.3), pos2(c.x + r * 0.22, base));
    p.rect_filled(door, 0.0, if stroke.width > 0.0 { stroke.color } else { Color32::from_black_alpha(140) });
}

pub(crate) fn star(p: &egui::Painter, c: Pos2, r: f32, fill: Color32, stroke: Stroke) {
    let pts: Vec<Pos2> = (0..10)
        .map(|i| {
            let a = std::f32::consts::PI * (i as f32 / 5.0) - std::f32::consts::FRAC_PI_2;
            let rr = if i % 2 == 0 { r } else { r * 0.45 };
            c + Vec2::new(a.cos(), a.sin()) * rr
        })
        .collect();
    // Concave: draw as a fan of triangles from the centre, then the outline.
    for i in 0..10 {
        p.add(egui::Shape::convex_polygon(vec![c, pts[i], pts[(i + 1) % 10]], fill, Stroke::NONE));
    }
    p.add(egui::Shape::closed_line(pts, stroke));
}

/// egui's light or dark look, with rounder corners and a little more room.
pub(crate) fn apply_theme(ctx: &egui::Context, night: bool) {
    let mut style = (*ctx.style()).clone();
    style.visuals = if night { egui::Visuals::dark() } else { egui::Visuals::light() };
    let vis = &mut style.visuals;
    vis.window_corner_radius = egui::CornerRadius::same(12);
    vis.menu_corner_radius = egui::CornerRadius::same(8);
    for w in [
        &mut vis.widgets.noninteractive,
        &mut vis.widgets.inactive,
        &mut vis.widgets.hovered,
        &mut vis.widgets.active,
        &mut vis.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::same(6);
    }
    if !night {
        vis.window_fill = Color32::WHITE;
        vis.panel_fill = Color32::WHITE;
        vis.extreme_bg_color = Color32::from_rgb(241, 244, 247);
        vis.faint_bg_color = Color32::from_rgb(246, 248, 250);
        vis.widgets.noninteractive.bg_stroke.color = Color32::from_rgb(214, 220, 227);
        vis.widgets.inactive.weak_bg_fill = Color32::from_rgb(232, 236, 241);
        vis.widgets.inactive.bg_fill = Color32::from_rgb(232, 236, 241);
        vis.hyperlink_color = Color32::from_rgb(11, 92, 173);
    }
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    use egui::TextStyle;
    style.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
    ctx.set_style(style);
}

/// A compass needle in a ring of radius `r` at `c`, its red end at north
/// on a chart turned to `rot` (°), and an N on the ring there (on a disc of
/// `bg`, the button's colour). The ring shows the mode (`orient::Ring`): a
/// thin outline in `outline` for north up, solid `lit` for course up
/// turning the chart, dashed `lit` for course up on hold.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compass(p: &egui::Painter, c: Pos2, r: f32, rot: f64, ink: Color32, outline: Color32, lit: Color32, ring: Ring, bg: Color32) {
    let a = (-rot).to_radians() as f32;
    let up = Vec2::new(a.sin(), -a.cos());
    let side = Vec2::new(-up.y, up.x);
    match ring {
        Ring::Outline => {
            p.circle_stroke(c, r, Stroke::new(1.5_f32, outline));
        }
        Ring::Solid => {
            p.circle_stroke(c, r, Stroke::new(2.5_f32, lit));
        }
        Ring::Dashed => {
            // Dashes turning with the needle, one hidden under the N.
            const N: usize = 12;
            let stroke = Stroke::new(2.0_f32, lit.gamma_multiply(0.85));
            let seg = std::f32::consts::TAU / N as f32;
            let start = up.y.atan2(up.x) - seg * 0.275;
            for k in 0..N {
                let a0 = start + k as f32 * seg;
                let pts = (0..=4).map(|j| a0 + j as f32 / 4.0 * seg * 0.55);
                p.add(egui::Shape::line(pts.map(|t| c + Vec2::new(t.cos(), t.sin()) * r).collect(), stroke));
            }
        }
    }
    let hub = if ring == Ring::Outline { outline } else { lit };
    let (n, s, w) = (r * 0.62, r * 0.62, r * 0.2);
    let red = Color32::from_rgb(222, 52, 52);
    p.add(egui::Shape::convex_polygon(vec![c + up * n, c + side * w, c - side * w], red, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(vec![c - up * s, c - side * w, c + side * w], ink, Stroke::NONE));
    p.circle_filled(c, 1.6, hub);
    // The N on the ring, going round with the needle but upright.
    p.circle_filled(c + up * r, 5.5, bg);
    p.text(c + up * r, Align2::CENTER_CENTER, "N", FontId::proportional(9.5), red);
}

/// What the compass button's label says for a mode just picked.
pub(crate) fn compass_label(m: Mode, leg: bool) -> &'static str {
    match (m, leg) {
        (Mode::North, _) => "North up",
        (Mode::Course, false) => "Course up",
        (Mode::Course, true) => "Leg up",
    }
}
