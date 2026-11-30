// FerroTherm — Copyright (c) 2026 Roany Romano
// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use ferrotherm_core::pcb::PcbStack;
use ferrotherm_core::{Case, Library, Simulation};
use std::path::{Path, PathBuf};

const EXAMPLE_CASE: &str = include_str!("../../../examples/mil_enclosure.toml");

#[derive(Parser)]
#[command(
    name = "ferrotherm",
    version,
    author = "Roany Romano",
    about = "FerroTherm — open-source thermal solver for electronics enclosures"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Extra JSON library file(s) to load on top of the built-in libraries.
    #[arg(long = "library", global = true)]
    libraries: Vec<PathBuf>,
}

#[derive(Subcommand)]
// parsed once at start-up: the size of the Import variant does not matter
#[allow(clippy::large_enum_variant)]
enum Cmd {
    /// Solve a case and write results (VTK for ParaView, Markdown/JSON report, junction CSV).
    Run {
        case: PathBuf,
        /// Output directory (default: <case name>_results next to the case).
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[arg(short, long)]
        quiet: bool,
        /// Continue a steady flow solve from the checkpoint of a previous run
        /// of the same case (<output directory>/<case name>.ftc).
        #[arg(long)]
        restart: Option<PathBuf>,
        /// Write the checkpoint every this many iterations (0: only at the end).
        #[arg(long, default_value_t = 25)]
        checkpoint_every: usize,
    },
    /// Validate a case and show the grid without solving.
    Check { case: PathBuf },
    /// Cut a box out of a solved case to solve it again on a finer grid
    /// ("zoom-in"): the flow and the temperatures of the coarse solution are
    /// imposed on the faces of the box.
    Zoom {
        case: PathBuf,
        /// Solution of the coarse case (<output directory>/<case name>.ftc).
        #[arg(long)]
        solution: PathBuf,
        /// Box around the blocks whose name starts with this (repeatable) …
        #[arg(long)]
        around: Vec<String>,
        /// … enlarged by this margin, mm: one value, or six
        /// (xmin,xmax,ymin,ymax,zmin,zmax).
        #[arg(long, default_value = "10")]
        margin: String,
        /// Or the box itself, mm: x0,y0,z0,x1,y1,z1.
        #[arg(long = "box")]
        box_mm: Option<String>,
        /// Largest cell of the sub-model, mm: one value or x,y,z.
        #[arg(long)]
        cell: Option<String>,
        /// Sub-model case file to write.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Write the example MIL enclosure case to a file.
    Init {
        #[arg(default_value = "enclosure.toml")]
        file: PathBuf,
    },
    /// List materials (optionally filtered by category, e.g. metal, pcb, ceramic).
    Materials {
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List component packages and compact-model defaults.
    Packages {
        #[arg(long)]
        json: bool,
    },
    /// List surface finishes (emissivity).
    Finishes {
        #[arg(long)]
        json: bool,
    },
    /// List environment presets (MIL-STD-810H etc.).
    Environments {
        #[arg(long)]
        json: bool,
    },
    /// List junction-temperature derating rules.
    Deratings {
        #[arg(long)]
        json: bool,
    },
    /// Show what a CAD file contains (STEP, STL, IDF, KiCad, Gerber, IPC-2581, ODB++).
    CadInfo {
        /// File, folder or archive
        file: PathBuf,
    },
    /// Import CAD data into a case: a new one, or added to `--into`.
    Import {
        /// File, folder or archive (STEP, STL, IDF, KiCad, Gerber/Excellon, IPC-2581, ODB++)
        file: PathBuf,
        /// Existing case to add the geometry to
        #[arg(long)]
        into: Option<PathBuf>,
        /// Output case (default: the --into case, or <file name>.toml)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Where the imported geometry goes: board corner (ECAD) or offset (MCAD), mm "x,y,z"
        #[arg(long, value_delimiter = ',', allow_hyphen_values = true)]
        origin: Option<Vec<f64>>,
        /// ECAD: PCB conductivity-map tile size, mm (0 = single block)
        #[arg(long, default_value_t = 10.0)]
        tile: f64,
        /// ECAD: power list CSV (refdes, power_W [, Rjc, Rjb, Tj_max])
        #[arg(long)]
        power: Option<PathBuf>,
        /// ECAD: components as "compact" (2R when Rjc known), "blocks" or "none"
        #[arg(long, default_value = "compact")]
        components: String,
        /// ECAD: ignore parts with a smaller footprint, mm²
        #[arg(long, default_value_t = 4.0)]
        min_area: f64,
        /// MCAD: "box" (bounding box per body) or "voxel:<mm>" (voxelised shape).
        /// Default: "box" for STEP/STL; for a Celsius EC Solver model with CAD
        /// solids, voxels of about 1/120 of the model size (as the desktop app)
        #[arg(long)]
        shape: Option<String>,
        /// MCAD: material of the imported bodies
        #[arg(long, default_value = "al-6061-t6")]
        material: String,
        /// STEP chordal tolerance, mm
        #[arg(long, default_value_t = 0.1)]
        tolerance: f64,
        /// Name prefix for the created objects
        #[arg(long, default_value = "")]
        prefix: String,
        /// Do not grow the domain to fit the imported geometry
        #[arg(long)]
        no_fit: bool,
    },
    /// Export the case geometry: STEP (AP214 solids), STL or IDF 3.0 (.emn + .emp).
    Export {
        case: PathBuf,
        /// Output file; format from the extension (.step/.stp, .stl, .emn)
        out: PathBuf,
    },
    /// Find screws, washers, nuts, rivets, pins, inserts and standoffs in a
    /// STEP assembly and write the same file without them (everything else,
    /// header, units, names, colours, PCBs, is copied unchanged).
    Fasteners {
        input: PathBuf,
        /// Cleaned STEP file to write (without it the candidates are only listed)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Also remove the "possible" ones (geometry only, below the threshold)
        #[arg(long)]
        possible: bool,
        /// Also remove standoffs / spacers (kept by default: they conduct heat)
        #[arg(long)]
        standoffs: bool,
        /// Keep parts whose name contains this text (repeatable)
        #[arg(long)]
        keep: Vec<String>,
        /// Also remove parts whose name contains this text (repeatable; any part)
        #[arg(long)]
        remove: Vec<String>,
        /// Close the holes the removed fasteners went through, with the
        /// material of the part they are in (OpenCascade)
        #[arg(long)]
        fill_holes: bool,
        /// Largest hole closed, mm
        #[arg(long, default_value_t = 12.0)]
        max_hole: f64,
        /// Write the scan as JSON
        #[arg(long)]
        report: Option<PathBuf>,
    },
    /// Remove small features (holes, bosses, fillets, chamfers) from the
    /// parts of a STEP assembly, or replace parts by their bounding box,
    /// writing the same file with only those solids changed.
    StepSimplify {
        input: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// Close holes up to this diameter, mm
        #[arg(long)]
        holes: Option<f64>,
        /// Remove bosses / pins up to this diameter, mm
        #[arg(long)]
        bosses: Option<f64>,
        /// Remove fillets up to this radius, mm
        #[arg(long)]
        fillets: Option<f64>,
        /// Remove chamfers up to this width, mm
        #[arg(long)]
        chamfers: Option<f64>,
        /// Only parts whose name contains this text (repeatable; default all)
        #[arg(long)]
        part: Vec<String>,
        /// Replace parts whose name contains this text by their box (repeatable)
        #[arg(long = "box")]
        boxes: Vec<String>,
        /// Largest volume change per part, percent
        #[arg(long, default_value_t = 5.0)]
        max_change: f64,
        /// Without --part: only parts whose largest side is at least this, mm
        #[arg(long, default_value_t = 0.0)]
        min_size: f64,
    },
    /// Simplify a STEP model before import (OpenCascade defeaturing): close
    /// holes, remove bosses, fillets and chamfers, drop small parts, box
    /// nearly box-shaped parts. Writes a new STEP file.
    Defeature {
        input: PathBuf,
        output: PathBuf,
        /// Close holes up to this diameter, mm (0 = keep all holes)
        #[arg(long, default_value_t = 10.0)]
        holes: f64,
        /// Remove cylindrical bosses/pins/standoffs up to this diameter, mm
        #[arg(long, default_value_t = 0.0)]
        bosses: f64,
        /// Remove fillets and rounds up to this radius, mm
        #[arg(long, default_value_t = 3.0)]
        fillets: f64,
        /// Remove chamfers up to this width, mm
        #[arg(long, default_value_t = 2.0)]
        chamfers: f64,
        /// Drop parts up to this volume, mm³ (screws, nuts)
        #[arg(long, default_value_t = 0.0)]
        small_parts: f64,
        /// Replace parts filling at least this fraction of their bounding box
        /// by the box (e.g. 0.9; 0 = never)
        #[arg(long, default_value_t = 0.0)]
        box_ratio: f64,
        /// Write the per-part report as JSON
        #[arg(long)]
        report: Option<PathBuf>,
    },
    /// Effective conductivity of a PCB stack-up.
    Pcb {
        /// Board thickness, mm
        #[arg(long, default_value_t = 1.6)]
        thickness: f64,
        /// Number of copper layers
        #[arg(long, default_value_t = 4)]
        layers: usize,
        /// Copper weight per layer, oz
        #[arg(long, default_value_t = 1.0)]
        oz: f64,
        /// Copper coverage per layer, 0..1
        #[arg(long, default_value_t = 0.5)]
        coverage: f64,
        /// Thermal-via copper area fraction, 0..1
        #[arg(long, default_value_t = 0.0)]
        vias: f64,
        #[arg(long, default_value = "fr4")]
        dielectric: String,
    },
}

fn library(extra: &[PathBuf]) -> Result<Library> {
    let mut lib = Library::builtin();
    for p in extra {
        lib.merge_file(p)
            .with_context(|| format!("loading library {}", p.display()))?;
    }
    Ok(lib)
}

fn load(case_path: &Path, extra: &[PathBuf]) -> Result<Simulation> {
    let case = Case::from_file(case_path)?;
    let base = case_path.parent().unwrap_or(Path::new("."));
    let mut lib = ferrotherm_core::model::load_library(&case, base)?;
    for p in extra {
        lib.merge_file(p)?;
    }
    Ok(Simulation::with_library(case, lib)?)
}

fn parse_shape(s: &str) -> Result<ferrotherm_io::step::BlockMode> {
    use ferrotherm_io::step::BlockMode;
    if s == "box" {
        return Ok(BlockMode::BoundingBox);
    }
    if let Some(v) = s.strip_prefix("voxel:") {
        return Ok(BlockMode::Voxels(v.parse().context("--shape voxel:<mm>")?));
    }
    anyhow::bail!("--shape: use \"box\" or \"voxel:<mm>\"")
}

/// Minimal case around imported geometry: still air, natural-convection
/// walls (h = 10 W/m²K at 25 °C) — to be edited by the user.
fn new_case_for(file: &Path, fr: &ferrotherm_io::ecad::Fragment) -> Case {
    let title = file
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "imported".into());
    let (lo, hi) = if fr.min[0].is_finite() {
        (fr.min, fr.max)
    } else {
        ([0.0; 3], [100.0; 3])
    };
    let mut text = format!(
        "[meta]\ntitle = \"{}\"\nauthor = \"Roany Romano\"\ndescription = \"imported from {}\"\n\n[domain]\nmin = [{}, {}, {}]\nmax = [{}, {}, {}]\nmaterial = \"air-still\"\n\n[grid]\nmax_cell_mm = 2.0\n",
        title.replace('"', "'"),
        file.file_name().map(|s| s.to_string_lossy().replace('"', "'")).unwrap_or_default(),
        lo[0] - 10.0,
        lo[1] - 10.0,
        lo[2] - 10.0,
        hi[0] + 10.0,
        hi[1] + 10.0,
        hi[2] + 10.0
    );
    for f in ["xmin", "xmax", "ymin", "ymax", "zmin", "zmax"] {
        text += &format!("\n[[boundaries]]\nname = \"{f}\"\nface = \"{f}\"\ntype = \"convection\"\nh = 10.0\nt_ambient_c = 25.0\n");
    }
    Case::from_toml(&text).expect("template case")
}

fn cad_info(file: &Path) -> Result<()> {
    use ferrotherm_io::import::{self, Imported};
    let (src, imp) = import::import_path(file, 0.1).map_err(anyhow::Error::msg)?;
    println!("format: {}", src.label());
    match imp {
        Imported::Board(mut b) => {
            let s = b.summary();
            println!("board: {} ({})", s.name, s.format);
            println!(
                "size: {:.2} × {:.2} mm, thickness {:.3} mm",
                s.size_mm[0], s.size_mm[1], s.thickness_mm
            );
            for (n, t, c) in &s.copper_layers {
                println!(
                    "  copper {n:<20} {:.0} µm  coverage {:.1} %",
                    t * 1000.0,
                    c * 100.0
                );
            }
            println!("components: {}, drills: {}", s.components, s.drills);
            for w in &s.warnings {
                println!("warning: {w}");
            }
        }
        Imported::Mcad(m) => {
            println!(
                "{} bodies, {} products, {} occurrences",
                m.bodies.len(),
                m.products,
                m.occurrences
            );
            for b in &m.bodies {
                println!(
                    "  {:<24} [{:.2}, {:.2}, {:.2}] .. [{:.2}, {:.2}, {:.2}] mm  {} triangles",
                    b.name,
                    b.min[0],
                    b.min[1],
                    b.min[2],
                    b.max[0],
                    b.max[1],
                    b.max[2],
                    b.tris.len()
                );
            }
            for w in &m.warnings {
                println!("warning: {w}");
            }
        }
        Imported::Project(m) => {
            println!("{}", m.summary());
            let c = &m.case;
            println!(
                "domain {:.1} × {:.1} × {:.1} mm, {} blocks, {} components, {} materials, flow {}",
                c.domain.max[0] - c.domain.min[0],
                c.domain.max[1] - c.domain.min[1],
                c.domain.max[2] - c.domain.min[2],
                c.blocks.len(),
                c.components.len(),
                c.materials.len(),
                if c.flow.is_some() { "on" } else { "off" }
            );
            for w in &m.warnings {
                println!("warning: {w}");
            }
        }
    }
    Ok(())
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn numbers(s: &str, what: &str) -> Result<Vec<f64>> {
    s.split(',')
        .map(|v| {
            v.trim()
                .parse::<f64>()
                .with_context(|| format!("{what}: '{v}' is not a number"))
        })
        .collect()
}

fn main() -> Result<()> {
    // a copy of this program started to run OpenCascade work in isolation
    ferrotherm_io::holefill::run_worker_if_asked();
    ferrotherm_io::holefill::enable_worker_process();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Zoom {
            case,
            solution,
            around,
            margin,
            box_mm,
            cell,
            out,
        } => {
            let sim = load(&case, &cli.libraries)?;
            let sol = ferrotherm_core::flow::Checkpoint::read(&solution)?;
            let (lo, hi) = match box_mm {
                Some(b) => {
                    let v = numbers(&b, "--box")?;
                    if v.len() != 6 {
                        bail!("--box needs six values: x0,y0,z0,x1,y1,z1");
                    }
                    ([v[0], v[1], v[2]], [v[3], v[4], v[5]])
                }
                None => {
                    if around.is_empty() {
                        bail!("give --around <block name> or --box");
                    }
                    let (mut lo, mut hi) =
                        ferrotherm_core::submodel::box_of_blocks(&sim.case, &around)?;
                    let mg = numbers(&margin, "--margin")?;
                    let mg = match mg.len() {
                        1 => [mg[0]; 6],
                        6 => [mg[0], mg[1], mg[2], mg[3], mg[4], mg[5]],
                        _ => bail!("--margin needs one value or six"),
                    };
                    for a in 0..3 {
                        lo[a] = (lo[a] - mg[2 * a]).max(sim.case.domain.min[a]);
                        hi[a] = (hi[a] + mg[2 * a + 1]).min(sim.case.domain.max[a]);
                    }
                    (lo, hi)
                }
            };
            let (mut sub, info) = ferrotherm_core::submodel::submodel(&sim, &sol, lo, hi)?;
            if let Some(c) = cell {
                let v = numbers(&c, "--cell")?;
                sub.grid.max_cell_mm = match v.len() {
                    1 => ferrotherm_core::case::MaybeVec3::Vec3([v[0]; 3]),
                    3 => ferrotherm_core::case::MaybeVec3::Vec3([v[0], v[1], v[2]]),
                    _ => bail!("--cell needs one value or three"),
                };
                sub.grid.merge_mm = 0.0;
            }
            std::fs::write(&out, sub.to_toml()?)?;
            eprintln!(
                "sub-model {:?} … {:?} mm, {:.2} W, flow imposed in {:.3} / out {:.3} L/s, open face {}",
                info.min,
                info.max,
                info.power_w,
                info.flow_in_m3_s * 1e3,
                info.flow_out_m3_s * 1e3,
                info.open_face.map_or("none", |f| f.name())
            );
            for w in &info.warnings {
                eprintln!("warning: {w}");
            }
            eprintln!("written to {}", out.display());
        }
        Cmd::Run {
            case,
            out,
            quiet,
            restart,
            checkpoint_every,
        } => {
            let mut sim = load(&case, &cli.libraries)?;
            let stem = case
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "case".into());
            let dir = out.unwrap_or_else(|| case.with_file_name(format!("{stem}_results")));
            if sim.has_flow() {
                if let Some(r) = &restart {
                    let c = ferrotherm_core::flow::Checkpoint::read(r)?;
                    if !quiet {
                        eprintln!(
                            "continuing from {} ({} iterations done)",
                            r.display(),
                            c.iterations
                        );
                    }
                    sim.options.restart = Some(c);
                }
                std::fs::create_dir_all(&dir)?;
                sim.options.checkpoint = Some(dir.join(format!("{stem}.ftc")));
                sim.options.checkpoint_every = checkpoint_every;
            }
            let n = sim.model.grid.n();
            if !quiet {
                eprintln!(
                    "FerroTherm {} — {} × {} × {} = {} cells, {} components, {:.3} W",
                    env!("CARGO_PKG_VERSION"),
                    n[0],
                    n[1],
                    n[2],
                    sim.model.ncells,
                    sim.model.components.len(),
                    sim.model.total_power()
                );
                for w in &sim.model.warnings {
                    eprintln!("warning: {w}");
                }
            }
            let res = sim.run(|m| {
                if !quiet {
                    eprintln!("  {m}");
                }
            })?;
            ferrotherm_core::export::write_results(
                &dir,
                &stem,
                &sim.model,
                &res.result,
                &res.report,
            )?;
            println!("{}", res.report.to_markdown());
            if !quiet {
                eprintln!("results written to {}", dir.display());
            }
            let not_converged = res.result.flow.as_ref().is_some_and(|f| !f.converged);
            if not_converged {
                eprintln!(
                    "warning: the flow solution did NOT converge: results are not reliable (see the Flow section of the report)"
                );
            }
            if res.report.components.iter().any(|c| c.pass == Some(false)) {
                std::process::exit(2);
            }
            if not_converged {
                std::process::exit(3);
            }
        }
        Cmd::Check { case } => {
            let sim = load(&case, &cli.libraries)?;
            let m = &sim.model;
            let n = m.grid.n();
            println!("case OK: {}", sim.case.meta.title);
            println!("grid: {} × {} × {} = {} cells", n[0], n[1], n[2], m.ncells);
            println!(
                "blocks: {}, components: {}, boundary patches: {}",
                m.blocks.len(),
                m.components.len(),
                m.boundary.len()
            );
            println!("total power: {:.4} W", m.total_power());
            if let Some(a) = m.ambient_c {
                println!("default ambient: {a:.1} °C");
            }
            for w in &m.warnings {
                println!("warning: {w}");
            }
        }
        Cmd::Init { file } => {
            if file.exists() {
                anyhow::bail!("{} already exists", file.display());
            }
            std::fs::write(&file, EXAMPLE_CASE)?;
            println!("wrote {}", file.display());
        }
        Cmd::Materials { category, json } => {
            let lib = library(&cli.libraries)?;
            let list: Vec<_> = lib
                .materials
                .iter()
                .filter(|m| category.as_deref().map(|c| m.category == c).unwrap_or(true))
                .collect();
            if json {
                return print_json(&list);
            }
            println!(
                "{:<20} {:<14} {:>22} {:>8} {:>7}  specs",
                "id", "category", "k [W/mK] (x,y,z)", "rho", "cp"
            );
            for m in list {
                let k = m.k.as_vec();
                let ks = if k[0] == k[1] && k[1] == k[2] {
                    format!("{:.4}", k[0])
                } else {
                    format!("{:.3},{:.3},{:.3}", k[0], k[1], k[2])
                };
                println!(
                    "{:<20} {:<14} {:>22} {:>8.0} {:>7.0}  {}",
                    m.id,
                    m.category,
                    ks,
                    m.density,
                    m.cp,
                    m.specs.join(", ")
                );
            }
        }
        Cmd::Packages { json } => {
            let lib = library(&cli.libraries)?;
            if json {
                return print_json(&lib.packages);
            }
            println!(
                "{:<30} {:>7} {:>7} {:>7}  {:<22} standard",
                "id", "Rjc", "Rjb", "case", "size [mm]"
            );
            for p in &lib.packages {
                // r_jc missing = must come from the datasheet; r_jb missing = not modelled
                let f = |v: Option<f64>, missing: &str| {
                    v.map(|x| format!("{x:.1}"))
                        .unwrap_or_else(|| missing.into())
                };
                let size = p
                    .size_mm
                    .map(|s| format!("{}x{}x{}", s[0], s[1], s[2]))
                    .unwrap_or_else(|| "user".into());
                println!(
                    "{:<30} {:>7} {:>7} {:>7}  {:<22} {}",
                    p.id,
                    f(p.r_jc, "datash."),
                    f(p.r_jb, "-"),
                    format!("{:?}", p.case_face).to_lowercase(),
                    size,
                    p.standard
                );
            }
        }
        Cmd::Finishes { json } => {
            let lib = library(&cli.libraries)?;
            if json {
                return print_json(&lib.finishes);
            }
            for f in &lib.finishes {
                println!(
                    "{:<20} ε = {:<5} {:<40} {}",
                    f.id,
                    f.emissivity,
                    f.name,
                    f.specs.join(", ")
                );
            }
        }
        Cmd::Environments { json } => {
            let lib = library(&cli.libraries)?;
            if json {
                return print_json(&lib.environments);
            }
            for e in &lib.environments {
                println!(
                    "{:<26} ambient {:>6.1}..{:<6.1} induced {:>6.1}..{:<6.1} °C  {}",
                    e.id,
                    e.ambient_min_c,
                    e.ambient_max_c,
                    e.induced_min_c,
                    e.induced_max_c,
                    e.source
                );
            }
        }
        Cmd::Deratings { json } => {
            let lib = library(&cli.libraries)?;
            if json {
                return print_json(&lib.derating);
            }
            for d in &lib.derating {
                println!("{:<28} Tj ≤ {:>5.1} °C  {}", d.id, d.tj_max_c, d.source);
            }
        }
        Cmd::CadInfo { file } => cad_info(&file)?,
        Cmd::Import {
            file,
            into,
            out,
            origin,
            tile,
            power,
            components,
            min_area,
            shape,
            material,
            tolerance,
            prefix,
            no_fit,
        } => {
            use ferrotherm_io::import::{self, Imported};
            let (src, imp) = import::import_path(&file, tolerance).map_err(anyhow::Error::msg)?;
            let origin = match origin {
                Some(o) if o.len() == 3 => Some([o[0], o[1], o[2]]),
                Some(_) => anyhow::bail!("--origin needs three values: x,y,z"),
                None => None,
            };
            if let Imported::Project(m) = &imp {
                if into.is_none() {
                    // a complete model: becomes the case as it is
                    let mode = match &shape {
                        Some(sh) => parse_shape(sh)?,
                        None => m.default_cad_mode(),
                    };
                    let case = m.to_case(mode);
                    let out = out.unwrap_or_else(|| file.with_extension("toml"));
                    if out.exists() && out.extension().and_then(|e| e.to_str()) != Some("toml") {
                        anyhow::bail!("refusing to overwrite {}", out.display());
                    }
                    std::fs::write(&out, case.to_toml()?)?;
                    println!(
                        "{}: {} blocks, {} components, {} materials -> {}",
                        src.label(),
                        case.blocks.len(),
                        case.components.len(),
                        case.materials.len(),
                        out.display()
                    );
                    for w in &m.warnings {
                        println!("note: {w}");
                    }
                    return Ok(());
                }
            }
            let fr = match imp {
                Imported::Project(m) => {
                    let mode = match &shape {
                        Some(sh) => parse_shape(sh)?,
                        None => m.default_cad_mode(),
                    };
                    import::project_fragment(&m, mode, &prefix)
                }
                Imported::Board(mut b) => {
                    if let Some(p) = &power {
                        let n = ferrotherm_io::ecad::apply_power_csv(
                            &mut b,
                            &std::fs::read_to_string(p)?,
                        )
                        .map_err(anyhow::Error::msg)?;
                        eprintln!("power list: {n} parts");
                    }
                    let opt = ferrotherm_io::ecad::ToCaseOptions {
                        tile_mm: tile,
                        origin: origin.unwrap_or([0.0; 3]),
                        components: match components.as_str() {
                            "blocks" => ferrotherm_io::ecad::ComponentMode::Blocks,
                            "none" => ferrotherm_io::ecad::ComponentMode::None,
                            "compact" => ferrotherm_io::ecad::ComponentMode::Compact,
                            o => anyhow::bail!("--components: unknown mode '{o}'"),
                        },
                        min_area_mm2: min_area,
                        prefix: prefix.clone(),
                        ..Default::default()
                    };
                    import::board_fragment(&mut b, &opt)
                }
                Imported::Mcad(m) => {
                    let mode = parse_shape(shape.as_deref().unwrap_or("box"))?;
                    for w in &m.warnings {
                        eprintln!("warning: {w}");
                    }
                    import::mcad_to_fragment(
                        &m,
                        &import::McadOptions {
                            mode,
                            material: material.clone(),
                            offset: origin.unwrap_or([0.0; 3]),
                            prefix: prefix.clone(),
                            ..Default::default()
                        },
                    )
                }
            };
            let (nb, nc) = (fr.blocks.len(), fr.components.len());
            let mut case = match &into {
                Some(p) => Case::from_file(p)?,
                None => new_case_for(&file, &fr),
            };
            let notes = import::merge_into_case(&mut case, fr, !no_fit, 10.0);
            let explicit = out.is_some() || into.is_some();
            let out = out.or(into).unwrap_or_else(|| file.with_extension("toml"));
            if !explicit && out.exists() {
                anyhow::bail!(
                    "{} already exists: choose the output with -o",
                    out.display()
                );
            }
            std::fs::write(&out, case.to_toml()?)?;
            println!(
                "{}: {nb} blocks, {nc} components -> {}",
                src.label(),
                out.display()
            );
            for n in notes {
                println!("note: {n}");
            }
        }
        Cmd::Export { case, out } => {
            let sim = load(&case, &cli.libraries)?;
            let ext = out
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            match ext.as_str() {
                "step" | "stp" => std::fs::write(
                    &out,
                    ferrotherm_io::export::case_to_step(&sim.case, &sim.library)
                        .map_err(anyhow::Error::msg)?,
                )?,
                "stl" => std::fs::write(
                    &out,
                    ferrotherm_io::export::case_to_stl(&sim.case, &sim.library)
                        .map_err(anyhow::Error::msg)?,
                )?,
                "emn" | "idf" => {
                    let (emn, emp) = ferrotherm_io::export::case_to_idf(&sim.case, &sim.library)
                        .map_err(anyhow::Error::msg)?;
                    std::fs::write(out.with_extension("emn"), emn)?;
                    std::fs::write(out.with_extension("emp"), emp)?;
                }
                _ => anyhow::bail!("unknown export format '.{ext}' (use .step, .stl or .emn)"),
            }
            println!("wrote {}", out.display());
        }
        Cmd::Fasteners {
            input,
            out,
            possible,
            standoffs,
            keep,
            remove,
            fill_holes,
            max_hole,
            report,
        } => {
            use ferrotherm_io::fasteners;
            let text = std::fs::read_to_string(&input)
                .with_context(|| format!("reading {}", input.display()))?;
            let t0 = std::time::Instant::now();
            let sc = fasteners::scan(&text).map_err(anyhow::Error::msg)?;
            println!(
                "{}: {} parts, {} assemblies, unit {} mm — {} candidates ({:.1} s)",
                input.display(),
                sc.parts,
                sc.assemblies,
                sc.unit_mm,
                sc.candidates.len(),
                t0.elapsed().as_secs_f64()
            );
            let chosen = |c: &fasteners::Candidate| {
                let kind_ok = c.kind != fasteners::Kind::Standoff || standoffs;
                let level_ok = c.suggested || (possible && c.score >= fasteners::LIST);
                let kept = keep
                    .iter()
                    .any(|k| c.name.to_lowercase().contains(&k.to_lowercase()));
                (kind_ok && level_ok && !kept)
                    || (standoffs
                        && c.kind == fasteners::Kind::Standoff
                        && c.score >= fasteners::SUGGEST
                        && !kept)
            };
            for c in &sc.candidates {
                let size = c
                    .size_mm
                    .map(|s| format!("{:.1}×{:.1}×{:.1} mm", s[0], s[1], s[2]))
                    .unwrap_or_else(|| "—".into());
                println!(
                    "  [{}] {:<8} {:>4.0}%  ×{:<4} {:<22} {}  ({})",
                    if chosen(c) { "x" } else { " " },
                    c.kind.label(),
                    c.score * 100.0,
                    c.instances,
                    size,
                    c.name,
                    c.reasons.join("; ")
                );
            }
            if let Some(r) = report {
                std::fs::write(&r, serde_json::to_string_pretty(&sc)?)?;
            }
            if let Some(o) = out {
                let fill_ids: Vec<u64> = sc
                    .candidates
                    .iter()
                    .filter(|c| chosen(c))
                    .map(|c| c.id)
                    .collect();
                let mut ids = fill_ids.clone();
                for p in &sc.all_parts {
                    let hit = remove
                        .iter()
                        .any(|r| p.name.to_lowercase().contains(&r.to_lowercase()));
                    if hit && !ids.contains(&p.id) {
                        println!("  [x] by name: {}", p.name);
                        ids.push(p.id);
                    }
                }
                let (clean, rep) = if fill_holes {
                    let (c, r, filled) =
                        fasteners::remove_and_fill(&text, &ids, &fill_ids, max_hole)
                            .map_err(anyhow::Error::msg)?;
                    for f in &filled {
                        println!(
                            "  holes closed in {}: {} ({} skipped, +{:.1} mm³){}",
                            f.part,
                            f.holes,
                            f.skipped,
                            f.volume_added_mm3,
                            if f.note.is_empty() {
                                String::new()
                            } else {
                                format!(" — {}", f.note)
                            }
                        );
                    }
                    (c, r)
                } else {
                    fasteners::remove(&text, &ids).map_err(anyhow::Error::msg)?
                };
                std::fs::write(&o, clean)?;
                println!(
                    "wrote {}: removed {} parts ({} occurrences), {} records deleted, {} edited, {} → {} bytes",
                    o.display(),
                    rep.parts.len(),
                    rep.occurrences,
                    rep.deleted_records,
                    rep.edited_records,
                    rep.bytes_before,
                    rep.bytes_after
                );
            }
        }
        Cmd::StepSimplify {
            input,
            out,
            holes,
            bosses,
            fillets,
            chamfers,
            part,
            boxes,
            max_change,
            min_size,
        } => {
            use ferrotherm_io::fasteners;
            let mut text = std::fs::read_to_string(&input)
                .with_context(|| format!("reading {}", input.display()))?;
            let sc = fasteners::scan(&text).map_err(anyhow::Error::msg)?;
            let pick = |pats: &[String]| -> Vec<u64> {
                sc.all_parts
                    .iter()
                    .filter(|p| !p.assembly)
                    .filter(|p| {
                        pats.iter()
                            .any(|t| p.name.to_lowercase().contains(&t.to_lowercase()))
                    })
                    .map(|p| p.id)
                    .collect()
            };
            let t0 = std::time::Instant::now();
            ferrotherm_io::holefill::set_progress(Some(std::sync::Arc::new(move |f, w| {
                eprintln!(
                    "[{:>6.1} s {:>3.0}%] {w}",
                    t0.elapsed().as_secs_f64(),
                    f * 100.0
                )
            })));
            let print = |rep: &[fasteners::Filled]| {
                for f in rep {
                    println!(
                        "  {}: {} done, {} left, {:+.1} mm³{}",
                        f.part,
                        f.holes,
                        f.skipped,
                        f.volume_added_mm3,
                        if f.note.is_empty() {
                            String::new()
                        } else {
                            format!(" — {}", f.note)
                        }
                    );
                }
            };
            if holes.is_some() || bosses.is_some() || fillets.is_some() || chamfers.is_some() {
                let ids: Vec<u64> = if !part.is_empty() {
                    pick(&part)
                } else if min_size > 0.0 {
                    sc.all_parts
                        .iter()
                        .filter(|p| !p.assembly && p.size_mm.is_some_and(|s| s[2] >= min_size))
                        .map(|p| p.id)
                        .collect()
                } else {
                    Vec::new()
                };
                let opts = ferrotherm_io::defeature::DefeatureOptions {
                    hole_max_diameter_mm: holes,
                    boss_max_diameter_mm: bosses,
                    fillet_max_radius_mm: fillets,
                    chamfer_max_width_mm: chamfers,
                    small_part_max_volume_mm3: None,
                    box_fill_ratio: None,
                    unify: true,
                };
                let (t, rep) = fasteners::simplify_parts(&text, &ids, &opts, max_change / 100.0)
                    .map_err(anyhow::Error::msg)?;
                print(&rep);
                text = t;
            }
            if !boxes.is_empty() {
                let (t, rep) =
                    fasteners::parts_to_boxes(&text, &pick(&boxes)).map_err(anyhow::Error::msg)?;
                print(&rep);
                text = t;
            }
            std::fs::write(&out, &text)?;
            println!(
                "wrote {} ({:.1} s)",
                out.display(),
                t0.elapsed().as_secs_f64()
            );
        }
        Cmd::Defeature {
            input,
            output,
            holes,
            bosses,
            fillets,
            chamfers,
            small_parts,
            box_ratio,
            report,
        } => {
            let pos = |v: f64| (v > 0.0).then_some(v);
            let opt = ferrotherm_io::defeature::DefeatureOptions {
                hole_max_diameter_mm: pos(holes),
                boss_max_diameter_mm: pos(bosses),
                fillet_max_radius_mm: pos(fillets),
                chamfer_max_width_mm: pos(chamfers),
                small_part_max_volume_mm3: pos(small_parts),
                box_fill_ratio: pos(box_ratio),
                unify: true,
            };
            let text = std::fs::read_to_string(&input)
                .with_context(|| format!("reading {}", input.display()))?;
            let (step, rep) = ferrotherm_io::defeature::defeature_step(&text, &opt)
                .map_err(anyhow::Error::msg)?;
            std::fs::write(&output, step)?;
            println!("{}", rep.summary());
            for p in &rep.parts {
                if p.removed {
                    println!(
                        "  {} ×{}: dropped ({:.1} mm³)",
                        p.name, p.instances, p.volume_before_mm3
                    );
                    continue;
                }
                println!(
                    "  {} ×{}: holes {}, bosses {}, fillets {}, chamfers {}{}{} · faces {} → {} · volume {:.1} → {:.1} mm³",
                    p.name,
                    p.instances,
                    p.holes,
                    p.bosses,
                    p.fillets,
                    p.chamfers,
                    if p.skipped > 0 { format!(", {} kept", p.skipped) } else { String::new() },
                    if p.boxed { ", boxed" } else { "" },
                    p.faces_before,
                    p.faces_after,
                    p.volume_before_mm3,
                    p.volume_after_mm3
                );
            }
            if let Some(r) = report {
                std::fs::write(&r, serde_json::to_string_pretty(&rep)?)?;
            }
            println!("wrote {}", output.display());
        }
        Cmd::Pcb {
            thickness,
            layers,
            oz,
            coverage,
            vias,
            dielectric,
        } => {
            let lib = library(&cli.libraries)?;
            let s = PcbStack {
                thickness_mm: thickness,
                dielectric,
                copper: "cu-c11000".into(),
                copper_layers: vec![],
                layers: Some(layers),
                copper_oz: Some(oz),
                coverage: Some(coverage),
                via_fraction: vias,
                normal: "z".into(),
            };
            let e = s.effective(&lib)?;
            println!("in-plane k     : {:.3} W/(m K)", e.k_in_plane);
            println!("through-plane k: {:.3} W/(m K)", e.k_through);
            println!("density        : {:.0} kg/m³", e.density);
            println!("cp             : {:.0} J/(kg K)", e.cp);
            println!("copper total   : {:.0} µm", e.copper_thickness_m * 1e6);
        }
    }
    Ok(())
}
