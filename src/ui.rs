//! The desktop tool panel drawn with egui on top of the chart: place search,
//! saved positions and the A→B route planner, Settings, the right-click menu,
//! "What's here?" and the chart key. The state it shows is in `state`.

use std::path::PathBuf;

use egui::{Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, Vec2};

use crate::debug::debug;
use crate::draw::{A_COL, B_COL, BM_COL, ROUTE, WARN_COL, apply_theme, compass, compass_label, house, star};
use crate::geo;
use crate::persist::{DEFAULTS, PANEL_MAX, PANEL_MIN};
use crate::render::MSAA_CHOICES;
use crate::state::{Marker, RouteState, Tools, View};
use crate::units::{self, M_PER_NM, fmt_duration, fmt_nm};

/// The desktop panel's widget state: search box, A/B fields, tabs, the
/// Settings card, the right-click menu, "What's here?" and the chart key.
/// Kept in `Tools` (as `panel`) but only this module and the overlay touch it.
pub(crate) struct Panel {
    pub(crate) query: String,
    pub(crate) results: Vec<usize>,
    pub(crate) results_for: String,
    pub(crate) coord_hit: Option<(f64, f64)>,
    pub(crate) sel: usize,
    pub(crate) focus_search: bool,
    /// Enter was pressed in the search box this frame.
    pub(crate) search_enter: bool,
    /// Last search result picked, marked on the chart.
    pub(crate) highlight: Option<Marker>,
    /// The panel is shown, and which tab.
    pub(crate) panel_open: bool,
    pub(crate) tab: Tab,
    /// A or B was set from Saved or search: show the Route tab once the
    /// route has been planned.
    pub(crate) show_route_when_done: bool,
    /// From / To fields: their text, the one being typed in, and its
    /// matches (place indices, or a position), for the text `ab_for`.
    pub(crate) ab_text: [String; 2],
    pub(crate) ab_edit: Option<usize>,
    pub(crate) ab_for: String,
    pub(crate) ab_results: Vec<usize>,
    pub(crate) ab_coord: Option<(f64, f64)>,
    pub(crate) ab_sel: usize,
    /// The saved place being renamed.
    pub(crate) renaming: Option<usize>,
    /// Where the panel's right edge was last drawn (for the status bar
    /// beside it).
    pub(crate) panel_right: f32,
    /// Settings is open, and which of its tabs.
    pub(crate) settings_open: bool,
    pub(crate) settings_tab: SetTab,
    /// Right-click menu: screen position and world point.
    pub(crate) menu: Option<(Pos2, [f64; 2])>,
    /// "What's here?": the point, where the window opens, and the objects.
    pub(crate) what: Option<([f64; 2], Pos2, Vec<crate::identify::Info>)>,
    /// The chart key window, and what it last listed for which view rect.
    pub(crate) key_open: bool,
    pub(crate) key: Option<([f64; 4], f64, Option<Vec<crate::identify::KeyEntry>>)>,
    /// Night colours as last applied to egui.
    pub(crate) night: Option<bool>,
}

impl Panel {
    pub(crate) fn new() -> Panel {
        Panel {
            query: String::new(),
            results: Vec::new(),
            results_for: String::new(),
            coord_hit: None,
            sel: 0,
            focus_search: false,
            search_enter: false,
            highlight: None,
            panel_open: true,
            tab: Tab::Route,
            show_route_when_done: false,
            ab_text: [String::new(), String::new()],
            ab_edit: None,
            ab_for: String::new(),
            ab_results: Vec::new(),
            ab_coord: None,
            ab_sel: 0,
            renaming: None,
            panel_right: EDGE + DEFAULTS.panel_w,
            settings_open: false,
            settings_tab: SetTab::Routing,
            menu: None,
            what: None,
            key_open: debug().key,
            key: None,
            night: None,
        }
    }

    /// Another chart: its search results and the menu point are stale.
    pub(crate) fn chart_changed(&mut self) {
        self.results.clear();
        self.results_for = String::new();
        self.menu = None;
    }

    /// A route came in: show it if A or B was just picked from Saved or search.
    pub(crate) fn route_done(&mut self) {
        if std::mem::take(&mut self.show_route_when_done) {
            self.tab = Tab::Route;
            self.query.clear();
        }
    }
}

impl Tools {
    pub fn set_query(&mut self, q: &str) {
        self.panel.query = q.to_string();
    }

    pub fn open_menu(&mut self, screen: [f64; 2], world: [f64; 2]) {
        self.panel.menu = Some((Pos2::new(screen[0] as f32, screen[1] as f32), world));
    }

    pub fn close_menu(&mut self) {
        self.panel.menu = None;
    }

    /// Builds the UI for one frame. Returns true if the camera moved.
    pub fn show(&mut self, ctx: &egui::Context, v: &mut View) -> bool {
        self.poll_route();
        if self.panel.night != Some(*v.night) {
            apply_theme(ctx, *v.night);
            self.panel.night = Some(*v.night);
        }
        let before = (v.cam.center, v.cam.scale);

        // "/" or Cmd/Ctrl+F focuses the search box (and shows the panel).
        if !ctx.wants_keyboard_input() && ctx.input(|i| i.key_pressed(Key::Slash) || (i.modifiers.command && i.key_pressed(Key::F))) {
            self.panel.focus_search = true;
            self.panel.panel_open = true;
        }

        self.paint_overlay(ctx, v);
        if self.panel.panel_open {
            self.panel(ctx, v);
        } else {
            egui::Area::new(egui::Id::new("panel_show")).fixed_pos(Pos2::new(EDGE, EDGE)).show(ctx, |ui| {
                if float_button(ui, "Show panel (/ to search)", false, icon_panel).clicked() {
                    self.panel.panel_open = true;
                }
            });
        }
        self.toolbar(ctx, v);
        self.map_controls(ctx, v);

        if self.panel.settings_open {
            self.settings_card(ctx);
        }

        self.menu_ui(ctx, v);
        // RUSTCPN_DEBUG_WHATS_HERE=LON,LAT opens "What's here?" there (screenshots).
        static DEBUG_WHAT: std::sync::Once = std::sync::Once::new();
        DEBUG_WHAT.call_once(|| {
            if let Some([lon, lat]) = debug().whats_here {
                let w = v.world(lat, lon);
                let p = v.project(w);
                self.identify(v, w, p);
            }
        });
        self.what_ui(ctx, v);
        self.key_ui(ctx, v);
        self.save_settings(ctx, *v.night);
        before != (v.cam.center, v.cam.scale)
    }

    /// Picks the panel's tab by name (`route`, `saved`, `chart`); false if unknown.
    /// Sets the route's A or B (`which`) to `m` from Saved or search, or
    /// clears it if it is already there. The Route tab is shown once the
    /// route has been planned, so you can pick the other end first.
    fn toggle_end(&mut self, which: char, m: Marker) {
        let slot = if which == 'A' { &mut self.a } else { &mut self.b };
        if is_at(slot, m.world) {
            *slot = None;
        } else {
            *slot = Some(m);
            self.panel.show_route_when_done = true;
        }
        self.request_route();
    }

    /// Panel width, and Settings opened at a tab (`chart`, `routing`,
    /// `display`) (headless runs). False if the tab is unknown.
    pub fn set_panel(&mut self, width: Option<f32>, settings: Option<&str>) -> bool {
        if let Some(w) = width {
            self.panel_w = w.clamp(PANEL_MIN, PANEL_MAX);
        }
        let Some(t) = settings else { return true };
        self.panel.settings_tab = match t {
            "chart" => SetTab::Chart,
            "routing" => SetTab::Routing,
            "display" => SetTab::Display,
            _ => return false,
        };
        self.panel.settings_open = true;
        true
    }

    pub fn set_tab(&mut self, name: &str) -> bool {
        self.panel.tab = match name {
            "route" => Tab::Route,
            "saved" => Tab::Saved,
            _ => return false,
        };
        true
    }

