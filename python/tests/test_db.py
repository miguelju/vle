"""Tests for the ``vle.db`` component property database package.

Each test uses an isolated temporary SQLite file so that these tests never
touch the real ``data/components.db``. The path is injected via the module
helper ``set_db_path``.
"""

from __future__ import annotations

import pytest

from vle.db import connection
from vle.db.connection import init_db, set_db_path
from vle.db.models import ComponentRecord
from vle.db.queries import (
    get_activity_params,
    get_component,
    get_component_by_cas,
    get_experimental_vle,
    get_kij,
    list_components,
    search_components,
    set_activity_params,
    set_kij,
    upsert_component,
)


@pytest.fixture
def tmp_db(tmp_path, monkeypatch):
    """Create a fresh schema in a temp SQLite file for a single test."""
    db_file = tmp_path / "test_components.db"
    set_db_path(db_file)
    # Snapshot the override so the next test starts clean.
    monkeypatch.setattr(connection, "_db_path_override", db_file)
    init_db()
    yield db_file
    # Reset the module-level override so later tests don't leak into this path.
    connection._db_path_override = None


def _methane() -> ComponentRecord:
    return ComponentRecord(
        name="methane",
        formula="CH4",
        cas_number="74-82-8",
        mw=16.04,
        tc=190.56,
        pc=4599.2,
        w=0.0114,
        zc=0.286,
        vc=98.6,
        tb=111.66,
        source="test",
    )


def _ethane() -> ComponentRecord:
    return ComponentRecord(
        name="ethane",
        formula="C2H6",
        cas_number="74-84-0",
        mw=30.07,
        tc=305.32,
        pc=4872.2,
        w=0.0995,
        source="test",
    )


class TestComponentCrud:
    def test_upsert_and_get_by_name(self, tmp_db):
        upsert_component(_methane())
        got = get_component("methane")
        assert got is not None
        assert got.formula == "CH4"
        assert got.tc == pytest.approx(190.56)
        assert got.pc == pytest.approx(4599.2)
        assert got.has_critical_props()

    def test_get_component_is_case_insensitive(self, tmp_db):
        upsert_component(_methane())
        assert get_component("METHANE") is not None
        assert get_component("Methane") is not None

    def test_get_component_missing_returns_none(self, tmp_db):
        assert get_component("unobtainium") is None

    def test_get_by_cas(self, tmp_db):
        upsert_component(_methane())
        got = get_component_by_cas("74-82-8")
        assert got is not None
        assert got.name == "methane"

    def test_upsert_updates_existing_row(self, tmp_db):
        upsert_component(_methane())
        m2 = _methane()
        m2.pc = 4600.0  # pretend a correction
        upsert_component(m2)
        got = get_component("methane")
        assert got.pc == pytest.approx(4600.0)
        # Uniqueness still holds — only one row.
        assert len(list_components()) == 1

    def test_list_components_is_alphabetical(self, tmp_db):
        upsert_component(_ethane())
        upsert_component(_methane())
        names = [c.name for c in list_components()]
        assert names == ["ethane", "methane"]

    def test_search_by_formula_fragment(self, tmp_db):
        upsert_component(_methane())
        upsert_component(_ethane())
        hits = search_components("C2H")
        assert [c.name for c in hits] == ["ethane"]


class TestKij:
    def test_roundtrip_with_temperature(self, tmp_db):
        upsert_component(_methane())
        upsert_component(_ethane())
        set_kij("methane", "ethane", "PR", kij=0.005, temperature=300.0, source="test")
        got = get_kij("methane", "ethane", "PR", temperature=300.0)
        assert got is not None
        assert got.kij == pytest.approx(0.005)
        assert got.temperature == pytest.approx(300.0)

    def test_pair_order_does_not_matter(self, tmp_db):
        # Schema requires comp1_id < comp2_id; the query layer must normalize.
        upsert_component(_methane())
        upsert_component(_ethane())
        set_kij("ethane", "methane", "PR", kij=0.01, temperature=300.0)
        got1 = get_kij("methane", "ethane", "PR", temperature=300.0)
        got2 = get_kij("ethane", "methane", "PR", temperature=300.0)
        assert got1 is not None and got2 is not None
        assert got1.kij == got2.kij == pytest.approx(0.01)

    def test_missing_returns_none(self, tmp_db):
        upsert_component(_methane())
        upsert_component(_ethane())
        assert get_kij("methane", "ethane", "PR", temperature=300.0) is None

    def test_unknown_component_raises(self, tmp_db):
        upsert_component(_methane())
        with pytest.raises(ValueError):
            set_kij("methane", "unobtainium", "PR", kij=0.0)


class TestActivityParams:
    def test_van_laar_roundtrip(self, tmp_db):
        # Exact value from Chapter IV Table 4.5 (methanol/water at 298 K).
        upsert_component(ComponentRecord(name="methanol", formula="CH4O", tc=513.38, pc=8215.85, w=0.5625))
        upsert_component(ComponentRecord(name="water", formula="H2O", tc=647.10, pc=22064.0, w=0.3443))
        set_activity_params(
            "methanol",
            "water",
            "van_laar",
            a12=0.5853,
            a21=0.3458,
            temperature=298.0,
            source="orbey_sandler",
        )
        got = get_activity_params("methanol", "water", "van_laar", temperature=298.0)
        assert got is not None
        assert got.a12 == pytest.approx(0.5853)
        assert got.a21 == pytest.approx(0.3458)


