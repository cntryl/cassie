//! Session-scoped parsing: composite, domain and enum type names resolve against the catalog.

use std::rc::Rc;

use super::{Cassie, CassieSession};
use crate::runtime::statement_cache::StatementContext;
use crate::sql::ast::ParsedStatement;
use crate::sql::{with_domain_scope, with_enum_scope, with_type_scope, TypeResolver};
use crate::types::CompositeRef;
use cassie_binder::BindingContext;
use cassie_catalog::user_types::{resolve_user_type, UserType};
use cassie_runtime::CassieError;

/// A parse served from, or retained in, the statement cache; or one made
/// under a transaction-local catalog, which the cache never holds.
enum Reused {
    Cached(std::sync::Arc<crate::runtime::statement_cache::CachedStatement>),
    Uncached(Box<ParsedStatement>),
}

/// What the result columns of a prepared statement were derived from, besides
/// its text and declared parameter types.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultShapeContext {
    binding_revision: u64,
    schema_epoch: u64,
    /// The user, database and resolved search path.
    scope: u64,
}

/// Immutable view for wire preflight. Only the worker's own lookup may
/// supply an executable parse in its current session and catalog context.
#[doc(hidden)]
pub struct PreflightStatement(Reused);

impl std::ops::Deref for PreflightStatement {
    type Target = ParsedStatement;

    fn deref(&self) -> &Self::Target {
        match &self.0 {
            Reused::Cached(entry) => entry.parsed(),
            Reused::Uncached(parsed) => parsed,
        }
    }
}

impl From<ParsedStatement> for PreflightStatement {
    fn from(parsed: ParsedStatement) -> Self {
        Self(Reused::Uncached(Box::new(parsed)))
    }
}

#[cfg(test)]
#[path = "statement_cache_tests.rs"]
mod statement_cache_tests;

impl Cassie {
    /// The catalog `session` reads types from: a type created inside its open
    /// transaction lives in the catalog overlay until commit, and a
    /// repeatable-read transaction reads its snapshot.
    pub(super) fn type_catalog(&self, session: Option<&CassieSession>) -> crate::catalog::Catalog {
        session
            .and_then(CassieSession::transaction_catalog_overlay)
            .or_else(|| {
                // REPEATABLE READ executes against its snapshot, so names must
                // resolve against the same descriptors.
                session
                    .and_then(CassieSession::transaction_catalog_snapshot)
                    .map(|snapshot| snapshot.catalog().clone())
            })
            .unwrap_or_else(|| self.catalog.clone())
    }

    /// Resolver mapping raw type text to a composite type visible to `session`.
    pub(crate) fn composite_type_resolver(&self, session: Option<&CassieSession>) -> TypeResolver {
        let context = self.binding_context_for_session(session);
        let catalog = self.type_catalog(session);
        let database = context.database.clone();
        let search_order = context
            .relation_search_order()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        Rc::new(move |raw: &str| -> Option<CompositeRef> {
            let order = search_order.iter().map(String::as_str).collect::<Vec<_>>();
            // One search-path walk decides among enum, composite, domain and
            // table row types, so an earlier schema's type of another kind
            // shadows a composite further along the path.
            match resolve_user_type(&catalog, &database, &order, raw)? {
                UserType::Composite(metadata) => Some(metadata.descriptor()),
                // Every table owns a row type named like the table.
                UserType::RowType(descriptor) => Some(descriptor),
                UserType::Enum(_) | UserType::Domain(_) => None,
            }
        })
    }

    /// Parses `sql` with `session`'s composite type names in scope.
    ///
    /// # Errors
    /// Returns an error when the syntax or session-scoped type names cannot be resolved.
    pub fn parse_statement_for_session(
        &self,
        session: Option<&CassieSession>,
        sql: &str,
    ) -> Result<ParsedStatement, CassieError> {
        Ok(match self.parse_statement_reusing(session, sql)? {
            Reused::Cached(entry) => entry.parsed().clone(),
            Reused::Uncached(parsed) => *parsed,
        })
    }

    /// Classify one Simple Query statement without copying a cached tree.
    ///
    /// # Errors
    /// Returns the same syntax or type-resolution errors as
    /// [`Self::parse_statement_for_session`].
    #[doc(hidden)]
    pub fn preflight_statement_for_session(
        &self,
        session: &CassieSession,
        sql: &str,
    ) -> Result<PreflightStatement, CassieError> {
        if sql.len() > crate::runtime::statement_cache::MAX_CACHED_STATEMENT_BYTES {
            return self
                .parse_statement_for_session(Some(session), sql)
                .map(Into::into);
        }
        self.parse_statement_reusing(Some(session), sql)
            .map(PreflightStatement)
    }

    /// Parses `sql` as [`Self::parse_statement_for_session`] does and returns
    /// its plan-cache fingerprint. Repeated text in the same parse context
    /// reuses the earlier parse and fingerprint.
    ///
    /// # Errors
    /// Returns an error when the syntax or session-scoped type names cannot be resolved.
    pub fn parse_statement_with_fingerprint_for_session(
        &self,
        session: Option<&CassieSession>,
        sql: &str,
    ) -> Result<(ParsedStatement, u64), CassieError> {
        Ok(match self.parse_statement_reusing(session, sql)? {
            Reused::Cached(entry) => (entry.parsed().clone(), entry.fingerprint()),
            Reused::Uncached(parsed) => {
                let fingerprint = crate::runtime::sql_fingerprint(&parsed);
                (*parsed, fingerprint)
            }
        })
    }

