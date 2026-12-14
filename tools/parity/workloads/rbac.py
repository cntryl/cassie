"""Grant-only application RBAC via users, groups and roles.

A missing grant denies access. The model has no explicit deny rules or
precedence. Each join path covers one membership and role assignment.
"""

from __future__ import annotations

from random import Random

from .model import Query, Table, Workload

GROUP_COUNT = 96
ROLE_COUNT = 120
PERMISSIONS = tuple(
    (permission_id, f"{domain}.{resource}.{action}")
    for permission_id, (domain, resource, action) in enumerate(
        (
            (domain, resource, action)
            for domain in (
                "billing", "catalog", "identity", "inventory",
                "logistics", "procurement", "sales", "support",
            )
            for resource in (
                "approval", "attachment", "configuration", "dashboard",
                "export", "notification", "record", "report",
                "schedule", "setting", "template", "workflow",
            )
            for action in ("read", "create", "edit", "delete")
        ),
        start=1,
    )
)

def _effective_query(
    name: str,
    user_id: int,
    expected: tuple[tuple[int, str], ...],
    permission_id: int | None = None,
) -> Query:
    sql_filter = f" AND p.id = {permission_id}" if permission_id is not None else ""
    return Query(
        name=name,
        sql=f"""
            SELECT DISTINCT p.id, p.code
            FROM rbac_users AS u
            JOIN rbac_memberships AS m ON m.user_id = u.id
            JOIN rbac_group_roles AS a ON a.group_id = m.group_id
            JOIN rbac_role_permissions AS rp ON rp.role_id = a.role_id
            JOIN rbac_permissions AS p ON p.id = rp.permission_id
            WHERE u.id = {user_id}{sql_filter}
            ORDER BY p.id, p.code
        """,
        expected=expected,
    )


def _reverse_query(expected: tuple[tuple[int, str], ...]) -> Query:
    return Query(
        name="users_with_permission",
        sql="""
            SELECT DISTINCT u.id, u.name
            FROM rbac_permissions AS p
            JOIN rbac_role_permissions AS rp ON rp.permission_id = p.id
            JOIN rbac_group_roles AS a ON a.role_id = rp.role_id
            JOIN rbac_memberships AS m ON m.group_id = a.group_id
            JOIN rbac_users AS u ON u.id = m.user_id
            WHERE p.id = 1
            ORDER BY u.id, u.name
        """,
        expected=expected,
    )


def build(scale: int, seed: int) -> Workload:
    rng = Random(seed)
    user_count = 1_500 * scale
    users = tuple((user_id, f"user-{user_id:06d}") for user_id in range(1, user_count + 1))
    groups = tuple((group_id, f"team-{group_id:03d}") for group_id in range(1, GROUP_COUNT + 1))
    roles = tuple((role_id, f"role-{role_id:03d}") for role_id in range(1, ROLE_COUNT + 1))

    permission_ids_by_role = {
        role_id: set(rng.sample(range(2, len(PERMISSIONS)), rng.randint(8, 18)))
        for role_id, _ in roles
    }
    # Two roles granting the same permission and three membership paths to it.
    for role_id in (1, 2):
        permission_ids_by_role[role_id].add(1)
    permission_ids_by_role[ROLE_COUNT].add(len(PERMISSIONS))

    role_ids_by_group = {
        group_id: rng.sample(range(1, ROLE_COUNT + 1), rng.randint(2, 4))
        for group_id, _ in groups
    }
    role_ids_by_group[1] = [1, 2]
    role_ids_by_group[2] = [1, 3]
    role_ids_by_group[GROUP_COUNT] = [4, ROLE_COUNT]

    group_ids_by_user = {
        user_id: rng.sample(range(1, GROUP_COUNT + 1), rng.randint(2, 5))
        for user_id, _ in users
    }
    group_ids_by_user[1] = [1, 2]
    group_ids_by_user[user_count] = []

    permissions_by_group = {
        group_id: set().union(*(permission_ids_by_role[role_id] for role_id in role_ids))
        for group_id, role_ids in role_ids_by_group.items()
    }
    candidate_permissions = permissions_by_group[1] | permissions_by_group[2]
    effective = tuple(permission for permission in PERMISSIONS if permission[0] in candidate_permissions)
    granting_groups = {
        group_id for group_id, permission_ids in permissions_by_group.items() if 1 in permission_ids
    }
    authorized_users = tuple(
        user for user in users if granting_groups.intersection(group_ids_by_user[user[0]])
    )

    return Workload(
        name="rbac",
        tables=(
            Table("rbac_users", "id INTEGER PRIMARY KEY, name TEXT NOT NULL", users),
            Table("rbac_groups", "id INTEGER PRIMARY KEY, name TEXT NOT NULL", groups),
            Table("rbac_roles", "id INTEGER PRIMARY KEY, name TEXT NOT NULL", roles),
            Table("rbac_permissions", "id INTEGER PRIMARY KEY, code TEXT NOT NULL", PERMISSIONS),
            Table(
                "rbac_memberships",
                """
                user_id INTEGER NOT NULL REFERENCES rbac_users(id),
                group_id INTEGER NOT NULL REFERENCES rbac_groups(id),
                PRIMARY KEY (user_id, group_id)
                """,
                tuple(
                    (user_id, group_id)
                    for user_id, group_ids in group_ids_by_user.items()
                    for group_id in sorted(group_ids)
                ),
                (
                    "CREATE INDEX rbac_memberships_group_idx ON rbac_memberships (group_id)",
                ),
            ),
            Table(
                "rbac_group_roles",
                """
                group_id INTEGER NOT NULL REFERENCES rbac_groups(id),
                role_id INTEGER NOT NULL REFERENCES rbac_roles(id),
                PRIMARY KEY (group_id, role_id)
                """,
                tuple(
                    (group_id, role_id)
                    for group_id, role_ids in role_ids_by_group.items()
                    for role_id in sorted(role_ids)
                ),
                (
                    "CREATE INDEX rbac_group_roles_role_idx ON rbac_group_roles (role_id)",
                ),
            ),
            Table(
                "rbac_role_permissions",
                """
                role_id INTEGER NOT NULL REFERENCES rbac_roles(id),
                permission_id INTEGER NOT NULL REFERENCES rbac_permissions(id),
                PRIMARY KEY (role_id, permission_id)
                """,
                tuple(
                    (role_id, permission_id)
                    for role_id, permission_ids in permission_ids_by_role.items()
                    for permission_id in sorted(permission_ids)
                ),
                (
                    "CREATE INDEX rbac_role_permissions_permission_idx ON rbac_role_permissions (permission_id)",
                ),
            ),
        ),
        queries=(
            _effective_query("effective_permissions", 1, effective),
            _effective_query("permission_granted", 1, (PERMISSIONS[0],), 1),
            _effective_query("permission_ungranted", 1, (), PERMISSIONS[-1][0]),
            _effective_query("user_without_membership", user_count, ()),
            _reverse_query(authorized_users),
        ),
    )
