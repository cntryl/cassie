import unittest

from tools.postgres_experiments.load import load
from tools.postgres_experiments.model import Table, Workload


class RecordingCursor:
    def __init__(self):
        self.statements = []

    def execute(self, statement, params=None):
        self.statements.append(statement.as_string())

    def fetchone(self):
        return (1,)


class LoadTests(unittest.TestCase):
    def test_should_create_secondary_indexes_before_fixture_rows(self):
        # Arrange
        index = "CREATE INDEX example_key ON example (k)"
        workload = Workload("example", (Table("example", "k INTEGER", ((1,),), (index,)),), ())
        cursor = RecordingCursor()

        # Act
        result = load(cursor, workload)

        # Assert
        self.assertEqual(result["status"], "loaded")
        first_insert = next(i for i, statement in enumerate(cursor.statements) if statement.startswith("INSERT"))
        self.assertLess(cursor.statements.index(index), first_insert)
        self.assertEqual(result["index_order"], "before_inserts")
