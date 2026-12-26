//! Documents people attach or link to. Their bytes are hostile input: see [`isolation`].
mod csv_rows;
pub mod external;
pub mod http;
pub mod isolation;
pub mod parsers;
mod pdf;
pub mod worker;
