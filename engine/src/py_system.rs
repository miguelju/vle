//! The persistent `System` pyclass — Milestone 10 (Phases 16–17).
//!
//! Every M5–M9 binding in [`crate::py_bindings`] is a *free function* that
//! rebuilds its `Component` vector on each call. That is fine for a demo,
//! but the per-call rebuild (allocate strings/vecs, re-validate shapes)
//! dominates once Python starts calling in a loop. This module is the
//! Track-D answer (PERFORMANCE_PROPOSAL.md):
//!
//! - [`System`] is a `#[pyclass]` that owns the component list and every
//!   model selection **once**, at construction. Each method borrows that
//!   state into a [`SystemSpec`] (a cheap `Copy` of slices) — no per-call
//!   `Component` reconstruction ever happens again.
//! - The `*_batch` methods take **numpy arrays in and return numpy arrays
//!   out** (rust-numpy). Input arrays are read as zero-copy slices; there
//!   is exactly one FFI crossing per *array*, not per state point.
//! - Batch kernels run inside [`Python::allow_threads`] (the GIL is
//!   released) and fan out across cores with **rayon**. Isothermal-flash
//!   batches are **warm-started**: within each contiguous chunk, point
//!   `i+1` is seeded with point `i`'s converged K-values (§J, §M), which
//!   typically halves the iteration count on smooth property sweeps.
//!
//! ## Educational notes (Rust idioms used here)
//!
//! - `#[pyclass]` turns a plain Rust struct into a Python class; the
//!   `#[pymethods]` block below it defines what Python sees as methods.
//! - `Option<&[f64]>` ("maybe a slice") models Python's `None`-able
//!   arguments at zero cost — no allocation when the argument is absent.
//! - The `PointOut` struct is a plain "struct of results" for one batch
//!   point. The rayon workers copy each one straight into a [`BatchOut`] —
//!   flat, column-per-output buffers (struct-of-arrays) — and the numpy
//!   arrays are built from those buffers *after* the GIL-released section,
//!   which keeps every Python API call outside it (a PyO3 requirement).
//!
//! ## Units
//!
//! Canonical engine units throughout: T in **K**, P in **kPa absolute**,
//! molar enthalpy in **kJ/kmol**, molar entropy in **kJ/(kmol·K)**,
//! molar volume in **cm³/mol** (except the critical point's Vc, reported
//! in **m³/kmol** to match the thesis tables).

use numpy::{
    IntoPyArray, PyArray1, PyArray2, PyArrayMethods, PyReadonlyArray1, PyReadonlyArray2,
    PyUntypedArrayMethods,
};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use rayon::prelude::*;

use crate::activity::ActivityModel;
use crate::eos::{CubicEos, LiquidModel, PhaseId, VaporModel};
use crate::flash::adiabatic::flash_adiabatic;
use crate::flash::bubble::{
    SaturationResult, bubble_pressure, bubble_pressure_from, bubble_temperature,
    bubble_temperature_from,
};
use crate::flash::critical::critical_point;
use crate::flash::dew::{dew_pressure, dew_pressure_from, dew_temperature, dew_temperature_from};
use crate::flash::envelope::trace_envelope;
use crate::flash::isothermal::flash_isothermal_warm;
use crate::flash::stability::{Stability, stability_analysis};
use crate::flash::{FlashError, SystemSpec, k_values};
use crate::mixing::MixingRule;
use crate::mixture::{MixtureSpec, ln_phi_mix, z_mix};
use crate::types::Component;

/// Map a [`FlashError`] to a Python exception (same policy as
/// `py_bindings::map_flash_err`, duplicated here to keep the modules
/// independently readable).
fn flash_err(e: FlashError) -> PyErr {
    match e {
        // Bad-argument errors surface as Python `ValueError`; genuine runtime
        // failures (non-convergence, thermodynamic breakdown) as `RuntimeError`.
        FlashError::Dimension(_)
        | FlashError::InvalidInput(_)
        | FlashError::Unsupported(_)
        | FlashError::NoRachfordRiceRoot { .. } => PyValueError::new_err(e.to_string()),
        _ => PyRuntimeError::new_err(e.to_string()),
    }
}

fn mix_err(e: crate::mixture::MixError) -> PyErr {
    match e {
        crate::mixture::MixError::Dimension(_) | crate::mixture::MixError::Unsupported(_) => {
            PyValueError::new_err(e.to_string())
        }
        _ => PyRuntimeError::new_err(e.to_string()),
    }
}

fn refinery_err(e: crate::refinery::RefineryError) -> PyErr {
    if crate::refinery::refinery_error_is_input(&e) {
        PyValueError::new_err(e.to_string())
    } else {
        PyRuntimeError::new_err(e.to_string())
    }
}

fn parse_phase(s: &str) -> PyResult<PhaseId> {
    match s.to_ascii_lowercase().as_str() {
        "vapor" | "v" | "gas" => Ok(PhaseId::Vapor),
        "liquid" | "l" => Ok(PhaseId::Liquid),
        other => Err(PyValueError::new_err(format!(
            "phase must be 'vapor' or 'liquid' (got {other:?})"
        ))),
    }
}

/// Persistent VLE system handle: components + model selections, built once.
///
/// Python-visible as `vle._engine.System`. The high-level `vle.System`
/// Python class wraps this with name-based component lookup, result
/// dataclasses, and plotting helpers; this pyclass is the FFI workhorse.
#[pyclass(name = "System", module = "vle._engine")]
pub struct System {
    components: Vec<Component>,
    vapor: VaporModel,
    liquid: LiquidModel,
    mixing_rule: MixingRule,
    kij: Vec<Vec<f64>>,
    aij: Vec<Vec<f64>>,
    /// NRTL non-randomness matrix αᵢⱼ (N×N, symmetric); empty ⇒ ignored.
    alpha: Vec<Vec<f64>>,
    vl: Vec<f64>,
    delta: Vec<f64>,
    ge_model: Option<ActivityModel>,
    /// Ideal-gas reference temperature in **K** (enthalpy/entropy zero).
    t_ref: f64,
    /// Ideal-gas reference pressure in **kPa absolute**.
    p_ref: f64,
}

/// One batch point's outputs, moved out of the GIL-released region.
struct PointOut {
    value: f64,
    beta: f64,
    comp_a: Vec<f64>,
    comp_b: Vec<f64>,
    k: Vec<f64>,
    iterations: u64,
    two_phase: bool,
    converged: bool,
}

impl PointOut {
    /// A NaN-filled "this point failed" marker of width `n`.
    fn failed(n: usize) -> Self {
        Self {
            value: f64::NAN,
            beta: f64::NAN,
            comp_a: vec![f64::NAN; n],
            comp_b: vec![f64::NAN; n],
            k: vec![f64::NAN; n],
            iterations: 0,
            two_phase: false,
            converged: false,
        }
    }
}

