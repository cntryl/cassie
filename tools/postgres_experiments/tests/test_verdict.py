import unittest

from tools.postgres_experiments.verdict import assess, percentiles, read_case
from tools.postgres_experiments.model import Query


def trial(middle, tail):
    return [middle] * 94 + [tail] * 6


class VerdictTests(unittest.TestCase):
    def test_should_recompute_nearest_rank_p95_and_median_on_even_pools(self):
        # Arrange
        samples = list(range(1, 301))

        # Act
        p = percentiles(samples)

        # Assert
        self.assertEqual(p, {"p50": 150.5, "p95": 285})

    def test_should_require_both_percentiles_in_the_same_two_trials(self):
        # Arrange
        left = [trial(3, 5)] * 3
        right = [trial(2, 6), trial(4, 4), trial(2, 5)]

        # Act
        result = assess(list(zip(left, right)))

        # Assert
        self.assertTrue(result["pooled_pass"])
        self.assertEqual(result["wins"], 1)
        self.assertFalse(result["meets_reference"])

    def test_should_reject_pooled_failure_despite_two_pair_wins(self):
        # Arrange
        left = [trial(2, 4)] * 3
        right = [trial(1, 3), trial(2, 4), trial(5, 5)]

        # Act
        result = assess(list(zip(left, right)))

        # Assert
        self.assertEqual(result["wins"], 2)
        self.assertFalse(result["pooled_pass"])
        self.assertFalse(result["meets_reference"])

    def test_should_flag_one_percentile_regressing_beyond_the_measured_envelope(self):
        # Arrange
        left = [trial(3, 6)] * 3
        right = [trial(2, 7)] * 3
        envelope = {"p50": 1.01, "p95": 1.05}

        # Act
        result = assess(list(zip(left, right)), envelope)

        # Assert
        self.assertEqual(result["investigate"], ["p95"])

    def test_should_reject_changed_expected_answers(self):
        # Arrange
        query = Query("a", "SELECT 1", ((1,),))
        entry = {"query": "a", "status": "passed", "expected_sha256": "other",
                 "sql": {"before": query.sql, "after": query.sql}}

        # Act / Assert
        with self.assertRaisesRegex(ValueError, "oracle"):
            read_case(entry, query)

    def test_should_reject_a_sql_change_with_the_same_reference_outcome(self):
        # Arrange
        from hashlib import sha256
        import json
        query = Query("a", "SELECT 1", ((1,),))
        entry = {"query": "a", "status": "passed", "expected_rows": 1,
                 "expected_sha256": sha256(json.dumps(query.expected).encode()).hexdigest(),
                 "sql": {"before": query.sql, "after": "SELECT 2 - 1"}}

        # Act / Assert
        with self.assertRaisesRegex(ValueError, "SQL"):
            read_case(entry, query)
