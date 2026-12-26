use super::*;
#[test]
fn should_discover_scalar_array_families_with_postgresql_identities() {
    // Arrange
    let fixture = sql_fixture("finite-type-array-families", &[]);
    fixture.cassie.startup().expect("startup");
    // Literal oracle from PostgreSQL 18.6 pg_type, independent of Cassie's map.
    let expected = [
        (199, "_json", 114),
        (1_000, "_bool", 16),
        (1_001, "_bytea", 17),
        (1_005, "_int2", 21),
        (1_007, "_int4", 23),
        (1_009, "_text", 25),
        (1_014, "_bpchar", 1_042),
        (1_015, "_varchar", 1_043),
        (1_016, "_int8", 20),
        (1_022, "_float8", 701),
        (1_115, "_timestamp", 1_114),
        (1_182, "_date", 1_082),
        (1_183, "_time", 1_083),
        (2_951, "_uuid", 2_950),
    ]
    .map(|(oid, name, element)| type_row(oid, name, -1, element))
    .to_vec();

    // Act
    let selected = fixture
        .execute(
            "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE oid IN (199, 1000, 1001, 1005, 1007, 1009, 1014, 1015, 1016, 1022, 1115, 1182, 1183, 2951) ORDER BY oid",
        )
        .expect("finite array registry");

    // Assert
    assert_eq!(selected.rows(), expected);
    let name_array = fixture
        .execute("SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE oid = 1003")
        .expect("native name array identity");
    assert_eq!(name_array.rows(), vec![type_row(1_003, "_name", -1, 19)]);
}

#[test]
fn should_persist_name_values_through_the_existing_string_row_tag() {
    // Arrange
    let fixture = sql_fixture("native-name-string-storage", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute("CREATE TABLE native_name_values (value NAME)")
        .expect("create a name column");
    fixture
        .execute("INSERT INTO native_name_values VALUES ('schema_name')")
        .expect("store a name value");

    // Act
    let selected = fixture
        .execute("SELECT value, pg_typeof(value)::text FROM native_name_values")
        .expect("read the name value and identity");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![
            Value::String("schema_name".to_owned()),
            Value::String("name".to_owned()),
        ]]
    );
}

