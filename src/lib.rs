//! agent_memory — an embedded end-to-end agent memory engine for DuckDB.
//!
//! `LOAD agent_memory` turns a database into a memory store: the `mem` schema
//! is created idempotently and the memory macros (`memory_recall`,
//! `memory_context`, `memory_stats`, `memory_expired`) are registered.
//! All writes — including lifecycle operations such as erasure, purging and
//! access touching — are plain DML on the `mem.*` tables, fully transactional
//! with the host's own transactions (see `examples/lifecycle.sql`).
//!
//! Lifecycle operations are deliberately NOT native functions: the DuckDB
//! C API offers no sound way for an extension to execute SQL after LOAD.
//! Retaining the load-time connection pins the database instance (and its
//! file lock) past the host's close, hanging any in-process reopen; the raw
//! `duckdb_database` handle passed to the entrypoint is owned by a stack-local
//! wrapper that dangles once LOAD returns. Plain DML avoids both failure
//! modes and keeps every mutation inside the host's transaction.

mod embed;
mod extract;
mod macros;
mod schema;

use std::error::Error;

use duckdb::{duckdb_entrypoint_c_api, Connection, Result};

#[duckdb_entrypoint_c_api()]
pub unsafe fn extension_entrypoint(con: Connection) -> Result<(), Box<dyn Error>> {
    embed::register_scalar(&con)?;
    extract::register_scalar(&con)?;
    let writable = schema::ensure_schema(&con)?;
    if writable {
        macros::register_macros(&con)?;
    }
    Ok(())
}
