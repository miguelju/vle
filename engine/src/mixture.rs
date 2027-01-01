//! Multicomponent mixture core: mixing rules, mixture Z-factor, partial
//! fugacity coefficients, and the exact composition-derivative layer.
//!
//! ## Architecture (Milestone 8.3 — PERFORMANCE_PROPOSAL §B)
//!
//! Everything is written ONCE against the generalized cubic form
//!
//! ```text
//!   Z³ + (U − B − 1)·Z² + (A + W − U − B·U)·Z − (A·B + W + B·W) = 0
//! ```
//!
//! Each of the 22 EOS × 8 a/b mixing rules (plus the 3-parameter
//! C-mixing rules) only supplies the four dimensionless mixture groups
//! (A, B, U, W) and their **mole-number derivatives**
//!
//! ```text
//!   Āᵢ = (1/n)·∂(n²A)/∂nᵢ    B̄ᵢ = ∂(nB)/∂nᵢ
//!   Ūᵢ = ∂(nU)/∂nᵢ           W̄ᵢ = (1/n)·∂(n²W)/∂nᵢ
//! ```
//!
//! The partial fugacity coefficient then has one closed form for every
//! EOS/rule combination (derived from the residual Helmholtz energy of
//! the generalized cubic; the Müller et al. (9) expressions — research
//! paper Eqs 2.28–2.34 — are the 2-parameter specialization):
//!
//! ```text
//!   ln φ̂ᵢ = −ln(Z−B) + B̄ᵢ/(Z−B) − (Āᵢ−A)·Ĩ − A·Z/q(Z)
//!            + A·[ J₁·(Ūᵢ−U) + J₀·(W̄ᵢ−2W) ]
//!
//!   q(Z) = Z² + U·Z + W
//!   Ĩ  = ∫_Z^∞ dz/q       (log / degenerate / arctan branches)
//!   J₀ = ∫_Z^∞ dz/q²  = (2Z+U)/(D²·q(Z)) − 2·Ĩ/D²,   D² = U²−4W
//!   J₁ = ∫_Z^∞ z·dz/q² = 1/(2·q(Z)) − (U/2)·J₀
//! ```
//!
//! ## Exact derivatives, two ways (§L)
//!
//! The whole computation is generic over the scalar type `D: DualNum<f64>`
//! (the `num-dual` crate (27)). With `D = f64` it is the plain value path;
//! with `D = Dual64` the SAME code carries exact ∂/∂nⱼ along — machine-
//! precision derivatives for every mixing rule including Wong-Sandler and
//! MHV1/2, with no finite differences anywhere (FD survives only as a test
//! oracle). For classical mixing + 2-parameter EOS there is additionally a
//! hand-derived analytic Jacobian (`d_ln_phi_d_n`), cross-validated against
//! the dual-number path in the tests.
//!
//! ## Legacy fidelity notes
//!
//! - The VB6 GE-rule fugacity closings hard-code the PR `(1±√2)` integral
//!   (`Funcion2`, clsQbicsMulticomp.cls:249). This port uses the general
//!   Ĩ integral instead, so HV/MHV/WS work for every EOS family — for PR
//!   the two coincide. (PASCAL_VB6_COMPARISON gotcha; the thesis only ever
//!   exercised these rules with PR.)
//! - The VB6 MHV2 branch reads a stale `lnGamma` (clsQbicsMulticomp.cls:349
//!   — the variable is never assigned inside the MHV2 branch); this port
//!   uses the correct ln γᵢ.
//! - IIVDW's kij matrix is deliberately asymmetric (`kij[i][j] ≠ kij[j][i]`).
//!
//! # References
//! - (9) Müller et al. — general multicomponent fugacity expressions
//! - (21) Orbey & Sandler — Wong-Sandler mixing rules
//! - (26) Michelsen & Mollerup — generalized mixture core architecture
//! - (27) num-dual crate — dual-number automatic differentiation
//! - (4) Da Silva & Báez (1989) — 3-parameter C mixing, Chao-Seader,
//!   legacy/pascal/TERMOII.PAS
//! - VB6 mixing rules: legacy/vb6/clsQbicsMulticomp.cls:395-643

// This module is dense parallel-array numerical code: `for i in 0..n` loops
// that index several like-length vectors (xᵢ, Aᵢ, Bᵢ, Āᵢ, kij[i][j], …) in
// lockstep read far closer to the underlying math (ΣΣ xᵢxⱼ Aᵢⱼ) than the
// equivalent `.iter().zip().enumerate()` chains would. Allow the range-loop
// lint here rather than obscure the formulas.
#![allow(clippy::needless_range_loop)]

use num_dual::DualNum;
use smallvec::SmallVec;
use thiserror::Error;

use crate::activity::{ActivityModel, ln_gamma_all_generic};
use crate::eos::{ChaoSeaderSpecies, CubicEos, PhaseId, chao_seader_ln_phi};
use crate::mixing::MixingRule;
use crate::numerics::cubic::solve_real;
use crate::types::Component;

/// Stack-allocated working buffer: mixtures up to 8 components never touch
/// the heap (PERFORMANCE_PROPOSAL §C3). Larger mixtures spill transparently.
type Buf<D> = SmallVec<[D; 8]>;

/// Errors from the mixture core.
#[derive(Debug, Error, PartialEq)]
pub enum MixError {
    /// Input slice lengths disagree (components vs mole fractions vs kij).
    #[error("dimension mismatch: {0}")]
    Dimension(String),
    /// The chosen (EOS, mixing rule, GE model) combination is not valid —
    /// e.g. a GE-based rule without an activity model, a C-parameter rule
    /// passed as the a/b rule, or a GE rule with a 3-parameter EOS (the
    /// legacy programs never supported that pairing either).
    #[error("unsupported combination: {0}")]
    Unsupported(String),
    /// The cubic solver failed (non-finite coefficients).
    #[error("cubic solver failed: {0}")]
    Cubic(#[from] crate::numerics::cubic::CubicError),
    /// No physical root above B for the requested phase.
    #[error("no real root above B={big_b:.6e} for phase {phase:?}")]
    NoRootForPhase { phase: PhaseId, big_b: f64 },
}

/// Activity-model coupling for the GE-based mixing rules (WS, HOV, HVS,
/// MHV1, MHV2). Parameter conventions match [`crate::activity::ln_gamma`]:
/// `aij` in the model's units (kJ/kmol for Wilson), `vl` in cm³/mol,
/// `delta` in (cal/cm³)^0.5.
#[derive(Debug, Clone, Copy)]
pub struct GeSpec<'a> {
    /// Which activity model supplies Gᴱ and ln γᵢ.
    pub model: ActivityModel,
    /// N×N binary interaction matrix (may be empty for IdealSolution /
    /// Scatchard-Hildebrand).
    pub aij: &'a [Vec<f64>],
    /// NRTL non-randomness matrix αᵢⱼ (N×N, symmetric) — used **only** when
    /// `model` is NRTL; empty ⇒ ignored.
    pub alpha: &'a [Vec<f64>],
    /// Liquid molar volumes in **cm³/mol** (Wilson, Scatchard).
    pub vl: &'a [f64],
    /// Solubility parameters in **(cal/cm³)^0.5** (Scatchard only).
    pub delta: &'a [f64],
}

/// Everything that defines the thermodynamic model of a mixture:
/// the EOS, the mixing rule, the components, the kij matrix, and (for
/// GE-based rules) the coupled activity model.
#[derive(Debug, Clone, Copy)]
pub struct MixtureSpec<'a> {
    /// Cubic EOS variant applied to the mixture.
    pub eos: CubicEos,
    /// a/b mixing rule. For 3-parameter EOS pass `Classical` or `IVDW`
    /// (the C-parameter rule is implied by the EOS variant, matching the
    /// legacy Pascal wiring: SW → √A-weighted ω, PT → linear, PT-USB →
    /// √B-weighted).
    pub rule: MixingRule,
    /// Component list.
    pub components: &'a [Component],
    /// kij binary interaction matrix, N×N. Symmetric for every rule except
    /// IIVDW (which reads `kij[i][j]` and `kij[j][i]` separately). Pass an
    /// empty slice for all-zero kij.
    pub kij: &'a [Vec<f64>],
    /// Activity coupling — required by WS/HOV/HVS/MHV1/MHV2, ignored (may
    /// be `None`) for the classical rules.
    pub ge: Option<GeSpec<'a>>,
}

/// MHV1 q₁ constant. VB6 clsQbicsMulticomp.cls:536.
const MHV1_Q1: f64 = -0.593;
/// MHV2 q₁, q₂ constants. VB6 clsQbicsMulticomp.cls:574-575.
const MHV2_Q1: f64 = -0.478;
const MHV2_Q2: f64 = -0.0047;

/// The Huron-Vidal reference constant c* for the EOS family — the value of
/// the attractive integral at the infinite-pressure packing limit
/// (V = b ⇒ Z-analog 1, in B units): `c* = −Ĩ(z=1; U=k1, W=k2)`.
///
/// Evaluates to −0.62322540138 (PR family), −ln 2 (RKS family), −1 (VdW
/// family) — exactly the constants VB6 tabulates in `C_cal`
/// (clsQbicsMulticomp.cls:1638-1659), but computed from the family
/// constants so any future family is automatically covered.
pub fn hv_c_constant(eos: CubicEos) -> f64 {
    let fc = crate::eos::family_constants(eos);
    -i_tilde(1.0, fc.k1, fc.k2)
}

/// kij lookup that treats an empty matrix as all-zero.
#[inline]
fn kij_at(kij: &[Vec<f64>], i: usize, j: usize) -> f64 {
    if kij.is_empty() { 0.0 } else { kij[i][j] }
}

// ===========================================================================
// The generalized-cubic integrals, generic over the scalar type.
// ===========================================================================

/// `Ĩ(Z; U, W) = ∫_Z^∞ dz / (z² + U·z + W)` — the generalized attractive
/// integral (research paper Eqs 2.31–2.33). Three branches on D² = U²−4W;
/// branch selection uses the real part, so dual evaluation stays on the
/// branch of the value path (each branch is smooth in its interior).
fn i_tilde_generic<D: DualNum<f64> + Copy>(z: D, u: D, w: D) -> D {
    let disc = u * u - w * 4.0;
    let scale = (u.re() * u.re()).max(4.0 * w.re().abs()).max(1e-300);
    if disc.re().abs() <= 1e-12 * scale {
        // Degenerate (double root): ∫ dz/(z + U/2)² = 1/(Z + U/2).
        (z + u * 0.5).recip()
    } else if disc.re() > 0.0 {
        let delta = disc.sqrt();
        ((z * 2.0 + u + delta) / (z * 2.0 + u - delta)).ln() / delta
    } else {
        // Complex roots: (2/Δ')·(π/2 − atan((2Z+U)/Δ')), Δ' = √(4W−U²).
        let delta = (-disc).sqrt();
        (-((z * 2.0 + u) / delta).atan() + std::f64::consts::FRAC_PI_2) * (delta.recip() * 2.0)
    }
}

/// f64 shortcut for [`i_tilde_generic`] (used by [`hv_c_constant`]).
fn i_tilde(z: f64, u: f64, w: f64) -> f64 {
    i_tilde_generic(z, u, w)
}

// ===========================================================================
// Per-component dimensionless EOS parameters at (T, P).
// ===========================================================================

/// Per-component pure values the mixing rules combine: Aᵢ, Bᵢ (and the
/// dimensionless third parameter Cᵢ for Patel-Teja variants). Generic over the
/// scalar type `D` (M12.3): with `D = f64` these are plain values; with a dual
/// seeded on T or P they carry the exact ∂/∂T or ∂/∂P the mixture derivative
/// paths propagate. They depend on (T, P) but never on composition.
#[derive(Debug, Clone)]
struct PureParams<D> {
    big_a: Buf<D>,
    big_b: Buf<D>,
    /// PT/PT-USB dimensionless cᵢ·P/(R·T) (recovered as Uᵢ − Bᵢ from the
    /// pure state); unused (empty) for other EOS.
    big_c: Buf<D>,
    /// √Aᵢ, precomputed (audit Part 2 §4).
    ///
    /// The classical and IIVDW cross terms need `√(AᵢAⱼ)`, which the mixing
    /// loop used to evaluate as `(ai[i]*ai[j]).sqrt()` — **n² square roots**
    /// for a quantity that only ever needs `n` of them. Hoisting turns
    /// `√(AᵢAⱼ)` into `√Aᵢ·√Aⱼ`, two multiplies. (The two differ in the last
    /// ulp; every downstream test compares against tolerances derived from
    /// the physics, not bit patterns.) The Schmidt-Wenzel C rule reuses the
    /// same values.
    sqrt_a: Buf<D>,
    /// √Bᵢ, precomputed — the PT-USB C rule's √B weighting. Empty unless the
    /// EOS needs it.
    sqrt_b: Buf<D>,
    /// Pure Uᵢ and Wᵢ (the generalized-cubic denominator terms), kept so a
    /// pure-component ln φ can be read off the cache without re-evaluating
    /// α (`TpCache::pure_ln_phi_min_gibbs`, OPTIMIZATION_PLAN_PART1 §13).
    big_u: Buf<D>,
    big_w: Buf<D>,
}

impl<D> PureParams<D> {
    /// An empty set, to be filled by [`pure_params_into`].
    fn new() -> Self {
        Self {
            big_a: Buf::new(),
            big_b: Buf::new(),
            big_c: Buf::new(),
            sqrt_a: Buf::new(),
            sqrt_b: Buf::new(),
            big_u: Buf::new(),
            big_w: Buf::new(),
        }
    }
}

fn pure_params<D: DualNum<f64> + Copy>(
    eos: CubicEos,
    rule: MixingRule,
    t: D,
    p: D,
    comps: &[Component],
) -> PureParams<D> {
    let mut out = PureParams::new();
    pure_params_into(eos, rule, t, p, comps, &mut out);
    out
}

/// [`pure_params`] written into a caller-owned set. Each buffer is cleared
/// and refilled, which keeps whatever heap capacity it already has — so a
/// reused set stops allocating after its first call above 8 components.
fn pure_params_into<D: DualNum<f64> + Copy>(
    eos: CubicEos,
    rule: MixingRule,
    t: D,
    p: D,
    comps: &[Component],
    out: &mut PureParams<D>,
) {
    let PureParams {
        big_a,
        big_b,
        big_c,
        sqrt_a,
        sqrt_b,
        big_u,
        big_w,
    } = out;
    for buf in [
        &mut *big_a,
        &mut *big_b,
        &mut *big_c,
        &mut *sqrt_a,
        &mut *sqrt_b,
        &mut *big_u,
        &mut *big_w,
    ] {
        buf.clear();
    }
    let pt_family = matches!(eos, CubicEos::PatelTeja | CubicEos::PatelTejaUSB);
    // Only the rules that actually form √(AᵢAⱼ) cross terms pay for √Aᵢ; the
    // GE-based rules (Wong-Sandler, Huron-Vidal, MHV) never touch it. Likewise
    // √Bᵢ exists only for the PT-USB C-parameter weighting.
    let needs_sqrt_a = matches!(
        rule,
        MixingRule::Classical | MixingRule::IVDW | MixingRule::IIVDW
    ) || eos == CubicEos::SchmidtWenzel;
    let needs_sqrt_b = eos == CubicEos::PatelTejaUSB;
    for comp in comps {
        // Generic (A, B, U, W) so T/P duals flow through α and the P/(RT)
        // factors (eos.rs). Composition never enters here.
        let (a, b, u, w) = crate::eos::eos_dimensionless_generic(eos, t, p, comp);
        big_a.push(a);
        big_b.push(b);
        big_u.push(u);
        big_w.push(w);
        if needs_sqrt_a {
            sqrt_a.push(a.sqrt());
        }
        if needs_sqrt_b {
            sqrt_b.push(b.sqrt());
        }
        if pt_family {
            // PT denominator: U = B + C, W = −B·C ⇒ Cᵢ = Uᵢ − Bᵢ.
            big_c.push(u - b);
        }
    }
}

// ===========================================================================
// Mixture parameters + mole-number derivatives, per rule, generic over D.
// ===========================================================================

/// Dimensionless mixture parameters and their mole-number derivatives at
/// one (T, P, composition) point. This is the mixture-side analog of
/// [`EosState`](crate::eos::EosState) (M8.2 §C2): computed once, consumed by
/// Z / fugacity / departure code.
#[derive(Debug, Clone)]
pub struct MixtureParams<D> {
    /// Mixture A. **Dimensionless.**
    pub big_a: D,
    /// Mixture B. **Dimensionless.**
    pub big_b: D,
    /// Mixture U (= k1·B for 2-parameter EOS). **Dimensionless.**
    pub u: D,
    /// Mixture W (= k2·B² for 2-parameter EOS). **Dimensionless.**
    pub w: D,
    /// Āᵢ = (1/n)·∂(n²A)/∂nᵢ per component.
    pub a_bar: Buf<D>,
    /// B̄ᵢ = ∂(nB)/∂nᵢ per component.
    pub b_bar: Buf<D>,
    /// Ūᵢ = ∂(nU)/∂nᵢ per component.
    pub u_bar: Buf<D>,
    /// W̄ᵢ = (1/n)·∂(n²W)/∂nᵢ per component.
    pub w_bar: Buf<D>,
}

impl<D: DualNum<f64> + Copy> MixtureParams<D> {
    /// An empty parameter set, ready to be filled by an evaluation.
    ///
    /// Milestone 18 (U6): the buffers are owned by the caller so a solve that
    /// sweeps composition at fixed `(T, P)` — every flash, every column stage —
    /// pays for them once instead of once per evaluation.
    pub fn new() -> Self {
        Self {
            big_a: D::from(0.0),
            big_b: D::from(0.0),
            u: D::from(0.0),
            w: D::from(0.0),
            a_bar: Buf::new(),
            b_bar: Buf::new(),
            u_bar: Buf::new(),
            w_bar: Buf::new(),
        }
    }

    /// Grow every per-component buffer to hold `n`. Never shrinks, so a
    /// workspace reused across a solve settles after the first call.
    fn resize(&mut self, n: usize) {
        for buf in [
            &mut self.a_bar,
            &mut self.b_bar,
            &mut self.u_bar,
            &mut self.w_bar,
        ] {
            if buf.len() < n {
                buf.resize(n, D::from(0.0));
            }
        }
    }
}

impl<D: DualNum<f64> + Copy> Default for MixtureParams<D> {
    fn default() -> Self {
        Self::new()
    }
}

/// Reject one mirrored pair of an interaction matrix that is not symmetric.
/// The tolerance only absorbs the rounding of a computed matrix.
fn check_kij_pair(i: usize, j: usize, kij: f64, kji: f64) -> Result<(), MixError> {
    if (kij - kji).abs() <= 1e-12 {
        return Ok(());
    }
    Err(MixError::Unsupported(format!(
        "kij must be symmetric for this mixing rule, but kij[{i}][{j}] = {kij} and \
         kij[{j}][{i}] = {kji}; only IIVDW takes an asymmetric matrix"
    )))
}

/// Reject an asymmetric `kij` for every rule but `IIVDW`.
///
/// The quadratic mixing rule's fugacity expression assumes `kᵢⱼ = kⱼᵢ`. With
/// one triangle filled in, the mixture parameter is the average of the two
/// but its composition derivatives are not, so the fugacities break the
/// Gibbs–Duhem equation: CO₂/n-butane bubble pressures of 3 950 and 1 856 kPa
/// for two matrices that both average to the symmetric one's 2 596 kPa.
///
/// The flash and saturation solvers check this when they build their
/// per-(T, P) cache. A caller of the uncached functions (`ln_phi_mix`, …)
/// should call it, or [`crate::flash::SystemSpec::validate`], once.
///
/// # Errors
/// [`MixError::Unsupported`] naming the first pair that differs.
pub fn check_kij_symmetric(rule: MixingRule, kij: &[Vec<f64>]) -> Result<(), MixError> {
    if rule == MixingRule::IIVDW {
        return Ok(());
    }
    for (i, row) in kij.iter().enumerate() {
        for (j, &k) in row.iter().enumerate().take(i) {
            check_kij_pair(i, j, k, kij[j][i])?;
        }
    }
    Ok(())
}

/// Validate the spec against the input sizes and rule/EOS pairing rules.
pub(crate) fn validate(spec: &MixtureSpec, x_len: usize) -> Result<(), MixError> {
    let n = spec.components.len();
    if n != x_len {
        return Err(MixError::Dimension(format!(
            "components.len()={n} but composition.len()={x_len}"
        )));
    }
    if !spec.kij.is_empty() && (spec.kij.len() != n || spec.kij.iter().any(|r| r.len() != n)) {
        return Err(MixError::Dimension(format!("kij must be empty or {n}×{n}")));
    }
    let ge_based = matches!(
        spec.rule,
        MixingRule::WongSandler
            | MixingRule::HuronVidalOriginal
            | MixingRule::HuronVidalSimplified
            | MixingRule::MHV1
            | MixingRule::MHV2
    );
    if ge_based && spec.ge.is_none() {
        return Err(MixError::Unsupported(format!(
            "mixing rule {:?} requires an activity model (GeSpec)",
            spec.rule
        )));
    }
    if let (true, Some(ge)) = (ge_based, spec.ge) {
        crate::activity::check_inputs(ge.model, n, ge.aij, ge.alpha, ge.vl, ge.delta)
            .map_err(MixError::Unsupported)?;
    }
    for comp in spec.components {
        crate::eos::check_component(spec.eos, comp).map_err(MixError::Unsupported)?;
    }
    if ge_based && spec.eos.is_three_parameter() {
        return Err(MixError::Unsupported(format!(
            "GE-based rule {:?} with 3-parameter EOS {:?} is not supported \
             (the legacy programs pair 3-parameter EOS with classical a/b \
             mixing only)",
            spec.rule, spec.eos
        )));
    }
    if matches!(
        spec.rule,
        MixingRule::PatelTejaC | MixingRule::PatelTejaUSBC | MixingRule::SchmidtWenzelC
    ) {
        return Err(MixError::Unsupported(format!(
            "{:?} is a C-parameter rule; pass Classical/IVDW as the a/b rule \
             (the C rule is implied by the 3-parameter EOS variant)",
            spec.rule
        )));
    }
    Ok(())
}

