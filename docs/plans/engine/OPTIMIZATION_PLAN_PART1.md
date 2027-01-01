# Optimization Plan — Part 1: Flash Calculation Deep-Dive

**Status: complete (2026-07-25).** Executed by Claude Code using Claude Opus 5 (1M context).

Plan of record for the engine's response to **Part 1** of
[`optimizations_audit.md`](optimizations_audit.md), the external performance audit
of the flash layer. Part 2 of that audit (the global package optimization) is
**not** covered here — see [`OPTIMIZATION_AUDIT_HISTORY.md`](OPTIMIZATION_AUDIT_HISTORY.md)
for where it sits and why it matters more than Part 1 does.

This document records three things the audit itself does not contain: a
**measured** baseline, a **second-auditor evaluation** of each recommendation,
and the **result** of executing the accepted ones. Two of the audit's concrete
Part 1 proposals turned out to be measurable regressions on this codebase; both
are documented below and in the code, because a rejected optimization with a
number attached is worth more to a reader than a silent omission.

---

## 1. The measured baseline

Criterion was already wired into this repo (Milestone 8.2 — `engine/Cargo.toml`
dev-dependency, `[[bench]] engine_bench`, `harness = false`). What was missing
was **multicomponent** flash coverage, so the audit's central claim could not be
tested against this engine. `engine/benches/engine_bench.rs` gained a
`flash_multi` group that measures the three layers **separately** at
n = 2, 4, 6, 8, over an n-alkane series (methane → n-octane) at 350 K / 2000 kPa
— a state that is genuinely two-phase at every n, so every size measures the
same kind of work rather than an early single-phase bail-out.

Baseline, Apple Silicon, `lto = "fat"` + `codegen-units = 1`:

| n | `isothermal_n{n}` | `k_values_n{n}` | `rachford_rice_n{n}` | `stability_n{n}` |
|---|---|---|---|---|
| 2 | 3.317 µs | 268.9 ns | 4.12 ns | 7.78 µs |
| 4 | 3.951 µs | 307.2 ns | 37.8 ns | 10.82 µs |
| 6 | 5.006 µs | 350.5 ns | 48.1 ns | 15.97 µs |
| 8 | 5.948 µs | 403.8 ns | 90.3 ns | 10.73 µs |

The flash converges in 7–10 outer iterations at every n, which attributes the
driver's time as:

| n | K-value thermodynamics | Rachford-Rice | orchestration overhead |
|---|---|---|---|
| 2 | **81 %** | 1 % | 18 % |
| 4 | **70 %** | 9 % | 21 % |
| 8 | **68 %** | 15 % | 17 % |

**The audit's headline claim is confirmed by measurement.** Rachford-Rice is
1–15 % of the flash; the surrounding thermodynamics is ~70 %.

It also bounds what Part 1 can deliver. Part 1's own recommendations target the
17–21 % orchestration slice plus whatever can be shaved off the edges of
`k_values`. The 70 % lives inside `mixture_params` → `ln_phi_mix`, which the
audit files under **Part 2** §1/§3/§4. A 2× flash speedup is a Part 2 outcome.

---

## 2. Second-auditor verdict on the nine Part 1 recommendations

| # | Audit recommendation | Verdict | Outcome |
|---|---|---|---|
| 1 | Reusable `FlashWorkspace`, `*_into` kernels | **Executed**, modified | shipped |
| 2 | Keep K in log form end-to-end | **Executed** | shipped |
| 3 | RR preprocessing + safeguards | **Split**: safeguards executed, preprocessing rejected | partly shipped |
| 4 | RR SIMD / 4-way unroll | **Rejected** | not shipped |
| 5 | GDEM trust region | **Executed**, modified | shipped |
| 6 | Full Newton finish | **Deferred** | not shipped |
| 7 | Stability rewrite | **Split**: buffers + numerics executed, multi-seed deferred | partly shipped |
| 8 | `min_gibbs_ln_phi` shares one mixture state | **Executed**, modified | shipped |
| 9 | Analytic envelope Jacobian | **Deferred**, then **executed** 2026-11-01 (§15) | shipped (v0.19.0): 1.8× (n = 2) → 3.7× (n = 10) |

### Where this plan departs from the audit, and why

**§1 — inline width 8, not 16.** The audit proposes
`SmallVec<[f64; 16]>`. The mixture core already standardizes on
`type Buf<D> = SmallVec<[D; 8]>`; introducing a second inline width for no
measured reason is exactly the inconsistency that rots a codebase. A
`FlashWorkspace` is built **once per flash and reused across every outer
iteration**, so a spill at n > 8 costs one allocation amortized over the whole
solve. Width 8 it is.

**§1 — "error strings allocate every iteration" is factually wrong.**
`FlashError::Thermo(e.to_string())` allocates only on the failure path.

**§1 — `FlashWorkspace` stays private.** It is a performance detail, not
something a caller should have to name. `flash_isothermal` builds one per call:
one allocation per flash instead of ~50. When the Rayon batch path wants a
per-worker workspace (Part 2 §10) this grows a public
`flash_isothermal_with_workspace`; committing published-crate API surface ahead
of a real consumer is premature. **Approved by the repo owner before execution.**

**§3 — "reject a feed that is not normalized" rejected.** Rachford-Rice is
scale-invariant in `z`; rejecting unnormalized feeds is a gratuitous API break.
The checks that catch genuine bugs (non-finite/negative `zᵢ`, non-finite or
non-positive `Kᵢ`, empty mixture, non-positive tolerance) **are** implemented.

**§3 — the `RrTerm` precomputation was benchmarked and rejected.** See §3 below.

**§3 — the f(0)/f(1) physical-bracket probe was benchmarked and rejected.**
See §3 below.

**§4 — SIMD/unrolling rejected outright.** Every Chapter IV validation case is
≤ 4 components; the largest bench is 8. A 4-wide unroll leaves a remainder loop
doing most of the work at n = 2–6, and the audit itself concedes SIMD will not
help binary or ternary mixtures. It would buy a fraction of a layer that is
1–15 % of the flash, at the cost of making a deliberately readable numerical
kernel unreadable. Revisit only if a large-n or batch-dominated workload appears.

**§5 — the residual-decrease test is retrospective, not prospective.** The
audit says "evaluate the accelerated candidate and accept it only if the
residual norm decreases". Evaluating a candidate costs a full `k_values` —
about 70 % of an iteration. Instead the cheap guards apply for free, and the
decrease test runs on the *next* iteration against the saved plain-SS
alternative. Zero extra cost in the common case; a single wasted model
evaluation only when the acceleration was actively harmful.

**§6 — Newton finish deferred.** See §5 below; this one has a documentation
history worth reading.

**§8 — `MixturePoint<const N: usize>` rejected as a shape.** Right idea, wrong
type. A const-generic `[f64; N]` would infect the public API for no gain over
the existing `Buf`. The same 2× comes from an internal
"build `MixtureParams` once, evaluate both roots against it" split.

**§7 multi-seed and §9 envelope Jacobian deferred.** Both are large and neither
is a performance fix in the Part 1 sense — more stability seeds make stability
*slower* (and more correct), and the envelope rewrite is 40 lines of hand-indexed
block assembly consuming three separate derivative paths. Each deserves its own
change with its own tests. The envelope also has **no benchmark yet**, so
deferring it is also "measure before rewriting".

> **Correction, 2026-10-30: the envelope now has a benchmark.**
> `envelope_pr_methane_ethane_40pts` (`engine/benches/engine_bench.rs`) was
> added with Milestone 9.1 in v0.17.0. §9 can now be measured before and after.
> It is still deferred. Ordering:
> [`OPTIMIZATION_NEXT_STEPS.md`](OPTIMIZATION_NEXT_STEPS.md).

---

## 3. Two audit recommendations that benchmarked as regressions

Both live in Part 1 §3, both sound obviously right, and both made this engine
slower. They are documented in the code at the site where a future reader would
otherwise re-propose them.

### Precomputing `cᵢ = Kᵢ − 1` and `zᵢcᵢ` — a 30–200 % regression

The argument is sound: `c` and `zc` are invariant for a whole solve but were
rebuilt on every Halley evaluation. The arithmetic tells a different story.

Per component per evaluation, the original does one subtract, one FMA, one
multiply and **one division**. The precomputed version does one FMA, two
multiplies and **one division**. The hoist saves a subtract and a multiply —
cheap ALU work that already hides under the division's latency — while the
preparation pass costs *more* than that for a solve converging in a handful of
iterations. Worse, `[{c, zc}]` is an array-of-structs, so it strides the loads
that `z` and `k` deliver contiguously; the audit warns about exactly this
layout problem in Part 2 §3.

Measured (`rachford_rice_n{2,4,6,8}`): **+30 % to +200 %.** Reverted.

### Probing f(0) and f(1) to narrow the bracket to [0,1] — a 25–200 % regression

The audit suggests testing the physical bracket first so the hot path does not
carry the full negative-flash window. But for a real mixture the
Leibovici–Neoschil poles are set by the most and least volatile components, and
already sit *just* outside [0, 1] — for the benchmark binary, the window is
[−0.038, 1.012]. Narrowing it to [0, 1] saves essentially no iterations, while
the two probes cost two extra divisions per component up front.

At n = 2 the probe alone took the solve from 12.5 ns to 38.9 ns. Reverted.

### What *was* kept from §3

- Input validation (non-finite/negative `z`, non-positive/non-finite `K`, empty
  mixture, bad tolerance) — but **only at the API boundary**. The flash driver
  validates its feed once at entry and never re-checks the K-values it produced
  itself. That is the audit's own Part 2 §13 principle ("separate checked APIs
  from unchecked hot kernels") applied to the flash, and it is why the public
  `rachford_rice` bench shows +7…+85 % (it now validates) while the flash it
  serves got 12–15 % *faster*.
- Excluding `zᵢ = 0` and degenerate `|Kᵢ − 1| ≤ 1e-14` components **from the
  pole bracket** (they contribute ~0 to the sums anyway, so they stay in
  `rr_fdd`, but letting them pin a pole is what breaks things).
- A scale-aware Halley acceptance test, replacing `denom.abs() > 0.0`.
- A scale-safe pole nudge (`max(1e-10·span, 16·ε·|v|)`) replacing the fixed
  `1e-10·span`, which was simultaneously too coarse for a narrow window and too
  fine to move a large-magnitude endpoint to a different representable number.
- A bracket-width stop criterion, so a β pinned to machine precision returns
  instead of burning the whole iteration budget.
- A **correct** Brent bracket-halving safeguard: force a bisection whenever the
  bracket has failed to halve over two steps. (The first implementation of this
  never updated its reference width and was silently inert; fixed.)

---

## 4. What shipped

**`ln_phi_mix_into` / `ln_phi_mix_min_gibbs_into`** (`engine/src/mixture.rs`) —
`ln_phi_all_generic` split into `mixture_params` + `ln_phi_from_params_generic`,
so both cubic roots can be evaluated against **one** shared mixture state.
`ln_phi_mix` is reimplemented on top of `ln_phi_mix_into`: one implementation of
the thermodynamics, not two.

**`ln_k_values_into`** (`engine/src/flash/system.rs`) — returns **ln K**
directly. `k_values` is now a thin `exp` over it. The γ-φ path assembles
`ln Kᵢ = ln γᵢ + ln Psatᵢ + ln φᵢˢᵃᵗ + ln POYᵢ − ln φ̂ᵢⱽ − ln P` additively
instead of exponentiating four terms and dividing the products. Supporting
log-form primitives: `saturation::ln_poynting_factor`, `flash::init::wilson_ln_k`
— each of which the corresponding value function is now defined in terms of, so
they cannot drift.

**`FlashWorkspace`** (`engine/src/flash/isothermal.rs`) — nine reused
per-component buffers. The driver iterates on `ln K` throughout; per iteration
this removes `n` `exp` (inside `k_values`), `2n` `ln` (the residual and an
`ln_k` rebuild that fired every iteration but was consumed only every fifth),
and 4–5 heap allocations.

**Guarded GDEM** — `μ < 0.95`, gain capped at `1/(1−μ) ≤ 4`, candidate `ln K`
bounded to ±80, written to a trial buffer so a rejected proposal cannot corrupt
the iterate, plus the retrospective residual-decrease rollback described above.

**Stability** (`engine/src/flash/stability.rs`) — `TrialWorkspace` reuses the
three per-iteration buffers, `min_gibbs_ln_phi_into` replaces the owned return,
and a feed with `zᵢ ≤ 0` is now rejected explicitly instead of producing a
NaN-derived verdict via `ln 0`.

**`FlashError::InvalidInput`** — new variant, mapped to Python `ValueError`
(not `RuntimeError`) in **both** `py_bindings.rs` and `py_system.rs`.

---

## 5. The Newton finish (§6) — and a documentation correction

The audit is right that `flash_isothermal` has no Newton polish. Checking what
this repo claimed turned up an **internal inconsistency**:

- `ROADMAP.md`'s Milestone 9 checkbox has always said *"(analytic-Jacobian
  Newton polish is a follow-on refinement)"* — accurate.
- `MODERNIZATION_PLAN.md`'s Milestone 9 progress note said *"Milestone 9 is
  complete: every Phase 15 algorithm is implemented"*, and its shipped-items
  list read *"GDEM-accelerated successive substitution → Newton on ln Kᵢ with
  analytic Jacobian (§J)"* — **not** accurate.

Both `MODERNIZATION_PLAN.md` lines are corrected in the same change as this
document, and §J now carries an explicit status paragraph.

The deferral stands on its merits. At the 7–14 outer iterations the Chapter IV
and benchmark systems actually take, a terminal Newton saves a handful of
iterations. Against that: near criticality `ln K → 0` and the naive {ln K, β}
system becomes rank-deficient, so it needs `n−1` independent composition
variables or β eliminated through Rachford-Rice with an explicitly projected
Jacobian, plus a trust region or line search and a conditioning test before
switching over. That is a milestone with its own validation, not a line item in
a performance pass — and folding it in here would have made every number in §6
below impossible to attribute.

