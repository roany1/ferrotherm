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

/// A choice in the right-click menu of a part.
#[derive(Clone, Copy, PartialEq)]
enum MenuAction {
    SelectOnly,
    AddToSelection,
    SelectIdentical,
    SelectGroup,
    Hide,
    Isolate,
    ShowAll,
    ToggleProtect,
    Remove,
    RemoveIdentical,
    CloseHoles,
    Simplify,
    ToBox,
    ZoomTo,
}

/// What the right-click menu shows about a part.
struct MenuInfo {
    id: u64,
    name: String,
    parent: String,
    instances: usize,
    size: Option<[f64; 3]>,
    volume: Option<f64>,
    pcb: bool,
    fastener: Option<String>,
    protected: bool,
    /// Parts the actions apply to (the selection when the part is in it).
    targets: usize,
}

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
    /// Progress of the running operation (fraction, what).
    prog: Arc<std::sync::Mutex<(f32, String)>>,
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
    /// Never removed, simplified or boxed.
    protected: HashSet<u64>,
    /// Parts whose solid was changed by an operation (by name).
    modified: HashSet<String>,
    /// Part under the pointer when the 3D menu was opened.
    menu_part: Option<u64>,
    /// Camera target box requested by "Zoom to".
    zoom_to: Option<([f32; 3], [f32; 3])>,
    min_volume: f64,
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

/// The right-click menu of a part; returns the choice.
fn part_menu(ui: &mut Ui, m: &MenuInfo) -> Option<MenuAction> {
    let mut out = None;
    ui.label(RichText::new(&m.name).strong());
    let mut info = format!("×{} · {} mm", m.instances, size_text(m.size));
    if let Some(v) = m.volume {
        info += &format!(" · {v:.0} mm³");
    }
    ui.label(RichText::new(info).small().weak());
    if !m.parent.is_empty() {
        ui.label(RichText::new(format!("in {}", m.parent)).small().weak());
    }
    if let Some(f) = &m.fastener {
        ui.label(RichText::new(format!("fastener: {f}")).small());
    }
    if m.pcb {
        ui.label(RichText::new("PCB: geometry kept as it is").small());
    }
    if m.protected {
        ui.label(
            RichText::new("protected")
                .small()
                .color(Color32::from_rgb(120, 200, 120)),
        );
    }
    let n = if m.targets > 1 {
        format!(" ({} selected)", m.targets)
    } else {
        String::new()
    };
    ui.separator();
    let mut item = |ui: &mut Ui, label: &str, a: MenuAction, enabled: bool| {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            out = Some(a);
            ui.close();
        }
    };
    item(ui, "Select only this", MenuAction::SelectOnly, true);
    item(ui, "Add to selection", MenuAction::AddToSelection, true);
    item(
        ui,
        "Select identical parts (same size)",
        MenuAction::SelectIdentical,
        true,
    );
    item(
        ui,
        "Select parts of the same assembly",
        MenuAction::SelectGroup,
        true,
    );
    ui.separator();
    item(ui, &format!("Zoom to{n}"), MenuAction::ZoomTo, true);
    item(ui, &format!("Hide{n}"), MenuAction::Hide, true);
    item(ui, &format!("Show only this{n}"), MenuAction::Isolate, true);
    item(ui, "Show all", MenuAction::ShowAll, true);
    ui.separator();
    let prot = if m.protected {
        "Unprotect"
    } else {
        "Protect (never remove or change)"
    };
    item(ui, &format!("{prot}{n}"), MenuAction::ToggleProtect, true);
    let free = !m.protected;
    item(ui, &format!("Remove{n}"), MenuAction::Remove, free);
    item(
        ui,
        "Remove all identical parts",
        MenuAction::RemoveIdentical,
        free,
    );
    let geo = free && !m.pcb;
    item(ui, &format!("Close holes{n}"), MenuAction::CloseHoles, geo);
    item(
        ui,
        &format!("Simplify (current settings){n}"),
        MenuAction::Simplify,
        geo,
    );
    item(
        ui,
        &format!("Replace by bounding box{n}"),
        MenuAction::ToBox,
        geo,
    );
    let _ = m.id;
    out
}

