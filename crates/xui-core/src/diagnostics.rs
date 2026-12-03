//! Observability for broken internal invariants.
//!
//! [`report`] logs an internal invariant violation by default and panics when
//! the `strict-invariants` feature is enabled (used in the test suite so that
//! host/layout/style/render desynchronization fails loudly instead of degrading
//! silently).

use std::fmt;

#[cold]
#[inline(never)]
pub(crate) fn report(file: &'static str, line: u32, context: fmt::Arguments<'_>) {
    #[cfg(feature = "strict-invariants")]
    panic!("xui invariant violated at {file}:{line}: {context}");

    #[cfg(not(feature = "strict-invariants"))]
    log::error!("xui invariant violated at {file}:{line}: {context}");
}