*Update 2026-11-14: built, as Newton on the vapor mole numbers rather than on
`{ln K, β}`, which removes the rank deficiency described above. Design,
validation and measurements are in §18.*

---

## 6. Results

Measured back-to-back on one machine (`git stash` the source changes, keep the
bench file, `--save-baseline`, restore, `--baseline`), so machine drift is not
in the numbers. The untouched control benches — `alpha`, `z_factor`,
`saturation` — move by ±1–3 %, which is the noise floor.

| Benchmark | Before | After | Change |
|---|---|---|---|
| `flash_multi/isothermal_n2` | 3.49 µs | 3.00 µs | **−14.1 %** |
| `flash_multi/isothermal_n4` | 4.07 µs | 3.58 µs | **−12.1 %** |
| `flash_multi/isothermal_n6` | 5.17 µs | 4.38 µs | **−15.3 %** |
| `flash_multi/isothermal_n8` | 6.11 µs | 5.21 µs | **−14.7 %** |
| `flash/isothermal_flash_rks_binary` | 2.95 µs | 2.57 µs | **−12.9 %** |
| `flash_multi/stability_n2` | 8.18 µs | 4.43 µs | **−45.9 %** |
| `flash_multi/stability_n4` | 11.19 µs | 6.40 µs | **−42.8 %** |
| `flash_multi/stability_n6` | 16.34 µs | 10.29 µs | **−37.0 %** |
| `flash_multi/stability_n8` | 10.98 µs | 6.98 µs | **−36.4 %** |
| `flash_multi/k_values_n2` | 284.3 ns | 265.8 ns | −6.5 % |
| `flash_multi/k_values_n4` | 324.7 ns | 303.5 ns | −6.5 % |
| `flash_multi/k_values_n6` | 363.8 ns | 337.3 ns | −7.3 % |
| `flash_multi/k_values_n8` | 414.4 ns | 376.6 ns | −9.1 % |
| `flash_multi/k_values_gamma_phi_n4` | 160.7 ns | 135.3 ns | **−15.8 %** |
| `derivatives/k_values_binary` | 340.2 ns | 329.7 ns | −3.1 % |
| `flash_multi/rachford_rice_n2` | 4.30 ns | 7.94 ns | +84.5 % ¹ |
| `flash_multi/rachford_rice_n4` | 40.3 ns | 49.1 ns | +22.0 % ¹ |
| `flash_multi/rachford_rice_n6` | 50.7 ns | 66.8 ns | +31.7 % ¹ |
| `flash_multi/rachford_rice_n8` | 94.3 ns | 100.8 ns | +6.9 % ¹ |

¹ The public `rachford_rice` entry point now validates its inputs, which the
old one did not. That cost is **not** on the flash's hot path — the driver
validates its feed once at entry and calls the unchecked bracket + solve
thereafter, which is why the flash is 12–15 % faster in the same run. This is a
deliberate trade: a Python caller passing a bad array gets a `ValueError`
instead of a mysterious non-convergence, for a few nanoseconds on a call whose
FFI crossing already costs microseconds.

### Verification

- `cargo fmt --all --check` — clean.
- `cargo +1.97.0 clippy -p vle-thermo --all-targets` — zero warnings.
- `cargo test --workspace` — **196** engine tests (up from 180; 8 new covering
  the input validation, the absent-component filter, the degenerate-K bracket,
  the GDEM gain cap and bounds rejection, `ln_k_values_into` ↔ `k_values`
  agreement, output-length checking, and min-Gibbs equivalence against
  independent two-root evaluation) plus the 2 Chapter IV validation cases.
- Python: `maturin develop --release` in the `vle` conda env, **450 passed,
  1 skipped**. `FlashError::InvalidInput` verified to surface as `ValueError`.
  `System.flash_pt` mass balance closes to 1.1e-16; `flash_pt_batch` runs
  200 000 points in 59 ms (0.30 µs/point), 200 000/200 000 converged, and agrees
  with the scalar path to 1.6e-10.

---

## 7. What Part 1 did not touch

Carried forward, in the order the evidence supports:

1. **Part 2 §1 — the per-`(T,P)` cache.** The flash recomputes
   composition-*independent* pure-component parameters (α and the transcendental
   `Aᵢ`/`Bᵢ` work) twice per `k_values` call × ~10 iterations, when they change
   only with `(T, P)` — i.e. once per flash. This is the single largest
   remaining lever and the reason `k_values` still holds ~70 % of the flash.
2. Part 2 §3/§4 — flatten `Vec<Vec<f64>>` matrices, hoist `sqrt(Aᵢ)`.
3. Part 2 §5 — cache Wilson Λᵢⱼ and NRTL τᵢⱼ/Gᵢⱼ at fixed T.
4. Part 1 §9 — analytic envelope Jacobian (benchmark it first). **Done
   2026-11-01, §15.**
5. Part 1 §6 — the Newton finish, as its own milestone.
6. Part 1 §7 — multi-seed stability, as a correctness change.

---

## 8. Addendum (v0.17.0, 2026-10-25): saturation temperatures

Not one of the audit's nine recommendations — found by the downstream
staged-separation (distillation) consumer, whose own performance plan recorded
that a single vle-thermo bubble point (the feed state) was **10.4 ms of a
24.8 ms** 40-stage × 10-component SRK column solve, with `mixture_params` at
~65 % of the instructions.

**Root cause.** `flash::incipient::solve_temperature` found T by **bisection
on the saturation-pressure solver**: up to 97 scan points on a 50–1000 K grid,
then ~30 bisection steps, each running a full cold-started `solve_pressure`
(an outer multiplicative-P loop around an inner SS loop) — thousands of K
evaluations per call. Its doc comment said the scan used "the cheap
closed-form Wilson pressure estimate (no inner iteration)"; it did not. The
per-call cost of `mixture_params` was fine (M18 made it cheap); the call
*count* was the problem.

**Fix (Milestone 9.1).** `newton_temperature` — Newton on `u = 1/T`
(ln K is near-linear in 1/T) with the exact `∂ln Kᵢ/∂T` from
`k_values_with_derivs`, the incipient composition updated by one SS step per
Newton step, Wilson-seeded, step limited to 20 % of `u`. It returns `None`
rather than an error whenever it cannot vouch for the answer — unsupported
model pair, non-finite or wrong-signed slope, `max_iter`, or convergence onto
`max |ln Kᵢ| < 10⁻⁶` (the trivial solution; a pure component or an exact
azeotrope also lands there) — and `solve_temperature` then runs the old
bisection, renamed `bisect_temperature`. The bisection is the in-tree oracle:
`flash::incipient::tests` asserts Newton ≡ bisection (T to 1e-6 K, incipient
composition to 1e-6) on an RKS binary over three pressures × three
compositions, a close-boiling pair (benzene/cyclohexane, α ≈ 1.02), a γ-φ van
Laar system, and the downstream 10-component SRK mixture, and that the pure
component and virial-vapor cases fall back and still solve.

**Results** (criterion, `flash_multi`, RKS alkanes at 2000 kPa, equimolar;
"before" measured in the same session by forcing the fallback path):

| Benchmark | Bisection | Newton | Speed-up |
|---|---|---|---|
| `bubble_temperature_n2` | 483 µs | 4.18 µs | 116× |
| `bubble_temperature_n4` | 603 µs | 5.95 µs | 101× |
| `bubble_temperature_n6` | 788 µs | 9.06 µs | 87× |
| `bubble_temperature_n8` | 927 µs | 9.98 µs | 93× |
| `dew_temperature_n2` | 7.15 ms | 7.29 µs | 981× |
| `dew_temperature_n4` | 16.7 ms | 8.29 µs | 2 012× |
| `dew_temperature_n6` | 17.3 ms | 9.11 µs | 1 901× |
| `dew_temperature_n8` | 21.7 ms | 11.4 µs | 1 899× |

At N = 10 (the downstream mixture, 1000 kPa, standalone harness): bubble T
3.83 ms → 15.8 µs, same T to 8e-9 K. Through the Python wheel: 16.3 µs
(bubble) and 13.7 µs (dew).

**Downstream effect** — the consumer's own criterion suite, run on one machine
against vle-thermo 0.16.0 from crates.io and then against this tree via
`[patch.crates-io]` (a scratch copy; its 134 tests pass unchanged on both):

| Downstream bench | vle-thermo 0.16.0 | this change | Change |
|---|---|---|---|
| Wang–Henke bubble-point solver, SRK 5 stages × 3 | 100.9 ms | 0.405 ms | **249×** |
| inside-out, SRK 5 × 3 | 2.55 ms | 0.274 ms | **9.3×** |
| inside-out, SRK 40 stages × 10 components | 9.86 ms | 5.33 ms | **−46 %** |
| feed state (one bubble point), SRK 40 × 10 | 4.50 ms | 16.6 µs | 271× |
| batch of 8 SRK 40 × 10, serial loop | 78.6 ms | 43.1 ms | −45 % |
| batch of 8 SRK 40 × 10, `solve_batch` (rayon) | 46.8 ms | 42.4 ms | −9 % |
| sum-rates, SRK Example 10.3 (no saturation-T calls) | 0.873 ms | 0.881 ms | noise (control) |

Wang–Henke calls a bubble temperature per stage per iteration, which is why it
moves most. The last batch row says the consumer's parallel batch no longer
beats its serial loop once the saturation cost is gone — a finding for that
repository, not this one.

**Not done, recorded:** the fully simultaneous `(n+1)`-variable Newton of
MODERNIZATION_PLAN §K (the 1/T step ignores ∂K/∂composition, so the
composition converges linearly — ≈ 8 iterations at N = 10) *(done, v0.19.0
— §14)*; a Newton on ln P
for the pressure solves (already 15–40 µs, not worth it on this evidence); and
a warm-start entry point (`T₀`, `K₀`) for callers that re-solve near a known
point *(shipped in v0.18.0 — §11, with the measurement showing why it pays
little until the simultaneous Newton exists)*.

---

## 9. Solver benchmark sweep (2026-10-25)

§8's lesson was that a solver with no bench is invisible to every performance
pass. So every public `flash::*` solver now has one: `flash_multi` gained
`bubble_pressure`, `dew_pressure`, `critical_point` and `isothermal_warm` at
N = 2/4/6/8, and a new `flash_solvers` group covers the adiabatic flash, the
phase envelope, both regressions and the free-water flash. A scratch harness
ran the same solvers on the 10-component SRK alkane mixture from §8 at 1000 kPa,
expressing each as a multiple of one `k_values` call — anything far above a
few dozen K-evaluations was the signal to look.

**Per-call cost** (criterion medians; RKS alkane fixtures at 350 K /
2000 kPa for `flash_multi`):

| Solver | N = 2 | N = 4 | N = 6 | N = 8 | N = 10 (harness) |
|---|---|---|---|---|---|
| `k_values` (the unit) | 0.26 µs | — | 0.35 µs | — | 0.52 µs |
| `flash_isothermal` (cold) | 2.44 µs | 3.17 µs | 3.88 µs | 4.42 µs | 3.60 µs |
| `flash_isothermal_warm` (converged K) | 0.43 µs | 0.58 µs | 0.66 µs | 0.72 µs | 0.84 µs |
| `bubble_temperature` | 3.98 µs | 5.82 µs | 8.94 µs | 9.89 µs | 13.9 µs |
| `dew_temperature` | 6.92 µs | 8.11 µs | 8.99 µs | 11.2 µs | 11.6 µs |
| `bubble_pressure` | ~~6.48 µs~~ | ~~6.28 µs~~ | ~~6.99 µs~~ | ~~7.16 µs~~ | 67.2 µs |
| `dew_pressure` | 16.5 µs | 9.84 µs | 22.0 µs | 12.6 µs | 24.0 µs |
| `critical_point` | 5.52 µs | 20.6 µs | 50.0 µs | 111 µs | 206 µs |

**Struck through: those four `bubble_pressure` numbers timed a wrong answer.**
Every N = 2–8 fixture contains methane at 350 K, and on all of them the solver
converged to the trivial solution `K ≡ 1` (§10). They are kept, struck, because
they are the evidence: a fast benchmark of a wrong answer looks exactly like a
fast benchmark. The N = 10 harness mixture (no methane) was genuine. Correct
figures are in §10.

| `flash_solvers` case | Median |
|---|---|
| `adiabatic_pr_binary` (pentane/decane) | 10.7 µs |
| `envelope_pr_methane_ethane_40pts` | 541 µs (13.5 µs/point) |
| `fit_kij_pr_4pts` | 2.16 ms (≈ 50 bubble-P solves) |
| `fit_aij_van_laar_5pts` | 276 µs (≈ 700 γ-φ bubble-P solves) |
| `free_water_pr_ternary` | 2.19 µs |

No second §8 — nothing costs thousands of K evaluations by construction. The
sweep's real yield was **correctness**:

1. **`flash_adiabatic` returns a silently wrong answer** on the 10-component
   mixture: asked to recover the 432.11 K two-phase state from its enthalpy, it
   returns `Ok` at **385.67 K** with an enthalpy 19 700 kJ/kmol off target.
   Mechanism: the bisection evaluates the superheated `t_hi` end first, carries
   that single-phase result's K (all > 1) as the next warm start, and
   `flash_isothermal_warm` — which decides the phase count from Rachford–Rice
   under the *current* K, with no stability test — declares every later
   two-phase trial "all vapor" at iteration 0. H(T) acquires a jump, the
   bisection homes in on it, and the `(hi − lo) < 1e-8` exit returns `Ok`
   without checking the residual. The binary test case passes only because
   its bracket happens not to trigger it. `flash_pt_batch` already guards
   against exactly this ("only reuse K from a genuinely two-phase solve");
   `flash_adiabatic` and `flash_free_water` (which also carries K
   unconditionally) did not. **Fixed in v0.17.0**, three ways, each
   sufficient on this case and kept together as defence in depth:
   `flash_isothermal_warm` discards a warm-start K that gives Rachford–Rice no
   root at iteration 0 and re-seeds from Wilson (so a stale K can no longer
   declare "single phase" on its own); `flash_adiabatic` and `flash_free_water`
   carry K only from `two_phase` results; and the adiabatic bracket-collapse
   exit returns `NoConvergence` when `|H − H_feed|` is still above `tol`.
   Regression tests: `adiabatic_recovers_temperature_ten_component_rks` (now
   432.1142 K) and `warm_start_from_a_single_phase_k_does_not_force_single_phase`;
   both fail with the fix disabled. Cost, measured: none —
   `isothermal_warm_n2…n8` 427–704 ns (was 430–720), `adiabatic_pr_binary`
   10.1 µs (was 10.7), `free_water_pr_ternary` 2.11 µs (was 2.19).