    /// The panel down the left side: search, tabs, and the tab's content,
    /// which scrolls inside a panel that always fits the window.
    fn panel(&mut self, ctx: &egui::Context, v: &mut View) {
        let screen = ctx.screen_rect();
        let h = (screen.height() - 2.0 * EDGE).max(240.0);
        // Never wider than leaves some chart beside it.
        let max_w = PANEL_MAX.min(screen.width() - 120.0).max(PANEL_MIN);
        self.panel_w = self.panel_w.clamp(PANEL_MIN, max_w);
        egui::Area::new(egui::Id::new("panel")).fixed_pos(Pos2::new(EDGE, EDGE)).show(ctx, |ui| {
            let frame = egui::Frame::window(ui.style()).corner_radius(12).inner_margin(12).show(ui, |ui| {
                // Frame: 12 px margin and 1 px stroke on each side.
                // Height: as tall as the content, at most the window. An Area
                // offers its content only last frame's size, so widen that to
                // the window or the panel could never grow.
                ui.set_width(self.panel_w - 26.0);
                ui.set_max_height(h - 26.0);
                let top = ui.cursor().top();
                ui.horizontal(|ui| {
                    self.search_box(ui, v);
                    if icon_button(ui, Vec2::splat(36.0), "Hide panel", false, icon_chevron_left).clicked() {
                        self.panel.panel_open = false;
                    }
                });
                ui.add_space(4.0);
                let labels = ["Route", "Saved"];
                let tabs = [Tab::Route, Tab::Saved];
                let searching = !self.panel.query.trim().is_empty();
                let sel = (!searching).then(|| tabs.iter().position(|t| *t == self.panel.tab).unwrap_or(0));
                if let Some(i) = segmented(ui, "tabs", &labels, &["", ""], sel, true) {
                    self.panel.tab = tabs[i];
                    self.panel.show_route_when_done = false;
                    self.panel.query.clear();
                }
                ui.add_space(6.0);
                let rest = (h - 26.0 - (ui.cursor().top() - top)).max(60.0);
                egui::ScrollArea::vertical().id_salt("panel_scroll").max_height(rest).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    if searching {
                        self.results_ui(ui, v);
                    } else {
                        match self.panel.tab {
                            Tab::Route => self.route_ui(ui, v),
                            Tab::Saved => self.saved_ui(ui, v),
                        }
                    }
                });
            });

            // Drag the right edge to resize; double-click it for the default width.
            let r = frame.response.rect;
            self.panel.panel_right = r.right();
            let edge = Rect::from_x_y_ranges(r.right() - 7.0..=r.right(), r.top() + 12.0..=r.bottom() - 12.0);
            let grip = ui.interact(edge, egui::Id::new("panel_resize"), egui::Sense::click_and_drag());
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                let x = r.right() - 3.5;
                let y = r.center().y;
                let col = pal(ui).border;
                ui.painter().line_segment([Pos2::new(x, y - 20.0), Pos2::new(x, y + 20.0)], Stroke::new(3.0_f32, col));
            }
            if grip.dragged() {
                self.panel_w = (self.panel_w + grip.drag_delta().x).clamp(PANEL_MIN, max_w);
            }
            if grip.double_clicked() {
                self.panel_w = DEFAULTS.panel_w;
            }
        });
    }

    fn search_box(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let id = egui::Id::new("search");
        let p = pal(ui);
        let w = ui.available_width() - 36.0 - ui.spacing().item_spacing.x;
        let resp = field_frame(ui)
            .show(ui, |ui| {
                ui.set_width(w - 22.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                    icon_search(ui.painter(), r, p.weak);
                    let has = !self.panel.query.is_empty();
                    let edit = egui::TextEdit::singleline(&mut self.panel.query)
                        .id(id)
                        .frame(false)
                        .margin(egui::Margin::ZERO)
                        .hint_text("Search places or a position")
                        .desired_width(ui.available_width() - 26.0);
                    let resp = ui.add(edit);
                    if has {
                        if icon_button(ui, Vec2::splat(18.0), "Clear search", false, icon_close).clicked() {
                            self.panel.query.clear();
                        }
                    } else {
                        key_hint(ui, "/");
                    }
                    resp
                })
                .inner
            })
            .inner;
        if std::mem::take(&mut self.panel.focus_search) {
            resp.request_focus();
        }
        if self.panel.query != self.panel.results_for {
            self.panel.results_for = self.panel.query.clone();
            self.panel.coord_hit = geo::parse_pos(&self.panel.query);
            let near = [v.cam.center[0] as f32, v.cam.center[1] as f32];
            self.panel.results = if self.panel.coord_hit.is_some() { Vec::new() } else { self.index.search(&self.panel.query, near, 30) };
            self.panel.sel = 0;
        }
        let n = self.panel.results.len() + self.panel.coord_hit.is_some() as usize;
        if resp.has_focus() && n > 0 {
            ui.input(|i| {
                if i.key_pressed(Key::ArrowDown) {
                    self.panel.sel = (self.panel.sel + 1).min(n - 1);
                }
                if i.key_pressed(Key::ArrowUp) {
                    self.panel.sel = self.panel.sel.saturating_sub(1);
                }
            });
        }
        let focused = resp.has_focus() || resp.lost_focus();
        self.panel.search_enter = focused && ui.input(|i| i.key_pressed(Key::Enter));
    }

    /// Search results, shown in place of the tab while the search box has text.
    fn results_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let n = self.panel.results.len() + self.panel.coord_hit.is_some() as usize;
        if n == 0 {
            ui.weak("No matches");
            return;
        }
        let enter = std::mem::take(&mut self.panel.search_enter);
        let mut pick: Option<(Marker, f64)> = None;
        let mut action: Option<(Marker, char)> = None;
        ui.spacing_mut().item_spacing.y = 2.0;
        let mut row = 0usize;
        if let Some((lat, lon)) = self.panel.coord_hit {
            let m = Marker { name: geo::fmt_pos(lat, lon), world: v.world(lat, lon) };
            let ends = (is_at(&self.a, m.world), is_at(&self.b, m.world));
            let r = result_row(ui, &m.name, "Position", self.panel.sel == row, &mut action, &m, ends);
            if r.clicked() || (enter && self.panel.sel == row) {
                pick = Some((m.clone(), 14.0));
            }
            row += 1;
        }
        let here = v.latlon(v.cam.center);
        for &i in &self.panel.results {
            let p = &self.index.places[i];
            let w = [p.pos[0] as f64, p.pos[1] as f64];
            let d = geo::distance_nm(here, v.latlon(w));
            let sub = format!("{} · {}", p.kind, fmt_nm(d));
            let m = Marker { name: p.name.clone(), world: w };
            let ends = (is_at(&self.a, w), is_at(&self.b, w));
            let r = result_row(ui, &p.name, &sub, self.panel.sel == row, &mut action, &m, ends);
            if r.clicked() || (enter && self.panel.sel == row) {
                let z = if p.kind == "Sea area" || p.kind == "Place" { 13.0 } else { 14.5 };
                pick = Some((m, z));
            }
            row += 1;
        }
        if let Some((m, z)) = pick {
            v.fly_to(m.world, z);
            self.panel.highlight = Some(m);
            ui.memory_mut(|mem| mem.surrender_focus(egui::Id::new("search")));
        }
        if let Some((m, what)) = action {
            match what {
                'A' | 'B' => self.toggle_end(what, m),
                _ => {
                    let w = m.world;
                    self.add_bookmark(v, Some(m.name), w);
                    self.panel.renaming = None;
                }
            }
        }
    }

    fn saved_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let p = pal(ui);
        let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), egui::Sense::click());
        let painter = ui.painter();
        if resp.hovered() {
            painter.rect_filled(r, 8.0, p.track.gamma_multiply(0.5));
        }
        let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
        painter.extend(egui::Shape::dashed_line(&pts, Stroke::new(1.0_f32, p.border), 5.0, 4.0));
        painter.text(r.center(), Align2::CENTER_CENTER, "+  Save view centre", FontId::proportional(13.5), p.accent);
        if resp.on_hover_text("Save the point in the middle of the chart").clicked() {
            let c = v.cam.center;
            self.add_bookmark(v, None, c);
        }
        if self.bookmarks.is_empty() {
            ui.weak("No saved positions yet.");
        }

        let mut remove = None;
        let mut changed = false;
        let mut set: Option<(Marker, char)> = None;
        let mut copy = None;
        let mut home = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, bm) in self.bookmarks.iter_mut().enumerate() {
            let w = crate::lonlat_to_world(v.scene, bm.lon, bm.lat);
            ui.horizontal(|ui| {
                ui.set_min_height(48.0);
                let (sr, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                if bm.home {
                    house(ui.painter(), sr.center(), 7.5, BM_COL, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
                } else {
                    star(ui.painter(), sr.center(), 7.5, BM_COL, Stroke::new(1.0_f32, Color32::from_black_alpha(160)));
                }
                let text_w = ui.available_width() - 3.0 * 28.0 - 3.0 * ui.spacing().item_spacing.x;
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    if self.panel.renaming == Some(i) {
                        let r = ui.add(egui::TextEdit::singleline(&mut bm.name).desired_width(text_w));
                        if !r.has_focus() && !r.lost_focus() && !r.changed() {
                            r.request_focus();
                        }
                        if r.lost_focus() {
                            self.panel.renaming = None;
                            changed = true;
                        }
                    } else {
                        let r = ui
                            .add(egui::Label::new(RichText::new(&bm.name).strong()).sense(egui::Sense::click()).truncate())
                            .on_hover_text("Click to go there, double-click to rename");
                        if r.double_clicked() {
                            self.panel.renaming = Some(i);
                        } else if r.clicked() {
                            v.fly_to(w, 13.0);
                        }
                    }
                    ui.label(RichText::new(geo::fmt_pos(bm.lat, bm.lon)).small().color(p.weak));
                });
                let m = Marker { name: bm.name.clone(), world: w };
                if pill(ui, "A", A_COL, "Route from here", is_at(&self.a, w)).clicked() {
                    set = Some((m.clone(), 'A'));
                }
                if pill(ui, "B", B_COL, "Route to here", is_at(&self.b, w)).clicked() {
                    set = Some((m, 'B'));
                }
                let more = icon_button(ui, Vec2::splat(28.0), "More", false, icon_dots);
                let pid = ui.id().with(("bm_menu", i));
                if more.clicked() {
                    ui.memory_mut(|mem| mem.toggle_popup(pid));
                }
                egui::popup_below_widget(ui, pid, &more, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                    ui.set_min_width(140.0);
                    if ui.button("Rename").clicked() {
                        self.panel.renaming = Some(i);
                    }
                    if ui.button("Copy position").clicked() {
                        copy = Some(geo::fmt_pos(bm.lat, bm.lon));
                    }
                    if ui.button(if bm.home { "Remove home port" } else { "Set as home port" }).clicked() {
                        home = Some((!bm.home).then_some(i));
                    }
                    if ui.button(RichText::new("Delete").color(B_COL)).clicked() {
                        remove = Some(i);
                    }
                });
            });
            let y = ui.cursor().top();
            let x = ui.min_rect().x_range();
            ui.painter().hline(x, y, Stroke::new(1.0_f32, p.border.gamma_multiply(0.5)));
        }
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.add_space(8.0);
        ui.label(RichText::new("Right-click the chart to save any point. Double-click a name to rename it.").small().color(p.weak));
        if let Some(t) = copy {
            ui.ctx().copy_text(t);
        }
        if let Some(i) = remove {
            self.bookmarks.remove(i);
            self.panel.renaming = None;
            changed = true;
        }
        if let Some(h) = home {
            self.set_home(h);
        }
        if changed {
            self.save_bookmarks();
        }
        if let Some((m, w)) = set {
            self.toggle_end(w, m);
        }
    }

    /// Settings › Chart: the chart and style in use, the folders they come
    /// from, and the debug grid.
    fn chart_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.loading();
        section(ui, "Chart");
        let shown = self.chart_loading.unwrap_or(self.chart_sel);
        if let Some(i) = combo(ui, "chart_pick", &self.charts, shown, busy, self.chart_loading.is_some(), "C: next chart") {
            self.chart_request = Some(i);
        }
        ui.add_space(4.0);
        section(ui, "Style");
        let shown = self.style_loading.unwrap_or(self.style_sel);
        let tip = "How the chart is drawn. Mapbox GL styles need their sprite sheets; S-101 uses the IHO catalogue.";
        if let Some(i) = combo(ui, "style_pick", &self.styles, shown, busy, self.style_loading.is_some(), tip) {
            self.style_request = Some(i);
        }
        if let Some(e) = &self.chart_error {
            warning(ui, e, ui.visuals().dark_mode);
        }
        ui.label(RichText::new("C cycles charts.").small().color(pal(ui).weak));

        ui.add_space(6.0);
        section(ui, "Folders");
        card(ui, |ui| {
            let tip = "Folder with .mbtiles files or tile folders. Automatic: data/ next to the program.";
            self.folders_changed |= folder_row(ui, "Charts", tip, &mut self.charts_dir, busy);
            let tip = "Folder with Mapbox GL style .json files; their sprites go in symbols/sprites beside it. Automatic: style/ next to the charts or the program.";
            self.folders_changed |= folder_row(ui, "Styles", tip, &mut self.styles_dir, busy);
        });
        if let Some(n) = &self.folder_note {
            warning(ui, n, ui.visuals().dark_mode);
        }

        ui.add_space(6.0);
        section(ui, "Debug");
        ui.checkbox(&mut self.debug_grid, "Show routing grid").on_hover_text(
            "Shades the planner's depth grid: red too shallow, green waterway,\nblue lock chamber, amber blocked cell with charted water inside.",
        );
    }

    fn route_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let mut replan = false;
        let p = pal(ui);

        // From / To, with the swap button beside both.
        ui.horizontal(|ui| {
            let field_w = ui.available_width() - 32.0 - ui.spacing().item_spacing.x;
            ui.vertical(|ui| {
                ui.set_width(field_w);
                ui.spacing_mut().item_spacing.y = 6.0;
                for i in 0..2 {
                    self.ab_field(ui, v, i, &mut replan);
                }
            });
            let (r, resp) = ui.allocate_exact_size(Vec2::new(32.0, 76.0), egui::Sense::click());
            let enabled = self.a.is_some() || self.b.is_some();
            let fill = if resp.hovered() && enabled { p.track } else { Color32::TRANSPARENT };
            ui.painter().rect(r, 8.0, fill, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
            icon_swap(ui.painter(), Rect::from_center_size(r.center(), Vec2::splat(16.0)), if enabled { p.text } else { p.weak });
            if resp.on_hover_text("Swap start and destination").clicked() && enabled {
                std::mem::swap(&mut self.a, &mut self.b);
                replan = true;
            }
        });

        // Presets, then the two settings everyone needs.
        section(ui, "Prefer");
        let tips = [
            "Shortest path through water deep enough: no shore margin, no fairway or depth preference.",
            "Keeps off shallow banks and away from shore, prefers fairways a little (the defaults).",
            "Sticks to charted fairways and recommended tracks where it can.",
        ];
        let names: Vec<&str> = PRESETS.iter().map(|p| p.name).collect();
        if let Some(i) = segmented(ui, "presets", &names, &tips, self.preset(), false) {
            let pr = &PRESETS[i];
            self.pref_depth = pr.pref_depth;
            self.shore_m = pr.shore_m;
            self.fairway_pct = pr.fairway_pct;
            if pr.fairway_pct > 0.0 {
                self.use_areas = true;
                self.use_tracks = true;
            }
            replan = true;
        }
        // Min depth, speed and the finer routing options are in Settings.
        if replan {
            self.request_route();
        }
        ui.add_space(4.0);
        self.route_result_ui(ui, v);
    }

    /// One of the From / To fields: shows the marker's name, and searches
    /// places (or reads a position) as you type.
    fn ab_field(&mut self, ui: &mut egui::Ui, v: &mut View, i: usize, replan: &mut bool) {
        let (letter, col) = if i == 0 { ("A", A_COL) } else { ("B", B_COL) };
        let id = egui::Id::new(("ab_field", i));
        let p = pal(ui);
        if !ui.memory(|m| m.has_focus(id)) && self.panel.ab_edit != Some(i) {
            let slot = if i == 0 { &self.a } else { &self.b };
            self.panel.ab_text[i] = slot.as_ref().map(|m| m.name.clone()).unwrap_or_default();
        }
        let set = if i == 0 { self.a.is_some() } else { self.b.is_some() };
        let mut clear = false;
        let resp = field_frame(ui)
            .inner_margin(egui::Margin::symmetric(8, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    dot(ui, letter, col);
                    let hint = if i == 0 { "Start: a place, or right-click the chart" } else { "Destination" };
                    let edit = egui::TextEdit::singleline(&mut self.panel.ab_text[i])
                        .id(id)
                        .frame(false)
                        .margin(egui::Margin::ZERO)
                        .hint_text(hint)
                        .desired_width(ui.available_width() - if set { 24.0 } else { 0.0 });
                    let r = ui.add(edit);
                    if set {
                        let tip = if i == 0 { "Clear start" } else { "Clear destination" };
                        clear = icon_button(ui, Vec2::splat(18.0), tip, false, icon_close).clicked();
                    }
                    r
                })
                .inner
            })
            .inner;
        if let Some(m) = (if i == 0 { &self.a } else { &self.b }).as_ref().filter(|_| !resp.has_focus()) {
            resp.clone().on_hover_text(v.pos_text(m.world));
        }
        if clear {
            *(if i == 0 { &mut self.a } else { &mut self.b }) = None;
            self.panel.ab_text[i].clear();
            *replan = true;
            return;
        }

        // Typing: look up places for the dropdown.
        if resp.has_focus() {
            self.panel.ab_edit = Some(i);
            if self.panel.ab_for != self.panel.ab_text[i] {
                self.panel.ab_for = self.panel.ab_text[i].clone();
                self.panel.ab_coord = geo::parse_pos(&self.panel.ab_for);
                let near = [v.cam.center[0] as f32, v.cam.center[1] as f32];
                self.panel.ab_results =
                    if self.panel.ab_coord.is_some() { Vec::new() } else { self.index.search(&self.panel.ab_for, near, 8) };
                self.panel.ab_sel = 0;
            }
        }
        if self.panel.ab_edit != Some(i) {
            return;
        }
        let typed = {
            let slot = if i == 0 { &self.a } else { &self.b };
            let t = self.panel.ab_text[i].trim();
            !t.is_empty() && slot.as_ref().is_none_or(|m| m.name != t)
        };
        let n = self.panel.ab_results.len() + self.panel.ab_coord.is_some() as usize;
        if resp.has_focus() && n > 0 {
            ui.input(|inp| {
                if inp.key_pressed(Key::ArrowDown) {
                    self.panel.ab_sel = (self.panel.ab_sel + 1).min(n - 1);
                }
                if inp.key_pressed(Key::ArrowUp) {
                    self.panel.ab_sel = self.panel.ab_sel.saturating_sub(1);
                }
            });
        }
        let enter = resp.lost_focus() && ui.input(|inp| inp.key_pressed(Key::Enter));
        let mut pick: Option<Marker> = None;
        if typed && n > 0 {
            egui::Frame::default().fill(p.thumb).stroke(Stroke::new(1.0_f32, p.border)).corner_radius(8).inner_margin(4).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut row = 0;
                let mut cands: Vec<(Marker, String)> = Vec::new();
                if let Some((lat, lon)) = self.panel.ab_coord {
                    cands.push((Marker { name: geo::fmt_pos(lat, lon), world: v.world(lat, lon) }, "Position".into()));
                }
                for &k in &self.panel.ab_results {
                    let pl = &self.index.places[k];
                    cands.push((Marker { name: pl.name.clone(), world: [pl.pos[0] as f64, pl.pos[1] as f64] }, pl.kind.to_string()));
                }
                for (m, kind) in cands {
                    let on = row == self.panel.ab_sel;
                    let (r, rr) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), egui::Sense::click());
                    if on || rr.hovered() {
                        ui.painter().rect_filled(r, 6.0, if on { ui.visuals().selection.bg_fill } else { p.track });
                    }
                    let tc = if on { ui.visuals().selection.stroke.color } else { p.strong };
                    let clip = ui.painter().with_clip_rect(r.shrink(2.0));
                    clip.text(r.left_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, &m.name, FontId::proportional(13.0), tc);
                    clip.text(r.right_center() - Vec2::new(8.0, 0.0), Align2::RIGHT_CENTER, &kind, FontId::proportional(11.0), p.weak);
                    if rr.clicked() || (enter && on) {
                        pick = Some(m);
                    }
                    row += 1;
                }
            });
        } else if typed && n == 0 {
            ui.label(RichText::new("No matching places").small().color(p.weak));
        }
        if let Some(m) = pick {
            self.panel.ab_text[i] = m.name.clone();
            *(if i == 0 { &mut self.a } else { &mut self.b }) = Some(m);
            self.panel.ab_edit = None;
            ui.memory_mut(|mem| mem.surrender_focus(id));
            *replan = true;
            return;
        }
        // Done editing once focus is gone and no click is under way
        // (a click on the dropdown lands after the field loses focus).
        if !resp.has_focus() && !ui.input(|inp| inp.pointer.any_down() || inp.pointer.any_released()) {
            self.panel.ab_edit = None;
            if self.panel.ab_text[i].trim().is_empty() {
                let slot = if i == 0 { &mut self.a } else { &mut self.b };
                if slot.take().is_some() {
                    *replan = true;
                }
            }
        }
    }

    /// Sliders and switches under "Advanced options". True to plan again.
    fn advanced_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut replan = false;
        let done = |r: &egui::Response| r.drag_stopped() || (r.changed() && !r.dragged());
        ui.spacing_mut().item_spacing.y = 6.0;
        // Labels beside the controls when there is room, above them when
        // not; sliders take whatever width is left, so nothing overflows.
        let avail = ui.available_width();
        let gap = ui.spacing().item_spacing.x;
        let label_w = if avail >= 280.0 { 118.0 } else { 0.0 };
        let beside = if label_w > 0.0 { label_w + gap } else { 0.0 };
        // A slider's value box takes about 64 px.
        ui.spacing_mut().slider_width = (avail - beside - 64.0 - gap).max(60.0);
        let row = |ui: &mut egui::Ui, label: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
            if label_w > 0.0 {
                ui.horizontal(|ui| {
                    let h = ui.spacing().interact_size.y;
                    ui.allocate_ui_with_layout(Vec2::new(label_w, h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_width(label_w);
                        ui.add(egui::Label::new(label).truncate());
                    });
                    add(ui);
                });
            } else {
                ui.label(label);
                add(ui);
            }
        };
        row(ui, "Prefer depth", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.pref_depth, 0.0..=20.0).step_by(0.5).suffix(" m")).on_hover_text(
                "Water charted shallower than this (but at least Min depth) costs more:\n\
                 up to 50 % more at Min depth, fading out at this depth. Keeps the route\n\
                 off shallow banks and corners when deeper water is close by.\n\
                 At or below Min depth: off.",
            );
            replan |= done(&r);
        });
        row(ui, "Keep from shore", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.shore_m, 0.0..=300.0).step_by(5.0).suffix(" m")).on_hover_text(
                "Water closer than this to land or too-shallow water costs more, the closer the more.\n\
                 0 m: no margin. Narrow channels are still used when there is no other way.",
            );
            replan |= done(&r);
        });
        row(ui, "Prefer fairways", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.fairway_pct, 0.0..=50.0).step_by(5.0).suffix(" %")).on_hover_text(
                "How much cheaper charted waterways are than other water.\n\
                 Higher sticks to them more closely (and steps between them more sharply);\n\
                 0 % with 0 m from shore gives the shortest path.",
            );
            replan |= done(&r);
        });
        // The two waterway checkboxes: on one line if they fit, else stacked.
        let one_line = avail - beside >= 250.0;
        ui.horizontal(|ui| {
            ui.add_space(beside);
            let layout = if one_line { egui::Layout::left_to_right(egui::Align::Center) } else { egui::Layout::top_down(egui::Align::Min) };
            ui.with_layout(layout, |ui| {
                replan |= ui.checkbox(&mut self.use_areas, "Fairway areas").on_hover_text("Charted fairways (FAIRWY).").changed();
                replan |= ui
                    .checkbox(&mut self.use_tracks, "Tracks & routes")
                    .on_hover_text("~40 m either side of recommended tracks, navigation lines and deep-water routes,\nand the area of two-way route parts.")
                    .changed();
            });
        });
        row(ui, "Corner smoothing", &mut |ui| {
            let r = ui.add(egui::Slider::new(&mut self.smooth_pct, 0.0..=20.0).step_by(1.0).suffix(" %")).on_hover_text(
                "Straightening may cut a corner if that costs at most this much more\n\
                 than the stretch it replaces. Higher: fewer legs and kinks, a little\n\
                 less time on fairways.",
            );
            replan |= done(&r);
        });
        row(ui, "Lock wait", &mut |ui| {
            let r = ui.add(egui::DragValue::new(&mut self.lock_wait_min).range(0.0..=600.0).suffix(" min")).on_hover_text(
                "Added to the time per lock, and counted in choosing the route\n(as the distance you would sail meanwhile).",
            );
            replan |= done(&r);
        });
        ui.horizontal(|ui| {
            ui.label("Narrow passages from");
            let r = ui.add(egui::DragValue::new(&mut self.narrow_width_m).range(0.0..=50.0).speed(0.1).suffix(" m")).on_hover_text(
                "Passages narrower than the ~10 m planning grid can see (canals, gaps between\n\
                 skerries) are checked against the chart's own outlines, which gives their real\n\
                 width, and used if at least this wide (0 m: any width). A route through one\n\
                 says so, and the route avoiding them is offered beside it.",
            );
            replan |= done(&r);
        });
        replan
    }

    fn route_result_ui(&mut self, ui: &mut egui::Ui, v: &mut View) {
        let p = pal(ui);
        let card = egui::Frame::default()
            .fill(ROUTE.linear_multiply(if *v.night { 0.12 } else { 0.05 }))
            .stroke(Stroke::new(1.0_f32, ROUTE.linear_multiply(0.25)))
            .corner_radius(10)
            .inner_margin(12);
        let mut fit_route = None;
        let mut clear = false;
        let mut swap = false;
        match &self.route {
            RouteState::Idle => {
                ui.label(RichText::new("Set a start and a destination to plan a route through water.").color(p.weak));
            }
            RouteState::Busy => {
                card.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Planning…");
                    });
                });
            }
            RouteState::Failed(e) => {
                card.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.colored_label(B_COL, e);
                    if let (Some(a), Some(b)) = (&self.a, &self.b) {
                        let d = geo::distance_nm(v.latlon(a.world), v.latlon(b.world));
                        ui.label(RichText::new(format!("Straight line: {}", fmt_nm(d))).color(p.weak));
                    }
                });
            }
            RouteState::Done { plan, world, wps, ms, alt } => {
                let legs = legs(v, wps);
                card.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    let nm = plan.distance_m / M_PER_NM;
                    let total_s = plan.sail_s + plan.wait_s;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.label(RichText::new(fmt_nm(nm)).size(22.0).strong().color(p.strong));
                        ui.label(RichText::new(fmt_duration(total_s)).size(15.0).color(p.text));
                    });
                    let waits = if plan.wait_s > 0.0 {
                        format!(" · {} under way + {} waiting", fmt_duration(plan.sail_s), fmt_duration(plan.wait_s))
                    } else {
                        String::new()
                    };
                    let fair = if plan.distance_m > 0.0 { plan.fairway_m / plan.distance_m * 100.0 } else { 0.0 };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{} legs · {:.0}% on fairways · at {:.1} kn{waits}", legs.len(), fair, self.speed_kn))
                                .color(p.weak),
                        )
                        .wrap(),
                    )
                    .on_hover_text(format!("Planned in {ms:.0} ms"));
                    for l in &plan.locks {
                        let r = ui
                            .horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                                icon_lock(ui.painter(), r, p.text);
                                ui.add(
                                    egui::Label::new(format!("{}: lock, about {:.0} min", l.name, l.wait_s / 60.0))
                                        .sense(egui::Sense::click())
                                        .truncate(),
                                )
                            })
                            .inner;
                        if r.on_hover_text("Show on chart").clicked() {
                            let w = self.proj.to_world(l.lon, l.lat);
                            fit_route = Some((Some(w), None));
                        }
                    }
                    for w in &plan.warnings {
                        warning(ui, w, *v.night);
                    }
                    // The other route (drawn thin on the chart).
                    if let Some(alt) = alt {
                        let what = if alt.avoids { "Avoiding narrow passages" } else { "Through narrow passages" };
                        let (nm, secs) = (alt.plan.distance_m / M_PER_NM, alt.plan.sail_s + alt.plan.wait_s);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("{what}: {} · {}", fmt_nm(nm), fmt_duration(secs))).color(p.text));
                            if ui.button("Use this route").on_hover_text("The thin line on the chart").clicked() {
                                swap = true;
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        let fit = egui::Button::new(RichText::new("Fit route").color(Color32::WHITE).strong())
                            .fill(ROUTE)
                            .min_size(Vec2::new(0.0, 30.0));
                        if ui.add(fit).clicked() {
                            fit_route = Some((None, Some(world.clone())));
                        }
                        if ui
                            .add(egui::Button::new("Clear").min_size(Vec2::new(0.0, 30.0)))
                            .on_hover_text("Clear start and destination")
                            .clicked()
                        {
                            clear = true;
                        }
                    });
                });
                if !legs.is_empty() {
                    ui.add_space(4.0);
                    let title = RichText::new(format!("LEGS ({})", legs.len())).size(11.0).strong().color(p.weak);
                    egui::CollapsingHeader::new(title).id_salt("legs").default_open(false).show_unindented(ui, |ui| {
                        let col_w = (ui.available_width() - 2.0 * 16.0) / 3.0;
                        egui::Grid::new("legs_grid").striped(true).num_columns(3).min_col_width(col_w).spacing([16.0, 6.0]).show(
                            ui,
                            |ui| {
                                for (i, (brg, d)) in legs.iter().enumerate() {
                                    ui.label(RichText::new(format!("{}", i + 1)).color(p.weak));
                                    ui.label(format!("{:03.0}°T", brg));
                                    ui.label(fmt_nm(*d));
                                    ui.end_row();
                                }
                            },
                        );
                    });
                }
            }
        }
        match fit_route {
            Some((Some(w), _)) => v.fly_to(w, 15.0),
            Some((None, Some(pts))) => fit(v, &pts),
            _ => {}
        }
        if swap && let RouteState::Done { plan, world, wps, alt: Some(alt), .. } = &mut self.route {
            std::mem::swap(plan, &mut alt.plan);
            std::mem::swap(world, &mut alt.world);
            *wps = world.clone();
            alt.avoids = !alt.avoids;
        }
        if clear {
            self.a = None;
            self.b = None;
            self.request_route();
        }
    }

    /// Top right: day/night and Settings (and a note while a chart loads).
    fn toolbar(&mut self, ctx: &egui::Context, v: &mut View) {
        egui::Area::new(egui::Id::new("toolbar")).anchor(Align2::RIGHT_TOP, Vec2::new(-EDGE, EDGE)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                // While a chart or style loads (e.g. after C), say so.
                if self.loading() {
                    let p = pal(ui);
                    egui::Frame::default()
                        .fill(p.thumb)
                        .corner_radius(8)
                        .shadow(ui.visuals().popup_shadow)
                        .inner_margin(egui::Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(14.0));
                                let what = if self.chart_loading.is_some() { "Loading chart…" } else { "Loading style…" };
                                ui.label(RichText::new(what).color(p.text));
                            });
                        });
                }
                let night = *v.night;
                let tip = if night { "Day colours (N)" } else { "Night colours (N)" };
                if float_button(ui, tip, false, if night { icon_sun } else { icon_moon }).clicked() {
                    *v.night = !night;
                    ui.ctx().request_repaint();
                }
                if float_button(ui, "Settings", self.panel.settings_open, icon_gear).clicked() {
                    self.panel.settings_open = !self.panel.settings_open;
                }
            });
        });
    }

    /// Zoom buttons (bottom right) and the scale / position / zoom readout
    /// (bottom left, beside the panel).
    fn map_controls(&mut self, ctx: &egui::Context, v: &mut View) {
        egui::Area::new(egui::Id::new("zoom")).anchor(Align2::RIGHT_BOTTOM, Vec2::new(-EDGE, -EDGE)).show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(36.0, 72.0), egui::Sense::hover());
            let p = pal(ui);
            ui.painter().add(ui.visuals().popup_shadow.as_shape(r, 8));
            ui.painter().rect_filled(r, 8.0, p.thumb);
            for (k, tip, f) in [(0.0, "Zoom in (+)", 2.0), (36.0, "Zoom out (−)", 0.5)] {
                let br = Rect::from_min_size(r.min + Vec2::new(0.0, k), Vec2::splat(36.0));
                let resp = ui.interact(br, ui.id().with(("zoom", k as i32)), egui::Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(br.shrink(2.0), 6.0, p.track);
                }
                let c = br.center();
                let s = Stroke::new(1.8_f32, p.text);
                ui.painter().line_segment([c - Vec2::new(6.0, 0.0), c + Vec2::new(6.0, 0.0)], s);
                if f > 1.0 {
                    ui.painter().line_segment([c - Vec2::new(0.0, 6.0), c + Vec2::new(0.0, 6.0)], s);
                }
                if resp.on_hover_text(tip).clicked() {
                    self.zoom_now += f64::log2(f);
                }
            }
            ui.painter().hline(r.x_range().shrink(6.0), r.center().y, Stroke::new(1.0_f32, p.border.gamma_multiply(0.5)));
        });
        // The compass above them: where north is, and the mode in its ring.
        // A click turns to north up, or at north picks course up and centres
        // on the fix.
        use crate::orient::{Compass, Mode, Ring};
        let orient = self.orient;
        let (rot, ship) = (v.rotation(), v.ship);
        let driving = orient == Mode::Course && v.following;
        let ring = crate::orient::ring(orient, driving);
        let now = ctx.input(|i| i.time);
        let compass_y = -EDGE - 72.0 - 8.0;
        let night = *v.night;
        egui::Area::new(egui::Id::new("compass")).anchor(Align2::RIGHT_BOTTOM, Vec2::new(-EDGE, compass_y)).show(ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::click());
            let p = pal(ui);
            ui.painter().add(ui.visuals().popup_shadow.as_shape(r, 8));
            let fill = if resp.hovered() { p.field } else { p.thumb };
            ui.painter().rect_filled(r, 8.0, fill);
            let lit = if night { Color32::from_rgb(255, 212, 0) } else { Color32::from_rgb(214, 160, 0) };
            compass(ui.painter(), r.center(), 12.0, rot, p.text, p.text.gamma_multiply(0.6), lit, ring, fill);
            let tap = crate::orient::compass(orient, driving, rot);
            let tip = match (tap, ring) {
                (Compass::Course, _) => "North up · click for course up (turns once the ship is mid-screen)",
                (_, Ring::Solid) => "Course up (with the ship mid-screen) · click for north up",
                (_, Ring::Dashed) => "Course up on hold (ship not mid-screen, or turned by hand) · click for north up",
                (_, Ring::Outline) => "Turned by hand · click for north up",
            };
            if resp.on_hover_text(tip).clicked() {
                let label = match tap {
                    Compass::North => {
                        self.north_now = true;
                        Mode::North
                    }
                    Compass::Course => {
                        self.follow_now = true;
                        Mode::Course
                    }
                };
                self.orient = label;
                let text = if label == Mode::Course && ship.is_none() { "No GPS position" } else { compass_label(label, false) };
                self.compass_hint = Some((text, now));
            }
        });
        // The label beside it, fading out.
        if let Some((text, t0)) = self.compass_hint {
            let age = now - t0;
            if age > HINT_S {
                self.compass_hint = None;
            } else {
                ctx.request_repaint();
                let fade = ((HINT_S - age) / 0.3).min(1.0) as f32;
                egui::Area::new(egui::Id::new("compass_hint"))
                    .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-EDGE - 36.0 - 8.0, compass_y - 5.0))
                    .order(egui::Order::Foreground)
                    .interactable(false)
                    .show(ctx, |ui| {
                        ui.multiply_opacity(fade);
                        let p = pal(ui);
                        egui::Frame::default()
                            .fill(p.thumb)
                            .corner_radius(13)
                            .shadow(ui.visuals().popup_shadow)
                            .inner_margin(egui::Margin::symmetric(10, 4))
                            .show(ui, |ui| ui.add(egui::Label::new(RichText::new(text).color(p.text).strong()).extend()));
                    });
            }
        }

        let left = if self.panel.panel_open { self.panel.panel_right + EDGE } else { EDGE };
        egui::Area::new(egui::Id::new("status")).anchor(Align2::LEFT_BOTTOM, Vec2::new(left, -EDGE)).interactable(false).show(ctx, |ui| {
            let p = pal(ui);
            egui::Frame::default()
                .fill(p.thumb.gamma_multiply(0.92))
                .corner_radius(6)
                .shadow(ui.visuals().popup_shadow)
                .inner_margin(egui::Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let small = |s: String| RichText::new(s).size(12.0).color(p.text);
                        if let Some((px, text)) = scale_bar(v) {
                            let (r, _) = ui.allocate_exact_size(Vec2::new(px, 10.0), egui::Sense::hover());
                            let s = Stroke::new(1.5_f32, p.text);
                            ui.painter().line(vec![r.left_top(), r.left_bottom(), r.right_bottom(), r.right_top()], s);
                            ui.label(small(text));
                            ui.label(RichText::new("|").size(12.0).color(p.border));
                        }
                        // The view centre, not the pointer: following the
                        // pointer would need a redraw on every mouse move.
                        ui.label(small(format!("Centre {}", v.pos_text(v.cam.center))));
                        ui.label(RichText::new("|").size(12.0).color(p.border));
                        ui.label(small(format!("z {:.1}", v.cam.zoom())));
                    });
                });
        });
    }

    /// Settings: a card under the gear, styled like the panel, as tall as
    /// its content (at most the window) and scrolling inside.
    fn settings_card(&mut self, ctx: &egui::Context) {
        const W: f32 = 340.0;
        let top = EDGE + 46.0;
        let h = (ctx.screen_rect().height() - top - EDGE).max(200.0);
        egui::Area::new(egui::Id::new("settings")).anchor(Align2::RIGHT_TOP, Vec2::new(-EDGE, top)).show(ctx, |ui| {
            egui::Frame::window(ui.style()).corner_radius(12).inner_margin(12).show(ui, |ui| {
                ui.set_width(W - 26.0);
                ui.set_max_height(h - 26.0);
                let start = ui.cursor().top();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Settings").size(16.0).strong().color(pal(ui).strong));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Vec2::splat(28.0), "Close", false, icon_close).clicked() {
                            self.panel.settings_open = false;
                        }
                    });
                });
                ui.add_space(4.0);
                let tabs = [SetTab::Routing, SetTab::Chart, SetTab::Display];
                let sel = tabs.iter().position(|t| *t == self.panel.settings_tab);
                if let Some(i) = segmented(ui, "settings_tabs", &["Routing", "Chart", "Display"], &["", "", ""], sel, true) {
                    self.panel.settings_tab = tabs[i];
                }
                ui.add_space(6.0);
                let rest = (h - 26.0 - (ui.cursor().top() - start)).max(60.0);
                egui::ScrollArea::vertical().id_salt("settings_scroll").max_height(rest).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    match self.panel.settings_tab {
                        SetTab::Chart => self.chart_ui(ui),
                        SetTab::Routing => self.routing_ui(ui),
                        SetTab::Display => self.display_ui(ui),
                    }
                });
            });
        });
    }

    /// Settings › Routing: depth, speed and the finer planner options.
    fn routing_ui(&mut self, ui: &mut egui::Ui) {
        let mut replan = false;
        let changed = |r: egui::Response| r.drag_stopped() || (r.changed() && !r.dragged());
        ui.columns(2, |cols| {
            replan |= value_box(&mut cols[0], "Min depth", |ui| {
                changed(
                    ui.add(egui::DragValue::new(&mut self.min_depth).range(0.0..=30.0).speed(0.1).suffix(" m"))
                        .on_hover_text("Uses depth areas whose shallowest depth is at least this.\nSwedish charts step 0 / 3 / 6 / 10 m."),
                )
            });
            // Speed sets the time, and how much a lock's wait weighs.
            replan |= value_box(&mut cols[1], "Speed", |ui| {
                changed(ui.add(egui::DragValue::new(&mut self.speed_kn).range(0.5..=60.0).speed(0.1).suffix(" kn")))
            });
        });
        card(ui, |ui| replan |= self.advanced_ui(ui));
        if replan {
            self.request_route();
        }
    }

    /// Settings › Display: anti-aliasing and which GPU.
    fn display_ui(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        section(ui, "Anti-aliasing");
        let name = |n: u32| if n == 1 { "Off".to_string() } else { format!("{n}×") };
        value_box(ui, "Samples", |ui| {
            egui::ComboBox::from_id_salt("msaa").selected_text(name(self.gpu_opts.msaa)).show_ui(ui, |ui| {
                for n in MSAA_CHOICES {
                    let ok = self.gpu.msaa_counts.is_empty() || self.gpu.msaa_counts.contains(&n);
                    ui.add_enabled_ui(ok, |ui| ui.selectable_value(&mut self.gpu_opts.msaa, n, name(n)))
                        .response
                        .on_disabled_hover_text("Not supported by this GPU");
                }
            });
            false
        });
        if self.gpu.active_msaa != 0 && self.gpu.active_msaa != self.gpu_opts.msaa {
            warning(ui, &format!("Running at {} now.", name(self.gpu.active_msaa)), ui.visuals().dark_mode);
        }
        ui.label(RichText::new("Smoother edges cost GPU time on every redraw. Lower saves battery.").small().color(p.weak));

        ui.add_space(6.0);
        section(ui, "GPU");
        let tips = ["Prefer the integrated GPU. Best for battery.", "Prefer a discrete GPU if there is one."];
        let sel = Some(self.gpu_opts.high_performance as usize);
        if let Some(i) = segmented(ui, "gpu_pref", &["Low power", "High performance"], &tips, sel, false) {
            self.gpu_opts.high_performance = i == 1;
        }
        if self.gpu_opts.high_performance != self.gpu.started_high_performance {
            warning(ui, "Takes effect after restart.", ui.visuals().dark_mode);
        }
        if !self.gpu.name.is_empty() {
            ui.label(RichText::new(format!("In use: {}", self.gpu.name)).small().color(p.weak));
        }
    }

    fn menu_ui(&mut self, ctx: &egui::Context, v: &mut View) {
        let Some((pos, w)) = self.panel.menu else { return };
        let mut close = false;
        egui::Area::new(egui::Id::new("chart_menu")).order(egui::Order::Foreground).fixed_pos(pos + Vec2::new(4.0, 4.0)).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(200.0);
                let text = v.pos_text(w);
                ui.label(RichText::new(&text).monospace().small());
                ui.separator();
                if ui.button("What's here?").clicked() {
                    self.identify(v, w, pos);
                    close = true;
                }
                if ui.button("Chart key").clicked() {
                    self.panel.key_open = true;
                    close = true;
                }
                ui.separator();
                let short = self.name_for(v, w);
                if ui.button(RichText::new("Route from here (A)").color(A_COL)).clicked() {
                    self.a = Some(Marker { name: short.clone(), world: w });
                    self.request_route();
                    close = true;
                }
                if ui.button(RichText::new("Route to here (B)").color(B_COL)).clicked() {
                    self.b = Some(Marker { name: short.clone(), world: w });
                    self.request_route();
                    close = true;
                }
                if ui.button("⭐ Save position").clicked() {
                    self.add_bookmark(v, None, w);
                    close = true;
                }
                if ui.button("Copy position").clicked() {
                    ctx.copy_text(text);
                    close = true;
                }
            });
        });
        // A left press on the chart closes it too (handled by the caller).
        if close {
            self.panel.menu = None;
        }
    }

    /// Opens "What's here?" for world point `w` (screen point `at`): the
    /// objects within a few pixels, and the areas it lies in.
    fn identify(&mut self, v: &mut View, w: [f64; 2], at: Pos2) {
        let hits = v.scene.source.features_at(w, 12.0 / v.cam.scale);
        let items = crate::identify::describe_hits(&hits, Some(v.symbols));
        self.panel.what = Some((w, at, items));
    }

    fn what_ui(&mut self, ctx: &egui::Context, v: &mut View) {
        let Some((w, at, items)) = &self.panel.what else { return };
        let (w, at) = (*w, *at);
        let mut open = true;
        let night = *v.night;
        let mut want_key = false;
        egui::Window::new("What's here?")
            .id(egui::Id::new("whats_here"))
            .open(&mut open)
            .default_pos(at + Vec2::new(16.0, 0.0))
            .default_width(300.0)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                let p = pal(ui);
                ui.label(RichText::new(v.pos_text(w)).monospace().small().color(p.weak));
                ui.add_space(4.0);
                if items.is_empty() {
                    ui.label("Nothing charted here.");
                }
                let indent = items.iter().any(|i| i.icon.is_some());
                egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    let width = ui.available_width();
                    for (k, info) in items.iter().enumerate() {
                        if k > 0 {
                            ui.separator();
                        }
                        let h = crate::identify::info_height(ctx, width, info, 14.0, indent);
                        let (r, _) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
                        crate::identify::paint_info(
                            ctx,
                            ui.painter(),
                            v.symbols,
                            r.min,
                            width,
                            info,
                            (p.text, p.weak),
                            night,
                            14.0,
                            indent,
                        );
                    }
                });
                ui.add_space(4.0);
                want_key = ui.small_button("Chart key").clicked();
            });
        if want_key {
            self.panel.key_open = true;
        }
        if !open {
            self.panel.what = None;
        }
    }

    /// The chart key: the kinds of object in view, with the chart's own
    /// symbol for each.
    fn key_ui(&mut self, ctx: &egui::Context, v: &mut View) {
        if !self.panel.key_open {
            return;
        }
        let rect = v.cam.view_rect(v.vp, 0.0);
        let now = ctx.input(|i| i.time);
        // Listed again once the view has settled somewhere else.
        let stale = match &self.panel.key {
            Some((r, t, _)) => *r != rect && now - *t > 0.4,
            None => true,
        };
        if stale {
            let entries = v.scene.source.features_in(rect, 48).map(|f| crate::identify::key_entries(&f, v.symbols));
            self.panel.key = Some((rect, now, entries));
        } else if self.panel.key.as_ref().is_some_and(|k| k.0 != rect) {
            ctx.request_repaint_after(std::time::Duration::from_millis(450));
        }
        let night = *v.night;
        let mut open = true;
        egui::Window::new("Chart key")
            .id(egui::Id::new("chart_key"))
            .open(&mut open)
            .default_pos(Pos2::new(v.vp[0] as f32 - 300.0, 80.0))
            .default_width(260.0)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                let p = pal(ui);
                ui.label(
                    RichText::new("What the symbols in view mean. Right-click an object and pick What's here? for its details.")
                        .small()
                        .color(p.weak),
                );
                ui.add_space(4.0);
                match self.panel.key.as_ref().and_then(|k| k.2.as_ref()) {
                    None => {
                        ui.label("Zoom in to list the symbols in view.");
                    }
                    Some(e) if e.is_empty() => {
                        ui.label("No charted objects in view.");
                    }
                    Some(entries) => {
                        egui::ScrollArea::vertical().max_height(480.0).show(ui, |ui| {
                            for e in entries {
                                let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
                                let icon = Rect::from_min_size(r.min, Vec2::splat(28.0));
                                if let Some(n) = &e.icon {
                                    v.symbols.paint(ctx, ui.painter(), icon, n, night);
                                }
                                ui.painter().text(
                                    Pos2::new(r.min.x + 36.0, r.center().y),
                                    Align2::LEFT_CENTER,
                                    &e.title,
                                    FontId::proportional(14.0),
                                    p.text,
                                );
                                ui.painter().text(
                                    Pos2::new(r.max.x - 4.0, r.center().y),
                                    Align2::RIGHT_CENTER,
                                    e.count.to_string(),
                                    FontId::proportional(12.0),
                                    p.weak,
                                );
                            }
                        });
                    }
                }
            });
        if !open {
            self.panel.key_open = false;
        }
    }
}