/// Compute the mixture parameters and their mole-number derivatives.
///
/// `x` is the (normalized) composition, generic over the scalar type: with
/// `D = f64` this is the plain value path; with a dual type the parameters
/// carry exact composition derivatives (§L). `t` in **K**, `p` in **kPa
/// absolute**.
pub fn mixture_params<D: DualNum<f64> + Copy>(
    spec: &MixtureSpec,
    t: D,
    p: D,
    x: &[D],
) -> Result<MixtureParams<D>, MixError> {
    validate(spec, x.len())?;
    let pure = pure_params(spec.eos, spec.rule, t, p, spec.components);
    let mut out = MixtureParams::new();
    let mut scratch = Buf::new();
    mixture_params_with(spec, t, x, &pure, None, &mut out, &mut scratch)?;
    Ok(out)
}

/// [`mixture_params`] against an **already-built** pure-component state.
///
/// This is the split audit Part 2 §1 asks for, done without duplicating a line
/// of the mixing rules. `pure_params` — every component's α(Tr), Aᵢ, Bᵢ, Cᵢ and
/// their square roots — depends on `(T, P, eos)` and **never on composition**,
/// yet a PT flash rebuilt it on every fugacity evaluation: twice per K-value
/// call, ~10 K-value calls per solve, so ~20 times for a quantity that changes
/// once. Making it a parameter lets [`TpCache`] hoist it out of the loop while
/// the composition-dependent mixing algebra below stays written exactly once,
/// generic over the scalar type, for both the value and dual-number paths.
///
/// The caller is responsible for `pure` having been built from the same
/// `(spec.eos, T, P, components)`; [`TpCache`] enforces that.
/// Classical quadratic mixing `A = ΣᵢΣⱼ xᵢxⱼAᵢⱼ` with its exact partial
/// `Āᵢ = 2·Σⱼ xⱼAᵢⱼ` (valid for composition-independent Aᵢⱼ).
///
/// Generic over the closure type rather than taking `&dyn Fn`. That matters:
/// the cross-parameter closure is invoked **n² times** here, and behind a
/// trait object every one of those is an indirect call LLVM can neither inline
/// nor vectorize through. Monomorphizing it turned out to be worth
/// substantially more than hoisting the square roots out of the same loop
/// (audit Part 2 §4 proposed the hoist; measurement said the indirect call was
/// the actual obstacle — with `&dyn Fn` in place, removing n² `sqrt` calls
/// barely moved the benchmark).
#[inline]
fn quad_a<D: DualNum<f64> + Copy, F: Fn(usize, usize) -> D>(
    n: usize,
    x: &[D],
    a_ij: F,
    a_bar: &mut [D],
) -> D {
    let mut a = D::from(0.0);
    for i in 0..n {
        let mut row = D::from(0.0);
        for j in 0..n {
            row += x[j] * a_ij(i, j);
        }
        a += x[i] * row;
        a_bar[i] = row * 2.0;
    }
    a
}

/// The **factorized** classical quadratic form — `O(N)` instead of `O(N²)`.
///
/// When every `kᵢⱼ` is zero the cross-parameter `Aᵢⱼ = √(AᵢAⱼ)(1 − kᵢⱼ)`
/// loses its coupling and becomes the outer product `√Aᵢ·√Aⱼ`. The double sum
/// then collapses onto a single scalar (Milestone 18 / petroleum plan §1.1):
///
/// ```text
///   S = Σⱼ xⱼ√Aⱼ        A = S²        Āᵢ = 2√Aᵢ·S
/// ```
///
/// A crude assay is precisely this case — binary interaction parameters
/// between petroleum pseudocomponents are conventionally zero, so `kij` is
/// left empty — and at N = 300 that is 90 000 cross-terms replaced by 300.
///
/// The result is identical to [`quad_a`] up to floating-point **summation
/// order**: the general path accumulates `Σᵢ xᵢ(Σⱼ xⱼAᵢⱼ)` while this one
/// squares a single sum. `factorized_matches_general_path` pins the agreement.
#[inline]
fn quad_a_factorized<D: DualNum<f64> + Copy>(
    n: usize,
    x: &[D],
    sqrt_a: &[D],
    a_bar: &mut [D],
) -> D {
    let mut s = D::from(0.0);
    for j in 0..n {
        s += x[j] * sqrt_a[j];
    }
    for i in 0..n {
        a_bar[i] = sqrt_a[i] * s * 2.0;
    }
    s * s
}

/// The factorized form plus a **sparse correction** — `O(N + nnz)`.
///
/// Real assays are not quite k_ij-free: a handful of pairs (N₂, CO₂, H₂S
/// against the hydrocarbons) carry non-zero values while the other ~90 000
/// entries are structurally zero. Splitting the sum keeps the collapse and
/// pays only for the exceptions:
///
/// ```text
///   rᵢ = Σⱼ xⱼ√Aⱼ kᵢⱼ   (only the non-zero entries contribute)
///   Āᵢ = 2√Aᵢ(S − rᵢ)
///   A  = S² − Σᵢ xᵢ√Aᵢ rᵢ
/// ```
///
/// `entries` must list **every** non-zero `(i, j)` of the matrix, both
/// triangles and the diagonal — not a symmetric half. That keeps this exactly
/// equivalent to the dense path even for an asymmetric `kij`, which nothing
/// forbids the caller from supplying.
#[inline]
fn quad_a_sparse<D: DualNum<f64> + Copy>(
    n: usize,
    x: &[D],
    sqrt_a: &[D],
    entries: &[KijEntry],
    a_bar: &mut [D],
    r: &mut [D],
) -> D {
    let mut s = D::from(0.0);
    for j in 0..n {
        s += x[j] * sqrt_a[j];
    }
    // Per-row correction rᵢ, touched once per stored non-zero. `r` is caller
    // scratch so the sparse path allocates nothing either.
    for slot in r.iter_mut().take(n) {
        *slot = D::from(0.0);
    }
    for e in entries {
        let (i, j) = (e.i as usize, e.j as usize);
        r[i] += x[j] * sqrt_a[j] * e.kij;
    }
    let mut a = s * s;
    for i in 0..n {
        a -= x[i] * sqrt_a[i] * r[i];
        a_bar[i] = sqrt_a[i] * (s - r[i]) * 2.0;
    }
    a
}

/// One stored non-zero binary interaction parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KijEntry {
    /// Row index.
    pub i: u32,
    /// Column index.
    pub j: u32,
    /// The interaction parameter itself. **Dimensionless.**
    pub kij: f64,
}

/// A sparse view of a binary-interaction matrix, built once and reused.
///
/// Scanning an N×N matrix for its non-zeros is itself `O(N²)`, so doing it
/// per evaluation would defeat the purpose. This type exists to pay that cost
/// **once** and hand every later evaluation an `O(N + nnz)` path; it is
/// therefore owned by [`TpCache`], which is already the "hoist across many
/// compositions" vehicle (a column solve sweeps composition at fixed T, P).
///
/// The uncached [`mixture_params`] entry point keeps the free part of the
/// optimization — an **empty** `kij` still selects the `O(N)` factorized path,
/// because emptiness costs nothing to detect — and otherwise runs the general
/// double loop, whose complexity a per-call scan could not have improved on.
#[derive(Debug, Clone, Default)]
pub struct KijIndex {
    entries: Vec<KijEntry>,
    n: usize,
}

impl KijIndex {
    /// Scan a dense `kij` matrix into its non-zero entries. `O(N²)`, once.
    ///
    /// An empty matrix yields an empty index, which is the same thing the
    /// zero-`kij` fast path wants — callers need not special-case it.
    pub fn build(kij: &[Vec<f64>]) -> Self {
        let n = kij.len();
        let mut entries = Vec::new();
        for (i, row) in kij.iter().enumerate() {
            for (j, &k) in row.iter().enumerate() {
                if k != 0.0 {
                    entries.push(KijEntry {
                        i: i as u32,
                        j: j as u32,
                        kij: k,
                    });
                }
            }
        }
        Self { entries, n }
    }

    /// Number of stored non-zero interaction parameters.
    pub fn nnz(&self) -> usize {
        self.entries.len()
    }

    /// Fraction of the N×N matrix that is non-zero, in `[0, 1]`.
    pub fn density(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.entries.len() as f64 / (self.n * self.n) as f64
        }
    }

    /// True when no interaction parameter is non-zero — the factorized case.
    pub fn is_zero(&self) -> bool {
        self.entries.is_empty()
    }

    /// The stored non-zeros.
    #[inline]
    fn entries(&self) -> &[KijEntry] {
        &self.entries
    }
}

/// Which quadratic form to evaluate for classical mixing.
enum KijForm<'a> {
    /// Every kᵢⱼ is zero — the form factorizes. `O(N)`.
    Zero,
    /// Few enough non-zeros that the correction beats the double loop.
    /// `O(N + nnz)`.
    Sparse(&'a [KijEntry]),
    /// The general double loop. `O(N²)`.
    Dense,
}

/// Above this fill fraction the sparse correction stops paying.
///
/// The sparse path walks an indirection-heavy `(i, j, k)` list, which LLVM
/// cannot vectorize, while the dense loop is a flat sequential scan whose cost
/// does not care how many entries are zero. Below this density the asymptotics
/// win; above it the constant factor does.
///
/// **Measured, not guessed** (N = 100 cached `ln_phi_mix`, this machine):
///
/// ```text
///   density   0.010   0.050   0.099   0.198      dense (any fill)
///   sparse    476ns   1.61µs  3.24µs  6.13µs     5.91µs
/// ```
///
/// Sparse grows linearly in `nnz` and crosses the flat dense cost at
/// **d ≈ 0.19**. The threshold sits below the crossover on purpose: the
/// constant factor drifts with N and cache behaviour, and picking the wrong
/// side costs far more when the matrix is large. A first draft of this
/// constant said 0.25 — the sweep above is what corrected it.
const SPARSE_KIJ_MAX_DENSITY: f64 = 0.15;

/// Classify the interaction matrix for this evaluation.
///
/// The empty check is free and always available. The sparse route needs a
/// prebuilt index, which only the cached entry point has — see [`KijIndex`]
/// for why scanning per call would be self-defeating.
#[inline]
fn kij_form<'a>(kij: &[Vec<f64>], index: Option<&'a KijIndex>, n: usize) -> KijForm<'a> {
    if kij.is_empty() {
        return KijForm::Zero;
    }
    match index {
        Some(idx) if idx.is_zero() => KijForm::Zero,
        Some(idx) if (idx.nnz() as f64) < SPARSE_KIJ_MAX_DENSITY * (n * n) as f64 => {
            KijForm::Sparse(idx.entries())
        }
        _ => KijForm::Dense,
    }
}

fn mixture_params_with<D: DualNum<f64> + Copy>(
    spec: &MixtureSpec,
    t: D,
    x: &[D],
    pure: &PureParams<D>,
    kij_index: Option<&KijIndex>,
    out: &mut MixtureParams<D>,
    scratch: &mut Buf<D>,
) -> Result<(), MixError> {
    let n = x.len();
    // Milestone 18 (U6): every per-component buffer is caller-owned and only
    // grows. After the first call at a given n this loop is a no-op and the
    // whole evaluation is allocation-free — see `OPTIMIZATION_PLAN_PART2.md`
    // §7.6 for the measurement that justified threading them through.
    out.resize(n);
    if scratch.len() < n {
        scratch.resize(n, D::from(0.0));
    }
    let (ai, bi) = (&pure.big_a, &pure.big_b);

    // B is linear (B̄ᵢ = Bᵢ) for every rule except Wong-Sandler, which
    // derives (B, B̄ᵢ) from its own quadratic bij combination below.
    let lin_b = |x: &[D]| -> D {
        let mut b = D::from(0.0);
        for j in 0..n {
            b += x[j] * bi[j];
        }
        b
    };

    // GE helper: ln γᵢ vector + Gᴱ/RT for the coupled activity model.
    let ge_terms = |x: &[D]| -> (Buf<D>, D) {
        let ge = spec.ge.expect("validated: GE rule has GeSpec");
        let mut lng: Buf<D> = smallvec::smallvec![D::from(0.0); n];
        ln_gamma_all_generic(ge.model, x, ge.aij, ge.alpha, ge.vl, ge.delta, t, &mut lng);
        let mut g_rt = D::from(0.0);
        for i in 0..n {
            g_rt += x[i] * lng[i];
        }
        (lng, g_rt)
    };

    let fc = crate::eos::family_constants(spec.eos);

    // --- mixture (A, B) + (Āᵢ, B̄ᵢ) per rule -----------------------------
    let (big_a, big_b): (D, D) = match spec.rule {
        // Classical one-fluid and IVDW share the same math (VB6 implements
        // them as separate cases with identical formulas — see the
        // extraction of clsQbicsMulticomp.cls:455-476 vs :552-568).
        MixingRule::Classical | MixingRule::IVDW => {
            let sq = &pure.sqrt_a;
            // Milestone 18 / petroleum plan §1.1 — pick the cheapest form the
            // interaction matrix allows. All three produce the same (A, Āᵢ)
            // up to summation order; `factorized_matches_general_path` and
            // `sparse_matches_general_path` pin that.
            let a = match kij_form(spec.kij, kij_index, n) {
                KijForm::Zero => quad_a_factorized(n, x, sq, &mut out.a_bar),
                KijForm::Sparse(entries) => {
                    quad_a_sparse(n, x, sq, entries, &mut out.a_bar, scratch)
                }
                KijForm::Dense => {
                    let a_ij = |i: usize, j: usize| sq[i] * sq[j] * (1.0 - kij_at(spec.kij, i, j));
                    quad_a(n, x, a_ij, &mut out.a_bar)
                }
            };
            let b = lin_b(x);
            for i in 0..n {
                out.b_bar[i] = bi[i];
            }
            (a, b)
        }

        // IIVDW: composition-dependent kij, km(i,j) = kij·xᵢ + kji·xⱼ
        // (VB6 clsQbicsMulticomp.cls:478-517). Because Aᵢⱼ now depends on
        // x, Āᵢ picks up extra terms; derived from Āᵢ = 2A + ∂A/∂xᵢ −
        // Σₖ xₖ·∂A/∂xₖ (Euler / projective identity). The k-part of A is
        // Σₖⱼ xₖxⱼ√(AₖAⱼ)(kₖⱼxₖ + kⱼₖxⱼ) = 2Σₖⱼ xₖ²xⱼ√(AₖAⱼ)·kₖⱼ, so
        //   ∂A/∂xᵢ  = 2Σⱼ xⱼ√(AᵢAⱼ)(1−kmᵢⱼ) − 2xᵢΣⱼ xⱼ√(AᵢAⱼ)·kᵢⱼ
        //   Σₖxₖ∂A/∂xₖ = 2A − 2Σₖⱼ xₖ²xⱼ√(AₖAⱼ)·kₖⱼ
        //   ⇒ Āᵢ = ∂A/∂xᵢ + 2Σₖⱼ xₖ²xⱼ√(AₖAⱼ)·kₖⱼ
        // xₖ²xⱼ is not symmetric in (k, j), so kₖⱼ must NOT be replaced by
        // the mean of kₖⱼ and kⱼₖ. The VB6 does the equivalent for a binary,
        // and so did this crate until 0.21.0: right only when k₁₂ = k₂₁,
        // up to 6 % off in φ̂ for CO₂/n-butane with k = 0.12 / 0.05.
        MixingRule::IIVDW => {
            let sq = &pure.sqrt_a;
            let sqrt_aa = |i: usize, j: usize| -> D { sq[i] * sq[j] };
            let mut a = D::from(0.0);
            let a_bar = &mut out.a_bar;
            // sum3 = 2Σₖⱼ xₖ²xⱼ√(AₖAⱼ)·kₖⱼ
            let mut sum3 = D::from(0.0);
            for k in 0..n {
                let mut inner = D::from(0.0);
                for j in 0..n {
                    inner += x[j] * (sqrt_aa(k, j) * (2.0 * kij_at(spec.kij, k, j)));
                }
                sum3 += x[k] * x[k] * inner;
            }
            for i in 0..n {
                let mut row = D::from(0.0); // Σⱼ xⱼ√(AᵢAⱼ)(1−kmᵢⱼ)
                let mut row_k = D::from(0.0); // 2Σⱼ xⱼ√(AᵢAⱼ)·kᵢⱼ
                for j in 0..n {
                    let km = x[i] * kij_at(spec.kij, i, j) + x[j] * kij_at(spec.kij, j, i);
                    row += x[j] * sqrt_aa(i, j) * (-km + 1.0);
                    row_k += x[j] * (sqrt_aa(i, j) * (2.0 * kij_at(spec.kij, i, j)));
                }
                a += x[i] * row;
                a_bar[i] = row * 2.0 - x[i] * row_k + sum3;
            }
            let b = lin_b(x);
            for i in 0..n {
                out.b_bar[i] = bi[i];
            }
            (a, b)
        }

        // Wong-Sandler (21) — VB6 clsQbicsMulticomp.cls:422-453 in
        // dimensionless form (b − a/RT ↔ B − A since A = aP/(RT)²,
        // B = bP/RT):
        //   Qᵂ = ΣΣ xᵢxⱼ·bijᵂ,  bijᵂ = ½[(Bᵢ−Aᵢ)+(Bⱼ−Aⱼ)](1−kᵢⱼ)
        //   Dᵂ = Σ xᵢ·αᵢ + Gᴱ/(c*·RT),  αᵢ = Aᵢ/Bᵢ
        //   B  = Qᵂ/(1−Dᵂ),  A = B·Dᵂ
        // Derivatives (legacy derivada1/derivada2, :285-291):
        //   B̄ᵢ = 2Σⱼxⱼbijᵂ/(1−Dᵂ) − Qᵂ(1−D̄ᵢᵂ)/(1−Dᵂ)²,  D̄ᵢᵂ = αᵢ + lnγᵢ/c*
        //   Āᵢ = Dᵂ·B̄ᵢ + B·D̄ᵢᵂ
        MixingRule::WongSandler => {
            let (lng, g_rt) = ge_terms(x);
            let c_star = hv_c_constant(spec.eos);
            // Milestone 18, extended: Wong-Sandler's quadratic collapses too,
            // and for a *different* reason than the classical one. Its cross
            // term is a **sum**, `bijᵂ = ½(cᵢ + cⱼ)(1 − kᵢⱼ)` with
            // `cᵢ = Bᵢ − Aᵢ`, so with every kᵢⱼ = 0 the double sum separates:
            //
            //   Qᵂ = ½ΣᵢΣⱼ xᵢxⱼ(cᵢ + cⱼ) = ½(C·X + X·C) = C·X
            //   Σⱼ xⱼ bijᵂ                = ½(cᵢ·X + C)
            //
            // where C = Σxᵢcᵢ and X = Σxᵢ. Written with X rather than
            // assuming Σx = 1: the dual paths normalize in dual arithmetic
            // and the identity must hold there too, not just to machine
            // precision on the value path.
            //
            // This matters more than the classical collapse per call —
            // Wong-Sandler is the mixing rule Part 2 §1 measured at 5.1× the
            // analytic path — and it is the same O(N²) → O(N) shape change.
            let mut q_ws = D::from(0.0);
            let mut row_ws: Buf<D> = smallvec::smallvec![D::from(0.0); n];
            if spec.kij.is_empty() {
                let (mut c_sum, mut x_sum) = (D::from(0.0), D::from(0.0));
                for j in 0..n {
                    c_sum += x[j] * (bi[j] - ai[j]);
                    x_sum += x[j];
                }
                q_ws = c_sum * x_sum;
                for i in 0..n {
                    row_ws[i] = ((bi[i] - ai[i]) * x_sum + c_sum) * 0.5;
                }
            } else {
                let bij_ws = |i: usize, j: usize| -> D {
                    ((bi[i] - ai[i]) + (bi[j] - ai[j])) * (0.5 * (1.0 - kij_at(spec.kij, i, j)))
                };
                for i in 0..n {
                    let mut row = D::from(0.0);
                    for j in 0..n {
                        row += x[j] * bij_ws(i, j);
                    }
                    q_ws += x[i] * row;
                    row_ws[i] = row;
                }
            }
            let mut d_ws = g_rt / c_star;
            for i in 0..n {
                d_ws += x[i] * (ai[i] / bi[i]);
            }
            let one_minus_d = -d_ws + 1.0;
            let b = q_ws / one_minus_d;
            let a = b * d_ws;
            for i in 0..n {
                let d_bar_i = lng[i] / c_star + ai[i] / bi[i];
                let b_bar_i = row_ws[i] * 2.0 / one_minus_d
                    - q_ws * (-d_bar_i + 1.0) / (one_minus_d * one_minus_d);
                out.b_bar[i] = b_bar_i;
                out.a_bar[i] = d_ws * b_bar_i + b * d_bar_i;
            }
            (a, b)
        }

        // Huron-Vidal original / simplified, MHV1 — all share the linear-b,
        // α-combination structure with different ᾱᵢ (VB6 :519-531, :606-624,
        // :533-550):
        //   α = A/B = Σxᵢαᵢ + Gᴱ/(c·RT)                     (HOV)
        //   α = Σxᵢαᵢ + [Gᴱ/RT + Σxᵢ·ln(B/Bᵢ)]/c            (HVS; c = c*)
        //   same with c = q₁                                 (MHV1)
        MixingRule::HuronVidalOriginal | MixingRule::HuronVidalSimplified | MixingRule::MHV1 => {
            let (lng, g_rt) = ge_terms(x);
            let c = match spec.rule {
                MixingRule::MHV1 => MHV1_Q1,
                _ => hv_c_constant(spec.eos),
            };
            let b = lin_b(x);
            let mut alpha_sum = D::from(0.0);
            for i in 0..n {
                alpha_sum += x[i] * (ai[i] / bi[i]);
            }
            let with_b_log = spec.rule != MixingRule::HuronVidalOriginal;
            let alpha_mix = if with_b_log {
                let mut blog = D::from(0.0);
                for i in 0..n {
                    blog += x[i] * (b / bi[i]).ln();
                }
                alpha_sum + (g_rt + blog) / c
            } else {
                alpha_sum + g_rt / c
            };
            let a = b * alpha_mix;
            for i in 0..n {
                out.b_bar[i] = bi[i];
            }
            for i in 0..n {
                let alpha_bar_i = if with_b_log {
                    // ᾱᵢ = αᵢ + [lnγᵢ + ln(B/Bᵢ) + Bᵢ/B − 1]/c
                    (lng[i] + (b / bi[i]).ln() + b.recip() * bi[i] - 1.0) / c + ai[i] / bi[i]
                } else {
                    lng[i] / c + ai[i] / bi[i]
                };
                out.a_bar[i] = alpha_bar_i * b + alpha_mix * bi[i];
            }
            (a, b)
        }

        // MHV2 — quadratic in α (VB6 :571-603):
        //   q₁·α + q₂·α² = Σxᵢ(q₁αᵢ + q₂αᵢ²) + Gᴱ/RT + Σxᵢ·ln(B/Bᵢ)
        //   ᾱᵢ = [q₁αᵢ + q₂(αᵢ²+α²) + lnγᵢ + ln(B/Bᵢ) + Bᵢ/B − 1]/(q₁+2q₂α)
        MixingRule::MHV2 => {
            let (lng, g_rt) = ge_terms(x);
            let (q1, q2) = (MHV2_Q1, MHV2_Q2);
            let b = lin_b(x);
            let mut rhs = g_rt;
            for i in 0..n {
                let alpha_i = ai[i] / bi[i];
                rhs += x[i] * (alpha_i * q1 + alpha_i * alpha_i * q2);
                rhs += x[i] * (b / bi[i]).ln();
            }
            // q₂α² + q₁α − rhs = 0 → α = [−q₁ ± √(q₁² + 4q₂·rhs)]/(2q₂);
            // legacy picks the larger root (:593-597).
            let disc = (rhs * (4.0 * q2) + q1 * q1).sqrt();
            let r1 = (disc - q1) / (2.0 * q2);
            let r2 = (-disc - q1) / (2.0 * q2);
            let alpha_mix = if r1.re() >= r2.re() { r1 } else { r2 };
            let a = b * alpha_mix;
            let denom = alpha_mix * (2.0 * q2) + q1;
            for i in 0..n {
                out.b_bar[i] = bi[i];
            }
            for i in 0..n {
                let alpha_i = ai[i] / bi[i];
                // ᾱᵢ = [q₁αᵢ + q₂(αᵢ²+α²) + lnγᵢ + ln(B/Bᵢ) + Bᵢ/B − 1]/(q₁+2q₂α).
                // Note: this uses the CORRECT lnγᵢ — the VB6 MHV2 branch
                // reads a stale variable here (legacy bug, module docs).
                let alpha_bar_i = (lng[i]
                    + (b / bi[i]).ln()
                    + b.recip() * bi[i]
                    + (alpha_mix * alpha_mix + alpha_i * alpha_i) * q2
                    + alpha_i * q1
                    - 1.0)
                    / denom;
                out.a_bar[i] = alpha_bar_i * b + alpha_mix * bi[i];
            }
            (a, b)
        }

        // C-parameter rules rejected in validate().
        MixingRule::PatelTejaC | MixingRule::PatelTejaUSBC | MixingRule::SchmidtWenzelC => {
            unreachable!("validated")
        }
    };

    // --- (U, W) + derivatives ---------------------------------------------
    let (u, w) = if !spec.eos.is_three_parameter() {
        // 2-parameter families: U = k1·B, W = k2·B² exactly, so
        // Ūᵢ = k1·B̄ᵢ and W̄ᵢ = 2·k2·B·B̄ᵢ.
        for i in 0..n {
            let bb = out.b_bar[i];
            out.u_bar[i] = bb * fc.k1;
            out.w_bar[i] = big_b * bb * (2.0 * fc.k2);
        }
        (big_b * fc.k1, big_b * big_b * fc.k2)
    } else {
        three_param_uw(spec, x, pure, big_b, out)?
    };

    out.big_a = big_a;
    out.big_b = big_b;
    out.u = u;
    out.w = w;
    Ok(())
}