2. **Stability analysis is not run before the flash** — MODERNIZATION_PLAN §I
   and CLAUDE.md said it was. It is the underlying reason (1) was possible.
   Doc corrected; wiring it in is a design + cost decision. **Open** — the
   (1) fix closes the stale-warm-start route, but a cold flash whose Wilson K
   gives no RR root still returns single-phase without a stability test.
3. **`trace_envelope` fails from the Python default `p_start = 100 kPa`** for
   ordinary pairs: n-butane/n-heptane and propane/n-pentane fail at 50, 100
   and 1000 kPa on both PR and RKS (corrector does not converge), and trace
   only from 300 kPa; methane/ethane and ethane/n-heptane trace from every
   start. `System.phase_envelope(["n-butane","n-heptane"])` with defaults
   raises. **Fixed in v0.17.1** — see §10, which also found that even
   successful traces never reached the dew branch.
4. **The Aij regression Jacobian is a finite difference**, not the analytic
   Jacobian MODERNIZATION_PLAN / CLAUDE.md / README claimed (the module's own
   docs were honest). At 0.28 ms per fit it is not a performance problem. Doc
   corrected.

Performance leads, none urgent: `critical_point` grows ≈ N²·² (5.5 µs → 206 µs
from N = 2 to 10), which matters only if a pseudocomponent-scale critical
point is ever needed; `bubble_pressure` is state-sensitive (the "7 µs on the
bench fixture" first written here was the trivial solution, §10; 67 µs on the
wide-boiling 10-component mixture — the multiplicative `P ← P·S` update
converges linearly), so a Newton on ln P with the exact
`∂ln K/∂P` (already returned by `k_values_with_derivs`) would mirror §8; both
regressions inherit any bubble-P speed-up.

---

## 10. Addendum (v0.17.1, 2026-10-25): envelope continuation and the trivial bubble point

Following up §9's open items turned up three more defects, two of them silent
wrong answers that had been present since Milestone 9. All three were found by
checking one solver's output against an *independent* one — the phase envelope
against `bubble_temperature` / `dew_temperature` — rather than by reading.

1. **`trace_envelope` seed.** The seed was Wilson K at `T = 0.7·Σzᵢ·Tc,ᵢ`,
   ≈ 338 K for equimolar n-butane/n-heptane at 100 kPa against a bubble point
   near 292 K, and the fixed-P corrector failed from there. It now seeds from
   `bubble_temperature` at `p_start` (the converged T and K; the old guess
   remains the fallback). Every pair in §9's table now traces from 50, 100,
   300 and 1000 kPa on PR and RKS.
2. **`trace_envelope` never reached the dew branch.** The tangent solve fixes
   `t[s] = +1`, so the predictor always *increased* the spec variable; once the
   spec switched to an `ln Kᵢ` (which must fall through 0 at the critical
   point) the trace reversed and oscillated around the critical point for every
   remaining point — 400 requested points on n-butane/n-heptane, all but ~35
   bouncing between 485 and 501 K. A failed step also restored the point
   *before* the last accepted one. Fixed: the tangent is oriented along the
   previous step (secant), a failed step retries from the last accepted point,
   and the trace stops when the dew branch returns to `p_start` (which the doc
   comment had always promised; the code never checked). A closed n-butane/
   n-heptane envelope is now 57 points in 0.69 ms, where the oscillating trace
   took 6.5 ms for 400 points.
3. **`bubble_pressure` returned the trivial solution as `Ok`.** The
   multiplicative `P ← P·S` update, started from the Wilson pressure, can walk
   into the region where the known phase has a single cubic root; both phases
   take it, `K ≡ 1`, and `S = 1` holds at any pressure. Measured, against the
   phase envelope:

   | Mixture (PR unless noted) | T | Returned before | True (envelope) | Now |
   |---|---|---|---|---|
   | methane/n-pentane 50/50, RKS | 350 K | 27 479 kPa, K ≡ 1 | 12 386 kPa | 12 383 kPa |
   | methane/ethane 50/50 | 221.7 K | 5 198 kPa, K ≡ 1 | 4 100.0 kPa | 4 100.0 kPa |
   | methane/ethane 50/50 | 251.6 K | 4 639.5 kPa, K = 1.0002 | 6 277.0 kPa | `NoConvergence` |
   | CO₂/n-butane 80/20, k = 0.13 | 310 K | 6 753 kPa, K ≡ 1 | ≈ 6.2 MPa | 6 208 kPa |

   `bubble_temperature` inherited it through its bisection fallback (methane/
   ethane at 6277 kPa returned 230.68 K for a 251.57 K bubble point).
   **Fix** (`flash/incipient.rs`): a converged saturation point is rejected as
   trivial when the two phases have the same density — the known phase on its
   root and the incipient phase on its root have Z within 1 % — which a pure
   component or an exact azeotrope (K = 1, distinct roots) never does; the
   solver then restarts from lower pressures and, failing that, inverts the
   Newton saturation-temperature solve by a safeguarded secant on ln P.
   `newton_temperature` applies the same density test, and the bisection
   fallback now treats "no saturation pressure here" as the high side of its
   bracket and returns `NoConvergence` when the bracket collapses without a
   root, instead of the midpoint.

   **What this costs, measured** (criterion, the §9 fixtures): bubble_pressure
   N = 2/4/6/8 is now 344 / 88 / 107 / 50 µs. Those are the first correct
   numbers for these mixtures; the "6–7 µs" they replace computed nothing.
   Where the old solver was right (the 10-component mixture without methane:
   532 / 1224 / 1862 kPa at 350 / 400 / 432 K) the answers are identical and
   the overhead is two Z evaluations. Within ≈ 15 K of the methane/ethane
   critical point both solvers now **decline** rather than answer; the
   envelope is the tool there. Newton on ln P with the exact `∂ln K/∂P` remains
   the way to make the near-critical pressure solve both fast and convergent.

   **A test was validating against the bug.** `kij_regression`'s
   `recovers_a_known_kij` generates synthetic data with `bubble_pressure` and
   fits it back; its x_CO₂ = 0.8 point was the trivial 6753 kPa, and the test
   passed because generation and fit shared the defect. It now runs on the
   correct 6208 kPa unchanged.

**Stability analysis in the flash — measured, not wired in.** §9 left open
whether `flash_isothermal` should run `stability_analysis`. On a 60 × 60
T–P grid (150–600 K, 10–80 000 kPa) for six PR hydrocarbon mixtures
(binaries to 10 components, with and without methane): of 17 277 points the
cold flash called single-phase, stability called **zero** unstable; of 4 268
two-phase points it agreed on 4 267. Running it before every flash would
roughly double cold-flash cost for no change in any answer on this grid. Where
it *would* help is the 55 grid points (0.25 %) where the flash fails to
converge near the critical locus: stability says *stable* at every one, so a
stability check **on flash failure** would turn those errors into correct
single-phase answers at no cost on the normal path. That fallback is the
recommendation; it is not implemented yet. *(Shipped, v0.19.0, 2026-10-31 —
§12, which also corrects this paragraph: at 2 of the failure points the
"stable" verdict was an unconverged trial, and the points are two-phase.)* Caveat: hydrocarbons with
classical mixing only — liquid–liquid-prone systems (water/hydrocarbon, γ-φ)
were not swept, and that is where stability matters most. *(Swept 2026-10-31,
§12: on PR water/hydrocarbon the cold flash returns a wrong single-phase
answer at 42 % of the grid.)*

---

## 11. Addendum (v0.18.0, 2026-10-25): warm-started saturation points

§8 and §9 left a warm-start entry point open, and the downstream
staged-separation consumer had asked for one: its column solvers always know
the previous stage's or iteration's temperature, and vle-thermo's saturation
functions could not use it. v0.18.0 adds `bubble_temperature_from`,
`dew_temperature_from`, `bubble_pressure_from` and `dew_pressure_from` (Rust),
and `t_guess=` / `p_guess=` / `k_guess=` on the four `vle.System` methods.
Contract: the same equation and tolerance as the cold function, so the same
answer; the guess (a value plus optional K-values) only seeds the solve — the
Newton-on-1/T iteration (`newton_temperature_from`) or the `P ← P·S`
iteration — and anything unusable (non-finite, non-positive, wrong length) or
any warm result that is the trivial solution falls back to the cold path.
Tests assert warm ≡ cold from near, far, absurd, malformed and trivial
guesses, on a binary and the 10-component mixture, in Rust and through the
wheel.

**What it buys, measured** (10-component RKS alkanes, 1000 kPa, release
build, mean of 3000 calls; guess = the converged answer nudged):

| Guess (ΔT, ΔK) | bubble T | dew T |
|---|---|---|
| cold (Wilson seed) | 17.2 µs | 12.6 µs |
| exact (0, 0) | **2.6 µs** | **2.4 µs** |
| 0.05 K, 0.2 % | 12.6 µs | 12.0 µs |
| 0.2 K, 1 % | 12.7 µs | 12.2 µs |
| 0.5 K, 5 % | 12.8 µs | 12.1 µs |
| 2 K, 10 % | 14.7 µs | 14.0 µs |

A temperature guess without K-values saves the same as one with them.
Criterion (`flash_multi/{bubble,dew}_temperature_warm_n*`, 0.5 K / 5 %):
bubble 3.2 / 5.9 / 7.8 / 8.5 µs against 4.3 / 6.1 / 9.1 / 10.1 µs cold
(N = 2/4/6/8); dew 7.1 / 9.3 / 10.2 / 11.2 µs against 7.3 / 8.4 / 9.2 /
11.6 µs — i.e. no gain, and up to ≈ 10 % worse, for dew at N = 4 and 6.