#[test]
fn should_preserve_scalar_registry_identity_across_column_modifiers() {
    // Arrange
    let fixture = sql_fixture("finite-type-scalar-families", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute(
            "CREATE TABLE p04_character_modifiers (c3 CHAR(3), c9 CHAR(9), v8 VARCHAR(8), v12 VARCHAR(12))",
        )
        .expect("character columns with distinct modifiers");
    let expected = [
        (16, "bool", 1),
        (17, "bytea", -1),
        (19, "name", 64),
        (20, "int8", 8),
        (21, "int2", 2),
        (23, "int4", 4),
        (25, "text", -1),
        (114, "json", -1),
        (701, "float8", 8),
        (705, "unknown", -2),
        (1_042, "bpchar", -1),
        (1_043, "varchar", -1),
        (1_082, "date", 4),
        (1_083, "time", 8),
        (1_114, "timestamp", 8),
        (2_950, "uuid", 16),
    ]
    .map(|(oid, name, length)| {
        let element_oid = if oid == 19 { 18 } else { 0 };
        type_row(oid, name, length, element_oid)
    })
    .to_vec();

    // Act
    let selected = fixture
        .execute(
            "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE oid IN (16, 17, 19, 20, 21, 23, 25, 114, 701, 705, 1042, 1043, 1082, 1083, 1114, 2950) ORDER BY oid",
        )
        .expect("finite scalar registry");
    let attributes = fixture
        .execute(
            "SELECT a.attname, a.atttypid, a.atttypmod FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON a.attrelid = c.oid JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid WHERE c.relname = 'p04_character_modifiers' AND n.nspname = 'public' AND a.attname IN ('c3', 'c9', 'v8', 'v12') ORDER BY a.attnum",
        )
        .expect("character column modifiers");

    // Assert
    assert_eq!(selected.rows(), expected);
    assert_eq!(
        attributes.rows(),
        vec![
            vec![
                Value::String("c3".to_string()),
                Value::Int64(1_042),
                Value::Int64(7)
            ],
            vec![
                Value::String("c9".to_string()),
                Value::Int64(1_042),
                Value::Int64(13)
            ],
            vec![
                Value::String("v8".to_string()),
                Value::Int64(1_043),
                Value::Int64(12)
            ],
            vec![
                Value::String("v12".to_string()),
                Value::Int64(1_043),
                Value::Int64(16)
            ],
        ]
    );
}

#[test]
fn should_omit_unreferenced_vector_type_rows() {
    // Arrange
    let fixture = sql_fixture("finite-type-no-vector-schema", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT oid, typname FROM pg_catalog.pg_type WHERE typname LIKE 'vector(%'")
        .expect("unreferenced vector registry");

    // Assert
    assert_eq!(selected.rows(), &[] as &[Vec<Value>]);
}

#[test]
fn should_deduplicate_supported_schema_vector_identities() {
    // Arrange
    let fixture = sql_fixture("finite-type-vector-identities", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute_as_root("CREATE EXTENSION vector VERSION '0.8.7'")
        .expect("install vector type identity");
    fixture
        .execute(
            "CREATE TABLE p04_vector_documents (v2 VECTOR(2), v7_first VECTOR(7), v7_second VECTOR(7), storage_only VECTOR(16000), excluded_array VECTOR(7016)[])",
        )
        .expect("vector schemas, including the maximum selected dimension");
    fixture
        .execute(
            "CREATE VIEW p04_vector_view AS SELECT CAST(NULL AS VECTOR(11)) AS embedding FROM p04_vector_documents",
        )
        .expect("view-only scalar vector dimension");

    // Act
    let vectors = fixture
        .execute(
            "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector' ORDER BY oid",
        )
        .expect("schema-referenced vector registry");
    let all_types = fixture
        .execute("SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type ORDER BY oid")
        .expect("finite unique registry");

    // Assert
    assert_eq!(
        vectors.rows(),
        vec![type_row(
            vectors.rows()[0][0].as_i64().expect("vector OID"),
            "vector",
            -1,
            0,
        )]
    );
    let mut oids = std::collections::BTreeSet::new();
    for row in all_types.rows() {
        let Value::Int64(oid) = &row[0] else {
            panic!("registry OID is not an integer");
        };
        assert!(oids.insert(*oid), "duplicate registry OID");
    }
    // ARRAY(VECTOR(7016)) is outside the selected wire type inventory and must
    // not replace the PostgreSQL standard BOOLEAN[] identity.
    assert_eq!(
        all_types
            .rows()
            .iter()
            .find(|row| row[0] == Value::Int64(1_000)),
        Some(&type_row(1_000, "_bool", -1, 16))
    );
}

#[test]
fn should_discover_vector_types_within_the_current_database() {
    // Arrange
    let fixture = sql_fixture("finite-type-vector-database-scope", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute_as_root("CREATE EXTENSION vector VERSION '0.8.7'")
        .expect("install vector in the current database");
    fixture
        .execute("CREATE TABLE p04_local_vectors (embedding VECTOR(2))")
        .expect("current database vector schema");
    fixture
        .execute("CREATE DATABASE p04_vector_tenant")
        .expect("second database");
    let tenant = fixture
        .cassie
        .create_session("root", Some("p04_vector_tenant".to_string()));
    fixture
        .cassie
        .execute_sql(&tenant, "CREATE EXTENSION vector VERSION '0.8.7'", vec![])
        .expect("install vector in the second database");
    fixture
        .cassie
        .execute_sql(
            &tenant,
            "CREATE TABLE p04_local_vectors (embedding VECTOR(7))",
            vec![],
        )
        .expect("create second database vector schema");

    // Act
    let current = fixture
        .execute(
            "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector' ORDER BY oid",
        )
        .expect("current database vector types");
    let other = fixture
        .cassie
        .execute_sql(
            &tenant,
            "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector' ORDER BY oid",
            vec![],
        )
        .expect("second database vector types");

    // Assert
    assert_eq!(current.rows().len(), 1);
    assert_eq!(other.rows().len(), 1);
    assert_eq!(current.rows()[0][1], Value::String("vector".to_string()));
    assert_eq!(other.rows()[0][1], Value::String("vector".to_string()));
    assert_ne!(current.rows()[0][0], other.rows()[0][0]);
}

#[test]
fn should_resolve_regclass_names_across_search_path_then_drop() {
    // Arrange
    let fixture = sql_fixture("issue-818-regclass-search-path-drop", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute("CREATE SCHEMA issue_818_regclass_lookup")
        .expect("lookup schema");
    fixture
        .execute("CREATE TABLE issue_818_regclass_lookup.item (id INTEGER)")
        .expect("lookup table");
    fixture
        .execute("SET search_path TO issue_818_regclass_lookup, public")
        .expect("search path");

    // Act
    let resolved = fixture
        .execute(
            "SELECT to_regclass('item') = to_regclass('issue_818_regclass_lookup.item'), to_regclass('missing_item') IS NULL",
        )
        .expect("regclass lookup in search path");
    fixture
        .execute("DROP TABLE item")
        .expect("drop lookup table");
    let missing = fixture
        .execute("SELECT to_regclass('item') IS NULL")
        .expect("missing regclass lookup after drop");

    // Assert
    assert_eq!(
        resolved.rows(),
        &[vec![Value::Bool(true), Value::Bool(true),]]
    );
    assert_eq!(missing.rows(), &[vec![Value::Bool(true)]]);
}

#[test]
fn should_resolve_shadowed_regclass_names_by_search_path_precedence() {
    // Arrange
    let fixture = sql_fixture(
        "issue-818-shadowed-regclass-search-path",
        &[
            "CREATE SCHEMA issue_818_relation_a",
            "CREATE SCHEMA issue_818_relation_b",
            "CREATE TABLE issue_818_relation_a.item (id INTEGER)",
            "CREATE TABLE issue_818_relation_b.item (id INTEGER)",
        ],
    );
    fixture.cassie.startup().expect("startup");

    // Act
    fixture
        .execute("SET search_path TO issue_818_relation_a, issue_818_relation_b, public")
        .expect("put the first relation schema first");
    let first_path = fixture
        .execute(
            "SELECT to_regclass('item')::oid = to_regclass('issue_818_relation_a.item')::oid, \
                    to_regclass('item')::oid = to_regclass('issue_818_relation_b.item')::oid",
        )
        .expect("resolve the first same-named relation");
    fixture
        .execute("SET search_path TO issue_818_relation_b, issue_818_relation_a, public")
        .expect("put the second relation schema first");
    let second_path = fixture
        .execute(
            "SELECT to_regclass('item')::oid = to_regclass('issue_818_relation_a.item')::oid, \
                    to_regclass('item')::oid = to_regclass('issue_818_relation_b.item')::oid",
        )
        .expect("resolve the second same-named relation");

    // Assert
    assert_eq!(
        first_path.rows(),
        vec![vec![Value::Bool(true), Value::Bool(false)]]
    );
    assert_eq!(
        second_path.rows(),
        vec![vec![Value::Bool(false), Value::Bool(true)]]
    );
}

#[test]
fn should_resolve_regprocedure_signature_aliases_including_missing_overloads() {
    // Arrange
    let fixture = sql_fixture("issue-818-regprocedure-overload-resolution", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT to_regprocedure('pg_catalog.abs(integer)') = to_regprocedure('pg_catalog.abs(int4)'), to_regprocedure('pg_catalog.abs(text)') IS NULL",
        )
        .expect("regprocedure aliases and nullable lookup");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![Value::Bool(true), Value::Bool(true)]]
    );
}

#[test]
fn should_resolve_bounded_array_lookup_signatures() {
    // Arrange
    let fixture = sql_fixture("issue-818-regtype-array-bounds", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT 'integer[ ]'::regtype::oid, \
                    to_regtype('pg_catalog.int4 [2]')::oid, \
                    to_regtype('integer[ 2 ][3]')::oid, \
                    to_regtype('numeric(5, 2)[3]')::oid, \
                    to_regtype('integer[1_0]')::oid, \
                    to_regtype('integer[0x2]')::oid, \
                    to_regtype('integer[0o2]')::oid, \
                    to_regtype('integer[0b10]')::oid, \
                    to_regtype('integer/* type */[2]')::oid, \
                    to_regtype('integer[ /* bound */ 2 /* close */ ]')::oid, \
                    to_regtype('integer[2] /* between dimensions */ [3]')::oid, \
                    to_regtype('integer[-- bound comment\n2]')::oid, \
                    to_regprocedure('pg_catalog.array_fill(anyelement, integer[2])')::oid, \
                    to_regtype('_int4[]') IS NULL, \
                    to_regtype('_int4[2]') IS NULL",
        )
        .expect("resolve builtin array dimensions in object identifier names");
    let invalid = fixture
        .execute("SELECT 'integer[\u{00a0}2]'::regtype")
        .expect_err("a regtype cast rejects non-SQL whitespace");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1_231),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1007),
            Value::Int64(1_193),
            Value::Bool(true),
            Value::Bool(true),
        ]]
    );
    match &invalid {
        cassie_runtime::CassieError::ObjectIdentifier(
            error @ cassie::types::ObjectIdentifierError::TypeNameSyntax(name),
        ) => {
            assert_eq!(name, "integer[\u{00a0}2]");
            assert_eq!(error.sqlstate(), "42601");
        }
        other => panic!("unexpected regtype error: {other:?}"),
    }
    assert_eq!(invalid.to_string(), "invalid type name syntax");
}