fn result_row(
    ui: &mut egui::Ui,
    title: &str,
    sub: &str,
    selected: bool,
    action: &mut Option<(Marker, char)>,
    m: &Marker,
    ends: (bool, bool),
) -> egui::Response {
    let r = ui
        .horizontal(|ui| {
            let w = ui.available_width() - 3.0 * 28.0 - 3.0 * ui.spacing().item_spacing.x;
            let (rect, r) = ui.allocate_exact_size(Vec2::new(w, 38.0), egui::Sense::click());
            let vis = ui.visuals();
            if selected || r.hovered() {
                let fill = if selected { vis.selection.bg_fill } else { vis.widgets.inactive.weak_bg_fill };
                ui.painter().rect_filled(rect, 6.0, fill);
            }
            let strong = if selected { vis.selection.stroke.color } else { vis.strong_text_color() };
            let clip = ui.painter().with_clip_rect(rect.shrink(2.0));
            clip.text(rect.left_top() + Vec2::new(8.0, 4.0), Align2::LEFT_TOP, title, FontId::proportional(13.5), strong);
            let sub_col = if selected { strong.gamma_multiply(0.75) } else { vis.weak_text_color() };
            clip.text(rect.left_bottom() + Vec2::new(8.0, -4.0), Align2::LEFT_BOTTOM, sub, FontId::proportional(11.0), sub_col);
            if pill(ui, "A", A_COL, "Route from here", ends.0).clicked() {
                *action = Some((m.clone(), 'A'));
            }
            if pill(ui, "B", B_COL, "Route to here", ends.1).clicked() {
                *action = Some((m.clone(), 'B'));
            }
            let (sr, sresp) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
            if sresp.hovered() {
                ui.painter().rect_filled(sr, 6.0, ui.visuals().widgets.inactive.weak_bg_fill);
            }
            let fill = if sresp.hovered() { BM_COL } else { Color32::TRANSPARENT };
            star(ui.painter(), sr.center(), 7.5, fill, Stroke::new(1.2_f32, ui.visuals().text_color()));
            if sresp.on_hover_text("Save position").clicked() {
                *action = Some((m.clone(), 'S'));
            }
            r.on_hover_text(title)
        })
        .inner;
    if selected && ui.input(|i| i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowUp)) {
        r.scroll_to_me(None);
    }
    r
}

