// FerroTherm — Copyright (c) 2026 Roany Romano
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Change the solids of some parts of a STEP assembly with OpenCascade, for
//! [`crate::fasteners`] to splice back into the original file:
//!
//! * [`fill_holes`]: close the holes the removed fasteners went through;
//! * [`simplify`]: remove small holes, bosses, fillets and chamfers;
//! * [`to_boxes`]: replace parts by their bounding box.
//!
//! Features are removed with `BRepAlgoAPI_Defeaturing`: the faces around a
//! feature are extended over it, so a hole is filled with the part's own
//! solid — same body, hence same material — and a plate keeps its thickness
//! and outline. Every result is checked: it must be a valid solid, no larger
//! than the original part, and the volume may change only by a bounded
//! amount; a feature failing the check is left as it was.
//!
//! The new solids are returned as small STEP texts (one solid each, in the
//! file's length unit), keyed by part name.

use crate::defeature::{
    analyse, e, flatten, handle, healthy, DefeatureOptions, Instance, Kind, ID, M34, V,
};
use crate::occt;
use occt_wasm::{DocumentHandle, OcctKernel, ShapeHandle};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

/// What was done to one part definition.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HoleFill {
    pub part: String,
    /// Features removed (holes, fillets…); 1 for a part replaced by its box.
    pub holes: usize,
    /// Features found but not removable (the part keeps them).
    pub skipped: usize,
    pub volume_added_mm3: f64,
    pub note: String,
}

/// Inverse of a 3×4 affine transform.
fn inverse(m: &M34) -> M34 {
    let a = [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]];
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    let d = if det.abs() < 1e-12 { 1.0 } else { det };
    let inv = [
        [
            (a[1][1] * a[2][2] - a[1][2] * a[2][1]) / d,
            (a[0][2] * a[2][1] - a[0][1] * a[2][2]) / d,
            (a[0][1] * a[1][2] - a[0][2] * a[1][1]) / d,
        ],
        [
            (a[1][2] * a[2][0] - a[1][0] * a[2][2]) / d,
            (a[0][0] * a[2][2] - a[0][2] * a[2][0]) / d,
            (a[0][2] * a[1][0] - a[0][0] * a[1][2]) / d,
        ],
        [
            (a[1][0] * a[2][1] - a[1][1] * a[2][0]) / d,
            (a[0][1] * a[2][0] - a[0][0] * a[2][1]) / d,
            (a[0][0] * a[1][1] - a[0][1] * a[1][0]) / d,
        ],
    ];
    let t = [m[3], m[7], m[11]];
    let mut r = [0.0; 12];
    for i in 0..3 {
        for j in 0..3 {
            r[4 * i + j] = inv[i][j];
        }
        r[4 * i + 3] = -(inv[i][0] * t[0] + inv[i][1] * t[1] + inv[i][2] * t[2]);
    }
    r
}

fn apply(m: &M34, p: V) -> V {
    [0, 1, 2].map(|i| m[4 * i] * p[0] + m[4 * i + 1] * p[1] + m[4 * i + 2] * p[2] + m[4 * i + 3])
}

type Bx = (V, V);

fn shape_box(k: &mut OcctKernel, s: ShapeHandle) -> Option<Bx> {
    let bb = k.get_bounding_box(s, false).ok()?;
    Some((
        [bb.min.x, bb.min.y, bb.min.z],
        [bb.max.x, bb.max.y, bb.max.z],
    ))
}

fn placed_box(k: &mut OcctKernel, i: &Instance) -> Option<Bx> {
    let s = handle(i.proto);
    let placed = if i.xf == ID {
        s
    } else {
        k.transform(s, &i.xf).ok()?
    };
    shape_box(k, placed)
}

/// Axis-aligned box of a box after a transform (the 8 corners).
fn transform_box(m: &M34, b: &Bx) -> Bx {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for c in 0..8 {
        let p = [
            if c & 1 == 0 { b.0[0] } else { b.1[0] },
            if c & 2 == 0 { b.0[1] } else { b.1[1] },
            if c & 4 == 0 { b.0[2] } else { b.1[2] },
        ];
        let q = apply(m, p);
        for k in 0..3 {
            lo[k] = lo[k].min(q[k]);
            hi[k] = hi[k].max(q[k]);
        }
    }
    (lo, hi)
}

