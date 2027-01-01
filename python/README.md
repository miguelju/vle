# vle-thermo

Vapor-liquid equilibrium (VLE) thermodynamic calculator with a Rust computation
engine and a Python interface.

[![PyPI](https://img.shields.io/pypi/v/vle-thermo.svg)](https://pypi.org/project/vle-thermo/)
[![Python](https://img.shields.io/pypi/pyversions/vle-thermo.svg)](https://pypi.org/project/vle-thermo/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/miguelju/vle/blob/main/LICENSE)

A modern Rust + Python port of two legacy thermodynamic codebases (VB6 ~15,000
lines + Pascal ~2,500 lines). The Rust core (`vle-thermo` crate) does the
computation; this Python package wraps it for interactive use in scripts and
Jupyter notebooks.

## Install

```sh
pip install vle-thermo
```

Optional extras:

```sh
pip install "vle-thermo[plot]"   # adds matplotlib
pip install "vle-thermo[db]"     # adds `thermo` for extended component-database seeding
pip install "vle-thermo[dev]"    # adds pytest, maturin
```

The distribution name on PyPI is **`vle-thermo`**, but the import name is
**`vle`** (following the common distribution-vs-import split, like
`Pillow` → `import PIL` or `python-dateutil` → `import dateutil`):

```python
import vle
```

## Status

**The model surface is complete and validated.** Flash algorithms (isothermal,
bubble/dew *T* and *P*, adiabatic *PH*, phase-envelope continuation through the
critical point), 22 cubic equations of state, 6 activity models (NRTL, Wilson,
van Laar, Margules, Scatchard-Hildebrand, Ideal), 11 mixing rules, tangent-plane
stability analysis, and the mixture critical point
all run through the Rust engine — with exact analytic and dual-number
derivatives throughout — exposed via a unit-aware Python facade (`vle.System`)
and a vectorized numpy **batch API** that releases the GIL (a 200 000-point
isothermal flash sweep runs in ~60 ms). kij/Aij parameter regression is available
as the lower-level `vle._engine.fit_kij_py` / `fit_aij_py`. The bundled component database (25
compounds with ideal-gas Cp°/R coefficients), IAPWS-IF97 steam tables, CLI and
units layer round it out. 612 Python tests and 569 Rust tests back it, and the
numbers are checked against the published Chapter IV tables of the thesis this
engine derives from — 21 executable notebooks reproduce them.

**What `0.x` means here.** It describes the **API**, not the numerics. The
Python surface has been stable across the last several releases, and the
underlying Rust crate still reserves the right to change shape before 1.0. The
numerical core is settled.

`0.21.1` is a **correctness release** too: three transcription errors inherited from the legacy code are fixed, found by comparing with the original 1989 program. The van der Waals-Adachi EOS (`VdWAda1984`) gave saturation pressures 4–19 % low; the COSTALD liquid volume (`VolumeModel.Thomson`) was slightly high close to the critical point (0.3 % at Tr = 0.98); and `mixing_rule="2vdw"` gave wrong fugacities when `kij` is not symmetric. Three gaps found the same way are closed. `enthalpy_entropy`, `phase_cp` and `stage_thermo` of an activity-model or ideal-solution liquid now include the real-vapor and Poynting terms its K-values use; with a cubic vapor the heat of vaporization had been too high (benzene: 3 % at 0.9 bar, 23 % at 9.7 bar). `bubble_pressure` and `dew_pressure` now answer up to the critical point. The k₁₂ fit no longer stops where those solves used to fail. The bundled database now holds the 14 CO₂/n-butane points of thesis Table 4.11; it had ten points that are not in that table. To correct an existing database, run `vle-db seed --source chapter4` again.

`0.21.0` was a **correctness release**: some results change, and some systems that used to build now raise. `flash_pt` no longer returns "single phase" for azeotropic mixtures that are two-phase (ethane/CO₂ 50/50 failed at most of its two-phase points; 705 wrong answers on a 132 000-point sweep of eleven binaries, now 0), and it finds cold liquid–liquid splits such as CO₂/n-butane. In a liquid–liquid result `y` is the phase with the larger molar volume and `beta` its mole fraction. Cost: a two-component liquid flash near the bubble point takes 5.2 µs instead of 2.9 µs, the benchmarked adiabatic flash 16.3 µs instead of 12.9 µs. Through `0.20.1`, check a surprising single-phase answer with `System.stability`.

**Wrong numbers fixed** — the liquid entropy of activity-model and ideal-solution systems (it depended on pressure; H and Cp were right), `phase_cp` and every temperature derivative with the OL-family EOS (Cp up to 23 % low), and `VdWVald1989`, which ignored the critical compressibility. `flash_ph` now solves a pure fluid between its bubble and dew enthalpy. `Component` gains `prsv_k1`, `m_polar`, `n_polar` and `g_polar`. **Behaviour change:** `System(...)` raises `ValueError` when a model lacks a parameter it needs (`aij`, `alpha`, a liquid volume for Wilson, δ for Scatchard–Hildebrand, the constants of `RKSmn1980`, `PRMmn1989`, `RKSATmn1995` and `PRATmng1997`), when Margules gets other than two components, and when `kij` is not symmetric (except with `"2vdw"`); the property methods reject compositions that do not sum to 1.

`0.20.1` was a **performance fix** for `0.20.0`: `flash_pt` over a whole P–T phase map was 1.2–2.2× slower than on `0.19.0` when one component made up more than about 74 % of the feed (a 96 × 64 map of a 75 %-methane five-component mixture: 99 ms → 220 ms). The stability test behind single-phase answers now stops a trial phase that is converging back onto the feed; that map is back at 99 ms, `System.stability` on a stable feed is about 3.5× faster, and answers are unchanged except that some near-critical points that raised "did not converge" now return their single-phase answer. `critical_point` keeps the cost of the root checks added in `0.20.0` (about 34 µs on a binary, 6 µs before).

`0.20.0` is the **solver-completion release**. Faster, same answers: `System.bubble_pressure` / `dew_pressure` (Newton on ln P — 53–372 µs → 5–8 µs and 11–24 µs → 4–6 µs on the benchmarked alkane mixtures), kij regression on four points (2.4 ms → 192 µs), and `System.stage_thermo` (25–43 % up to 40 components). Correctness: `flash_pt` now finds liquid–liquid splits whose second phase is a mixture (wrong single-phase answers on two water/hydrocarbon sweeps 32 → 0 and 87 → 1), at a measured cost — the benchmarked adiabatic flash is 55 % slower; it never returns two identical phases; and a cold γ-φ flash checks the activity model before answering "single phase". `System.critical_point` no longer returns a non-physical root (85 % methane / n-pentane used to give 10.9 K and −142 543 kPa): it now raises `RuntimeError` when a mixture has no physical critical point on the model, and costs 2–6× more per call. **Behaviour change:** with an EOS for both phases, the `beta` of a single-phase `FlashResult` (0 = liquid, 1 = vapor) now follows the feed's density; near the critical locus the old label was noise, and above the critical point the new one is a convention. **Input validation (behaviour change):** the flash and saturation methods now raise `ValueError` for a composition that does not sum to 1 within 1e-6 or has a negative entry, and for a temperature or pressure that is not positive after unit conversion — a feed summing to 1.2 used to come back as a two-phase result, and T = −5 K as a single-phase one. Normalize compositions before calling. `System.critical_point` with `eos="vdw"` returns a result instead of raising a `PanicException`. `vle.steam`: water just above 623.15 K near 100 MPa no longer returns NaN. No signature changed.

`0.19.0` is the **optimization release**. New: `System.stage_thermo(t, p, x, y)` returns K-values, ∂ln K/∂T, and the enthalpy (**kJ/kmol**) and heat capacity (**kJ/(kmol·K)**) of both phases in one call — for a cubic liquid and vapor it is 4.5–4.8× faster than the five separate calls and returns the same numbers (other model pairs are assembled from those calls, same answers, no speed-up) — and `System.k_values_with_t_derivs` skips the pressure derivative (−32 %). Faster, same answers: `System.enthalpy_entropy` on a cubic phase (−50 %), the adiabatic flash (−19 % on the benchmarked binary), bubble/dew temperatures (27–28 % cold, 43 % from a realistic warm start on 10 components), `System.phase_envelope` (1.8× for a binary, 3.7× for 10 components), parallel `_batch` calls (24–32 %), and `mixture_d_ln_phi_d_n` for Wong-Sandler / Huron-Vidal / MHV (2.5× at 4 components, 4.2× at 50). **Fix:** `System.flash_pt` no longer misses liquid–liquid splits — on PR water/hydrocarbon it used to return a wrong single-phase answer at 42 % of a T–P grid, now 0.2 %; hydrocarbon answers are unchanged. The check costs a vapor single-phase flash exit +0.22–0.45 µs. **Behaviour change:** `System.stability` raises `NoConvergence` when its trials are cut off before a verdict instead of answering stable, and its `max_iter` default is now 1 000 (was 100).

`0.18.0` adds warm starts to `System.bubble_temperature` / `dew_temperature` (`t_guess=`, `k_guess=`) and `bubble_pressure` / `dew_pressure` (`p_guess=`, `k_guess=`): pass a nearby answer — the previous stage of a column, the neighboring point of a sweep — and get the same result as without it, sooner when the guess is very close (6.7× from an exact neighbor on 10 components, ≈ 25 % from a typical guess). Unit strings work for the guess; an unusable guess quietly falls back to the cold solve.

`0.17.0` is the **saturation-temperature release**, and it **requires Python 3.11+** (3.10 reached end of life on 2026-10-01; wheels are now tagged `cp311-abi3`, and the `tomli` dependency is gone). `System.bubble_temperature` / `System.dew_temperature` (and their `_batch` forms) return the same answers 100–1900× faster at the engine level: the engine now solves for the temperature by Newton on 1/T with the exact `∂ln K/∂T`, keeping the old bisection solver only as an automatic fallback. Nothing changed shape. **Fix:** `System.flash_ph` could return a wrong temperature without raising (385.67 K for a 432.11 K state on a 10-component mixture); it now recovers the right one, and raises instead of returning when the enthalpy cannot be matched. `0.17.1` fixes `System.bubble_pressure` returning a meaningless pressure for some mixtures with a light component (methane/n-pentane at 350 K gave 27 479 kPa; the bubble point is 12 386 kPa) and `System.phase_envelope`, which failed from its default `p_start` for pairs like n-butane/n-heptane and never traced the dew branch; it now returns the closed envelope.
`0.16.0` is the **γ-φ heat-capacity release** (Milestone 12.6): `System.phase_cp` now works for cubic, activity-model and ideal-solution liquids and for cubic and ideal-gas vapors (a virial vapor and the Chao–Seader-family liquids raise `ValueError`) — a γ-φ (activity-model) liquid returns the exact temperature derivative of `System.enthalpy_entropy`'s H (ideal-gas Cp° minus the derivative of the Clausius–Clapeyron condensation enthalpy plus the excess Cpᴱ of the activity model's own Hᴱ convention) and an ideal-gas vapor returns Σy·Cp°, where before it raised "needs a cubic model on that phase". Under the hood every saturation correlation became dual-number generic, so `dPsat/dT` is analytic for all of them. Nothing else changed shape.
`0.15.0` is the **petroleum and refinery release** (Milestones 19 + 20): `vle.petroleum` turns a crude assay into pseudocomponents; `vle.refinery` and seven new `System` methods add the free-water decant flash, Grayson–Streed / Braun K10 K-values (`liquid_model="grayson_streed"` / `"bk10"`), Lee–Kesler enthalpy and Peneloux volume translation. `Component` gains `solubility_param`, `watson_k`, `zra`. Nothing existing changed shape.
`0.14.0` was an **engine performance release** — the Python API is unchanged.
The mixture core now scales **linearly** with component count instead of
quadratically: classical mixing with no binary interaction parameters takes an
O(N) path, a sparse correction covers the handful of real non-zero pairs, the
composition Jacobian can be applied without being formed, and a composition
sweep at fixed (T, P) is allocation-free after its first evaluation. Measured
at 300 components: partial fugacity coefficients **30.7×** faster, the
composition Jacobian **50.4×**. Nothing you call from Python changed name or
shape — flash and stability simply get faster, most visibly on large mixtures.
`0.13.0` adds **transport properties to `vle.steam`** — dynamic viscosity
(IAPWS R12-08), thermal conductivity (R15-11, critical enhancement included)
and surface tension (R1-76(2014)), in the IF97-based *industrial* form these
releases define for exactly this case. New module functions
`steam.viscosity(T, P)`, `steam.thermal_conductivity(T, P)` and
`steam.surface_tension(T)`; new `steam.transport(T, P)` batch kernel returning
`mu`, `k`, `pr`, `nu`, `alpha`; new `mu`/`k`/`pr`/`nu`/`alpha` attributes on
`steam.Water`, and `mu_f`/`mu_g`, `k_f`/`k_g`, `sigma` on the saturation row.
Transport is a **per-phase** quantity, never quality-averaged: inside the
dome the module functions raise `ValueError` and the `steam.Water` attributes
read `nan`, so take the phase you mean off the saturation row. The same
release makes the underlying IF97 surface
substantially faster (every forward region ~3.3×, region-3 density −90 %,
region-2 backward `T(p,s)` −87.5 %); no existing API changed.
`0.12.0` is a **performance release** — the isothermal flash is 24–28 % faster
and the tangent-plane stability test 44–51 % faster (measured across 2–8
components), with no change to the Python API: the composition-independent
half of every K-value evaluation is now computed once per state point rather
than on every iteration. One behavioural change worth knowing: a numerically
invalid argument (a non-finite or negative mole fraction, a non-positive
K-value, a non-positive tolerance) now raises `ValueError` instead of
surfacing as a mysterious non-convergence. `0.11.0` adds the **NRTL** activity model (`activity="nrtl"`, general
multicomponent, with analytic ∂lnγ/∂T and excess enthalpy via dual-number
AD) and **ammonia** to the database — the liquid model for aqueous-associating
mixtures such as ammonia–water. `0.10.0` adds **`vle.steam`** — IAPWS-IF97
industrial steam tables ("VLE for water only"): `steam.Water(T=…, P=…)` /
`(P=…, h=…)` … state queries, saturation-table rows, and a batch numpy API,
with pint/gauge-pressure inputs. `0.9.1` fixed a ~1% Wong-Sandler departure-enthalpy inconsistency
(residual enthalpy/entropy with the `"wong-sandler"` mixing rule now
satisfies the Gibbs–Helmholtz identity to machine precision).
`0.9.0` added **exact temperature/pressure derivatives** of fugacity and
K-values (`System.d_ln_phi_d_t`, `k_values_with_derivs`, dual-number AD),
**real-mixture heat capacity** (`System.phase_cp`) and **partial molar
enthalpy** (`System.partial_molar_enthalpy`) — the properties a downstream
staged-separation library needs. As set out under **Status**, the `0.` is about
API stability rather than numerical maturity: semver guarantees begin at 1.0.

See the [roadmap](https://github.com/miguelju/vle/blob/main/ROADMAP.md) for
what's shipped vs. planned.

## Quick start

Build a system from component names and a model choice, then run flash and
saturation calculations. Inputs and outputs are unit-aware (`vle.units`):

```python
import vle
from vle.units import Q_

# n-heptane / n-butane with Redlich-Kwong-Soave (Chapter IV, Table 4.10)
sys = vle.System(["n-heptane", "n-butane"], eos="rks")

# Isothermal (PT) flash at 300 K, 100 kPa, equimolar feed
res = sys.flash_pt(Q_(300, "K"), Q_(100, "kPa"), z=[0.5, 0.5])
print(res.beta)   # vapor fraction ≈ 0.197
print(res.x)      # liquid composition (list of mole fractions)
print(res.y)      # vapor composition

# Bubble-point pressure of an equimolar liquid at 300 K
bub = sys.bubble_pressure([0.5, 0.5], Q_(300, "K"))
print(bub.value)  # ≈ 127.8 kPa
```

`System` also exposes `dew_pressure`, `bubble_temperature`, `dew_temperature`
(all four saturation methods accept a warm-start guess: `t_guess=` / `p_guess=`
and `k_guess=`), `flash_ph` (adiabatic), `critical_point`, `phase_envelope`, `stability`,
`k_values`, `ln_phi`, `z_factor`, `enthalpy_entropy`, `phase_cp`,
`partial_molar_enthalpy`, the exact derivatives (`d_ln_phi_d_t`, `d_ln_phi_d_p`,
`k_values_with_derivs`, `k_values_with_t_derivs`), and `stage_thermo`.
`System.from_arrays` builds a system from critical constants instead of names.
`vle.components` searches the bundled compounds (no `vle-db init` needed), and
`vle.plots` draws Pxy, Txy and phase-envelope diagrams (`[plot]` extra).

### Crude oil, where there are no component names

`vle.petroleum` turns a distillation curve and a gravity into pseudocomponents
that behave like any other component:

```python
from vle.petroleum import Assay

assay = Assay(
    fractions=[0.0, 0.1, 0.3, 0.5, 0.7, 0.9, 0.95],       # volume fraction
    temperatures=[310.0, 380.0, 460.0, 540.0, 620.0, 730.0, 790.0],  # K, TBP
    basis="tbp",
    api_gravity=35.0,
)

cuts = assay.cuts(n=5)
print(round(cuts[0]["tb"], 1), round(cuts[0]["tc"], 1))   # 370.1 557.1  (K)
print(round(assay.watson_k(), 2))                          # 11.4 -- naphthenic

# ... and straight into a flash, with no special casing anywhere
system, z = assay.to_system(n=30, eos="PR")
res = system.flash_pt(500.0, 200.0, z)
print(round(res.beta, 3))                                  # 0.426
```

Cut at explicit product boundaries instead (`assay.cuts(boundaries=["175 degC",
"340 degC"])`) to reproduce a refinery's own naphtha/kerosene/diesel split.
Full background — the four distillation bases, the Watson factor, every
correlation with its published units and accuracy — is in the
[petroleum learning guide](https://github.com/miguelju/vle/blob/main/docs/en/petroleum/README.md).

### Vectorized numpy batch API

The PT flash, the four bubble/dew solvers, `z_factor`, `ln_phi` and
`enthalpy_entropy` each have a `_batch` sibling that takes numpy arrays and
releases the GIL, running the sweep in parallel across cores:

```python
import numpy as np
import vle
from vle.units import Q_

sys = vle.System(["n-heptane", "n-butane"], eos="rks")

ts = Q_(np.linspace(280.0, 320.0, 5), "K")
ps = Q_(np.full(5, 100.0), "kPa")

batch = sys.flash_pt_batch(ts, ps, z=[0.5, 0.5])
print(batch.beta)        # vapor fraction at each (T, P)
print(batch.converged)   # per-point convergence flags
```

## Component database & units

```sh
# Initialize the bundled component database (SQLite) and seed with the 25
# bundled compounds (15 Chapter IV + 9 distillation/absorber additions + ammonia).
vle-db init
vle-db seed --source chapter4

# Browse and inspect
vle-db list
vle-db show methane
vle-db validate chapter4
```

```python
from vle.db import list_components, get_component

for c in list_components():
    print(c.name, c.tc, c.pc, c.w)  # w = acentric factor

methane = get_component("methane")
```

Unit-aware input/output (gauge pressure, °C, °F, psi, barg, mmHg, …):

```python
from vle.units import ureg, Q_

T = Q_(25, "degC")                # 298.15 K internally
P = Q_(3.5, "bar").to("kPa")      # 350 kPa
```

## Features

- **22+ cubic equations of state** — Peng-Robinson, RKS, van der Waals,
  Schmidt-Wenzel, Patel-Teja, and more
- **6 activity coefficient models** — NRTL, Wilson, van Laar, Margules,
  Scatchard-Hildebrand, Ideal
- **11 mixing rules** — Classical (IVDW, IIVDW), Wong-Sandler, Huron-Vidal,
  MHV1/MHV2
- **6 saturation pressure correlations** — Antoine, Riedel, Müller, RPM, polynomial, Maxwell
- **6 flash calculation types** — bubble/dew point (T/P), isothermal
  (Rachford-Rice), adiabatic
- **Parameter regression** — kij (binary interaction) and Aij (activity
  model), via `vle._engine.fit_kij_py` / `fit_aij_py`
- **Steam tables** (`vle.steam`) — IAPWS-IF97 states, saturation rows,
  transport properties, batch numpy API
- **Petroleum characterization** (`vle.petroleum`, 0.15.0) — a crude assay
  into pseudocomponents: D86 ↔ TBP ↔ D2887 ↔ EFV curve interconversion, TBP
  cutting by volume / boiling range / product boundary, four critical-property
  correlation families from boiling point and gravity, Kesler–Lee ideal-gas Cp°
  and Maxwell–Bonnell vapor pressure
- **Refinery thermodynamics** (`vle.refinery` + `System` methods, 0.15.0) —
  free-water (decant) flash for steam-stripped feeds, Grayson–Streed and
  Braun K10 K-value methods, Lee–Kesler enthalpy departure, Peneloux volume
  translation

## Use it in Jupyter

A curated set of notebooks reproducing Chapter IV of the source thesis ships
alongside the project at
<https://github.com/miguelju/vle/tree/main/notebooks>. To run them in your own
environment:

```sh
pip install "vle-thermo[plot]" jupyterlab
git clone https://github.com/miguelju/vle.git
cd vle/notebooks
jupyter lab
```

See [`distribution/NOTEBOOKS.md`](https://github.com/miguelju/vle/blob/main/distribution/NOTEBOOKS.md)
for the full host-agnostic guide and
[`distribution/README.md`](https://github.com/miguelju/vle/blob/main/distribution/README.md)
for the notebook, Swift, Kotlin and WebAssembly channels
([`deploy/README.md`](https://github.com/miguelju/vle/blob/main/deploy/README.md)
covers the PyPI and crates.io publishing side).

## How the Python package wraps Rust — `maturin` + `PyO3`

This project is partly educational, so it's worth explaining the build glue
in detail. Two tools split the work:

- **[PyO3](https://pyo3.rs)** is a Rust crate that handles the FFI bridge **at
  runtime**. You annotate Rust functions with `#[pyfunction]` and Rust types
  with `#[pyclass]`, and PyO3's procedural macros generate all the CPython C-API
  calls — argument unpacking, type conversion (Python `dict` ↔ Rust `HashMap`,
  Python `list` ↔ Rust `Vec`, etc.), GIL acquisition, and turning a
  `Result::Err(...)` into a Python `raise`.

- **[maturin](https://www.maturin.rs)** is a build tool that packages a
  PyO3-using Rust crate into a Python wheel **at build time**. PyO3 produces a
  Rust crate that *can be* a Python extension; maturin does the work of
  actually shipping it as one.

**What "FFI" means in "FFI bridge".** *FFI* stands for **Foreign Function
Interface** — the conventions and machinery that let code in one language
call functions written in another. Each language runtime has its own ideas
about how arguments are passed, how strings are laid out in memory, how
errors propagate, and how memory ownership works; you can't just call a
Rust function from Python directly any more than you can plug a US power
cord into a UK outlet. The universal adapter in practice is the **C ABI**
(Application Binary Interface): C compilers all agree on how arguments are
placed in registers and on the stack, how function names appear in the
symbol table, and how stack frames are laid out. Any language that can
produce C-compatible function signatures (Rust, Go, Zig, Swift) can be
called by any language that can call C (Python, Ruby, Lua, JavaScript via
N-API). PyO3 sits exactly on top of that contract: its macros generate
C-ABI functions from your Rust code, give them CPython-shaped signatures
(taking `PyObject*` arguments, returning `PyObject*`), and export the
`PyInit_<modulename>` symbol CPython's import loader looks for. That's the
"runtime" part of "runtime FFI bridge" — code that runs on **every call**
into the extension module to convert Python values into Rust values, drive
the Rust implementation, and convert the result back. (The build-time
counterpart — turning the cdylib into an importable `.so` and a
`pip`-installable wheel — is the part maturin handles.)

### Why this stack (vs. the alternatives)

The numerical kernel needs to be fast — Python alone isn't — but Python is
where the user lives (Jupyter, scripts, the data-science ecosystem). So we
needed something that:

1. Ships as a normal `pip install` (no separate Rust toolchain for the end user).
2. Works on every OS Python supports (Linux x86_64/aarch64, macOS arm64,
   Windows).
3. Marshals types automatically across the boundary.
4. Bridges error handling (Rust `Result` → Python exception).

The realistic alternatives:

- **`setuptools-rust`** — works, but predates `pyproject.toml` and requires a
  `setup.py` shim. More moving parts.
- **A hand-rolled `setup.py` + cargo invocation** — possible, fragile,
  reinvents wheel-packaging logic.
- **`cffi`** — only handles C-style FFI, not the higher-level PyO3 ergonomics
  (typed Python classes, automatic GIL handling, exception bridging).

`maturin` is the build tool the PyO3 maintainers built and recommend — it's
specifically aware of PyO3's abi3 mode, the wheel ABI tags, and the
cross-compilation gotchas. The full build configuration is one TOML block.

### What maturin actually does

A Python "native extension module" is a shared library — `.so` on Linux,
`.dylib` on macOS, `.pyd` on Windows — that CPython's `import` machinery can
`dlopen` and find a `PyInit_<modulename>` symbol in. To produce one from a
PyO3 Rust crate, maturin runs the following pipeline:

1. **Compile** the Rust crate as a `cdylib` (C-compatible dynamic library)
   with PyO3's `#[pymodule]` entry-point function compiled in.
2. **Link** against the right Python ABI. PyO3's `abi3-py311` feature builds
   one wheel that loads on CPython 3.11 through 3.15, and every future
   3.x — instead of one wheel per Python version, you ship one per (OS, arch).
3. **Rename** the resulting `.so` to Python's import convention
   (`_engine.abi3.so` for abi3, `_engine.cpython-311-darwin.so` otherwise).
4. **Pack** that file plus the pure-Python sources into a standards-compliant
   `.whl` (the binary distribution format `pip` understands), with the right
   ABI/platform tags in the filename so `pip` picks the matching wheel for
   the user's machine.
5. **Repeat** (1)–(4) for every (OS, arch) combination in CI — `cibuildwheel`
   calls maturin once per platform, producing the matrix of pre-built wheels
   you see on PyPI.

The end user types `pip install vle-thermo`, pip selects the wheel matching
their platform, and the Rust code lands on their machine **already compiled**.
No Rust toolchain required.

### What that looks like in this repo

```
engine/                       Rust crate
├── Cargo.toml                ├── crate-type = ["cdylib", "rlib"]
│                             └── pyo3 dep, gated behind the "python" feature
└── src/py_bindings.rs        the #[pyfunction] + #[pymodule] glue lives here

python/                       Python package
├── pyproject.toml            [tool.maturin] points at ../engine/Cargo.toml
└── src/vle/                  pure-Python code (vle.db, vle.units, vle.cli, …)
    ├── _engine.abi3.so       ← dropped here by maturin at install time
    └── __init__.py           re-exports from vle._engine + Python helpers
```

The entire build configuration is the `[tool.maturin]` block in
`python/pyproject.toml`:

```toml
[tool.maturin]
manifest-path = "../engine/Cargo.toml"   # which Rust crate to build
features      = ["python"]                # enables PyO3 in engine/Cargo.toml
python-source = "src"                     # vle.py files live in src/vle/
module-name   = "vle._engine"             # the cdylib becomes this module
```

Two commands matter day-to-day:

- **`maturin develop`** — for local development. Builds the Rust crate, drops
  the resulting `.so` into `python/src/vle/`, and installs the Python package
  into the active virtualenv in **editable mode**. Pure-Python edits show up
  immediately; Rust edits need a re-run.
- **`maturin build`** — for distribution. Produces a `.whl` you can
  `pip install` or upload to PyPI.

### Tracing a call across the boundary

To see all of this concretely, follow the `version()` call:

1. **Rust side** — [`engine/src/py_bindings.rs`](https://github.com/miguelju/vle/blob/main/engine/src/py_bindings.rs)
   declares `#[pyfunction] fn version() -> &'static str` and registers it
   inside `#[pymodule] fn _engine(...)`. PyO3's macros expand these into
   CPython-callable C functions plus the `PyInit__engine` symbol the OS
   loader needs.
2. **Build** — `maturin develop` compiles `engine/` into
   `python/src/vle/_engine.abi3.so` with that `PyInit__engine` symbol.
3. **Python side** — `python/src/vle/__init__.py` does `from vle._engine
   import version`. The first time Python imports `vle._engine`, CPython
   `dlopen`s the `.so`, calls `PyInit__engine`, and gets a module object
   with `version` already bound.
4. **Runtime** — `vle.version()` is now a plain Python function call.
   PyO3's generated wrapper acquires the GIL, calls into the Rust
   implementation, converts the returned `&'static str` to a Python `str`,
   and hands it back to the interpreter.

The takeaway: maturin is what makes step 2 a single command. PyO3 is what
makes steps 1, 3, and 4 a handful of attributes instead of hundreds of
lines of hand-written C glue. Together they collapse "ship Rust to Python
users" into a normal Python development workflow.

## Origin

Based on the thesis *"Desarrollo de un Programa Computacional para el Cálculo
del Equilibrio Líquido Vapor de Mezclas Multicomponentes bajo el Ambiente
Windows"* (Jackson & Mendible, Universidad Simón Bolívar, 1999), with
additional models from Da Silva & Báez (1989). See the
[research paper](https://github.com/miguelju/vle/tree/main/docs/en/research-paper)
(English translation) for algorithms, parameters, and their academic references.

## License

MIT. See [LICENSE](https://github.com/miguelju/vle/blob/main/LICENSE).
