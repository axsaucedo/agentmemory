//! agentmemory — an embedded end-to-end agent memory engine for DuckDB.
//!
//! `LOAD agentmemory` turns a database into a memory store: the `mem` schema
//! is created idempotently through the entrypoint connection. All writes —
//! including lifecycle operations such as erasure, purging and access
//! touching — are plain DML on the `mem.*` tables, fully transactional with
//! the host's own transactions.
//!
//! Lifecycle operations are deliberately NOT native functions: the DuckDB
//! C API offers no sound way for an extension to execute SQL after LOAD.
//! Retaining the load-time connection pins the database instance (and its
//! file lock) past the host's close, hanging any in-process reopen; the raw
//! `duckdb_database` handle passed to the entrypoint is owned by a stack-local
//! wrapper that dangles once LOAD returns. Plain DML avoids both failure
//! modes and keeps every mutation inside the host's transaction.

mod schema;

use std::error::Error;

use duckdb::{duckdb_entrypoint_c_api, Connection, Result};

#[duckdb_entrypoint_c_api()]
pub unsafe fn extension_entrypoint(con: Connection) -> Result<(), Box<dyn Error>> {
    schema::ensure_schema(&con)?;
    Ok(())
}
