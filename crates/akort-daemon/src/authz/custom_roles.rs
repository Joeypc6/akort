//! Authorization base class for configured custom roles (`custom_role_bases`, harness hook H2).
// stub until Track E (E5)

use rusqlite::Connection;

use super::CanonicalRole;

/// Base class for a non-canonical `role_key`; today a configured custom role is `Researcher`.
pub fn base_class(sql: &Connection, role_key: &str) -> Option<CanonicalRole> {
    let key = format!("{}{role_key}", crate::harness::ROLE_CONFIG_META_PREFIX);
    matches!(crate::storage::read_meta(sql, &key), Ok(Some(_))).then_some(CanonicalRole::Researcher)
}
