//! `regproc` and `regprocedure` over the built-in `pg_proc` rows together with
//! the database's user-defined functions and procedures.
//!
//! A user routine's OID comes from the `object_id` allocated when it was
//! created, so it survives restart and `CREATE OR REPLACE` and is never reused.
//! A routine stored without an `object_id` publishes no OID.
use super::ObjectScope;
use crate::builtin_identity::{builtin_array_oid, builtin_identities, BuiltinProcRow};
use crate::catalog::{parse_name, ParsedName, DEFAULT_SCHEMA};
use crate::object_identity::{builtin_type_oid, quote_identifier, signature};
use cassie_core::catalog::identifier::qualified_name;
use cassie_core::types::{DataType, ObjectIdKind, ObjectIdentifierError};
use cassie_sql::routine_declarations::Volatility;

const PG_CATALOG: &str = "pg_catalog";
const FUNCTION_KIND: char = 'f';
const PROCEDURE_KIND: char = 'p';
/// `pg_type.oid` of `void`, the return type `pg_proc` records for a procedure.
const VOID_TYPE_OID: u32 = 2278;

/// A user-defined function or procedure as the catalogs describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineDescription {
    pub oid: u32,
    pub namespace_oid: u32,
    pub name: String,
    /// `pg_proc.prokind`: `f` function, `p` procedure.
    pub kind: char,
    /// `pg_get_function_arguments`: the name and type of each argument.
    pub arguments: String,
    /// `pg_proc.proargtypes`.
    pub argument_types: Vec<u32>,
    /// `pg_proc.proargnames`; empty for an argument without a name.
    pub argument_names: Vec<String>,
    pub return_type: u32,
    /// `pg_get_function_result`; `None` for a procedure.
    pub result: Option<String>,
    /// `pg_proc.provolatile`; a procedure is volatile.
    pub volatility: char,
    /// `pg_proc.prosrc`: the text of the body.
    pub body: String,
}

/// One routine a name can denote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Routine {
    pub(super) oid: u32,
    pub(super) schema: String,
    pub(super) name: String,
    /// `pg_proc.prokind`: `f` function, `p` procedure, `a` aggregate, `w` window.
    pub(super) kind: char,
    pub(super) arguments: Vec<u32>,
}

impl Routine {
    fn builtin(row: &BuiltinProcRow) -> Self {
        Self {
            oid: row.oid,
            schema: PG_CATALOG.to_string(),
            name: row.name.clone(),
            kind: row.kind,
            arguments: row.argument_types.clone(),
        }
    }
}

