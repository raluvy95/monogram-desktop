//! Monogram build of claxon 0.4.3: pristine upstream sources in `upstream/`
//! with `patches/*.patch` applied by `build.rs` into `OUT_DIR` at compile time.
//! See MONOGRAM-NOTICE.md.
#![warn(missing_docs)]
#![forbid(unsafe_code)]

include!(concat!(env!("OUT_DIR"), "/claxon/src/lib.rs"));