fn overlap(a: &Bx, b: &Bx, m: f64) -> bool {
    (0..3).all(|k| a.0[k] - m <= b.1[k] && b.0[k] - m <= a.1[k])
}

/// Does the line p + t·d cross the box (enlarged by m)?
fn line_hits_box(p: V, d: V, b: &Bx, m: f64) -> bool {
    let (mut t0, mut t1) = (f64::NEG_INFINITY, f64::INFINITY);
    for k in 0..3 {
        let (lo, hi) = (b.0[k] - m, b.1[k] + m);
        if d[k].abs() < 1e-12 {
            if p[k] < lo || p[k] > hi {
                return false;
            }
        } else {
            let (a, c) = ((lo - p[k]) / d[k], (hi - p[k]) / d[k]);
            t0 = t0.max(a.min(c));
            t1 = t1.min(a.max(c));
        }
    }
    t0 <= t1
}

/// Largest size of a box across a direction.
fn lateral(b: &Bx, d: V) -> f64 {
    (0..3)
        .map(|k| (b.1[k] - b.0[k]) * (1.0 - d[k] * d[k]).max(0.0).sqrt())
        .fold(0.0, f64::max)
}

/// The file read by XCAF, flattened to part instances.
struct Loaded {
    k: OcctKernel,
    doc: DocumentHandle,
    inst: Vec<Instance>,
    /// Part names used by more than one part definition (not changed).
    ambiguous: HashSet<String>,
}

fn load(text: &str) -> Result<Loaded, String> {
    progress(0.0, "reading the assembly (OpenCascade)");
    let mut k = occt::kernel()?;
    let doc = k.xcaf_import_step(text).map_err(e)?;
    let mut inst: Vec<Instance> = Vec::new();
    for root in k.xcaf_get_root_labels(doc).map_err(e)? {
        flatten(&mut k, doc, root, ID, None, &mut inst, 0)?;
    }
    let mut labels: HashMap<&str, HashSet<i32>> = HashMap::new();
    for i in &inst {
        labels
            .entry(&i.proto_name)
            .or_default()
            .insert(i.proto_label);
    }
    let ambiguous = labels
        .into_iter()
        .filter(|(_, s)| s.len() > 1)
        .map(|(n, _)| n.to_string())
        .collect();
    Ok(Loaded {
        k,
        doc,
        inst,
        ambiguous,
    })
}

/// One part definition per label, in a stable order: (label, name, shape).
fn definitions(l: &Loaded) -> Vec<(i32, String, u32)> {
    let mut seen = HashSet::new();
    let mut v: Vec<(i32, String, u32)> = l
        .inst
        .iter()
        .filter(|i| seen.insert(i.proto_label))
        .map(|i| (i.proto_label, i.proto_name.clone(), i.proto))
        .collect();
    v.sort_by_key(|x| x.0);
    v
}

/// The result is a valid solid, no larger than `b0`, and its volume changed
/// by at most `dv_max` (and grew when `must_grow`).
fn sane(
    k: &mut OcctKernel,
    r: ShapeHandle,
    b0: &Bx,
    v_before: f64,
    dv_max: f64,
    must_grow: bool,
) -> bool {
    if !healthy(k, r) {
        return false;
    }
    let Some(bb) = shape_box(k, r) else {
        return false;
    };
    let tol = 1e-3 * (0..3).map(|q| b0.1[q] - b0.0[q]).fold(1.0, f64::max);
    let inside = (0..3).all(|q| bb.0[q] >= b0.0[q] - tol && bb.1[q] <= b0.1[q] + tol);
    let dv = k.get_volume(r).unwrap_or(0.0) - v_before;
    let grow_ok = !must_grow || dv > 1e-6;
    inside && grow_ok && dv.abs() <= dv_max + 1e-6
}

/// Most features tried one by one in a part (each try is a full rebuild).
const MAX_SINGLE: usize = 40;
/// Parts with more faces than this are not simplified automatically (one
/// OpenCascade rebuild of a 30-pin connector can take minutes): replacing
/// them by their box is the better thermal stand-in.
pub const MAX_FACES: usize = 1500;
/// Time after which no more retries are started on a part.
const PART_BUDGET: std::time::Duration = std::time::Duration::from_secs(45);

/// Progress callback: (fraction 0…1, what is being done).
pub type Progress = std::sync::Arc<dyn Fn(f32, &str) + Send + Sync>;

thread_local! {
    static PROGRESS: std::cell::RefCell<Option<Progress>> = const { std::cell::RefCell::new(None) };
}

