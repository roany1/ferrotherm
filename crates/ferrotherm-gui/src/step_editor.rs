// FerroTherm — Copyright (c) 2026 Roany Romano
// SPDX-License-Identifier: MIT OR Apache-2.0

//! STEP editor: prepare a CAD assembly for thermal analysis without leaving
//! FerroTherm. The assembly is shown in 3D next to its part list; parts are
//! picked in either place, then removed (fasteners found automatically, with
//! their holes closed in the parts that stay), simplified (small holes,
//! bosses, fillets, chamfers) or replaced by their bounding box. Every step
//! can be undone. The result is the same STEP file — header, units, names,
//! colours, PCBs, positions — without what was removed, saved as a new file
//! or sent straight to the import dialog.

use crate::view3d::{Preset, Viewport};
use eframe::egui::{self, Color32, RichText, Ui};
use ferrotherm_io::defeature::DefeatureOptions;
use ferrotherm_io::fasteners::{self, Filled, Kind, Scan};
use ferrotherm_io::step::StepModel;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

/// Tessellation tolerance for the preview, mm.
const PREVIEW_TOL: f64 = 0.2;
/// Undo steps kept.
const HISTORY: usize = 10;

/// A file version ready to show.
struct Loaded {
    text: Arc<String>,
    scan: Scan,
    model: StepModel,
}

/// An operation on the file.
#[derive(Clone)]
enum Op {
    Remove {
        ids: Vec<u64>,
        fill: Vec<u64>,
        max_hole: f64,
    },
    Simplify {
        ids: Vec<u64>,
        opts: DefeatureOptionsLite,
        max_volume_change: f64,
    },
    Boxes(Vec<u64>),
}

/// Copyable defeaturing thresholds (None = off).
#[derive(Clone, Copy)]
struct DefeatureOptionsLite {
    hole: Option<f64>,
    boss: Option<f64>,
    fillet: Option<f64>,
    chamfer: Option<f64>,
}

impl DefeatureOptionsLite {
    fn full(self) -> DefeatureOptions {
        DefeatureOptions {
            hole_max_diameter_mm: self.hole,
            boss_max_diameter_mm: self.boss,
            fillet_max_radius_mm: self.fillet,
            chamfer_max_width_mm: self.chamfer,
            small_part_max_volume_mm3: None,
            box_fill_ratio: None,
            unify: true,
        }
    }
}

type JobResult = Result<(Loaded, String, Vec<Filled>), String>;

/// What the app should do after a frame.
pub enum Action {
    Close,
    Import(PathBuf),
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Parts,
    Fasteners,
}

pub struct StepEditor {
    path: PathBuf,
    cur: Option<Loaded>,
    undo: Vec<(Arc<String>, String)>,
    redo: Vec<(Arc<String>, String)>,
    job: Option<(Receiver<JobResult>, String)>,
    /// Pending history entry for the running job (previous text, label).
    pending: Option<(Arc<String>, String, bool)>,
    status: Option<(bool, String)>,
    report: Vec<Filled>,
    // geometry for the view
    tris: Vec<[[f32; 3]; 3]>,
    tri_body: Vec<u32>,
    body_part: Vec<Option<u64>>,
    bounds: ([f32; 3], [f32; 3]),
    vp: Viewport,
    // selection
    selected: HashSet<u64>,
    hidden: HashSet<u64>,
    tab: Tab,
    filter: String,
    small_mm: f64,
    show_fasteners: bool,
    // operation settings
    fill_holes: bool,
    max_hole: f64,
    s_hole: (bool, f64),
    s_boss: (bool, f64),
    s_fillet: (bool, f64),
    s_chamfer: (bool, f64),
    s_selected_only: bool,
    /// With "all parts": skip parts whose largest side is below this.
    s_min_size: f64,
    s_max_dv: f64,
    import_after_save: bool,
}

fn load(text: Arc<String>) -> Result<Loaded, String> {
    let scan = fasteners::scan(&text)?;
    let model = ferrotherm_io::step::read(&text, PREVIEW_TOL)?;
    Ok(Loaded { text, scan, model })
}