impl ObjectScope<'_> {
    /// Resolves `regproc` text: a routine name that must denote one routine.
    pub(super) fn resolve_proc(&self, text: &str) -> Result<Option<u32>, ObjectIdentifierError> {
        let (qualifier, name) = self.routine_name(text)?;
        let mut candidates = self
            .visible_routines(qualifier.as_deref(), &name)
            .into_iter();
        match (candidates.next(), candidates.next()) {
            (None, _) => Ok(None),
            (Some(routine), None) => Ok(Some(routine.oid)),
            (Some(_), Some(_)) => Err(ObjectIdentifierError::Ambiguous {
                kind: ObjectIdKind::RegProc,
                name: text.trim().to_string(),
            }),
        }
    }

    /// Resolves `regprocedure` text: a routine name and its exact argument types.
    pub(super) fn resolve_procedure(
        &self,
        text: &str,
    ) -> Result<Option<u32>, ObjectIdentifierError> {
        let (name, arguments) = signature(text)?;
        let argument_types = arguments
            .iter()
            .map(|argument| self.argument_type_oid(argument))
            .collect::<Result<Vec<_>, _>>()?;
        let (qualifier, name) = self.routine_name(&name)?;
        Ok(self
            .visible_routines(qualifier.as_deref(), &name)
            .into_iter()
            .find(|routine| routine.arguments == argument_types)
            .map(|routine| routine.oid))
    }

    /// `regproc` output: the name, schema-qualified unless it alone finds the
    /// routine through the search path.
    pub(super) fn proc_label(&self, oid: u32) -> Option<String> {
        let routine = self.routine_by_oid(oid)?;
        let candidates = self.visible_routines(None, &routine.name);
        let unique = matches!(candidates.as_slice(), [only] if only.oid == oid);
        Some(Self::routine_display_name(&routine, unique))
    }

    /// `regprocedure` output: the name with its argument type list.
    pub(super) fn procedure_label(&self, oid: u32) -> Option<String> {
        let routine = self.routine_by_oid(oid)?;
        Some(format!(
            "{}({})",
            Self::routine_display_name(&routine, self.finds(&routine)),
            self.argument_list(&routine)
        ))
    }

    /// Whether the routine's name and argument types find it on the search
    /// path. `None` for an unknown `oid`.
    #[must_use]
    pub fn routine_is_visible(&self, oid: u32) -> Option<bool> {
        self.routine_by_oid(oid).map(|routine| self.finds(&routine))
    }

    fn finds(&self, routine: &Routine) -> bool {
        self.visible_routines(None, &routine.name)
            .into_iter()
            .find(|candidate| candidate.arguments == routine.arguments)
            .is_some_and(|candidate| candidate.oid == routine.oid)
    }

    /// The user-defined functions and procedures of the session's database.
    #[must_use]
    pub fn described_routines(&self) -> Vec<RoutineDescription> {
        let functions = self.catalog.list_functions().into_iter().map(|function| {
            let volatility = match function.volatility {
                Volatility::Immutable => 'i',
                Volatility::Stable => 's',
                Volatility::Volatile => 'v',
            };
            let about = (Some(function.return_type), volatility, function.body);
            (function.name, function.args, function.object_id, about)
        });
        let procedures = self.catalog.list_procedures().into_iter().map(|procedure| {
            let about = (None, 'v', procedure.body);
            (procedure.name, procedure.args, procedure.object_id, about)
        });
        functions
            .chain(procedures)
            .filter_map(|(canonical, arguments, object_id, about)| {
                let (result, volatility, body) = about;
                let (schema, name) = self.routine_location(&canonical)?;
                let argument_types = arguments
                    .iter()
                    .map(|argument| self.data_type_oid(&argument.data_type))
                    .collect();
                let argument_names = arguments
                    .iter()
                    .map(|argument| argument.name.clone())
                    .collect();
                let arguments = arguments
                    .iter()
                    .map(|argument| {
                        let data_type = self.type_label(&argument.data_type);
                        if argument.name.is_empty() {
                            data_type
                        } else {
                            format!("{} {data_type}", quote_identifier(&argument.name))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Some(RoutineDescription {
                    oid: super::normal_oid(object_id)?,
                    namespace_oid: self.namespace_oid(&schema)?,
                    name,
                    kind: if result.is_some() {
                        FUNCTION_KIND
                    } else {
                        PROCEDURE_KIND
                    },
                    arguments,
                    argument_types,
                    argument_names,
                    return_type: result
                        .as_ref()
                        .map_or(VOID_TYPE_OID, |result| self.data_type_oid(result)),
                    result: result.as_ref().map(|result| self.type_label(result)),
                    volatility,
                    body,
                })
            })
            .collect()
    }

    fn type_label(&self, data_type: &DataType) -> String {
        match data_type {
            DataType::Vector(_) => "vector".to_string(),
            other => self.label(ObjectIdKind::RegType, self.data_type_oid(other)),
        }
    }

    /// The routine with `oid`, built-in or user-defined.
    pub(super) fn routine_by_oid(&self, oid: u32) -> Option<Routine> {
        if let Some(row) = builtin_identities().proc_by_oid(oid) {
            return Some(Routine::builtin(row));
        }
        self.user_routines()
            .into_iter()
            .find(|routine| routine.oid == oid)
    }

    /// The comma-joined `regtype` output of a routine's argument types.
    pub(super) fn argument_list(&self, routine: &Routine) -> String {
        routine
            .arguments
            .iter()
            .map(|oid| self.label(ObjectIdKind::RegType, *oid))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn routine_display_name(routine: &Routine, bare: bool) -> String {
        if bare {
            quote_identifier(&routine.name)
        } else {
            format!(
                "{}.{}",
                quote_identifier(&routine.schema),
                quote_identifier(&routine.name)
            )
        }
    }

    /// Splits routine name text into an optional schema and the name.
    fn routine_name(&self, text: &str) -> Result<(Option<String>, String), ObjectIdentifierError> {
        let parts = qualified_name(text)?;
        match parts.as_slice() {
            [name] => Ok((None, name.value.clone())),
            [schema, name] => Ok((Some(schema.value.clone()), name.value.clone())),
            [database, schema, name] => {
                if database.value.eq_ignore_ascii_case(self.scope.database) {
                    Ok((Some(schema.value.clone()), name.value.clone()))
                } else {
                    Err(ObjectIdentifierError::CrossDatabase(text.to_string()))
                }
            }
            _ => Err(ObjectIdentifierError::ImproperQualifiedName(
                text.to_string(),
            )),
        }
    }

    /// Routines named `name` that the search path (or `qualifier`) exposes, in
    /// path order. A routine whose argument types repeat an earlier one is
    /// shadowed by it.
    fn visible_routines(&self, qualifier: Option<&str>, name: &str) -> Vec<Routine> {
        let schemas = qualifier.map_or_else(
            || {
                self.scope
                    .relation_search_order()
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            },
            |schema| vec![schema.to_string()],
        );
        let user = self.user_routines();
        let mut found: Vec<Routine> = Vec::new();
        for schema in schemas {
            let builtin = schema
                .eq_ignore_ascii_case(PG_CATALOG)
                .then(|| builtin_identities().procs_named(name).map(Routine::builtin))
                .into_iter()
                .flatten();
            let defined = user
                .iter()
                .filter(|routine| {
                    routine.schema.eq_ignore_ascii_case(&schema)
                        && routine.name.eq_ignore_ascii_case(name)
                })
                .cloned();
            for routine in builtin.chain(defined) {
                if !found
                    .iter()
                    .any(|known| known.arguments == routine.arguments)
                {
                    found.push(routine);
                }
            }
        }
        found
    }

    /// The user-defined functions and procedures of the session's database.
    pub(super) fn user_routines(&self) -> Vec<Routine> {
        let functions = self.catalog.list_functions().into_iter().map(|function| {
            (
                function.name,
                function.args,
                function.object_id,
                FUNCTION_KIND,
            )
        });
        let procedures = self.catalog.list_procedures().into_iter().map(|procedure| {
            (
                procedure.name,
                procedure.args,
                procedure.object_id,
                PROCEDURE_KIND,
            )
        });
        functions
            .chain(procedures)
            .filter_map(|(canonical, arguments, object_id, kind)| {
                let (schema, name) = self.routine_location(&canonical)?;
                Some(Routine {
                    oid: super::normal_oid(object_id)?,
                    schema,
                    name,
                    kind,
                    arguments: arguments
                        .iter()
                        .map(|argument| self.data_type_oid(&argument.data_type))
                        .collect(),
                })
            })
            .collect()
    }

    /// The schema and local name of a stored routine in the session's database.
    fn routine_location(&self, canonical: &str) -> Option<(String, String)> {
        let unscoped = self.catalog.database_map_is_empty();
        match parse_name(canonical).ok()? {
            ParsedName::DatabaseQualified {
                database,
                schema,
                name,
            } => database
                .eq_ignore_ascii_case(self.scope.database)
                .then_some((schema, name)),
            ParsedName::SchemaQualified { schema, name } if unscoped => Some((schema, name)),
            ParsedName::Unqualified(name) if unscoped => Some((DEFAULT_SCHEMA.to_string(), name)),
            _ => None,
        }
    }

    /// The OID of a type named in a routine signature.
    fn argument_type_oid(&self, text: &str) -> Result<u32, ObjectIdentifierError> {
        if let Some(oid) = builtin_type_oid(text)? {
            return Ok(oid);
        }
        self.resolve_user_type(text)?
            .ok_or_else(|| ObjectIdentifierError::Undefined {
                kind: ObjectIdKind::RegType,
                name: text.to_string(),
            })
    }

    /// The `pg_type.oid` a declared argument type has; array dimensions
    /// collapse to the one-dimensional array type as in PostgreSQL.
    fn data_type_oid(&self, data_type: &DataType) -> u32 {
        let mut element = data_type;
        let mut is_array = false;
        while let DataType::Array(inner) = element {
            element = inner;
            is_array = true;
        }
        if let DataType::Composite(descriptor) = element {
            return if is_array {
                descriptor.array_oid
            } else {
                descriptor.oid
            };
        }
        if let DataType::Enum(descriptor) = element {
            return if is_array {
                descriptor.array_oid
            } else {
                descriptor.oid
            };
        }
        // A domain argument is identified by the domain, not its base type.
        if let DataType::Domain(descriptor) = element {
            return if is_array {
                descriptor.array_oid
            } else {
                descriptor.oid
            };
        }
        let oid = super::type_oid_for_database(self.catalog, self.scope.database, element)
            .and_then(|oid| u32::try_from(oid).ok())
            .unwrap_or(0);
        if is_array {
            builtin_array_oid(oid).unwrap_or(0)
        } else {
            oid
        }
    }
}

#[cfg(test)]
#[path = "user_routines_tests.rs"]
mod tests;
