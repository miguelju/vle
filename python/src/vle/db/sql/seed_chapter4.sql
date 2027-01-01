-- Chapter IV Validation Compound Data
-- Extracted from: CalebBell/thermo library (DIPPR 801 backed), 2026-04-05
-- All values in canonical units: K, kPa (absolute), cm3/mol, g/mol
-- See docs/en/research-paper/chapter-4-validation.md for validation cases
--
-- NOTE: The original thesis (Jackson & Mendible, 1999) does not list the exact
-- Tc/Pc/w values used — it references "literature" (Reid, Prausnitz & Poling).
-- These DIPPR values may differ slightly from 1999 editions, consistent with the
-- paper's own caveat: "probable difference between the values of the critical
-- properties of the mixture components used by both projects."

-- ============================================================================
-- COMPONENTS (15 compounds used in Chapter IV validation)
-- ============================================================================

INSERT OR IGNORE INTO components (name, formula, cas_number, mw, tc, pc, w, zc, vc, tb, dipole_moment, source, notes)
VALUES
    ('methane',             'CH4',   '74-82-8',    16.0425,  190.564,   4599.2,  0.01142,  0.28629,   98.628,  111.667,  0.0,   'thermo/DIPPR', 'Chapter IV: critical points (4.1), bubble T (4.5)'),
    ('ethane',              'C2H6',  '74-84-0',    30.0690,  305.322,   4872.2,  0.0995,   0.27990,  145.839,  184.569,  0.0,   'thermo/DIPPR', 'Chapter IV: critical points (4.1), bubble T (4.5)'),
    ('propane',             'C3H8',  '74-98-6',    44.0956,  369.89,    4251.2,  0.1521,   0.27646,  200.000,  231.036,  0.08,  'thermo/DIPPR', 'Chapter IV: critical points (4.1), bubble T (4.5)'),
    ('n-butane',            'C4H10', '106-97-8',   58.1222,  425.125,   3796.0,  0.201,    0.27377,  254.922,  272.660,  0.0,   'thermo/DIPPR', 'Chapter IV: critical points (4.1), isothermal flash (4.6), kij regression (4.7), bubble T (4.5)'),
    ('n-pentane',           'C5H12', '109-66-0',   72.1488,  469.7,     3367.5,  0.251,    0.26863,  311.526,  309.209,  0.0,   'thermo/DIPPR', 'Chapter IV: critical points (4.1)'),
    ('carbon dioxide',      'CO2',   '124-38-9',   44.0095,  304.1282,  7377.3,  0.22394,  0.27459,   94.118,  194.67,   0.0,   'thermo/DIPPR', 'Chapter IV: critical points (4.1), kij regression (4.7)'),
    ('hydrogen sulfide',    'H2S',   '7783-06-4',  34.0809,  373.1,     9000.0,  0.1005,   0.28471,   98.135,  212.855,  0.97,  'thermo/DIPPR', 'Chapter IV: critical points (4.1)'),
    ('benzene',             'C6H6',  '71-43-2',    78.1118,  562.02,    4907.277,0.211,    0.26920,  256.345,  353.219,  0.0,   'thermo/DIPPR', 'Chapter IV: adiabatic flash (4.2)'),
    ('cyclohexane',         'C6H12', '110-82-7',   84.1595,  553.6,     4080.5,  0.2096,   0.27497,  310.174,  353.865,  0.61,  'thermo/DIPPR', 'Chapter IV: adiabatic flash (4.2)'),
    ('methylcyclohexane',   'C7H14', '108-87-2',   98.1861,  572.2,     3470.0,  0.234,    0.26815,  367.647,  374.010,  0.0,   'thermo/DIPPR', 'Chapter IV: adiabatic flash (4.2)'),
    ('n-hexane',            'C6H14', '110-54-3',   86.1754,  507.82,    3044.1,  0.3,      0.26643,  369.549,  341.866,  0.0,   'thermo/DIPPR', 'Chapter IV: adiabatic flash (4.2)'),
    ('n-heptane',           'C7H16', '142-82-5',  100.2019,  540.2,     2735.73, 0.349,    0.26141,  429.185,  371.550,  0.0,   'thermo/DIPPR', 'Chapter IV: isothermal flash (4.6)'),
    ('methanol',            'CH4O',  '67-56-1',    32.0419,  513.38,    8215.85, 0.5625,   0.21909,  113.828,  337.632,  1.7,   'thermo/DIPPR', 'Chapter IV: bubble P (4.3)'),
    ('water',               'H2O',   '7732-18-5',  18.0153,  647.096,  22064.0,  0.3443,   0.22944,   55.948,  373.124,  1.85,  'thermo/DIPPR', 'Chapter IV: bubble P (4.3), dew point (4.4)'),
    ('2-propanol',          'C3H8O', '67-63-0',    60.0950,  508.3,     4764.0,  0.665,    0.25025,  222.000,  355.36,   1.58,  'thermo/DIPPR', 'Chapter IV: dew point (4.4)');

