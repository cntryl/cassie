import unittest

from tools.postgres_experiments.matrix import PROFILES
from tools.postgres_experiments.qualification import (LIMITS, container_limits, expected_cpus,
                                                      query_budget)


class MatrixTests(unittest.TestCase):
    def test_should_define_the_three_fargate_profiles_with_docker_limits(self):
        # Arrange
        expected = {
            "cpu0.25-mem512": (250_000_000, 512 * 1024**2, 64 * 1024**2, 1),
            "cpu1-mem2048": (1_000_000_000, 2048 * 1024**2, 256 * 1024**2, 1),
            "cpu2-mem4096": (2_000_000_000, 4096 * 1024**2, 256 * 1024**2, 2),
        }

        # Act
        actual = {}
        for profile in PROFILES:
            limits = container_limits(profile.cpus, profile.memory_mib)
            actual[profile.name] = (limits.cpu_nanos, limits.memory_bytes,
                                    query_budget(profile.query_memory_mib),
                                    expected_cpus(limits))

        # Assert
        self.assertEqual(actual, expected)

    def test_should_keep_the_established_profile_as_the_default_limits(self):
        # Arrange / Act
        limits = container_limits()

        # Assert
        self.assertEqual(limits, LIMITS)
        self.assertEqual(expected_cpus(limits), 2)

    def test_should_reject_a_nonpositive_query_budget(self):
        # Arrange / Act / Assert
        with self.assertRaises(Exception):
            query_budget(0)


if __name__ == "__main__":
    unittest.main()
