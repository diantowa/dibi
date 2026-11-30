//! Everything DiBi decides, without a window.
//!
//! The rule for this crate: **no `egui`, no `eframe`, no threads, no clock-driven state**. A function here takes
//! data and returns data, so it can be tested in microseconds and reused by a CLI or another front end.
//! `apps/dibi-app` draws and forwards clicks; it must not contain a rule that could live here.
//!
//! - [`config`]: saved connections, groups and the file format
//! - [`export`]: CSV, TSV, JSON and INSERT output behind one trait
//! - [`dbeaver`]: reading a DBeaver `data-sources.json` ([`json`] is the small reader it uses)
//! - [`vault`]: saved passwords ([`vault::PasswordStore`] is the seam; the encrypted file is one implementation)

pub mod config;
pub mod dbeaver;
pub mod export;
pub mod guard;
pub mod json;
pub mod vault;