-- ============================================================================
-- MILESTONE 12.1 ADDITIONS (9 compounds → 24 total)
-- The classic distillation / absorber validation set a downstream
-- staged-separation (distillation) consumer needs. Kept in lockstep with the JSON DB
-- (scripts/build_components_json.py). Sourced 2026-07-05 from thermo 0.6.0 /
-- chemicals 1.5.2, cross-checked vs Poling, Prausnitz & O'Connell 5th ed. (30).
-- Not Chapter IV cases; `vle-db validate chapter4` is unaffected.
-- ============================================================================

INSERT OR IGNORE INTO components (name, formula, cas_number, mw, tc, pc, w, zc, vc, tb, dipole_moment, source, notes)
VALUES
    ('toluene',             'C7H8',  '108-88-3',   92.1384,  591.750,   4126.30, 0.2657,   0.26465,  315.557,  383.746,  0.36,  'thermo/DIPPR', 'M12.1: benzene-toluene McCabe-Thiele binary'),
    ('ethanol',             'C2H6O', '64-17-5',    46.0684,  514.710,   6268.00, 0.6460,   0.24699,  168.634,  351.570,  1.69,  'thermo/DIPPR', 'M12.1: ethanol-water azeotrope'),
    ('acetone',             'C3H6O', '67-64-1',    58.0791,  508.100,   4692.40, 0.3071,   0.23633,  212.766,  329.225,  2.88,  'thermo/DIPPR', 'M12.1: acetone-chloroform / acetone-methanol'),
    ('chloroform',          'CHCl3', '67-66-3',   119.3776,  536.200,   5330.00, 0.2160,   0.29100,  244.000,  334.350,  1.04,  'thermo/DIPPR', 'M12.1: acetone-chloroform max-boiling azeotrope'),
    ('isobutane',           'C4H10', '75-28-5',    58.1222,  407.810,   3629.00, 0.1840,   0.27586,  257.748,  261.401,  0.13,  'thermo/DIPPR', 'M12.1: debutanizer / depropanizer columns'),
    ('isopentane',          'C5H12', '78-78-4',    72.1488,  460.350,   3378.00, 0.2274,   0.26981,  305.717,  300.976,  0.11,  'thermo/DIPPR', 'M12.1: debutanizer / depropanizer columns'),
    ('n-octane',            'C8H18', '111-65-9',  114.2285,  568.740,   2483.59, 0.3980,   0.25860,  492.368,  398.794,  0.0,   'thermo/DIPPR', 'M12.1: wide-boiling absorber / naphtha cases'),
    ('n-nonane',            'C9H20', '111-84-2',  128.2551,  594.550,   2281.00, 0.4433,   0.25493,  552.486,  423.913,  0.0,   'thermo/DIPPR', 'M12.1: wide-boiling absorber / naphtha cases'),
    ('n-decane',            'C10H22','124-18-5',  142.2817,  617.700,   2103.00, 0.4884,   0.24968,  609.756,  447.270,  0.0,   'thermo/DIPPR', 'M12.1: absorber oil'),
    ('ammonia',             'NH3',   '7664-41-7',  17.03052, 405.560,  11363.40, 0.2560,   0.24605,   73.014,  239.834,  1.47,  'thermo/DIPPR', 'M14: ammonia-water Ponchon-Savarit / absorber');