class TestExperimentalVle:
    def test_empty_system_returns_empty_list(self, tmp_db):
        assert get_experimental_vle("nonexistent") == []


class TestChapter4SeedArtifact:
    """Run the real ``seed_chapter4`` seed against a fresh throwaway DB.

    This is the Chapter IV validation test on the packaging side: it proves the
    seed file + schema round-trip cleanly, independent of whatever
    ``data/components.db`` currently contains on the developer machine.
    """

    def test_seed_produces_all_25_compounds(self, tmp_db):
        from vle.db.seed import seed_chapter4

        # 15 Chapter IV compounds + 9 M12.1 distillation/absorber additions
        # + M14 ammonia (ammonia–water Ponchon–Savarit).
        count = seed_chapter4()
        assert count == 25

        chapter4 = [
            "methane", "ethane", "propane", "n-butane", "n-pentane",
            "carbon dioxide", "hydrogen sulfide",
            "benzene", "cyclohexane", "methylcyclohexane",
            "n-hexane", "n-heptane",
            "methanol", "water", "2-propanol",
        ]
        m12_1 = [
            "toluene", "ethanol", "acetone", "chloroform", "isobutane",
            "isopentane", "n-octane", "n-nonane", "n-decane",
        ]
        for name in chapter4 + m12_1:
            comp = get_component(name)
            assert comp is not None, f"missing compound: {name}"
            assert comp.has_critical_props(), f"incomplete: {name}"

    def test_seed_includes_van_laar_and_kij(self, tmp_db):
        from vle.db.seed import seed_chapter4

        seed_chapter4()
        vl = get_activity_params("methanol", "water", "van_laar", temperature=298.0)
        assert vl is not None
        assert vl.a12 == pytest.approx(0.5853)
        assert vl.a21 == pytest.approx(0.3458)

        kij = get_kij("carbon dioxide", "n-butane", "PR", temperature=357.57)
        assert kij is not None
        assert kij.kij == pytest.approx(0.1357)

    # Thesis Table 4.11: P [bar], x1, y1.
    TABLE_4_11 = [
        (14.824, 0.02967, 0.21649),
        (19.029, 0.06228, 0.36217),
        (23.511, 0.0959, 0.45773),
        (27.441, 0.1283, 0.51818),
        (31.164, 0.15673, 0.56447),
        (36.404, 0.19636, 0.60283),
        (42.885, 0.25027, 0.64685),
        (49.573, 0.30421, 0.67849),
        (56.399, 0.35904, 0.69727),
        (63.569, 0.41871, 0.71069),
        (70.671, 0.49255, 0.7139),
        (75.428, 0.5352, 0.71155),
        (77.91, 0.56473, 0.69855),
        (79.289, 0.5745, 0.68927),
    ]

    def _assert_table_4_11(self):
        pts = get_experimental_vle("CO2/n-butane")  # sorted by x1
        assert len(pts) == len(self.TABLE_4_11)
        for got, (p_bar, x1, y1) in zip(pts, self.TABLE_4_11):
            assert got.pressure == pytest.approx(p_bar * 100.0)  # bar -> kPa
            assert (got.x1, got.y1) == (x1, y1)
            assert got.temperature == 357.57

    def test_seed_includes_table_4_11(self, tmp_db):
        from vle.db.seed import seed_chapter4

        seed_chapter4()
        self._assert_table_4_11()

    def test_reseeding_replaces_the_wrong_points_of_old_releases(self, tmp_db):
        """Releases up to 0.21.0 seeded ten points that are not in the table.

        Seeding again must remove them, and must keep a point the user added.
        """
        from vle.db.connection import get_connection
        from vle.db.seed import seed_chapter4

        seed_chapter4()
        insert = (
            "INSERT INTO experimental_vle (system_name, comp1_id, comp2_id, "
            "temperature, pressure, x1, y1, source) SELECT ?, c1.id, c2.id, "
            "357.57, ?, ?, ?, ? FROM components c1, components c2 "
            "WHERE c1.name = 'carbon dioxide' AND c2.name = 'n-butane'"
        )
        conn = get_connection()
        conn.execute("DELETE FROM experimental_vle")
        for p, x1, y1 in [
            (1723.689, 0.0451, 0.2880), (2068.427, 0.0924, 0.4658),
            (2413.166, 0.1503, 0.5765), (2757.903, 0.2165, 0.6564),
            (3102.642, 0.2907, 0.7175), (3447.379, 0.3740, 0.7685),
            (3792.118, 0.4686, 0.8115), (4136.856, 0.5788, 0.8477),
            (4481.594, 0.7142, 0.8788), (4826.332, 0.9005, 0.9233),
        ]:
            conn.execute(insert, ("CO2/n-butane", p, x1, y1, "dasilva1989_table411"))
        conn.execute(insert, ("mine", 1723.689, 0.0451, 0.2880, "my lab"))
        conn.commit()
        conn.close()

        seed_chapter4()
        self._assert_table_4_11()
        assert len(get_experimental_vle("mine")) == 1
