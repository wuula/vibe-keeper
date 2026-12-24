use crate::{Database, StorageError, database::unix_time_millis};
use rusqlite::{OptionalExtension, params};
use vibe_protocol::{MAX_ROUTING_CATALOG_BYTES, Revision, RoutingCatalog};
#[cfg(test)]
mod tests;

pub struct RoutingCatalogRepository<'a>(&'a Database);
impl<'a> RoutingCatalogRepository<'a> {
    #[must_use]
    pub const fn new(database: &'a Database) -> Self {
        Self(database)
    }

    /// # Errors
    /// Corrupt, oversized or future metadata fails closed and is never reset.
    pub fn get(&self) -> Result<RoutingCatalog, StorageError> {
        let value: Option<(String, u64)> = self
            .0
            .connection()
            .query_row(
                "SELECT value_json, revision FROM settings WHERE key='model_routing.catalog.v1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((json, revision)) = value else {
            return Ok(RoutingCatalog::default());
        };
        if json.len() > MAX_ROUTING_CATALOG_BYTES {
            return Err(StorageError::InvalidIdentity);
        }
        let catalog: RoutingCatalog =
            serde_json::from_str(&json).map_err(|_| StorageError::InvalidIdentity)?;
        if catalog.revision.get() != revision || !catalog.is_valid() {
            return Err(StorageError::InvalidIdentity);
        }
        Ok(catalog)
    }

    /// # Errors
    /// Atomic compare-and-swap rejects stale writers, invalid policy and failed persistence.
    pub fn save(
        &self,
        expected: Revision,
        mut catalog: RoutingCatalog,
    ) -> Result<RoutingCatalog, StorageError> {
        if !catalog.is_valid() {
            return Err(StorageError::InvalidIdentity);
        }
        if catalog.revision != expected || self.get()?.revision != expected {
            return Err(StorageError::StaleRevision);
        }
        catalog.revision = expected
            .checked_next()
            .ok_or(StorageError::RevisionOverflow)?;
        let json = serde_json::to_string(&catalog).map_err(|_| StorageError::InvalidIdentity)?;
        let next =
            i64::try_from(catalog.revision.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let expected = i64::try_from(expected.get()).map_err(|_| StorageError::RevisionOverflow)?;
        let changed = self.0.connection().execute(
            "INSERT INTO settings(key,value_json,revision,updated_at_ms) VALUES('model_routing.catalog.v1',?1,?2,?3)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms WHERE settings.revision=?4",
            params![json, next, unix_time_millis()?, expected],
        )?;
        if changed != 1 {
            return Err(StorageError::StaleRevision);
        }
        Ok(catalog)
    }
}