impl System {
    /// Borrow the owned state into the slice-based [`SystemSpec`] the flash
    /// drivers consume. Cheap (`Copy` of pointers) — called per method.
    fn spec(&self) -> SystemSpec<'_> {
        SystemSpec {
            components: &self.components,
            vapor: self.vapor,
            liquid: self.liquid,
            mixing_rule: self.mixing_rule,
            kij: &self.kij,
            aij: &self.aij,
            alpha: &self.alpha,
            vl: &self.vl,
            delta: &self.delta,
            sat_models: &[],
            ge_model: self.ge_model,
        }
    }

    /// The cubic EOS modeling `phase`, or a `ValueError` if that phase is
    /// not EOS-modeled (property methods need a PVT model to evaluate).
    fn phase_eos(&self, phase: PhaseId) -> PyResult<CubicEos> {
        let model_eos = match phase {
            PhaseId::Vapor => match self.vapor {
                VaporModel::Cubic(eos) => Some(eos),
                _ => None,
            },
            PhaseId::Liquid => match self.liquid {
                LiquidModel::Cubic(eos) => Some(eos),
                _ => None,
            },
        };
        model_eos.ok_or_else(|| {
            PyValueError::new_err(
                "this property needs a cubic EOS on the requested phase \
                 (construct the System with vapor_kind/liquid_kind='cubic')",
            )
        })
    }

    fn mixture_spec(&self, eos: CubicEos) -> MixtureSpec<'_> {
        // `SystemSpec::mixture_spec` is pub(crate), so we can reuse the
        // GE-spec assembly logic it encapsulates.
        self.spec().mixture_spec(eos)
    }

    fn check_width(&self, what: &str, len: usize) -> PyResult<()> {
        if len != self.components.len() {
            return Err(PyValueError::new_err(format!(
                "{what} has {len} entries but the system has {} components",
                self.components.len()
            )));
        }
        Ok(())
    }
}

/// Reject a state the property methods cannot mean anything for: T (**K**) or
/// P (**kPa absolute**) not finite and positive.
fn check_state(t: f64, p: f64) -> PyResult<()> {
    crate::flash::check_positive("T (K)", t).map_err(flash_err)?;
    crate::flash::check_positive("P (kPa)", p).map_err(flash_err)
}

/// Reject a phase composition that is negative, not finite or does not sum
/// to 1 — the rule the flash methods apply to their feed.
fn check_phase(name: &str, w: &[f64]) -> PyResult<()> {
    crate::flash::check_composition(name, w).map_err(flash_err)
}

/// The K-value methods take trial compositions, which an outer iteration may
/// pass before normalizing; only entries no phase can have are rejected.
fn check_trial(name: &str, w: &[f64]) -> PyResult<()> {
    match w.iter().position(|&a| !a.is_finite() || a < 0.0) {
        None => Ok(()),
        Some(i) => Err(PyValueError::new_err(format!("{name}[{i}]={}", w[i]))),
    }
}

/// Broadcast helper: `m`-point batches accept per-point arrays of length
/// `m` or a length-1 array reused for every point (numpy-style broadcast).
fn bcast(arr: &[f64], i: usize) -> f64 {
    if arr.len() == 1 { arr[0] } else { arr[i] }
}

/// Validate two broadcastable input arrays and return the batch size `m`.
fn batch_len(a: usize, b: usize) -> PyResult<usize> {
    match (a, b) {
        (x, y) if x == y => Ok(x),
        (1, y) => Ok(y),
        (x, 1) => Ok(x),
        (x, y) => Err(PyValueError::new_err(format!(
            "array lengths {x} and {y} are not broadcastable (equal or 1)"
        ))),
    }
}

/// Run `f` over `0..m` with rayon, preserving order, sequential within
/// chunks so `f` may warm-start from its chunk-local predecessor via the
/// mutable carry each chunk owns.
///
/// `Carry` is the warm-start state (e.g. the previous converged K vector);
/// each chunk starts with `Carry::default()` (cold) and threads it through
/// its own points in order. With `parallel=false` there is exactly one
/// chunk, i.e. one fully warm-started sequential chain.
fn chunked_run<Carry: Default + Send>(
    m: usize,
    n: usize,
    parallel: bool,
    want_comp_b: bool,
    f: impl (Fn(usize, &mut Carry) -> PointOut) + Sync,
) -> BatchOut {
    let mut out = BatchOut::new(m, n, want_comp_b);
    if m == 0 {
        return out;
    }
    let n_chunks = if parallel {
        rayon::current_num_threads().min(m).max(1)
    } else {
        1
    };
    let chunk_size = m.div_ceil(n_chunks);
    // Each chunk is an independent warm-start chain writing into its own
    // disjoint window of every output column, so no reordering or
    // concatenation is needed afterwards.
    out.chunks(chunk_size).into_par_iter().for_each(|mut c| {
        let mut carry = Carry::default();
        for local in 0..c.len() {
            c.write(local, f(c.lo + local, &mut carry));
        }
    });
    out
}

/// Struct-of-arrays output of a batch run (`OPTIMIZATION_PLAN_PART2.md`
/// §9): one flat buffer per output column, length `m` for scalars and
/// `m × n` (row-major, row = point) for compositions and K.
///
/// Before this, the workers returned a `Vec<PointOut>` that was flattened,
/// then every row was cloned into a `Vec<Vec<f64>>` and copied again into
/// numpy — all single-threaded after the parallel region, and 19–23 % of a
/// parallel 200 000-point call. Now the copy happens on the worker that
/// computed the point, and the 2-D numpy arrays reuse these buffers.
struct BatchOut {
    n: usize,
    value: Vec<f64>,
    beta: Vec<f64>,
    comp_a: Vec<f64>,
    /// Empty (length 0) when the method has no second composition — the
    /// saturation batches report only the incipient phase.
    comp_b: Vec<f64>,
    k: Vec<f64>,
    iterations: Vec<u64>,
    two_phase: Vec<bool>,
    converged: Vec<bool>,
}

/// One chunk's disjoint mutable window into every [`BatchOut`] column.
/// `lo` is the global index of the chunk's first point.
struct ChunkOut<'a> {
    lo: usize,
    n: usize,
    value: &'a mut [f64],
    beta: &'a mut [f64],
    comp_a: &'a mut [f64],
    comp_b: &'a mut [f64],
    k: &'a mut [f64],
    iterations: &'a mut [u64],
    two_phase: &'a mut [bool],
    converged: &'a mut [bool],
}

/// Split the first `len` items off a mutable slice, leaving the rest in
/// place. `mem::take` moves the borrow out so the two halves can live on
/// independently (the standard way to carve a `&mut [T]` in a loop).
fn split_off<'a, T>(rest: &mut &'a mut [T], len: usize) -> &'a mut [T] {
    let (head, tail) = std::mem::take(rest).split_at_mut(len);
    *rest = tail;
    head
}

impl BatchOut {
    fn new(m: usize, n: usize, want_comp_b: bool) -> Self {
        Self {
            n,
            value: vec![f64::NAN; m],
            beta: vec![f64::NAN; m],
            comp_a: vec![f64::NAN; m * n],
            comp_b: if want_comp_b {
                vec![f64::NAN; m * n]
            } else {
                Vec::new()
            },
            k: vec![f64::NAN; m * n],
            iterations: vec![0; m],
            two_phase: vec![false; m],
            converged: vec![false; m],
        }
    }

    /// Carve every column into consecutive windows of `chunk_size` points.
    fn chunks(&mut self, chunk_size: usize) -> Vec<ChunkOut<'_>> {
        let n = self.n;
        let m = self.value.len();
        let has_b = !self.comp_b.is_empty();
        let (mut value, mut beta) = (&mut self.value[..], &mut self.beta[..]);
        let (mut comp_a, mut comp_b) = (&mut self.comp_a[..], &mut self.comp_b[..]);
        let mut k = &mut self.k[..];
        let mut iterations = &mut self.iterations[..];
        let mut two_phase = &mut self.two_phase[..];
        let mut converged = &mut self.converged[..];
        let mut chunks = Vec::with_capacity(m.div_ceil(chunk_size));
        let mut lo = 0;
        while lo < m {
            let len = chunk_size.min(m - lo);
            chunks.push(ChunkOut {
                lo,
                n,
                value: split_off(&mut value, len),
                beta: split_off(&mut beta, len),
                comp_a: split_off(&mut comp_a, len * n),
                comp_b: split_off(&mut comp_b, if has_b { len * n } else { 0 }),
                k: split_off(&mut k, len * n),
                iterations: split_off(&mut iterations, len),
                two_phase: split_off(&mut two_phase, len),
                converged: split_off(&mut converged, len),
            });
            lo += len;
        }
        chunks
    }
}