/// (true bearing, distance nm) of each leg.
fn legs(v: &View, pts: &[[f64; 2]]) -> Vec<(f64, f64)> {
    pts.windows(2)
        .map(|w| {
            let (a, b) = (v.latlon(w[0]), v.latlon(w[1]));
            (geo::bearing(a, b), geo::distance_nm(a, b))
        })
        .collect()
}

fn fit(v: &mut View, pts: &[[f64; 2]]) {
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for p in pts {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    // Leave room for the panel on the left.
    let panel = 330.0;
    let avail = [(v.vp[0] - panel - 60.0).max(100.0), (v.vp[1] - 80.0).max(100.0)];
    let s = (avail[0] / (hi[0] - lo[0]).max(1.0)).min(avail[1] / (hi[1] - lo[1]).max(1.0));
    v.cam.scale = s;
    let z = v.cam.zoom().clamp(7.0, 17.0);
    v.cam.set_zoom(z);
    let mid = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
    // Shift so the box is centred in the area right of the panel.
    v.place(mid, [(v.vp[0] + panel) / 2.0, v.vp[1] / 2.0]);
}

/// One labelled menu row of a grid. Returns the entry picked, if it differs
/// from `shown`. `busy` disables it; `spin` shows a spinner beside it.
/// A folder setting: its name or "Automatic", and buttons to choose one or
/// go back to automatic. Returns true when it changed.
fn folder_row(ui: &mut egui::Ui, label: &str, tip: &str, dir: &mut Option<PathBuf>, busy: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(format!("{label}:")).on_hover_text(tip);
        let shown = match dir {
            Some(d) => d.file_name().map_or_else(|| d.display().to_string(), |n| n.to_string_lossy().into_owned()),
            None => "Automatic".into(),
        };
        let r = ui.label(RichText::new(shown).strong());
        if let Some(d) = dir {
            r.on_hover_text(d.display().to_string());
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if dir.is_some() && ui.small_button("Automatic").clicked() {
                    *dir = None;
                    changed = true;
                }
                #[cfg(not(target_os = "ios"))]
                if ui.small_button("Choose…").on_hover_text(tip).clicked() {
                    let mut dlg = rfd::FileDialog::new().set_title(format!("{label} folder"));
                    if let Some(d) = dir.as_ref().filter(|d| d.is_dir()) {
                        dlg = dlg.set_directory(d);
                    }
                    if let Some(d) = dlg.pick_folder() {
                        changed |= dir.as_ref() != Some(&d);
                        *dir = Some(d);
                    }
                }
            });
        });
    });
    changed
}