-- ============================================================================
-- ACTIVITY MODEL PARAMETERS (from Chapter IV tables)
-- ============================================================================

-- Table 4.5: van Laar parameters for methanol(1)/water(2) at 298 K
-- Source: Orbey and Sandler [21]
INSERT OR IGNORE INTO activity_params (comp1_id, comp2_id, model, a12, a21, temperature, source, notes)
SELECT c1.id, c2.id, 'van_laar', 0.5853, 0.3458, 298.0, 'orbey_sandler_ref21', 'Chapter IV Table 4.5'
FROM components c1, components c2
WHERE c1.name = 'methanol' AND c2.name = 'water';

-- Wilson parameters for 2-propanol(1)/water(2)
-- Source: Smith et al. [22] (used in Tables 4.7-4.8)
-- Note: The thesis uses Wilson model for dew point calculations but does not
-- explicitly list the Lambda values in a table. These must be provided by the
-- user or regressed from the experimental data in Tables 4.7-4.8.

-- ============================================================================
-- EXPERIMENTAL VLE DATA (for kij regression validation)
-- ============================================================================

-- Table 4.11: Experimental VLE data for CO2(1)/n-butane(2) at 357.57 K
-- Source: Da Silva and Báez [4], as printed in the thesis
-- (docs/en/research-paper/chapter-4-validation.md §4.7)
-- Used for kij regression in §4.7 (expected kij = 0.1357 with PR EOS)
-- 14 data points: P (kPa; the table prints bar), x1, y1

-- Releases up to 0.21.0 seeded ten other points under this source name. They
-- are not in Table 4.11 and their origin is unknown. INSERT OR IGNORE would
-- leave them in an existing database next to the right ones, so they are
-- removed first. Only those exact ten are: points a user added stay.
DELETE FROM experimental_vle
WHERE source = 'dasilva1989_table411' AND system_name = 'CO2/n-butane'
  AND temperature = 357.57
  AND pressure IN (1723.689, 2068.427, 2413.166, 2757.903, 3102.642,
                   3447.379, 3792.118, 4136.856, 4481.594, 4826.332);

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 1482.4, 0.02967, 0.21649, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 1902.9, 0.06228, 0.36217, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 2351.1, 0.0959, 0.45773, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 2744.1, 0.1283, 0.51818, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 3116.4, 0.15673, 0.56447, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 3640.4, 0.19636, 0.60283, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 4288.5, 0.25027, 0.64685, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 4957.3, 0.30421, 0.67849, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 5639.9, 0.35904, 0.69727, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 6356.9, 0.41871, 0.71069, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 7067.1, 0.49255, 0.7139, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 7542.8, 0.5352, 0.71155, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 7791.0, 0.56473, 0.69855, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

INSERT OR IGNORE INTO experimental_vle (system_name, comp1_id, comp2_id, temperature, pressure, x1, y1, source)
SELECT 'CO2/n-butane', c1.id, c2.id, 357.57, 7928.9, 0.5745, 0.68927, 'dasilva1989_table411'
FROM components c1, components c2 WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';

-- Table 4.12: kij regression result
-- CO2(1)/n-butane(2) with Peng-Robinson EOS at 357.57 K
-- Regressed kij = 0.1357
INSERT OR IGNORE INTO kij_params (comp1_id, comp2_id, eos_model, kij, temperature, source, notes)
SELECT MIN(c1.id, c2.id), MAX(c1.id, c2.id), 'PR', 0.1357, 357.57, 'dasilva1989_table412', 'Chapter IV §4.7 kij regression result'
FROM components c1, components c2
WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane';