impl StepEditor {
    pub fn open(path: PathBuf, ctx: &egui::Context) -> Self {
        let mut ed = StepEditor {
            path: path.clone(),
            cur: None,
            undo: Vec::new(),
            redo: Vec::new(),
            job: None,
            prog: Arc::new(std::sync::Mutex::new((0.0, String::new()))),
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
            protected: HashSet::new(),
            modified: HashSet::new(),
            menu_part: None,
            zoom_to: None,
            min_volume: 50.0,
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
        let prog = self.prog.clone();
        if let Ok(mut p) = prog.lock() {
            *p = (0.0, String::new());
        }
        std::thread::spawn(move || {
            let ctx3 = ctx2.clone();
            ferrotherm_io::holefill::set_progress(Some(Arc::new(move |f, w| {
                if let Ok(mut p) = prog.lock() {
                    *p = (f, w.to_string());
                }
                ctx3.request_repaint();
            })));
            let _ = tx.send(run(text, op));
            ferrotherm_io::holefill::set_progress(None);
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
                for f in &rep {
                    if f.holes > 0 {
                        self.modified.insert(f.part.clone());
                    }
                }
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

    /// Information for the right-click menu of a part.
    fn menu_info(&self, id: u64) -> Option<MenuInfo> {
        let c = self.cur.as_ref()?;
        let p = c.scan.all_parts.iter().find(|p| p.id == id)?;
        let vols: Vec<f64> = c
            .model
            .bodies
            .iter()
            .filter(|b| b.name == p.name && !b.bbox_only)
            .map(|b| b.volume().abs())
            .collect();
        let volume = (!vols.is_empty()).then(|| vols.iter().sum::<f64>() / vols.len() as f64);
        let fastener = c.scan.candidates.iter().find(|x| x.id == id).map(|x| {
            format!(
                "{} {:.0}%{}",
                x.kind.label(),
                x.score * 100.0,
                if x.suggested { " (suggested)" } else { "" }
            )
        });
        let targets = if self.selected.contains(&id) {
            self.selected.len()
        } else {
            1
        };
        Some(MenuInfo {
            id,
            name: p.name.clone(),
            parent: p.parent.clone(),
            instances: p.instances,
            size: p.size_mm,
            volume,
            pcb: p.pcb,
            fastener,
            protected: self.protected.contains(&id),
            targets,
        })
    }

    /// Parts an action on `id` applies to: the selection when `id` is in it.
    fn targets(&self, id: u64) -> Vec<u64> {
        if self.selected.contains(&id) {
            self.selected.iter().copied().collect()
        } else {
            vec![id]
        }
    }

    /// Ids without the protected parts.
    fn unprotected(&self, ids: impl IntoIterator<Item = u64>) -> Vec<u64> {
        ids.into_iter()
            .filter(|i| !self.protected.contains(i))
            .collect()
    }

    fn remove_ids(&mut self, ids: Vec<u64>, ctx: &egui::Context) {
        let ids = self.unprotected(ids);
        if ids.is_empty() {
            self.status = Some((
                false,
                "Nothing to remove (protected parts are kept).".into(),
            ));
            return;
        }
        let fasts = self.fastener_ids();
        let fill: Vec<u64> = if self.fill_holes {
            ids.iter().copied().filter(|i| fasts.contains(i)).collect()
        } else {
            Vec::new()
        };
        let label = format!("remove {} parts", ids.len());
        for i in &ids {
            self.selected.remove(i);
        }
        self.start(
            Op::Remove {
                ids,
                fill,
                max_hole: self.max_hole,
            },
            &label,
            ctx,
        );
    }

    fn simplify_opts(&self) -> DefeatureOptionsLite {
        let pick = |o: (bool, f64)| o.0.then_some(o.1);
        DefeatureOptionsLite {
            hole: pick(self.s_hole),
            boss: pick(self.s_boss),
            fillet: pick(self.s_fillet),
            chamfer: pick(self.s_chamfer),
        }
    }

    /// Carry out a right-click menu choice on part `id`.
    fn apply_menu(&mut self, id: u64, a: MenuAction, ctx: &egui::Context) {
        let Some(cur) = &self.cur else { return };
        let part = cur.scan.all_parts.iter().find(|p| p.id == id).cloned();
        match a {
            MenuAction::SelectOnly => {
                self.selected.clear();
                self.selected.insert(id);
            }
            MenuAction::AddToSelection => {
                self.selected.insert(id);
            }
            MenuAction::SelectIdentical | MenuAction::RemoveIdentical => {
                let Some(p) = part else { return };
                let same = |q: &fasteners::PartInfo| -> bool {
                    !q.assembly
                        && match (p.size_mm, q.size_mm) {
                            (Some(a), Some(b)) => {
                                (0..3).all(|k| (a[k] - b[k]).abs() <= 0.01 * a[k].max(0.1))
                            }
                            _ => q.name == p.name,
                        }
                };
                let ids: Vec<u64> = cur
                    .scan
                    .all_parts
                    .iter()
                    .filter(|q| same(q))
                    .map(|q| q.id)
                    .collect();
                if a == MenuAction::SelectIdentical {
                    self.selected.extend(ids);
                } else {
                    self.remove_ids(ids, ctx);
                }
            }
            MenuAction::SelectGroup => {
                let Some(p) = part else { return };
                let ids: Vec<u64> = cur
                    .scan
                    .all_parts
                    .iter()
                    .filter(|q| q.parent == p.parent && !q.assembly)
                    .map(|q| q.id)
                    .collect();
                self.selected.extend(ids);
            }
            MenuAction::Hide => {
                let t = self.targets(id);
                self.hidden.extend(t);
            }
            MenuAction::Isolate => {
                let keep: HashSet<u64> = self.targets(id).into_iter().collect();
                self.hidden = cur
                    .scan
                    .all_parts
                    .iter()
                    .map(|p| p.id)
                    .filter(|i| !keep.contains(i))
                    .collect();
            }
            MenuAction::ShowAll => self.hidden.clear(),
            MenuAction::ToggleProtect => {
                let t = self.targets(id);
                if self.protected.contains(&id) {
                    for i in t {
                        self.protected.remove(&i);
                    }
                } else {
                    self.protected.extend(t);
                }
            }
            MenuAction::Remove => {
                let t = self.targets(id);
                self.remove_ids(t, ctx);
            }
            MenuAction::CloseHoles | MenuAction::Simplify => {
                let ids = self.unprotected(self.targets(id));
                if ids.is_empty() {
                    return;
                }
                let mut opts = self.simplify_opts();
                if a == MenuAction::CloseHoles {
                    opts = DefeatureOptionsLite {
                        hole: Some(if self.s_hole.0 {
                            self.s_hole.1
                        } else {
                            self.max_hole
                        }),
                        boss: None,
                        fillet: None,
                        chamfer: None,
                    };
                }
                let label = if a == MenuAction::CloseHoles {
                    "close holes"
                } else {
                    "simplify"
                };
                self.start(
                    Op::Simplify {
                        ids,
                        opts,
                        max_volume_change: self.s_max_dv / 100.0,
                    },
                    label,
                    ctx,
                );
            }
            MenuAction::ToBox => {
                let ids = self.unprotected(self.targets(id));
                if !ids.is_empty() {
                    self.start(Op::Boxes(ids), "replace by boxes", ctx);
                }
            }
            MenuAction::ZoomTo => {
                let names: HashSet<String> = self
                    .targets(id)
                    .iter()
                    .filter_map(|i| {
                        cur.scan
                            .all_parts
                            .iter()
                            .find(|p| p.id == *i)
                            .map(|p| p.name.clone())
                    })
                    .collect();
                let mut lo = [f32::INFINITY; 3];
                let mut hi = [f32::NEG_INFINITY; 3];
                for b in cur.model.bodies.iter().filter(|b| names.contains(&b.name)) {
                    for k in 0..3 {
                        lo[k] = lo[k].min(b.min[k] as f32);
                        hi[k] = hi[k].max(b.max[k] as f32);
                    }
                }
                if lo[0].is_finite() {
                    self.zoom_to = Some((lo, hi));
                }
            }
        }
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
                let (f, w) = self.prog.lock().map(|p| p.clone()).unwrap_or_default();
                if !w.is_empty() {
                    ui.add(
                        egui::ProgressBar::new(f)
                            .desired_width(160.0)
                            .show_percentage(),
                    );
                    ui.label(RichText::new(w).small().weak());
                }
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
        // menu information for every part (cheap; the menu needs it while
        // the list borrows the scan)
        let ids: Vec<u64> = self
            .cur
            .as_ref()
            .map(|c| c.scan.all_parts.iter().map(|p| p.id).collect())
            .unwrap_or_default();
        let menu_infos: HashMap<u64, MenuInfo> = ids
            .into_iter()
            .filter_map(|i| self.menu_info(i).map(|m| (i, m)))
            .collect();
        let mut menu_pick: Option<(u64, MenuAction)> = None;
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
                            if let Some(m) = menu_infos.get(&p.id) {
                                r.context_menu(|ui| {
                                    if let Some(a) = part_menu(ui, m) {
                                        menu_pick = Some((p.id, a));
                                    }
                                });
                            }
                            if self.protected.contains(&p.id) {
                                ui.label(
                                    RichText::new("protected")
                                        .small()
                                        .color(Color32::from_rgb(120, 200, 120)),
                                );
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
                            if let Some(m) = menu_infos.get(&c.id) {
                                r.context_menu(|ui| {
                                    if let Some(a) = part_menu(ui, m) {
                                        menu_pick = Some((c.id, a));
                                    }
                                });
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
        if let Some((id, a)) = menu_pick {
            let ctx = ui.ctx().clone();
            self.apply_menu(id, a, &ctx);
        }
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
        ui.horizontal(|ui| {
            if ui.button("Volume below").clicked() {
                if let Some(c) = &self.cur {
                    let lim = self.min_volume;
                    let mut vol: HashMap<&str, f64> = HashMap::new();
                    for b in c.model.bodies.iter().filter(|b| !b.bbox_only) {
                        vol.entry(b.name.as_str()).or_insert(b.volume().abs());
                    }
                    self.selected.extend(
                        c.scan
                            .all_parts
                            .iter()
                            .filter(|p| {
                                !p.assembly && vol.get(p.name.as_str()).is_some_and(|v| *v < lim)
                            })
                            .map(|p| p.id),
                    );
                }
            }
            ui.add(
                egui::DragValue::new(&mut self.min_volume)
                    .range(0.0..=1e9)
                    .speed(1.0)
                    .suffix(" mm³"),
            );
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Matching the filter")
                .on_hover_text("Select every part whose name contains the filter text")
                .clicked()
            {
                if let Some(c) = &self.cur {
                    let f = self.filter.to_lowercase();
                    if !f.is_empty() {
                        self.selected.extend(
                            c.scan
                                .all_parts
                                .iter()
                                .filter(|p| p.name.to_lowercase().contains(&f))
                                .map(|p| p.id),
                        );
                    }
                }
            }
            if ui.button("Hidden ones").clicked() {
                let h = self.hidden.clone();
                self.selected.extend(h);
            }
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
            let ids: Vec<u64> = self.selected.iter().copied().collect();
            self.remove_ids(ids, ctx);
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
            let opts = self.simplify_opts();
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
            } else if !self.protected.is_empty() {
                // every part but the protected ones
                self.cur
                    .as_ref()
                    .map(|c| {
                        c.scan
                            .all_parts
                            .iter()
                            .filter(|p| !p.assembly)
                            .map(|p| p.id)
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let scoped =
                self.s_selected_only || self.s_min_size > 0.0 || !self.protected.is_empty();
            let ids = self.unprotected(ids);
            if ids.is_empty() && scoped {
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
            let ids = self.unprotected(self.selected.iter().copied());
            if !ids.is_empty() {
                self.start(Op::Boxes(ids), "replace by boxes", ctx);
            }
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
            for (c, l) in [
                (Color32::from_rgb(255, 160, 40), "selected"),
                (Color32::from_rgb(90, 150, 255), "fastener"),
                (Color32::from_rgb(110, 200, 120), "protected"),
                (Color32::from_rgb(175, 140, 235), "modified"),
            ] {
                ui.colored_label(c, "■");
                ui.label(RichText::new(l).small());
            }
            ui.label(
                RichText::new("drag: rotate · right-drag: pan · wheel: zoom · click: select · Ctrl+click: add · right-click: menu")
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
        let names: Vec<String> = self
            .cur
            .as_ref()
            .map(|c| c.model.bodies.iter().map(|b| b.name.clone()).collect())
            .unwrap_or_default();
        let color = |bi: u32| -> Option<Color32> {
            let part = self.body_part.get(bi as usize).copied().flatten();
            if part.is_some_and(|p| self.hidden.contains(&p)) {
                return None;
            }
            if part.is_some_and(|p| self.selected.contains(&p)) {
                return Some(Color32::from_rgb(255, 160, 40));
            }
            if part.is_some_and(|p| self.protected.contains(&p)) {
                return Some(Color32::from_rgb(110, 200, 120));
            }
            if part.is_some_and(|p| fasts.contains(&p)) {
                return Some(Color32::from_rgb(90, 150, 255));
            }
            if names
                .get(bi as usize)
                .is_some_and(|n| self.modified.contains(n))
            {
                return Some(Color32::from_rgb(175, 140, 235));
            }
            Some(name_color(
                names.get(bi as usize).map(String::as_str).unwrap_or(""),
            ))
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
        let mut v: Vec<u64> = self.protected.iter().copied().collect();
        v.sort_unstable();
        v.hash(&mut h);
        let mut v: Vec<&String> = self.modified.iter().collect();
        v.sort_unstable();
        v.hash(&mut h);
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
        if let Some(z) = self.zoom_to.take() {
            self.vp.cam.fit(z.0, z.1, frame.rect);
        }
        // right-click: remember the part under the pointer for the menu
        if frame.response.secondary_clicked() {
            self.menu_part = frame
                .response
                .interact_pointer_pos()
                .and_then(|p| self.vp.pick_opaque(frame.rect, p))
                .and_then(|bi| self.body_part.get(bi).copied().flatten());
        }
        let info = self.menu_part.and_then(|id| self.menu_info(id));
        let mut pick: Option<(u64, MenuAction)> = None;
        let mut empty_pick: Option<u8> = None;
        frame.response.context_menu(|ui| match &info {
            Some(m) => {
                if let Some(a) = part_menu(ui, m) {
                    pick = Some((m.id, a));
                }
            }
            None => {
                if ui.button("Show all").clicked() {
                    empty_pick = Some(0);
                    ui.close();
                }
                if ui.button("Clear selection").clicked() {
                    empty_pick = Some(1);
                    ui.close();
                }
                if ui.button("Fit view").clicked() {
                    empty_pick = Some(2);
                    ui.close();
                }
            }
        });
        match empty_pick {
            Some(0) => self.hidden.clear(),
            Some(1) => self.selected.clear(),
            Some(2) => self.vp.needs_fit = true,
            _ => {}
        }
        if let Some((id, a)) = pick {
            let ctx = ui.ctx().clone();
            self.apply_menu(id, a, &ctx);
        }
        // hover name and click selection
        if let Some(p) = frame.response.hover_pos() {
            if let Some(bi) = self.vp.pick_opaque(frame.rect, p) {
                if let Some(name) = names.get(bi) {
                    frame
                        .response
                        .clone()
                        .on_hover_text_at_pointer(name.as_str());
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
