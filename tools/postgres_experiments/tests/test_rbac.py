import unittest

from tools.postgres_experiments import rbac


class RbacFixtureTests(unittest.TestCase):
    def test_should_deduplicate_overlapping_grants_and_distinguish_denials(self):
        # Arrange
        fixture = rbac.build(scale=1, seed=2026)
        tables = {table.name: table.rows for table in fixture.tables}

        # Act
        queries = {query.name: query for query in fixture.queries}
        permission = tables["rbac_permissions"][0]
        paths_to_permission = [
            (group_id, role_id)
            for user_id, group_id in tables["rbac_memberships"]
            if user_id == 1
            for assigned_group, role_id in tables["rbac_group_roles"]
            if assigned_group == group_id and role_id in (1, 2)
        ]

        # Assert
        self.assertEqual(len(tables["rbac_permissions"]), 384)
        self.assertIn((120, 384), tables["rbac_role_permissions"])
        self.assertGreaterEqual(len(paths_to_permission), 3)
        self.assertEqual(queries["permission_granted"].expected, (permission,))
        self.assertIn(permission, queries["effective_permissions"].expected)
        self.assertEqual(queries["effective_permissions"].expected.count(permission), 1)
        self.assertEqual(queries["permission_ungranted"].expected, ())
        self.assertEqual(queries["user_without_membership"].expected, ())
        self.assertIn((1, "user-000001"), queries["users_with_permission"].expected)
        self.assertTrue(all(query.graph_sql for query in queries.values()))

    def test_should_scale_the_user_catalog_deterministically(self):
        # Arrange
        first = rbac.build(scale=1, seed=9)

        # Act
        repeated = rbac.build(scale=1, seed=9)
        larger = rbac.build(scale=2, seed=9)
        reseeded = rbac.build(scale=1, seed=10)

        # Assert
        self.assertEqual(first, repeated)
        self.assertNotEqual(first, reseeded)
        self.assertEqual(len(larger.tables[0].rows), 2 * len(first.tables[0].rows))
        self.assertEqual(larger.tables[3].rows, first.tables[3].rows)
