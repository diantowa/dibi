//! Shared by the live-server tests: where the servers are and how to skip them when they are not there.
#![allow(dead_code)]

use dibi_db::{Connection, Dialect, Profile};

pub fn postgres_profile() -> Profile {
    Profile {
        name: "local-postgres".into(),
        dialect: Dialect::Postgres,
        host: "localhost".into(),
        port: 5434,
        user: "postgres".into(),
        password: Some("dibi".into()),
        database: "dibi".into(),
        ..Default::default()
    }
}

pub fn crate_profile() -> Profile {
    Profile {
        name: "local-cratedb".into(),
        dialect: Dialect::CrateDb,
        host: "localhost".into(),
        port: 5433,
        user: "crate".into(),
        password: None,
        database: "crate".into(),
        ..Default::default()
    }
}

pub async fn connect_or_skip(profile: &Profile) -> Option<Connection> {
    match Connection::connect(profile).await {
        Ok(conn) => Some(conn),
        Err(error) => {
            assert!(
                std::env::var_os("DIBI_REQUIRE_DB").is_none(),
                "{} is required but unreachable: {error:#}",
                profile.name
            );
            eprintln!("skipping {}: {error:#}", profile.name);
            None
        }
    }
}
