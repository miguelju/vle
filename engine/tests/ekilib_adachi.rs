//! Van der Waals–Adachi bubble pressures against the original Ekilib (1989).
//!
//! Ref (4): Da Silva & Báez (1989), legacy/pascal/TERMOII.PAS (`AAi`). The
//! expected values were read from the screen of the 1989 program running in
//! an emulator, and the component constants are the ones in its own data
//! bank, so the comparison tests the equations and nothing else. The VB6 port
//! dropped the cube of the last term of m, and this crate copied that until
//! 0.21.0: the same three pressures came out 4–19 % low.

use vle_thermo::eos::{CubicEos, LiquidModel, VaporModel};
use vle_thermo::flash::{SystemSpec, bubble::bubble_pressure};
use vle_thermo::mixing::MixingRule;
use vle_thermo::types::Component;

/// `tc` in **K**, `pc` in **bar** (as Ekilib's data bank states it).
fn comp(tc: f64, pc: f64, omega: f64) -> Component {
    Component {
        tc,
        pc: 100.0 * pc,
        omega,
        ..Component::default()
    }
}

#[test]
fn adachi_bubble_pressures_match_the_1989_program() {
    let co2 = || comp(304.1, 73.8, 0.239);
    let propane = || comp(369.8, 42.5, 0.153);
    let heptane = || comp(540.3, 27.4, 0.349);
    let butane = || comp(425.2, 38.0, 0.199);
    // (components, T [K], Ekilib's bubble pressure [bar], its y₁)
    let cases = [
        ([co2(), propane()], 300.0, 32.2832, 0.76120),
        ([co2(), propane()], 280.0, 20.8895, 0.80986),
        ([heptane(), butane()], 350.0, 4.6023, 0.06763),
    ];
    for (components, t, p_bar, y1) in &cases {
        let spec = SystemSpec {
            components,
            vapor: VaporModel::Cubic(CubicEos::VdWAda1984),
            liquid: LiquidModel::Cubic(CubicEos::VdWAda1984),
            mixing_rule: MixingRule::Classical,
            kij: &[],
            aij: &[],
            alpha: &[],
            vl: &[],
            delta: &[],
            sat_models: &[],
            ge_model: None,
        };
        let r = bubble_pressure(&spec, *t, &[0.5, 0.5], 1e-10, 200).unwrap();
        // 5e-5 relative: Ekilib prints 4 decimals and rounds R to 8.3144.
        let rel = r.value / (100.0 * p_bar) - 1.0;
        assert!(rel.abs() < 5e-5, "{t} K: {} kPa vs {p_bar} bar", r.value);
        assert!(
            (r.incipient[0] - y1).abs() < 2e-5,
            "{t} K: y = {:?}",
            r.incipient
        );
    }
}
