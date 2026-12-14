import unittest

from tools.postgres_experiments.__main__ import variant_control


class VariantControlTests(unittest.TestCase):
    def test_should_use_postgres_when_only_it_verified_the_baseline(self):
        # Arrange
        baseline = {
            "status": "failed",
            "engines": {"postgres": {"status": "verified"}, "cassie": {"status": "error"}},
        }

        # Act
        selected = variant_control(baseline)

        # Assert
        self.assertEqual(selected, "postgres")

    def test_should_require_a_verified_control(self):
        # Arrange
        baseline = {
            "status": "failed",
            "engines": {"postgres": {"status": "mismatch"}, "cassie": {"status": "verified"}},
        }

        # Act
        selected = variant_control(baseline)

        # Assert
        self.assertIsNone(selected)
