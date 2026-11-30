//! droidstate: declarative configuration for Android devices over ADB.
//!
//! Describe a phone in a `droidstate.toml` file — packages to remove or
//! disable, apps to install, settings, permissions, app-ops, default apps,
//! feature flags, Quick Settings —
//! then `plan`, `apply`, detect `drift`, and `undo`.

pub mod adb;
pub mod android;
pub mod apk;
pub mod apply;
pub mod capture;
pub mod compare;
pub mod config;
pub mod fetch;
pub mod plan;
pub mod profiles;
pub mod render;
pub mod snapshot;

#[cfg(test)]
mod fake;
