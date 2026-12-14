from decimal import Decimal
import unittest

from tools.parity.perf import assess, difference, percentiles


def run(pg_middle, pg_tail, cassie_middle, cassie_tail):
    return {"postgres": [pg_middle] * 94 + [pg_tail] * 6,
            "cassie": [cassie_middle] * 94 + [cassie_tail] * 6}


class PerfTests(unittest.TestCase):
    def test_should_use_median_and_nearest_rank_p95(self):
        # Arrange
        samples = list(range(1, 301))

        # Act
        result = percentiles(samples)

        # Assert
        self.assertEqual(result, {"p50": 150.5, "p95": 285})

    def test_should_require_both_percentiles_pooled_and_in_two_trials(self):
        # Arrange
        one_win = [run(3, 5, 2, 6), run(3, 5, 4, 4), run(3, 5, 2, 5)]
        two_wins = [run(3, 5, 2, 5), run(3, 5, 3, 5), run(3, 5, 2, 6)]

        # Act
        weak = assess([{"q": t} for t in one_win])["q"]
        strong = assess([{"q": t} for t in two_wins])["q"]

        # Assert
        self.assertEqual(weak["wins"], 1)
        self.assertFalse(weak["pass"])
        self.assertEqual(strong["wins"], 2)
        self.assertTrue(strong["pass"])

    def test_should_fail_a_slower_pooled_result_despite_two_trial_wins(self):
        # Arrange
        trials = [run(2, 4, 1, 3), run(2, 4, 2, 4), run(2, 4, 5, 5)]

        # Act
        result = assess([{"q": t} for t in trials])["q"]

        # Assert
        self.assertEqual(result["wins"], 2)
        self.assertFalse(result["pass"])

    def test_should_accept_numeric_sums_of_integer_cents_but_not_other_type_drift(self):
        # Arrange
        expected = ((1, 250),)

        # Act
        numeric_sum = difference([(1, Decimal(250))], expected)
        text_value = difference([(1, "250")], expected)
        missing_row = difference([], expected)

        # Assert
        self.assertIsNone(numeric_sum)
        self.assertEqual(text_value, "row 1, column 2: expected 250, got '250'")
        self.assertEqual(missing_row, "expected 1 rows, got 0")


if __name__ == "__main__":
    unittest.main()