/// egui context, its winit glue (absent when headless) and its wgpu painter.
pub struct Gui {
    pub ctx: egui::Context,
    pub winit: Option<egui_winit::State>,
    renderer: egui_wgpu::Renderer,
    jobs: Vec<egui::ClippedPrimitive>,
    textures: egui::TexturesDelta,
    ppp: f32,
}

impl Gui {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, window: Option<&winit::window::Window>) -> Gui {
        let ctx = egui::Context::default();
        let winit =
            window.map(|w| egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, w, Some(w.scale_factor() as f32), None, None));
        Gui {
            ctx,
            winit,
            renderer: egui_wgpu::Renderer::new(device, format, None, 1, false),
            jobs: Vec::new(),
            textures: Default::default(),
            ppp: 1.0,
        }
    }

    /// Keeps the output of `ctx.run` for painting; returns how soon egui
    /// wants another frame.
    pub fn finish(&mut self, out: egui::FullOutput, window: Option<&winit::window::Window>) -> std::time::Duration {
        if let (Some(st), Some(w)) = (self.winit.as_mut(), window) {
            st.handle_platform_output(w, out.platform_output);
        }
        self.ppp = out.pixels_per_point;
        self.jobs = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        self.textures.append(out.textures_delta);
        out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(std::time::Duration::MAX)
    }

    pub fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size: [u32; 2],
    ) {
        for (id, delta) in &self.textures.set {
            self.renderer.update_texture(device, queue, *id, delta);
        }
        let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: size, pixels_per_point: self.ppp };
        let extra = self.renderer.update_buffers(device, queue, enc, &self.jobs, &sd);
        debug_assert!(extra.is_empty());
        {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            self.renderer.render(&mut pass, &self.jobs, &sd);
        }
        for id in std::mem::take(&mut self.textures).free {
            self.renderer.free_texture(&id);
        }
    }
}