/// Report progress of the operations of this thread to `p` (None: stop).
pub fn set_progress(p: Option<Progress>) {
    PROGRESS.with(|c| *c.borrow_mut() = p);
}

fn progress(f: f32, what: &str) {
    PROGRESS.with(|c| {
        if let Some(p) = &*c.borrow() {
            p(f.clamp(0.0, 1.0), what);
        }
    });
}

/// Remove feature face groups from a solid: all at once, else kind by kind
/// (`groups[i].2`), else one by one (faces found again by position, at most
/// [`MAX_SINGLE`]). `groups[i].1`: largest volume change for group i.
/// Returns (new shape, removed, skipped).
fn remove_groups(
    k: &mut OcctKernel,
    s: ShapeHandle,
    groups: &[(Vec<ShapeHandle>, f64, u8)],
    must_grow: bool,
) -> (ShapeHandle, usize, usize) {
    let Some(b0) = shape_box(k, s) else {
        return (s, 0, groups.len());
    };
    let batch = |k: &mut OcctKernel, cur: ShapeHandle, gs: &[&(Vec<ShapeHandle>, f64, u8)]| {
        let all: Vec<ShapeHandle> = gs.iter().flat_map(|g| g.0.clone()).collect();
        let cap: f64 = gs.iter().map(|g| g.1).sum();
        let vb = k.get_volume(cur).unwrap_or(0.0);
        match k.defeature(cur, &all, 1e-4) {
            Ok(r) if sane(k, r, &b0, vb, cap, must_grow) => Some(r),
            _ => None,
        }
    };
    let t0 = std::time::Instant::now();
    let every: Vec<&(Vec<ShapeHandle>, f64, u8)> = groups.iter().collect();
    if let Some(r) = batch(k, s, &every) {
        return (r, groups.len(), 0);
    }
    let mut kinds: Vec<u8> = groups.iter().map(|g| g.2).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let (mut cur, mut done, mut skipped) = (s, 0, 0);
    let mut singles: Vec<&(Vec<ShapeHandle>, f64, u8)> = Vec::new();
    for kind in kinds {
        let gs: Vec<&(Vec<ShapeHandle>, f64, u8)> = groups.iter().filter(|g| g.2 == kind).collect();
        if t0.elapsed() > PART_BUDGET {
            skipped += gs.len();
            continue;
        }
        if gs.len() > 1 {
            if let Some(r) = batch(k, cur, &gs) {
                cur = r;
                done += gs.len();
                continue;
            }
        }
        singles.extend(gs);
    }
    if singles.len() > MAX_SINGLE {
        skipped += singles.len() - MAX_SINGLE;
        singles.truncate(MAX_SINGLE);
    }
    for (faces, cap, _) in singles {
        if t0.elapsed() > PART_BUDGET {
            skipped += 1;
            continue;
        }
        let sig: Vec<(V, f64)> = faces
            .iter()
            .filter_map(|f| {
                let c = k.get_surface_center_of_mass(*f).ok()?;
                Some(([c[0], c[1], c[2]], k.get_surface_area(*f).ok()?))
            })
            .collect();
        let mut found = Vec::new();
        for f in k.get_sub_shapes(cur, "face").unwrap_or_default() {
            let (Ok(c), Ok(a)) = (k.get_surface_center_of_mass(f), k.get_surface_area(f)) else {
                continue;
            };
            if sig.iter().any(|(p, ar)| {
                (p[0] - c[0]).abs() + (p[1] - c[1]).abs() + (p[2] - c[2]).abs() < 1e-6
                    && (ar - a).abs() < 1e-6 * ar.max(1.0)
            }) {
                found.push(f);
            }
        }
        let vb = k.get_volume(cur).unwrap_or(0.0);
        match k.defeature(cur, &found, 1e-4) {
            Ok(r) if !found.is_empty() && sane(k, r, &b0, vb, *cap, must_grow) => {
                cur = r;
                done += 1;
            }
            _ => skipped += 1,
        }
    }
    (cur, done, skipped)
}

/// Unify coplanar faces if that keeps the volume.
fn tidy(k: &mut OcctKernel, s: ShapeHandle) -> ShapeHandle {
    let v = k.get_volume(s).unwrap_or(0.0);
    match k.unify_same_domain(s) {
        Ok(u)
            if healthy(k, u) && (k.get_volume(u).unwrap_or(0.0) - v).abs() <= 1e-6 * v.max(1.0) =>
        {
            u
        }
        _ => s,
    }
}

