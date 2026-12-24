//! Native transactions of one column family.
use super::super::{CassieError, ColumnFamilyHandle, Midge, StorageFamily, TransactionMode};

impl Midge {
    pub(in crate::adapter) fn transaction(
        &self,
        family: StorageFamily,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.ensure_recovered()?;
        let layout = self.ensure_families_ready()?;
        match family {
            StorageFamily::Schema => self.open_native_transaction(layout.schema.id(), mode),
            StorageFamily::Data => self.database_tx(&self.default_database, mode),
            StorageFamily::Temp => self.open_native_transaction(layout.temp.id(), mode),
        }
    }

    pub(in crate::adapter) fn transaction_by_name(
        &self,
        family: &str,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.ensure_recovered()?;
        let Some(cf) = self.engine.get_column_family(family) else {
            return Err(CassieError::StorageMissingFamily(format!(
                "required column family '{family}' is missing"
            )));
        };

        self.open_native_transaction(cf.id(), mode)
    }

    pub(super) fn open_native_transaction(
        &self,
        family: cntryl_midge::ColumnFamilyId,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.open_native(family, mode, || {
            self.publication.ensure_recovered()?;
            self.engine
                .begin_tx(family, mode)
                .map_err(CassieError::from)
        })
    }

    pub(in crate::adapter) fn get_or_create_family(
        &self,
        family: StorageFamily,
    ) -> Result<ColumnFamilyHandle, CassieError> {
        let name = family.name();
        if let Some(existing) = self.engine.get_column_family(name) {
            return Ok(existing);
        }

        self.publication.ensure_recovered()?;
        self.publication
            .observe_native(self.engine.create_column_family(name))
            .map_err(CassieError::from)
    }
}