impl ChunkOut<'_> {
    fn len(&self) -> usize {
        self.value.len()
    }

    /// Copy point `local` (chunk-relative) into the columns. A composition
    /// the point does not carry (e.g. `comp_b` of a saturation point) is
    /// left as NaN; one the batch does not store is ignored.
    fn write(&mut self, local: usize, p: PointOut) {
        let n = self.n;
        self.value[local] = p.value;
        self.beta[local] = p.beta;
        let row = local * n..(local + 1) * n;
        if p.comp_a.len() == n {
            self.comp_a[row.clone()].copy_from_slice(&p.comp_a);
        }
        if !self.comp_b.is_empty() && p.comp_b.len() == n {
            self.comp_b[row.clone()].copy_from_slice(&p.comp_b);
        }
        if p.k.len() == n {
            self.k[row].copy_from_slice(&p.k);
        }
        self.iterations[local] = p.iterations;
        self.two_phase[local] = p.two_phase;
        self.converged[local] = p.converged;
    }
}

/// An `m × n` numpy array from a flat row-major buffer, without copying it
/// a second time: the `Vec` becomes a 1-D numpy array (ownership moves to
/// Python) and the reshape to 2-D is a view of the same contiguous memory.
fn flat_to_2d<'py>(py: Python<'py>, v: Vec<f64>, n: usize) -> PyResult<Bound<'py, PyArray2<f64>>> {
    let m = v.len().checked_div(n).unwrap_or(0);
    v.into_pyarray_bound(py).reshape([m, n])
}

/// Assemble the `(values, incipient, k, converged)` numpy tuple shared by
/// the four bubble/dew batch methods.
type SatBatch<'py> = (
    Bound<'py, PyArray1<f64>>,
    Bound<'py, PyArray2<f64>>,
    Bound<'py, PyArray2<f64>>,
    Bound<'py, PyArray1<bool>>,
);

fn sat_batch_out<'py>(py: Python<'py>, out: BatchOut) -> PyResult<SatBatch<'py>> {
    let n = out.n;
    Ok((
        out.value.into_pyarray_bound(py),
        flat_to_2d(py, out.comp_a, n)?,
        flat_to_2d(py, out.k, n)?,
        out.converged.into_pyarray_bound(py),
    ))
}

