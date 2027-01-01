"""vle against the original Ekilib (Da Silva & Báez, 1989), Ref (4).

The expected numbers were read from the screen of the 1989 Macintosh program
running in an emulator (tolerances at their minimum, Poynting off), and the
component constants are the ones in its own data bank. The comparison
therefore tests the equations, not the data. The full discussion, including
the cases where the two programs differ on purpose, is in
``PASCAL_VB6_COMPARISON.md`` §11.

Ekilib prints 4 to 6 significant digits and rounds R (8.3144) and some EOS
constants (0.45727, 0.0778, ...), so agreement to about 1e-4 is exact.
"""

import math

import numpy as np
import pytest

import vle
from vle import CubicEos

R = 8.3144  # kJ/(kmol K), the value Ekilib uses

# name: Tc [K], Pc [bar], omega, liquid volume [cm3/mol],
#       Cp [kJ/(kmol K)] = a + bT + cT2 + dT3, (A, B, C) of
#       ln(Psat/Pc) = A - B/(T - C), polar constants (m, n)
BANK = {
    "carbon dioxide": (304.1, 73.8, 0.239, 44.0, (19.80, 7.344e-2, -5.602e-5, 1.715e-8), (6.470232, 1956.255, 2.1117), (0.5809, 0.2727)),
    "propane": (369.8, 42.5, 0.153, 84.0, (-4.224, 0.3063, -1.586e-4, 3.215e-8), (5.353418, 1872.824, 25.1011), (0.6038, 0.1563)),
    "butane": (425.2, 38.0, 0.199, 101.4, (9.487, 0.3313, -1.108e-4, -2.822e-9), (5.741624, 2292.436, 27.8623), (0.6601, 0.1789)),
    "methanol": (512.6, 80.9, 0.556, 40.5, (21.15, 7.092e-2, 2.587e-5, -2.852e-8), (7.513334, 3593.389, 35.2249), (1.3013, 0.2005)),
    "water": (647.3, 221.2, 0.344, 18.1, (32.24, 1.924e-3, 1.055e-5, -3.596e-9), (6.532470, 3985.439, 38.9974), (0.9499, 0.1633)),
    "isopropanol": (508.3, 47.6, 0.665, 76.5, (32.43, 1.885e-1, 6.406e-5, -9.261e-8), (7.180215, 3109.341, 73.5459), (0.6434, 0.7854)),
    "acetone": (508.1, 47.0, 0.304, 73.5, (6.301, 2.606e-1, -1.253e-4, 2.038e-8), (6.244412, 2975.953, 34.5228), (0.7951, 0.2205)),
}


def component(name, volume=True):
    """One Ekilib data-bank record as a vle component (volume=False switches Poynting off)."""
    tc, pc, omega, vl, cp, (a, b, c), (m, n) = BANK[name]
    return vle.Component(
        name=name, tc=tc, pc=100 * pc, omega=omega, liquid_volume=vl if volume else 0.0,
        psat_coeffs=[a, b, -c], cp_coeffs=[k / R for k in cp] + [0.0], cp_t_range=[100.0, 1000.0],
        m_polar=m, n_polar=n,
    )


def system(names, volume=True, **kw):
    # Ekilib's reference state is 273.15 K and 1 atm.
    return vle.System([component(n, volume) for n in names], t_ref=273.15, p_ref=101.325, **kw)


CO2_C3 = ("carbon dioxide", "propane")
MEOH_W = ("methanol", "water")


@pytest.mark.parametrize(
    "names, eos, t, p_bar, y1",
    [
        (CO2_C3, CubicEos.VdWAda1984, 300.0, 32.2832, 0.76120),
        (CO2_C3, CubicEos.VdWAda1984, 280.0, 20.8895, 0.80986),
        (CO2_C3, CubicEos.PatelTejaUSB, 300.0, 32.6102, 0.75579),
        (("acetone", "methanol"), CubicEos.RKSmn1980, 350.0, 2.0172, 0.53051),
        # Up to 9 K below the critical point (vle: 343.2 K, 61.5 bar).
        (CO2_C3, CubicEos.PR1976, 320.0, 46.5248, 0.68618),
        (CO2_C3, CubicEos.PR1976, 330.0, 54.1540, 0.63516),
        (CO2_C3, CubicEos.PR1976, 334.0, 57.0979, 0.60872),
    ],
)
def test_cubic_bubble_pressure(names, eos, t, p_bar, y1):
    r = system(names, eos=eos).bubble_pressure([0.5, 0.5], t)
    assert r.value / 100 == pytest.approx(p_bar, rel=1.5e-4)
    assert r.y[0] == pytest.approx(y1, abs=5e-5)