fn run(text: Arc<String>, op: Op) -> JobResult {
    let (new, msg, rep) = match op {
        Op::Remove {
            ids,
            fill,
            max_hole,
        } => {
            let (t, r, f) = if fill.is_empty() {
                let (t, r) = fasteners::remove(&text, &ids)?;
                (t, r, Vec::new())
            } else {
                fasteners::remove_and_fill(&text, &ids, &fill, max_hole)?
            };
            let holes: usize = f.iter().map(|x| x.holes).sum();
            let msg = if fill.is_empty() {
                format!(
                    "Removed {} parts ({} instances).",
                    r.parts.len(),
                    r.occurrences
                )
            } else {
                format!(
                    "Removed {} parts ({} instances), closed {holes} holes in {} parts.",
                    r.parts.len(),
                    r.occurrences,
                    f.iter().filter(|x| x.holes > 0).count()
                )
            };
            (t, msg, f)
        }
        Op::Simplify {
            ids,
            opts,
            max_volume_change,
        } => {
            let (t, f) = fasteners::simplify_parts(&text, &ids, &opts.full(), max_volume_change)?;
            let n: usize = f.iter().map(|x| x.holes).sum();
            let parts = f.iter().filter(|x| x.holes > 0).count();
            (t, format!("Removed {n} features in {parts} parts."), f)
        }
        Op::Boxes(ids) => {
            let (t, f) = fasteners::parts_to_boxes(&text, &ids)?;
            let n = f.iter().filter(|x| x.holes > 0).count();
            (t, format!("Replaced {n} parts by their bounding box."), f)
        }
    };
    Ok((load(Arc::new(new))?, msg, rep))
}

/// Soft colour from a name.
fn name_color(name: &str) -> Color32 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    let v = h.finish();
    let hue = (v % 360) as f32 / 360.0;
    let c = egui::ecolor::Hsva::new(hue, 0.25, 0.80, 1.0);
    Color32::from(c)
}

fn size_text(s: Option<[f64; 3]>) -> String {
    s.map(|s| format!("{:.1} × {:.1} × {:.1}", s[0], s[1], s[2]))
        .unwrap_or_else(|| "—".into())
}