#[pymethods]
impl System {
    /// Build a persistent System.
    ///
    /// Parallel per-component arrays (`tcs` K, `pcs` kPa abs, `omegas`) plus
    /// the model selectors used by every M9 flash binding. Optional
    /// per-component data: `psat_coeffs` (reduced Antoine `[a1,a2,a3]`),
    /// `vl` (liquid molar volume, cm³/mol), `cp_coeffs` (N×5 ideal-Cp/R
    /// polynomial rows), `tbs` (normal boiling T, K), `names`.
    /// `zcs`, `prsv_k1s` and `polar` (`[m, n, g]` rows) are the constants some
    /// EOS variants read; a selected model that lacks one it needs is a
    /// `ValueError` here.
    /// `t_ref`/`p_ref` set the ideal-gas enthalpy/entropy reference state
    /// (K, kPa abs).
    #[new]
    #[pyo3(signature = (tcs, pcs, omegas, vapor_kind="cubic", liquid_kind="cubic",
        vapor_eos=None, liquid_eos=None, liquid_activity=None,
        mixing_rule=MixingRule::Classical, kij=vec![], aij=vec![], alpha=vec![],
        vl=vec![], delta=vec![], psat_coeffs=vec![], cp_coeffs=vec![], tbs=vec![],
        names=vec![], ge_model=None, t_ref=298.15, p_ref=101.325,
        mws=vec![], watson_ks=vec![], zras=vec![], zcs=vec![], prsv_k1s=vec![],
        polar=vec![]))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        tcs: Vec<f64>,
        pcs: Vec<f64>,
        omegas: Vec<f64>,
        vapor_kind: &str,
        liquid_kind: &str,
        vapor_eos: Option<CubicEos>,
        liquid_eos: Option<CubicEos>,
        liquid_activity: Option<ActivityModel>,
        mixing_rule: MixingRule,
        kij: Vec<Vec<f64>>,
        aij: Vec<Vec<f64>>,
        alpha: Vec<Vec<f64>>,
        vl: Vec<f64>,
        delta: Vec<f64>,
        psat_coeffs: Vec<Vec<f64>>,
        cp_coeffs: Vec<Vec<f64>>,
        tbs: Vec<f64>,
        names: Vec<String>,
        ge_model: Option<ActivityModel>,
        t_ref: f64,
        p_ref: f64,
        mws: Vec<f64>,
        watson_ks: Vec<f64>,
        zras: Vec<f64>,
        zcs: Vec<f64>,
        prsv_k1s: Vec<f64>,
        polar: Vec<[f64; 3]>,
    ) -> PyResult<Self> {
        let n = tcs.len();
        if pcs.len() != n || omegas.len() != n {
            return Err(PyValueError::new_err(
                "tcs, pcs, omegas must have the same length",
            ));
        }
        for (label, len) in [
            ("vl", vl.len()),
            ("delta", delta.len()),
            ("psat_coeffs", psat_coeffs.len()),
            ("cp_coeffs", cp_coeffs.len()),
            ("tbs", tbs.len()),
            ("names", names.len()),
            ("mws", mws.len()),
            ("watson_ks", watson_ks.len()),
            ("zras", zras.len()),
            ("zcs", zcs.len()),
            ("prsv_k1s", prsv_k1s.len()),
            ("polar", polar.len()),
        ] {
            if len != 0 && len != n {
                return Err(PyValueError::new_err(format!(
                    "{label} must be empty or have one entry per component ({n})"
                )));
            }
        }
        let components: Vec<Component> = (0..n)
            .map(|i| {
                let mut c = Component {
                    name: names.get(i).cloned().unwrap_or_default(),
                    tc: tcs[i],
                    pc: pcs[i],
                    omega: omegas[i],
                    tb: tbs.get(i).copied().unwrap_or(0.0),
                    psat_coeffs: psat_coeffs.get(i).cloned().unwrap_or_default(),
                    liquid_volume: vl.get(i).copied().unwrap_or(0.0),
                    solubility_param: delta.get(i).copied().unwrap_or(0.0),
                    // M20: mass basis for Peneloux densities, the Watson K
                    // for Braun K10's Maxwell-Bonnell correction, a measured
                    // Rackett Z_RA for the Peneloux shift.
                    mw: mws.get(i).copied().unwrap_or(0.0),
                    watson_k: watson_ks.get(i).copied().unwrap_or(0.0),
                    zra: zras.get(i).copied().unwrap_or(0.0),
                    // Constants only some α functions read (VdWVald1989, PRSV
                    // and the Mathias–Naumann family).
                    zc: zcs.get(i).copied().unwrap_or(0.0),
                    prsv_k1: prsv_k1s.get(i).copied().unwrap_or(0.0),
                    m_polar: polar.get(i).map_or(0.0, |c| c[0]),
                    n_polar: polar.get(i).map_or(0.0, |c| c[1]),
                    g_polar: polar.get(i).map_or(0.0, |c| c[2]),
                    ..Component::default()
                };
                if let Some(row) = cp_coeffs.get(i) {
                    if row.len() == 5 {
                        c.cp_coeffs = [row[0], row[1], row[2], row[3], row[4]];
                    } else if !row.is_empty() {
                        return Err(PyValueError::new_err(
                            "each cp_coeffs row must have exactly 5 entries",
                        ));
                    }
                }
                Ok(c)
            })
            .collect::<PyResult<_>>()?;

        // Resolve the model tags exactly like the free-function bindings.
        let vapor = match vapor_kind.to_ascii_lowercase().as_str() {
            "ideal" | "idealgas" | "ideal_gas" => VaporModel::IdealGas,
            "virial" => VaporModel::Virial,
            "cubic" | "eos" => VaporModel::Cubic(
                vapor_eos
                    .ok_or_else(|| PyValueError::new_err("vapor_kind='cubic' needs vapor_eos"))?,
            ),
            other => {
                return Err(PyValueError::new_err(format!(
                    "vapor_kind must be 'ideal', 'virial', or 'cubic' (got {other:?})"
                )));
            }
        };
        let liquid = match liquid_kind.to_ascii_lowercase().as_str() {
            "ideal" | "idealsolution" | "ideal_solution" => LiquidModel::IdealSolution,
            "cubic" | "eos" => LiquidModel::Cubic(
                liquid_eos
                    .ok_or_else(|| PyValueError::new_err("liquid_kind='cubic' needs liquid_eos"))?,
            ),
            "activity" | "gamma" => LiquidModel::Activity(liquid_activity.ok_or_else(|| {
                PyValueError::new_err("liquid_kind='activity' needs liquid_activity")
            })?),
            "chao_seader" | "chaoseader" => LiquidModel::ChaoSeader,
            "grayson_streed" | "graysonstreed" | "gs" => LiquidModel::GraysonStreed,
            "bk10" | "braun_k10" | "braunk10" => LiquidModel::BraunK10,
            other => {
                return Err(PyValueError::new_err(format!(
                    "liquid_kind must be 'ideal', 'cubic', 'activity', 'chao_seader', \
                     'grayson_streed', or 'bk10' (got {other:?})"
                )));
            }
        };

        let system = Self {
            components,
            vapor,
            liquid,
            mixing_rule,
            kij,
            aij,
            alpha,
            vl,
            delta,
            ge_model,
            t_ref,
            p_ref,
        };
        // Missing model parameters surface here, not as a panic or a wrong
        // number in the first calculation.
        system.spec().validate().map_err(flash_err)?;
        Ok(system)
    }

    /// Number of components in the system.
    #[getter]
    fn n_components(&self) -> usize {
        self.components.len()
    }

    /// Component names (empty strings where not provided).
    #[getter]
    fn names(&self) -> Vec<String> {
        self.components.iter().map(|c| c.name.clone()).collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "System(n={}, vapor={:?}, liquid={:?}, rule={:?})",
            self.components.len(),
            self.vapor,
            self.liquid,
            self.mixing_rule
        )
    }

    // ── Scalar methods ────────────────────────────────────────────────

    /// Equilibrium ratios `Kᵢ = yᵢ/xᵢ` at trial `(t [K], p [kPa], x, y)`.
    fn k_values(&self, t: f64, p: f64, x: Vec<f64>, y: Vec<f64>) -> PyResult<Vec<f64>> {
        check_state(t, p)?;
        check_trial("x", &x)?;
        check_trial("y", &y)?;
        k_values(&self.spec(), t, p, &x, &y).map_err(flash_err)
    }

    /// Isothermal (PT) flash. `t` in **K**, `p` in **kPa abs**. Optional
    /// `k_init` warm-starts the K-loop (e.g. a neighboring point's K).
    /// Returns `(beta, x, y, k, iterations, two_phase)`.
    #[pyo3(signature = (t, p, z, k_init=None, tol=1e-10, max_iter=200))]
    fn flash_pt(
        &self,
        t: f64,
        p: f64,
        z: Vec<f64>,
        k_init: Option<Vec<f64>>,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<(f64, Vec<f64>, Vec<f64>, Vec<f64>, usize, bool)> {
        self.check_width("z", z.len())?;
        let r = flash_isothermal_warm(&self.spec(), t, p, &z, k_init.as_deref(), tol, max_iter)
            .map_err(flash_err)?;
        Ok((r.beta, r.x, r.y, r.k, r.iterations, r.two_phase))
    }

    /// Bubble pressure at fixed `t` [K] and liquid `x`.
    /// Returns `(p [kPa], y, k)`.
    ///
    /// `guess` (kPa) and `k_guess` warm-start the solve from a nearby
    /// answer (e.g. the previous stage's); the result is the same as the
    /// cold solve, only the cost changes.
    #[pyo3(signature = (x, t, tol=1e-9, max_iter=200, guess=None, k_guess=None))]
    fn bubble_pressure(
        &self,
        x: Vec<f64>,
        t: f64,
        tol: f64,
        max_iter: usize,
        guess: Option<f64>,
        k_guess: Option<Vec<f64>>,
    ) -> PyResult<(f64, Vec<f64>, Vec<f64>)> {
        let spec = self.spec();
        let r = match guess {
            Some(g) => bubble_pressure_from(&spec, t, &x, g, k_guess.as_deref(), tol, max_iter),
            None => bubble_pressure(&spec, t, &x, tol, max_iter),
        }
        .map_err(flash_err)?;
        Ok((r.value, r.incipient, r.k))
    }

    /// Bubble temperature at fixed `p` [kPa abs] and liquid `x`.
    /// Returns `(t [K], y, k)`.
    ///
    /// `guess` (K) and `k_guess` warm-start the solve from a nearby
    /// answer (e.g. the previous stage's); the result is the same as the
    /// cold solve, only the cost changes.
    #[pyo3(signature = (x, p, tol=1e-9, max_iter=200, guess=None, k_guess=None))]
    fn bubble_temperature(
        &self,
        x: Vec<f64>,
        p: f64,
        tol: f64,
        max_iter: usize,
        guess: Option<f64>,
        k_guess: Option<Vec<f64>>,
    ) -> PyResult<(f64, Vec<f64>, Vec<f64>)> {
        let spec = self.spec();
        let r = match guess {
            Some(g) => bubble_temperature_from(&spec, p, &x, g, k_guess.as_deref(), tol, max_iter),
            None => bubble_temperature(&spec, p, &x, tol, max_iter),
        }
        .map_err(flash_err)?;
        Ok((r.value, r.incipient, r.k))
    }

    /// Dew pressure at fixed `t` [K] and vapor `y`. Returns `(p [kPa], x, k)`.
    ///
    /// `guess` (kPa) and `k_guess` warm-start the solve from a nearby
    /// answer (e.g. the previous stage's); the result is the same as the
    /// cold solve, only the cost changes.
    #[pyo3(signature = (y, t, tol=1e-9, max_iter=200, guess=None, k_guess=None))]
    fn dew_pressure(
        &self,
        y: Vec<f64>,
        t: f64,
        tol: f64,
        max_iter: usize,
        guess: Option<f64>,
        k_guess: Option<Vec<f64>>,
    ) -> PyResult<(f64, Vec<f64>, Vec<f64>)> {
        let spec = self.spec();
        let r = match guess {
            Some(g) => dew_pressure_from(&spec, t, &y, g, k_guess.as_deref(), tol, max_iter),
            None => dew_pressure(&spec, t, &y, tol, max_iter),
        }
        .map_err(flash_err)?;
        Ok((r.value, r.incipient, r.k))
    }

    /// Dew temperature at fixed `p` [kPa abs] and vapor `y`.
    /// Returns `(t [K], x, k)`.
    ///
    /// `guess` (K) and `k_guess` warm-start the solve from a nearby
    /// answer (e.g. the previous stage's); the result is the same as the
    /// cold solve, only the cost changes.
    #[pyo3(signature = (y, p, tol=1e-9, max_iter=200, guess=None, k_guess=None))]
    fn dew_temperature(
        &self,
        y: Vec<f64>,
        p: f64,
        tol: f64,
        max_iter: usize,
        guess: Option<f64>,
        k_guess: Option<Vec<f64>>,
    ) -> PyResult<(f64, Vec<f64>, Vec<f64>)> {
        let spec = self.spec();
        let r = match guess {
            Some(g) => dew_temperature_from(&spec, p, &y, g, k_guess.as_deref(), tol, max_iter),
            None => dew_temperature(&spec, p, &y, tol, max_iter),
        }
        .map_err(flash_err)?;
        Ok((r.value, r.incipient, r.k))
    }

    /// Adiabatic (PH) flash — φ-φ cubic systems only. `p` in kPa abs,
    /// `h_feed` in kJ/kmol, `[t_lo, t_hi]` the temperature bracket in K.
    /// Returns `(t, beta, x, y, enthalpy)`.
    #[pyo3(signature = (p, z, h_feed, t_lo, t_hi, tol=1e-4, max_iter=200))]
    #[allow(clippy::too_many_arguments)]
    fn flash_ph(
        &self,
        p: f64,
        z: Vec<f64>,
        h_feed: f64,
        t_lo: f64,
        t_hi: f64,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<(f64, f64, Vec<f64>, Vec<f64>, f64)> {
        self.check_width("z", z.len())?;
        let r = flash_adiabatic(
            &self.spec(),
            p,
            &z,
            h_feed,
            self.t_ref,
            self.p_ref,
            t_lo,
            t_hi,
            tol,
            max_iter,
        )
        .map_err(flash_err)?;
        Ok((r.t, r.flash.beta, r.flash.x, r.flash.y, r.enthalpy))
    }

    /// Mixture critical point (Heidemann §G) — cubic + classical mixing.
    /// Returns `(Tc [K], Pc [kPa], Vc [m³/kmol])`. `t_init=0` uses the
    /// mole-fraction-average Tc as the initial guess.
    #[pyo3(signature = (z, t_init=0.0, max_iter=200))]
    fn critical_point(
        &self,
        z: Vec<f64>,
        t_init: f64,
        max_iter: usize,
    ) -> PyResult<(f64, f64, f64)> {
        self.check_width("z", z.len())?;
        let cp = critical_point(&self.spec(), &z, t_init, max_iter).map_err(flash_err)?;
        Ok((cp.tc, cp.pc, cp.vc))
    }

    /// Trace the (T, P) phase envelope at composition `z` (§K continuation).
    /// Returns a list of `(T [K], P [kPa])` tuples.
    #[pyo3(signature = (z, p_start=100.0, max_points=60))]
    fn trace_envelope(
        &self,
        z: Vec<f64>,
        p_start: f64,
        max_points: usize,
    ) -> PyResult<Vec<(f64, f64)>> {
        self.check_width("z", z.len())?;
        let pts = trace_envelope(&self.spec(), &z, p_start, max_points).map_err(flash_err)?;
        Ok(pts.into_iter().map(|p| (p.t, p.p)).collect())
    }

    /// Tangent-plane-distance stability test at `(t [K], p [kPa])` —
    /// cubic systems only. Returns `(is_stable, trial_k, tpd)`. Raises when
    /// the trials hit `max_iter` without a verdict (see
    /// `flash::stability::stability_analysis`).
    #[pyo3(signature = (z, t, p, max_iter=1000))]
    fn stability(
        &self,
        z: Vec<f64>,
        t: f64,
        p: f64,
        max_iter: usize,
    ) -> PyResult<(bool, Vec<f64>, f64)> {
        self.check_width("z", z.len())?;
        match stability_analysis(&self.spec(), t, p, &z, max_iter).map_err(flash_err)? {
            Stability::Stable => Ok((true, vec![], 0.0)),
            Stability::Unstable { trial_k, tpd } => Ok((false, trial_k, tpd)),
        }
    }

    /// Mixture compressibility factor Z of `phase` ("vapor"/"liquid") at
    /// `(t [K], p [kPa])`, composition `x`. Needs a cubic model on that phase.
    fn z_factor(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<f64> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        z_mix(&self.mixture_spec(eos), t, p, &x, ph).map_err(mix_err)
    }

    /// Partial fugacity coefficients ln φ̂ᵢ of `phase` at `(t, p, x)`.
    fn ln_phi(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<Vec<f64>> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        ln_phi_mix(&self.mixture_spec(eos), t, p, &x, ph).map_err(mix_err)
    }

    /// ∂ln φ̂ᵢ/∂T of `phase` at `(t [K], p [kPa], x)`, in **1/K** (M12.3).
    /// Exact (dual AD). Needs a cubic model on that phase.
    fn d_ln_phi_d_t(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<Vec<f64>> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        crate::mixture::d_ln_phi_d_t(&self.mixture_spec(eos), t, p, &x, ph).map_err(mix_err)
    }

    /// ∂ln φ̂ᵢ/∂P of `phase` at `(t [K], p [kPa], x)`, in **1/kPa** (M12.3).
    /// Exact (dual AD). Needs a cubic model on that phase.
    fn d_ln_phi_d_p(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<Vec<f64>> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        crate::mixture::d_ln_phi_d_p(&self.mixture_spec(eos), t, p, &x, ph).map_err(mix_err)
    }

    /// K-values and their exact T/P derivatives at `(t [K], p [kPa])` given
    /// trial phase compositions `x` (liquid) and `y` (vapor) (M12.3).
    ///
    /// Returns `(k, d_ln_k_d_t [1/K], d_ln_k_d_p [1/kPa])`. Dispatches on the
    /// System's liquid/vapor model exactly like [`Self::k_values`].
    fn k_values_with_derivs(
        &self,
        t: f64,
        p: f64,
        x: Vec<f64>,
        y: Vec<f64>,
    ) -> PyResult<(Vec<f64>, Vec<f64>, Vec<f64>)> {
        check_state(t, p)?;
        check_trial("x", &x)?;
        check_trial("y", &y)?;
        let kv =
            crate::flash::k_values_with_derivs(&self.spec(), t, p, &x, &y).map_err(flash_err)?;
        Ok((kv.k, kv.d_ln_k_d_t, kv.d_ln_k_d_p))
    }

    /// K-values and their exact temperature derivative only, at
    /// `(t [K], p [kPa])` for trial compositions `x` (liquid), `y` (vapor).
    ///
    /// Returns `(k, d_ln_k_d_t [1/K])` — the same numbers as
    /// [`Self::k_values_with_derivs`], without paying for ∂/∂P.
    fn k_values_with_t_derivs(
        &self,
        t: f64,
        p: f64,
        x: Vec<f64>,
        y: Vec<f64>,
    ) -> PyResult<(Vec<f64>, Vec<f64>)> {
        check_state(t, p)?;
        check_trial("x", &x)?;
        check_trial("y", &y)?;
        let kv =
            crate::flash::k_values_with_t_derivs(&self.spec(), t, p, &x, &y).map_err(flash_err)?;
        Ok((kv.k, kv.d_ln_k_d_t))
    }

    /// One stage's thermodynamics in one call at `(t [K], p [kPa], x, y)`:
    /// K-values, ∂ln K/∂T, and H and Cp of both phases
    /// (`OPTIMIZATION_PLAN_PART2.md` §10).
    ///
    /// Returns `(k, d_ln_k_d_t [1/K], h_liquid [kJ/kmol],
    /// cp_liquid [kJ/(kmol·K)], h_vapor [kJ/kmol], cp_vapor [kJ/(kmol·K)])`.
    /// Enthalpies are relative to the System's `t_ref`. For a cubic liquid
    /// and vapor this is one second-order dual pass per phase; other model
    /// pairs are assembled from the separate calls.
    #[allow(clippy::type_complexity)]
    fn stage_thermo(
        &self,
        t: f64,
        p: f64,
        x: Vec<f64>,
        y: Vec<f64>,
    ) -> PyResult<(Vec<f64>, Vec<f64>, f64, f64, f64, f64)> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        self.check_width("y", y.len())?;
        check_phase("x", &x)?;
        check_phase("y", &y)?;
        // `vec![0.0; n]` allocates the two output buffers the Rust function
        // fills in place.
        let n = self.components.len();
        let (mut k, mut d) = (vec![0.0; n], vec![0.0; n]);
        let st = crate::flash::stage_thermo_into(
            &self.spec(),
            t,
            p,
            &x,
            &y,
            self.t_ref,
            &[],
            &mut k,
            &mut d,
        )
        .map_err(flash_err)?;
        Ok((k, d, st.h_liquid, st.cp_liquid, st.h_vapor, st.cp_vapor))
    }

    /// Total molar enthalpy and entropy of one phase relative to the System's
    /// `(t_ref, p_ref)` ideal-gas reference. Returns `(H [kJ/kmol],
    /// S [kJ/(kmol·K)])`.
    ///
    /// Routed through the SystemSpec-level dispatch (M12.4): a **γ-φ** liquid
    /// returns ideal gas − heat of vaporization + excess, the heat of
    /// vaporization following from the same Psat, φˢᵃᵗ and Poynting terms as
    /// the K-values.
    fn enthalpy_entropy(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<(f64, f64)> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        crate::flash::phase_enthalpy_entropy(
            &self.spec(),
            t,
            p,
            &x,
            ph,
            self.t_ref,
            self.p_ref,
            &[],
            &[],
        )
        .map_err(flash_err)
    }

    // ── Refinery thermodynamics (M20) ────────────────────────────────────

    /// Free-water (water-decant) flash at `t` [K], `p` [kPa abs] of a feed `z`
    /// that includes water at `water_index` (M20). Optional `psat_water` in
    /// kPa (e.g. from IF97) overrides the water component's saturation model.
    /// Returns a dict: `vapor_fraction`, `hc_liquid_fraction`,
    /// `free_water_fraction`, `y`, `x`, `k`, `free_water`, `y_water`,
    /// `psat_water`, `iterations`.
    #[pyo3(signature = (t, p, z, water_index, psat_water=None, tol=1e-10, max_iter=200))]
    #[allow(clippy::too_many_arguments)]
    fn flash_free_water<'py>(
        &self,
        py: Python<'py>,
        t: f64,
        p: f64,
        z: Vec<f64>,
        water_index: usize,
        psat_water: Option<f64>,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<Bound<'py, PyDict>> {
        self.check_width("z", z.len())?;
        let r = crate::flash::free_water::flash_free_water(
            &self.spec(),
            t,
            p,
            &z,
            water_index,
            psat_water,
            tol,
            max_iter,
        )
        .map_err(flash_err)?;
        let d = PyDict::new_bound(py);
        d.set_item("vapor_fraction", r.vapor_fraction)?;
        d.set_item("hc_liquid_fraction", r.hc_liquid_fraction)?;
        d.set_item("free_water_fraction", r.free_water_fraction)?;
        d.set_item("y", r.y)?;
        d.set_item("x", r.x)?;
        d.set_item("k", r.k)?;
        d.set_item("free_water", r.free_water)?;
        d.set_item("y_water", r.y_water)?;
        d.set_item("psat_water", r.psat_water)?;
        d.set_item("iterations", r.iterations)?;
        Ok(d)
    }

    /// Lee–Kesler pseudo-critical `(tc [K], pc [kPa], omega)` of composition
    /// `x` (M20). `eta` = 1.0 for Lee–Kesler's own rule, 0.25 for
    /// Plöcker–Knapp–Prausnitz.
    #[pyo3(signature = (x, eta=0.25))]
    fn lee_kesler_pseudocritical(&self, x: Vec<f64>, eta: f64) -> PyResult<(f64, f64, f64)> {
        self.check_width("x", x.len())?;
        let pc = crate::refinery::lee_kesler_pseudocritical(&self.components, &x, eta)
            .map_err(refinery_err)?;
        Ok((pc.tc, pc.pc, pc.omega))
    }

    /// Lee–Kesler reduced departure functions of `phase` at `(t [K], p [kPa],
    /// x)` (M20): returns `(z, h_dep_rt, s_dep_r, ln_phi)` — `Z`,
    /// `(H−H°)/(RT)`, `(S−S°)/R`, `ln(f/P)`, all dimensionless.
    #[pyo3(signature = (t, p, x, phase, eta=0.25))]
    fn lee_kesler_departure(
        &self,
        t: f64,
        p: f64,
        x: Vec<f64>,
        phase: &str,
        eta: f64,
    ) -> PyResult<(f64, f64, f64, f64)> {
        self.check_width("x", x.len())?;
        let ph = parse_phase(phase)?;
        let d = crate::refinery::lee_kesler_departure_mix(&self.components, &x, t, p, ph, eta)
            .map_err(refinery_err)?;
        Ok((d.z, d.h_dep_rt, d.s_dep_r, d.ln_phi))
    }

    /// Molar enthalpy and entropy of `phase` with the **Lee–Kesler** residual
    /// instead of the EOS departure (M20): ideal-gas mixture terms relative to
    /// `(t_ref, p_ref)` plus `R·T·(H−H°)/(RT)` and `R·(S−S°)/R`. Same
    /// reference state and units as `enthalpy_entropy` — **kJ/kmol**,
    /// **kJ/(kmol·K)** — so the two routes are directly comparable.
    #[pyo3(signature = (t, p, x, phase, eta=0.25))]
    fn enthalpy_entropy_lee_kesler(
        &self,
        t: f64,
        p: f64,
        x: Vec<f64>,
        phase: &str,
        eta: f64,
    ) -> PyResult<(f64, f64)> {
        self.check_width("x", x.len())?;
        let ph = parse_phase(phase)?;
        let d = crate::refinery::lee_kesler_departure_mix(&self.components, &x, t, p, ph, eta)
            .map_err(refinery_err)?;
        let h_id = crate::energy::ideal_enthalpy_mix(&self.components, &x, t, self.t_ref, &[]);
        let s_id = crate::energy::ideal_entropy_mix(
            &self.components,
            &x,
            t,
            p,
            self.t_ref,
            self.p_ref,
            &[],
        );
        const R: f64 = crate::types::R_GAS;
        Ok((h_id + d.h_dep_rt * R * t, s_id + d.s_dep_r * R))
    }

    /// Peneloux volume shifts `cᵢ` in **cm³/mol** for every component under
    /// the liquid-phase cubic EOS (M20).
    fn peneloux_shifts(&self) -> PyResult<Vec<f64>> {
        let eos = self.phase_eos(PhaseId::Liquid)?;
        self.components
            .iter()
            .map(|c| crate::refinery::peneloux_shift(eos, c).map_err(refinery_err))
            .collect()
    }

    /// Volume-translated molar volume of `phase` at `(t [K], p [kPa], x)` in
    /// **cm³/mol** (M20). Needs a cubic EOS on that phase.
    fn translated_molar_volume(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<f64> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        self.check_width("x", x.len())?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        crate::refinery::translated_molar_volume(&self.mixture_spec(eos), t, p, &x, ph)
            .map_err(refinery_err)
    }

    /// Volume-translated mass density of `phase` at `(t [K], p [kPa], x)` in
    /// **kg/m³** (M20). Needs a cubic EOS on that phase and `mws`.
    fn translated_density(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<f64> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        self.check_width("x", x.len())?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        crate::refinery::translated_liquid_density(&self.mixture_spec(eos), t, p, &x, ph)
            .map_err(refinery_err)
    }

    /// Partial molar enthalpies H̄ᵢ of `phase` at `(t [K], p [kPa], x)`, in
    /// **kJ/kmol** (M12.4). `H̄ᵢ = h°ᵢ(T) − R·T²·∂ln φ̂ᵢ/∂T`; Σxᵢ·H̄ᵢ = H.
    /// Needs a cubic model on that phase.
    fn partial_molar_enthalpy(
        &self,
        t: f64,
        p: f64,
        x: Vec<f64>,
        phase: &str,
    ) -> PyResult<Vec<f64>> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        crate::energy::partial_molar_enthalpy(
            &self.mixture_spec(eos),
            t,
            p,
            &x,
            ph,
            self.t_ref,
            &[],
        )
        .map_err(mix_err)
    }

    /// Real-mixture isobaric heat capacity Cp of `phase` at `(t [K], p [kPa],
    /// x)`, in **kJ/(kmol·K)** (M12.4 / M12.6). Cubic phase:
    /// `Cp = Σxᵢ·Cpᵢ°(T) + Cp^R`, the residual via a second-order dual.
    ///
    /// Routed through the SystemSpec-level dispatch since M12.6: a **γ-φ**
    /// liquid now returns `Σxᵢ Cp°ᵢ − Σxᵢ d(ΔH_vap,ᵢ)/dT + Cpᴱ` (the exact
    /// T-derivative of `enthalpy_entropy`'s H) and an ideal-gas vapor
    /// `Σyᵢ Cp°ᵢ`, instead of erroring for lack of a cubic model on that
    /// phase. φ-φ behaviour is unchanged.
    fn phase_cp(&self, t: f64, p: f64, x: Vec<f64>, phase: &str) -> PyResult<f64> {
        check_state(t, p)?;
        self.check_width("x", x.len())?;
        check_phase("x", &x)?;
        let ph = parse_phase(phase)?;
        crate::flash::phase_cp(&self.spec(), t, p, &x, ph).map_err(flash_err)
    }

    // ── Batch numpy methods (Track D) ─────────────────────────────────
    //
    // All take numpy float64 arrays, broadcast length-1 inputs, release
    // the GIL, and fan out with rayon. Failed points come back as NaN
    // with `converged=False` instead of raising, so one pathological
    // state point can't kill a 10⁵-point sweep.

    /// Batch isothermal flash over paired `(ts [K], ps [kPa])` arrays at
    /// fixed feed `z` (length-1 arrays broadcast).
    ///
    /// `warm_start=True` seeds each point's K-loop with its chunk
    /// predecessor's converged K (§J/§M); `parallel=True` fans the chunks
    /// out with rayon under a released GIL.
    ///
    /// Returns `(beta, x, y, k, iterations, two_phase, converged)` —
    /// 1-D arrays of length m except `x`/`y`/`k` which are m×n.
    #[pyo3(signature = (ts, ps, z, warm_start=true, parallel=true, tol=1e-10, max_iter=200))]
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn flash_pt_batch<'py>(
        &self,
        py: Python<'py>,
        ts: PyReadonlyArray1<'py, f64>,
        ps: PyReadonlyArray1<'py, f64>,
        z: Vec<f64>,
        warm_start: bool,
        parallel: bool,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<(
        Bound<'py, PyArray1<f64>>,
        Bound<'py, PyArray2<f64>>,
        Bound<'py, PyArray2<f64>>,
        Bound<'py, PyArray2<f64>>,
        Bound<'py, PyArray1<u64>>,
        Bound<'py, PyArray1<bool>>,
        Bound<'py, PyArray1<bool>>,
    )> {
        check_phase("z", &z)?;
        self.check_width("z", z.len())?;
        let n = z.len();
        // Zero-copy views of the numpy buffers (must be C-contiguous).
        let ts = ts
            .as_slice()
            .map_err(|_| PyValueError::new_err("ts must be a contiguous float64 array"))?;
        let ps = ps
            .as_slice()
            .map_err(|_| PyValueError::new_err("ps must be a contiguous float64 array"))?;
        let m = batch_len(ts.len(), ps.len())?;

        // Release the GIL for the whole compute region: pure Rust below.
        let out = py.allow_threads(|| {
            chunked_run::<Option<Vec<f64>>>(m, n, parallel, true, |i, carry| {
                let seed = if warm_start { carry.as_deref() } else { None };
                match flash_isothermal_warm(
                    &self.spec(),
                    bcast(ts, i),
                    bcast(ps, i),
                    &z,
                    seed,
                    tol,
                    max_iter,
                ) {
                    Ok(r) => {
                        // Only reuse K from a genuinely two-phase solve;
                        // a trivial K≈1 carry would poison the neighbor.
                        *carry = if r.two_phase { Some(r.k.clone()) } else { None };
                        PointOut {
                            value: f64::NAN,
                            beta: r.beta,
                            comp_a: r.x,
                            comp_b: r.y,
                            k: r.k,
                            iterations: r.iterations as u64,
                            two_phase: r.two_phase,
                            converged: true,
                        }
                    }
                    Err(_) => {
                        *carry = None;
                        PointOut::failed(n)
                    }
                }
            })
        });

        Ok((
            out.beta.into_pyarray_bound(py),
            flat_to_2d(py, out.comp_a, n)?,
            flat_to_2d(py, out.comp_b, n)?,
            flat_to_2d(py, out.k, n)?,
            out.iterations.into_pyarray_bound(py),
            out.two_phase.into_pyarray_bound(py),
            out.converged.into_pyarray_bound(py),
        ))
    }

    /// Batch bubble pressure: liquid compositions `xs` (m×n) at
    /// temperatures `ts` [K] (length m or 1). Returns
    /// `(p [kPa], y, k, converged)`.
    #[pyo3(signature = (xs, ts, parallel=true, tol=1e-9, max_iter=200))]
    fn bubble_pressure_batch<'py>(
        &self,
        py: Python<'py>,
        xs: PyReadonlyArray2<'py, f64>,
        ts: PyReadonlyArray1<'py, f64>,
        parallel: bool,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<SatBatch<'py>> {
        self.sat_batch(py, xs, ts, parallel, tol, max_iter, |spec, fixed, comp| {
            bubble_pressure(spec, fixed, comp, tol, max_iter)
        })
    }

    /// Batch bubble temperature: liquid compositions `xs` (m×n) at
    /// pressures `ps` [kPa] (length m or 1). Returns `(t [K], y, k, converged)`.
    #[pyo3(signature = (xs, ps, parallel=true, tol=1e-9, max_iter=200))]
    fn bubble_temperature_batch<'py>(
        &self,
        py: Python<'py>,
        xs: PyReadonlyArray2<'py, f64>,
        ps: PyReadonlyArray1<'py, f64>,
        parallel: bool,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<SatBatch<'py>> {
        self.sat_batch(py, xs, ps, parallel, tol, max_iter, |spec, fixed, comp| {
            bubble_temperature(spec, fixed, comp, tol, max_iter)
        })
    }

    /// Batch dew pressure: vapor compositions `ys` (m×n) at temperatures
    /// `ts` [K] (length m or 1). Returns `(p [kPa], x, k, converged)`.
    #[pyo3(signature = (ys, ts, parallel=true, tol=1e-9, max_iter=200))]
    fn dew_pressure_batch<'py>(
        &self,
        py: Python<'py>,
        ys: PyReadonlyArray2<'py, f64>,
        ts: PyReadonlyArray1<'py, f64>,
        parallel: bool,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<SatBatch<'py>> {
        self.sat_batch(py, ys, ts, parallel, tol, max_iter, |spec, fixed, comp| {
            dew_pressure(spec, fixed, comp, tol, max_iter)
        })
    }

    /// Batch dew temperature: vapor compositions `ys` (m×n) at pressures
    /// `ps` [kPa] (length m or 1). Returns `(t [K], x, k, converged)`.
    #[pyo3(signature = (ys, ps, parallel=true, tol=1e-9, max_iter=200))]
    fn dew_temperature_batch<'py>(
        &self,
        py: Python<'py>,
        ys: PyReadonlyArray2<'py, f64>,
        ps: PyReadonlyArray1<'py, f64>,
        parallel: bool,
        tol: f64,
        max_iter: usize,
    ) -> PyResult<SatBatch<'py>> {
        self.sat_batch(py, ys, ps, parallel, tol, max_iter, |spec, fixed, comp| {
            dew_temperature(spec, fixed, comp, tol, max_iter)
        })
    }

    /// Batch compressibility factor Z of `phase` over paired `(ts, ps)`
    /// at fixed composition `x`. Returns a 1-D array of length m.
    #[pyo3(signature = (ts, ps, x, phase, parallel=true))]
    fn z_factor_batch<'py>(
        &self,
        py: Python<'py>,
        ts: PyReadonlyArray1<'py, f64>,
        ps: PyReadonlyArray1<'py, f64>,
        x: Vec<f64>,
        phase: &str,
        parallel: bool,
    ) -> PyResult<Bound<'py, PyArray1<f64>>> {
        check_phase("x", &x)?;
        self.check_width("x", x.len())?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        let ts = ts
            .as_slice()
            .map_err(|_| PyValueError::new_err("ts must be a contiguous float64 array"))?;
        let ps = ps
            .as_slice()
            .map_err(|_| PyValueError::new_err("ps must be a contiguous float64 array"))?;
        let m = batch_len(ts.len(), ps.len())?;
        let out = py.allow_threads(|| {
            let ms = self.mixture_spec(eos);
            let eval =
                |i: usize| z_mix(&ms, bcast(ts, i), bcast(ps, i), &x, ph).unwrap_or(f64::NAN);
            if parallel {
                (0..m).into_par_iter().map(eval).collect::<Vec<f64>>()
            } else {
                (0..m).map(eval).collect()
            }
        });
        Ok(out.into_pyarray_bound(py))
    }

    /// Batch ln φ̂ᵢ of `phase` over paired `(ts, ps)` at fixed composition
    /// `x`. Returns an m×n array.
    #[pyo3(signature = (ts, ps, x, phase, parallel=true))]
    fn ln_phi_batch<'py>(
        &self,
        py: Python<'py>,
        ts: PyReadonlyArray1<'py, f64>,
        ps: PyReadonlyArray1<'py, f64>,
        x: Vec<f64>,
        phase: &str,
        parallel: bool,
    ) -> PyResult<Bound<'py, PyArray2<f64>>> {
        check_phase("x", &x)?;
        self.check_width("x", x.len())?;
        let n = x.len();
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        let ts = ts
            .as_slice()
            .map_err(|_| PyValueError::new_err("ts must be a contiguous float64 array"))?;
        let ps = ps
            .as_slice()
            .map_err(|_| PyValueError::new_err("ps must be a contiguous float64 array"))?;
        let m = batch_len(ts.len(), ps.len())?;
        let out = py.allow_threads(|| {
            let ms = self.mixture_spec(eos);
            let eval = |i: usize| {
                ln_phi_mix(&ms, bcast(ts, i), bcast(ps, i), &x, ph)
                    .unwrap_or_else(|_| vec![f64::NAN; n])
            };
            if parallel {
                (0..m).into_par_iter().map(eval).collect::<Vec<Vec<f64>>>()
            } else {
                (0..m).map(eval).collect()
            }
        });
        PyArray2::from_vec2_bound(py, &out).map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    /// Batch phase enthalpy + entropy over paired `(ts, ps)` at fixed
    /// composition `x`. Returns `(H [kJ/kmol], S [kJ/(kmol·K)])` 1-D arrays.
    #[pyo3(signature = (ts, ps, x, phase, parallel=true))]
    #[allow(clippy::type_complexity)]
    fn enthalpy_entropy_batch<'py>(
        &self,
        py: Python<'py>,
        ts: PyReadonlyArray1<'py, f64>,
        ps: PyReadonlyArray1<'py, f64>,
        x: Vec<f64>,
        phase: &str,
        parallel: bool,
    ) -> PyResult<(Bound<'py, PyArray1<f64>>, Bound<'py, PyArray1<f64>>)> {
        check_phase("x", &x)?;
        self.check_width("x", x.len())?;
        let ph = parse_phase(phase)?;
        let eos = self.phase_eos(ph)?;
        let ts = ts
            .as_slice()
            .map_err(|_| PyValueError::new_err("ts must be a contiguous float64 array"))?;
        let ps = ps
            .as_slice()
            .map_err(|_| PyValueError::new_err("ps must be a contiguous float64 array"))?;
        let m = batch_len(ts.len(), ps.len())?;
        let out = py.allow_threads(|| {
            let ms = self.mixture_spec(eos);
            let eval = |i: usize| {
                crate::energy::phase_enthalpy_entropy(
                    &ms,
                    bcast(ts, i),
                    bcast(ps, i),
                    &x,
                    ph,
                    self.t_ref,
                    self.p_ref,
                    &[],
                    &[],
                )
                .unwrap_or((f64::NAN, f64::NAN))
            };
            if parallel {
                (0..m)
                    .into_par_iter()
                    .map(eval)
                    .collect::<Vec<(f64, f64)>>()
            } else {
                (0..m).map(eval).collect()
            }
        });
        let h: Vec<f64> = out.iter().map(|&(h, _)| h).collect();
        let s: Vec<f64> = out.iter().map(|&(_, s)| s).collect();
        Ok((h.into_pyarray_bound(py), s.into_pyarray_bound(py)))
    }
}

