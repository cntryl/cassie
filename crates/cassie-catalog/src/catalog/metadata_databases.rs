use super::Catalog;
use crate::catalog::DatabaseMeta;

impl Catalog {
    pub fn register_database(&self, name: &str, description: Option<String>) {
        self.register_database_metadata(DatabaseMeta::new(name, description));
    }

    pub fn register_database_metadata(&self, database: DatabaseMeta) {
        self.state.register_database(database);
    }

    pub fn unregister_database(&self, name: &str) {
        self.state.unregister_database(name);
    }

    #[must_use]
    pub fn get_database(&self, name: &str) -> Option<DatabaseMeta> {
        self.state.get_database(name)
    }

    #[must_use]
    pub fn database_exists(&self, name: &str) -> bool {
        self.state.database_exists(name)
    }

    pub(crate) fn database_map_is_empty(&self) -> bool {
        self.state.database_map().read().is_empty()
    }

    #[must_use]
    pub fn list_databases(&self) -> Vec<DatabaseMeta> {
        self.state.list_databases()
    }
}
