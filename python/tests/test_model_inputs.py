"""Wrong numbers and crashes found by the 2026-12-31 code review.

Each test pins one defect that used to return a plausible wrong value, or a
``PanicException`` that ``except Exception`` cannot catch. The thermodynamic
ones compare against an identity, not a stored number.
"""

import math
from dataclasses import replace

import numpy as np
import pytest

import vle
from vle import System
from vle.components import get

R = 8.31451  # kJ/(kmol·K)
NRTL = dict(activity="nrtl", aij=[[0.0, -1000.0], [3500.0, 0.0]], alpha=0.3)


def gamma_phi(names, **kw):
    kw.setdefault("liquid_model", "activity" if "activity" in kw else "ideal")
    return System(names, vapor_model="ideal", **kw)


# ── γ-φ liquid entropy ────────────────────────────────────────────────────


def test_gamma_phi_liquid_entropy_does_not_depend_on_pressure():
    s = gamma_phi(["water"])
    values = [s.enthalpy_entropy(300.0, p, [1.0], "liquid")[1] for p in (10.0, 100.0, 1000.0)]
    assert values == pytest.approx([values[0]] * 3, abs=1e-9)


@pytest.mark.parametrize("model", [{}, NRTL])
def test_gibbs_energies_agree_at_the_bubble_point(model):
    # At equilibrium G of the liquid is the sum of x_i times the vapor's
    # chemical potentials. The entropy error showed up here as 0.2-0.4 RT.
    names, x, t = ["methanol", "water"], [0.4, 0.6], 340.0
    s = gamma_phi(names, **model)
    b = s.bubble_pressure(x, t)
    h, entropy = s.enthalpy_entropy(t, b.value, x, "liquid")
    y = [k * xi for k, xi in zip(b.k, x)]
    mu = []
    for name, yi in zip(names, y):
        hv, sv = gamma_phi([name]).enthalpy_entropy(t, b.value, [1.0], "vapor")
        mu.append(hv - t * sv + R * t * math.log(yi))
    g_vapor = sum(xi * m for xi, m in zip(x, mu))
    assert abs(h - t * entropy - g_vapor) / (R * t) < 1e-3


def test_gamma_phi_entropy_slope_is_cp_over_t():
    s, x, t, d = gamma_phi(["methanol", "water"], **NRTL), [0.4, 0.6], 340.0, 1e-3
    up, down = (s.enthalpy_entropy(t + e, 101.325, x, "liquid")[1] for e in (d, -d))
    assert t * (up - down) / (2 * d) == pytest.approx(s.phase_cp(t, 101.325, x, "liquid"), rel=1e-6)


# ── OL-family temperature derivatives ─────────────────────────────────────


@pytest.mark.parametrize("eos", ["PROL1998", "RKOL1998", "VdWOL1998"])
@pytest.mark.parametrize(("phase", "p"), [("liquid", 1000.0), ("vapor", 50.0)])
def test_ol_family_temperature_derivatives(eos, phase, p):
    s, x, t, d = System(["n-butane", "n-heptane"], eos=eos), [0.5, 0.5], 350.0, 1e-3
    up, down = s.ln_phi(t + d, p, x, phase), s.ln_phi(t - d, p, x, phase)
    fd = [(a - b) / (2 * d) for a, b in zip(up, down)]
    assert s.d_ln_phi_d_t(t, p, x, phase) == pytest.approx(fd, rel=1e-6)
    h = [s.enthalpy_entropy(t + e, p, x, phase)[0] for e in (d, -d)]
    assert s.phase_cp(t, p, x, phase) == pytest.approx((h[0] - h[1]) / (2 * d), rel=1e-6)


# ── Component constants of the EOS variants ───────────────────────────────


def test_valderrama_uses_the_critical_compressibility():
    # n-Hexane at its normal boiling point; 217 kPa while zc was dropped.
    p = System(["n-hexane"], eos="VdWVald1989").bubble_pressure([1.0], 341.9).value
    assert p == pytest.approx(101.325, rel=0.02)
    with pytest.raises(ValueError, match="zc"):
        System([replace(get("n-hexane"), zc=0.0)], eos="VdWVald1989")


@pytest.mark.parametrize("eos", ["RKSmn1980", "PRMmn1989", "RKSATmn1995", "PRATmng1997"])
def test_fitted_variants_need_their_constants(eos):
    with pytest.raises(ValueError, match="m_polar"):
        System(["n-hexane"], eos=eos)
    # α = 1 at every temperature without them: these must change the answer.
    c = replace(get("n-hexane"), m_polar=0.9, n_polar=0.1, g_polar=1.0)
    assert System([c], eos=eos).bubble_pressure([1.0], 341.9).value < 300.0


def test_prsv_k1_reaches_the_engine():
    # Stryjek & Vera's kappa_1 for water, at its normal boiling point.
    with_k1 = System([replace(get("water"), prsv_k1=-0.06635)], eos="prsv")
    assert with_k1.bubble_pressure([1.0], 373.15).value == pytest.approx(101.325, rel=0.005)


# ── Missing or unusable model parameters ──────────────────────────────────