/// Mixture (U, W) + derivatives for the 3-parameter EOS (Ref (4),
/// legacy/pascal/TERMOII.PAS:234-262).
///
/// - Schmidt-Wenzel: C = Σxᵢ√Aᵢ·ωᵢ / Σxᵢ√Aᵢ (√A-weighted acentric factor);
///   U = (1+3C)·B, W = −3C·B².
/// - Patel-Teja: C = Σxᵢ·Cᵢ (linear); U = B + C, W = −B·C.
/// - Patel-Teja USB: C = Σxᵢ√Bᵢ·Cᵢ / Σxᵢ√Bᵢ; same (U, W) shape as PT.
///
/// Derivatives via ∂(nQ)/∂nᵢ = Q + ∂Q/∂xᵢ − Σₖxₖ∂Q/∂xₖ for degree-0 Q(x)
/// (and the (1/n)∂(n²·)/∂nᵢ analog for W). For the weighted averages,
/// Σₖxₖ·∂C/∂xₖ = 0, which simplifies the algebra below.
fn three_param_uw<D: DualNum<f64> + Copy>(
    spec: &MixtureSpec,
    x: &[D],
    pure: &PureParams<D>,
    big_b: D,
    out: &mut MixtureParams<D>,
) -> Result<(D, D), MixError> {
    let n = x.len();
    match spec.eos {
        CubicEos::SchmidtWenzel => {
            // C = F/E, F = Σxⱼ√Aⱼωⱼ, E = Σxⱼ√Aⱼ. ∂C/∂xᵢ = √Aᵢ(ωᵢ−C)/E.
            let mut f_num = D::from(0.0);
            let mut e_den = D::from(0.0);
            for j in 0..n {
                let sa = pure.sqrt_a[j];
                f_num += x[j] * (sa * spec.components[j].omega);
                e_den += x[j] * sa;
            }
            let c = f_num / e_den;
            let u = (c * 3.0 + 1.0) * big_b;
            let w = c * big_b * big_b * (-3.0);
            for i in 0..n {
                let dc = (-c + spec.components[i].omega) * pure.sqrt_a[i] / e_den;
                let bb = out.b_bar[i];
                // Ū: nU = (1+3C)·nB → Ūᵢ = (1+3C)B̄ᵢ + 3B·∂(nC)/∂nᵢ|proj
                // with ∂(nC)... collapsing to dc (Σxₖ∂C/∂xₖ = 0):
                out.u_bar[i] = (c * 3.0 + 1.0) * bb + big_b * dc * 3.0;
                // W̄: n²W = −3C(nB)² → W̄ᵢ = −3[dc·B² + 2C·B·B̄ᵢ]
                out.w_bar[i] = (dc * big_b * big_b + c * big_b * bb * 2.0) * (-3.0);
            }
            Ok((u, w))
        }
        CubicEos::PatelTeja | CubicEos::PatelTejaUSB => {
            let ci = &pure.big_c;
            let (c, dc_dx): (D, Buf<D>) = if spec.eos == CubicEos::PatelTeja {
                // Linear: C = Σxᵢ·Cᵢ; ∂(nC)/∂nᵢ = Cᵢ.
                let mut c = D::from(0.0);
                for j in 0..n {
                    c += x[j] * ci[j];
                }
                (c, (0..n).map(|i| ci[i]).collect())
            } else {
                // √B-weighted: C = Σxⱼ√Bⱼ·Cⱼ / Σxⱼ√Bⱼ.
                // ∂C/∂xᵢ = √Bᵢ(Cᵢ−C)/E with Σxₖ∂C/∂xₖ = 0, so
                // ∂(nC)/∂nᵢ = C + ∂C/∂xᵢ.
                let mut num = D::from(0.0);
                let mut e_den = D::from(0.0);
                for j in 0..n {
                    let sb = pure.sqrt_b[j];
                    num += x[j] * (sb * ci[j]);
                    e_den += x[j] * sb;
                }
                let c = num / e_den;
                let bars: Buf<D> = (0..n)
                    .map(|i| c + (-c + ci[i]) * pure.sqrt_b[i] / e_den)
                    .collect();
                (c, bars)
            };
            // U = B + C, W = −B·C.
            let u = big_b + c;
            let w = -(big_b * c);
            for i in 0..n {
                let c_bar_i = dc_dx[i]; // ∂(nC)/∂nᵢ
                let bb = out.b_bar[i];
                out.u_bar[i] = bb + c_bar_i;
                // n²W = −(nB)(nC) → (1/n)∂/∂nᵢ = −[B̄ᵢ·C + B·C̄ᵢ]
                out.w_bar[i] = -(bb * c + big_b * c_bar_i);
            }
            Ok((u, w))
        }
        _ => unreachable!("three_param_uw called for 2-parameter EOS"),
    }
}

// ===========================================================================
// Mixture Z and partial fugacity coefficients.
// ===========================================================================

/// Solve the generalized cubic for Z at the given phase, generic over D.
///
/// The real root comes from Cardano on the real parts; the dual parts are
/// then recovered by Newton polish in D arithmetic (2 steps — exact for the
/// derivative components since the real part is already converged). This is
/// the standard implicit-function trick for differentiating through a root
/// solve (used by FeOS for the same purpose).
pub(crate) fn z_mix_generic<D: DualNum<f64> + Copy>(
    pars: &MixtureParams<D>,
    phase: PhaseId,
) -> Result<D, MixError> {
    let (a, b, u, w) = (pars.big_a, pars.big_b, pars.u, pars.w);
    let c2 = u - b - 1.0;
    let c1 = a + w - u - b * u;
    let c0 = -(a * b + w + b * w);
    let (roots, count) = solve_real(1.0, c2.re(), c1.re(), c0.re())?;
    // Physical-root selection by direct comparison (same policy as the
    // pure-component path): liquid = smallest root > B, vapor = largest.
    let mut z0: Option<f64> = None;
    for &r in &roots[..count] {
        if r <= b.re() {
            continue;
        }
        z0 = Some(match (z0, phase) {
            (None, _) => r,
            (Some(cur), PhaseId::Liquid) => cur.min(r),
            (Some(cur), PhaseId::Vapor) => cur.max(r),
        });
    }
    let z0 = z0.ok_or(MixError::NoRootForPhase {
        phase,
        big_b: b.re(),
    })?;
    // Newton polish in D arithmetic to propagate derivatives through the
    // implicit root. Guarded: at a near-double root f'(Z) ≈ 0 and the
    // polish would blow up — skip it there (the value is still correct;
    // derivatives at a merging root are ill-defined anyway).
    let mut z = D::from(z0);
    for _ in 0..2 {
        let f = ((z + c2) * z + c1) * z + c0;
        let fp = (z * 3.0 + c2 * 2.0) * z + c1;
        if fp.re().abs() < 1e-10 {
            break;
        }
        z -= f / fp;
    }
    Ok(z)
}

/// ln φ̂ᵢ for every component from an **already-built** mixture state.
///
/// Split out of [`ln_phi_all_generic`] (Part 1 §8 of the performance audit) so
/// a caller that needs *both* cubic roots at one composition — the min-Gibbs
/// root selection the stability test drives — builds the composition-dependent
/// [`MixtureParams`] **once** and evaluates each candidate root against it.
/// Everything in `pars` (the pure Aᵢ/Bᵢ/Uᵢ/Wᵢ, the mixing rule's n² attractive
/// sum, the cubic's coefficients) is root-independent; only `z` differs between
/// the liquid and vapor branches.
///
/// Writes one value per component into `out`, which the caller sizes to
/// `pars.a_bar.len()`. Returns nothing and allocates nothing.
///
/// The closed form for the generalized cubic (module docs):
/// ```text
///   ln φ̂ᵢ = −ln(Z−B) + B̄ᵢ/(Z−B) − (Āᵢ−A)·Ĩ − A·Z/q(Z)
///            + A·[J₁(Ūᵢ−U) + J₀(W̄ᵢ−2W)]
/// ```
fn ln_phi_from_params_generic<D: DualNum<f64> + Copy>(
    pars: &MixtureParams<D>,
    z: D,
    out: &mut [D],
) {
    let (a, b, u, w) = (pars.big_a, pars.big_b, pars.u, pars.w);
    let q = (z + u) * z + w;
    let itilde = i_tilde_generic(z, u, w);
    // J₀ = (2Z+U)/(D²·q) − 2Ĩ/D², J₁ = 1/(2q) − (U/2)·J₀; D² = U²−4W.
    // Degenerate D² ≈ 0 (VdW): J₀ = 1/(3(Z+U/2)³), J₁ = ∫z/q² with
    // q = (z+U/2)² → J₁ = 1/(2(Z+U/2)²) − (U/2)·J₀.
    let disc = u * u - w * 4.0;
    let scale = (u.re() * u.re()).max(4.0 * w.re().abs()).max(1e-300);
    let j0 = if disc.re().abs() <= 1e-12 * scale {
        ((z + u * 0.5).powi(3) * 3.0).recip()
    } else {
        ((z * 2.0 + u) / q - itilde * 2.0) / disc
    };
    let j1 = (q * 2.0).recip() - u * 0.5 * j0;
    let ln_zb = (z - b).ln();
    let az_q = a * z / q;
    for i in 0..out.len() {
        out[i] = -ln_zb + pars.b_bar[i] / (z - b) - (pars.a_bar[i] - a) * itilde - az_q
            + a * (j1 * (pars.u_bar[i] - u) + j0 * (pars.w_bar[i] - w * 2.0));
    }
}

/// ln φ̂ᵢ for every component, generic over the scalar type: build the mixture
/// state at `x`, pick the requested cubic root, evaluate.
fn ln_phi_all_generic<D: DualNum<f64> + Copy>(
    spec: &MixtureSpec,
    t: D,
    p: D,
    x: &[D],
    phase: PhaseId,
) -> Result<Buf<D>, MixError> {
    let pars = mixture_params(spec, t, p, x)?;
    let z = z_mix_generic(&pars, phase)?;
    let mut out: Buf<D> = smallvec::smallvec![D::from(0.0); x.len()];
    ln_phi_from_params_generic(&pars, z, &mut out);
    Ok(out)
}

/// Every buffer one generic (dual-number) fugacity evaluation needs, owned by
/// the caller so a repeated evaluation reuses them (audit Part 2 §7, the
/// `MixtureScratch` idea; `OPTIMIZATION_PLAN_PART2.md` §12).
///
/// The mixture core's buffers are `SmallVec<[D; 8]>`: inline up to 8
/// components, on the heap above that. [`ln_phi_all_generic`] builds 13 of
/// them per call, so a 10-component call made 13 allocations. Buffers kept
/// here keep their heap capacity between calls.
struct GenericWorkspace<D> {
    pure: PureParams<D>,
    pars: MixtureParams<D>,
    scratch: Buf<D>,
    /// The composition as constants of type `D`.
    x: Buf<D>,
    /// ln φ̂ᵢ of the last evaluation (length = that call's component count).
    out: Buf<D>,
}

impl<D: DualNum<f64> + Copy> GenericWorkspace<D> {
    fn new() -> Self {
        Self {
            pure: PureParams::new(),
            pars: MixtureParams::new(),
            scratch: Buf::new(),
            x: Buf::new(),
            out: Buf::new(),
        }
    }

    /// [`ln_phi_all_generic`] at a real (derivative-free) composition `x`,
    /// leaving ln φ̂ᵢ in `self.out`. Same value, same errors.
    fn ln_phi_at(
        &mut self,
        spec: &MixtureSpec,
        t: D,
        p: D,
        x: &[f64],
        phase: PhaseId,
    ) -> Result<(), MixError> {
        validate(spec, x.len())?;
        self.x.clear();
        self.x.extend(x.iter().map(|&xi| D::from(xi)));
        pure_params_into(spec.eos, spec.rule, t, p, spec.components, &mut self.pure);
        mixture_params_with(
            spec,
            t,
            &self.x,
            &self.pure,
            None,
            &mut self.pars,
            &mut self.scratch,
        )?;
        let z = z_mix_generic(&self.pars, phase)?;
        self.out.clear();
        self.out.resize(x.len(), D::from(0.0));
        ln_phi_from_params_generic(&self.pars, z, &mut self.out);
        Ok(())
    }
}

// One workspace per thread for each dual type on a hot path: `Dual64` (the
// ∂/∂T and ∂/∂P passes of the saturation solvers) and `Dual2_64` (the
// stage-thermodynamics pass). Thread-local rather than threaded through the
// public functions, so no signature changes and the rayon batch workers each
// get their own. `RefCell` gives the mutable borrow; nothing here re-enters.
thread_local! {
    static WS_DUAL: std::cell::RefCell<GenericWorkspace<num_dual::Dual64>> =
        std::cell::RefCell::new(GenericWorkspace::new());
    static WS_DUAL2: std::cell::RefCell<GenericWorkspace<num_dual::Dual2_64>> =
        std::cell::RefCell::new(GenericWorkspace::new());
}

