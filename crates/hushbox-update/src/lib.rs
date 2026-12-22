//! Self-updater of Hushbox: finds a newer GitHub release, downloads and
//! verifies both binaries, swaps them as one pair and rolls back when the new
//! daemon does not come up. It has no GUI dependency and reads no environment
//! variables: endpoints, key and directories are passed in by the daemon.

pub mod check;
pub mod fetch;
pub mod install;
pub mod sig;
pub mod state;
pub mod sums;
pub mod version;

/// The one repository updates come from.
pub const REPOSITORY: &str = "minchopa/hushbox";
