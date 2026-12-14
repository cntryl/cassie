import unittest

from tools.parity.corpus import compare, instantiate


def result(rows, **fields):
    base = {"status": 2, "sqlstate": None, "command_tag": "SELECT 2", "columns": [],
            "parameter_oids": [], "rows": rows}
    return base | fields


class CorpusTests(unittest.TestCase):
    def test_should_compare_unordered_rows_as_bags_without_losing_duplicates(self):
        # Arrange
        expected = result([["01"], ["01"], ["02"]])
        reordered = result([["02"], ["01"], ["01"]])
        deduplicated = result([["01"], ["02"], ["02"]])

        # Act
        same = compare(expected, reordered, ordered=False)
        different = compare(expected, deduplicated, ordered=False)

        # Assert
        self.assertEqual(same, [])
        self.assertEqual(different, ["rows"])

    def test_should_require_declared_order_and_keep_sql_null_distinct_from_empty(self):
        # Arrange
        expected = result([[None], [""]])

        # Act
        reordered = compare(expected, result([[""], [None]]), ordered=True)
        null_as_empty = compare(expected, result([[""], [""]]), ordered=False)

        # Assert
        self.assertEqual(reordered, ["rows"])
        self.assertEqual(null_as_empty, ["rows"])

    def test_should_report_each_drifted_protocol_field(self):
        # Arrange
        expected = result([], prepared_columns=[{"oid": 23}])
        actual = result([], sqlstate="22P02", command_tag="", parameter_oids=[25],
                        prepared_columns=[{"oid": 20}])

        # Act
        differences = compare(expected, actual, ordered=True)

        # Assert
        self.assertEqual(differences, ["sqlstate", "command_tag", "parameter_oids", "prepared_columns"])

    def test_should_give_each_fixture_cell_its_own_namespace_in_sql_and_setup(self):
        # Arrange
        cell = {"sql": "SELECT * FROM {fixture}.t", "setup": ["CREATE SCHEMA {fixture}"]}

        # Act
        first, second = instantiate(cell), instantiate(cell)

        # Assert
        namespace = first["setup"][0].removeprefix("CREATE SCHEMA ")
        self.assertEqual(first["sql"], f"SELECT * FROM {namespace}.t")
        self.assertNotEqual(first["sql"], second["sql"])
        self.assertIs(instantiate({"sql": "SELECT 1"})["sql"], "SELECT 1")


if __name__ == "__main__":
    unittest.main()