#[test]
fn should_resolve_regnamespace_only_within_the_active_database() {
    // Arrange
    let fixture = sql_fixture("issue-818-regnamespace-database-scope", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute("CREATE SCHEMA issue_818_namespace_current_only")
        .expect("create namespace in the current database");
    fixture
        .execute("CREATE DATABASE issue_818_regnamespace_tenant")
        .expect("create a second database");
    let tenant = fixture
        .cassie
        .create_session("tester", Some("issue_818_regnamespace_tenant".to_owned()));
    fixture
        .cassie
        .execute_sql(
            &tenant,
            "CREATE SCHEMA issue_818_namespace_other_only",
            vec![],
        )
        .expect("create a namespace in the second database");

    // Act
    let current = fixture
        .execute(
            "SELECT to_regnamespace('issue_818_namespace_current_only') IS NOT NULL, \
                    to_regnamespace('issue_818_namespace_other_only') IS NULL, \
                    to_regnamespace('issue_818_namespace_missing') IS NULL",
        )
        .expect("resolve namespaces only from the current database");
    let other = fixture
        .cassie
        .execute_sql(
            &tenant,
            "SELECT to_regnamespace('issue_818_namespace_other_only') IS NOT NULL, \
                    to_regnamespace('issue_818_namespace_current_only') IS NULL, \
                    to_regnamespace('issue_818_namespace_missing') IS NULL",
            vec![],
        )
        .expect("resolve namespaces only from the second database");

    // Assert
    assert_eq!(
        current.rows(),
        &[vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true)
        ]]
    );
    assert_eq!(
        other.rows(),
        &[vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true)
        ]]
    );
}

