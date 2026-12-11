# Progressive GIF in chat bubbles

Date: 2026-12-11. Status: implemented.

A GIF received as a file loops in its bubble while it downloads, instead of showing only the
download ring.

- A GIF is stored frame after frame, so no tail request is needed. `src/gif_stream.rs` walks block
  and sub-block lengths of the growing `.part` (plaintext, from `Downloads::progressive`) and
  reports how many whole frames have arrived. It decodes nothing.
- `src/gif_progressive_ui.rs` copies the whole frames plus a trailer byte into an anonymous
  in-memory file and decodes up to 40 frames at 480 px with the same sandboxed glycin decoder used
  for verified pictures. Unauthenticated bytes never reach a decoder in this process. The loop is
  rebuilt when the frame count grows by half, or after 1.5 s if there are new frames.
- The download ring moves to the corner while the preview shows. When the download is
  authenticated, the verified animation replaces the preview. A failed or cancelled download
  clears it.
- Limits: canvas at most 8192 px a side and 16 Mpx, 4096 frames, 32 MiB read for the preview.
  A malformed block stops the preview; the download goes on.

## Automatic video playback

A video that downloads by itself (not manual, within the automatic limits) starts playing in its
bubble without sound as soon as it can, using progressive video playback (including the tail
request). It never takes over a video that already plays. The bubble's mute button turns the sound
on; a tap-started video keeps its sound and has the same button. The verified player inherits the
mute state at the handover.