@pytest.mark.parametrize(
    "model, t, p_bar, y1",
    [
        ("van_laar", 298.15, 0.1115, 0.83629),
        ("van_laar", 350.0, 1.1225, 0.78888),
        ("margules", 350.0, 1.1299, 0.78822),
    ],
)
def test_van_laar_and_margules_bubble_pressure(model, t, p_bar, y1):
    """Aij given at the temperature of the calculation (Ekilib scales them by T1/T)."""
    s = system(MEOH_W, volume=False, vapor_model="ideal", liquid_model="activity",
               activity=model, aij=[[0, 0.5853], [0.3458, 0]])
    r = s.bubble_pressure([0.5, 0.5], t)
    assert r.value / 100 == pytest.approx(p_bar, abs=6e-5)  # 4 printed decimals
    assert r.y[0] == pytest.approx(y1, abs=1e-5)


def test_wilson_dew_pressure():
    """Ekilib takes the dimensionless Lambda_ij; vle takes the energy behind it."""
    t, (l12, l21) = 353.15, (0.1, 0.7)
    v1, v2 = BANK["isopropanol"][3], BANK["water"][3]
    aij = [[0, -R * t * math.log(l12 * v1 / v2)], [-R * t * math.log(l21 * v2 / v1), 0]]
    s = system(("isopropanol", "water"), vapor_model="ideal", liquid_model="activity",
               activity="wilson", aij=aij)
    r = s.dew_pressure([0.6, 0.4], t)
    # Wilson needs the volumes, so vle applies Poynting here and Ekilib does not: 0.02 %.
    assert r.value / 100 == pytest.approx(0.9831, rel=4e-4)
    assert r.x[0] == pytest.approx(0.45144, abs=3e-4)


@pytest.mark.parametrize(
    "eos, vapor, liquid",
    [  # (H [kJ/kmol], S [kJ/(kmol K)], Z) of the vapor at 10 bar and the liquid at 40 bar
        (CubicEos.VdWAda1984, (707.4, -15.733, 0.9100), (-11951.0, -64.819, 0.1662)),
        (CubicEos.RKS1972, (691.9, -15.711, 0.9011), (-11855.7, -64.266, 0.1325)),
        (CubicEos.RKSmn1980, (691.8, -15.709, 0.9009), (-11864.5, -64.259, 0.1322)),
        (CubicEos.PR1976, (675.8, -15.699, 0.8934), (-11822.0, -63.934, 0.1175)),
        (CubicEos.PatelTeja, (680.9, -15.702, 0.8957), (-11839.0, -64.035, 0.1222)),
        (CubicEos.PatelTejaUSB, (681.2, -15.702, 0.8958), (-11759.5, -63.837, 0.1228)),
    ],
)
def test_enthalpy_entropy_and_z(eos, vapor, liquid):
    s = system(CO2_C3, eos=eos)
    x = [0.5, 0.5]
    for phase, p, (h_ek, s_ek, z_ek) in (("vapor", 1000.0, vapor), ("liquid", 4000.0, liquid)):
        h, entropy = s.enthalpy_entropy(300.0, p, x, phase)
        assert h == pytest.approx(h_ek, abs=0.8)
        assert s.z_factor(300.0, p, x, phase) == pytest.approx(z_ek, abs=6e-5)
        # Ekilib leaves out the ideal entropy of mixing, -R sum(x ln x) = R ln 2.
        assert entropy - R * math.log(2) == pytest.approx(s_ek, abs=3e-3)