#[test]
fn should_preserve_overload_identity_through_regprocedure_casts() {
    // Arrange
    let fixture = sql_fixture("issue-818-regprocedure-oid-identity", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT CAST(CAST('pg_catalog.abs(integer)' AS regprocedure) AS text), \
                    CAST(CAST('pg_catalog.abs(integer)' AS regprocedure) AS oid) = \
                      CAST(to_regprocedure('pg_catalog.abs(int4)') AS oid)",
        )
        .expect("resolve the explicit regprocedure overload identity");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![
            Value::String("abs(integer)".to_owned()),
            Value::Bool(true)
        ]]
    );
}

#[test]
fn should_resolve_builtin_collation_through_to_regcollation() {
    // Arrange
    let fixture = sql_fixture("issue-818-to-regcollation-builtin", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT to_regcollation('pg_catalog.\"default\"') IS NOT NULL")
        .expect("built-in collation lookup");

    // Assert
    assert_eq!(selected.rows(), vec![vec![Value::Bool(true)]]);
}

#[test]
fn should_resolve_a_created_role_through_to_regrole() {
    // Arrange
    let fixture = sql_fixture(
        "issue-818-to-regrole-created-role",
        &["CREATE ROLE issue_818_lookup_role"],
    );
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT to_regrole('issue_818_lookup_role') IS NOT NULL")
        .expect("created role lookup");

    // Assert
    assert_eq!(selected.rows(), vec![vec![Value::Bool(true)]]);
}

#[test]
fn should_resolve_a_builtin_function_through_to_regproc() {
    // Arrange
    let fixture = sql_fixture("issue-818-to-regproc-builtin-function", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT to_regproc('pg_catalog.now') IS NOT NULL")
        .expect("built-in regproc lookup");

    // Assert
    assert_eq!(selected.rows(), vec![vec![Value::Bool(true)]]);
}

#[test]
fn should_report_a_resolved_scalar_type_with_pg_typeof() {
    // Arrange
    let fixture = sql_fixture("issue-817-pg-typeof-resolution", &[]);
    fixture.cassie.startup().expect("startup");
    let expected = vec![vec![Value::String("integer".to_owned())]];

    // Act
    let selected = fixture
        .execute("SELECT pg_typeof(1)::text")
        .expect("resolved scalar type name");

    // Assert
    assert_eq!(selected.rows(), expected);
}

#[test]
fn should_resolve_regclass_only_within_the_active_database() {
    // Arrange
    let fixture = sql_fixture("issue-818-regclass-database-scope", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute("CREATE TABLE issue_818_current_scope_only (id INTEGER)")
        .expect("current database relation");
    fixture
        .execute("CREATE DATABASE issue_818_regclass_tenant")
        .expect("second database");
    let tenant = fixture
        .cassie
        .create_session("tester", Some("issue_818_regclass_tenant".to_owned()));
    fixture
        .cassie
        .execute_sql(
            &tenant,
            "CREATE TABLE issue_818_other_scope_only (id INTEGER)",
            vec![],
        )
        .expect("other database relation");

    // Act
    let current = fixture
        .execute(
            "SELECT to_regclass('issue_818_current_scope_only') IS NOT NULL, \
                    to_regclass('issue_818_other_scope_only') IS NULL",
        )
        .expect("resolve relations in the current database only");
    let other = fixture
        .cassie
        .execute_sql(
            &tenant,
            "SELECT to_regclass('issue_818_other_scope_only') IS NOT NULL, \
                    to_regclass('issue_818_current_scope_only') IS NULL",
            vec![],
        )
        .expect("resolve relations in the second database only");

    // Assert
    let expected = vec![vec![Value::Bool(true), Value::Bool(true)]];
    assert_eq!(current.rows(), expected);
    assert_eq!(other.rows(), expected);
}

#[test]
fn should_support_regproc_text_io() {
    // Arrange
    let fixture = sql_fixture("issue-818-regproc-text-io", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT 'pg_catalog.now'::regproc")
        .expect("regproc text input and output");

    // Assert
    assert_eq!(selected.rows(), vec![vec![Value::String("now".to_owned())]]);
}

#[test]
fn should_support_regoper_text_io() {
    // Arrange
    let fixture = sql_fixture("issue-818-regoper-text-io", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT 'pg_catalog.|/'::regoper")
        .expect("regoper text input and output");

    // Assert
    assert_eq!(selected.rows(), vec![vec![Value::String("|/".to_owned())]]);
}

#[test]
fn should_resolve_regoper_lookup_results() {
    // Arrange
    let fixture = sql_fixture("issue-818-to-regoper-lookup", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT to_regoper('pg_catalog.|/'), to_regoper('pg_catalog.no_such_operator') IS NULL",
        )
        .expect("regoper lookup and missing-object behavior");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![Value::String("|/".to_owned()), Value::Bool(true)]]
    );
}

#[test]
fn should_support_regoperator_text_io() {
    // Arrange
    let fixture = sql_fixture("issue-818-regoperator-text-io", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT 'pg_catalog.+(integer,integer)'::regoperator")
        .expect("regoperator text input and output");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![Value::String("+(integer,integer)".to_owned())]]
    );
}

#[test]
fn should_resolve_regoperator_overload_lookup_results() {
    // Arrange
    let fixture = sql_fixture("issue-818-to-regoperator-lookup", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute(
            "SELECT to_regoperator('pg_catalog.+(integer,integer)'), to_regoperator('pg_catalog.+(text,text)') IS NULL",
        )
        .expect("regoperator overload lookup and missing-object behavior");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![
            Value::String("+(integer,integer)".to_owned()),
            Value::Bool(true)
        ]]
    );
}

#[test]
fn should_support_regrole_text_io() {
    // Arrange
    let fixture = sql_fixture(
        "issue-818-regrole-text-io",
        &["CREATE ROLE issue_818_regrole_text"],
    );
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT 'issue_818_regrole_text'::regrole")
        .expect("regrole text input and output");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![Value::String("issue_818_regrole_text".to_owned())]]
    );
}