/// Which part of the panel is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Route,
    Saved,
}

/// Which part of Settings is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetTab {
    Routing,
    Chart,
    Display,
}

/// The gap between floating controls and the window edge.
pub(crate) const EDGE: f32 = 12.0;
/// How long the label beside the compass shows (seconds).
const HINT_S: f64 = 1.5;

/// A routing preset: the cost settings it sets.
struct Preset {
    name: &'static str,
    pref_depth: f64,
    shore_m: f64,
    fairway_pct: f32,
}

const PRESETS: [Preset; 3] = [
    Preset { name: "Shortest", pref_depth: 0.0, shore_m: 0.0, fairway_pct: 0.0 },
    Preset { name: "Balanced", pref_depth: DEFAULTS.pref_depth, shore_m: DEFAULTS.shore_m, fairway_pct: DEFAULTS.fairway_pct },
    Preset { name: "Fairways", pref_depth: DEFAULTS.pref_depth, shore_m: DEFAULTS.shore_m, fairway_pct: 40.0 },
];

impl Tools {
    /// The preset the current settings match, if any.
    fn preset(&self) -> Option<usize> {
        PRESETS.iter().position(|p| {
            (p.pref_depth - self.pref_depth).abs() < 1e-6
                && (p.shore_m - self.shore_m).abs() < 1e-6
                && (p.fairway_pct - self.fairway_pct).abs() < 1e-3
        })
    }
}

