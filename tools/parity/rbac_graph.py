"""Check the five registered RBAC answers through relational SQL and GRAPH_TABLE."""

from __future__ import annotations

import argparse
from contextlib import ExitStack
from dataclasses import asdict
import json
from pathlib import Path
from subprocess import SubprocessError

from psycopg import ClientCursor, Error

from .__main__ import PROFILE
from .columnar import error_details
from .docker import build_cassie, docker, git, start
from .perf import difference, load
from .workloads import rbac

# Keep the historical graph variants over the current canonical RBAC fixture.
GRAPH_DDL = """
CREATE PROPERTY GRAPH rbac_access
VERTEX TABLES (
    rbac_users AS app_user KEY (id) LABEL app_user PROPERTIES (id, name),
    rbac_groups AS app_group KEY (id) LABEL app_group PROPERTIES (id),
    rbac_roles AS app_role KEY (id) LABEL app_role PROPERTIES (id),
    rbac_permissions AS permission KEY (id) LABEL permission PROPERTIES (id, code)
)
EDGE TABLES (
    rbac_memberships AS membership KEY (user_id, group_id)
        SOURCE KEY (user_id) REFERENCES app_user (id)
        DESTINATION KEY (group_id) REFERENCES app_group (id)
        LABEL membership PROPERTIES (user_id),
    rbac_group_roles AS assignment KEY (group_id, role_id)
        SOURCE KEY (group_id) REFERENCES app_group (id)
        DESTINATION KEY (role_id) REFERENCES app_role (id)
        LABEL assignment PROPERTIES (group_id),
    rbac_role_permissions AS access_grant KEY (role_id, permission_id)
        SOURCE KEY (role_id) REFERENCES app_role (id)
        DESTINATION KEY (permission_id) REFERENCES permission (id)
        LABEL access_grant PROPERTIES (role_id)
)
"""

SCALE = 1
SEED = 42


def forward(user_id: int, permission_id: int | None = None) -> str:
    graph_filter = f" WHERE p.id = {permission_id}" if permission_id is not None else ""
    return f"""
            SELECT DISTINCT t.permission_id, t.code
            FROM GRAPH_TABLE (
                rbac_access MATCH (u IS app_user WHERE u.id = {user_id})
                    -[IS membership]-> (g IS app_group)
                    -[IS assignment]-> (r IS app_role)
                    -[IS access_grant]-> (p IS permission{graph_filter})
                COLUMNS (p.id AS permission_id, p.code AS code)
            ) AS t
            ORDER BY t.permission_id, t.code
        """


REVERSE = """
            SELECT DISTINCT t.user_id, t.user_name
            FROM GRAPH_TABLE (
                rbac_access MATCH (p IS permission WHERE p.id = 1)
                    <-[IS access_grant]- (r IS app_role)
                    <-[IS assignment]- (g IS app_group)
                    <-[IS membership]- (u IS app_user)
                COLUMNS (u.id AS user_id, u.name AS user_name)
            ) AS t
            ORDER BY t.user_id, t.user_name
        """


def graph_queries() -> dict[str, str]:
    return {
        "effective_permissions": forward(1),
        "permission_granted": forward(1, rbac.PERMISSIONS[0][0]),
        "permission_ungranted": forward(1, rbac.PERMISSIONS[-1][0]),
        "user_without_membership": forward(1500),
        "users_with_permission": REVERSE,
    }


def answer(cursor: ClientCursor, statement: str, expected: tuple) -> dict:
    try:
        cursor.execute(statement)
        rows = cursor.fetchall()
    except Error as error:
        return {"status": "query_error", "error": error_details(error)}
    mismatch = difference(rows, expected)
    return {"status": "mismatch" if mismatch else "pass", "rows": rows,
            "rows_returned": len(rows), "difference": mismatch}


def check(cursor: ClientCursor) -> dict:
    workload = rbac.build(SCALE, SEED)
    variants = graph_queries()
    setup = {"relational": {"status": "pass"}, "graph": {"status": "not_run"}}
    try:
        load(cursor, workload, analyze=False)
    except Error as error:
        setup["relational"] = {"status": "setup_error", "error": error_details(error)}
    else:
        try:
            cursor.execute(GRAPH_DDL)
        except Error as error:
            setup["graph"] = {"status": "setup_error", "error": error_details(error)}
        else:
            setup["graph"] = {"status": "pass"}

    cases = {}
    for query in workload.queries:
        statements = {"relational": query.sql, "graph": variants[query.name]}
        arms = {arm: (answer(cursor, statement, query.expected)
                      if setup[arm]["status"] == "pass" else {"status": "not_run"})
                for arm, statement in statements.items()}
        cases[query.name] = {"statements": statements, "expected": query.expected,
                             "rows_expected": len(query.expected), "arms": arms}
    return {"setup": setup, "cases": cases,
            "pass": all(arm["status"] == "pass"
                        for case in cases.values() for arm in case["arms"].values())}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cassie-image", help="existing Cassie image; default builds HEAD")
    parser.add_argument("--output", type=Path, default=Path("target/rbac-graph-correctness.json"))
    args = parser.parse_args()
    report = {"profile": asdict(PROFILE), "scale": SCALE, "seed": SEED, "pass": False}
    try:
        report["revision"] = git("rev-parse", "HEAD")
        image = args.cassie_image or build_cassie()
        details = json.loads(docker("image", "inspect", image))[0]
        labels = details["Config"].get("Labels") or {}
        report.update(cassie_image=image, cassie_image_id=details["Id"],
                      cassie_image_revision=labels.get("org.opencontainers.image.revision"),
                      architecture=details["Architecture"])
        with ExitStack() as stack:
            server = start(stack, "cassie", details["Id"], PROFILE)
            cursor = stack.enter_context(stack.enter_context(server.connect()).cursor())
            report.update(check(cursor))
    except (Error, OSError, RuntimeError, SubprocessError) as error:
        report.update(setup_error=error_details(error))
        report["pass"] = False
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, default=str) + "\n")
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
