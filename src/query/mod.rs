//! Checking SQL proposed by the model before it can run.

pub mod validate;

pub use validate::{ValidatedQuery, ValidationError};