/// The panel's colours, from the current light or dark visuals.
struct Pal {
    field: Color32,
    border: Color32,
    weak: Color32,
    text: Color32,
    strong: Color32,
    accent: Color32,
    /// Background of the tab strip and of hovered rows.
    track: Color32,
    /// The panel itself (and the selected tab).
    thumb: Color32,
}

fn pal(ui: &egui::Ui) -> Pal {
    let v = ui.visuals();
    Pal {
        field: v.extreme_bg_color,
        border: v.widgets.noninteractive.bg_stroke.color,
        weak: v.weak_text_color(),
        text: v.text_color(),
        strong: v.strong_text_color(),
        accent: v.hyperlink_color,
        track: v.widgets.inactive.weak_bg_fill,
        thumb: v.window_fill,
    }
}

/// The frame of a text field (search, From, To).
fn field_frame(ui: &egui::Ui) -> egui::Frame {
    let p = pal(ui);
    egui::Frame::default()
        .fill(p.field)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 9))
}

/// A small upper-case heading.
fn section(ui: &mut egui::Ui, text: &str) {
    let c = pal(ui).weak;
    ui.label(RichText::new(text.to_uppercase()).size(11.0).strong().color(c));
}

/// A framed "Label   value" box; `add` adds the value widget and says
/// whether it changed.
fn value_box(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    let p = pal(ui);
    egui::Frame::default()
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).color(p.weak));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add).inner
            })
            .inner
        })
        .inner
}

/// A bordered box around a group of controls.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let p = pal(ui);
    egui::Frame::default().stroke(Stroke::new(1.0_f32, p.border)).corner_radius(8).inner_margin(egui::Margin::symmetric(10, 8)).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        },
    );
}

/// A row of equal buttons, one selected: the tab strip (`tabs`) or a
/// bordered choice (presets). Returns the one clicked.
fn segmented(ui: &mut egui::Ui, salt: &str, labels: &[&str], tips: &[&str], sel: Option<usize>, tabs: bool) -> Option<usize> {
    let p = pal(ui);
    let h = if tabs { 36.0 } else { 32.0 };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), egui::Sense::hover());
    let painter = ui.painter().clone();
    if tabs {
        painter.rect_filled(rect, 8.0, p.track);
    }
    let inner = if tabs { rect.shrink(3.0) } else { rect };
    let n = labels.len();
    let w = inner.width() / n as f32;
    let mut out = None;
    for i in 0..n {
        let r = Rect::from_min_size(inner.min + Vec2::new(w * i as f32, 0.0), Vec2::new(w, inner.height()));
        let mut resp = ui.interact(r, ui.id().with((salt, i)), egui::Sense::click());
        let on = sel == Some(i);
        if tabs {
            if on {
                painter.add(ui.visuals().popup_shadow.as_shape(r, 6));
                painter.rect_filled(r, 6.0, p.thumb);
            } else if resp.hovered() {
                painter.rect_filled(r, 6.0, p.thumb.gamma_multiply(0.5));
            }
        } else {
            // Round only the outer corners.
            let cr = |first: bool, last: bool| egui::CornerRadius {
                nw: if first { 8 } else { 0 },
                sw: if first { 8 } else { 0 },
                ne: if last { 8 } else { 0 },
                se: if last { 8 } else { 0 },
            };
            let fill = if on {
                p.accent.linear_multiply(0.14)
            } else if resp.hovered() {
                p.track.gamma_multiply(0.6)
            } else {
                Color32::TRANSPARENT
            };
            painter.rect_filled(r, cr(i == 0, i == n - 1), fill);
            if i > 0 {
                painter.vline(r.left(), r.y_range(), Stroke::new(1.0_f32, p.border));
            }
        }
        let col = match (on, tabs) {
            (true, true) => p.strong,
            (true, false) => p.accent,
            _ => p.text,
        };
        painter.text(r.center(), Align2::CENTER_CENTER, labels[i], FontId::proportional(13.5), col);
        if let Some(t) = tips.get(i).filter(|t| !t.is_empty()) {
            resp = resp.on_hover_text(*t);
        }
        if resp.clicked() {
            out = Some(i);
        }
    }
    if !tabs {
        painter.rect_stroke(rect, 8.0, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
    }
    out
}

/// A full-width combo box of `items`; returns a new pick.
fn combo(ui: &mut egui::Ui, salt: &str, items: &[String], shown: usize, busy: bool, spin: bool, tip: &str) -> Option<usize> {
    let mut pick = shown;
    ui.horizontal(|ui| {
        let w = ui.available_width() - if spin { 24.0 } else { 0.0 };
        ui.add_enabled_ui(!busy && items.len() > 1, |ui| {
            egui::ComboBox::from_id_salt(salt)
                .width(w)
                .height(400.0)
                .selected_text(items.get(shown).cloned().unwrap_or_default())
                .show_ui(ui, |ui| {
                    for (i, n) in items.iter().enumerate() {
                        ui.selectable_value(&mut pick, i, n);
                    }
                })
                .response
                .on_hover_text(tip);
        });
        if spin {
            ui.spinner();
        }
    });
    (pick != shown).then_some(pick)
}

/// A boxed warning line.
fn warning(ui: &mut egui::Ui, text: &str, night: bool) {
    let col = if night { Color32::from_rgb(255, 190, 110) } else { Color32::from_rgb(138, 75, 0) };
    egui::Frame::default()
        .fill(WARN_COL.linear_multiply(if night { 0.18 } else { 0.12 }))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                icon_warn(ui.painter(), r, col);
                ui.add(egui::Label::new(RichText::new(text).color(col)).wrap());
            });
        });
}

