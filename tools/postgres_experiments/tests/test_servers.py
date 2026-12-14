import unittest

from tools.postgres_experiments.servers import ContainerLimits, postgres_settings


class ContainerLimitTests(unittest.TestCase):
    def test_should_reject_a_container_with_a_different_memory_limit(self):
        # Arrange
        limits = ContainerLimits(cpu_nanos=2_000_000_000, memory_bytes=2_147_483_648)
        config = {"NanoCpus": 2_000_000_000, "Memory": 1_073_741_824, "MemorySwap": 2_147_483_648}

        # Act / Assert
        with self.assertRaisesRegex(RuntimeError, "Memory"):
            limits.verified(config)

    def test_should_verify_all_three_docker_limits(self):
        # Arrange
        limits = ContainerLimits(cpu_nanos=1_500_000_000, memory_bytes=2_147_483_648)
        config = {
            "NanoCpus": 1_500_000_000,
            "Memory": 2_147_483_648,
            "MemorySwap": 2_147_483_648,
            "Unrelated": 64,
        }

        # Act
        verified = limits.verified(config)

        # Assert
        self.assertEqual(verified, {"NanoCpus": 1_500_000_000, "Memory": 2_147_483_648, "MemorySwap": 2_147_483_648})
        self.assertEqual(limits.docker_args()[1], "1.5")

    def test_should_enable_postgres_durability_only_for_local_storage(self):
        # Arrange
        settings = ("fsync", "synchronous_commit", "full_page_writes")

        # Act
        local = postgres_settings("local")
        memory = postgres_settings("memory")

        # Assert
        self.assertEqual(tuple(local[key] for key in settings), ("on", "on", "on"))
        self.assertEqual(tuple(memory[key] for key in settings), ("off", "off", "off"))