/// A one-solid STEP text in the file's unit.
fn export_solid(
    k: &mut OcctKernel,
    s: ShapeHandle,
    name: &str,
    unit_mm: f64,
) -> Result<String, String> {
    let solid = if (unit_mm - 1.0).abs() > 1e-12 {
        k.scale(s, 0.0, 0.0, 0.0, 1.0 / unit_mm).map_err(e)?
    } else {
        s
    };
    let d2 = k.xcaf_new_document().map_err(e)?;
    let l = k.xcaf_add_shape(d2, solid).map_err(e)?;
    let _ = k.xcaf_set_name(d2, l, name);
    let step = k.xcaf_export_step(d2).map_err(e)?;
    let _ = k.xcaf_close(d2);
    Ok(step)
}

type Out = (HashMap<String, String>, Vec<HoleFill>);

/// Close, in the parts that stay, the holes the removed parts went through.
/// `removed`: names of the removed part definitions (XCAF prototype names).
/// `unit_mm`: length unit of the file (the new solids are written in it).
pub fn fill_holes(
    text: &str,
    removed: &HashSet<String>,
    unit_mm: f64,
    max_diameter_mm: f64,
) -> Result<Out, String> {
    let mut l = load(text)?;
    let k = &mut l.k;
    // placed boxes of the removed instances
    let mut gone: Vec<Bx> = Vec::new();
    for i in l.inst.iter().filter(|i| removed.contains(&i.proto_name)) {
        if let Some(b) = placed_box(k, i) {
            gone.push(b);
        }
    }
    // per kept part definition: the removed boxes in its own frame
    let mut local: HashMap<i32, Vec<Bx>> = HashMap::new();
    for i in l.inst.iter().filter(|i| !removed.contains(&i.proto_name)) {
        let Some(hb) = placed_box(k, i) else { continue };
        let inv = inverse(&i.xf);
        let entry = local.entry(i.proto_label).or_default();
        for g in &gone {
            if overlap(&hb, g, 0.5) {
                entry.push(transform_box(&inv, g));
            }
        }
    }
    let opts = DefeatureOptions {
        hole_max_diameter_mm: Some(max_diameter_mm),
        boss_max_diameter_mm: None,
        fillet_max_radius_mm: None,
        chamfer_max_width_mm: None,
        small_part_max_volume_mm3: None,
        box_fill_ratio: None,
        unify: true,
    };
    let mut out = HashMap::new();
    let mut report = Vec::new();
    let defs = definitions(&l);
    let n = defs.len().max(1);
    for (i, (lab, name, proto)) in defs.into_iter().enumerate() {
        let Some(boxes) = local.get(&lab).filter(|b| !b.is_empty()) else {
            continue;
        };
        progress(i as f32 / n as f32, &format!("closing holes: {name}"));
        if removed.contains(&name) {
            continue;
        }
        let mut rep = HoleFill {
            part: name.clone(),
            ..Default::default()
        };
        if l.ambiguous.contains(&name) {
            rep.note = "several parts share this name: not changed".into();
            report.push(rep);
            continue;
        }
        let k = &mut l.k;
        let s = handle(proto);
        let Some(b0) = shape_box(k, s) else { continue };
        let groups: Vec<(Vec<ShapeHandle>, f64, u8)> = analyse(k, s, &opts)
            .into_iter()
            .filter(|f| f.kind == Kind::Hole)
            .filter_map(|f| {
                let (a, d, r) = f.axis?;
                let under = boxes
                    .iter()
                    .any(|b| line_hits_box(a, d, b, 0.3) && 2.0 * r <= 1.15 * lateral(b, d) + 0.6);
                // most material a closed hole can add: r² π × the part's length along the axis
                let len: f64 = (0..3).map(|q| (b0.1[q] - b0.0[q]) * d[q].abs()).sum();
                under.then_some((f.faces, std::f64::consts::PI * r * r * len * 1.05, 0))
            })
            .collect();
        if groups.is_empty() {
            continue;
        }
        let v0 = k.get_volume(s).unwrap_or(0.0);
        let (cur, done, skipped) = remove_groups(k, s, &groups, true);
        rep.holes = done;
        rep.skipped = skipped;
        if done == 0 {
            rep.note = "OpenCascade could not close these holes: part not changed".into();
            report.push(rep);
            continue;
        }
        let cur = tidy(k, cur);
        rep.volume_added_mm3 = k.get_volume(cur).unwrap_or(v0) - v0;
        out.insert(name.clone(), export_solid(k, cur, &name, unit_mm)?);
        report.push(rep);
    }
    let _ = l.k.xcaf_close(l.doc);
    Ok((out, report))
}