impl System {
    /// Shared engine for the four bubble/dew batch methods: `comps` is the
    /// m×n composition matrix, `fixed` the m-or-1 array of the fixed
    /// variable (T for `*_pressure`, P for `*_temperature`), and `solve`
    /// the scalar saturation solver.
    #[allow(clippy::too_many_arguments)]
    fn sat_batch<'py>(
        &self,
        py: Python<'py>,
        comps: PyReadonlyArray2<'py, f64>,
        fixed: PyReadonlyArray1<'py, f64>,
        parallel: bool,
        _tol: f64,
        _max_iter: usize,
        solve: impl (Fn(&SystemSpec, f64, &[f64]) -> Result<SaturationResult, FlashError>) + Sync,
    ) -> PyResult<SatBatch<'py>> {
        let shape = comps.shape();
        let (m, n) = (shape[0], shape[1]);
        self.check_width("composition matrix columns", n)?;
        let comps = comps.as_slice().map_err(|_| {
            PyValueError::new_err("compositions must be a contiguous float64 array")
        })?;
        let fixed = fixed.as_slice().map_err(|_| {
            PyValueError::new_err("fixed variable must be a contiguous float64 array")
        })?;
        if fixed.len() != m && fixed.len() != 1 {
            return Err(PyValueError::new_err(format!(
                "fixed-variable array has length {} but the composition matrix has {m} rows",
                fixed.len()
            )));
        }
        let out = py.allow_threads(|| {
            chunked_run::<()>(m, n, parallel, false, |i, _| {
                // Row i of the C-contiguous m×n matrix.
                let row = &comps[i * n..(i + 1) * n];
                match solve(&self.spec(), bcast(fixed, i), row) {
                    Ok(r) => PointOut {
                        value: r.value,
                        beta: f64::NAN,
                        comp_a: r.incipient,
                        comp_b: vec![],
                        k: r.k,
                        iterations: 0,
                        two_phase: true,
                        converged: true,
                    },
                    Err(_) => PointOut::failed(n),
                }
            })
        });
        sat_batch_out(py, out)
    }
}
