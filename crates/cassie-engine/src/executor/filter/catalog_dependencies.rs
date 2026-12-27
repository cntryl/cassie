//! Live catalog dependencies of expressions after a deferred evaluation.

use super::{object_ids, DataType, Expr, FunctionCall, FunctionMeta, HashMap};
use crate::sql::functions::{function, FunctionId};

pub(crate) fn expression_uses_live_catalog(
    expression: &Expr,
    routines: &HashMap<String, FunctionMeta>,
) -> bool {
    expression.any_descendant_or_self(&mut |part| match part {
        Expr::Cast {
            data_type,
            source_type,
            ..
        } => {
            matches!(
                data_type,
                DataType::Domain(_) | DataType::Enum(_) | DataType::Composite(_)
            ) || object_ids::catalog_cast_kind(data_type, source_type.as_ref()).is_some()
        }
        Expr::Exists(_) | Expr::Subquery(_) => true,
        Expr::Function(call) => call_uses_live_catalog(call, routines),
        _ => false,
    })
}

pub(crate) fn call_uses_live_catalog(
    call: &FunctionCall,
    routines: &HashMap<String, FunctionMeta>,
) -> bool {
    let name = call.name.to_ascii_lowercase();
    if routines.contains_key(&name) {
        // A SQL routine may resolve another call, object, or subquery at use.
        return true;
    }
    let local = name.strip_prefix("pg_catalog.").unwrap_or(&name);
    function(&name)
        .or_else(|| function(local))
        .is_some_and(|metadata| {
            matches!(
                metadata.id,
                FunctionId::HasDatabasePrivilege
                    | FunctionId::HasSchemaPrivilege
                    | FunctionId::HasTablePrivilege
                    | FunctionId::HasAnyColumnPrivilege
                    | FunctionId::CurrentSchema
                    | FunctionId::CurrentSchemas
                    | FunctionId::FormatType
                    | FunctionId::PgGetIndexDef
                    | FunctionId::PgGetConstraintDef
                    | FunctionId::PgGetViewDef
                    | FunctionId::PgGetUserById
                    | FunctionId::AclDefault
                    | FunctionId::PgRelationIsPublishable
                    | FunctionId::PgTableIsVisible
                    | FunctionId::PgTypeIsVisible
                    | FunctionId::PgFunctionIsVisible
                    | FunctionId::PgRelationSize
                    | FunctionId::PgTableSize
                    | FunctionId::PgDatabaseSize
                    | FunctionId::PgGetFunctionArguments
                    | FunctionId::PgGetFunctionIdentityArguments
                    | FunctionId::PgGetFunctionResult
                    | FunctionId::ObjDescription
                    | FunctionId::ShobjDescription
                    | FunctionId::ColDescription
                    | FunctionId::ToRegClass
                    | FunctionId::ToRegCollation
                    | FunctionId::ToRegNamespace
                    | FunctionId::ToRegOper
                    | FunctionId::ToRegOperator
                    | FunctionId::ToRegProc
                    | FunctionId::ToRegProcedure
                    | FunctionId::ToRegRole
                    | FunctionId::ToRegType
                    | FunctionId::Nextval
                    | FunctionId::Currval
                    | FunctionId::Setval
                    | FunctionId::Lastval
                    | FunctionId::PgGetSerialSequence
                    | FunctionId::GraphKeyPart
                    | FunctionId::GraphKeyPartTagged
                    | FunctionId::GraphVertexRef
                    | FunctionId::GraphEdgeRef
                    | FunctionId::GraphPathToJsonb
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::ast::CastIdentity;
    use crate::types::ObjectIdKind;

    #[test]
    fn should_classify_late_catalog_functions_by_their_builtin_identity() {
        // Arrange
        let routines = HashMap::new();
        let cases = [
            ("pg_catalog.HAS_TABLE_PRIVILEGE", true),
            ("pg_get_serial_sequence", true),
            ("pg_get_userbyid", true),
            ("pg_relation_is_publishable", true),
            ("pg_table_is_visible", true),
            ("abs", false),
        ];

        // Act
        let results = cases.map(|(name, _)| {
            let call = FunctionCall {
                name: name.to_owned(),
                ..FunctionCall::default()
            };
            call_uses_live_catalog(&call, &routines)
        });

        // Assert
        assert_eq!(results, cases.map(|(_, expected)| expected));
    }

    #[test]
    fn should_distinguish_live_regclass_rendering_from_plain_oid_casts() {
        // Arrange
        let routines = HashMap::new();
        let cast = |source, result_type| Expr::Cast {
            expr: Box::new(Expr::Column("relation".to_owned())),
            data_type: result_type,
            source_type: Some(DataType::ObjectId(source)),
            identity: CastIdentity::Scalar,
        };
        let regclass = cast(ObjectIdKind::RegClass, DataType::Text);
        let oid = cast(ObjectIdKind::Oid, DataType::Text);

        // Act
        let regclass_dependency = expression_uses_live_catalog(&regclass, &routines);
        let oid_dependency = expression_uses_live_catalog(&oid, &routines);

        // Assert
        assert!(regclass_dependency);
        assert!(!oid_dependency);
    }
}