impl StepEditor {
    pub fn open(path: PathBuf, ctx: &egui::Context) -> Self {
        let mut ed = StepEditor {
            path: path.clone(),
            cur: None,
            undo: Vec::new(),
            redo: Vec::new(),
            job: None,
            pending: None,
            status: None,
            report: Vec::new(),
            tris: Vec::new(),
            tri_body: Vec::new(),
            body_part: Vec::new(),
            bounds: ([0.0; 3], [1.0; 3]),
            vp: Viewport::default(),
            selected: HashSet::new(),
            hidden: HashSet::new(),
            tab: Tab::Parts,
            filter: String::new(),
            small_mm: 3.0,
            show_fasteners: true,
            fill_holes: true,
            max_hole: 12.0,
            s_hole: (true, 3.0),
            s_boss: (false, 3.0),
            s_fillet: (true, 1.0),
            s_chamfer: (true, 1.0),
            s_selected_only: false,
            s_min_size: 20.0,
            s_max_dv: 5.0,
            import_after_save: true,
        };
        let (tx, rx) = channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let r = std::fs::read_to_string(&path)
                .map_err(|e| format!("{}: {e}", path.display()))
                .and_then(|t| load(Arc::new(t)))
                .map(|l| (l, "Loaded.".to_string(), Vec::new()));
            let _ = tx.send(r);
            ctx2.request_repaint();
        });
        ed.job = Some((rx, "Reading the assembly…".into()));
        ed
    }

    fn start(&mut self, op: Op, label: &str, ctx: &egui::Context) {
        let Some(cur) = &self.cur else { return };
        let text = cur.text.clone();
        self.pending = Some((text.clone(), label.to_string(), true));
        let (tx, rx) = channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(run(text, op));
            ctx2.request_repaint();
        });
        self.job = Some((rx, format!("{label}…")));
        self.status = None;
    }

    /// Show another version of the file (undo / redo).
    fn reload(&mut self, text: Arc<String>, label: String, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load(text).map(|l| (l, label, Vec::new())));
            ctx2.request_repaint();
        });
        self.job = Some((rx, "Updating the view…".into()));
    }

    fn poll(&mut self) {
        let Some((rx, _)) = &self.job else { return };
        let Ok(r) = rx.try_recv() else { return };
        self.job = None;
        match r {
            Ok((l, msg, rep)) => {
                if let Some((prev, label, is_op)) = self.pending.take() {
                    if is_op {
                        self.undo.push((prev, label));
                        if self.undo.len() > HISTORY {
                            self.undo.remove(0);
                        }
                        self.redo.clear();
                    }
                }
                self.set_model(l);
                self.status = Some((true, msg));
                self.report = rep;
            }
            Err(e) => {
                self.pending = None;
                self.status = Some((false, e));
            }
        }
    }

    fn set_model(&mut self, l: Loaded) {
        let first = self.cur.is_none();
        // part id by name (instances share their product's name)
        let mut by_name: HashMap<&str, u64> = HashMap::new();
        for p in &l.scan.all_parts {
            by_name.entry(p.name.as_str()).or_insert(p.id);
        }
        self.tris.clear();
        self.tri_body.clear();
        self.body_part.clear();
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for (bi, b) in l.model.bodies.iter().enumerate() {
            self.body_part.push(by_name.get(b.name.as_str()).copied());
            for t in &b.tris {
                let t32 = t.map(|v| v.map(|x| x as f32));
                for v in &t32 {
                    for k in 0..3 {
                        lo[k] = lo[k].min(v[k]);
                        hi[k] = hi[k].max(v[k]);
                    }
                }
                self.tris.push(t32);
                self.tri_body.push(bi as u32);
            }
        }
        if lo[0].is_finite() {
            self.bounds = (lo, hi);
        }
        let ids: HashSet<u64> = l.scan.all_parts.iter().map(|p| p.id).collect();
        self.selected.retain(|i| ids.contains(i));
        self.hidden.retain(|i| ids.contains(i));
        if first {
            self.vp.needs_fit = true;
        }
        self.cur = Some(l);
    }

    fn fastener_ids(&self) -> HashSet<u64> {
        self.cur
            .as_ref()
            .map(|c| c.scan.candidates.iter().map(|x| x.id).collect())
            .unwrap_or_default()
    }

    fn toggle(&mut self, id: u64, additive: bool) {
        if additive {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
        } else if self.selected.len() == 1 && self.selected.contains(&id) {
            self.selected.clear();
        } else {
            self.selected.clear();
            self.selected.insert(id);
        }
    }

    // ------------------------------------------------------------- UI

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Action> {
        self.poll();
        let mut action = None;
        let mut open = true;
        let title = format!(
            "STEP editor — {}",
            self.path
                .file_name()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default()
        );
        egui::Window::new(title)
            .id(egui::Id::new("step-editor"))
            .open(&mut open)
            .default_size([1280.0, 780.0])
            .min_size([900.0, 500.0])
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                self.toolbar(ui, ctx, &mut action);
                ui.separator();
                if self.cur.is_none() {
                    if let Some((_, what)) = &self.job {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(what);
                        });
                    } else if let Some((_, e)) = &self.status {
                        ui.colored_label(Color32::from_rgb(230, 90, 80), e);
                    }
                    return;
                }
                egui::Panel::left("se-parts")
                    .resizable(true)
                    .default_size(340.0)
                    .min_size(240.0)
                    .show(ui, |ui| self.parts_panel(ui));
                egui::Panel::right("se-ops")
                    .resizable(true)
                    .default_size(300.0)
                    .min_size(250.0)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| self.ops_panel(ui, ctx));
                    });
                egui::CentralPanel::default().show(ui, |ui| self.view(ui));
            });
        if !open {
            return Some(Action::Close);
        }
        action
    }

    fn toolbar(&mut self, ui: &mut Ui, ctx: &egui::Context, action: &mut Option<Action>) {
        ui.horizontal(|ui| {
            let busy = self.job.is_some();
            let can_undo = !busy && !self.undo.is_empty();
            let undo_tip = self
                .undo
                .last()
                .map(|u| format!("Undo: {}", u.1))
                .unwrap_or_else(|| "Nothing to undo".into());
            if ui
                .add_enabled(can_undo, egui::Button::new("⟲ Undo"))
                .on_hover_text(undo_tip)
                .clicked()
            {
                if let (Some((prev, label)), Some(cur)) = (self.undo.pop(), &self.cur) {
                    self.redo.push((cur.text.clone(), label.clone()));
                    self.reload(prev, format!("Undone: {label}."), ctx);
                }
            }
            let can_redo = !busy && !self.redo.is_empty();
            if ui
                .add_enabled(can_redo, egui::Button::new("⟳ Redo"))
                .clicked()
            {
                if let (Some((next, label)), Some(cur)) = (self.redo.pop(), &self.cur) {
                    self.undo.push((cur.text.clone(), label.clone()));
                    self.reload(next, format!("Redone: {label}."), ctx);
                }
            }
            ui.separator();
            let ready = !busy && self.cur.is_some();
            if ui
                .add_enabled(ready, egui::Button::new("Save STEP…"))
                .on_hover_text(
                    "Save the edited assembly as a new STEP file (the original is not changed)",
                )
                .clicked()
            {
                if let Some(p) = self.save_dialog() {
                    if self.import_after_save {
                        *action = Some(Action::Import(p));
                    }
                }
            }
            ui.checkbox(
                &mut self.import_after_save,
                "then import into the thermal model",
            );
            ui.separator();
            if let Some(c) = &self.cur {
                ui.label(
                    RichText::new(format!(
                        "{} parts · {} bodies · {}k triangles · {:.1} MB",
                        c.scan.parts,
                        c.model.bodies.len(),
                        self.tris.len() / 1000,
                        c.text.len() as f64 / 1e6
                    ))
                    .weak(),
                );
            }
            if let Some((_, what)) = &self.job {
                ui.spinner();
                ui.label(what);
            }
        });
        if let Some((ok, msg)) = &self.status {
            let col = if *ok {
                Color32::from_rgb(120, 200, 120)
            } else {
                Color32::from_rgb(230, 90, 80)
            };
            ui.colored_label(col, msg);
        }
    }

    fn save_dialog(&mut self) -> Option<PathBuf> {
        let cur = self.cur.as_ref()?;
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "model".into());
        let ext = self
            .path
            .extension()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "stp".into());
        let mut d = rfd::FileDialog::new()
            .set_file_name(format!("{stem}_thermal.{ext}"))
            .add_filter("STEP", &["stp", "step"]);
        if let Some(dir) = self.path.parent() {
            d = d.set_directory(dir);
        }
        let out = d.save_file()?;
        if out == self.path {
            self.status = Some((
                false,
                "Choose a new file: the original is kept as it is.".into(),
            ));
            return None;
        }
        match std::fs::write(&out, cur.text.as_bytes()) {
            Ok(()) => {
                self.status = Some((true, format!("Saved {}.", out.display())));
                Some(out)
            }
            Err(e) => {
                self.status = Some((false, format!("{}: {e}", out.display())));
                None
            }
        }
    }

    fn parts_panel(&mut self, ui: &mut Ui) {
        let Some(cur) = self.cur.take() else { return };
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.tab,
                Tab::Parts,
                format!("Parts ({})", cur.scan.all_parts.len()),
            );
            ui.selectable_value(
                &mut self.tab,
                Tab::Fasteners,
                format!("Fasteners ({})", cur.scan.candidates.len()),
            );
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("filter by name")
                .desired_width(f32::INFINITY),
        );
        ui.label(
            RichText::new(format!(
                "{} selected · {} hidden — click: select, Ctrl+click: add",
                self.selected.len(),
                self.hidden.len()
            ))
            .small()
            .weak(),
        );
        let f = self.filter.to_lowercase();
        let ctrl = ui.input(|i| i.modifiers.command || i.modifiers.shift);
        egui::ScrollArea::vertical()
            .id_salt("se-list")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.tab {
                Tab::Parts => {
                    for p in &cur.scan.all_parts {
                        if !f.is_empty()
                            && !p.name.to_lowercase().contains(&f)
                            && !p.parent.to_lowercase().contains(&f)
                        {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            let mut vis = !self.hidden.contains(&p.id);
                            if ui
                                .checkbox(&mut vis, "")
                                .on_hover_text("Show / hide in the 3D view")
                                .changed()
                            {
                                if vis {
                                    self.hidden.remove(&p.id);
                                } else {
                                    self.hidden.insert(p.id);
                                }
                            }
                            let sel = self.selected.contains(&p.id);
                            let label = if p.assembly {
                                format!("{} (assembly)", p.name)
                            } else if p.pcb {
                                format!("{} (PCB, kept)", p.name)
                            } else {
                                p.name.clone()
                            };
                            let r = ui.selectable_label(sel, label).on_hover_text(format!(
                                "in {}\n×{} · {} mm",
                                if p.parent.is_empty() {
                                    "—"
                                } else {
                                    &p.parent
                                },
                                p.instances,
                                size_text(p.size_mm)
                            ));
                            if r.clicked() {
                                self.toggle(p.id, ctrl);
                            }
                            ui.label(RichText::new(format!("×{}", p.instances)).weak().small());
                        });
                    }
                }
                Tab::Fasteners => {
                    for c in &cur.scan.candidates {
                        if !f.is_empty() && !c.name.to_lowercase().contains(&f) {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            let sel = self.selected.contains(&c.id);
                            let col = match c.kind {
                                Kind::Screw => Color32::from_rgb(120, 170, 255),
                                Kind::Washer => Color32::from_rgb(140, 210, 140),
                                Kind::Nut => Color32::from_rgb(230, 190, 90),
                                Kind::Standoff => Color32::from_rgb(200, 140, 220),
                                _ => Color32::from_rgb(200, 200, 200),
                            };
                            ui.colored_label(col, format!("{:>3.0}%", c.score * 100.0));
                            let r = ui.selectable_label(sel, &c.name).on_hover_text(format!(
                                "{} · ×{} · {} mm\n{}",
                                c.kind.label(),
                                c.instances,
                                size_text(c.size_mm),
                                c.reasons.join("\n")
                            ));
                            if r.clicked() {
                                self.toggle(c.id, true);
                            }
                            if c.suggested {
                                ui.label(RichText::new("suggested").small().weak());
                            }
                        });
                    }
                    if cur.scan.candidates.is_empty() {
                        ui.label("No fasteners found.");
                    }
                }
            });
        self.cur = Some(cur);
    }

    fn ops_panel(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let busy = self.job.is_some();
        let n = self.selected.len();
        ui.heading("Selection");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Suggested fasteners").clicked() {
                if let Some(c) = &self.cur {
                    self.selected.extend(
                        c.scan
                            .candidates
                            .iter()
                            .filter(|x| x.suggested)
                            .map(|x| x.id),
                    );
                }
            }
            if ui.button("All fasteners").clicked() {
                let f = self.fastener_ids();
                self.selected.extend(f);
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Smaller than").clicked() {
                if let Some(c) = &self.cur {
                    let lim = self.small_mm;
                    self.selected.extend(
                        c.scan
                            .all_parts
                            .iter()
                            .filter(|p| p.size_mm.is_some_and(|s| s[2] < lim))
                            .map(|p| p.id),
                    );
                }
            }
            ui.add(
                egui::DragValue::new(&mut self.small_mm)
                    .range(0.1..=500.0)
                    .speed(0.1)
                    .suffix(" mm"),
            );
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Invert").clicked() {
                if let Some(c) = &self.cur {
                    let all: HashSet<u64> = c
                        .scan
                        .all_parts
                        .iter()
                        .filter(|p| !p.assembly)
                        .map(|p| p.id)
                        .collect();
                    self.selected = all.difference(&self.selected).copied().collect();
                }
            }
            if ui.button("Clear").clicked() {
                self.selected.clear();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(n > 0, egui::Button::new("Hide selected"))
                .clicked()
            {
                self.hidden.extend(self.selected.iter().copied());
            }
            if ui
                .add_enabled(n > 0, egui::Button::new("Show only selected"))
                .clicked()
            {
                if let Some(c) = &self.cur {
                    self.hidden = c
                        .scan
                        .all_parts
                        .iter()
                        .map(|p| p.id)
                        .filter(|i| !self.selected.contains(i))
                        .collect();
                }
            }
            if ui.button("Show all").clicked() {
                self.hidden.clear();
            }
        });
        ui.checkbox(&mut self.show_fasteners, "Colour the fasteners in the view");

        ui.separator();
        ui.heading("Remove");
        ui.checkbox(&mut self.fill_holes, "Close the holes of removed fasteners").on_hover_text(
            "Holes the removed screws, washers and nuts went through are filled with the solid of \
             the part they are in: same material, same thickness and outline.",
        );
        ui.add_enabled(
            self.fill_holes,
            egui::DragValue::new(&mut self.max_hole)
                .range(1.0..=50.0)
                .speed(0.1)
                .prefix("holes up to Ø ")
                .suffix(" mm"),
        );
        if ui
            .add_enabled(
                !busy && n > 0,
                egui::Button::new(format!("Remove {n} selected parts")),
            )
            .clicked()
        {
            let fasts = self.fastener_ids();
            let ids: Vec<u64> = self.selected.iter().copied().collect();
            let fill: Vec<u64> = if self.fill_holes {
                ids.iter().copied().filter(|i| fasts.contains(i)).collect()
            } else {
                Vec::new()
            };
            let label = format!("remove {} parts", ids.len());
            self.start(
                Op::Remove {
                    ids,
                    fill,
                    max_hole: self.max_hole,
                },
                &label,
                ctx,
            );
            self.selected.clear();
        }

        ui.separator();
        ui.heading("Simplify for thermal analysis");
        ui.label(
            RichText::new("Remove small features; each part keeps its outline and material.")
                .small()
                .weak(),
        );
        let row = |ui: &mut Ui, on: &mut (bool, f64), label: &str| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut on.0, label);
                ui.add_enabled(
                    on.0,
                    egui::DragValue::new(&mut on.1)
                        .range(0.05..=50.0)
                        .speed(0.05)
                        .suffix(" mm"),
                );
            });
        };
        row(ui, &mut self.s_hole, "Holes up to Ø");
        row(ui, &mut self.s_boss, "Bosses / pins up to Ø");
        row(ui, &mut self.s_fillet, "Fillets up to R");
        row(ui, &mut self.s_chamfer, "Chamfers up to");
        ui.horizontal(|ui| {
            ui.label("Max volume change per part");
            ui.add(
                egui::DragValue::new(&mut self.s_max_dv)
                    .range(0.1..=50.0)
                    .speed(0.1)
                    .suffix(" %"),
            );
        });
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.s_selected_only, false, "parts larger than");
            ui.add_enabled(
                !self.s_selected_only,
                egui::DragValue::new(&mut self.s_min_size)
                    .range(0.0..=1000.0)
                    .speed(0.5)
                    .suffix(" mm"),
            )
            .on_hover_text(
                "Small parts (component bodies, pins) do not matter for the enclosure \
                 and make a full pass slow; 0 = every part",
            );
        });
        ui.radio_value(
            &mut self.s_selected_only,
            true,
            format!("the {n} selected parts"),
        );
        let any_feat = self.s_hole.0 || self.s_boss.0 || self.s_fillet.0 || self.s_chamfer.0;
        let scope_ok = !self.s_selected_only || n > 0;
        if ui
            .add_enabled(!busy && any_feat && scope_ok, egui::Button::new("Simplify"))
            .on_hover_text("Can take a few minutes on a large assembly")
            .clicked()
        {
            let pick = |o: (bool, f64)| o.0.then_some(o.1);
            let opts = DefeatureOptionsLite {
                hole: pick(self.s_hole),
                boss: pick(self.s_boss),
                fillet: pick(self.s_fillet),
                chamfer: pick(self.s_chamfer),
            };
            let ids: Vec<u64> = if self.s_selected_only {
                self.selected.iter().copied().collect()
            } else if self.s_min_size > 0.0 {
                let lim = self.s_min_size;
                self.cur
                    .as_ref()
                    .map(|c| {
                        c.scan
                            .all_parts
                            .iter()
                            .filter(|p| !p.assembly && p.size_mm.is_some_and(|s| s[2] >= lim))
                            .map(|p| p.id)
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if ids.is_empty() && (self.s_selected_only || self.s_min_size > 0.0) {
                self.status = Some((false, "No part in the chosen scope.".into()));
                return;
            }
            self.start(
                Op::Simplify {
                    ids,
                    opts,
                    max_volume_change: self.s_max_dv / 100.0,
                },
                "simplify",
                ctx,
            );
        }
        if ui
            .add_enabled(
                !busy && n > 0,
                egui::Button::new(format!("Replace {n} selected by their box")),
            )
            .on_hover_text(
                "A connector, relay or coil becomes a solid block of the same size (its own frame)",
            )
            .clicked()
        {
            let ids: Vec<u64> = self.selected.iter().copied().collect();
            self.start(Op::Boxes(ids), "replace by boxes", ctx);
        }

        if !self.report.is_empty() {
            ui.separator();
            egui::CollapsingHeader::new(format!("Last operation: {} parts", self.report.len()))
                .id_salt("se-report")
                .default_open(true)
                .show(ui, |ui| {
                    for f in &self.report {
                        let mut t = format!("{}: {} done", f.part, f.holes);
                        if f.volume_added_mm3.abs() > 0.05 {
                            t += &format!(" ({:+.1} mm³)", f.volume_added_mm3);
                        }
                        if f.skipped > 0 {
                            t += &format!(", {} left", f.skipped);
                        }
                        if !f.note.is_empty() {
                            t += &format!(" — {}", f.note);
                        }
                        ui.label(RichText::new(t).small());
                    }
                });
        }
    }

    fn view(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            for (l, p) in [
                ("Iso", Preset::Iso),
                ("Top", Preset::Top),
                ("Front", Preset::Front),
                ("Right", Preset::Right),
            ] {
                if ui.small_button(l).clicked() {
                    self.vp.preset(p);
                }
            }
            if ui.small_button("Fit").clicked() {
                self.vp.needs_fit = true;
            }
            ui.label(
                RichText::new("drag: rotate · right-drag: pan · wheel: zoom · click: select · Ctrl+click: add")
                    .small()
                    .weak(),
            );
        });
        let frame = self.vp.begin(ui, self.bounds);
        let fasts: HashSet<u64> = if self.show_fasteners {
            self.cur
                .as_ref()
                .map(|c| {
                    c.scan
                        .candidates
                        .iter()
                        .filter(|x| x.suggested)
                        .map(|x| x.id)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        let names: Vec<&str> = self
            .cur
            .as_ref()
            .map(|c| c.model.bodies.iter().map(|b| b.name.as_str()).collect())
            .unwrap_or_default();
        let color = |bi: u32| -> Option<Color32> {
            let part = self.body_part.get(bi as usize).copied().flatten();
            if part.is_some_and(|p| self.hidden.contains(&p)) {
                return None;
            }
            if part.is_some_and(|p| self.selected.contains(&p)) {
                return Some(Color32::from_rgb(255, 160, 40));
            }
            if part.is_some_and(|p| fasts.contains(&p)) {
                return Some(Color32::from_rgb(90, 150, 255));
            }
            Some(name_color(names.get(bi as usize).copied().unwrap_or("")))
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.tris.len().hash(&mut h);
        if let Some(c) = &self.cur {
            c.text.len().hash(&mut h);
        }
        let mut v: Vec<u64> = self.selected.iter().copied().collect();
        v.sort_unstable();
        v.hash(&mut h);
        let mut v: Vec<u64> = self.hidden.iter().copied().collect();
        v.sort_unstable();
        v.hash(&mut h);
        self.show_fasteners.hash(&mut h);
        let bg = if ui.visuals().dark_mode {
            Color32::from_rgb(30, 33, 38)
        } else {
            Color32::from_rgb(236, 238, 242)
        };
        self.vp.render_tris(
            ui,
            &frame,
            &self.tris,
            &self.tri_body,
            &color,
            h.finish(),
            bg,
        );
        // hover name and click selection
        if let Some(p) = frame.response.hover_pos() {
            if let Some(bi) = self.vp.pick_opaque(frame.rect, p) {
                if let Some(name) = names.get(bi) {
                    frame.response.clone().on_hover_text_at_pointer(*name);
                }
                if frame.response.clicked() {
                    let ctrl = ui.input(|i| i.modifiers.command || i.modifiers.shift);
                    if let Some(id) = self.body_part.get(bi).copied().flatten() {
                        self.toggle(id, ctrl);
                    }
                }
            } else if frame.response.clicked() && !ui.input(|i| i.modifiers.command) {
                self.selected.clear();
            }
        }
        self.vp.draw_axes(ui, frame.rect);
    }
}
