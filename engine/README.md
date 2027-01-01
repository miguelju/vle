# vle-thermo

Vapor-liquid equilibrium (VLE) thermodynamic calculator in Rust.

[![Crates.io](https://img.shields.io/crates/v/vle-thermo.svg)](https://crates.io/crates/vle-thermo)
[![Docs.rs](https://docs.rs/vle-thermo/badge.svg)](https://docs.rs/vle-thermo)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/miguelju/vle/blob/main/LICENSE)

A modern Rust port of two legacy thermodynamic codebases (VB6 ~15,000 lines + Pascal ~2,500 lines) supporting:

- **22+ cubic equations of state** — Peng-Robinson, RKS, van der Waals, Schmidt-Wenzel, Patel-Teja, and more
- **6 activity coefficient models** — NRTL, Wilson, van Laar, Margules, Scatchard-Hildebrand, Ideal (NRTL with analytic ∂lnγ/∂T and excess enthalpy via dual-number AD)
- **11 mixing rules** — Classical (IVDW, IIVDW), Wong-Sandler, Huron-Vidal, MHV1/MHV2
- **6 saturation pressure correlations** — Antoine, Riedel, Müller, RPM, polynomial, Maxwell
- **6 flash calculation types** — bubble/dew point (T/P), isothermal, adiabatic (PH)
- **Parameter regression** — kij (binary interaction) and Aij (activity model)

## Status

**The model surface is complete and validated.** 22 cubic equations of state,
6 activity models, 11 mixing rules, the Cardano solver, Rachford-Rice via
Halley inside the Leibovici–Neoschil window, the full flash suite (isothermal,
bubble/dew *T* and *P*, adiabatic *PH*, phase-envelope continuation through the
critical point), tangent-plane stability analysis, the mixture critical point by
Heidemann's method, and kij/Aij regression — all with **exact derivatives**
(hand-derived analytic for the classical paths, `num-dual` dual-number AD for
the GE-based mixing rules; finite differences survive only as test oracles).
455 Rust tests back it (569 across the workspace), and the results are checked against the published
Chapter IV tables of the thesis this engine derives from, not merely against
themselves.

**What `0.x` means here.** It is a statement about the **API**, not the
numerics. `0.12.0` added a `FlashError` variant, which is a breaking
change for a downstream exhaustive `match`, and `0.19.0` changed what
`stability_analysis` returns for an unconverged trial, and `0.20.0` changed
how a single-phase flash result is labelled liquid or vapor, and `0.21.0` rejects
models that lack a parameter — that is the kind of
latitude the `0.` still buys. The numerical core is settled; the surface is not yet frozen.

Known gaps, stated rather than implied: `k_values_with_derivs` and
`phase_cp` return `Unsupported` for a virial vapor and for the
Chao-Seader-family liquids (Chao–Seader, Grayson–Streed, Braun K10), and
`phase_enthalpy_entropy` does so for a virial vapor; the flash returns at most two
phases (no three-phase VLLE answer); and `critical_point` can reject a root
but not certify one. The isothermal flash's Newton finish, listed here as
missing through `0.19.0`, shipped in `0.20.0`.

`0.21.1` — a second **correctness release**: three transcription errors inherited from the legacy code are fixed, found by comparing with the original 1989 program. `CubicEos::VdWAda1984` gave saturation pressures 4–19 % low; `VolumeModel::Thomson` (COSTALD) was slightly high close to the critical point (0.3 % at Tr = 0.98); and `MixingRule::IIVDW` gave wrong fugacities when `kij` is not symmetric. Three gaps found the same way are closed. `phase_enthalpy_entropy`, `phase_cp` and `stage_thermo_into` of an activity-model or ideal-solution liquid now include the real-vapor and Poynting terms its K-values use (with a cubic vapor the heat of vaporization of benzene was 3 % high at 0.9 bar and 23 % at 9.7 bar); this costs 0.93 µs instead of 0.33 µs per enthalpy at four components. `bubble_pressure` and `dew_pressure` answer up to the critical point. `fit_kij` no longer stops where those solves used to fail.

`0.21.0` — a **correctness release**: some results change, and incomplete models are now an error. `flash_isothermal` no longer returns "single phase" for azeotropic mixtures that are two-phase (705 wrong answers on 132 000 points of eleven binaries → 0), and it reaches liquid–liquid splits whose phases also have a vapor root; `y` is then the phase with the larger molar volume. `flash_adiabatic` no longer gives such a phase a vapor enthalpy. Cost: `isothermal_liquid_n2` 2.9 → 5.2 µs, `adiabatic_pr_binary` 12.9 → 16.3 µs. Through `0.20.1`, check a surprising single-phase answer with `stability_analysis`.

The γ-φ liquid entropy no longer depends on pressure, and the OL-family α carries its temperature derivative (Cp and ∂ln φ̂/∂T were wrong). `SystemSpec::validate` (new) and the solvers return `InvalidInput` for a model without the parameters it needs — a missing `aij` used to panic — for Margules with other than two components, and for an asymmetric `kij` outside `IIVDW`. `flash_adiabatic` solves a pure fluid inside the two-phase dome.

`0.20.1` — a **performance fix** for `0.20.0`: `flash_isothermal` over a whole P–T phase map was 1.2–2.2× slower than on `0.19.0` when one component made up more than about 74 % of the feed (a 96 × 64 map of a 75 %-methane five-component mixture: 99 ms → 220 ms), because the single-phase check's margin sent every such state to the full stability test. `stability_analysis` now stops a trial phase that is converging back onto the feed (Michelsen's trivial-solution test): that map is back at 99 ms, `stability_analysis` on a stable feed is 2.5–6.4 µs for 2–8 components (9.5–21 µs before), and answers are unchanged except that some near-critical states that were `NoConvergence` now return their single-phase answer. `critical_point` keeps the cost of the root vetting added in `0.20.0`. Harness: `examples/phase_map_timing.rs`.

`0.20.0` — the **solver-completion release**: the three Newton schemes the modernization plan designed and earlier releases deferred are built, and three results that did not mean what they said are fixed. **Faster, same answers:** `bubble_pressure` / `dew_pressure` solve by Newton on ln P with the exact ∂ln K/∂P (computed inside the crate; the public `k_values_with_derivs` returns the same derivative), the old multiplicative solver kept as the fallback — on RKS alkanes `bubble_pressure` **53–372 µs → 5–8 µs** and `dew_pressure` **11–24 µs → 4–6 µs**, identical at all 4 320 comparison points where both solve and 48 more points solved; `fit_kij` on four points **2.4 ms → 192 µs**. `stage_thermo_into` is 25–43 % faster up to 40 components (a per-thread workspace for the dual passes, no API change). The isothermal flash gains its Newton finish (Newton on the vapor mole numbers): −20 % near the critical locus, nothing measurable on an ordinary flash. γ-φ dew points take the full Newton step through the exact ∂ln γ/∂n: faster in 13 of 16 measured cases (to −57 %), slower in three (to +26 %). **Correctness, with what each costs:** the flash now finds splits whose incipient phase is a mixture (wrong single-phase answers on two PR water/hydrocarbon sweeps 32 → 0 and 87 → 1) by running the full stability test on single-phase exits near the phase boundary — which makes the benchmarked adiabatic flash **55 % slower** (9.4 → 14.6 µs); `SCREEN_MARGIN` in `flash/stability.rs` is the one constant behind it. `critical_point` no longer returns a non-physical root as `Ok` (85 % methane / n-pentane used to give 10.9 K and −142 543 kPa): it vets the root and re-seeds, and returns `NoConvergence` when every root is rejected — negative-pressure answers 11 → 0 of 545 compositions, at 2–6× the cost per solve. A converged flash with `K ≡ 1` is reported as single phase instead of two identical phases. A cold γ-φ flash checks the activity model before accepting a single-phase verdict. **Behaviour change:** for a φ-φ system the liquid/vapor label of a single-phase `FlashResult` (`beta` = 0 or 1) now comes from the feed's density, not from the sign of Σ z(K − 1) — near and above the critical locus the old label was rounding noise, and above the critical point the new one is a convention. **Input validation (behaviour change):** every flash and saturation entry point — `flash_isothermal`, the eight bubble/dew functions, `flash_adiabatic`, `trace_envelope`, `stability_analysis`, `critical_point` — now returns `FlashError::InvalidInput` for a composition whose sum is further than `flash::COMPOSITION_SUM_TOL` (1e-6) from 1 or that has a negative entry, and for a non-positive or non-finite temperature or pressure. Before, a feed summing to 1.2 came back as a two-phase result and T = −5 K as a single-phase one; a caller that relied on passing unnormalized compositions must normalize them now. `critical_point` with the van der Waals EOS computes the point instead of panicking. Still open: three-phase (VLLE) flash, and `NoConvergence` flashes within a few kelvin of the critical locus. No signature changed. Measurements and rejected variants: [OPTIMIZATION_PLAN_PART1.md](https://github.com/miguelju/vle/blob/main/docs/plans/engine/OPTIMIZATION_PLAN_PART1.md) §16–§21.

`0.19.0` — the **optimization release**. New: `flash::stage_thermo_into` returns K-values, ∂ln K/∂T, and the enthalpy (**kJ/kmol**) and heat capacity (**kJ/(kmol·K)**) of both phases at one `(T, P, x, y)`; for a cubic liquid and vapor it takes one second-order dual pass per phase (`mixture::ln_phi_t2_into`) and measures **786 ns against 3.54 µs** for the five separate calls at 8 components (4.5×; 4.8× at 4), with the same numbers to 1e-10. Other model pairs are assembled from those calls. `flash::k_values_with_t_derivs` is now public (−32 % against `k_values_with_derivs` when ∂/∂P is not needed). Faster, same answers: `phase_enthalpy_entropy` on a cubic phase **1 078 → 520 ns** (the departure enthalpy was computed twice), bubble/dew temperatures 27–28 % cold and 43 % warm-started on 10 components (a simultaneous (n+1) Newton step near the root), `trace_envelope` 1.8–3.7× (exact Jacobian in place of finite differences), and `d_ln_phi_d_n` for Wong-Sandler / Huron-Vidal / MHV / 3-parameter EOS 2.5× at 4 components and 4.2× at 50. **Fix:** `flash_isothermal` no longer misses liquid–liquid splits: every cubic single-phase answer is checked by a pure-component tangent-plane screen (PR water/hydrocarbon wrong single-phase answers 42 % → 0.2 % of a grid), which costs a vapor single-phase exit +0.22–0.45 µs. **Behaviour change:** `stability_analysis` returns `NoConvergence` when its trials are cut off before a verdict, instead of `Stable`, and adds near-pure trial phases. Measurements: [`OPTIMIZATION_PLAN_PART1.md`](https://github.com/miguelju/vle/blob/main/docs/plans/engine/OPTIMIZATION_PLAN_PART1.md) §12–§15 and [`OPTIMIZATION_PLAN_PART2.md`](https://github.com/miguelju/vle/blob/main/docs/plans/engine/OPTIMIZATION_PLAN_PART2.md) §8–§10.

`0.18.0` adds **warm-started saturation points**: `flash::bubble::{bubble_temperature_from, bubble_pressure_from}` and `flash::dew::{dew_temperature_from, dew_pressure_from}` take a guess for the unknown (T in **K** or P in **kPa**) and optional K-values — typically the previous column stage's or iteration's result — and return exactly what the cold function returns; an unusable or trivial-solution guess falls back to the cold solve. Measured on a 10-component RKS mixture at 1000 kPa: bubble T **17.2 µs cold → 2.6 µs** from an exact neighbor, but **12.6 µs** from a 0.05–0.5 K / 0.2–5 % guess, and dew T 12.6 → 12.1 µs — the incipient composition still converges linearly, so the simultaneous Newton is what would make realistic warm starts pay (it shipped in `0.19.0`, above). No existing signature changed.

`0.17.0` — the **saturation-temperature release**. `flash::bubble::bubble_temperature` and `flash::dew::dew_temperature` now solve by **Newton on 1/T** with the exact `∂ln Kᵢ/∂T` of `k_values_with_derivs`, updating the incipient composition by successive substitution each step; the previous solver (bisection over full saturation-pressure solves) remains as the automatic fallback for model pairs without `∂ln K/∂T` (virial vapor, Chao–Seader / Grayson–Streed / Braun K10 liquids), for pure components and azeotropes (which look like the trivial `K ≡ 1` solution), and for any Newton failure. Same answers, measured at 2000 kPa on RKS alkanes: bubble T **483 µs → 4.2 µs** (N = 2) and **927 µs → 10.0 µs** (N = 8); dew T **7.15 ms → 7.3 µs** and **21.7 ms → 11.4 µs**. No signature changed. **Fix:** `flash::adiabatic::flash_adiabatic` could return `Ok` with a wrong temperature (385.67 K for a 432.11 K state on a 10-component RKS mixture) by warm-starting from a single-phase result's K-values; `flash_isothermal_warm` now re-seeds from Wilson when a warm K gives no Rachford–Rice root, warm starts are carried only from two-phase results, and a collapsed bracket with a large enthalpy residual is an error. `0.17.1` fixes two silent wrong answers found by checking the solvers against the phase envelope: `bubble_pressure` could return the trivial solution `K ≡ 1` as a result (methane/n-pentane at 350 K: 27 479 kPa for a 12 386 kPa bubble point) and now rejects it, recovers via the Newton bubble temperature, or returns `NoConvergence` near the critical point; and `trace_envelope` now seeds from a converged bubble point and orients its continuation, so it traces the closed envelope (bubble branch → critical point → dew branch) from any low starting pressure. Built against the Python 3.11 stable ABI (`abi3-py311`); the workspace MSRV is unchanged at 1.85.

`0.16.0` — the **γ-φ heat-capacity release** (Milestone 12.6, the last downstream-gap item of the derivative release, opened by a downstream staged-separation (distillation) consumer). **`flash::phase_cp`** is the SystemSpec-level heat capacity next to `phase_enthalpy_entropy`: cubic phases as before, ideal-gas vapor `Σy Cp°`, and the **γ-φ liquid** `Σx Cp° − Σx d(ΔH_vap)/dT + Cpᴱ` — the exact temperature derivative of the shipped γ-φ enthalpy, asserted against it for every supported model pair. Underneath: **`saturation::psat_generic`** makes every saturation correlation (Antoine, Riedel, Müller, RPM, Polynomial) generic over `num_dual`, so `d_psat_dt` is now analytic for every model (it was a central difference for the corresponding-states fits), with new `d2_psat_dt2` and `condensation_cp`; and **`activity::excess_cp`** differentiates each activity model's *own* Hᴱ convention. `System.phase_cp` on the Python side routes through the new dispatch (a γ-φ system no longer errors). No other API changed.

`0.15.0` — the **petroleum and refinery release** (Milestones 19 + 20). **`vle_thermo::refinery`** (M20): Lee–Kesler departure (pure + mixture, validated by thermodynamic identities), Peneloux volume translation, `LiquidModel::{GraysonStreed, BraunK10}` with their (T, P)-constant parts cached, `flash::free_water::flash_free_water` (the water-decant flash — the industry approximation, not a three-liquid stability search), and a closed-form Maxwell–Bonnell inversion; the legacy `ChaoSeader` path was found to carry the Grayson–Streed 1963 table without γ and is kept as is, documented. `Component` gains `watson_k`. And **`vle_thermo::petroleum`** (M19) — petroleum
characterization, the layer that lets the engine run on crude oil. A
distillation curve plus a gravity becomes a `Vec<Component>`: D86 ↔ TBP ↔ D2887
(SimDist) ↔ EFV interconversion (Riazi–Daubert power laws and the API
difference procedures 3A1.1 / 3A3.1 / 3A3.2), cutting a TBP curve into N
pseudocomponents by volume / boiling range / product boundary, four
critical-property correlation families (Riazi–Daubert 1980, API 1987,
Kesler–Lee, Twu) plus Lee–Kesler ω and four Zc correlations, Kesler–Lee
ideal-gas Cp° emitted straight into `Component::cp_coeffs`, and Maxwell–Bonnell
vapor pressure. The design constraint was that a pseudocomponent must be an
*ordinary* `Component`, so nothing in `flash`, `mixture` or `energy` needs a
special case. Interconversions are validated against Riazi (2005) Examples
3.2–3.5 and two API *Technical Data Book* worked examples; the property
correlations against measured Tc/Pc/ω/M for ten pure hydrocarbons. One
documented gap: the Kesler–Lee `CF` naphthene correction is not implemented
(measured cost up to 15.9 % on ring compounds' Cp°). Learning guide, with every
correlation written out in its published units:
[`docs/en/petroleum/`](https://github.com/miguelju/vle/blob/main/docs/en/petroleum/README.md).

`0.14.0` — the mixture core became **N-scalable**. Classical mixing with
no binary interaction parameters (the normal state of a set of petroleum
pseudocomponents) now takes an **O(N)** path instead of the unconditional
O(N²) double loop, because `Aᵢⱼ = √Aᵢ·√Aⱼ` factorizes and the whole quadratic
form collapses to `A = (Σxᵢ√Aᵢ)²`. A sparse correction covers the handful of
real non-zero pairs in `O(N + nnz)` via the new **`mixture::KijIndex`**, which
`mixture::TpCache` scans once and reuses. The same collapse makes the analytic
composition Jacobian a sum of rank-1 terms, so the new
**`mixture::d_ln_phi_d_n_apply`** computes `J·v` in **O(N) without forming the
N×N block**. Wong-Sandler's own quadratic collapses too, by a different
identity — its cross term is a sum, not a product. And a new
**`mixture::MixtureWorkspace`** with `ln_phi_mix_cached_ws_into` makes a
composition sweep at fixed `(T, P)` **allocation-free** after its first
evaluation. Measured at N = 300: `ln_phi_mix` 60.74 µs → 1.978 µs (**30.7×**),
the Jacobian 216.7 µs → 4.297 µs (**50.4×**), and a further **1.23×** on the
cached path from the workspace — growth linear where the old path was
quadratic. No existing signature changed.

`0.13.0` is a **`vle-steam` release** — the thermo engine itself is unchanged.
The sibling steam crate gained **transport properties** (viscosity IAPWS
R12-08, thermal conductivity R15-11 with the critical enhancement, surface
tension R1-76(2014), plus derived Prandtl / kinematic viscosity / thermal
diffusivity) and an **IF97 performance pass**: a power-table series evaluation
making every forward region ~3.3× faster, a safeguarded-Newton region-3 density
solve (−90 %), and region-2 backward `T(p,s)` (−87.5 % on `ps_vapor`). See
[`vle-steam`](https://crates.io/crates/vle-steam).

`0.12.0` is a **performance release**: the flash layer gained **allocation-free `*_into`
kernels** — `mixture::ln_phi_mix_into`, `mixture::ln_phi_mix_min_gibbs_into`
(both cubic roots from one shared mixture state), and
`flash::ln_k_values_into` (equilibrium ratios in **log** form, which is what
the models produce natively). The value-returning `ln_phi_mix` / `k_values`
are unchanged and are now defined *in terms of* those, so there is exactly one
implementation of the thermodynamics. Also new: `saturation::ln_poynting_factor`,
`flash::init::wilson_ln_k`, and a `FlashError::InvalidInput` variant for inputs
that are correctly shaped but numerically unusable (non-finite or negative
`zᵢ`, non-positive `Kᵢ`, non-positive tolerance). Measured effect on the
isothermal flash: −24…−28 %; on tangent-plane stability: −44…−51 % (cumulative
across both parts of the audit response). Details in
[`OPTIMIZATION_PLAN_PART1.md`](https://github.com/miguelju/vle/blob/main/docs/plans/engine/OPTIMIZATION_PLAN_PART1.md).

The mixture core followed: **`mixture::TpCache`** holds the composition-independent
half of an evaluation (every component's α, Aᵢ, Bᵢ and their roots) so a caller
sweeping composition at fixed `(T, P)` — any flash — builds it once and calls
`ln_phi_mix_cached_into` / `ln_phi_mix_min_gibbs_cached_into` per composition.
**`activity::ActivityTpCache`** does the same for Wilson's Λᵢⱼ and NRTL's
τᵢⱼ/Gᵢⱼ (NRTL's `ln_gamma_all` drops from O(N³) `exp` calls to O(N²)), and the
virial path gains flat row-major `b_mix_matrix_flat` +
`ln_phi_mix_virial_flat_into`. Cumulative measured effect: isothermal flash
−24…−28 %, tangent-plane stability −44…−51 %. Details in
[`OPTIMIZATION_PLAN_PART2.md`](https://github.com/miguelju/vle/blob/main/docs/plans/engine/OPTIMIZATION_PLAN_PART2.md).

`0.11.0` added the **NRTL** activity model (analytic ∂lnγ/∂T, excess enthalpy
via dual-number AD) and the ammonia component (Milestone 14). `0.10.0` added **IAPWS-IF97 steam
tables** via the new sibling crate [`vle-steam`](https://crates.io/crates/vle-steam),
re-exported here as `vle_thermo::steam` behind the optional `steam` feature
(on by default in the Python wheel). `0.9.1` fixed a ~1% Wong-Sandler
departure-enthalpy inconsistency (`energy::h_departure_rt_mix` dropped the
T-dependence of the WS co-volume; the Gibbs–Helmholtz identity now holds to
machine precision for every mixing rule). `0.9.0` added **exact temperature /
pressure derivatives** of fugacity and K-values (`mixture::d_ln_phi_d_t` /
`d_ln_phi_d_p`, `flash::k_values_with_derivs`, dual-number AD), **real-mixture
`energy::phase_cp`** and **`partial_molar_enthalpy`**, and an optional
bundled component database (the `component-db` feature — see below), with
one deliberate breaking change: the T/P-generic core signatures
(`mixture::mixture_params` and friends now take `t: D, p: D`). As set out under
**Status**, the `0.` is about API stability: semver guarantees begin at 1.0, so
pin a minor version if a breaking `match` or signature change would cost you.

See the [roadmap](https://github.com/miguelju/vle/blob/main/ROADMAP.md) for
what's shipped vs. planned, and the
[modernization plan](https://github.com/miguelju/vle/blob/main/docs/plans/MODERNIZATION_PLAN.md)
for the phase-by-phase technical detail.

## Install

```toml
[dependencies]
vle-thermo = "0.21"
```

Or with `cargo add`:

```sh
cargo add vle-thermo
```

The crate is `no-pyo3` by default — PyO3 bindings are gated behind the optional
`python` feature and are only needed when maturin builds the Python wheel.

Opt into the bundled 25-compound property database with the `component-db`
feature (`cargo add vle-thermo --features component-db`), which adds
`vle_thermo::db::component(name)` / `available()` for name-based lookups
(pulls only `serde` + `serde_json`; off by default).

## Quick look

Compute the vapour-phase compressibility factor of methane with Peng-Robinson.
All numerical kernels use the canonical internal units below (K, kPa):

```rust
use vle_thermo::eos::{z_factor, PhaseId};
use vle_thermo::{Component, CubicEos};

let methane = Component {
    name: "methane".into(),
    tc: 190.564, // K
    pc: 4599.0,  // kPa
    omega: 0.0115,
    ..Component::default()
};

// Vapour root at 200 K, 5000 kPa
let z = z_factor(CubicEos::PR1976, 200.0, 5000.0, &methane, PhaseId::Vapor)
    .expect("Z-factor converges");
println!("Z_vapor = {z:.4}"); // ≈ 0.5234
```

Full API docs: <https://docs.rs/vle-thermo>.

## Units

Numerical kernels use the thesis's canonical internal units:

| Quantity      | Unit             |
|---------------|------------------|
| Temperature   | K (absolute)     |
| Pressure      | kPa (absolute)   |
| Molar energy  | kJ/kmol          |
| Molar entropy | kJ/(kmol·K)      |
| Molar volume  | cm³/mol          |
| Amount        | kmol             |

For user-facing input/output in arbitrary units (including gauge pressure, °C,
°F, psi, barg, mmHg, etc.) see the companion crate
[`vle-units`](https://crates.io/crates/vle-units).

## Origin

Based on the thesis *"Desarrollo de un Programa Computacional para el Cálculo
del Equilibrio Líquido Vapor de Mezclas Multicomponentes bajo el Ambiente
Windows"* (Jackson & Mendible, Universidad Simón Bolívar, 1999), with
additional models from Da Silva & Báez (1989). See the
[research paper](https://github.com/miguelju/vle/tree/main/docs/en/research-paper)
(English translation) for the algorithms and their academic references.

## License

MIT. See [LICENSE](https://github.com/miguelju/vle/blob/main/LICENSE).
