//! Config schema migrations.
//!
//! Migrations operate on the raw TOML document **before** it is deserialized into
//! [`super::AppConfig`], so they can rename / move / reshape keys freely.
//!
//! To introduce schema version `N + 1`:
//! 1. bump [`super::CONFIG_VERSION`] to `N + 1`,
//! 2. append `(N, migrate_vN_to_vN1)` to [`MIGRATIONS`],
//! 3. add a test with a realistic version-`N` file.

use toml::Table;

use super::CONFIG_VERSION;
use crate::error::{CoreError, Result};

/// A single migration step: transforms a document at version `from` into one at
/// version `from + 1`. The `version` key is updated by the driver.
pub type MigrationFn = fn(&mut Table) -> Result<()>;

/// Registered migration steps, keyed by the version they migrate **from**.
///
/// Version 1 is the first released schema, so the list is currently empty.
pub const MIGRATIONS: &[(u32, MigrationFn)] = &[];

/// What [`migrate_document`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationReport {
    /// Version found in the document (missing → [`CONFIG_VERSION`]).
    pub from: u32,
    /// Version after migration.
    pub to: u32,
}

impl MigrationReport {
    /// Whether any migration step ran (the file should be rewritten).
    pub fn migrated(&self) -> bool {
        self.from != self.to
    }
}

/// Read the `version` key. A missing key means "current" (partial files written
/// by hand), `0` / negative values are treated as version 1.
pub fn document_version(doc: &Table) -> Result<u32> {
    match doc.get("version") {
        None => Ok(CONFIG_VERSION),
        Some(toml::Value::Integer(v)) => Ok(u32::try_from(*v)
            .unwrap_or(if *v < 0 { 1 } else { u32::MAX })
            .max(1)),
        Some(other) => Err(CoreError::parse(
            "config version",
            format!("expected an integer, found {}", other.type_str()),
        )),
    }
}

/// Upgrade `doc` in place to [`CONFIG_VERSION`] using [`MIGRATIONS`].
///
/// Documents from a *newer* schema are left untouched (forward compatibility:
/// unknown keys are ignored by serde and [`super::AppConfig::validate`] warns).
pub fn migrate_document(doc: &mut Table) -> Result<MigrationReport> {
    migrate_with(doc, MIGRATIONS, CONFIG_VERSION)
}

/// Migration driver, parameterized for tests.
pub(crate) fn migrate_with(
    doc: &mut Table,
    steps: &[(u32, MigrationFn)],
    target: u32,
) -> Result<MigrationReport> {
    let from = document_version(doc)?;
    let mut current = from;
    while current < target {
        let step = steps
            .iter()
            .find(|(v, _)| *v == current)
            .map(|(_, f)| *f)
            .ok_or_else(|| {
                CoreError::parse(
                    "config",
                    format!("no migration registered from schema version {current}"),
                )
            })?;
        step(doc)?;
        current += 1;
        tracing::info!(from = current - 1, to = current, "migrated config schema");
    }
    if current != from {
        doc.insert("version".into(), toml::Value::Integer(i64::from(current)));
    }
    Ok(MigrationReport { from, to: current })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v1_to_v2(doc: &mut Table) -> Result<()> {
        // Example: `vm.ram` was renamed to `vm.ramGb`.
        if let Some(toml::Value::Table(vm)) = doc.get_mut("vm") {
            if let Some(ram) = vm.remove("ram") {
                vm.insert("ramGb".into(), ram);
            }
        }
        Ok(())
    }

    fn v2_to_v3(doc: &mut Table) -> Result<()> {
        doc.insert("touchedByV3".into(), toml::Value::Boolean(true));
        Ok(())
    }

    #[test]
    fn runs_steps_in_order() {
        let mut doc: Table = toml::from_str("version = 1\n[vm]\nram = 16\n").unwrap();
        let steps: &[(u32, MigrationFn)] = &[(2, v2_to_v3), (1, v1_to_v2)];
        let r = migrate_with(&mut doc, steps, 3).unwrap();
        assert_eq!(r, MigrationReport { from: 1, to: 3 });
        assert!(r.migrated());
        assert_eq!(doc["version"].as_integer(), Some(3));
        assert_eq!(doc["vm"]["ramGb"].as_integer(), Some(16));
        assert_eq!(doc["touchedByV3"].as_bool(), Some(true));
    }

    #[test]
    fn missing_step_is_an_error() {
        let mut doc: Table = toml::from_str("version = 1").unwrap();
        assert!(migrate_with(&mut doc, &[], 2).is_err());
    }

    #[test]
    fn current_and_newer_are_untouched() {
        let mut doc: Table = toml::from_str("version = 9").unwrap();
        let r = migrate_document(&mut doc).unwrap();
        assert!(!r.migrated());
        assert_eq!(doc["version"].as_integer(), Some(9));

        let mut doc = Table::new();
        assert_eq!(migrate_document(&mut doc).unwrap().from, CONFIG_VERSION);
        assert!(!doc.contains_key("version"));
    }

    #[test]
    fn version_parsing() {
        let t: Table = toml::from_str("version = 0").unwrap();
        assert_eq!(document_version(&t).unwrap(), 1);
        let t: Table = toml::from_str("version = -5").unwrap();
        assert_eq!(document_version(&t).unwrap(), 1);
        let t: Table = toml::from_str("version = \"1\"").unwrap();
        assert!(document_version(&t).is_err());
    }
}
