pub(crate) mod access;
pub(crate) mod auth_cache;
pub(crate) mod auth_user;
mod crash_activity;
pub(crate) mod error;
pub(crate) mod identity_http;
pub(crate) mod jwt;
pub(crate) mod oidc;
pub(crate) mod pocket_id;
pub(crate) mod provisioner;
pub(crate) mod retry_queue;
pub(crate) mod routes;
pub mod settings;
pub(crate) mod state;
pub(crate) mod templates;

pub(crate) use state::AppState;

pub mod app;

#[cfg(any(test, feature = "rest-fuzz"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
mod tests;

#[cfg(feature = "rest-fuzz")]
#[doc(hidden)]
pub use tests::{fuzz_public_reads, fuzz_rest_authorization, fuzz_workflow};
