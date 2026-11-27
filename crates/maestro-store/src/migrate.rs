use std::fmt;

use maestro_core::{ErrorCode, MaestroError, Profile, Result};
use rusqlite::{params, Connection, OptionalExtension};

const SCHEMA_V1: &str = include_str!("schema_v1.sql");
const SCHEMA_V2: &str = include_str!("schema_v2.sql");
const SCHEMA_V3: &str = include_str!("schema_v3.sql");
const SCHEMA_VERSION_V1: &str = "1";
const SCHEMA_VERSION_V2: &str = "2";
const SCHEMA_VERSION_V3: &str = "3";

pub(crate) fn store_err(err: impl fmt::Display) -> MaestroError {
    MaestroError::new(ErrorCode::StoreError, err.to_string())
}

pub(crate) fn configure_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(store_err)
}

pub(crate) fn init_or_verify(conn: &mut Connection, profile: Profile) -> Result<()> {
    let tx = conn.transaction().map_err(store_err)?;

    let meta_exists: bool = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta' LIMIT 1",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(store_err)?
        .is_some();

    if !meta_exists {
        tx.execute_batch(SCHEMA_V1).map_err(store_err)?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1), ('profile', ?2)",
            params![SCHEMA_VERSION_V1, profile.as_str()],
        )
        .map_err(store_err)?;
        tx.execute_batch(SCHEMA_V2).map_err(store_err)?;
        tx.execute_batch(SCHEMA_V3).map_err(store_err)?;
    } else {
        let stored_profile: Option<String> = tx
            .query_row("SELECT value FROM meta WHERE key = 'profile'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(store_err)?;

        let stored_profile = stored_profile.ok_or_else(|| {
            MaestroError::new(
                ErrorCode::StoreError,
                "missing 'profile' entry in meta table",
            )
        })?;

        if stored_profile != profile.as_str() {
            return Err(MaestroError::new(
                ErrorCode::ProfileMismatch,
                format!(
                    "database belongs to profile '{stored_profile}', cannot open with '{profile}'"
                ),
            ));
        }

        let stored_version: Option<String> = tx
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(store_err)?;

        match stored_version.as_deref() {
            Some(SCHEMA_VERSION_V1) => {
                tx.execute_batch(SCHEMA_V2).map_err(store_err)?;
                tx.execute_batch(SCHEMA_V3).map_err(store_err)?;
            }
            Some(SCHEMA_VERSION_V2) => {
                tx.execute_batch(SCHEMA_V3).map_err(store_err)?;
            }
            Some(SCHEMA_VERSION_V3) => {}
            Some(other) => {
                return Err(MaestroError::new(
                    ErrorCode::StoreError,
                    format!("unsupported schema_version '{other}'"),
                ));
            }
            None => {
                return Err(MaestroError::new(
                    ErrorCode::StoreError,
                    "missing 'schema_version' entry in meta table",
                ));
            }
        }
    }

    tx.commit().map_err(store_err)
}

pub(crate) fn read_schema_version(conn: &Connection) -> Result<u32> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_err)?;

    let raw = raw.ok_or_else(|| {
        MaestroError::new(
            ErrorCode::StoreError,
            "missing 'schema_version' entry in meta table",
        )
    })?;

    raw.parse::<u32>()
        .map_err(|e| store_err(format!("invalid schema_version '{raw}': {e}")))
}