/// Remove small features (holes, bosses, fillets, chamfers, as set in
/// `opts`) from the parts named in `only` (all parts when None). The volume
/// may change by at most `max_volume_change` (fraction) per part.
pub fn simplify(
    text: &str,
    only: Option<&HashSet<String>>,
    unit_mm: f64,
    opts: &DefeatureOptions,
    max_volume_change: f64,
) -> Result<Out, String> {
    let mut out = HashMap::new();
    let mut report = Vec::new();
    simplify_each(
        text,
        only,
        unit_mm,
        opts,
        max_volume_change,
        &mut |_| {},
        &mut |rep, solid| {
            if let Some(st) = solid {
                out.insert(rep.part.clone(), st);
            }
            report.push(rep);
        },
    )?;
    Ok((out, report))
}

/// [`simplify`], part by part: `on_start(name)` before each part is worked
/// on, `on_part(report, new solid)` after it.
pub fn simplify_each(
    text: &str,
    only: Option<&HashSet<String>>,
    unit_mm: f64,
    opts: &DefeatureOptions,
    max_volume_change: f64,
    on_start: &mut dyn FnMut(&str),
    on_part: &mut dyn FnMut(HoleFill, Option<String>),
) -> Result<(), String> {
    let mut l = load(text)?;
    let defs: Vec<(i32, String, u32)> = definitions(&l)
        .into_iter()
        .filter(|d| only.is_none_or(|o| o.contains(&d.1)))
        .collect();
    let n = defs.len().max(1);
    for (i, (_, name, proto)) in defs.into_iter().enumerate() {
        on_start(&name);
        let k = &mut l.k;
        let s = handle(proto);
        let nfaces = k.get_sub_shapes(s, "face").map(|f| f.len()).unwrap_or(0);
        progress(
            i as f32 / n as f32,
            &format!("simplifying {}/{n}: {name} ({nfaces} faces)", i + 1),
        );
        let mut rep = HoleFill {
            part: name.clone(),
            ..Default::default()
        };
        if nfaces > MAX_FACES {
            rep.note =
                format!("{nfaces} faces: too complex to simplify here, replace it by its box");
            on_part(rep, None);
            continue;
        }
        if l.ambiguous.contains(&name) {
            rep.note = "several parts share this name: not changed".into();
            on_part(rep, None);
            continue;
        }
        let feats = analyse(k, s, opts);
        if feats.is_empty() {
            on_part(rep, None);
            continue;
        }
        let v0 = k.get_volume(s).unwrap_or(0.0);
        let cap = max_volume_change * v0;
        let groups: Vec<(Vec<ShapeHandle>, f64, u8)> = feats
            .into_iter()
            .map(|f| {
                let kind = match f.kind {
                    Kind::Hole => 0,
                    Kind::Boss => 1,
                    Kind::Fillet => 2,
                    Kind::Chamfer => 3,
                };
                (f.faces, cap, kind)
            })
            .collect();
        let (cur, done, skipped) = remove_groups(k, s, &groups, false);
        rep.holes = done;
        rep.skipped = skipped;
        if done == 0 {
            rep.note = "OpenCascade could not remove these features: part not changed".into();
            on_part(rep, None);
            continue;
        }
        let cur = tidy(k, cur);
        rep.volume_added_mm3 = k.get_volume(cur).unwrap_or(v0) - v0;
        let solid = export_solid(k, cur, &name, unit_mm)?;
        on_part(rep, Some(solid));
    }
    let _ = l.k.xcaf_close(l.doc);
    Ok(())
}

// ------------------------------------------------------------ worker process

/// Run long OpenCascade work in a child process (the running executable
/// started with [`WORKER_ARG`]), so a part that takes too long can be
/// abandoned. Off by default (tests run in process); the applications turn
/// it on at start-up.
static ISOLATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// First argument that makes an executable run as a worker.
pub const WORKER_ARG: &str = "--ferrotherm-occt-worker";

/// Most time one part may take in the worker, seconds.
pub const PART_TIMEOUT_S: u64 = 90;

