//! Domain, ports and application rules. No I/O: nothing here may depend on a platform SDK, an
//! HTTP client or a database driver.
pub mod admin;
pub mod app;
pub mod domain;
pub mod ports;
pub mod pydecimal;
pub mod pyjson;
pub mod pynumber;
pub mod pyregex;
pub mod pytext;
#[cfg(feature = "testing")]
pub mod testing;
