# Monogram's unsafe-free claxon

Source: crates.io `claxon` **0.4.3**, upstream `https://github.com/ruuda/claxon`.
Published crate SHA-256:
`4bfbf56724aa9eca8afa4fcfadeb479e722935bb2a0900c2d37e0cc477af0688`.
Original copyright notices and Apache-2.0 terms remain in effect; see `license`.

The audio preview helper decodes untrusted FLAC with this crate, so every `unsafe`
block was replaced with safe code and `src/lib.rs` carries `#![forbid(unsafe_code)]`:

- `src/metadata.rs`: three `Vec::set_len` calls on uninitialized memory (Vorbis vendor
  string, Vorbis comments, application block) are zero-filled `vec![0u8; n]` instead.
- `src/input.rs`: `get_unchecked` in `read_u8` is ordinary indexing.
- `src/frame.rs`: `get_unchecked` in the stereo sample iterator is ordinary indexing.

Nothing else differs from the published crate (tests, benches and sample files are
not copied).