/// A round A or B button; `on`: this place is the route's A or B (solid).
fn pill(ui: &mut egui::Ui, letter: &str, col: Color32, tip: &str, on: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
    let (fill, text) = if on {
        (if resp.hovered() { col.gamma_multiply(0.85) } else { col }, Color32::WHITE)
    } else {
        (col.linear_multiply(if resp.hovered() { 0.28 } else { 0.12 }), col)
    };
    ui.painter().circle(r.center(), 13.0, fill, Stroke::new(1.0_f32, col.linear_multiply(if on { 1.0 } else { 0.5 })));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, letter, FontId::proportional(12.0), text);
    let tip = if on { format!("{tip} (set: click to clear)") } else { tip.to_string() };
    resp.on_hover_text(tip)
}

/// The marker is at world point `w` (a saved position or search result).
fn is_at(m: &Option<Marker>, w: [f64; 2]) -> bool {
    m.as_ref().is_some_and(|m| (m.world[0] - w[0]).abs() < 1e-3 && (m.world[1] - w[1]).abs() < 1e-3)
}

/// The coloured A / B dot in front of the From / To fields.
fn dot(ui: &mut egui::Ui, letter: &str, col: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 9.0, col);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, letter, FontId::proportional(10.5), Color32::WHITE);
}

/// A key cap, as in "/ to search".
fn key_hint(ui: &mut egui::Ui, key: &str) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), egui::Sense::hover());
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, key, FontId::proportional(11.0), p.weak);
}

type Icon = fn(&egui::Painter, Rect, Color32);

/// A borderless button showing a drawn icon.
fn icon_button(ui: &mut egui::Ui, size: Vec2, tip: &str, selected: bool, icon: Icon) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let p = pal(ui);
    if selected {
        ui.painter().rect_filled(r, 6.0, ui.visuals().selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 6.0, p.track);
    }
    let s = (size.x.min(size.y) * 0.5).clamp(10.0, 16.0);
    icon(ui.painter(), Rect::from_center_size(r.center(), Vec2::splat(s)), if resp.hovered() { p.strong } else { p.text });
    resp.on_hover_text(tip)
}

/// A 36 px icon button floating over the chart, with a shadow.
fn float_button(ui: &mut egui::Ui, tip: &str, selected: bool, icon: Icon) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::click());
    let p = pal(ui);
    let painter = ui.painter();
    painter.add(ui.visuals().popup_shadow.as_shape(r, 8));
    let fill = if selected {
        ui.visuals().selection.bg_fill
    } else if resp.hovered() {
        p.field
    } else {
        p.thumb
    };
    painter.rect_filled(r, 8.0, fill);
    icon(painter, Rect::from_center_size(r.center(), Vec2::splat(16.0)), p.text);
    resp.on_hover_text(tip)
}

fn stroke(c: Color32) -> Stroke {
    Stroke::new(1.6_f32, c)
}

fn icon_search(p: &egui::Painter, r: Rect, c: Color32) {
    let ctr = r.center() - Vec2::splat(r.width() * 0.08);
    let rad = r.width() * 0.32;
    p.circle_stroke(ctr, rad, stroke(c));
    let d = Vec2::splat(std::f32::consts::FRAC_1_SQRT_2);
    p.line_segment([ctr + d * rad, r.right_bottom() - Vec2::splat(r.width() * 0.08)], stroke(c));
}

fn icon_close(p: &egui::Painter, r: Rect, c: Color32) {
    let r = r.shrink(r.width() * 0.2);
    p.line_segment([r.left_top(), r.right_bottom()], stroke(c));
    p.line_segment([r.right_top(), r.left_bottom()], stroke(c));
}

fn icon_swap(p: &egui::Painter, r: Rect, c: Color32) {
    let (w, h) = (r.width(), r.height());
    let x1 = r.left() + w * 0.3;
    let x2 = r.left() + w * 0.7;
    let a = w * 0.2;
    p.line_segment([Pos2::new(x1, r.bottom()), Pos2::new(x1, r.top())], stroke(c));
    p.line(vec![Pos2::new(x1 - a, r.top() + a), Pos2::new(x1, r.top()), Pos2::new(x1 + a, r.top() + a)], stroke(c));
    p.line_segment([Pos2::new(x2, r.top()), Pos2::new(x2, r.top() + h)], stroke(c));
    p.line(vec![Pos2::new(x2 - a, r.bottom() - a), Pos2::new(x2, r.bottom()), Pos2::new(x2 + a, r.bottom() - a)], stroke(c));
}

fn icon_moon(p: &egui::Painter, r: Rect, c: Color32) {
    // A crescent: the part of one circle outside another of the same size.
    use std::f32::consts::TAU;
    let o = r.center() + Vec2::new(-r.width() * 0.05, r.width() * 0.05);
    let rad = r.width() * 0.46;
    let off = Vec2::new(rad * 0.65, -rad * 0.65);
    let q = o + off;
    let m = o + off / 2.0;
    let perp = Vec2::new(-off.y, off.x).normalized();
    let h = (rad * rad - (off.length() / 2.0).powi(2)).sqrt();
    let (i1, i2) = (m + perp * h, m - perp * h);
    // Arc round `ctr` from `from` to `to`, the way whose middle passes `keep`.
    let arc = |ctr: Pos2, from: Pos2, to: Pos2, keep: &dyn Fn(Pos2) -> bool| -> Vec<Pos2> {
        let a0 = (from - ctr).angle();
        let mut d = ((to - ctr).angle() - a0).rem_euclid(TAU);
        if !keep(ctr + Vec2::angled(a0 + d / 2.0) * rad) {
            d -= TAU;
        }
        (0..=20).map(|i| ctr + Vec2::angled(a0 + d * i as f32 / 20.0) * rad).collect()
    };
    let mut pts = arc(o, i1, i2, &|x| x.distance(q) > rad);
    pts.extend(arc(q, i2, i1, &|x| x.distance(o) < rad));
    p.add(egui::Shape::closed_line(pts, stroke(c)));
}

fn icon_sun(p: &egui::Painter, r: Rect, c: Color32) {
    let ctr = r.center();
    let w = r.width();
    p.circle_stroke(ctr, w * 0.22, stroke(c));
    for i in 0..8 {
        let d = Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
        p.line_segment([ctr + d * w * 0.36, ctr + d * w * 0.5], stroke(c));
    }
}

fn icon_gear(p: &egui::Painter, r: Rect, c: Color32) {
    let ctr = r.center();
    let w = r.width();
    p.circle_stroke(ctr, w * 0.3, stroke(c));
    p.circle_stroke(ctr, w * 0.1, stroke(c));
    for i in 0..8 {
        let d = Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
        p.line_segment([ctr + d * w * 0.3, ctr + d * w * 0.48], Stroke::new(2.4_f32, c));
    }
}

fn icon_warn(p: &egui::Painter, r: Rect, c: Color32) {
    let pts = vec![Pos2::new(r.center().x, r.top()), r.right_bottom(), r.left_bottom()];
    p.add(egui::Shape::closed_line(pts, stroke(c)));
    let x = r.center().x;
    p.line_segment([Pos2::new(x, r.top() + r.height() * 0.38), Pos2::new(x, r.top() + r.height() * 0.68)], stroke(c));
    p.circle_filled(Pos2::new(x, r.top() + r.height() * 0.84), 1.0, c);
}

fn icon_dots(p: &egui::Painter, r: Rect, c: Color32) {
    for k in [-1.0, 0.0, 1.0] {
        p.circle_filled(r.center() + Vec2::new(k * r.width() * 0.32, 0.0), 1.6, c);
    }
}

fn icon_chevron_left(p: &egui::Painter, r: Rect, c: Color32) {
    let (x, y, h) = (r.center().x, r.center().y, r.height() * 0.32);
    for dx in [-0.18, 0.18] {
        let x = x + dx * r.width();
        p.line(vec![Pos2::new(x + h * 0.6, y - h), Pos2::new(x - h * 0.4, y), Pos2::new(x + h * 0.6, y + h)], stroke(c));
    }
}

fn icon_panel(p: &egui::Painter, r: Rect, c: Color32) {
    p.rect_stroke(r, 2.0, stroke(c), egui::StrokeKind::Middle);
    let x = r.left() + r.width() * 0.36;
    p.line_segment([Pos2::new(x, r.top()), Pos2::new(x, r.bottom())], stroke(c));
}

fn icon_lock(p: &egui::Painter, r: Rect, c: Color32) {
    let body = Rect::from_min_max(Pos2::new(r.left(), r.center().y - 1.0), r.right_bottom());
    p.rect_filled(body, 2.0, c);
    let ctr = Pos2::new(r.center().x, r.center().y - 1.0);
    let rad = r.width() * 0.3;
    let pts: Vec<Pos2> = (0..=12).map(|i| ctr + Vec2::angled(std::f32::consts::PI * (1.0 + i as f32 / 12.0)) * rad).collect();
    p.line(pts, stroke(c));
}

/// A scale bar at most ~100 px long: its length in px and label.
fn scale_bar(v: &View) -> Option<(f32, String)> {
    let c = [v.vp[0] / 2.0, v.vp[1] / 2.0];
    let a = v.latlon(v.cam.screen_to_world(c, v.vp));
    let b = v.latlon(v.cam.screen_to_world([c[0] + 100.0, c[1]], v.vp));
    let m_per_px = geo::distance_nm(a, b) * M_PER_NM / 100.0;
    if !(m_per_px > 0.0) {
        return None;
    }
    // 10–200 m, ¼ and ½ nm, then 1–500 nm.
    let steps = units::round_steps(10.0, 200.0)
        .map(|m| (m, format!("{m} m")))
        .chain([(0.25 * M_PER_NM, "¼ nm".to_string()), (0.5 * M_PER_NM, "½ nm".to_string())])
        .chain(units::round_steps(1.0, 500.0).map(|n| (n * M_PER_NM, format!("{n} nm"))));
    let steps: Vec<(f64, String)> = steps.collect();
    let (m, label) = steps.iter().rev().find(|(m, _)| m / m_per_px <= 100.0).or(steps.first())?;
    Some(((m / m_per_px) as f32, label.clone()))
}
