use super::Catalog;
use crate::catalog::DatabaseMeta;
use crate::snapshot::{filtered_map, name_may_belong_to, replace_map};

impl Catalog {
    /// Captures only the metadata consulted by database publication validation.
    #[must_use]
    pub fn detached_database_transaction_base(&self, owner: &DatabaseMeta) -> Self {
        let mut snapshot = self.clone();
        snapshot.state = self.state.detached_revision_owner(self.version());
        macro_rules! capture {
            (databases, $include:expr $(, $equal:path)?) => {
                snapshot.state.replace_database_map(filtered_map(
                    &self.state.database_map().read(),
                    $include,
                ));
            };
            (collections, $include:expr $(, $equal:path)?) => {
                snapshot.state.replace_collection_map(filtered_map(
                    &self.state.collections().read(),
                    $include,
                ));
            };
            (namespaces, $include:expr $(, $equal:path)?) => {
                snapshot
                    .state
                    .replace_namespace_map(filtered_map(&self.state.namespaces().read(), $include));
            };
            (schemas, $include:expr $(, $equal:path)?) => {
                snapshot
                    .state
                    .replace_schema_map(filtered_map(&self.state.schemas().read(), $include));
            };
            (projections, $include:expr $(, $equal:path)?) => {
                snapshot.state.replace_projection_map(filtered_map(
                    &self.state.projections().read(),
                    $include,
                ));
            };
            ($field:ident, $include:expr $(, $equal:path)?) => {
                snapshot.state.objects_mut().$field = crate::state::CatalogMap::from_map(
                    filtered_map(&self.state.objects().$field.read(), $include),
                );
            };
        }
        let database = owner.name.as_str();
        crate::transaction_maps!(capture, database, owner.physical_family.as_str());
        capture!(functions, |_, record| name_may_belong_to(
            &record.name,
            database,
            false
        ));
        capture!(procedures, |_, record| name_may_belong_to(
            &record.name,
            database,
            false
        ));
        capture!(roles, |_, _| true);
        capture!(databases, |_, _| true);
        snapshot
    }

    #[must_use]
    pub fn fork_guarded_table_snapshot(&self) -> Self {
        let mut snapshot = self.clone();
        snapshot.state = self.state.fork_guarded_table_snapshot(self.version());
        // Every map modified by this statement is already scoped in the base.
        snapshot
    }

    /// Installs the known owner only. The caller holds the engine publication
    /// guard and storage owner guard spanning the durable commit.
    pub fn publish_guarded_table_snapshot(&self, staged: &Self, owner: &DatabaseMeta) {
        macro_rules! publish {
            (collections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.collections().write(),
                    &staged.state.collections().read(),
                    $include,
                );
            };
            (schemas, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.schemas().write(),
                    &staged.state.schemas().read(),
                    $include,
                );
            };
            (projections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.projections().write(),
                    &staged.state.projections().read(),
                    $include,
                );
            };
            ($field:ident, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.objects().$field.write(),
                    &staged.state.objects().$field.read(),
                    $include,
                );
            };
        }
        crate::table_maps!(publish, owner.name.as_str());
        self.bump_version();
    }

    pub fn publish_database_transaction_snapshot(&self, staged: &Self, owner: &DatabaseMeta) {
        staged.clear_uncommitted_enum_labels();
        macro_rules! publish {
            (collections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.collections().write(),
                    &staged.state.collections().read(),
                    $include,
                );
            };
            (namespaces, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.namespaces().write(),
                    &staged.state.namespaces().read(),
                    $include,
                );
            };
            (schemas, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.schemas().write(),
                    &staged.state.schemas().read(),
                    $include,
                );
            };
            (projections, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.projections().write(),
                    &staged.state.projections().read(),
                    $include,
                );
            };
            ($field:ident, $include:expr $(, $equal:path)?) => {
                replace_map(
                    &mut self.state.objects().$field.write(),
                    &staged.state.objects().$field.read(),
                    $include,
                );
            };
        }
        let database = owner.name.as_str();
        crate::transaction_maps!(publish, database, owner.physical_family.as_str());
        // A schema that is renamed or dropped takes its routines with it.
        publish!(functions, |_, record| name_may_belong_to(
            &record.name,
            database,
            false
        ));
        publish!(procedures, |_, record| name_may_belong_to(
            &record.name,
            database,
            false
        ));
        self.bump_version();
    }
}