**Why so little from a realistic guess.** The Newton step corrects T with
the exact `∂ln K/∂T` but moves the incipient composition by one
successive-substitution step per iteration (§8), so composition converges
linearly. From a 0.2 % K error to the 1e-9 tolerance is ln(5·10⁻⁷)/ln ρ steps
against ln(3·10⁻⁹)/ln ρ from Wilson — about 30 % fewer, which is what the
table shows. Only a guess already at tolerance skips the iteration. So this
release delivers the *entry point* — callers can now hand over what they
know, and an exact neighbor is 6.7× cheaper — while the change that makes a
realistic warm start pay is the simultaneous (n+1)-variable Newton, which
converges composition quadratically. That stays the open follow-up, now with
a measured reason. *(Done, v0.19.0 — §14: a 0.5 K / 5 % guess now saves
43 % against this table's cold column, 13.9 → 7.9 µs bubble.)* A downstream caller with its own Newton warm path should
measure before replacing it with this one.

## 12. Addendum (v0.19.0, 2026-10-31): stability fallback on non-convergence, and the liquid–liquid sweep

*The three open findings below — the wrong single-phase answers, the 250
two-seed misses, and `stability_analysis` reporting an unconverged trial as
`Stable` — are fixed in §13.*

Step 0 of [`OPTIMIZATION_NEXT_STEPS.md`](OPTIMIZATION_NEXT_STEPS.md) — the
fallback §10 recommended — plus the liquid–liquid sweep §10 said was never
done.

**The harness.** The §10 sweep was a scratch harness that was never
committed, so its "55 failures" could not be regenerated. Its replacement is
[`engine/examples/flash_stability_sweep.rs`](../../../engine/examples/flash_stability_sweep.rs)
(`cargo run --release --features component-db --example flash_stability_sweep`):
the same 60 × 60 grid (150–600 K linear, 10–80 000 kPa log-spaced), PR,
equimolar feeds, the bundled database's constants, six hydrocarbon mixtures
(methane/ethane, methane/n-pentane, n-butane/n-heptane, C1/C3/nC5/nC7, a
six-component C1–nC8, and the ten-component C3–nC10 without methane) plus four
water/hydrocarbon mixtures. The mixtures are not §10's exact six, which were
not recorded, so the counts differ (89 failures, not 55). The pattern is the
same: on hydrocarbons the flash and the two-seed stability test agree at every
converged point (0 missed splits, 0 spurious).

**Correction to §10.** §10 says stability reports *stable* at every failure
point. That was partly an artifact. `stability_analysis` counts a trial phase
that hits `max_iter` as "no split found". At two of the 22 methane/n-pentane
failures, (409.32 K, 11 043 kPa) and (424.58 K, 9 483 kPa), the 200-iteration
trials do not converge. With 2 000 iterations they converge to TPD = −6.9·10⁻⁵
and −2.6·10⁻⁶: **unstable**. Both points are genuine near-critical splits
(β = 0.040 and 0.014). A fallback that trusted the 200-iteration verdict would
have returned two wrong single-phase answers.

**What shipped** (`flash/isothermal.rs::stability_fallback`, run only when the
SS/GDEM loop returns `NoConvergence`):

* The stability test runs with a budget of 10 × `max_iter` and reports whether
  **both** trials converged (`stability::stability_cached`, crate-internal).
* **Stable, both trials converged** → the single-phase result,
  `iterations = max_iter`.
* **Unstable** → one retry of the flash from the trial-phase K (same 10 ×
  budget). The retry's result is accepted only if it is two-phase.
* Anything else (a non-cubic liquid, an unconverged trial, a zero feed
  component, a failed retry) → the original `NoConvergence`.

The public `stability_analysis` signature and verdicts are unchanged.

**Result, sweep** (before → after):

| | flash failures | resolved single-phase | resolved two-phase | still failing |
|---|---|---|---|---|
| 6 hydrocarbon mixtures (21 600 points) | 89 | 87 | 2 | **0** |
| 4 water/hydrocarbon mixtures (14 400 points) | 6 | 1 | 5 | **0** |

**Result, cost.** The normal path is unchanged within noise (criterion,
`--baseline` against `main` in the same session). `isothermal_n2…n8` moved
+0.8 / +1.8 / +0.3 / +0.4 %. `isothermal_warm_n2…n8` moved +1.3 / +1.4 /
−0.4 / −1.3 %. `isothermal_flash_rks_binary` moved +1.1 % (p = 0.15),
`adiabatic_pr_binary` −0.1 % and `free_water_pr_ternary` +1.2 %. All of these
are inside the ±5 % build-to-build layout variance recorded in
`SECOND_OPINION_TRIAL.md`. At a failure point, the call used to return an
error after 46–57 µs. Now it returns a stable single-phase answer in 67–80 µs,
or a recovered split in 238 µs (551 iterations) or 448 µs (1 033 iterations).

**Tests** (`flash::isothermal::tests`). `non_convergence_points_now_resolve`
covers all 22 methane/n-pentane failure points. The two splits are checked
for mass balance and isofugacity. At the other 20 points, a 20 000-iteration
stability test is asserted to agree with the single-phase answer.
`fallback_does_not_trust_an_unconverged_stability_verdict` pins the
correction above. `fallback_keeps_the_error_where_stability_cannot_run` covers
γ-φ and a zero feed component. `normal_path_results_are_unchanged` checks
that converging flashes report their own iteration counts. Two mutants were
run: with the fallback removed, 2 tests fail; with an unconverged verdict
trusted and the budget left at `max_iter`, 2 tests fail.

**The liquid–liquid sweep — the open finding.** PR with kij(water–HC) = 0.5
(0.3 for benzene) is the usual cubic-EOS treatment of the water/hydrocarbon
immiscibility gap. The table below covers the points where the flash returned
single phase. "Stability: unstable" is how many of those the two-seed test
flags. "Restart splits" is how many converge to a two-phase split when the
flash is restarted from the trial K.

| Mixture (feed) | flash single-phase | stability: unstable | restart splits |
|---|---|---|---|
| water/n-hexane (50/50) | 3 600 of 3 600 | 1 888 | 1 515 |
| water/n-decane (30/70) | 3 336 | 2 430 | 2 259 |
| water/propane/n-heptane (30/35/35) | 3 031 | 1 261 | 1 045 |
| water/benzene (50/50) | 3 600 of 3 600 | 1 950 | 1 290 |
| **total** | 13 567 | **7 529** | **6 109** |

So on these systems the cold flash returns a **wrong single-phase answer at
6 109 of 14 400 grid points (42 %)**. The mechanism, checked at water/n-hexane,
300 K, 100 kPa: Wilson K is below 1 for both components (0.05, 0.24).
Rachford–Rice has no root at iteration 0, and the flash returns "liquid"
before it evaluates a single fugacity. The true state there is two liquids.
The flash restarted from the trial K converges in 8 iterations to a
hexane-rich phase (x_w = 0.010) and a water-rich phase (x_w = 0.78). That
split is reported as "liquid + vapor", because a two-phase flash only knows
those two labels.

This is the case §10's caveat anticipated. The fallback above does not help
here, because the flash never fails: it returns an answer. Two more findings
from the same sweep:

* **250 points on water/propane/n-heptane** where the flash converges to a
  split but the two-seed stability test says *stable*. That does not change
  with 4 000 trial iterations, so it is not a budget artifact. Either the
  Wilson seeds miss a split (the Part 1 audit's §7 multi-seed case), or the
  flash's split is a stationary point with higher G than the feed. Not
  diagnosed.
* Much of this region is genuinely **three-phase** (VLLE). A two-phase answer
  restarted from the trial K has lower G than the single-phase one, but it may
  itself be unstable.

**What this decides.** §10's measured case for keeping stability out of the
hot path holds for hydrocarbons and fails for water/hydrocarbon. Multi-seed
stability (audit §7) is needed: the 250 points are its direct evidence. A
correct water/hydrocarbon answer also needs the flash to *consult* stability
when it calls a feed single-phase, not just when it fails. That is the §10
cost question, now with a measured case on each side. Doubling the
single-phase cost of every hydrocarbon flash for zero benefit is the wrong
trade. A plausible middle ground, which is unmeasured, is to run stability
only on a single-phase exit from a system that contains a strongly
non-ideal pair (e.g. any kij ≥ 0.2, or water present). γ-φ liquids cannot be
swept at all: `stability_analysis` is cubic-only.

## 13. Addendum (v0.19.0, 2026-10-31): fixing the §12 findings

§12 left three correctness findings open. All three are fixed here. Every
number below comes from
[`engine/examples/flash_stability_sweep.rs`](../../../engine/examples/flash_stability_sweep.rs)
or from criterion against `main` (`--baseline`), both run in the same session.

### What shipped

1. **Multi-seed stability** (`stability::Seeds::WilsonThenPure`). If the
   two Wilson trials find no split, the test runs one near-pure trial per
   component (that component at 1, the rest sharing 10⁻³). It stops at the
   first split it finds. The public `stability_analysis` uses this seed set.
   The 250 water/propane/n-heptane points where the flash split but the
   Wilson pair said *stable* go to **0**.
2. **An unconverged trial is judged on the evidence.** Any trial composition
   with tm < 0 proves the feed unstable, whether or not the trial converged,
   so it now counts as a split. Before, it was thrown away. A run cut off
   before *every* trial converged, with no negative tm found, has proved
   nothing. `stability_analysis` now returns
   `NoConvergence { what: "stability analysis" }` there instead of `Stable`.
   The Python defaults for `System.stability` and `flash_stability` move from
   `max_iter = 100` to 1 000, so ordinary calls do not hit that error.
3. **Every cubic single-phase exit is checked** (`single_phase_check`). The
   check starts with a pure-component TPD screen,
   `tmᵢ = ln φᵢ(pure) − ln zᵢ − ln φᵢ(z)`: one feed ln φ plus one pure cubic
   per component, read from the cached pure (A, B, U, W) without
   re-evaluating α (`mixture::TpCache::pure_ln_phi_min_gibbs`). A stable feed
   has tm ≥ 0 at every trial composition, so the screen **cannot fire on a
   stable feed**. When it fires, it has proved instability. Only then does
   the multi-seed test run, and the flash is retried from its trial K, first
   in the trial's orientation and then inverted. A genuine split is
   returned. Otherwise the single-phase answer stands.

The retries never run the check again, so they cannot recurse. The §12
non-convergence fallback now uses the same seeds and the same two-orientation
retry.

### Result, sweep

| | before (§12) | after |
|---|---|---|
| hydrocarbon answers (6 mixtures, 21 600 points) | — | **identical**: 0 missed, 0 spurious, 87 fallback single-phase, 0 failures |
| water/HC: flash two-phase | 834 | **9 665** |
| water/HC: single-phase answer where a restart from the trial K finds a split | 6 109 | **31** |
| water/HC: flash splits that stability calls stable | 250 | **0** |
| water/HC: flash failures | 0 (after §12) | 0 |

That leaves 31 wrong single-phase answers (0.2 % of the water grid): 20 on
water/n-decane, 8 on water/propane/n-heptane and 3 on water/benzene. The full
stability test finds these splits, but the pure screen stays quiet because
the incipient phase is not near-pure. Catching them would mean running the
full test on every single-phase exit, which is the §10 cost question again.
They are left as they are and recorded here. *(Update 2026-11-14: a margin on the screen
resolves them — §20.)*

**What a two-phase answer cannot be.** Much of the water/hydrocarbon grid is
three-phase (vapor + hydrocarbon liquid + water). There the returned split is
the lower-G two-phase answer that this flash can represent, and it may itself
be unstable. One example is the water/propane/n-heptane point at 233.9 K and
10 kPa, where y holds 47 % water. A three-phase flash is a feature, not an
optimization, and is out of scope.

### Tried and rejected, with the measurement

* **A kij trigger** ("check only systems with a large kij"). With kij = 0,
  PR water/hydrocarbon still misses 8 284 splits, so no kij threshold
  separates the systems that need the check. Replaced by the screen, which
  needs no trigger.
* **Orienting the retry by the feed's single-phase label** (incipient phase
  on `x` for a "vapor" feed). This resolved 8 211 splits, against 9 088 for
  the trial's own orientation alone. Wilson's single-phase label is not
  reliable enough. Trying both orientations resolves 9 665.
* **The textbook unnormalized trial K** (`Wᵢ/zᵢ`, inverted for a liquid-like
  trial). It changed no answer on the sweep once both orientations are
  tried, so the public `trial_k` keeps its old definition (`wᵢ/zᵢ`).
* **Skipping the screen on vapor exits** (it is the expensive one, below).
  Without it, 135 wrong answers remain instead of 31, so it stays.

### Result, cost (criterion median, `main` → this change)

| Path | `main` | now | Δ |
|---|---|---|---|
| cold two-phase flash `isothermal_n2…n8` | 2.61 / 3.35 / 4.04 / 4.65 µs | 2.65 / 3.38 / 4.06 / 4.62 µs | +1.5 / +1.1 / +0.7 / −0.7 % |
| liquid single-phase exit `isothermal_liquid_n2…n8` (new) | 2.63 / 3.87 / 4.29 / 4.67 µs | 2.90 / 4.21 / 4.66 / 5.10 µs | +10.2 / +8.7 / +8.8 / +9.1 % |
| **vapor single-phase exit** `isothermal_vapor_n2…n8` (new) | 0.225 / 0.259 / 0.291 / 0.304 µs | 0.443 / 0.547 / 0.653 / 0.753 µs | **+97 / +112 / +125 / +148 %** |
| stability, unstable feed `stability_n2…n8` | 3.95 / 5.73 / 9.33 / 6.08 µs | 4.02 / 5.85 / 9.47 / 6.28 µs | +1.8 / +2.1 / +1.5 / +3.3 % |
| **stability, stable feed** `stability_stable_n2…n8` (new) | 5.00 / 4.11 / 4.60 / 4.95 µs | 9.81 / 11.37 / 16.45 / 22.32 µs | **+96 / +177 / +258 / +351 %** |
| warm flash `isothermal_warm_n2…n8` | 0.450 / 0.603 / 0.682 / 0.724 µs | 0.484 / 0.635 / 0.715 / 0.760 µs | +7.4 / +5.3 / +4.8 / +5.1 % |
| `adiabatic_pr_binary` | 10.67 µs | 11.65 µs | +9.2 % |
| `free_water_pr_ternary` | 2.32 µs | 2.35 µs | +1.5 % |
| `envelope_pr_methane_ethane_40pts` | 532 µs | 556 µs | +4.4 % |

**These are costs, not optimizations, and they are stated as costs.** The
vapor exit was the one path that did almost no work: the cold flash called
the feed vapor from Wilson's K before it evaluated a single fugacity.
Checking it needs at least one fugacity evaluation, so the extra
0.22–0.45 µs is close to the minimum such a check can cost. Moving the pure
term onto the cached parameters took the first version
(0.478 / 0.637 / 0.793 / 0.949 µs) down to the figures above. The stable-feed
stability cost is the n + 2 trials of the multi-seed set. The flash pays it
only after the screen has already proved instability, so it falls on
`stability_analysis` callers and the non-convergence fallback.
`adiabatic_pr_binary` pays the screen at its single-phase bracket ends. The
warm flash's +5–7 % comes from a path whose logic did not change: the
converged warm start never reaches a single-phase exit. That is just past the
±5 % layout variance recorded in `SECOND_OPINION_TRIAL.md`; it is recorded
here, not explained.

### Tests

`stability::tests`:
* `pure_seeds_find_a_split_the_wilson_pair_misses` checks one of the 250 points.
* `unconverged_trials_are_judged_on_the_evidence` checks that a 200-iteration
  trial with tm < 0 counts as unstable, and that a cut-off stable run is an
  error.
* `cached_pure_ln_phi_is_the_mixture_pure_limit` covers PR, RKS and
  Patel–Teja at three states.
* `pure_screen_fires_on_an_immiscible_feed_and_never_on_a_stable_one`.

`isothermal::tests`:
* `liquid_liquid_split_behind_a_wilson_single_phase_exit_is_found` (water/n-hexane, 300 K).
* `water_condensing_out_of_a_vapor_single_phase_exit_is_found`, which needs
  the inverted orientation.
* `a_near_pure_incipient_phase_is_resolved` (150 K).
* `single_phase_check_does_not_touch_stable_or_non_cubic_feeds`.

Python (`test_m9_flash.py`): the same splits through `System.flash_pt` and
`flash_pt_batch`, `System.stability` on the liquid–liquid feed, and the new
error.

Each mutant is caught: removing the check (3 tests fail), allowing one
orientation only (2), a Wilson-only public seed set (1), requiring
convergence for an unstable verdict (1), and reading an inconclusive run as
`Stable` (1). The notebooks that touch stability or water (00, 05, 10, 11,
13, 16) execute unchanged.

---

## 14. Addendum (v0.19.0, 2026-11-01): the simultaneous (n+1) Newton for bubble/dew temperature

*Executed by Claude Code using Claude Opus 5.5. `OPTIMIZATION_NEXT_STEPS.md`
Step 2. Closes the follow-up §8 and §11 left open.*

### What changed

`flash/incipient.rs::newton_temperature_from` keeps the v0.18.0 iteration
(Newton on 1/T with exact ∂ln K/∂T, one SS step on the incipient composition)
and adds a second update rule. That rule is the full Newton step on the
(n+1) unknowns {ln K₁…ln Kₙ, ln T} of `MODERNIZATION_PLAN.md` §K
(`full_newton_step`), with the incipient phase derived from K. The Jacobian
is `δᵢⱼ + Gᵢⱼŵⱼ` in the K block, where G is the incipient phase's exact
∂ln φ̂ᵢ/∂nⱼ (`incipient_ln_phi_jacobian`: cubic → `mixture::d_ln_phi_d_n` on
that phase's root; ideal gas / ideal solution → 0). The T column is
`−T·∂ln Kᵢ/∂T`. The sum row is ±ŵ. Both rules share the v0.18.0 acceptance
test (`|ln S| < tol` and an SS composition change below `tol`, both with the
model K), so the switch changes the path, never the answer it accepts.

**When the full step is used** — all of:
1. `|ln S|` and the composition change are below 1e-2 (`FULL_NEWTON_SWITCH`).
2. The composition change is above √tol: below that, SS finishes in a step
   anyway.
3. SS is slow (`FULL_NEWTON_MIN_RATIO`): the last composition change shrank
   by less than 10×, or this is the first iteration (a caller's guess).

Once taken, the solve stays on full Newton. A full step that is singular,
non-finite or does not reduce the residual hands the rest of the solve back
to the SS rule. Model pairs without the incipient Jacobian (virial vapor at a
bubble point; activity or refinery liquids at a dew point) run the SS rule
exactly as before.

A second change on the same path: the solver called `k_values_with_derivs`,
which also computes ∂ln K/∂P — one dual evaluation per cubic phase per
iteration that the temperature solve never reads. The new crate-internal
`k_values_with_t_derivs` skips it. At n = 10 that is 0.73 of the call's
2.19 µs (component timings at the converged dew point: `k_values` 0.76 µs,
`d_ln_phi_d_t` 0.36 µs, `d_ln_phi_d_p` 0.36 µs, `d_ln_phi_d_n` 0.73 µs per
phase, 11×11 LU 0.32 µs).

### The switch, measured — and what it replaced

A full step costs about 1.7 SS iterations (it adds `d_ln_phi_d_n` and the
LU). So a full step pays only when SS contracts slowly. On the
10-component mixture SS contracts at ρ ≈ 0.03 per step from a cold start.
Four switch rules were measured, all in the same session with the T-only
derivatives (blank = not measured):

| rule | cold bubble / dew (10-comp) | `bubble_temperature_warm_n2` | C1/C2 dew warm, 2 MPa |
|---|---|---|---|
| R1: full step whenever both residuals < 1e-2 | 12.8 / **12.3** µs | | |
| R2: R1 + slow-SS ratio test | 12.3 / 9.5 µs | **+19 %** vs v0.18.0 | 4.2 µs |
| R3: R2, ratio read only after a T step < 1e-4·T | 13.6 / 9.6 µs | (fixed, by trace only) | **6.7 µs** |
| **shipped**: R2 + composition change > √tol | 12.1 / 9.8 µs | **−24 %** | 4.2 µs |

**Rejected: R1** made the cold 10-component dew point 31 % slower than the
T-only SS iteration (9.4 → 12.3 µs). **Rejected: R2** cost a two-component
warm start 19 % (3.24 → 3.87 µs): its composition was within 1.2e-6 and only
T was off, and the ratio read ≈ 1 right after the 0.5 K correction. A trace
showed 4 K evaluations against 3. **Rejected: R3** removed that misread but
lost elsewhere (2 K / 10 % guess 9.4 → 11.2 µs, C1/C2 dew warm 4.2 →
6.7 µs).

### Results — 10-component RKS alkanes, 1000 kPa (`engine/examples/saturation_warm_start.rs`)

The §11 table, rebuilt as a committed harness (mean of 3000 calls, release,
same session; v0.18.0 = this branch with `flash/incipient.rs` and
`flash/system.rs` reverted):

| guess (ΔT, ΔK) | bubble v0.18.0 | T-only derivs | **shipped** | dew v0.18.0 | T-only derivs | **shipped** |
|---|---:|---:|---:|---:|---:|---:|
| cold (Wilson) | 16.8 | 12.5 | **12.1** | 13.4 | 9.4 | **9.8** |
| exact (0, 0) | 2.8 | 2.1 | **2.1** | 2.6 | 1.9 | **2.0** |
| 0.05 K, 0.2 % | 13.9 | 9.4 | **7.9** | 13.1 | 8.9 | **7.7** |
| 0.2 K, 1 % | 13.8 | 9.3 | **7.9** | 13.1 | 8.9 | **7.5** |
| 0.5 K, 5 % | 13.9 | 9.3 | **7.9** | 13.2 | 8.8 | **7.5** |
| 2 K, 10 % | 16.4 | 10.9 | **9.4** | 15.3 | 10.3 | **9.1** |

So a realistic warm start now saves **43 %** against v0.18.0 (13.9 → 7.9 µs
bubble, 13.2 → 7.5 µs dew at 0.5 K / 5 %), where §11 measured ≈ 25–30 %. Most of
the cold-solve gain is the T-only derivatives. The full step adds ≈ 15 % on
warm starts here, where SS is already fast. The **floor is now per-iteration
cost, not iteration count**: from 0.05 K the solve takes 3 K evaluations (a
step, a correction, the acceptance check) against 5–6 before. An exact guess
still takes one.

**Near critical, where SS is slow**, the full step dominates. PR
methane/ethane 50/50, same harness style:

| P (kPa) | | v0.18.0 cold | now cold | v0.18.0 warm | now warm |
|---|---|---:|---:|---:|---:|
| 4000 | bubble / dew | 11.9 / 13.9 | 5.5 / 4.7 | 9.4 / 11.7 | 3.1 / 3.1 |
| 5500 | bubble / dew | 18.9 / 24.0 | 6.4 / 5.7 | 15.6 / 19.5 | 4.1 / 4.1 |
| 6000 | bubble | 24.8 | 6.5 | 20.8 | 4.2 |

K evaluations (test `full_newton_cuts_iterations_near_critical_and_agrees`):
cold 20 → 7, 26 → 6, 27 → 7, and warm 17 → 4, 22 → 4, 23 → 4, with the same
answers to 1e-7. Points that failed before still fail, falling through to the
bisection fallback, which returns the same `NoConvergence`: PR C1/C2 dew at
6000 kPa, and three C1/n-C10 points at 5 and 10 MPa.

### Criterion — `flash_multi`, against the pre-change baseline

| bench | n = 2 | n = 4 | n = 6 | n = 8 |
|---|---:|---:|---:|---:|
| `bubble_temperature` | −24 % | −24 % | −27 % | −27 % |
| `dew_temperature` | −30 % | −26 % | −27 % | −27 % |
| `bubble_temperature_warm` (0.5 K, 5 %) | −24 % | −38 % | −45 % | −41 % |
| `dew_temperature_warm` | −57 % | −61 % | −58 % | −56 % |
| `bubble_pressure` / `dew_pressure` | +5.5 / +5.3 % | +1.2 / +4.1 % | +0.3 / +0.5 % | +0.3 / −0.8 % |

**The pressure rows are not on the changed path.** An instrumented run of
`bubble_pressure` and `dew_pressure` on the n = 2 bench mixture never enters
`newton_temperature`, and their only use of `flash/system.rs` is the
unchanged `k_values`. The +5 % at n = 2 repeated across two runs and is
recorded as code-layout variance (the ±5 % band of the 2026-08-15 note in
`SECOND_OPINION_TRIAL.md`).

The v0.18.0 dew warm-start anomaly (warm slower than cold at N = 4 and 6) is
gone: warm is now 0.60–0.65× cold at every size.

### Tests

- `full_newton_cuts_iterations_near_critical_and_agrees`: full vs SS-only
  from the same start (cold Wilson and warm), same answer to 1e-7, and at
  most half the K evaluations.
- `full_newton_agrees_with_ss_only_across_model_pairs`: RKS binary,
  close-boiling benzene/cyclohexane, and γ-φ bubble (ideal-gas vapor).
  Never more evaluations than SS-only, and ≤ 3 on the φ-φ binary (quadratic
  convergence).
- `full_newton_is_skipped_where_no_composition_jacobian_exists`: γ-φ dew
  runs the SS rule unchanged.
- Existing: Newton vs bisection (binary, close-boiling, γ-φ, 10-component),
  warm ≡ cold from near, far, absurd and malformed guesses, the
  near-critical decline tests, Chapter IV validation.
- Mutants, each caught: full step never taken; incipient-Jacobian term
  dropped; sum-row sign; T-column sign; dew Jacobian on the vapor root and
  bubble Jacobian on the liquid root. The last two still converge (the
  acceptance test is SS's) and were caught only after the ≤ 3 evaluation
  assertion was added.

### Not done, recorded

- **γ-φ dew points** stayed on the SS rule here: no ∂ln γ/∂x was exposed.
  *Done 2026-11-14 — §16.*
- **Newton on ln P** for the pressure solves stayed open here
  (MODERNIZATION_PLAN §K). *Done 2026-11-14 — §17.*
- **Allocation:** the full step allocates its (n+1)² matrix and the
  `d_ln_phi_d_n` rows per iteration. The 11×11 LU costs 0.32 µs at n = 10,
  so this is not the floor.

---

## 15. Addendum (v0.19.0, 2026-11-01): the analytic envelope Jacobian (audit §9)

`OPTIMIZATION_NEXT_STEPS.md` Step 3. §2 deferred audit §9 until the envelope
had a benchmark; it has had one since v0.17.0, so this is the measured
version.

### What changed

`flash/envelope.rs` solved its `(n+2)×(n+2)` corrector and tangent systems
with a **forward-difference** Jacobian: n+2 further residuals per Newton
iteration, each residual two min-Gibbs ln φ̂ evaluations (incipient `w̄` and
bulk `z`). It is now exact, on the same variables
`X = (ln K…, ln T, ln P)`:

```text
  ∂gᵢ/∂ln Kⱼ = δᵢⱼ + Gᵢⱼ·w̄ⱼ                 G = ∂ln φ̂/∂n of the incipient phase
  ∂gᵢ/∂ln T  = T·(∂ln φ̂ᵢʷ/∂T − ∂ln φ̂ᵢᶻ/∂T)
  ∂gᵢ/∂ln P  = P·(∂ln φ̂ᵢʷ/∂P − ∂ln φ̂ᵢᶻ/∂P)
  ∂gₙ₊₁/∂ln Kⱼ = zⱼKⱼ,   ∂gₙ₊₂/∂Xₖ = δₖ,ₛ
```

The K block is the §14 identity. Three pieces were needed:

- **The root.** The residual uses whichever cubic root has the lower Gibbs
  energy, so the derivatives must be taken on that root. The shared min-Gibbs
  tail (`mixture::min_gibbs_from_params`) now returns the winning `PhaseId`.
  A crate-internal `ln_phi_mix_min_gibbs_root_into` /
  `flash::system::min_gibbs_ln_phi_root_into` expose it. The public
  `_into` functions are unchanged.
- **T and P in one pass.** A crate-internal `mixture::d_ln_phi_d_tp` seeds T
  and P as the two lanes of one `DualSVec64<2>`, so the mixture path runs
  once per phase instead of twice.
- **G** is the existing `d_ln_phi_d_n`: analytic for classical mixing, the
  Part 2 §8 fixed-width duals for GE rules.

Per iteration the Jacobian is now 1 `d_ln_phi_d_n` + 2 two-lane dual passes,
in place of `2(n+2)` min-Gibbs evaluations. The FD Jacobian survives as a
test-only oracle (now central differences).

### Results — `engine/examples/envelope_scaling.rs` (new), Apple M4 Pro, mean of 100 traces

| Envelope | n | points | `main` µs/trace | this change | speedup |
|---|---|---|---|---|---|
| PR C1/C2, 300 kPa, 40 max (the criterion case) | 2 | 39 | 570.7 | 314.7 | 1.8× |
| PR C1/C2, 100 kPa, closed loop | 2 | 73 | 708.1 | 329.9 | 2.1× |
| PR nC4/nC7, closed loop | 2 | 57 | 655.1 | 286.9 | 2.3× |
| PR C1–nC5, closed loop | 5 | 172 | 2 923.4 | 1 050.2 | 2.8× |
| RKS C3–nC10, closed loop | 10 | 84 | 3 380.3 | 918.2 | 3.7× |

Criterion `flash_solvers/envelope_pr_methane_ethane_40pts`: 511.8 →
259.9 µs, **−48.8 %** (p < 0.05). The gap widens with n, as the cost model
predicts: the FD Jacobian was O(n) mixture evaluations, the exact one is a
fixed number of passes.

**Same answers.** The harness's `--dump` writes every traced point. Run on
both commits, all five envelopes have the same number of points, and every
T, P and Kᵢ agrees to ≤ 7e-9 relative (the corrector tolerance is 1e-9 on
the residual). The more exact tangent did not change any spec-variable
choice or step size on these traces.

### Tests

- `analytic_jacobian_matches_finite_differences_along_the_envelope`:
  every point of the closed PR C1/C2 and nC4/nC7 loops, through the
  critical point, every continuation index, against the central-difference
  oracle to 1e-6. A point where the min-Gibbs root flips inside the ±h
  stencil makes the oracle meaningless, so it is skipped. The test requires
  ≥ 90 % of points to be compared.
- `analytic_jacobian_matches_finite_differences_for_ge_mixing_rules`:
  Wong-Sandler, MHV1 and Huron-Vidal (Wilson Gᴱ) on a ternary. This is the
  dual-number G path.
- `d_ln_phi_d_tp_matches_single_lane_passes`: classical and Wong-Sandler,
  both roots, to 1e-12.
- Mutant caught: scaling the G·w̄ term by 0.999 fails both Jacobian tests.
- `cargo test --workspace` green; the six existing envelope tests
  (closing the loop, one critical crossing, saturation-solver agreement)
  are unchanged.

### Not done, recorded

- **Allocation.** The Jacobian still builds a `DMatrix` and `Vec` rows per
  iteration, as §14's step does. At 4–11 µs per point that is not the
  floor.
- **The residual and the Jacobian evaluate the mixture separately.** The
  dual pass could also return the values, but the residual needs both roots
  for the Gibbs comparison and the Jacobian only one. Unmeasured.

---

## 16. Addendum (v0.20.0, 2026-11-14): the full Newton step for γ-φ dew points

*§16–§20 executed by Claude Code using Claude Fable 5.2. They close the open
engine items of `ROADMAP.md` Milestones 9.1 and 12.5. Baseline for every
criterion figure: `main` at `4d76d4f` (v0.19.0 plus documentation), saved in
the same session on the same machine (Apple M4 Pro); the comparison runs used
a 1 s warm-up and 3 s of measurement per bench.*

§14 left γ-φ dew temperatures on the one-SS-step update because no
∂ln γ/∂x was exposed. It is now:

- `flash::system::d_ln_gamma_d_n` gives `Gᵢⱼ = ∂ln γᵢ/∂nⱼ` at total moles 1.
  One `Dual64` pass of the generic activity code per component yields the
  unconstrained `Dᵢⱼ = ∂ln γᵢ/∂xⱼ`, and `Gᵢⱼ = Dᵢⱼ − Σₖ xₖDᵢₖ`. Exact, no
  finite differences.
- `flash::system::phase_ln_phi_jacobian` is the one place that maps a model
  pair to its composition Jacobian (ideal ⇒ zero, cubic ⇒
  `mixture::d_ln_phi_d_n`, activity ⇒ `d_ln_gamma_d_n`, virial vapor and the
  Chao–Seader family ⇒ none). The saturation solver and the flash Newton
  finish (§18) both call it.

**Result** (`harness_gamma_phi_dew`, methanol/water at 101.325 kPa, tol 1e-10;
K evaluations and mean µs of 2000 solves):

| system, start | y₁ | evals full / SS | µs full / SS |
|---|---|---|---|
| van Laar, cold | 0.1 / 0.4 / 0.7 / 0.9 | 8/8, 6/14, 6/16, 6/11 | 2.33/1.85, 2.32/2.94, 1.73/3.11, 1.80/2.11 |
| van Laar, warm (0.5 K, 5 %) | same | 4/7, 4/11, 4/13, 4/9 | 1.71/1.56, 1.37/2.19, 1.21/2.50, 1.23/1.74 |
| NRTL, cold | same | 8/8, 6/14, 7/19, 6/12 | 2.28/2.25, 2.68/3.98, 3.03/5.36, 2.69/3.33 |
| NRTL, warm | same | 4/7, 4/12, 4/15, 4/10 | 1.80/1.97, 1.80/3.41, 1.82/4.22, 1.73/2.74 |

Faster in 13 of 16 cases, by up to 57 %. **Slower in three** — both cold
solves and the van Laar warm solve at y₁ = 0.1 (+26 %, +1 %, +10 %): SS
already contracts fast there, the full steps taken save no evaluations and
each costs n extra activity passes. The switch rule is §14's, unchanged.

Tests: `gamma_phi_dew_point_takes_the_full_newton_step`,
`d_ln_gamma_d_n_matches_finite_differences` (five models; also the
Gibbs–Duhem and intensivity identities). The refinery-correlation liquids
still have no Jacobian and stay on SS
(`full_newton_is_skipped_where_no_composition_jacobian_exists`).

---

## 17. Addendum (v0.20.0, 2026-11-14): Newton on ln P for the saturation pressures

**What changed.** `incipient::temperature_iteration` became
`saturation_iteration`, generic over which of T and P is free. The pressure
solve (`newton_pressure` / `newton_pressure_from`) is the same loop with the
exact `∂ln Kᵢ/∂P` (`k_values_with_p_derivs`, which skips the temperature
dual pass): one SS step on the incipient composition plus a Newton step on
`ln P` with the exact slope `∂ln S/∂ln P`, or — near the root and where SS is
slow, by §14's rule — the simultaneous (n+1) step on `{ln K, ln P}`. With the
Raoult-law slope −1 the scalar step *is* the old `P ← P·S`. Step limit:
`|Δln P| ≤ 1`.

`solve_pressure` runs it first and falls back to the previous solver
(`solve_pressure_multiplicative`: `P ← P·S`, trivial-solution restarts, the
secant-on-ln-P inversion) whenever Newton declines — no `∂ln K/∂P` for the
pair, a wrong-sign slope, the trivial solution, `max_iter`. The temperature
path is the same code as before with `Free::Temperature`.

**Agreement and reach** (`harness_saturation_pressure_newton`: four binaries,
60 temperatures × 9 compositions each, up to and past the critical region;
"none" = neither solver answers, mostly points with no saturation pressure):

| system, point | points | agree | differ | Newton only | old only | none |
|---|---|---|---|---|---|---|
| methane/ethane PR, bubble / dew | 540 / 540 | 379 / 419 | 0 / 0 | 0 / 1 | 0 / 0 | 161 / 120 |
| CO₂/n-butane PR k = 0.13, bubble / dew | 540 / 540 | 369 / 411 | 0 / 0 | 1 / 2 | 0 / 0 | 170 / 127 |
| n-butane/n-heptane RKS, bubble / dew | 540 / 540 | 426 / 441 | 0 / 0 | 0 / 4 | 0 / 0 | 114 / 95 |
| methane/n-pentane PR, bubble / dew | 540 / 540 | 369 / 462 | 0 / 0 | 38 / 2 | 0 / 0 | 133 / 76 |

No point where the two disagree (relative 1e-6), none the old solver answers
and the new one does not, 48 the new one adds.

**Cost** (criterion `flash_multi`, RKS alkanes, n = 2 / 4 / 6 / 8):

| bench | `main` | now |
|---|---|---|
| `bubble_pressure` | 372.5 / 93.5 / 114.4 / 53.1 µs | 5.41 / 6.73 / 8.29 / 8.49 µs |
| `dew_pressure` | 18.5 / 11.0 / 24.1 / 13.9 µs | 4.33 / 3.73 / 6.13 / 4.55 µs |
| `fit_kij_pr_4pts` (a bubble pressure per residual) | 2.405 ms | 192 µs |

The `bubble_pressure` fixtures are the ones §10 recorded as expensive after
the trivial-solution fix (restarts, then the secant inversion); Newton on
`ln P` solves them directly. `fit_aij_van_laar_5pts` −7 %.

Tests: `newton_pressure_matches_multiplicative_{phi_phi,gamma_phi,ten_component_srk}`,
`newton_pressure_solves_a_point_the_multiplicative_update_cannot` (CO₂/n-butane,
310 K, x = 0.8: 6.2 MPa without the inversion),
`full_newton_pressure_agrees_with_ss_only_and_is_shorter_near_critical`,
`pressure_solve_falls_back_where_newton_has_no_derivative`,
`p_only_derivatives_match_the_full_call`; Python
`test_bubble_pressure_near_critical_is_found_directly`,
`test_saturation_pressure_round_trips_through_temperature`.

**Not done.** The full step allocates per iteration, as §14's does.

---

## 18. Addendum (v0.20.0, 2026-11-14): the Newton finish of the isothermal flash (§J, audit §6)

§5 deferred this and named the obstacle: near the critical point `ln K → 0`
and the `{ln K, β}` system is rank-deficient. The finish that was built
avoids that formulation.

**What changed** (`flash/isothermal.rs::newton_step`). The step is Newton on
the two-phase Gibbs energy in the **vapor mole numbers** `vᵢ` (per mole of
feed; `lᵢ = zᵢ − vᵢ`), Michelsen's second-order flash (Ref (19), (26) ch. 10).
The gradient is the fugacity mismatch `gᵢ = ln Kᵢ − ln Kᵢᵐᵒᵈᵉˡ = −rᵢ`, the
residual the SS loop already has, and the Hessian

```text
Hᵢⱼ = (1/β)(δᵢⱼ/yᵢ − 1 + Gⱽᵢⱼ) + (1/(1−β))(δᵢⱼ/xᵢ − 1 + Gᴸᵢⱼ)
```

uses the exact `G = ∂ln φ̂/∂n` of each phase (§16's `phase_ln_phi_jacobian`,
so γ-φ pairs are covered). `H` is the Hessian of G: positive definite at a
stable split, with no singularity as `K → 1`. The new iterate goes back into
the loop as `ln Kᵢ = ln(yᵢ/xᵢ)`, so Rachford–Rice, the acceptance test
(`‖ln Kᵐᵒᵈᵉˡ − ln K‖∞ ≤ tol` at the model K) and every exit are unchanged.

**Safeguards.** A step is taken only with 0 < β < 1, residual below
`NEWTON_SWITCH = 1e-2`, and SS contracting slower than
`NEWTON_MIN_RATIO = 0.3` per iteration (or already on Newton). It is cut to
90 % of the distance to `vᵢ = 0` or `vᵢ = zᵢ` and refused if that cut is
below one half. A step that does not reduce the residual is undone in favor
of the SS step saved beside it, and Newton is off for the rest of that solve.
The stability retries (`retry_from_trial`) stay SS + GDEM only.

**Result** (`harness_newton_finish`: the §10 60 × 60 T–P grid on PR, new vs
`newton = false` in one binary; two-phase points only):

| mixture | two-phase points | iterations new / old | Σ µs new / old |
|---|---|---|---|
| methane/ethane | 182 | 1 374 / 1 488 | 526 / 527 |
| methane/n-pentane | 994 | 7 606 / 9 623 (−21 %) | 2 326 / 2 893 (−20 %) |
| C1/C3/nC5/nC7 | 1 092 | 7 471 / 8 292 (−10 %) | 3 092 / 3 215 (−4 %) |
| 10 alkanes | 1 223 | 8 050 / 8 797 (−8 %) | 5 153 / 5 172 (0 %) |

Same phase count and the same split at every point of the four grids, with
one exception that is a label, not an answer: methane/n-pentane at
424.58 K / 9 482.7 kPa. SS + GDEM runs out of 200 iterations there and the
fallback's retry returns the split with the phases one way round
(β = 0.014); the Newton finish converges it in the main loop in 20 iterations
with them the other way (β = 0.986). Criterion `isothermal_n2…n8`:
−0.8 / −3.8 / −1.0 / −0.8 % (noise).

**So the audit's expectation and §5's were both partly right.** GDEM already
leaves most flashes at 7–10 iterations, and on an ordinary flash the finish
changes nothing measurable. It pays near the critical locus, where SS
contracts slowly.

**The switch, measured** (same harness; iterations, Σ µs for
methane/n-pentane / 10 alkanes):

| `NEWTON_SWITCH`, `NEWTON_MIN_RATIO` | C1/nC5 | 10 alkanes |
|---|---|---|
| 1e-2, 0.3 (shipped) | 7 606, 2 326 | 8 050, 5 153 (old 5 172) |
| 1e-1, 0.3 | 8 562, 2 790 | 8 022, 5 276 (old 5 277) |
| 1e-3, 0.3 | 8 188, 2 571 | 8 093, 5 229 (old 5 259) |
| 1e-2, 0.1 | 6 737, 2 482 | 7 454, **5 583 (old 5 295): +5 %** |
| 1e-1, 0.1 | 7 639, 2 886 | 7 392, **5 683 (old 5 284): +8 %** |
| 1e-2, 0.6 | 8 167, 2 479 | 8 428, 5 378 (old 5 398) |

A ratio of 0.1 takes the fewest iterations and is slower at n = 10: a step
costs two composition Jacobians and an n × n LU. **Do not lower the ratio to
chase the iteration count.**

Tests: `newton_finish_gives_the_ss_answer` (n = 2, 4, 10; PR and RKS),
`newton_finish_gives_the_ss_answer_gamma_phi`,
`newton_finish_cuts_iterations_near_the_critical_locus`,
`newton_step_converges_quadratically`. `non_convergence_points_now_resolve`
now allows a genuine split to come from the main loop.

**Not done.** The step allocates (two `Vec<Vec>` Jacobians and a `DMatrix`);
it runs at most a few times per solve. No trust region beyond the safeguards
above.

---

## 19. Addendum (v0.20.0, 2026-11-14): a γ-φ flash no longer trusts Wilson's single-phase verdict

Found while writing §18's γ-φ test. A cold flash exits "single phase" when
Rachford–Rice has no root under the starting K, and that K is Wilson's —
built from Tc, Pc and ω. A γ-φ model's K comes from its own Psat
correlations and activity coefficients. Where the two disagree about which
side of a bubble or dew point a state is on, the flash returned Wilson's
answer without evaluating the model once. §13 fixed the cubic case
(`single_phase_check`); the non-cubic path had no check.

The reproduction is the fixture of `flash_gamma_phi_activity_liquid` (Wilson
liquid, ideal-gas vapor): at 350 K every pressure between its dew and bubble
pressures came back as vapor, iterations 0. Its Antoine constants and its
critical constants are not mutually consistent, which is what makes Wilson's
K wrong by enough; for a component whose constants agree the gap is confined
to a band next to the saturation curve. Not swept.

**Fix** (`ss_gdem`): on a no-root exit of a non-cubic system, if the model
has not yet produced a K, re-seed once from the model's K at `x = y = z` and
continue. One K evaluation, only on that exit. (For a cubic pair that K is
identically 1, which is why the cubic path needs §13's check instead.)

Test: `gamma_phi_wilson_single_phase_verdict_is_checked_against_the_model`
(fails without the re-seed, with the Newton finish on or off). Criterion
`k_values_gamma_phi_n4` unchanged; no γ-φ single-phase flash bench exists.

---

## 20. Addendum (v0.20.0, 2026-11-14): the 31 water/hydrocarbon points §13 left

§13's pure-component screen proves instability only for a near-pure incipient
phase, and it left 31 wrong single-phase answers where the incipient phase is
a mixture. Measured on those points (32 on this build): the incipient phase
holds 17–83 % water, and the smallest pure-trial tangent-plane distance is
positive but small — between 0.006 and 0.24 — against 0.3–3 for most stable
single-phase points.

**What changed.** `pure_component_screen` now returns the smallest pure tm.
`single_phase_check` runs the full multi-seed stability test when it is
below `SCREEN_MARGIN = 0.3`, not only when it is negative. The verdict stays
rigorous in what it reports: a split is returned only if a trial reaches
tm < 0 and the retry converges to two phases. **The margin is empirical.** It
decides where to look, and a split behind a larger pure tm is still missed.

**Result** (`flash_stability_sweep`; wrong single-phase answers confirmed by
a re-flash from the trial K):

| grid | margin off | margin 0.3 |
|---|---|---|
| hydrocarbons, 6 mixtures, 21 600 points | 0 missed, 0 spurious | identical |
| water/hydrocarbon, the §13 set, 14 400 points | 32 | **0** |
| held-out water/hydrocarbon, 8 cases, 28 800 points | 87 | **1** |

The held-out cases played no part in choosing 0.3: other water fractions and
kij, water/toluene, and a four-component mixture (`held_out_cases` in the
harness). The one remaining miss is on water/toluene.

**Cost.** The full test costs n + 2 trials on a stable feed, paid on every
single-phase exit inside the margin, which is a band next to the phase
boundary. *(Correction, 2026-11-14, §22: that last clause is wrong for a feed
dominated by one component. The pure-trial tm contains −ln zᵢ, which is 0.29
at zᵢ = 0.75, so such a feed is inside the margin over its whole single-phase
region. None of the benches below has such a feed, which is how it was
missed.)* The single-phase benches sit outside it and do not move
(`isothermal_liquid_n2…n8` +0.9 / −3.2 / −0.8 / +0.7 %, `isothermal_vapor`
−3.4 / −4.0 / +4.7 / −1.1 %). The adiabatic flash does, because its bracket
ends are single-phase states next to the boundary:

| bench | `main` | now |
|---|---|---|
| `adiabatic_pr_binary` | 9.41 µs | **14.56 µs (+55 %)** |

With the margin set to 0 that bench is back at 9.47 µs, so the margin is the
whole of it. This is a cost, stated as one.

**Tried and rejected.** The Wilson pair alone (2 trials) inside the margin:
`adiabatic_pr_binary` +29 % instead of +55 %, but 10 of the 32 and 24 of the
87 misses remain. The pure seeds are what finds them.

Tests: `a_mixed_incipient_phase_behind_a_quiet_screen_is_found` (water/n-decane,
546.61 K, 5 156 kPa; asserts the screen is quiet there), Python
`test_flash_finds_a_split_with_a_mixed_incipient_phase`.

**Still open.** Three-phase (VLLE) answers, as in §13. A rigorous version of
the trigger — full stability on every single-phase exit — is the §10 cost
question and is not what was built.

## 21. Addendum (v0.20.0, 2026-11-14): three results that did not mean what they said

Reported from outside the repo by a consumer drawing phase diagrams of
methane/n-pentane (PR, kij = 0). All three reproduce on `main` as well as on
the §16–§20 branch, so none is a regression from that work. None is a
performance change; they are recorded here because §10–§13 and §20 are where
the flash's wrong-answer history lives.

### 21.1 `critical_point` returned a non-physical root as `Ok`

At 85 % methane the 2-D Newton converges, to 1e-8, on a root of the
Heidemann–Khalil conditions at **10.9 K and −142 543 kPa**. The conditions
are local and have such roots; the solver returned whatever it found.

Fix (`flash/critical.rs`): the Newton is `solve_from`, and `critical_point`
vets its result — positive finite pressure, T above half the lightest
component's Tc, and no conclusive *unstable* from `stability_analysis` at
(Tc, Pc) — and on a rejection or a failure re-seeds from Heidemann & Khalil's
own start, V = 4·b_mix at 1.5, 1.2, 1.0, 2.0 × the mole-fraction-average Tc.
The first seed is the old one, so an answer that was right is unchanged.

545 evenly spaced compositions per binary, default seed:

| binary (PR) | negative P, `main` | failed, `main` | negative P, now | failed, now |
|---|---|---|---|---|
| methane/n-pentane | 11 | 51 | **0** | 25 |
| methane/propane | 19 | 49 | **0** | 2 |
| methane/n-butane | 15 | 67 | **0** | 4 |
| methane/n-heptane | 19 | 36 | **0** | 32 |
| ethane/n-heptane | 1 | 4 | **0** | 0 |
| methane/ethane, propane/n-pentane, CO₂/n-butane | 0 | 0 | 0 | 0 |

RKS gives the same picture (16–21 negative-pressure answers per methane
binary on `main`, none now).

The failures that remain for methane/n-pentane are deliberate. Before the
stability check was added the seed ladder alone left 7; 18 more answers were
then refused because the stability test proves the feed splits at the
returned point (TPD −1e-3 to −7e-3, all above 96 % methane, near 193 K).
Those are roots inside the two-phase region. An error there is the correct
output; a Tc that no experiment could observe is not.

**Cost.** The stability check is the expensive part, and its iteration cap
is what sets the price. Caps of 50, 200 and 2 000 reject exactly the same
roots on methane/n-pentane and methane/n-heptane (545 compositions each), so
the cap is 50:

| bench | `main` | cap 2 000 | cap 200 | cap 50 (shipped) |
|---|---|---|---|---|
| `critical_point_n2` | 5.36 µs | 1 039 µs | 113 µs | **33.2 µs** |
| `critical_point_n4` | 21.3 µs | 1 847 µs | 210 µs | **69.9 µs** |
| `critical_point_n6` | 51.4 µs | 3 035 µs | 360 µs | **130 µs** |
| `critical_point_n8` | 113 µs | 4 519 µs | 568 µs | **229 µs** |

So a critical point costs 2–6× what it did. That is the price of not
returning a root the stability test can disprove; the first draft, at a cap
of 2 000, cost 40–190× and was rejected.

**Limit of the check.** At a true critical point the tangent-plane trials
converge slowly and `stability_analysis` usually returns `NoConvergence`
(519 of 538 accepted points). That is treated as "not disproved", so the
check can reject a root but cannot certify one.

### 21.2 The flash could return two identical phases

A converged ln-K residual with K ≡ 1 passed as a two-phase result whenever
Rachford–Rice returned a β in [0, 1] for it — and with K = 1 ± 1e-13 any β is
a root. On a 3 × 126 × 196 grid (z₁ = 0.5, 0.7, 0.85; 250–500 K; 0.5–20 MPa):
**5 such results on `main`, 7 on the §18 branch, 0 now.** Example: z₁ = 0.5,
476 K, 15 500 kPa, K = [1.00000000000003, 0.99999999999997], β = 0.

Fix (`isothermal::ss_gdem`): a converged solve with every |ln Kᵢ| below
`TRIVIAL_LN_K = 1e-6` takes the single-phase exit (and so the single-phase
check of §13). The saturation solvers have had the equivalent rule since
v0.17.1 (§10).

### 21.3 The single-phase liquid/vapor label was noise

`single_phase` set β from the sign of Σ zᵢ(Kᵢ − 1) under the last K. Away
from the phase boundary that K is Wilson's and the sign is meaningful. Near
and above the critical locus K has collapsed to 1 ± 1e-15 and the sign is
rounding error. Counting changes of label between neighboring pressures on
the same grid: **3 974 on `main`, 4 009 on the §18 branch, 114 now** — at
most one per isotherm and composition, which is what a boundary looks like.

This was not only cosmetic: `flash_adiabatic` passes the label to
`phase_enthalpy_entropy` as the cubic root to use, so where the cubic has
three roots a wrong label is the metastable root's enthalpy.

Fix (`mixture::single_phase_label`, called from `isothermal::single_phase`
when both phases use the same cubic): with two distinct physical roots, the
lower-Gibbs one; with one root, liquid if v/b is below the EOS's own critical
value Zc/Ω_b, with Zc = (1 + Ω_b(1 − k1))/3 (3.951 for PR, 3.847 for RKS; 3.9
assumed for the three-parameter cubics, whose value is component-dependent).
The two cases agree where they meet. Above the critical point the line this
draws is a convention; there is no physical boundary there. γ-φ and
mixed-model systems keep the K-sign rule — their K comes from two different
models and does not collapse.

**Cost.** The label needs the feed's cubic root, which the K-sign rule did
not: one mixture-parameter build and one cubic solve per single-phase exit.

| bench | `main` | §18 branch | now |
|---|---|---|---|
| `isothermal_vapor_n2` | 0.438 µs | 0.423 µs | **0.541 µs** |
| `isothermal_vapor_n4` | 0.554 µs | 0.527 µs | **0.660 µs** |
| `isothermal_vapor_n6` | 0.644 µs | 0.672 µs | **0.783 µs** |
| `isothermal_vapor_n8` | 0.733 µs | 0.724 µs | **0.894 µs** |
| `isothermal_liquid_n2…n8` | 2.79 / 4.18 / 4.58 / 4.94 µs | 2.82 / 4.02 / 4.54 / 4.95 µs | 2.85 / 4.05 / 4.52 / 5.06 µs |
| `adiabatic_pr_binary` | 9.41 µs | 14.56 µs | 14.97 µs |

+0.11 to +0.17 µs on the vapor exit (the cheapest path in the flash, so
+17…+28 % of it); lost in the noise on the liquid exit and on two-phase
solves (`isothermal_n2…n8` 2.47 / 3.16 / 3.84 / 4.43 µs against 2.60 / 3.34 /
4.03 / 4.49 on `main`). Not tried: reading the root from the flash's (T, P)
cache instead of rebuilding the mixture parameters.

### 21.4 Seen while reproducing, not fixed

The same grid has **27 `NoConvergence` flashes** (35 on `main`), all within a
few kelvin of the critical locus, where the §12 fallback's stability test
also runs out of iterations. They are honest errors, not wrong answers.

Tests: `critical::tests::{a_non_physical_root_is_not_returned,
methane_n_pentane_locus_is_physical_or_an_error,
a_root_inside_the_two_phase_region_is_refused}`,
`isothermal::tests::{a_converged_split_never_has_identical_phases,
single_phase_label_does_not_speckle}`,
`mixture::tests::single_phase_label_follows_the_state`, and four Python tests
under "What a result means" in `python/tests/test_m9_flash.py`.

## 22. Addendum (v0.20.1, 2026-11-14): the §20 margin made phase maps 1.2–2.2× slower

Reported by an outside consumer the day v0.20.0 was released: a 96 × 64 P–T
phase map (6 144 flashes) took two to three times as long as on v0.19.0 in
the WebAssembly build. Reproduced natively with a harness that is now in the
tree (`engine/examples/phase_map_timing.rs`), bisected to the §20 margin, and
fixed without touching the margin.

### 22.1 What was wrong

The §20 trigger is "smallest pure-trial tm < 0.3". The pure-trial distance is

```text
tmᵢ = ln φᵢ(pure) − ln zᵢ − ln φᵢ(z)
```

and for a component that behaves nearly ideally the φ terms cancel, leaving
−ln zᵢ. At zᵢ = 0.75 that is 0.29. So a feed with one component above ≈ 74 %
is inside the margin **everywhere** in its single-phase region, not in a band
next to the phase boundary as §20 said. On the five-component map (75 %
methane) 4 571 of 4 682 single-phase cells ran the full n + 2-trial stability
test. No criterion bench has a feed like that, and the cost recorded in §20
(`adiabatic_pr_binary` +55 %) was the only one that showed.

### 22.2 Tried and rejected: a more selective trigger

Every single-phase check on the three §20 sweeps and on the five phase maps
was logged with each component's (zᵢ, tmᵢ) and whether the full test then
found a split. 120 of the splits are hidden from the pure screen (smallest
tm > 0) and are what the margin exists to find. Candidate triggers, counted
on that log (ln γᵢ = −ln zᵢ − tmᵢ):

| trigger | hidden splits found | stable sweep points sent to the full test | phase-map cells sent |
|---|---|---|---|
| min tm < 0.3 (as built) | 119 / 120 | 6 524 / 32 062 | 11 412 / 22 319 |
| some i with tmᵢ < 0.3 and ln γᵢ > 0.05 | 115 | 1 518 | 9 043 |
| some i with tmᵢ < 0.3 and ln γᵢ > 0.3 | 92 | 1 262 | 996 |
| some i with tmᵢ < 0.3 and zᵢ < 0.6 | 91 | 1 193 | 662 |
| min tm < 0.3 and max ln γ > 0.5 | 104 | 2 104 | 4 883 |
| min tm < 0.3 and max ln γ > 1.0 | 57 | 1 322 | 2 004 |

No rule keeps the splits and drops the cells: the hidden splits (water/benzene
20/80 near 500 K, for one) have the same pure-trial numbers as an ordinary
state near a phase boundary. A trigger built from the pure trials cannot tell
them apart, so the trigger stays as §20 left it. Do not re-propose a
"normalized" margin without a feature that is not on this list.

### 22.3 What was built: the trivial-solution exit in the stability trials

The cost was not the number of trials but their length. `run_trial` iterated
every trial to a step below 1e-9, and on a stable feed almost every trial is
on its way back to the feed: on the phase maps 93 % of all trial iterations
were spent in trials that ended trivial, ≈ 24 iterations each.

`stability::run_trial` now stops such a trial with Michelsen's test (ref. 19,
Part I): with kᵢ = ln Wᵢ + ln φᵢ(W) − dᵢ,

```text
tm = 1 + Σ Wᵢ(kᵢ − 1),   r = 2·tm / Σ (Wᵢ − zᵢ)·kᵢ
```

and a trial with tm < 1e-3 and |r − 1| < 0.2 is trivial. Near the feed tm is
quadratic in (W − z), which makes r → 1; a trial heading for another
stationary point does not hold r there. Because Wᵢ was set to
exp(dᵢ − ln φᵢ(previous W)), kᵢ is the change in ln φᵢ between two
iterations, so the test takes no logarithm. (A first version that computed
ln Wᵢ measured +5…+10 % on `critical_point_n4…n8`; the version without it is
within noise there.)

This applies to every caller of the stability test — the public
`stability_analysis`, the §12 fallback, the §13/§20 check — not only inside
the margin.

### 22.4 Results — Apple M4 Pro, native release build, same session

Phase maps (`phase_map_timing`, best of three, PR, kij = 0):

| mixture | v0.19.0 | v0.20.0 | now |
|---|---|---|---|
| methane/ethane 50/50 | 22.5 ms | 26.6 ms | **22.0 ms** |
| CO₂/n-butane 60/40 | 20.7 ms | 25.2 ms | **20.0 ms** |
| methane/n-butane 70/30 | 68.5 ms | 108.7 ms | **56.5 ms** |
| methane/n-pentane 70/30 | 78.7 ms | 134.9 ms | **63.3 ms** |
| C1/C2/C3/nC4/nC5, 75 % methane | 99.4 ms | 219.9 ms | **99.3 ms** |

Criterion against the v0.20.0 code (`--warm-up-time 1 --measurement-time 3`):

| bench | v0.20.0 | now |
|---|---|---|
| `stability_stable_n2 … n8` | 9.5 / 11.0 / 15.9 / 21.3 µs | **2.5 / 3.2 / 4.6 / 6.4 µs** (−70…−73 %) |
| `stability_n2 … n8` (unstable feed) | 3.9 / 5.7 / 9.1 / 6.0 µs | **1.8 / 2.3 / 3.4 / 3.5 µs** (−42…−63 %) |
| `adiabatic_pr_binary` | 15.4 µs | **12.9 µs** (−16 %) |
| `isothermal_liquid` / `_vapor` / `_warm`, n2…n8 | | within ±1.5 % |
| `critical_point_n2 … n8` | | +0.9…+3.5 % (two of four outside noise) |

(The v0.20.0 column of the first three rows is derived from the measured time
and criterion's reported change.) `adiabatic_pr_binary` is still above the
9.41 µs it had before §20: the margin's trials are shorter, not gone.

**Answers.** The `flash_stability_sweep` table is unchanged in every count
(0 / 0 / 6 missed, the same 87 + 7 fallback answers); its stability errors go
4 → 1, 1 → 1 and 1 → 0. On the five phase maps every cell has the same phase
count, β and label as v0.20.0 except one: 269.26 K, 11 433 kPa on the
five-component map was `NoConvergence` and is now single phase. A stability
run of 200 000 iterations with the v0.20.0 code says stable there, and the
next cell (272.58 K) is unstable by tm = −6e-5 and is still found.

**The consumer's own check** (its script, run against WebAssembly builds of
all three versions): map times 57 / 50 / 136 / 152 / 178 ms on v0.19.0,
62 / 61 / 270 / 292 / 509 ms on v0.20.0, **56 / 50 / 116 / 127 / 173 ms**
now; failed cells per map 1 / 0 / 2 / 3 / 3, then 0 / 0 / 2 / 1 / 3, now
**0 on all five**.

### 22.5 Not changed

`critical_point` is 5–6× slower than v0.19.0 (6 → 34 µs on a binary). That
is §21.1's vetting, it is what stops the non-physical roots, and this change
does not touch it. The §20 margin is still empirical and still fires over
the whole single-phase region of a feed dominated by one component; it is
now cheap there (the 75 %-methane map's median single-phase cell: 5.5 µs on
v0.19.0, 25 µs on v0.20.0, 8.1 µs now), not free.

Tests: `stability::tests::a_trial_returning_to_the_feed_is_stopped_but_a_shallow_split_is_kept`,
Python `test_stability_stops_a_trial_that_is_returning_to_the_feed`.

---

## 23. Addendum (v0.21.0, 2026-12-31): azeotropic splits returned as one phase

Found by comparing v0.20.1 with an independent flash on ethane/CO₂ 50/50: 76
of about 85 two-phase points came back as "single phase", with no error.
`System.stability` said "unstable" at the same points, so the engine
disagreed with itself.

### 23.1 Two defects

1. **The check did not run.** Rachford–Rice has no root when every Wilson Kᵢ
   is on the same side of 1, so the flash exits before it evaluates a
   fugacity. That exit is guarded by the pure-component screen (§13, §20). A
   pure-trial tm contains −ln zᵢ, which is 0.69 at 50 %, and an azeotropic
   mixture is not non-ideal enough to bring it under 0.3. The real boundary
   lies outside Wilson's window, and nothing looked there.
2. **The retry could not reach a liquid–liquid split.** It kept `y` on the
   vapor cubic root. Where both phases are liquids and both roots exist, the
   iteration cannot converge to the split the stability test has just proved.
   Cold CO₂/n-butane and n-hexane/ethanol stayed single-phase for this reason.

### 23.2 What was built

- `isothermal::wilson_window_distance` and `WILSON_MARGIN = 1.0`: the full
  stability test also runs when P is within a factor of e of Wilson's own
  bubble/dew window. The pure screen is unchanged and covers what is further
  away (strong immiscibility).
- `retry_from_trial` puts **each phase on its lower-Gibbs root**, as the
  stability test does, and runs once instead of in two K orientations. It then
  names `y` the phase with the larger molar volume. Systems whose vapor and
  liquid use different models keep the old retry.
- `flash_adiabatic` evaluates the enthalpy of `y` on its lower-Gibbs root. On
  the vapor root, a liquid–liquid split carried a heat of vaporization that is
  not there.

### 23.3 Results: `flash_stability_sweep`

"Missed" = the flash says one phase and a trial phase has tm < 0; "confirmed" =
a split was then found there.

| set | points | missed / confirmed before | after |
|---|---|---|---|
| hydrocarbons | 21 600 | 0 / 0 | 0 / 0 |
| water/hydrocarbon | 14 400 | 0 / 0 | 0 / 0 |
| held-out water | 28 800 | 6 / 1 | 0 / 0 |
| azeotropic (5 binaries) | 60 000 | 501 / 468 | **0 / 0** |
| held-out azeotropic (6 binaries) | 72 000 | 309 / 237 | **0 / 0** |

Two-phase counts on the first three sets are unchanged. One held-out
azeotropic point (CO₂/propane) is still `NoConvergence`.

Answers were also compared with the global Gibbs minimum of a binary found by
brute force (convex hull over composition). CO₂/n-butane 190–218 K: 2 444 of
12 000 points were not the global minimum with the old retry, 13 are now.

Warm-started and cold batches agree better too (3 000 points each, points
that differ in phase count or β): n-hexane/ethanol 239 → 1, water/n-hexane
1 441 → 429, CO₂/n-butane 676 → 4 on an ascending sweep. On a descending
sweep CO₂/n-butane goes 42 → 572: the same two liquids with the names `x` and
`y` exchanged, none with a different Gibbs energy.

### 23.4 Margin and retry: what was measured

Confirmed misses on the two azeotropic sets, by margin (old retry):

| margin | 0.1 | 0.2 | 0.3 | 0.5 | 0.7 | 1.0 | 1.5 | always |
|---|---|---|---|---|---|---|---|---|
| confirmed misses | 674 | 453 | 142 | 0 | 0 | 0 | 0 | 0 |

1.0 is headroom over 0.5. Running the test on **every** exit found nothing
more and cost more (methane/ethane map 35.9 ms against 30.8 ms), so it was
rejected.

Rejected retry variants: the old one alone (misses the liquid–liquid splits);
the old one first, then the lower-Gibbs one (nothing missed, but 114 instead
of 13 points are not the global minimum); the lower-Gibbs one in both
orientations (identical to one).

### 23.5 Cost — Apple M4 Pro, same session, against v0.20.1

| | v0.20.1 | now |
|---|---|---|
| phase map, methane/ethane | 23.6 ms | 29.3 ms (+24 %) |
| phase map, CO₂/n-butane | 21.7 ms | 25.7 ms (+18 %) |
| phase map, methane/n-butane | 61.5 ms | 61.0 ms |
| phase map, methane/n-pentane | 69.2 ms | 65.9 ms |
| phase map, five components | 109.2 ms | 102.8 ms |
| `isothermal_liquid_n2` | 2.89 µs | 5.18 µs (**+79 %**) |
| `isothermal_liquid_n4 … n8` | | +1.0…+2.2 % |
| `isothermal_vapor_n2 … n8` | | +2.3…+6.2 % |
| `isothermal_n*`, `isothermal_warm_n*` | | −0.5…+1.8 % |
| `adiabatic_pr_binary` | 12.91 µs | 16.29 µs (**+26 %**) |
| `free_water_pr_ternary` | 2.22 µs | 2.27 µs |

The two large rows are flashes that are now inside the margin and pay for the
stability trials. With the trigger off they measure 2.91 and 13.4 µs; a
margin of 0.5 leaves the adiabatic one at 16.3 µs. The five phase maps are
bit-identical to v0.20.1.

### 23.6 Still open

- A converged two-phase answer is not itself checked. In a three-phase region
  the flash returns one of the possible two-phase splits, and warm and cold
  runs can return different ones (the 429 water/n-hexane points above).
- Below about 200 K a few splits of CO₂ and H₂S mixtures with methane are not
  the lowest-Gibbs split (at most 23 of 1 600 points per mixture).
- Both margins are empirical.

Tests: `isothermal::tests::{an_azeotropic_split_behind_a_wilson_single_phase_exit_is_found,
a_split_into_two_liquids_is_reached_by_the_retry, a_mixed_eos_system_keeps_the_fixed_root_retry,
a_near_pure_incipient_phase_is_resolved}`,
`adiabatic::tests::a_liquid_liquid_split_is_not_given_a_vapor_enthalpy`, Python
`test_flash_finds_splits_wilson_calls_single_phase`. Removing the trigger, the
lower-Gibbs retry or the enthalpy root each fails at least one of them.

---

## 24. Addendum (unreleased, 2026-12-31): saturation pressures up to the critical point

Executed by Claude Code using Claude Opus 5.6.

### 24.1 The defect

For CO₂/n-butane (57.45 % CO₂, PR, k = 0.1357, Tc = 368.2 K) `bubble_pressure`
returned `NoConvergence` from about 357 K up, although the bubble point
exists. Found by comparison with the 1989 program, which answers there
(`PASCAL_VB6_COMPARISON.md` §11). All three solvers failed for one reason:
they start from Wilson's pressure, which near the critical point is 50–80 % too
high (11 800 kPa against 7 788 at 357.57 K). Newton leaves the two-root region,
`P ← P·S` contracts too slowly for 200 iterations, and the inversion of the
saturation temperature finds no first point.

### 24.2 The fix

`incipient::continuation_pressure`, tried after Newton and before `P ← P·S`:
step down in T by 6 % until Newton answers, then follow the saturation curve up
with the predictor–corrector of `trace_envelope` (§15; its loop is now the
struct `Walk`, shared by both) until it crosses T, and correct there with T
prescribed. Two checks are load-bearing:

- **The branch.** The lead component's ln K must keep its sign. It flips at the
  critical point; without the check, temperatures above Tc return a dew
  pressure as a bubble pressure. A step that jumps over the critical point is
  retaken four times shorter, so answers reach to 0.1 K below Tc.
- **The roots.** The walk uses the lower-Gibbs root of each phase. The answer
  must also satisfy the K-values on the liquid and vapor roots. Five
  hexane/water points failed this: the "liquid" given was in fact the vapor.

### 24.3 Measured

Sweep of nine mixtures (C1/C2, C1/C4, C1/C10, CO₂/C3, CO₂/C4, CO₂/C2, C1/H₂S,
hexane/water, a five-component gas), 19 compositions × 30 temperatures ×
bubble and dew. Of the points Newton declines:

| | points |
|---|---|
| old and new agree (1e-5) | 91 |
| old and new differ | 0 |
| only the old solver answers | 0 |
| only the continuation answers | 435 |
| neither (mostly above the critical temperature) | 2 773 |

Time on those points, all nine mixtures: 1.3 s with the continuation, 5.1 s
with the old fallback. One near-critical point: about 50 µs (0.3 ms within
1 K of Tc), against 2.5 ms for the old failure. A point with no answer now
costs both. The `*_pressure_n*` benchmarks, where Newton answers, are within
2 %.

### 24.4 `fit_kij`

Each bubble point that failed cost 1e12 kPa², so on the full Table 4.11 the
search stopped at k = 0.1138, where the failures began. With every point
solved it gives 0.1347 (Ekilib's constants) from any bracket. **Rejected:** a
softer penalty, `p_exp²` per missing point. It changes nothing: a point that
exists only for k ≤ 0.09 still holds the fit there, because any penalty worse
than a poor fit is a constraint. That constraint is right when the measured
point exists.

Tests: `incipient::tests::{saturation_pressure_is_solved_up_to_the_critical_point,
no_bubble_pressure_above_the_critical_temperature, continuation_agrees_with_newton,
a_swapped_phase_pair_is_not_returned_as_a_bubble_point}`,
`kij_regression::tests::full_table_4_11_is_fitted_from_any_bracket`. Removing
the continuation, the branch check, the root check or the shorter step each
fails at least one of them.

---

## References

- [`optimizations_audit.md`](optimizations_audit.md) — the external audit this responds to
- [`OPTIMIZATION_AUDIT_HISTORY.md`](OPTIMIZATION_AUDIT_HISTORY.md) — provenance, and what the audit got right and wrong
- [`PERFORMANCE_PROPOSAL.md`](PERFORMANCE_PROPOSAL.md) — the accepted Track A–E plan the audit was asked to critique
- [`MODERNIZATION_PLAN.md`](../MODERNIZATION_PLAN.md) §F, §I, §J — Rachford-Rice, stability, and the SS→Newton scheme