@pytest.mark.parametrize(
    ("names", "kw", "message"),
    [
        (["methanol", "water"], dict(activity="wilson"), "aij"),
        (["methanol", "water"], dict(activity="van_laar"), "aij"),
        (["methanol", "water"], dict(activity="nrtl", aij=[[0, 1], [1, 0]]), "alpha"),
        (["methane", "acetone"], dict(activity="wilson", aij=[[0, 100], [100, 0]]), "volume"),
        (["acetone", "methanol", "water"], dict(activity="margules", aij=np.zeros((3, 3))), "binary"),
        (["benzene", "cyclohexane"], dict(activity="scatchard_hildebrand"), "solubility"),
    ],
)
def test_incomplete_activity_model_is_a_value_error(names, kw, message):
    with pytest.raises(ValueError, match=message):
        gamma_phi(names, **kw)


def test_free_activity_functions_check_their_inputs():
    e = vle._engine
    with pytest.raises(ValueError):
        e.activity_ln_gamma(e.ActivityModel.VanLaar, 0, [0.5, 0.5], [])
    with pytest.raises(ValueError):
        e.activity_ln_gamma(e.ActivityModel.VanLaar, 2, [0.5, 0.5], [[0, 1], [1, 0]])


def test_asymmetric_kij_is_rejected_except_for_2vdw():
    names, k = ["carbon dioxide", "n-butane"], [[0.0, 0.2], [0.0, 0.0]]
    with pytest.raises(ValueError, match="symmetric"):
        System(names, kij=k)
    assert System(names, kij=k, mixing_rule="2vdw").bubble_pressure([0.3, 0.7], 310.0).value > 0


# ── State validation in the property methods ──────────────────────────────


@pytest.mark.parametrize("x", [[5.0, 5.0], [-1.0, 2.0], [0.5, float("nan")], [1.0]])
def test_property_methods_reject_impossible_compositions(x):
    s = System(["propane", "n-pentane"])
    ts, ps = np.array([300.0]), np.array([400.0])
    calls = [
        lambda: s.phase_cp(300.0, 400.0, x, "liquid"),
        lambda: s.enthalpy_entropy(300.0, 400.0, x, "liquid"),
        lambda: s.ln_phi(300.0, 400.0, x, "liquid"),
        lambda: s.z_factor(300.0, 400.0, x, "liquid"),
        lambda: s.stage_thermo(300.0, 400.0, x, [0.5, 0.5]),
        lambda: s.partial_molar_enthalpy(300.0, 400.0, x, "liquid"),
        lambda: s.enthalpy_entropy_batch(ts, ps, x, "liquid"),
        lambda: s.flash_pt_batch(ts, ps, x),
    ]
    for call in calls:
        with pytest.raises(ValueError):
            call()


@pytest.mark.parametrize(("t", "p"), [(-5.0, 400.0), (300.0, 0.0), (float("nan"), 400.0)])
def test_property_methods_reject_impossible_states(t, p):
    s = System(["propane", "n-pentane"])
    for call in (s.phase_cp, s.enthalpy_entropy, s.ln_phi):
        with pytest.raises(ValueError):
            call(t, p, [0.5, 0.5], "liquid")


# ── PH flash at a constant-temperature boiling point ──────────────────────


@pytest.mark.parametrize("quality", [0.05, 0.5, 0.95])
def test_flash_ph_solves_a_pure_fluid_inside_the_dome(quality):
    s = System(["propane"])
    p = s.bubble_pressure([1.0], 300.0).value
    h_l, h_v = (s.enthalpy_entropy(300.0, p, [1.0], ph)[0] for ph in ("liquid", "vapor"))
    r = s.flash_ph(p, [1.0], h_l + quality * (h_v - h_l), t_bracket=(250.0, 350.0))
    assert r.two_phase and r.beta == pytest.approx(quality, abs=1e-6)
    assert r.t == pytest.approx(300.0, abs=1e-5)
    # Outside the dome the ordinary path still answers.
    r = s.flash_ph(p, [1.0], h_v + 500.0, t_bracket=(250.0, 350.0))
    assert not r.two_phase and r.t > 300.0


def test_flash_ph_solves_an_azeotrope():
    # Bisect the composition at which the bubble-point vapor equals the liquid.
    s = System(["ethane", "carbon dioxide"], kij=0.15)
    lo, hi = 0.05, 0.95
    for _ in range(60):
        x1 = 0.5 * (lo + hi)
        b = s.bubble_pressure([x1, 1 - x1], 247.0)
        lo, hi = (x1, hi) if b.k[0] > 1.0 else (lo, x1)
    x = [x1, 1 - x1]
    h_l, h_v = (s.enthalpy_entropy(247.0, b.value, x, ph)[0] for ph in ("liquid", "vapor"))
    r = s.flash_ph(b.value, x, 0.5 * (h_l + h_v), t_bracket=(230.0, 265.0))
    assert r.two_phase and r.beta == pytest.approx(0.5, abs=1e-3)
    assert r.t == pytest.approx(247.0, abs=1e-3)
