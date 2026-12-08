//! Bounded external-data collection and canonical observation conversion.
mod decimal;
mod extraction;
pub mod http;

pub use decimal::{parse_decimal, validate_decimal};
pub(crate) use extraction::extract_collection_bytes;
pub use extraction::{extract, extract_bytes, json_equal, rational_string, timestamp};