@pytest.mark.parametrize("model, h_ek", [("van_laar", -35615.3), ("margules", -35592.9)])
def test_activity_liquid_enthalpy_with_a_cubic_vapor(model, h_ek):
    """H and S of a gamma-phi liquid whose vapor is RKS, at 350 K and 2 bar.

    Both programs take the liquid from the saturated *real* vapor. Ekilib gets
    the liquid volume from the EOS and vle from the component record, worth
    18 kJ/kmol of 35 600. Until v0.21.0 vle used the heat of vaporization of an
    ideal vapor. S: -99.7 in Ekilib, without the ideal mixing term R ln 2.
    """
    s = system(MEOH_W, liquid_model="activity", activity=model,
               aij=[[0, 0.5853], [0.3458, 0]], vapor_eos="rks")
    h, entropy = s.enthalpy_entropy(350.0, 200.0, [0.5, 0.5], "liquid")
    assert h == pytest.approx(h_ek, abs=25)
    assert entropy - R * math.log(2) == pytest.approx(-99.7, abs=0.1)


# Paper Table 4.11: P [bar], x1, y1.
CO2_BUTANE = [
    (14.824, 0.02967, 0.21649), (19.029, 0.06228, 0.36217), (23.511, 0.0959, 0.45773),
    (27.441, 0.1283, 0.51818), (31.164, 0.15673, 0.56447), (36.404, 0.19636, 0.60283),
    (42.885, 0.25027, 0.64685), (49.573, 0.30421, 0.67849), (56.399, 0.35904, 0.69727),
    (63.569, 0.41871, 0.71069), (70.671, 0.49255, 0.7139), (75.428, 0.5352, 0.71155),
    (77.91, 0.56473, 0.69855), (79.289, 0.5745, 0.68927),
]


@pytest.mark.parametrize("t, kij", [(357.57, 0.1359), (357.77, 0.1357)])
def test_kij_of_table_4_12_with_ekilibs_objective(t, kij):
    """Ekilib minimizes the fugacity mismatch at the measured x and y.

    Its data file says 357.77 K and the program answers 0.13572; the paper
    prints 357.57 K and 0.1359. With vle's fugacities each temperature gives
    its own value. (``fit_kij`` minimizes bubble-pressure errors instead, so
    its answer differs by design.)
    """
    comps = [component("carbon dioxide"), component("butane")]

    def mismatch(k):
        s = vle.System(comps, eos="pr", kij=float(k))
        total = 0.0
        for p_bar, x1, y1 in CO2_BUTANE:
            x, y = np.array([x1, 1 - x1]), np.array([y1, 1 - y1])
            fl = x * np.exp(s.ln_phi(t, 100 * p_bar, list(x), "liquid"))
            fv = y * np.exp(s.ln_phi(t, 100 * p_bar, list(y), "vapor"))
            total += float(np.sum(np.abs(fl - fv) / fv))
        return total

    grid = np.arange(0.130, 0.1415, 5e-5)
    best = grid[np.argmin([mismatch(k) for k in grid])]
    assert best == pytest.approx(kij, abs=1e-4)


def test_bubble_pressure_10_k_below_the_critical_point():
    """Default tolerances; vle found no answer here until v0.21.0."""
    comps = [component("carbon dioxide"), component("butane")]
    r = vle.System(comps, eos="pr", kij=0.1357).bubble_pressure([0.5745, 0.4255], 357.57)
    assert r.value / 100 == pytest.approx(78.321, rel=1e-4)


def test_fit_kij_on_the_whole_of_table_4_11():
    """The bubble-pressure objective of ``fit_kij`` on all 14 points.

    0.1347 at the paper's temperature, close to the 0.1359 of Ekilib's fugacity
    objective. Until v0.21.0 the richest points did not converge and the fit
    answered 0.1138.
    """
    c = [component("carbon dioxide"), component("butane")]
    kij, _, rmse = vle._engine.fit_kij_py(
        CubicEos.PR1976, [k.tc for k in c], [k.pc for k in c], [k.omega for k in c],
        [list(k.psat_coeffs) for k in c],
        [(357.57, x1, 100 * p_bar) for p_bar, x1, _ in CO2_BUTANE],
    )
    assert kij == pytest.approx(0.1347, abs=1e-3)
    assert rmse < 45  # kPa, on pressures of 1500 to 7900
