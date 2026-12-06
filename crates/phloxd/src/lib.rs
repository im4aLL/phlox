//! Library surface for `phloxd`, exposed for integration testing and reuse.

pub mod server;

pub use server::{DaemonError, DaemonServer};