#[test]
fn should_support_regconfig_text_io() {
    // Arrange
    let fixture = sql_fixture("issue-818-regconfig-text-io", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT 'pg_catalog.simple'::regconfig")
        .expect("regconfig text input and output");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![Value::String("simple".to_owned())]]
    );
}

#[test]
fn should_support_regdictionary_text_io() {
    // Arrange
    let fixture = sql_fixture("issue-818-regdictionary-text-io", &[]);
    fixture.cassie.startup().expect("startup");

    // Act
    let selected = fixture
        .execute("SELECT 'pg_catalog.simple'::regdictionary")
        .expect("regdictionary text input and output");

    // Assert
    assert_eq!(
        selected.rows(),
        vec![vec![Value::String("simple".to_owned())]]
    );
}

#[test]
fn should_keep_installed_vector_type_after_materialized_view_drop() {
    // Arrange
    let fixture = sql_fixture("catalog-matview-vector-type-lifecycle", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute_as_root("CREATE EXTENSION vector VERSION '0.8.7'")
        .expect("install vector type");
    fixture
        .execute("CREATE TABLE mv_type_source (id INTEGER)")
        .expect("source table");
    fixture.execute(
        "CREATE MATERIALIZED VIEW mv_type_projection AS SELECT CAST(NULL AS VECTOR(11)) AS embedding, CAST(NULL AS VECTOR(11)) AS duplicate FROM mv_type_source WITH NO DATA",
    ).expect("unpopulated materialized view with repeated vector identity");

    // Act
    let types = fixture.execute(
        "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector' ORDER BY oid",
    ).expect("installed vector type");
    let attributes = fixture.execute(
        "SELECT a.attname, a.atttypid FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON a.attrelid = c.oid JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid WHERE c.relname = 'mv_type_projection' AND n.nspname = 'public' ORDER BY a.attnum",
    ).expect("materialized view attribute identities");
    fixture
        .execute("DROP MATERIALIZED VIEW mv_type_projection")
        .expect("drop materialized view");
    let after_drop = fixture
        .execute(
            "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector'",
        )
        .expect("type remains while extension is installed");

    // Assert
    assert_eq!(types.rows().len(), 1);
    assert_eq!(
        attributes.rows(),
        vec![
            vec![
                Value::String("embedding".to_string()),
                types.rows()[0][0].clone()
            ],
            vec![
                Value::String("duplicate".to_string()),
                types.rows()[0][0].clone()
            ],
        ]
    );
    assert_eq!(after_drop.rows(), types.rows());
}

#[test]
fn should_scope_unpopulated_materialized_view_vector_types_to_current_database() {
    // Arrange
    let fixture = sql_fixture("catalog-matview-vector-type-database", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute("CREATE DATABASE mv_type_tenant")
        .expect("tenant database");
    let tenant = fixture
        .cassie
        .create_session("root", Some("mv_type_tenant".to_string()));
    fixture
        .cassie
        .execute_sql(&tenant, "CREATE EXTENSION vector VERSION '0.8.7'", vec![])
        .expect("install vector in tenant database");
    fixture
        .cassie
        .execute_sql(&tenant, "CREATE TABLE mv_type_source (id INTEGER)", vec![])
        .expect("tenant source");
    fixture.cassie.execute_sql(&tenant, "CREATE MATERIALIZED VIEW mv_type_projection AS SELECT CAST(NULL AS VECTOR(13)) AS embedding FROM mv_type_source WITH NO DATA", vec![]).expect("tenant view");
    let query =
        "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector'";

    // Act
    let current = fixture.execute(query).expect("original database registry");
    let other = fixture
        .cassie
        .execute_sql(&tenant, query, vec![])
        .expect("tenant registry");

    // Assert
    assert_eq!(current.rows(), &[] as &[Vec<Value>]);
    assert_eq!(other.rows().len(), 1);
    assert_eq!(other.rows()[0][1], Value::String("vector".to_string()));
}

#[test]
fn should_retain_installed_vector_type_after_view_creation_rollback() {
    // Arrange
    let fixture = sql_fixture("catalog-matview-vector-type-rollback", &[]);
    fixture.cassie.startup().expect("startup");
    fixture
        .execute_as_root("CREATE EXTENSION vector VERSION '0.8.7'")
        .expect("install vector type");
    fixture
        .execute("CREATE TABLE mv_rollback_source (id INTEGER)")
        .expect("source table");
    fixture.execute("BEGIN").expect("begin transaction");
    fixture.execute(
        "CREATE MATERIALIZED VIEW mv_rollback_projection AS SELECT CAST(NULL AS VECTOR(17)) AS embedding FROM mv_rollback_source WITH NO DATA",
    ).expect("transaction-owned materialized view");
    let query =
        "SELECT oid, typname, typlen, typelem FROM pg_catalog.pg_type WHERE typname = 'vector'";

    // Act
    let inside = fixture
        .execute(query)
        .expect("transaction-owned type identity");
    fixture
        .execute("ROLLBACK")
        .expect("discard transaction-owned view");
    let after = fixture.execute(query).expect("registry after rollback");

    // Assert
    assert_eq!(inside.rows().len(), 1);
    assert_eq!(after.rows(), inside.rows());
}
