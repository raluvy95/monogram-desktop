# Monogram's unsafe-free claxon

Source: crates.io `claxon` **0.4.3**, upstream `https://github.com/ruuda/claxon`.
Published crate SHA-256:
`4bfbf56724aa9eca8afa4fcfadeb479e722935bb2a0900c2d37e0cc477af0688`.
Original copyright notices and Apache-2.0 terms remain in effect; see `license`.

`upstream/src` is the **unmodified** published source. `build.rs` copies it into
`OUT_DIR`, applies `patches/*.patch` (in name order, with `patch -p1`, so the `patch`
program must be installed) and `src/lib.rs` includes the result. `src/lib.rs` carries
`#![forbid(unsafe_code)]`, so any `unsafe` that reappears fails the build.

`patches/0001-monogram-claxon.patch` does two things:

- Removes every `unsafe` block: three `Vec::set_len` calls on uninitialized memory in
  `metadata.rs` become zero-filled `vec![0u8; n]`, and the `get_unchecked` reads in
  `input.rs` and `frame.rs` become ordinary indexing.
- Modernizes Rust 2015 leftovers: `try!` becomes `?`, `use std::i32` and
  `std::ascii::AsciiExt` are dropped, and `Error::description`/`cause` become
  `source` with `dyn`.

To bump claxon, replace `upstream/src` with the new release and re-diff the patch.
