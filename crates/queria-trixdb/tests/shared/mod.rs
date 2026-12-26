//! What every adapter whose calls block must do. The test program that includes this says
//! which one it is: it has the adapter's crate as `adapter`, the tables of `MIGRATIONS`, and
//! `concurrent` for a database that can be read while it is written.

mod fixtures;
mod reads;
mod writes;

pub use fixtures::*;

pub use crate::MIGRATIONS;
use crate::adapter::prelude::*;