/// Use a worker process for simplification (applications call this once).
pub fn enable_worker_process() {
    ISOLATE.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Job {
    step: std::path::PathBuf,
    names: Vec<String>,
    unit_mm: f64,
    opts: DefeatureOptions,
    max_volume_change: f64,
    out_dir: std::path::PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Msg {
    Start(String),
    Done {
        part: String,
        holes: usize,
        skipped: usize,
        volume_added_mm3: f64,
        note: String,
        solid: Option<std::path::PathBuf>,
    },
    Progress(f32, String),
}

/// If the program was started as a worker, do the job and exit. Call first
/// thing in `main`.
pub fn run_worker_if_asked() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some(WORKER_ARG) {
        return;
    }
    let code = match worker(args.get(2).map(String::as_str).unwrap_or("")) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("worker: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn send(m: &Msg) {
    use std::io::Write;
    if let Ok(s) = serde_json::to_string(m) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{s}");
        let _ = out.flush();
    }
}

fn worker(job_path: &str) -> Result<(), String> {
    let job: Job =
        serde_json::from_str(&std::fs::read_to_string(job_path).map_err(e)?).map_err(e)?;
    let text = std::fs::read_to_string(&job.step).map_err(e)?;
    let names: HashSet<String> = job.names.iter().cloned().collect();
    set_progress(Some(std::sync::Arc::new(|f, w| {
        send(&Msg::Progress(f, w.to_string()))
    })));
    let mut idx = 0usize;
    simplify_each(
        &text,
        Some(&names),
        job.unit_mm,
        &job.opts,
        job.max_volume_change,
        &mut |n| send(&Msg::Start(n.to_string())),
        &mut |r, solid| {
            let path = solid.and_then(|s| {
                idx += 1;
                let p = job.out_dir.join(format!("solid{idx}.stp"));
                std::fs::write(&p, s).ok().map(|_| p)
            });
            send(&Msg::Done {
                part: r.part,
                holes: r.holes,
                skipped: r.skipped,
                volume_added_mm3: r.volume_added_mm3,
                note: r.note,
                solid: path,
            });
        },
    )
}

/// [`simplify`] in worker processes, at most [`PART_TIMEOUT_S`] per part;
/// falls back to in-process work when workers are not enabled.
pub fn simplify_guarded(
    text: &str,
    only: Option<&HashSet<String>>,
    unit_mm: f64,
    opts: &DefeatureOptions,
    max_volume_change: f64,
) -> Result<Out, String> {
    let (true, Some(only)) = (ISOLATE.load(std::sync::atomic::Ordering::Relaxed), only) else {
        return simplify(text, only, unit_mm, opts, max_volume_change);
    };
    use std::io::BufRead;
    use std::sync::mpsc::RecvTimeoutError;
    let exe = std::env::current_exe().map_err(e)?;
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ferrotherm-worker-{}-{}",
        std::process::id(),
        RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).map_err(e)?;
    let step = dir.join("model.stp");
    std::fs::write(&step, text).map_err(e)?;
    let mut todo: Vec<String> = only.iter().cloned().collect();
    let mut out = HashMap::new();
    let mut report = Vec::new();
    let total = todo.len().max(1);
    while !todo.is_empty() {
        let before = todo.len();
        let job = Job {
            step: step.clone(),
            names: todo.clone(),
            unit_mm,
            opts: opts.clone(),
            max_volume_change,
            out_dir: dir.clone(),
        };
        let job_path = dir.join("job.json");
        std::fs::write(&job_path, serde_json::to_string(&job).map_err(e)?).map_err(e)?;
        let mut child = std::process::Command::new(&exe)
            .arg(WORKER_ARG)
            .arg(&job_path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(e)?;
        let stdout = child.stdout.take().ok_or("worker without output")?;
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                if let Ok(m) = serde_json::from_str::<Msg>(&line) {
                    if tx.send(m).is_err() {
                        break;
                    }
                }
            }
        });
        // loading the file has no per-part deadline; each part has one
        let mut current: Option<String> = None;
        let mut deadline: Option<std::time::Instant> = None;
        loop {
            let wait = deadline
                .map(|d| d.saturating_duration_since(std::time::Instant::now()))
                .unwrap_or(std::time::Duration::from_secs(3600));
            match rx.recv_timeout(wait) {
                Ok(Msg::Start(n)) => {
                    current = Some(n);
                    deadline = Some(
                        std::time::Instant::now() + std::time::Duration::from_secs(PART_TIMEOUT_S),
                    );
                }
                Ok(Msg::Progress(_, w)) => {
                    let done = total - todo.len();
                    progress(done as f32 / total as f32, &w);
                }
                Ok(Msg::Done {
                    part,
                    holes,
                    skipped,
                    volume_added_mm3,
                    note,
                    solid,
                }) => {
                    todo.retain(|t| t != &part);
                    if let Some(p) = solid {
                        if let Ok(st) = std::fs::read_to_string(&p) {
                            out.insert(part.clone(), st);
                        }
                    }
                    report.push(HoleFill {
                        part,
                        holes,
                        skipped,
                        volume_added_mm3,
                        note,
                    });
                    current = None;
                    deadline = None;
                }
                Err(RecvTimeoutError::Timeout) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(n) = current.take() {
                        todo.retain(|t| t != &n);
                        report.push(HoleFill {
                            part: n,
                            note: format!(
                                "took more than {PART_TIMEOUT_S} s in OpenCascade: not changed, replace it by its box"
                            ),
                            ..Default::default()
                        });
                    }
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let ok = child.wait().map(|st| st.success()).unwrap_or(false);
                    if ok && current.is_none() {
                        // finished: names it did not find are not parts
                        todo.clear();
                    }
                    if let Some(n) = current.take() {
                        // the worker died on this part
                        todo.retain(|t| t != &n);
                        report.push(HoleFill {
                            part: n,
                            note: "OpenCascade stopped on this part: not changed".into(),
                            ..Default::default()
                        });
                    }
                    break;
                }
            }
        }
        if todo.len() == before {
            // the worker could not even start (or skipped them all silently)
            for n in todo.drain(..) {
                report.push(HoleFill {
                    part: n,
                    note: "not processed (worker failed)".into(),
                    ..Default::default()
                });
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok((out, report))
}

/// Replace the parts named in `only` by their bounding box (in their own
/// frame): the simplest thermal stand-in for a connector, a relay, a coil…
pub fn to_boxes(text: &str, only: &HashSet<String>, unit_mm: f64) -> Result<Out, String> {
    let mut l = load(text)?;
    let mut out = HashMap::new();
    let mut report = Vec::new();
    for (_, name, proto) in definitions(&l) {
        if !only.contains(&name) {
            continue;
        }
        progress(0.5, &format!("box: {name}"));
        let mut rep = HoleFill {
            part: name.clone(),
            ..Default::default()
        };
        if l.ambiguous.contains(&name) {
            rep.note = "several parts share this name: not changed".into();
            report.push(rep);
            continue;
        }
        let k = &mut l.k;
        let s = handle(proto);
        let (Some(b), Ok(v0)) = (shape_box(k, s), k.get_volume(s)) else {
            continue;
        };
        let d = [0, 1, 2].map(|q| (b.1[q] - b.0[q]).max(1e-3));
        let bx = k.make_box(d[0], d[1], d[2]).map_err(e)?;
        let bx = k.translate(bx, b.0[0], b.0[1], b.0[2]).map_err(e)?;
        rep.holes = 1;
        rep.volume_added_mm3 = d[0] * d[1] * d[2] - v0;
        rep.note = "replaced by its bounding box".into();
        out.insert(name.clone(), export_solid(k, bx, &name, unit_mm)?);
        report.push(rep);
    }
    let _ = l.k.xcaf_close(l.doc);
    Ok((out, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_and_line_box() {
        let m: M34 = [
            0.0, -1.0, 0.0, 10.0, 1.0, 0.0, 0.0, 5.0, 0.0, 0.0, 1.0, -2.0,
        ];
        let p = [1.0, 2.0, 3.0];
        let q = apply(&inverse(&m), apply(&m, p));
        assert!((0..3).all(|k| (q[k] - p[k]).abs() < 1e-12));
        let b = ([0.0, 0.0, 0.0], [2.0, 2.0, 2.0]);
        assert!(line_hits_box([1.0, 1.0, -5.0], [0.0, 0.0, 1.0], &b, 0.0));
        assert!(!line_hits_box([3.0, 1.0, -5.0], [0.0, 0.0, 1.0], &b, 0.0));
        assert!((lateral(&b, [0.0, 0.0, 1.0]) - 2.0).abs() < 1e-12);
    }
}