/// Mixture Z-factor for the requested phase.
///
/// `t` in **K**, `p` in **kPa absolute**, `x` mole fractions (must sum
/// to 1). Returns dimensionless Z.
pub fn z_mix(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<f64, MixError> {
    let pars = mixture_params::<f64>(spec, t, p, x)?;
    z_mix_generic::<f64>(&pars, phase)
}

/// Partial fugacity coefficients ln φ̂ᵢ for every component.
///
/// # Arguments
/// * `t` — Temperature in **K**.
/// * `p` — Pressure in **kPa absolute**.
/// * `x` — Phase mole fractions (length N, sum to 1).
/// * `phase` — Which Z root the phase uses.
///
/// # Returns
/// One ln φ̂ᵢ per component, **dimensionless** (exponentiate for φ̂ᵢ).
pub fn ln_phi_mix(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<Vec<f64>, MixError> {
    let mut out = vec![0.0; x.len()];
    ln_phi_mix_into(spec, t, p, x, phase, &mut out)?;
    Ok(out)
}

// ===========================================================================
// Per-(T, P) cache — audit Part 2 §1.
// ===========================================================================

/// The composition-**independent** half of a mixture evaluation, held across
/// many compositions at one `(T, P)`.
///
/// A PT flash sweeps composition at fixed temperature and pressure: every
/// outer iteration re-splits the feed and re-evaluates both phases, but each
/// component's α(Tr), Aᵢ, Bᵢ, Cᵢ and √Aᵢ depend only on `(T, P, eos)`. Rebuilt
/// per evaluation that is roughly twenty redundant passes over the α dispatch
/// and its transcendentals for one solve. Build a `TpCache` once and hand it to
/// [`ln_phi_mix_cached_into`] instead.
///
/// The cache is keyed on `(eos, T, P, n)` and [`TpCache::matches`] checks that key,
/// so a stale cache is a detectable error rather than a silently wrong number.
///
/// ```ignore
/// let cache = TpCache::new(&spec, 350.0, 2000.0)?;
/// for x in compositions {
///     ln_phi_mix_cached_into(&spec, &cache, &x, PhaseId::Liquid, &mut out)?;
/// }
/// ```
/// Reusable working buffers for an allocation-free mixture evaluation.
///
/// Milestone 18 (U6). [`TpCache`] hoists the composition-**independent** work
/// across a solve; this hoists the composition-**dependent** buffers. Together
/// they make a composition sweep at fixed `(T, P)` allocate nothing after the
/// first evaluation.
///
/// Buffers only ever grow, so one workspace serves a whole solve — and can be
/// reused across solves of the same or smaller size.
///
/// ```ignore
/// let cache = TpCache::new(&spec, 350.0, 2000.0)?;
/// let mut ws = MixtureWorkspace::new();
/// for x in compositions {
///     ln_phi_mix_cached_ws_into(&spec, &cache, &mut ws, &x, PhaseId::Liquid, &mut out)?;
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct MixtureWorkspace {
    params: MixtureParams<f64>,
    scratch: Buf<f64>,
}

impl MixtureWorkspace {
    /// An empty workspace. The first evaluation sizes it; later ones reuse it.
    pub fn new() -> Self {
        Self {
            params: MixtureParams::new(),
            scratch: Buf::new(),
        }
    }

    /// The mixture parameters produced by the most recent evaluation.
    pub fn params(&self) -> &MixtureParams<f64> {
        &self.params
    }
}

#[derive(Debug, Clone)]
pub struct TpCache {
    eos: CubicEos,
    t: f64,
    p: f64,
    pure: PureParams<f64>,
    /// The interaction matrix scanned once (Milestone 18). Composition-,
    /// temperature- and pressure-independent, so it outlives every
    /// evaluation this cache serves.
    kij: KijIndex,
}

impl TpCache {
    /// Build the cache for `spec` at `t` (**K**) and `p` (**kPa absolute**).
    ///
    /// # Errors
    /// [`MixError`] if the spec's shapes or rule/EOS pairing are invalid — the
    /// same validation [`mixture_params`] performs, done once here so the
    /// cached evaluations below can skip it.
    pub fn new(spec: &MixtureSpec, t: f64, p: f64) -> Result<Self, MixError> {
        validate(spec, spec.components.len())?;
        let kij = KijIndex::build(spec.kij);
        // Only the non-zero entries need their mirror checked, so this costs
        // O(nnz) on top of the scan that has just been made.
        if spec.rule != MixingRule::IIVDW {
            for e in &kij.entries {
                let (i, j) = (e.i as usize, e.j as usize);
                check_kij_pair(i, j, e.kij, spec.kij[j][i])?;
            }
        }
        Ok(Self {
            eos: spec.eos,
            t,
            p,
            pure: pure_params(spec.eos, spec.rule, t, p, spec.components),
            kij,
        })
    }

    /// Temperature the cache was built at, in **K**.
    #[inline]
    pub fn temperature(&self) -> f64 {
        self.t
    }

    /// Pressure the cache was built at, in **kPa absolute**.
    #[inline]
    pub fn pressure(&self) -> f64 {
        self.p
    }

    /// Pure-component ln φᵢ of component `i` on its **min-Gibbs** root, at the
    /// cache's (T, P), from the cached pure (A, B, U, W) — no α re-evaluation.
    ///
    /// For a pure fluid G^R/RT = ln φ, so the stable root is simply the one
    /// with the lower ln φ. This is the mixture model's own pure limit: the
    /// parameters are the ones every mixture evaluation from this cache uses.
    ///
    /// Returns `None` if the cubic has no physical root (Z > B).
    pub(crate) fn pure_ln_phi_min_gibbs(&self, i: usize) -> Option<f64> {
        let (a, b) = (self.pure.big_a[i], self.pure.big_b[i]);
        let (u, w) = (self.pure.big_u[i], self.pure.big_w[i]);
        // Generalized cubic Z³ + a2·Z² + a1·Z + a0 = 0 (eos.rs `EosState::z`).
        let a2 = u - b - 1.0;
        let a1 = a + w - u - b * u;
        let a0 = -(a * b + w + b * w);
        let (roots, count) = solve_real(1.0, a2, a1, a0).ok()?;
        roots[..count]
            .iter()
            .filter(|&&z| z > b)
            .map(|&z| z - 1.0 - (z - b).ln() - crate::eos::attractive_term_uw(z, a, u, w))
            .reduce(f64::min)
    }

    /// Number of components the cache was built for.
    #[inline]
    pub fn len(&self) -> usize {
        self.pure.big_a.len()
    }

    /// True when built for zero components.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether this cache is valid for `(spec, t, p)` — same EOS, same state,
    /// same component count.
    #[inline]
    pub fn matches(&self, spec: &MixtureSpec, t: f64, p: f64) -> bool {
        self.eos == spec.eos && self.t == t && self.p == p && self.len() == spec.components.len()
    }

    /// Error for a cache that does not match the requested state.
    fn mismatch(&self, spec: &MixtureSpec, t: f64, p: f64) -> MixError {
        MixError::Dimension(format!(
            "TpCache built for {:?} at T={} P={} with {} components, \
             but used for {:?} at T={t} P={p} with {} components",
            self.eos,
            self.t,
            self.p,
            self.len(),
            spec.eos,
            spec.components.len()
        ))
    }
}

/// [`ln_phi_mix_into`] reusing a prebuilt [`TpCache`].
///
/// Identical result; skips the per-component α / dimensionless-parameter pass
/// and the spec validation, both of which the cache already did.
///
/// # Errors
/// [`MixError::Dimension`] if `out.len() != x.len()` or the cache does not
/// match `(spec, t, p)`; otherwise as [`ln_phi_mix`].
pub fn ln_phi_mix_cached_into(
    spec: &MixtureSpec,
    cache: &TpCache,
    x: &[f64],
    phase: PhaseId,
    out: &mut [f64],
) -> Result<(), MixError> {
    if out.len() != x.len() {
        return Err(MixError::Dimension(format!(
            "out.len()={} but composition.len()={}",
            out.len(),
            x.len()
        )));
    }
    if !cache.matches(spec, cache.t, cache.p) || x.len() != cache.len() {
        return Err(cache.mismatch(spec, cache.t, cache.p));
    }
    let mut ws = MixtureWorkspace::new();
    ln_phi_mix_cached_ws_into(spec, cache, &mut ws, x, phase, out)
}

/// [`ln_phi_mix_cached_into`] with a caller-owned [`MixtureWorkspace`] —
/// **allocation-free** after the first call.
///
/// Milestone 18 (U6). `ln_phi_mix_cached_into` allocates a fresh set of
/// per-component buffers on every call; above the `SmallVec` inline capacity
/// of 8 those go to the heap. This variant takes them from the caller, so a
/// solve that sweeps composition at fixed `(T, P)` — a flash, a column stage,
/// a stability search — allocates once and then not at all.
///
/// # Arguments
/// * `x` — mole fractions (length N); `out` receives ln φ̂ᵢ, **dimensionless**.
///
/// # Errors
/// As [`ln_phi_mix_cached_into`].
pub fn ln_phi_mix_cached_ws_into(
    spec: &MixtureSpec,
    cache: &TpCache,
    ws: &mut MixtureWorkspace,
    x: &[f64],
    phase: PhaseId,
    out: &mut [f64],
) -> Result<(), MixError> {
    if out.len() != x.len() {
        return Err(MixError::Dimension(format!(
            "out.len()={} but composition.len()={}",
            out.len(),
            x.len()
        )));
    }
    if !cache.matches(spec, cache.t, cache.p) || x.len() != cache.len() {
        return Err(cache.mismatch(spec, cache.t, cache.p));
    }
    mixture_params_with(
        spec,
        cache.t,
        x,
        &cache.pure,
        Some(&cache.kij),
        &mut ws.params,
        &mut ws.scratch,
    )?;
    let z = z_mix_generic::<f64>(&ws.params, phase)?;
    ln_phi_from_params_generic(&ws.params, z, out);
    Ok(())
}

/// [`ln_phi_mix_min_gibbs_into`] reusing a prebuilt [`TpCache`].
///
/// Combines both Part 1 §8 (one mixture state, both cubic roots) and Part 2 §1
/// (one pure-component pass per state point) — the two together are what make
/// the tangent-plane stability test's inner loop cheap.
///
/// # Errors
/// As [`ln_phi_mix_min_gibbs_into`], plus [`MixError::Dimension`] for a cache
/// that does not match `spec`.
pub fn ln_phi_mix_min_gibbs_cached_into(
    spec: &MixtureSpec,
    cache: &TpCache,
    x: &[f64],
    out: &mut [f64],
) -> Result<(), MixError> {
    let n = x.len();
    if out.len() != n {
        return Err(MixError::Dimension(format!(
            "out.len()={} but composition.len()={n}",
            out.len()
        )));
    }
    if !cache.matches(spec, cache.t, cache.p) || n != cache.len() {
        return Err(cache.mismatch(spec, cache.t, cache.p));
    }
    let mut ws = MixtureWorkspace::new();
    mixture_params_with(
        spec,
        cache.t,
        x,
        &cache.pure,
        Some(&cache.kij),
        &mut ws.params,
        &mut ws.scratch,
    )?;
    min_gibbs_from_params(&ws.params, x, out).map(|_| ())
}

/// Shared tail of the min-Gibbs entry points: evaluate both cubic roots
/// against one mixture state and keep the lower-Gibbs one. Returns which root
/// won, so a caller that needs derivatives of the same ln φ̂ (the phase
/// envelope's analytic Jacobian) can evaluate them on that root.
fn min_gibbs_from_params(
    pars: &MixtureParams<f64>,
    x: &[f64],
    out: &mut [f64],
) -> Result<PhaseId, MixError> {
    let n = x.len();
    let mut trial: Buf<f64> = smallvec::smallvec![0.0; n];
    let mut best_g = f64::INFINITY;
    let mut found = false;
    let mut best_phase = PhaseId::Liquid;
    let mut last_err: Option<MixError> = None;
    for phase in [PhaseId::Liquid, PhaseId::Vapor] {
        match z_mix_generic::<f64>(pars, phase) {
            Ok(z) => {
                ln_phi_from_params_generic(pars, z, &mut trial);
                let g: f64 = (0..n)
                    .filter(|&i| x[i] > 0.0)
                    .map(|i| x[i] * (x[i].ln() + trial[i]))
                    .sum();
                // Strictly-less keeps the liquid root on an exact tie, matching
                // the order the two branches are tried in.
                if !found || g < best_g {
                    best_g = g;
                    out.copy_from_slice(&trial);
                    found = true;
                    best_phase = phase;
                }
            }
            Err(e) => last_err = Some(e),
        }
    }
    if found {
        Ok(best_phase)
    } else {
        Err(last_err.unwrap_or(MixError::NoRootForPhase {
            phase: PhaseId::Liquid,
            big_b: pars.big_b,
        }))
    }
}

/// [`ln_phi_mix`] written into a caller-owned slice — **no heap allocation**.
///
/// Same math, same result, but the caller supplies the destination instead of
/// receiving a fresh `Vec`. The flash's outer loop calls this once per phase
/// per iteration, so returning an owned vector there costs one allocator round
/// trip per call for a buffer whose size never changes (Part 1 §1 of the
/// performance audit).
///
/// Rust-idiom note for readers new to the pattern: an `_into` variant taking
/// `out: &mut [f64]` is the standard way to let a caller control allocation.
/// [`ln_phi_mix`] is written *on top of* this function rather than beside it,
/// so there is exactly one implementation of the thermodynamics.
///
/// # Arguments
/// As [`ln_phi_mix`], plus `out` — a slice of length N receiving ln φ̂ᵢ,
/// **dimensionless**.
///
/// # Errors
/// [`MixError::Dimension`] if `out.len() != x.len()`; otherwise as
/// [`ln_phi_mix`].
pub fn ln_phi_mix_into(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
    out: &mut [f64],
) -> Result<(), MixError> {
    if out.len() != x.len() {
        return Err(MixError::Dimension(format!(
            "out.len()={} but composition.len()={}",
            out.len(),
            x.len()
        )));
    }
    let pars = mixture_params::<f64>(spec, t, p, x)?;
    let z = z_mix_generic::<f64>(&pars, phase)?;
    ln_phi_from_params_generic(&pars, z, out);
    Ok(())
}

/// ln φ̂ᵢ at composition `x` using whichever cubic root gives the lower reduced
/// Gibbs energy `g = Σ xᵢ(ln xᵢ + ln φ̂ᵢ)` — written into a caller-owned slice.
///
/// This is the fugacity a tangent-plane stability test needs: at a candidate
/// single-phase composition, the physically realized phase is the lower-Gibbs
/// root. Both roots come from **one** [`MixtureParams`] build (Part 1 §8 of the
/// performance audit) — the previous route evaluated the whole mixture path
/// twice, recomputing the pure parameters, the mixing rule's n² sum and the
/// cubic coefficients for a state that differs only in which root is selected.
///
/// # Arguments
/// `t` in **K**, `p` in **kPa absolute**, `x` mole fractions (length N);
/// `out` a length-N slice receiving ln φ̂ᵢ, **dimensionless**.
///
/// # Errors
/// [`MixError::Dimension`] on a length mismatch; the underlying root error if
/// *neither* root is physical at this composition.
pub fn ln_phi_mix_min_gibbs_into(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    out: &mut [f64],
) -> Result<(), MixError> {
    let n = x.len();
    if out.len() != n {
        return Err(MixError::Dimension(format!(
            "out.len()={} but composition.len()={n}",
            out.len()
        )));
    }
    ln_phi_mix_min_gibbs_root_into(spec, t, p, x, out).map(|_| ())
}

/// Reduced critical volume `v_c/b` assumed for the three-parameter cubics
/// (Schmidt–Wenzel, Patel–Teja), whose own value depends on the component.
/// It sits between Peng–Robinson's 3.95 and Redlich–Kwong's 3.85.
const THREE_PARAMETER_CRITICAL_V_OVER_B: f64 = 3.9;

/// Label a single-phase cubic mixture state liquid or vapor.
///
/// A state that has not split has no vapor to compare itself with, so the
/// label has to come from the state alone. Two cases:
///
/// * **Two distinct physical roots** — the lower-Gibbs root is the phase
///   that exists; the label is that root's (smallest = liquid).
/// * **One root** — liquid if its molar volume is below the EOS's own
///   critical volume for this mixture's covolume, `v/b < Zc/Ω_b`, vapor
///   otherwise. For a two-parameter cubic `Zc = (1 + Ω_b·(1 − k1))/3`, which
///   follows from the critical-point condition `(Z − Zc)³ = 0`.
///
/// The two cases agree where they meet (the liquid root of a cubic is always
/// below that volume and the vapor root above it), so the label changes only
/// across one curve in the (T, P) plane. Above the critical point that curve
/// is a convention — there is no physical boundary there to find.
///
/// `t` in **K**, `p` in **kPa absolute**, `x` mole fractions.
///
/// # Errors
/// As [`ln_phi_mix`]: no physical root at this state.
pub(crate) fn single_phase_label(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
) -> Result<PhaseId, MixError> {
    let pars = mixture_params::<f64>(spec, t, p, x)?;
    let z_liq = z_mix_generic::<f64>(&pars, PhaseId::Liquid);
    let z_vap = z_mix_generic::<f64>(&pars, PhaseId::Vapor);
    let z = match (z_liq, z_vap) {
        (Ok(zl), Ok(zv)) if (zv - zl).abs() > 1e-10 * zv.abs() => {
            let mut scratch: Buf<f64> = smallvec::smallvec![0.0; x.len()];
            return min_gibbs_from_params(&pars, x, &mut scratch);
        }
        (Ok(z), _) | (_, Ok(z)) => z,
        (Err(e), Err(_)) => return Err(e),
    };
    let critical_v_over_b = if spec.eos.is_three_parameter() {
        THREE_PARAMETER_CRITICAL_V_OVER_B
    } else {
        let fc = crate::eos::family_constants(spec.eos);
        (1.0 + fc.om_b * (1.0 - fc.k1)) / (3.0 * fc.om_b)
    };
    Ok(if z / pars.big_b < critical_v_over_b {
        PhaseId::Liquid
    } else {
        PhaseId::Vapor
    })
}

/// [`ln_phi_mix_min_gibbs_into`] that also reports **which** cubic root won
/// (`PhaseId::Liquid` or `PhaseId::Vapor`). Same arguments, units and errors.
///
/// The phase-envelope corrector needs this: its analytic Jacobian
/// differentiates exactly the ln φ̂ the residual used, so it must evaluate
/// the T, P and composition derivatives on the same root.
pub(crate) fn ln_phi_mix_min_gibbs_root_into(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    out: &mut [f64],
) -> Result<PhaseId, MixError> {
    let n = x.len();
    if out.len() != n {
        return Err(MixError::Dimension(format!(
            "out.len()={} but composition.len()={n}",
            out.len()
        )));
    }
    // Composition-dependent state: built once, shared by both root branches.
    let pars = mixture_params::<f64>(spec, t, p, x)?;
    min_gibbs_from_params(&pars, x, out)
}

/// Exact composition Jacobian ∂ln φ̂ᵢ/∂nⱼ (per **mole number**, evaluated
/// at total moles n = 1, i.e. at the given mole-fraction point).
///
/// Route (§L): classical mixing + 2-parameter EOS uses the hand-derived
/// analytic closed form; every other rule/EOS evaluates the SAME generic
/// value path with dual numbers (`num-dual`) — exact to machine precision,
/// never finite differences.
///
/// Returns `jac[i][j] = ∂ln φ̂ᵢ/∂nⱼ`. The matrix is symmetric in exact
/// arithmetic (a Gibbs-Duhem consequence — used as a test invariant).
pub fn d_ln_phi_d_n(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<Vec<Vec<f64>>, MixError> {
    let analytic = matches!(spec.rule, MixingRule::Classical | MixingRule::IVDW)
        && !spec.eos.is_three_parameter();
    if analytic {
        return d_ln_phi_d_n_classical(spec, t, p, x, phase);
    }
    // Fixed-width multi-direction duals (OPTIMIZATION_PLAN_PART2 §6): each
    // pass through the mixture algebra carries W derivative directions, so
    // the Jacobian costs ⌈n/W⌉ passes instead of n. Widths by measurement
    // (`dual_jacobian` benches, Part 2 §6): W = 4 is fastest at n ≤ 4 and
    // W = 8 at every n measured above that (5, 6, 8, 20, 50). Wider is
    // slower — W = 16 costs 1.6× and W = 32 3.1× W = 8 at n = 20 — so
    // large mixtures take more 8-wide blocks, never a wider dual.
    if x.len() <= 4 {
        d_ln_phi_d_n_dual::<4>(spec, t, p, x, phase)
    } else {
        d_ln_phi_d_n_dual::<8>(spec, t, p, x, phase)
    }
}

/// The dual-number route of [`d_ln_phi_d_n`]: columns in blocks of `W`.
///
/// `DualSVec64<W>` is a value plus a fixed-size array of `W` derivative
/// parts. It is `Copy` and lives on the stack, so it satisfies the same
/// `D: DualNum<f64> + Copy` bound as `Dual64`, and the generic mixture path
/// runs unchanged — there is no second mixing implementation to keep in
/// sync. A constant (T, P, every kᵢⱼ) carries *no* derivative array at all
/// (num-dual stores it as `None`), so only composition-dependent arithmetic
/// pays for the `W` lanes.
///
/// Seeding: for mole numbers nₖ with total S = Σn, the mole fractions are
/// yₖ = nₖ/S and ∂yₖ/∂nⱼ = (δₖⱼ·S − nₖ)/S². Lane `l` of block `b` carries
/// column j = b·W + l. lnφ̂ is intensive, so its derivative with respect to
/// nⱼ at the given point is read straight off the lane.
fn d_ln_phi_d_n_dual<const W: usize>(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<Vec<Vec<f64>>, MixError> {
    use nalgebra::{Const, SVector, U1};
    use num_dual::{Derivative, DualSVec64};

    let n = x.len();
    let mut jac = vec![vec![0.0; n]; n];
    // T and P are constants here: only ∂/∂nⱼ is tracked.
    let td = DualSVec64::<W>::from(t);
    let pd = DualSVec64::<W>::from(p);
    // `x` is treated as mole numbers and normalized, exactly as the
    // single-direction path did — usually S = 1, but nothing assumes it.
    let total: f64 = x.iter().sum();
    let total2 = total * total;
    let mut xd: Buf<DualSVec64<W>> = Buf::with_capacity(n);

    for first in (0..n).step_by(W) {
        // The last block may be partial; its unused lanes stay zero.
        let cols = (n - first).min(W);
        xd.clear();
        for k in 0..n {
            let mut eps = SVector::<f64, W>::zeros();
            let off_diagonal = -x[k] / total2;
            for lane in 0..cols {
                eps[lane] = off_diagonal;
            }
            if (first..first + cols).contains(&k) {
                eps[k - first] = (total - x[k]) / total2;
            }
            xd.push(DualSVec64::<W>::new(x[k] / total, Derivative::some(eps)));
        }
        let lnphi = ln_phi_all_generic(spec, td, pd, &xd, phase)?;
        for i in 0..n {
            let grad = lnphi[i].eps.unwrap_generic(Const::<W>, U1);
            for lane in 0..cols {
                jac[i][first + lane] = grad[lane];
            }
        }
    }
    Ok(jac)
}

/// Apply `∂ln φ̂ᵢ/∂nⱼ` to a vector **without forming the matrix** — `O(N)`.
///
/// Computes `out = J·v`. Milestone 18 / petroleum plan §1.1: with classical
/// mixing and `kᵢⱼ = 0` the cross-parameter factorizes, `Aᵢⱼ = √Aᵢ·√Aⱼ`, and
/// the only place `a_ij` enters [`d_ln_phi_d_n_classical`] is a single term
/// `−2Ĩ·√Aᵢ√Aⱼ`. Every other `(i, j)` term is already a product of an
/// `i`-vector and a `j`-vector, so the whole Jacobian is a **sum of a handful
/// of rank-1 outer products**.
///
/// A rank-1 matrix `u⊗w` applied to `v` is `u·(w·v)` — one `O(N)` reduction
/// and one `O(N)` scale. So the matvec costs `O(N)` while forming the matrix
/// costs `O(N²)` in both time and memory. At N = 300 that is 300 numbers
/// instead of 90 000, which is what makes a Newton step on a
/// several-hundred-pseudocomponent mixture tractable at all.
///
/// # Arguments
/// * `t` — Temperature in **K**; `p` — pressure in **kPa absolute**.
/// * `x` — mole fractions (length N, summing to 1).
/// * `v` — the vector to apply, length N. **Dimensionless** (mole numbers).
/// * `out` — receives `J·v`, length N. **Dimensionless.**
///
/// # Errors
/// [`MixError::Dimension`] if any length disagrees. Falls back to forming the
/// matrix — same answer, `O(N²)` — for any case the collapse does not cover
/// (a non-empty `kij`, a GE mixing rule, or a 3-parameter EOS).
pub fn d_ln_phi_d_n_apply(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
    v: &[f64],
    out: &mut [f64],
) -> Result<(), MixError> {
    let n = x.len();
    if v.len() != n || out.len() != n {
        return Err(MixError::Dimension(format!(
            "d_ln_phi_d_n_apply: x={n}, v={}, out={}",
            v.len(),
            out.len()
        )));
    }
    let factorized = spec.kij.is_empty()
        && matches!(spec.rule, MixingRule::Classical | MixingRule::IVDW)
        && !spec.eos.is_three_parameter();
    if !factorized {
        // Correct, just not cheap: everything outside the collapse still has
        // to build the block. Doing it here rather than refusing keeps the
        // API total, so a caller can use it unconditionally.
        let jac = d_ln_phi_d_n(spec, t, p, x, phase)?;
        for i in 0..n {
            out[i] = (0..n).map(|j| jac[i][j] * v[j]).sum();
        }
        return Ok(());
    }

    let pars = mixture_params::<f64>(spec, t, p, x)?;
    let z = z_mix_generic(&pars, phase)?;
    let fc = crate::eos::family_constants(spec.eos);
    let (k1, k2) = (fc.k1, fc.k2);
    let (a, b) = (pars.big_a, pars.big_b);
    let (u, w) = (pars.u, pars.w);
    let pure = pure_params(spec.eos, spec.rule, t, p, spec.components);

    // Shared scalars — identical to `d_ln_phi_d_n_classical`.
    let q = z * z + u * z + w;
    let itilde = i_tilde(z, u, w);
    let disc = u * u - 4.0 * w;
    let scale = (u * u).max(4.0 * w.abs()).max(1e-300);
    let degenerate = disc.abs() <= 1e-12 * scale;
    let j0 = if degenerate {
        1.0 / (3.0 * (z + 0.5 * u).powi(3))
    } else {
        ((2.0 * z + u) / q - 2.0 * itilde) / disc
    };
    let j1 = 1.0 / (2.0 * q) - 0.5 * u * j0;
    let f_z = 3.0 * z * z + 2.0 * (u - b - 1.0) * z + (a + w - u - b * u);
    let f_a = z - b;
    let f_b = (k1 - 1.0) * z * z + (2.0 * k2 * b - k1 - 2.0 * k1 * b) * z
        - (a + 2.0 * k2 * b + k2 * b * b + 2.0 * k2 * b * b);

    // ---- The j-side reductions. Each is one O(N) pass; every one of them
    // is a `⟨y, v⟩` inner product that a rank-1 term needs. ----
    let (mut s_v, mut s_qv) = (0.0, 0.0); // Σvⱼ, Σ√Aⱼvⱼ
    let (mut s_da, mut s_db, mut s_du, mut s_dw) = (0.0, 0.0, 0.0, 0.0);
    // No `s_dq`: every use of `dq` (in d4, J₀' and J₁') is consumed inside
    // the j-loop, so it never becomes a rank-1 factor.
    let (mut s_dz, mut s_dit) = (0.0, 0.0);
    let (mut s_dj0, mut s_dj1) = (0.0, 0.0);
    let mut s_scalar = 0.0; // the purely j-dependent terms d1 + d4
    for j in 0..n {
        let vj = v[j];
        let da = pars.a_bar[j] - 2.0 * a;
        let db = pure.big_b[j] - b;
        let du = k1 * db;
        let dw = 2.0 * k2 * b * db;
        let dz = -(f_a * da + f_b * db) / f_z;
        let dq = (2.0 * z + u) * dz + z * du + dw;
        let ditilde = -dz / q - j1 * du - j0 * dw;
        let dj0 = if degenerate {
            -(z + 0.5 * u).powi(-4) * (dz + 0.5 * du)
        } else {
            let dd2 = 2.0 * u * du - 4.0 * dw;
            let num = (2.0 * z + u) / q - 2.0 * itilde;
            ((2.0 * dz + du) / q - (2.0 * z + u) * dq / (q * q) - 2.0 * ditilde) / disc
                - num * dd2 / (disc * disc)
        };
        let dj1 = -dq / (2.0 * q * q) - 0.5 * (du * j0 + u * dj0);

        s_v += vj;
        s_qv += pure.sqrt_a[j] * vj;
        s_da += da * vj;
        s_db += db * vj;
        s_du += du * vj;
        s_dw += dw * vj;
        s_dz += dz * vj;
        s_dit += ditilde * vj;
        s_dj0 += dj0 * vj;
        s_dj1 += dj1 * vj;
        // d1 (−(dz−db)/(Z−B)) and d4, both independent of i.
        s_scalar += vj * (-(dz - db) / (z - b) - (da * z / q + a * dz / q - a * z * dq / (q * q)));
    }

    // ---- The i-side: O(1) per component, no matrix anywhere. ----
    let zb2 = (z - b) * (z - b);
    for i in 0..n {
        let a_bar_i = pars.a_bar[i];
        let b_bar_i = pars.b_bar[i];
        let q_i = pure.sqrt_a[i];
        let bracket_i = j1 * (k1 * b_bar_i - u) + j0 * (2.0 * k2 * b * b_bar_i - 2.0 * w);
        // d2
        let mut acc = -b_bar_i * (s_dz - s_db) / zb2;
        // d3, with the rank-1 −2Ĩ·√Aᵢ·⟨√A, v⟩ term carrying the whole
        // composition coupling that used to cost a full row.
        acc += -2.0 * itilde * q_i * s_qv + itilde * a_bar_i * s_v + itilde * s_da
            - (a_bar_i - a) * s_dit;
        // d5
        acc += bracket_i * s_da
            + a * ((k1 * b_bar_i - u) * s_dj1 - j1 * s_du
                + (2.0 * k2 * b * b_bar_i - 2.0 * w) * s_dj0
                + j0 * (2.0 * k2 * b_bar_i * s_db - 2.0 * s_dw));
        out[i] = acc + s_scalar;
    }
    Ok(())
}

/// Hand-derived analytic ∂ln φ̂ᵢ/∂nⱼ for classical mixing (Classical/IVDW)
/// with a 2-parameter EOS (§L).
///
/// Chain rule through the mole-number derivatives of (A, B) and the
/// implicit derivative of Z through the cubic:
/// ```text
///   ∂A/∂nⱼ = Āⱼ − 2A          ∂B/∂nⱼ = Bⱼ − B
///   ∂Āᵢ/∂nⱼ = 2Aᵢⱼ − Āᵢ − (Āⱼ − 2A)·0   (Āᵢ is degree-1: = 2Aᵢⱼ − Āᵢ)
///   ∂Z/∂nⱼ = −(f_A·∂A/∂nⱼ + f_B·∂B/∂nⱼ)/f_Z
/// ```
/// and the derivative of the fugacity expression itself. Cross-validated
/// against the dual-number path and an FD oracle in the tests.
fn d_ln_phi_d_n_classical(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<Vec<Vec<f64>>, MixError> {
    let n = x.len();
    let pars = mixture_params::<f64>(spec, t, p, x)?;
    let z = z_mix_generic(&pars, phase)?;
    let fc = crate::eos::family_constants(spec.eos);
    let (k1, k2) = (fc.k1, fc.k2);
    let (a, b) = (pars.big_a, pars.big_b);
    let (u, w) = (pars.u, pars.w);
    let pure = pure_params(spec.eos, spec.rule, t, p, spec.components);
    let a_ij =
        |i: usize, j: usize| (1.0 - kij_at(spec.kij, i, j)) * pure.sqrt_a[i] * pure.sqrt_a[j];

    // Shared scalars.
    let q = z * z + u * z + w;
    let itilde = i_tilde(z, u, w);
    let disc = u * u - 4.0 * w;
    let scale = (u * u).max(4.0 * w.abs()).max(1e-300);
    let degenerate = disc.abs() <= 1e-12 * scale;
    let j0 = if degenerate {
        1.0 / (3.0 * (z + 0.5 * u).powi(3))
    } else {
        ((2.0 * z + u) / q - 2.0 * itilde) / disc
    };
    let j1 = 1.0 / (2.0 * q) - 0.5 * u * j0;

    // Cubic partials for the implicit ∂Z/∂nⱼ (U = k1·B, W = k2·B² folded in):
    //   f = Z³ + (U−B−1)Z² + (A+W−U−BU)Z − (AB+W+BW)
    let f_z = 3.0 * z * z + 2.0 * (u - b - 1.0) * z + (a + w - u - b * u);
    let f_a = z - b;
    // df/dB with U(B), W(B): dU/dB = k1, dW/dB = 2k2B.
    let f_b = (k1 - 1.0) * z * z + (2.0 * k2 * b - k1 - 2.0 * k1 * b) * z
        - (a + 2.0 * k2 * b + k2 * b * b + 2.0 * k2 * b * b);

    // ∂Ĩ/∂Z = −1/q; ∂Ĩ/∂U = −J₁; ∂Ĩ/∂W = −J₀ (definite-integral parameter
    // derivatives — differentiate under the integral sign).
    // ∂q/∂(Z,U,W) = (2Z+U, Z, 1).
    // J₀, J₁ derivatives are not needed: the fugacity expression groups
    // them with (Ūᵢ−U) and (W̄ᵢ−2W), which vanish identically for
    // classical mixing (Ūᵢ = k1·B̄ᵢ with B̄ᵢ = Bᵢ, and U = k1·B — they
    // do NOT vanish; see below). We therefore differentiate the full
    // expression term by term.
    let n_out = n;
    let mut jac = vec![vec![0.0; n_out]; n_out];
    for j in 0..n {
        let da = pars.a_bar[j] - 2.0 * a; // ∂A/∂nⱼ
        let db = pure.big_b[j] - b; // ∂B/∂nⱼ
        let du = k1 * db;
        let dw = 2.0 * k2 * b * db;
        let dz = -(f_a * da + f_b * db) / f_z;
        let dq = (2.0 * z + u) * dz + z * du + dw;
        let ditilde = -dz / q - j1 * du - j0 * dw;
        // dJ₀, dJ₁ via their closed forms.
        let dj0 = if degenerate {
            // J₀ = (Z+U/2)^(−3)/3 → dJ₀ = −(Z+U/2)^(−4)·(dz + du/2).
            -(z + 0.5 * u).powi(-4) * (dz + 0.5 * du)
        } else {
            // J₀ = [(2Z+U)/q − 2Ĩ]/D², D² = U²−4W, dD² = 2U·du − 4dw.
            let dd2 = 2.0 * u * du - 4.0 * dw;
            let num = (2.0 * z + u) / q - 2.0 * itilde;
            ((2.0 * dz + du) / q - (2.0 * z + u) * dq / (q * q) - 2.0 * ditilde) / disc
                - num * dd2 / (disc * disc)
        };
        let dj1 = -dq / (2.0 * q * q) - 0.5 * (du * j0 + u * dj0);

        for i in 0..n {
            let a_bar_i = pars.a_bar[i];
            let b_bar_i = pars.b_bar[i]; // = Bᵢ, constant in n
            let da_bar_i = 2.0 * a_ij(i, j) - a_bar_i; // ∂Āᵢ/∂nⱼ (degree-1)
            let du_bar_i = 0.0; // Ūᵢ = k1·Bᵢ constant
            let dw_bar_i = 2.0 * k2 * db * b_bar_i; // W̄ᵢ = 2k2·B·Bᵢ
            // Term-by-term derivative of
            //   lnφ̂ᵢ = −ln(Z−B) + B̄ᵢ/(Z−B) − (Āᵢ−A)Ĩ − A·Z/q
            //          + A[J₁(Ūᵢ−U) + J₀(W̄ᵢ−2W)]
            let d1 = -(dz - db) / (z - b);
            let d2 = -b_bar_i * (dz - db) / ((z - b) * (z - b));
            let d3 = -((da_bar_i - da) * itilde + (a_bar_i - a) * ditilde);
            let d4 = -(da * z / q + a * dz / q - a * z * dq / (q * q));
            let bracket = j1 * (k1 * b_bar_i - u) + j0 * (2.0 * k2 * b * b_bar_i - 2.0 * w);
            let dbracket = dj1 * (k1 * b_bar_i - u)
                + j1 * (du_bar_i - du)
                + dj0 * (2.0 * k2 * b * b_bar_i - 2.0 * w)
                + j0 * (dw_bar_i - 2.0 * dw);
            let d5 = da * bracket + a * dbracket;
            jac[i][j] = d1 + d2 + d3 + d4 + d5;
        }
    }
    Ok(jac)
}

// ===========================================================================
// Temperature / pressure derivatives of the partial fugacity coefficients
// (§L, M12.3). Both use the T/P-generic value path (`ln_phi_all_generic`)
// evaluated once with a first-order dual seeded on T (or P) and real
// composition — exact to machine precision, ≈2× a scalar lnφ̂ call, and
// uniform across every EOS × mixing-rule combination (26) Michelsen & Mollerup;
// (27) Rehner & Bauer for the dual-number AD.
//
// This is the "dual everywhere" branch of the §L strategy. The hand-analytic
// fast path for classical + 2-parameter EOS (differentiating the closed-form
// lnφ̂ᵢ through dA/dT and the implicit dZ/dT) is a deferred optimization —
// DERIVATIVE_RELEASE_PLAN.md §7 — because the dual route is already exact and
// cheap next to a flash, and it avoids the near-critical `∂f/∂Z → 0` pivot
// guard the analytic branch would need. The invariant tests (Gibbs–Helmholtz
// and the volumetric identity) pin correctness independently of the route.
// ===========================================================================

/// ∂ln φ̂ᵢ/∂T at constant P and composition, for every component.
///
/// # Arguments
/// * `t` — Temperature in **K**; `p` — pressure in **kPa absolute**.
/// * `x` — Phase mole fractions (length N, sum to 1), held fixed.
/// * `phase` — Which Z root the phase uses.
///
/// # Returns
/// One ∂ln φ̂ᵢ/∂T per component, in **1/K**.
pub fn d_ln_phi_d_t(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<Vec<f64>, MixError> {
    use num_dual::Dual64;
    // Seed T with a unit dual part; P and composition are real constants.
    let td = Dual64::new(t, 1.0);
    let pd = Dual64::from(p);
    WS_DUAL.with(|ws| {
        let mut ws = ws.borrow_mut();
        ws.ln_phi_at(spec, td, pd, x, phase)?;
        Ok(ws.out.iter().map(|v| v.eps).collect())
    })
}

/// ln φ̂ᵢ, ∂ln φ̂ᵢ/∂T, and the first two temperature derivatives of
/// `g = Σᵢ xᵢ·ln φ̂ᵢ = G^R/(RT)`, all from **one** second-order dual pass.
///
/// A second-order dual number (`num_dual::Dual2_64`) carries a value, a first
/// derivative and a second derivative through every arithmetic operation. So
/// one evaluation of the fugacity core with T seeded gives, per component,
/// `ln φ̂ᵢ` (the value) and `∂ln φ̂ᵢ/∂T` (the first derivative), and summed
/// over composition `g′` and `g″`. Those two sums are the residual enthalpy
/// and heat capacity:
///
/// ```text
/// H^R  = −R·T²·g′
/// Cp^R = −R·(2·T·g′ + T²·g″)
/// ```
///
/// Separate calls to [`ln_phi_mix`], [`d_ln_phi_d_t`] and [`residual_cp`]
/// return the same numbers from three passes
/// (`OPTIMIZATION_PLAN_PART2.md` §10).
///
/// # Arguments
/// * `t` — Temperature in **K**; `p` — pressure in **kPa absolute**.
/// * `x` — Phase mole fractions (length N, sum to 1), held fixed.
/// * `phase` — Which Z root the phase uses.
/// * `ln_phi` — receives ln φ̂ᵢ, **dimensionless** (length N).
/// * `d_ln_phi_d_t` — receives ∂ln φ̂ᵢ/∂T in **1/K** (length N).
///
/// # Returns
/// `(g′, g″)` in **1/K** and **1/K²**.
///
/// # Errors
/// [`MixError::Dimension`] if an output slice is not length N; otherwise as
/// [`ln_phi_mix`].
pub fn ln_phi_t2_into(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
    ln_phi: &mut [f64],
    d_ln_phi_d_t: &mut [f64],
) -> Result<(f64, f64), MixError> {
    use num_dual::Dual2_64;
    let n = x.len();
    if ln_phi.len() != n || d_ln_phi_d_t.len() != n {
        return Err(MixError::Dimension(format!(
            "x.len()={n}, ln_phi.len()={}, d_ln_phi_d_t.len()={}",
            ln_phi.len(),
            d_ln_phi_d_t.len()
        )));
    }
    // `.derivative()` seeds T: first-derivative part 1, second 0. P and the
    // composition are plain constants (`from` gives zero derivative parts).
    let td = Dual2_64::from(t).derivative();
    let pd = Dual2_64::from(p);
    WS_DUAL2.with(|ws| {
        let mut ws = ws.borrow_mut();
        ws.ln_phi_at(spec, td, pd, x, phase)?;
        let lnphi = &ws.out;
        let (mut g1, mut g2) = (0.0, 0.0);
        for i in 0..n {
            // `.re` is the value, `.v1` the first and `.v2` the second derivative.
            ln_phi[i] = lnphi[i].re;
            d_ln_phi_d_t[i] = lnphi[i].v1;
            g1 += x[i] * lnphi[i].v1;
            g2 += x[i] * lnphi[i].v2;
        }
        Ok((g1, g2))
    })
}

/// ln φ of a **pure** component along a path `P(T)`, with its first two total
/// temperature derivatives.
///
/// `t` (**K**) and `p` (**kPa absolute**) are second-order duals: seed `t`
/// with `.derivative()` and let `p` carry `dP/dT` and `d²P/dT²` — for the
/// saturated vapor, `p = Psat(t)`. The result then holds ln φ (value),
/// `d ln φ/dT` in **1/K** and `d²ln φ/dT²` in **1/K²** *along the path*, the
/// pressure term of the chain rule included.
pub(crate) fn ln_phi_pure_t2(
    eos: CubicEos,
    comp: &Component,
    t: num_dual::Dual2_64,
    p: num_dual::Dual2_64,
    phase: PhaseId,
) -> Result<num_dual::Dual2_64, MixError> {
    // A pure component is a one-component mixture under the classical rule.
    let spec = MixtureSpec {
        eos,
        rule: MixingRule::Classical,
        components: std::slice::from_ref(comp),
        kij: &[],
        ge: None,
    };
    WS_DUAL2.with(|ws| {
        let mut ws = ws.borrow_mut();
        ws.ln_phi_at(&spec, t, p, &[1.0], phase)?;
        Ok(ws.out[0])
    })
}

/// ∂ln φ̂ᵢ/∂P at constant T and composition, for every component.
///
/// # Arguments
/// * `t` — Temperature in **K**; `p` — pressure in **kPa absolute**.
/// * `x` — Phase mole fractions (length N, sum to 1), held fixed.
/// * `phase` — Which Z root the phase uses.
///
/// # Returns
/// One ∂ln φ̂ᵢ/∂P per component, in **1/kPa**.
///
/// The composition-summed value obeys the exact volumetric identity
/// `Σᵢ xᵢ·∂ln φ̂ᵢ/∂P = (Z − 1)/P`, which the tests use as an independent check.
pub fn d_ln_phi_d_p(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<Vec<f64>, MixError> {
    use num_dual::Dual64;
    // Seed P with a unit dual part; T and composition are real constants.
    let td = Dual64::from(t);
    let pd = Dual64::new(p, 1.0);
    WS_DUAL.with(|ws| {
        let mut ws = ws.borrow_mut();
        ws.ln_phi_at(spec, td, pd, x, phase)?;
        Ok(ws.out.iter().map(|v| v.eps).collect())
    })
}

/// ∂ln φ̂ᵢ/∂T and ∂ln φ̂ᵢ/∂P together, in **one** generic evaluation.
///
/// Same values as [`d_ln_phi_d_t`] and [`d_ln_phi_d_p`], but T and P are
/// seeded as the two lanes of one `DualSVec64<2>` (a value plus a 2-element
/// derivative array), so the mixture path — pure parameters, the mixing
/// rule's n² sum, the cubic root — runs once instead of twice. Composition
/// is a constant and carries no derivative lanes.
///
/// # Arguments
/// * `t` — Temperature in **K**; `p` — pressure in **kPa absolute**.
/// * `x` — Phase mole fractions (length N), held fixed.
/// * `phase` — Which Z root the phase uses.
///
/// # Returns
/// `(∂ln φ̂/∂T in 1/K, ∂ln φ̂/∂P in 1/kPa)`, one entry per component.
pub(crate) fn d_ln_phi_d_tp(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<(Vec<f64>, Vec<f64>), MixError> {
    use nalgebra::{Const, SVector, U1};
    use num_dual::{Derivative, DualSVec64};
    // Lane 0 carries d/dT, lane 1 carries d/dP.
    let td = DualSVec64::<2>::new(t, Derivative::some(SVector::from([1.0, 0.0])));
    let pd = DualSVec64::<2>::new(p, Derivative::some(SVector::from([0.0, 1.0])));
    let xd: Buf<DualSVec64<2>> = x.iter().map(|&xi| DualSVec64::<2>::from(xi)).collect();
    let lnphi = ln_phi_all_generic(spec, td, pd, &xd, phase)?;
    let mut dt = Vec::with_capacity(x.len());
    let mut dp = Vec::with_capacity(x.len());
    for v in &lnphi {
        let grad = v.eps.unwrap_generic(Const::<2>, U1);
        dt.push(grad[0]);
        dp.push(grad[1]);
    }
    Ok((dt, dp))
}

/// Residual (departure) isobaric heat capacity `Cp^R` of one phase, in
/// **kJ/(kmol·K)** (M12.4).
///
/// `Cp^R = ∂H^R/∂T` needs a *second* temperature derivative of the residual
/// Gibbs energy. Writing `g(T) = G^R/(RT) = Σᵢ xᵢ·ln φ̂ᵢ` (composition fixed),
/// `H^R = −R·T²·g'(T)` and hence
/// `Cp^R = dH^R/dT = −R·(2·T·g'(T) + T²·g''(T))`.
///
/// One second-order dual evaluation of the T-generic fugacity core
/// ([`ln_phi_all_generic`] with `num_dual::Dual2_64`) yields `g`, `g'` and
/// `g''` together — exact, no finite differences (27) Rehner & Bauer.
///
/// * `t` in **K**, `p` in **kPa absolute**, `x` mole fractions (fixed).
pub fn residual_cp(
    spec: &MixtureSpec,
    t: f64,
    p: f64,
    x: &[f64],
    phase: PhaseId,
) -> Result<f64, MixError> {
    use num_dual::Dual2_64;
    const R: f64 = 8.31451; // kJ/(kmol·K)
    let n = x.len();
    // g(T), g'(T), g''(T) in one sweep; T carries the second-order seed while
    // P and composition are real constants.
    let (_, g1, g2) = num_dual::try_second_derivative(
        |td: Dual2_64| -> Result<Dual2_64, MixError> {
            let pd = Dual2_64::from(p);
            let xd: Buf<Dual2_64> = x.iter().map(|&xi| Dual2_64::from(xi)).collect();
            let lnphi = ln_phi_all_generic(spec, td, pd, &xd, phase)?;
            let mut g = Dual2_64::from(0.0);
            for i in 0..n {
                g += xd[i] * lnphi[i];
            }
            Ok(g)
        },
        t,
    )?;
    Ok(-R * (2.0 * t * g1 + t * t * g2))
}

// ===========================================================================
// Chao-Seader multicomponent liquid fugacity (Ref (4), TERMOII.PAS:386-405).
// ===========================================================================

/// Chao-Seader liquid-phase ln νᵢ for every component in a mixture.
///
/// The Chao-Seader pure-liquid correlation is composition-independent —
/// each component is evaluated at its own (Tr, Pr) — so the multicomponent
/// version is simply the per-component vector (the activity-coefficient
/// part of the Chao-Seader framework is handled separately by the
/// Scatchard-Hildebrand model). `species[i]` selects the coefficient set
/// per component (hydrogen and methane have special sets).
///
/// `t` in **K**, `p` in **kPa absolute**. Returns ln νᵢ, dimensionless.
pub fn chao_seader_ln_phi_mix(
    components: &[Component],
    species: &[ChaoSeaderSpecies],
    t: f64,
    p: f64,
) -> Result<Vec<f64>, MixError> {
    if components.len() != species.len() {
        return Err(MixError::Dimension(format!(
            "components.len()={} but species.len()={}",
            components.len(),
            species.len()
        )));
    }
    Ok(components
        .iter()
        .zip(species)
        .map(|(c, &s)| chao_seader_ln_phi(t, p, c, s))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------
    // Test fixtures — methane / n-pentane (PR-friendly hydrocarbons) and
    // a methanol / water pair for the GE-coupled rules.
    // -----------------------------------------------------------------

    fn methane() -> Component {
        Component {
            name: "methane".into(),
            tc: 190.564,
            pc: 4599.0,
            omega: 0.0115,
            ..Component::default()
        }
    }

    fn n_pentane() -> Component {
        Component {
            name: "n-pentane".into(),
            tc: 469.7,
            pc: 3370.0,
            omega: 0.252,
            ..Component::default()
        }
    }

    fn methanol() -> Component {
        Component {
            name: "methanol".into(),
            tc: 512.6,
            pc: 8097.0,
            omega: 0.564,
            liquid_volume: 40.7,
            ..Component::default()
        }
    }

    fn water() -> Component {
        Component {
            name: "water".into(),
            tc: 647.1,
            pc: 22064.0,
            omega: 0.344,
            liquid_volume: 18.07,
            ..Component::default()
        }
    }

    fn kij2(k: f64) -> Vec<Vec<f64>> {
        vec![vec![0.0, k], vec![k, 0.0]]
    }

    /// Classical PR binary spec used across several tests.
    struct Fixture {
        comps: Vec<Component>,
        kij: Vec<Vec<f64>>,
    }
    impl Fixture {
        fn pr_classical() -> Self {
            Self {
                comps: vec![methane(), n_pentane()],
                kij: kij2(0.023),
            }
        }
        fn spec(&self, rule: MixingRule) -> MixtureSpec<'_> {
            MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &self.comps,
                kij: &self.kij,
                ge: None,
            }
        }
    }

    /// van Laar GE coupling for methanol/water (A12/A21 in the thesis
    /// Table 4.6 neighborhood — the values only need to be plausible; the
    /// tests here check internal consistency, not data fits).
    fn van_laar_aij() -> Vec<Vec<f64>> {
        vec![vec![0.0, 0.847], vec![0.522, 0.0]]
    }

    const GE_RULES: [MixingRule; 5] = [
        MixingRule::WongSandler,
        MixingRule::HuronVidalOriginal,
        MixingRule::HuronVidalSimplified,
        MixingRule::MHV1,
        MixingRule::MHV2,
    ];

    // -----------------------------------------------------------------
    // Legacy constants.
    // -----------------------------------------------------------------

    /// A `TpCache` must reproduce the uncached path exactly — it only hoists
    /// composition-independent work, it does not change any arithmetic.
    #[test]
    fn tp_cache_matches_uncached_path() {
        let comps = [
            Component {
                name: "n-butane".into(),
                tc: 425.12,
                pc: 3796.0,
                omega: 0.200,
                ..Component::default()
            },
            Component {
                name: "n-heptane".into(),
                tc: 540.2,
                pc: 2740.0,
                omega: 0.350,
                ..Component::default()
            },
        ];
        let kij = vec![vec![0.0, 0.02], vec![0.02, 0.0]];
        let spec = MixtureSpec {
            eos: CubicEos::RKS1972,
            rule: MixingRule::Classical,
            components: &comps,
            kij: &kij,
            ge: None,
        };
        let (t, p) = (400.0, 1500.0);
        let cache = TpCache::new(&spec, t, p).unwrap();
        assert!(cache.matches(&spec, t, p));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.temperature(), t);
        assert_eq!(cache.pressure(), p);

        for x in [[0.5, 0.5], [0.85, 0.15], [0.2, 0.8]] {
            for phase in [PhaseId::Liquid, PhaseId::Vapor] {
                let want = ln_phi_mix(&spec, t, p, &x, phase).unwrap();
                let mut got = vec![0.0; 2];
                ln_phi_mix_cached_into(&spec, &cache, &x, phase, &mut got).unwrap();
                for i in 0..2 {
                    assert_eq!(got[i], want[i], "x={x:?} {phase:?} comp {i}");
                }
            }
            // The min-Gibbs selection must agree too.
            let want = {
                let mut v = vec![0.0; 2];
                ln_phi_mix_min_gibbs_into(&spec, t, p, &x, &mut v).unwrap();
                v
            };
            let mut got = vec![0.0; 2];
            ln_phi_mix_min_gibbs_cached_into(&spec, &cache, &x, &mut got).unwrap();
            assert_eq!(got, want, "min-Gibbs at x={x:?}");
        }
    }

    /// A cache built for a different EOS must be rejected, not silently used.
    #[test]
    fn tp_cache_rejects_mismatched_spec() {
        let comps = [Component {
            name: "n-butane".into(),
            tc: 425.12,
            pc: 3796.0,
            omega: 0.200,
            ..Component::default()
        }];
        let rks = MixtureSpec {
            eos: CubicEos::RKS1972,
            rule: MixingRule::Classical,
            components: &comps,
            kij: &[],
            ge: None,
        };
        let pr = MixtureSpec {
            eos: CubicEos::PR1976,
            ..rks
        };
        let cache = TpCache::new(&rks, 400.0, 1500.0).unwrap();
        assert!(!cache.matches(&pr, 400.0, 1500.0));
        let mut out = vec![0.0; 1];
        assert!(matches!(
            ln_phi_mix_cached_into(&pr, &cache, &[1.0], PhaseId::Liquid, &mut out),
            Err(MixError::Dimension(_))
        ));
    }

    #[test]
    fn hv_c_star_matches_exact_and_vb6_table() {
        // We compute c* = −Ĩ(z=1; k1, k2) exactly from the family
        // constants. The exact PR value is ln(√2−1)/√2 = −0.6232252401…;
        // RKS is −ln 2; VdW is −1.
        let s2 = std::f64::consts::SQRT_2;
        let pr_exact = (s2 - 1.0).ln() / s2;
        assert!((hv_c_constant(CubicEos::PR1976) - pr_exact).abs() < 1e-13);
        assert!((hv_c_constant(CubicEos::RKS1972) - (-std::f64::consts::LN_2)).abs() < 1e-12);
        assert!((hv_c_constant(CubicEos::VdW1870) - (-1.0)).abs() < 1e-12);
        // VB6 C_cal (clsQbicsMulticomp.cls:1638-1659) hard-codes
        // −0.62322540138 for PR — a rounded constant that agrees with the
        // exact value only to ~1e-6. We match VB6 to that precision (the
        // resulting Gᴱ/c* difference is far below the 1–5% validation gate).
        assert!((hv_c_constant(CubicEos::PR1976) - (-0.62322540138)).abs() < 1e-6);
    }

    // -----------------------------------------------------------------
    // Pure-component limit: every rule must collapse to ln_phi_pure.
    // -----------------------------------------------------------------

    #[test]
    fn pure_limit_matches_ln_phi_pure_classical_and_3param() {
        // x = [1] mixture of one component: mixture ln φ̂ must equal the
        // pure-component ln φ for every EOS (incl. 3-parameter) with
        // classical mixing.
        let comps = [n_pentane()];
        for eos in [
            CubicEos::PR1976,
            CubicEos::RKS1972,
            CubicEos::VdW1870,
            CubicEos::SchmidtWenzel,
            CubicEos::PatelTeja,
            CubicEos::PatelTejaUSB,
        ] {
            let spec = MixtureSpec {
                eos,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &[],
                ge: None,
            };
            let got = ln_phi_mix(&spec, 400.0, 1500.0, &[1.0], PhaseId::Vapor).unwrap()[0];
            let want =
                crate::eos::ln_phi_pure(eos, 400.0, 1500.0, &comps[0], PhaseId::Vapor).unwrap();
            assert!(
                (got - want).abs() < 1e-10,
                "{eos:?}: mixture pure-limit {got} vs pure {want}"
            );
        }
    }

    #[test]
    fn pure_limit_matches_ln_phi_pure_ge_rules() {
        // Same collapse for the GE rules: with one component every GE model
        // has ln γ = 0 and Gᴱ = 0, so WS/HV/MHV all reduce to the pure EOS.
        let comps = [methanol()];
        let aij = vec![vec![0.0]];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &[40.7],
            delta: &[],
        };
        for rule in GE_RULES {
            let spec = MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &[],
                ge: Some(ge),
            };
            let got = ln_phi_mix(&spec, 450.0, 500.0, &[1.0], PhaseId::Vapor).unwrap()[0];
            let want =
                crate::eos::ln_phi_pure(CubicEos::PR1976, 450.0, 500.0, &comps[0], PhaseId::Vapor)
                    .unwrap();
            assert!(
                (got - want).abs() < 1e-9,
                "{rule:?}: pure-limit {got} vs pure {want}"
            );
        }
    }

    // -----------------------------------------------------------------
    // Textbook PR oracle — the general (A,B,U,W) formula must reproduce
    // the classic PR mixture fugacity expression.
    // -----------------------------------------------------------------

    #[test]
    fn classical_pr_matches_textbook_form() {
        let fx = Fixture::pr_classical();
        let spec = fx.spec(MixingRule::IVDW);
        let x = [0.35, 0.65];
        let (t, p) = (350.0, 2000.0);
        let got = ln_phi_mix(&spec, t, p, &x, PhaseId::Vapor).unwrap();

        // Independent textbook implementation (Smith-Van Ness-Abbott /
        // Peng-Robinson 1976 paper form).
        let pure = pure_params(CubicEos::PR1976, MixingRule::Classical, t, p, &fx.comps);
        let a_ij =
            |i: usize, j: usize| (1.0 - fx.kij[i][j]) * (pure.big_a[i] * pure.big_a[j]).sqrt();
        let mut a = 0.0;
        let mut b = 0.0;
        for i in 0..2 {
            b += x[i] * pure.big_b[i];
            for j in 0..2 {
                a += x[i] * x[j] * a_ij(i, j);
            }
        }
        let z = z_mix(&spec, t, p, &x, PhaseId::Vapor).unwrap();
        let s2 = std::f64::consts::SQRT_2;
        for i in 0..2 {
            let a_bar = 2.0 * (x[0] * a_ij(i, 0) + x[1] * a_ij(i, 1));
            let want = (pure.big_b[i] / b) * (z - 1.0)
                - (z - b).ln()
                - a / (2.0 * s2 * b)
                    * (a_bar / a - pure.big_b[i] / b)
                    * ((z + (1.0 + s2) * b) / (z + (1.0 - s2) * b)).ln();
            assert!(
                (got[i] - want).abs() < 1e-10,
                "component {i}: general {} vs textbook {}",
                got[i],
                want
            );
        }
    }

    // -----------------------------------------------------------------
    // Ideal-gas limit: ln φ̂ᵢ → 0 as P → 0 for every rule.
    // -----------------------------------------------------------------

    #[test]
    fn ideal_gas_limit_all_rules() {
        let fx = Fixture::pr_classical();
        let x = [0.4, 0.6];
        for rule in [MixingRule::Classical, MixingRule::IVDW, MixingRule::IIVDW] {
            let spec = fx.spec(rule);
            let lnphi = ln_phi_mix(&spec, 400.0, 1e-4, &x, PhaseId::Vapor).unwrap();
            for (i, v) in lnphi.iter().enumerate() {
                assert!(v.abs() < 1e-6, "{rule:?} comp {i}: lnphi={v} at P→0");
            }
        }
        // GE rules with methanol/water + van Laar.
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        for rule in GE_RULES {
            let spec = MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &[],
                ge: Some(ge),
            };
            let lnphi = ln_phi_mix(&spec, 450.0, 1e-4, &x, PhaseId::Vapor).unwrap();
            for (i, v) in lnphi.iter().enumerate() {
                assert!(v.abs() < 1e-4, "{rule:?} comp {i}: lnphi={v} at P→0");
            }
        }
    }

    // -----------------------------------------------------------------
    // Derivative core (§L): analytic vs dual vs FD oracle.
    // -----------------------------------------------------------------

    /// FD oracle: central difference on mole numbers of the intensive
    /// ln φ̂ᵢ (renormalizing inside). Test-only — production code never
    /// finite-differences (CLAUDE.md Algorithm Choices).
    fn jac_fd(spec: &MixtureSpec, t: f64, p: f64, x: &[f64], phase: PhaseId) -> Vec<Vec<f64>> {
        let n = x.len();
        let h = 1e-6;
        let eval = |moles: &[f64]| -> Vec<f64> {
            let tot: f64 = moles.iter().sum();
            let xn: Vec<f64> = moles.iter().map(|m| m / tot).collect();
            ln_phi_mix(spec, t, p, &xn, phase).unwrap()
        };
        let mut jac = vec![vec![0.0; n]; n];
        for j in 0..n {
            let mut plus = x.to_vec();
            plus[j] += h;
            let mut minus = x.to_vec();
            minus[j] -= h;
            let fp = eval(&plus);
            let fm = eval(&minus);
            for i in 0..n {
                jac[i][j] = (fp[i] - fm[i]) / (2.0 * h);
            }
        }
        jac
    }

    fn assert_jac_close(got: &[Vec<f64>], want: &[Vec<f64>], tol: f64, label: &str) {
        for i in 0..got.len() {
            for j in 0..got.len() {
                let (g, w) = (got[i][j], want[i][j]);
                let denom = w.abs().max(1.0);
                assert!(
                    ((g - w) / denom).abs() < tol,
                    "{label} [{i}][{j}]: got {g}, want {w}"
                );
            }
        }
    }

    #[test]
    fn classical_analytic_jacobian_matches_fd_and_is_symmetric() {
        let fx = Fixture::pr_classical();
        let spec = fx.spec(MixingRule::IVDW);
        let x = [0.35, 0.65];
        let (t, p) = (350.0, 2000.0);
        for phase in [PhaseId::Vapor, PhaseId::Liquid] {
            let analytic = d_ln_phi_d_n(&spec, t, p, &x, phase).unwrap();
            let fd = jac_fd(&spec, t, p, &x, phase);
            assert_jac_close(&analytic, &fd, 1e-5, &format!("analytic-vs-fd {phase:?}"));
            // Symmetry (Gibbs-Duhem): ∂lnφ̂ᵢ/∂nⱼ = ∂lnφ̂ⱼ/∂nᵢ.
            assert!(
                (analytic[0][1] - analytic[1][0]).abs() < 1e-9 * analytic[0][1].abs().max(1.0),
                "symmetry {phase:?}: {} vs {}",
                analytic[0][1],
                analytic[1][0]
            );
        }
    }

    /// ∂ln φ̂ᵢ/∂nⱼ must be symmetric, because both sides are the same second
    /// derivative of G. A finite-difference check of the Jacobian cannot see a
    /// wrong ln φ̂ (it differentiates the same wrong function); this can. An
    /// IIVDW matrix with k₁₂ ≠ k₂₁ failed it until 0.21.0.
    #[test]
    fn iivdw_with_asymmetric_kij_is_thermodynamically_consistent() {
        let fx = Fixture::pr_classical();
        let kij = vec![vec![0.0, 0.12], vec![0.05, 0.0]];
        let spec = MixtureSpec {
            kij: &kij,
            ..fx.spec(MixingRule::IIVDW)
        };
        for phase in [PhaseId::Vapor, PhaseId::Liquid] {
            let x = [0.35, 0.65];
            let g = d_ln_phi_d_n(&spec, 350.0, 2000.0, &x, phase).unwrap();
            assert!(
                (g[0][1] - g[1][0]).abs() < 1e-9 * g[0][1].abs().max(1.0),
                "{phase:?}: {} vs {}",
                g[0][1],
                g[1][0]
            );
            // Gibbs-Duhem: Σᵢ xᵢ·∂ln φ̂ᵢ/∂nⱼ = 0 for every j.
            for j in 0..2 {
                let sum = x[0] * g[0][j] + x[1] * g[1][j];
                assert!(sum.abs() < 1e-9, "{phase:?} j={j}: {sum:e}");
            }
        }
    }

    #[test]
    fn dual_jacobian_matches_fd_for_exotic_rules() {
        // IIVDW (composition-dependent kij) exercises the dual path with a
        // non-trivial Āᵢ; the GE rules exercise it through ln γ / Gᴱ.
        let fx = Fixture::pr_classical();
        let x = [0.35, 0.65];
        let (t, p) = (350.0, 2000.0);
        {
            let spec = fx.spec(MixingRule::IIVDW);
            let dual = d_ln_phi_d_n(&spec, t, p, &x, PhaseId::Vapor).unwrap();
            let fd = jac_fd(&spec, t, p, &x, PhaseId::Vapor);
            assert_jac_close(&dual, &fd, 1e-5, "IIVDW dual-vs-fd");
        }
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        for rule in GE_RULES {
            let spec = MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &kij2(0.05),
                ge: Some(ge),
            };
            let dual = d_ln_phi_d_n(&spec, 400.0, 300.0, &x, PhaseId::Vapor).unwrap();
            let fd = jac_fd(&spec, 400.0, 300.0, &x, PhaseId::Vapor);
            assert_jac_close(&dual, &fd, 1e-4, &format!("{rule:?} dual-vs-fd"));
        }
    }

    #[test]
    fn dual_jacobian_matches_fd_for_3param_eos() {
        // Schmidt-Wenzel and Patel-Teja mixture fugacity derivatives via
        // the dual path (independent Ū, W̄ — the hardest case).
        let comps = vec![methane(), n_pentane()];
        let kij = kij2(0.023);
        let x = [0.35, 0.65];
        for eos in [
            CubicEos::SchmidtWenzel,
            CubicEos::PatelTeja,
            CubicEos::PatelTejaUSB,
        ] {
            let spec = MixtureSpec {
                eos,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &kij,
                ge: None,
            };
            let dual = d_ln_phi_d_n(&spec, 350.0, 2000.0, &x, PhaseId::Vapor).unwrap();
            let fd = jac_fd(&spec, 350.0, 2000.0, &x, PhaseId::Vapor);
            assert_jac_close(&dual, &fd, 1e-4, &format!("{eos:?} dual-vs-fd"));
        }
    }

    // -----------------------------------------------------------------
    // Milestone 18 — N-scalable mixture core. The fast paths must be the
    // general path, not merely close to it.
    // -----------------------------------------------------------------

    /// A synthetic N-component mixture: N distinct pseudo-alkanes, the shape
    /// a petroleum assay produces.
    fn pseudo_components(n: usize) -> Vec<Component> {
        (0..n)
            .map(|i| {
                let f = 1.0 + 0.021 * i as f64;
                Component {
                    name: format!("pseudo{i}"),
                    tc: 190.0 * f,
                    pc: 4600.0 / f,
                    omega: 0.011 + 0.006 * i as f64,
                    psat_coeffs: vec![4.2, 900.0 * f, -8.0],
                    liquid_volume: 37.9 * f,
                    ..Component::default()
                }
            })
            .collect()
    }

    /// The one-direction-per-column dual path that `d_ln_phi_d_n` used
    /// before the fixed-width port (OPTIMIZATION_PLAN_PART2 §6): n passes,
    /// each seeding one mole number. Exact, so it is the oracle for the
    /// blocked path, which must agree to rounding and not merely to FD
    /// accuracy.
    fn jac_one_direction(
        spec: &MixtureSpec,
        t: f64,
        p: f64,
        x: &[f64],
        phase: PhaseId,
    ) -> Vec<Vec<f64>> {
        use num_dual::Dual64;
        let n = x.len();
        let mut jac = vec![vec![0.0; n]; n];
        for j in 0..n {
            let moles: Vec<Dual64> = (0..n)
                .map(|k| {
                    let mut d = Dual64::from(x[k]);
                    if k == j {
                        d.eps = 1.0;
                    }
                    d
                })
                .collect();
            let total = moles.iter().fold(Dual64::from(0.0), |acc, m| acc + *m);
            let xd: Vec<Dual64> = moles.iter().map(|&m| m / total).collect();
            let lnphi =
                ln_phi_all_generic(spec, Dual64::from(t), Dual64::from(p), &xd, phase).unwrap();
            for i in 0..n {
                jac[i][j] = lnphi[i].eps;
            }
        }
        jac
    }

    /// The blocked dual Jacobian must equal the one-direction oracle for
    /// every block shape: a partial single block (3 < 4, 7 < 8), exactly
    /// full (4, 8), and several blocks with a partial tail (11, 20). Also a
    /// composition that does not sum to one, which the seed normalizes.
    #[test]
    fn blocked_dual_jacobian_matches_one_direction_path() {
        for n in [3usize, 4, 7, 8, 11, 20] {
            let comps = pseudo_components(n);
            // Antisymmetric Wilson energies (kJ/kmol), Λ stays O(1).
            let aij: Vec<Vec<f64>> = (0..n)
                .map(|i| {
                    (0..n)
                        .map(|j| 600.0 * ((j as f64 - i as f64) / n as f64))
                        .collect()
                })
                .collect();
            let vl: Vec<f64> = comps.iter().map(|c| c.liquid_volume).collect();
            let ge = GeSpec {
                model: ActivityModel::Wilson,
                aij: &aij,
                alpha: &[],
                vl: &vl,
                delta: &[],
            };
            let weights: Vec<f64> = (1..=n).map(|k| k as f64).collect();
            let total: f64 = weights.iter().sum();
            let x: Vec<f64> = weights.iter().map(|w| w / total).collect();
            // Same point, given as mole numbers summing to 2.
            let x2: Vec<f64> = x.iter().map(|v| 2.0 * v).collect();
            for rule in [MixingRule::WongSandler, MixingRule::MHV1, MixingRule::IIVDW] {
                let spec = MixtureSpec {
                    eos: CubicEos::PR1976,
                    rule,
                    components: &comps,
                    kij: &[],
                    ge: Some(ge),
                };
                for phase in [PhaseId::Liquid, PhaseId::Vapor] {
                    for comp in [&x, &x2] {
                        let got = d_ln_phi_d_n(&spec, 300.0, 1000.0, comp, phase).unwrap();
                        let want = jac_one_direction(&spec, 300.0, 1000.0, comp, phase);
                        assert_jac_close(&got, &want, 1e-12, &format!("{rule:?} n={n} {phase:?}"));
                    }
                }
            }
        }
    }

    /// The two-lane T/P dual must reproduce the single-lane ∂/∂T and ∂/∂P
    /// passes — classical (analytic-adjacent) and a GE rule, both roots.
    #[test]
    fn d_ln_phi_d_tp_matches_single_lane_passes() {
        let n = 5;
        let comps = pseudo_components(n);
        let aij: Vec<Vec<f64>> = (0..n)
            .map(|i| {
                (0..n)
                    .map(|j| 500.0 * ((j as f64 - i as f64) / n as f64))
                    .collect()
            })
            .collect();
        let vl: Vec<f64> = comps.iter().map(|c| c.liquid_volume).collect();
        let x: Vec<f64> = (1..=n).map(|k| k as f64 / 15.0).collect();
        for (rule, ge) in [
            (MixingRule::Classical, None),
            (
                MixingRule::WongSandler,
                Some(GeSpec {
                    model: ActivityModel::Wilson,
                    aij: &aij,
                    alpha: &[],
                    vl: &vl,
                    delta: &[],
                }),
            ),
        ] {
            let spec = MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &[],
                ge,
            };
            for phase in [PhaseId::Liquid, PhaseId::Vapor] {
                let (dt, dp) = d_ln_phi_d_tp(&spec, 250.0, 2000.0, &x, phase).unwrap();
                let want_t = d_ln_phi_d_t(&spec, 250.0, 2000.0, &x, phase).unwrap();
                let want_p = d_ln_phi_d_p(&spec, 250.0, 2000.0, &x, phase).unwrap();
                for i in 0..n {
                    assert!((dt[i] - want_t[i]).abs() <= 1e-12 * want_t[i].abs().max(1e-6));
                    assert!((dp[i] - want_p[i]).abs() <= 1e-12 * want_p[i].abs().max(1e-9));
                }
            }
        }
    }

    /// The blocked path against the FD oracle at a size with a partial
    /// tail block, so a seeding error cannot hide behind a shared oracle.
    #[test]
    fn blocked_dual_jacobian_matches_fd_at_eleven_components() {
        let n = 11;
        let comps = pseudo_components(n);
        let aij: Vec<Vec<f64>> = (0..n)
            .map(|i| {
                (0..n)
                    .map(|j| 600.0 * ((j as f64 - i as f64) / n as f64))
                    .collect()
            })
            .collect();
        let vl: Vec<f64> = comps.iter().map(|c| c.liquid_volume).collect();
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::WongSandler,
            components: &comps,
            kij: &[],
            ge: Some(GeSpec {
                model: ActivityModel::Wilson,
                aij: &aij,
                alpha: &[],
                vl: &vl,
                delta: &[],
            }),
        };
        let x = vec![1.0 / n as f64; n];
        let got = d_ln_phi_d_n(&spec, 300.0, 1000.0, &x, PhaseId::Liquid).unwrap();
        let fd = jac_fd(&spec, 300.0, 1000.0, &x, PhaseId::Liquid);
        assert_jac_close(&got, &fd, 1e-5, "WS n=11 blocked-vs-fd");
        // Symmetry holds for the exact Jacobian (Gibbs-Duhem).
        for i in 0..n {
            for j in 0..i {
                assert!(
                    (got[i][j] - got[j][i]).abs() < 1e-9 * got[i][j].abs().max(1.0),
                    "symmetry [{i}][{j}]: {} vs {}",
                    got[i][j],
                    got[j][i]
                );
            }
        }
    }

    /// The `kij = 0` collapse must reproduce the double loop, to the
    /// summation-order agreement the docs claim and no worse.
    #[test]
    fn factorized_matches_general_path() {
        for n in [2usize, 5, 17, 60] {
            let comps = pseudo_components(n);
            // Dense-but-all-zero: forces the general path on one side while
            // the empty matrix selects the factorized path on the other.
            let zeros: Vec<Vec<f64>> = vec![vec![0.0; n]; n];
            let (t, p) = (350.0, 2000.0);
            for weights in [vec![1.0; n], (1..=n).map(|k| k as f64).collect()] {
                let total: f64 = weights.iter().sum();
                let x: Vec<f64> = weights.iter().map(|w| w / total).collect();
                let dense = MixtureSpec {
                    eos: CubicEos::PR1976,
                    rule: MixingRule::Classical,
                    components: &comps,
                    kij: &zeros,
                    ge: None,
                };
                let fast = MixtureSpec { kij: &[], ..dense };
                let pd = mixture_params::<f64>(&dense, t, p, &x).unwrap();
                let pf = mixture_params::<f64>(&fast, t, p, &x).unwrap();
                let tol = 1e-12 * pd.big_a.abs().max(1.0);
                assert!(
                    (pd.big_a - pf.big_a).abs() < tol,
                    "n={n}: A {} vs {}",
                    pd.big_a,
                    pf.big_a
                );
                for i in 0..n {
                    assert!(
                        (pd.a_bar[i] - pf.a_bar[i]).abs() < 1e-12 * pd.a_bar[i].abs().max(1.0),
                        "n={n} i={i}: Ābar {} vs {}",
                        pd.a_bar[i],
                        pf.a_bar[i]
                    );
                }
            }
        }
    }

    /// The sparse correction must reproduce the dense loop for a matrix that
    /// is mostly — but not entirely — zero, including an **asymmetric** one.
    #[test]
    fn sparse_matches_general_path() {
        let n = 40;
        let comps = pseudo_components(n);
        let mut kij = vec![vec![0.0; n]; n];
        // A realistic sparsity pattern: three "light gas" rows/columns
        // interacting with everything, plus one deliberately asymmetric pair.
        for g in 0..3 {
            for j in 0..n {
                if g != j {
                    kij[g][j] = 0.08 + 0.001 * j as f64;
                    kij[j][g] = kij[g][j];
                }
            }
        }
        kij[7][9] = 0.05;
        kij[9][7] = -0.02; // asymmetric on purpose
        let index = KijIndex::build(&kij);
        assert!(index.nnz() > 0 && index.density() < SPARSE_KIJ_MAX_DENSITY);

        let (t, p) = (350.0, 2000.0);
        let x: Vec<f64> = (0..n).map(|i| (i + 1) as f64).collect();
        let total: f64 = x.iter().sum();
        let x: Vec<f64> = x.iter().map(|v| v / total).collect();
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::Classical,
            components: &comps,
            kij: &kij,
            ge: None,
        };
        let pure = pure_params(spec.eos, spec.rule, t, p, spec.components);
        let mut dense = MixtureParams::new();
        let mut sparse = MixtureParams::new();
        let mut scratch = Buf::new();
        mixture_params_with(&spec, t, &x, &pure, None, &mut dense, &mut scratch).unwrap();
        mixture_params_with(&spec, t, &x, &pure, Some(&index), &mut sparse, &mut scratch).unwrap();
        assert!(
            (dense.big_a - sparse.big_a).abs() < 1e-12 * dense.big_a.abs(),
            "A {} vs {}",
            dense.big_a,
            sparse.big_a
        );
        for i in 0..n {
            assert!(
                (dense.a_bar[i] - sparse.a_bar[i]).abs() < 1e-12 * dense.a_bar[i].abs().max(1.0),
                "i={i}: {} vs {}",
                dense.a_bar[i],
                sparse.a_bar[i]
            );
        }
        let _ = p;
    }

    /// The cached entry point must agree with the uncached one at N where the
    /// two now take structurally different routes.
    #[test]
    fn cached_and_uncached_agree_at_scale() {
        let n = 80;
        let comps = pseudo_components(n);
        let x: Vec<f64> = vec![1.0 / n as f64; n];
        let (t, p) = (350.0, 2000.0);
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::Classical,
            components: &comps,
            kij: &[],
            ge: None,
        };
        let cache = TpCache::new(&spec, t, p).unwrap();
        assert!(cache.kij.is_zero());
        let mut cached = vec![0.0; n];
        ln_phi_mix_cached_into(&spec, &cache, &x, PhaseId::Liquid, &mut cached).unwrap();
        let direct = ln_phi_mix(&spec, t, p, &x, PhaseId::Liquid).unwrap();
        for i in 0..n {
            assert!(
                (cached[i] - direct[i]).abs() < 1e-12 * direct[i].abs().max(1.0),
                "i={i}: {} vs {}",
                cached[i],
                direct[i]
            );
        }
    }

    /// The rank-1 application must reproduce forming the matrix and
    /// multiplying — that equivalence is the entire claim.
    #[test]
    fn rank1_apply_matches_formed_jacobian() {
        for n in [2usize, 4, 25, 70] {
            let comps = pseudo_components(n);
            let x: Vec<f64> = {
                let w: Vec<f64> = (1..=n).map(|k| k as f64).collect();
                let s: f64 = w.iter().sum();
                w.iter().map(|v| v / s).collect()
            };
            let spec = MixtureSpec {
                eos: CubicEos::PR1976,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &[],
                ge: None,
            };
            for phase in [PhaseId::Vapor, PhaseId::Liquid] {
                let jac = d_ln_phi_d_n(&spec, 350.0, 2000.0, &x, phase).unwrap();
                // Several probe vectors, so a term that happens to cancel for
                // one of them cannot hide.
                let probes: Vec<Vec<f64>> = vec![
                    vec![1.0; n],
                    (0..n)
                        .map(|k| if k % 2 == 0 { 1.0 } else { -1.0 })
                        .collect(),
                    (0..n).map(|k| (k as f64 + 1.0).sin()).collect(),
                ];
                for v in probes {
                    let want: Vec<f64> = (0..n)
                        .map(|i| (0..n).map(|j| jac[i][j] * v[j]).sum())
                        .collect();
                    let mut got = vec![0.0; n];
                    d_ln_phi_d_n_apply(&spec, 350.0, 2000.0, &x, phase, &v, &mut got).unwrap();
                    for i in 0..n {
                        let denom = want[i].abs().max(1.0);
                        assert!(
                            (got[i] - want[i]).abs() / denom < 1e-9,
                            "n={n} {phase:?} i={i}: got {} want {}",
                            got[i],
                            want[i]
                        );
                    }
                }
            }
        }
    }

    /// The fallback route (a case the collapse does not cover) must still be
    /// correct — the API is total, not partial.
    #[test]
    fn rank1_apply_falls_back_correctly() {
        let n = 6;
        let comps = pseudo_components(n);
        let x: Vec<f64> = vec![1.0 / n as f64; n];
        // Non-empty kij *and* a 3-parameter EOS — both disqualify the collapse.
        let kij: Vec<Vec<f64>> = (0..n)
            .map(|i| (0..n).map(|j| if i == j { 0.0 } else { 0.02 }).collect())
            .collect();
        for eos in [CubicEos::PR1976, CubicEos::PatelTeja] {
            let spec = MixtureSpec {
                eos,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &kij,
                ge: None,
            };
            let jac = d_ln_phi_d_n(&spec, 350.0, 2000.0, &x, PhaseId::Vapor).unwrap();
            let v: Vec<f64> = (0..n).map(|k| (k as f64 + 1.0).cos()).collect();
            let want: Vec<f64> = (0..n)
                .map(|i| (0..n).map(|j| jac[i][j] * v[j]).sum())
                .collect();
            let mut got = vec![0.0; n];
            d_ln_phi_d_n_apply(&spec, 350.0, 2000.0, &x, PhaseId::Vapor, &v, &mut got).unwrap();
            for i in 0..n {
                assert!(
                    (got[i] - want[i]).abs() < 1e-12 * want[i].abs().max(1.0),
                    "{eos:?} i={i}: {} vs {}",
                    got[i],
                    want[i]
                );
            }
        }
        // Length disagreement is an error, not a panic.
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::Classical,
            components: &comps,
            kij: &[],
            ge: None,
        };
        let mut out = vec![0.0; n];
        assert!(matches!(
            d_ln_phi_d_n_apply(&spec, 350.0, 2000.0, &x, PhaseId::Vapor, &[1.0], &mut out),
            Err(MixError::Dimension(_))
        ));
    }

    /// Wong-Sandler's own quadratic collapses when `kij` is empty. Its cross
    /// term is a *sum*, not a product, so this is a different identity from
    /// the classical one and needs its own check.
    #[test]
    fn wong_sandler_collapse_matches_general_path() {
        for n in [2usize, 3, 12, 45] {
            let comps = pseudo_components(n);
            let aij: Vec<Vec<f64>> = (0..n)
                .map(|i| {
                    (0..n)
                        .map(|j| {
                            if i == j {
                                0.0
                            } else {
                                120.0 * (j as f64 - i as f64)
                            }
                        })
                        .collect()
                })
                .collect();
            let vl: Vec<f64> = comps.iter().map(|c| c.liquid_volume).collect();
            let ge = GeSpec {
                model: ActivityModel::Wilson,
                aij: &aij,
                alpha: &[],
                vl: &vl,
                delta: &[],
            };
            let zeros: Vec<Vec<f64>> = vec![vec![0.0; n]; n];
            let (t, p) = (350.0, 2000.0);
            let w: Vec<f64> = (1..=n).map(|k| k as f64).collect();
            let s: f64 = w.iter().sum();
            let x: Vec<f64> = w.iter().map(|v| v / s).collect();
            let dense = MixtureSpec {
                eos: CubicEos::RKS1972,
                rule: MixingRule::WongSandler,
                components: &comps,
                kij: &zeros,
                ge: Some(ge),
            };
            let fast = MixtureSpec { kij: &[], ..dense };
            let pd = mixture_params::<f64>(&dense, t, p, &x).unwrap();
            let pf = mixture_params::<f64>(&fast, t, p, &x).unwrap();
            for (label, d, f) in [
                ("A", pd.big_a, pf.big_a),
                ("B", pd.big_b, pf.big_b),
                ("U", pd.u, pf.u),
                ("W", pd.w, pf.w),
            ] {
                assert!(
                    (d - f).abs() < 1e-11 * d.abs().max(1.0),
                    "n={n} {label}: {d} vs {f}"
                );
            }
            for i in 0..n {
                assert!(
                    (pd.a_bar[i] - pf.a_bar[i]).abs() < 1e-11 * pd.a_bar[i].abs().max(1.0),
                    "n={n} i={i} Ā: {} vs {}",
                    pd.a_bar[i],
                    pf.a_bar[i]
                );
                assert!(
                    (pd.b_bar[i] - pf.b_bar[i]).abs() < 1e-11 * pd.b_bar[i].abs().max(1.0),
                    "n={n} i={i} B̄: {} vs {}",
                    pd.b_bar[i],
                    pf.b_bar[i]
                );
            }
        }
    }

    /// The allocation-free workspace path must equal the allocating one, and
    /// must stay correct when the same workspace is reused across different
    /// component counts (buffers only grow, so stale tail entries exist).
    #[test]
    fn workspace_matches_allocating_path_and_survives_reuse() {
        let mut ws = MixtureWorkspace::new();
        // Descending n on purpose: after the n = 40 call the buffers are
        // longer than the later calls need, so a length bug shows up here.
        for n in [40usize, 9, 25, 3] {
            let comps = pseudo_components(n);
            let x: Vec<f64> = {
                let w: Vec<f64> = (1..=n).map(|k| k as f64).collect();
                let s: f64 = w.iter().sum();
                w.iter().map(|v| v / s).collect()
            };
            for rule in [MixingRule::Classical, MixingRule::IVDW] {
                let spec = MixtureSpec {
                    eos: CubicEos::PR1976,
                    rule,
                    components: &comps,
                    kij: &[],
                    ge: None,
                };
                let cache = TpCache::new(&spec, 350.0, 2000.0).unwrap();
                for phase in [PhaseId::Vapor, PhaseId::Liquid] {
                    let want = ln_phi_mix(&spec, 350.0, 2000.0, &x, phase).unwrap();
                    let mut got = vec![0.0; n];
                    ln_phi_mix_cached_ws_into(&spec, &cache, &mut ws, &x, phase, &mut got).unwrap();
                    for i in 0..n {
                        assert!(
                            (got[i] - want[i]).abs() < 1e-12 * want[i].abs().max(1.0),
                            "n={n} {rule:?} {phase:?} i={i}: {} vs {}",
                            got[i],
                            want[i]
                        );
                    }
                }
            }
        }
        // A 3-parameter EOS exercises `three_param_uw`'s in-place writes.
        let comps = pseudo_components(12);
        let x = vec![1.0 / 12.0; 12];
        for eos in [CubicEos::SchmidtWenzel, CubicEos::PatelTeja] {
            let spec = MixtureSpec {
                eos,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &[],
                ge: None,
            };
            let cache = TpCache::new(&spec, 350.0, 2000.0).unwrap();
            let want = ln_phi_mix(&spec, 350.0, 2000.0, &x, PhaseId::Vapor).unwrap();
            let mut got = vec![0.0; 12];
            ln_phi_mix_cached_ws_into(&spec, &cache, &mut ws, &x, PhaseId::Vapor, &mut got)
                .unwrap();
            for i in 0..12 {
                assert!(
                    (got[i] - want[i]).abs() < 1e-12 * want[i].abs().max(1.0),
                    "{eos:?} i={i}: {} vs {}",
                    got[i],
                    want[i]
                );
            }
        }
    }

    /// `KijIndex` bookkeeping: it stores every non-zero of both triangles.
    #[test]
    fn kij_index_counts_every_nonzero() {
        assert!(KijIndex::build(&[]).is_zero());
        assert_eq!(KijIndex::build(&[]).density(), 0.0);
        let m = vec![
            vec![0.0, 0.1, 0.0],
            vec![0.1, 0.0, 0.0],
            vec![0.0, 0.0, 0.0],
        ];
        let idx = KijIndex::build(&m);
        assert_eq!(idx.nnz(), 2);
        assert!(!idx.is_zero());
        assert!((idx.density() - 2.0 / 9.0).abs() < 1e-15);
    }

    // -----------------------------------------------------------------
    // Mixing-rule level checks.
    // -----------------------------------------------------------------

    #[test]
    fn a_bar_euler_identity_every_rule() {
        // Euler homogeneity: Σᵢ xᵢ·Āᵢ = 2A and Σᵢ xᵢ·B̄ᵢ = B, for every
        // rule (a hard invariant of the (1/n)∂(n²A)/∂nᵢ definitions).
        let x = [0.35, 0.65];
        let fx = Fixture::pr_classical();
        let mut specs: Vec<MixtureSpec> = vec![
            fx.spec(MixingRule::Classical),
            fx.spec(MixingRule::IVDW),
            fx.spec(MixingRule::IIVDW),
        ];
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        let kij_ge = kij2(0.05);
        for rule in GE_RULES {
            specs.push(MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &kij_ge,
                ge: Some(ge),
            });
        }
        for spec in &specs {
            let pars = mixture_params::<f64>(spec, 400.0, 800.0, &x).unwrap();
            let sum_a: f64 = (0..2).map(|i| x[i] * pars.a_bar[i]).sum();
            let sum_b: f64 = (0..2).map(|i| x[i] * pars.b_bar[i]).sum();
            let sum_u: f64 = (0..2).map(|i| x[i] * pars.u_bar[i]).sum();
            let sum_w: f64 = (0..2).map(|i| x[i] * pars.w_bar[i]).sum();
            assert!(
                (sum_a - 2.0 * pars.big_a).abs() < 1e-10 * pars.big_a.abs().max(1e-10),
                "{:?}: Σx·Ā = {sum_a} vs 2A = {}",
                spec.rule,
                2.0 * pars.big_a
            );
            assert!(
                (sum_b - pars.big_b).abs() < 1e-10 * pars.big_b.abs().max(1e-10),
                "{:?}: Σx·B̄ = {sum_b} vs B = {}",
                spec.rule,
                pars.big_b
            );
            assert!(
                (sum_u - pars.u).abs() < 1e-10 * pars.u.abs().max(1e-10),
                "{:?}: Σx·Ū = {sum_u} vs U = {}",
                spec.rule,
                pars.u
            );
            assert!(
                (sum_w - 2.0 * pars.w).abs() < 1e-10 * pars.w.abs().max(1e-10),
                "{:?}: Σx·W̄ = {sum_w} vs 2W = {}",
                spec.rule,
                2.0 * pars.w
            );
        }
    }

    #[test]
    fn three_param_euler_identity() {
        // Same Euler invariants for the 3-parameter (U, W) mixing.
        let comps = vec![methane(), n_pentane()];
        let kij = kij2(0.023);
        let x = [0.35, 0.65];
        for eos in [
            CubicEos::SchmidtWenzel,
            CubicEos::PatelTeja,
            CubicEos::PatelTejaUSB,
        ] {
            let spec = MixtureSpec {
                eos,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &kij,
                ge: None,
            };
            let pars = mixture_params::<f64>(&spec, 350.0, 2000.0, &x).unwrap();
            let sum_u: f64 = (0..2).map(|i| x[i] * pars.u_bar[i]).sum();
            let sum_w: f64 = (0..2).map(|i| x[i] * pars.w_bar[i]).sum();
            assert!(
                (sum_u - pars.u).abs() < 1e-12 * pars.u.abs().max(1e-12),
                "{eos:?}: Σx·Ū = {sum_u} vs U = {}",
                pars.u
            );
            assert!(
                (sum_w - 2.0 * pars.w).abs() < 1e-12 * pars.w.abs().max(1e-12),
                "{eos:?}: Σx·W̄ = {sum_w} vs 2W = {}",
                2.0 * pars.w
            );
        }
    }

    #[test]
    fn ws_b_mix_satisfies_wong_sandler_construction() {
        // The WS b_mix must satisfy B = Q/(1−D) with A/B = D exactly
        // (Ref (21) construction).
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        let kij = kij2(0.1);
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::WongSandler,
            components: &comps,
            kij: &kij,
            ge: Some(ge),
        };
        let x = [0.4, 0.6];
        let (t, p) = (350.0, 200.0);
        let pars = mixture_params::<f64>(&spec, t, p, &x).unwrap();
        // Rebuild D from its definition and check A = B·D.
        let pure = pure_params(CubicEos::PR1976, MixingRule::Classical, t, p, &comps);
        let mut lng = [0.0; 2];
        crate::activity::ln_gamma_all(ActivityModel::VanLaar, &x, &aij, &[], &vl, &[], t, &mut lng);
        let g_rt: f64 = (0..2).map(|i| x[i] * lng[i]).sum();
        let c_star = hv_c_constant(CubicEos::PR1976);
        let d: f64 = (0..2)
            .map(|i| x[i] * pure.big_a[i] / pure.big_b[i])
            .sum::<f64>()
            + g_rt / c_star;
        assert!(
            (pars.big_a - pars.big_b * d).abs() < 1e-12,
            "A = {}, B·D = {}",
            pars.big_a,
            pars.big_b * d
        );
    }

    #[test]
    fn invalid_combinations_are_rejected() {
        let fx = Fixture::pr_classical();
        // GE rule without GeSpec.
        let spec = fx.spec(MixingRule::WongSandler);
        assert!(matches!(
            ln_phi_mix(&spec, 350.0, 100.0, &[0.5, 0.5], PhaseId::Vapor),
            Err(MixError::Unsupported(_))
        ));
        // C-parameter rule as a/b rule.
        let spec = fx.spec(MixingRule::PatelTejaC);
        assert!(matches!(
            ln_phi_mix(&spec, 350.0, 100.0, &[0.5, 0.5], PhaseId::Vapor),
            Err(MixError::Unsupported(_))
        ));
        // Dimension mismatch.
        let spec = fx.spec(MixingRule::IVDW);
        assert!(matches!(
            ln_phi_mix(&spec, 350.0, 100.0, &[1.0], PhaseId::Vapor),
            Err(MixError::Dimension(_))
        ));
    }

    #[test]
    fn chao_seader_mix_matches_pure_calls() {
        let comps = vec![methane(), n_pentane()];
        let species = vec![ChaoSeaderSpecies::Methane, ChaoSeaderSpecies::Normal];
        let got = chao_seader_ln_phi_mix(&comps, &species, 300.0, 500.0).unwrap();
        for (i, (c, &s)) in comps.iter().zip(&species).enumerate() {
            let want = chao_seader_ln_phi(300.0, 500.0, c, s);
            assert!((got[i] - want).abs() < 1e-15, "component {i}");
        }
    }

    // -----------------------------------------------------------------
    // T/P derivatives of ln φ̂ᵢ (§L, M12.3).
    // -----------------------------------------------------------------

    /// Central-difference oracle for ∂ln φ̂ᵢ/∂T (never production — CLAUDE.md).
    fn dlnphi_dt_fd(
        spec: &MixtureSpec,
        t: f64,
        p: f64,
        x: &[f64],
        phase: PhaseId,
        h: f64,
    ) -> Vec<f64> {
        let hi = ln_phi_mix(spec, t + h, p, x, phase).unwrap();
        let lo = ln_phi_mix(spec, t - h, p, x, phase).unwrap();
        hi.iter()
            .zip(&lo)
            .map(|(a, b)| (a - b) / (2.0 * h))
            .collect()
    }

    /// Central-difference oracle for ∂ln φ̂ᵢ/∂P.
    fn dlnphi_dp_fd(
        spec: &MixtureSpec,
        t: f64,
        p: f64,
        x: &[f64],
        phase: PhaseId,
        h: f64,
    ) -> Vec<f64> {
        let hi = ln_phi_mix(spec, t, p + h, x, phase).unwrap();
        let lo = ln_phi_mix(spec, t, p - h, x, phase).unwrap();
        hi.iter()
            .zip(&lo)
            .map(|(a, b)| (a - b) / (2.0 * h))
            .collect()
    }

    /// Build the classical + GE + 3-parameter spec matrix the plan names
    /// (methane/n-pentane PR, methanol/water van Laar over the 5 GE rules,
    /// and a Patel-Teja classical binary).
    fn derivative_spec_matrix<'a>(
        fx: &'a Fixture,
        pt: &'a Fixture,
        comps: &'a [Component],
        aij: &'a [Vec<f64>],
        vl: &'a [f64],
        kij_ge: &'a [Vec<f64>],
        ge: &'a GeSpec<'a>,
    ) -> Vec<MixtureSpec<'a>> {
        let mut specs = vec![fx.spec(MixingRule::Classical), fx.spec(MixingRule::IVDW)];
        specs.push(MixtureSpec {
            eos: CubicEos::PatelTeja,
            rule: MixingRule::Classical,
            components: &pt.comps,
            kij: &pt.kij,
            ge: None,
        });
        for rule in GE_RULES {
            specs.push(MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: comps,
                kij: kij_ge,
                ge: Some(*ge),
            });
        }
        let _ = (aij, vl); // referenced through `ge`
        specs
    }

    #[test]
    fn dlnphi_dt_dp_match_fd_across_matrix() {
        let fx = Fixture::pr_classical();
        let pt = Fixture {
            comps: vec![methane(), n_pentane()],
            kij: kij2(0.0),
        };
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        let kij_ge = kij2(0.05);
        let specs = derivative_spec_matrix(&fx, &pt, &comps, &aij, &vl, &kij_ge, &ge);
        let (t, p, x) = (360.0, 1500.0, [0.4, 0.6]);
        for spec in &specs {
            for phase in [PhaseId::Vapor, PhaseId::Liquid] {
                // Skip a phase that has no root for this spec/state.
                let Ok(dual_t) = d_ln_phi_d_t(spec, t, p, &x, phase) else {
                    continue;
                };
                let fd_t = dlnphi_dt_fd(spec, t, p, &x, phase, 1e-3);
                for i in 0..2 {
                    let tol = 1e-6 * dual_t[i].abs().max(1e-6) + 1e-9;
                    assert!(
                        (dual_t[i] - fd_t[i]).abs() <= tol,
                        "{:?} {phase:?} ∂lnφ{i}/∂T: dual={} fd={}",
                        spec.rule,
                        dual_t[i],
                        fd_t[i]
                    );
                }
                let dual_p = d_ln_phi_d_p(spec, t, p, &x, phase).unwrap();
                let fd_p = dlnphi_dp_fd(spec, t, p, &x, phase, 1e-1);
                for i in 0..2 {
                    let tol = 1e-6 * dual_p[i].abs().max(1e-6) + 1e-12;
                    assert!(
                        (dual_p[i] - fd_p[i]).abs() <= tol,
                        "{:?} {phase:?} ∂lnφ{i}/∂P: dual={} fd={}",
                        spec.rule,
                        dual_p[i],
                        fd_p[i]
                    );
                }
            }
        }
    }

    #[test]
    fn gibbs_helmholtz_identity_vs_departure_enthalpy() {
        // Σxᵢ ∂lnφ̂ᵢ/∂T = −H^R/(RT²) = −h_departure_rt_mix/T.
        //
        // An independent cross-check of `d_ln_phi_d_t`: the composition-summed
        // T-derivative must equal −H^R/(RT²) from the separately-derived
        // analytic departure enthalpy (`h_departure_rt_mix`, which does NOT go
        // through the dual path). Covers the classical cubic and every GE
        // rule, Wong-Sandler included, all to machine precision — a strong
        // end-to-end validation.
        //
        // Wong-Sandler originally failed this invariant by ~1%: the departure
        // enthalpy dropped the T·d(ln b_mix)/dT term (WS is the only rule
        // whose dimensional co-volume depends on T). Fixed via the δ
        // correction in `h_departure_rt_mix`; the WS-focused regression test
        // is `wong_sandler_departure_enthalpy_matches_gibbs_helmholtz` below.
        let fx = Fixture::pr_classical();
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        let kij_ge = kij2(0.05);
        let mut specs = vec![fx.spec(MixingRule::Classical)];
        for rule in GE_RULES {
            specs.push(MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &kij_ge,
                ge: Some(ge),
            });
        }
        let (t, p, x) = (360.0, 1500.0, [0.4, 0.6]);
        for spec in &specs {
            for phase in [PhaseId::Vapor, PhaseId::Liquid] {
                let Ok(dt) = d_ln_phi_d_t(spec, t, p, &x, phase) else {
                    continue;
                };
                let sum_dt: f64 = (0..2).map(|i| x[i] * dt[i]).sum();
                let h_rt = crate::energy::h_departure_rt_mix(spec, t, p, &x, phase).unwrap();
                let gh = -h_rt / t;
                assert!(
                    (sum_dt - gh).abs() <= 1e-9 * gh.abs().max(1e-6) + 1e-12,
                    "{:?} {phase:?} Gibbs–Helmholtz: Σx·∂lnφ/∂T={sum_dt} vs −H^R/RT²={gh}",
                    spec.rule
                );
            }
        }
    }

    #[test]
    fn volumetric_identity_all_rules() {
        // Σxᵢ ∂lnφ̂ᵢ/∂P = (Z−1)/P — a pure value-path identity (no enthalpy
        // convention), so it holds tightly for EVERY rule including Wong-
        // Sandler. Independent check of `d_ln_phi_d_p`.
        let fx = Fixture::pr_classical();
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        let kij_ge = kij2(0.05);
        let mut specs = vec![fx.spec(MixingRule::Classical)];
        for rule in GE_RULES {
            specs.push(MixtureSpec {
                eos: CubicEos::PR1976,
                rule,
                components: &comps,
                kij: &kij_ge,
                ge: Some(ge),
            });
        }
        let (t, p, x) = (360.0, 1500.0, [0.4, 0.6]);
        for spec in &specs {
            for phase in [PhaseId::Vapor, PhaseId::Liquid] {
                let Ok(dp) = d_ln_phi_d_p(spec, t, p, &x, phase) else {
                    continue;
                };
                let sum_dp: f64 = (0..2).map(|i| x[i] * dp[i]).sum();
                let z = z_mix(spec, t, p, &x, phase).unwrap();
                let vol = (z - 1.0) / p;
                assert!(
                    (sum_dp - vol).abs() <= 1e-9 * vol.abs().max(1e-9) + 1e-14,
                    "{:?} {phase:?} volumetric: Σx·∂lnφ/∂P={sum_dp} vs (Z−1)/P={vol}",
                    spec.rule
                );
            }
        }
    }

    #[test]
    fn wong_sandler_departure_enthalpy_matches_gibbs_helmholtz() {
        // Regression test for a fixed latent bug that M12.3's Gibbs–Helmholtz
        // invariant surfaced (DERIVATIVE_RELEASE_PLAN.md §7): for Wong-Sandler
        // the analytic departure enthalpy `h_departure_rt_mix` was ~1%
        // inconsistent with the exact ln φ̂ᵢ(T). Root cause: WS is the only
        // mixing rule whose dimensional co-volume b_mix = Q̃(T)/(1−D̃(T))
        // depends on temperature, and the enthalpy formula assumed
        // T·d(ln B)/dT = −1 (constant b), silently dropping the db/dT term.
        // `t_dln_a_dt_mix`'s WS branch was never wrong — its T·d(ln A)/dT
        // matches the FD oracle in `analytic_t_derivative_matches_oracle_ge_
        // rules`. The fix adds the δ = T·d(ln b_mix)/dT correction term in
        // `h_departure_rt_mix`; both sides now agree to machine precision.
        let comps = vec![methanol(), water()];
        let aij = van_laar_aij();
        let vl = [40.7, 18.07];
        let ge = GeSpec {
            model: ActivityModel::VanLaar,
            aij: &aij,
            alpha: &[],
            vl: &vl,
            delta: &[],
        };
        let kij_ge = kij2(0.05);
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::WongSandler,
            components: &comps,
            kij: &kij_ge,
            ge: Some(ge),
        };
        let (t, p, x) = (360.0, 1500.0, [0.4, 0.6]);
        for phase in [PhaseId::Vapor, PhaseId::Liquid] {
            let dt = d_ln_phi_d_t(&spec, t, p, &x, phase).unwrap();
            let sum_dt: f64 = (0..2).map(|i| x[i] * dt[i]).sum();
            let gh = -crate::energy::h_departure_rt_mix(&spec, t, p, &x, phase).unwrap() / t;
            let reldiff = ((sum_dt - gh) / gh.abs()).abs();
            assert!(
                reldiff < 1e-12,
                "WS {phase:?} Gibbs–Helmholtz inconsistency returned: \
                 reldiff={reldiff:.2e} (dual={sum_dt}, gh={gh})"
            );
        }
    }

    /// The per-thread workspace behind `d_ln_phi_d_t`, `d_ln_phi_d_p` and
    /// `ln_phi_t2_into` is reused across calls of different sizes; a call
    /// must not see anything a larger or smaller earlier call left behind.
    #[test]
    fn dual_workspace_reuse_across_sizes_matches_a_fresh_evaluation() {
        use num_dual::Dual64;
        let mk = |n: usize| -> Vec<Component> {
            (0..n)
                .map(|i| Component {
                    name: format!("c{i}"),
                    tc: 370.0 + 22.0 * i as f64,
                    pc: 4200.0 - 180.0 * i as f64,
                    omega: 0.15 + 0.03 * i as f64,
                    ..Component::default()
                })
                .collect()
        };
        let (t, p) = (420.0, 1500.0);
        // Large, small, large again, on both roots.
        for n in [12usize, 3, 9, 2, 12] {
            let comps = mk(n);
            let spec = MixtureSpec {
                eos: CubicEos::PR1976,
                rule: MixingRule::Classical,
                components: &comps,
                kij: &[],
                ge: None,
            };
            let x = vec![1.0 / n as f64; n];
            for phase in [PhaseId::Liquid, PhaseId::Vapor] {
                // Fresh buffers: the allocating generic path.
                let xd: Vec<Dual64> = x.iter().map(|&v| Dual64::from(v)).collect();
                let fresh_t =
                    ln_phi_all_generic(&spec, Dual64::new(t, 1.0), Dual64::from(p), &xd, phase)
                        .unwrap();
                let fresh_p =
                    ln_phi_all_generic(&spec, Dual64::from(t), Dual64::new(p, 1.0), &xd, phase)
                        .unwrap();
                let dt = d_ln_phi_d_t(&spec, t, p, &x, phase).unwrap();
                let dp = d_ln_phi_d_p(&spec, t, p, &x, phase).unwrap();
                let (mut lnphi, mut dt2) = (vec![0.0; n], vec![0.0; n]);
                ln_phi_t2_into(&spec, t, p, &x, phase, &mut lnphi, &mut dt2).unwrap();
                assert_eq!(dt.len(), n);
                for i in 0..n {
                    assert_eq!(dt[i], fresh_t[i].eps, "n={n} {phase:?} dT[{i}]");
                    assert_eq!(dp[i], fresh_p[i].eps, "n={n} {phase:?} dP[{i}]");
                    assert_eq!(lnphi[i], fresh_t[i].re, "n={n} {phase:?} ln φ[{i}]");
                    assert!((dt2[i] - dt[i]).abs() < 1e-13, "n={n} {phase:?} t2 dT[{i}]");
                }
            }
        }
    }

    /// `single_phase_label`: the Gibbs-stable root where the cubic has two,
    /// the side of the EOS critical volume where it has one.
    #[test]
    fn single_phase_label_follows_the_state() {
        let comps = [methane(), n_pentane()];
        let spec = MixtureSpec {
            eos: CubicEos::PR1976,
            rule: MixingRule::Classical,
            components: &comps,
            kij: &[],
            ge: None,
        };
        let x = [0.7, 0.3];
        let label = |t, p| single_phase_label(&spec, t, p, &x).unwrap();
        // Dense and cold ⇒ liquid; dilute and hot ⇒ vapor.
        assert_eq!(label(250.0, 19000.0), PhaseId::Liquid);
        assert_eq!(label(500.0, 500.0), PhaseId::Vapor);
        // Supercritical: one root, decided by v/b against PR's 3.951.
        for (t, p) in [(450.0, 8000.0), (450.0, 30000.0), (600.0, 60000.0)] {
            let z = z_mix(&spec, t, p, &x, PhaseId::Vapor).unwrap();
            let pars = mixture_params::<f64>(&spec, t, p, &x).unwrap();
            let expect = if z / pars.big_b < 3.9514 {
                PhaseId::Liquid
            } else {
                PhaseId::Vapor
            };
            assert_eq!(label(t, p), expect, "T={t} P={p}");
        }
        // Raising the pressure along a supercritical isotherm only ever
        // moves the label vapor → liquid, once.
        let mut seen_liquid = false;
        for j in 0..400 {
            let l = label(480.0, 200.0 + 150.0 * j as f64);
            if l == PhaseId::Liquid {
                seen_liquid = true;
            } else {
                assert!(!seen_liquid, "vapor label above a liquid one");
            }
        }
        assert!(seen_liquid);
    }
}
