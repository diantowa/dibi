//! Drivers: what is specific to one kind of database, kept apart from the rest of the app.
//!
//! A driver says how its server wants to be connected to (defaults), what its object tree looks like (the
//! *explorer*: CrateDB has schemas such as `doc`, `foo` and `bar` with tables, views and functions; PostgreSQL
//! adds databases above that; a file database would have no containers at all), how each level is listed, and
//! how an object is shown. The UI builds its sidebar from this description, so a new database appears in the
//! picker, the sidebar and the context menus without the UI knowing its name.
//!
//! Drivers are compiled in, one Cargo feature each. The next step, for drivers that are not compiled in, is
//! the same trait over a subprocess and JSON-RPC (docs/competitors.md). Today a driver still needs a
//! PostgreSQL-protocol [`Connection`] to work on; a database with another protocol needs `Connection` to
//! become a trait first (docs/drivers.md).

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;

use crate::{Connection, Dialect};

/// What a driver's methods return: a boxed future, so drivers can be used as `&dyn Driver`.
pub type Fut<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// The small picture next to an object in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Table,
    View,
    Function,
    Other,
}

/// What double-clicking an object does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    /// Browse its rows in the grid.
    Rows,
    /// Show the statement that defines it.
    Definition,
}

/// One folder under a container: "Tables", "Views", "Functions", ...
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectKind {
    /// Stable name used in requests and the config (`tables`, `views`, `functions`).
    pub id: &'static str,
    /// The folder's label.
    pub label: &'static str,
    pub icon: Icon,
    pub open: Open,
    /// Rows of these objects can be edited (a view cannot).
    pub writable: bool,
    /// The driver can print a definition for these objects (offered as "Show definition").
    pub has_definition: bool,
}

/// The shape of a driver's object tree.
#[derive(Clone, Copy, Debug)]
pub struct Explorer {
    /// What the first level is called: "Schemas", "Databases", ... Empty if there is no first level.
    pub container: &'static str,
    pub kinds: &'static [ObjectKind],
}

/// What a new connection of this kind starts with.
#[derive(Clone, Copy, Debug)]
pub struct Defaults {
    pub port: u16,
    pub user: &'static str,
    /// The database name (or, for CrateDB, the default schema).
    pub database: &'static str,
}

/// One entry in the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub container: String,
    /// The `id` of its [`ObjectKind`].
    pub kind: &'static str,
    pub name: String,
    /// What tells it apart from another of the same name: a function's argument list.
    pub detail: String,
    /// Extra text for the list and the tooltip: a function's result type and language.
    pub info: String,
}

pub trait Driver: Send + Sync {
    /// Stable id: `postgres`, `cratedb`.
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    /// One line for the picker.
    fn note(&self) -> &'static str;
    /// Two letters and an RGB colour for the badge.
    fn badge(&self) -> (&'static str, [u8; 3]);
    fn dialect(&self) -> Dialect;
    /// URL schemes that mean this driver in an imported connection URL (`postgresql`, `crate`).
    fn url_schemes(&self) -> &'static [&'static str];
    /// What the Database field of the connection form holds for this driver.
    fn database_hint(&self) -> &'static str;
    fn defaults(&self) -> Defaults;
    fn explorer(&self) -> Explorer;
    /// The container opened by default in the sidebar (`public`, `doc`).
    fn default_container(&self) -> &'static str;

    /// The first level of the tree (schemas), system ones left out.
    fn containers<'a>(&'a self, c: &'a Connection) -> Fut<'a, Vec<String>>;
    /// The objects of one kind in one container.
    fn objects<'a>(
        &'a self,
        c: &'a Connection,
        container: &'a str,
        kind: &'a str,
    ) -> Fut<'a, Vec<Object>>;
    /// The statement that defines an object, for reading.
    fn definition<'a>(&'a self, c: &'a Connection, object: &'a Object) -> Fut<'a, String>;
    /// Databases that can be switched to on the same server. Empty when there is only one.
    fn databases<'a>(&'a self, _c: &'a Connection) -> Fut<'a, Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// The kind with this id, if the driver has it.
    fn kind(&self, id: &str) -> Option<ObjectKind> {
        self.explorer().kinds.iter().copied().find(|k| k.id == id)
    }
}

/// Every driver that is compiled in, in the order the picker shows them.
#[allow(clippy::vec_init_then_push)] // each push is behind its own feature
pub fn drivers() -> Vec<&'static dyn Driver> {
    let mut list: Vec<&'static dyn Driver> = Vec::new();
    #[cfg(feature = "postgres")]
    list.push(&crate::drivers::postgres::PostgresDriver);
    #[cfg(feature = "cratedb")]
    list.push(&crate::drivers::cratedb::CrateDbDriver);
    list
}

/// The driver for a dialect.
pub fn for_dialect(dialect: Dialect) -> Option<&'static dyn Driver> {
    drivers().into_iter().find(|d| d.dialect() == dialect)
}

pub fn by_id(id: &str) -> Option<&'static dyn Driver> {
    drivers().into_iter().find(|d| d.id() == id)
}

impl Connection {
    /// The driver that handles this connection's server.
    pub fn driver(&self) -> &'static dyn Driver {
        for_dialect(self.dialect())
            .expect("a connection exists only for a driver that is compiled in")
    }

    pub async fn containers(&self) -> Result<Vec<String>> {
        self.driver().containers(self).await
    }

    pub async fn objects(&self, container: &str, kind: &str) -> Result<Vec<Object>> {
        self.driver().objects(self, container, kind).await
    }

    pub async fn definition(&self, object: &Object) -> Result<String> {
        self.driver().definition(self, object).await
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        self.driver().databases(self).await
    }
}