    /// Parses the query of `view` with the types that its own path finds,
    /// whatever the path of `session` is. Records of an earlier version hold no
    /// path and use the session's.
    pub(crate) fn parse_view_query(
        &self,
        session: Option<&CassieSession>,
        view: &crate::catalog::ViewMeta,
    ) -> Result<ParsedStatement, CassieError> {
        if view.function_dependency_search_path.is_empty() {
            return self.parse_statement_for_session(session, &view.query);
        }
        let database = crate::catalog::relation_database_name(&view.name)
            .unwrap_or_else(|| self.default_database.clone());
        let bindings =
            BindingContext::scoped(database, view.function_dependency_search_path.clone());
        Ok(
            match self.parse_statement_in_context(session, &view.query, &bindings)? {
                Reused::Cached(entry) => entry.parsed().clone(),
                Reused::Uncached(parsed) => *parsed,
            },
        )
    }

    fn parse_statement_reusing(
        &self,
        session: Option<&CassieSession>,
        sql: &str,
    ) -> Result<Reused, CassieError> {
        self.parse_statement_in_context(session, sql, &self.binding_context_for_session(session))
    }

    fn parse_statement_in_context(
        &self,
        session: Option<&CassieSession>,
        sql: &str,
        bindings: &BindingContext,
    ) -> Result<Reused, CassieError> {
        let parse = || {
            let catalog = self.type_catalog(session);
            crate::sql::parse_statement_in_catalog(&catalog, bindings, sql)
                .map_err(|error| crate::app::sql_error(&error))
        };
        let Some(context) = self.statement_context(session, bindings) else {
            return Ok(Reused::Uncached(Box::new(parse()?)));
        };
        if let Some(entry) = self.runtime.statement_cache_lookup(sql, &context) {
            return Ok(Reused::Cached(entry));
        }
        let parsed = parse()?;
        Ok(Reused::Cached(
            self.runtime.statement_cache_store(sql, context, parsed),
        ))
    }

    /// Everything a parse of `session`'s text reads besides the text itself,
    /// or `None` while a transaction-local catalog or snapshot is in effect.
    fn statement_context(
        &self,
        session: Option<&CassieSession>,
        bindings: &BindingContext,
    ) -> Option<StatementContext> {
        if session.is_some_and(|session| {
            session.transaction_catalog_overlay().is_some()
                || session.transaction_catalog_snapshot().is_some()
        }) {
            return None;
        }
        // Read the revisions first: a concurrent catalog change then leaves
        // this parse under the older key, which no later lookup produces.
        let binding_revision = self.catalog.binding_revision();
        let schema_epoch = self.runtime.schema_epoch();
        Some(StatementContext {
            search_path: bindings
                .relation_search_order()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            database: bindings.database.clone(),
            binding_revision,
            schema_epoch,
        })
    }

    /// The context in which `parsed` has the result columns that a Describe
    /// derives now. Two equal contexts give the same columns. `None` when the
    /// columns can depend on more than the context holds: a transaction-local
    /// catalog, an external authority, storage that needs recovery, or a
    /// statement whose output is not planned.
    #[doc(hidden)]
    #[must_use]
    pub fn result_shape_context(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
    ) -> Option<ResultShapeContext> {
        if !matches!(parsed.statement, crate::sql::ast::QueryStatement::Select(_))
            && !Self::is_prepared_dml_statement(&parsed.statement)
        {
            return None;
        }
        if session.uses_aws_iam() || self.check_storage_recovery_required().is_err() {
            return None;
        }
        // An Execute asks before its operation owns the transaction, and the
        // overlay itself is hidden from it until then.
        if session.transaction_catalog_version().is_some() {
            return None;
        }
        let context = self.statement_context(
            Some(session),
            &self.binding_context_for_session(Some(session)),
        )?;
        Some(ResultShapeContext {
            binding_revision: context.binding_revision,
            schema_epoch: context.schema_epoch,
            scope: crate::runtime::stable_fingerprint(&(
                &session.user,
                &context.database,
                &context.search_path,
            )),
        })
    }

    /// Parses a data type name with `session`'s composite and domain type
    /// names in scope (declared PREPARE parameters, CTAS result columns).
    pub(crate) fn parse_data_type_for_session(
        &self,
        session: Option<&CassieSession>,
        raw: &str,
    ) -> Result<crate::types::DataType, String> {
        let resolver = self.composite_type_resolver(session);
        let domains = self.domain_type_resolver(session);
        let enums = self.enum_type_resolver(session);
        with_enum_scope(enums, || {
            with_domain_scope(domains, || {
                with_type_scope(resolver, || {
                    crate::sql::parser::parse_data_type_in_scope(raw)
                })
            })
        })
        .map_err(|error| error.to_string())
    }
}
