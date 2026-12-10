# Progressive playback of received videos

Date: 2026-12-10. Status: approved design, not implemented.

A received video attachment can be played in the media viewer before its download has
finished. The video is decoded in a sandboxed helper process; the main process only ever
hands raw frames and raw samples to GStreamer. Once the download has been authenticated,
the viewer switches to the existing verified player at the same position.

Out of scope: automatic (muted, looping) inline previews of unverified files, HTTP Range requests anywhere except the one tail request described below,
seeking into bytes that have not been downloaded, and any change on the wire. Sending is
unchanged; `media_author_send.rs` already writes faststart MP4.

The media-send-modes spec (`2026-12-10-media-send-modes-design.md`) listed progressive
playback as out of scope. This spec supersedes that line.

## Background

- `src/downloads.rs` downloads an attachment into a `.part` file, decrypting AES-256-GCM
  (`aesgcm://` links, 12- or 16-byte IV) as the bytes arrive. The GCM tag is checked at the
  end, then the SFS hash (`verify`), then the file is renamed into the cache.
- `src/video_ui.rs` plays only a `VerifiedFile` (an open descriptor of the verified file)
  through Clapper in this process, plus `Playback::streaming` for HTTPS links on trusted
  video platforms.
- `src/audio_player.rs` plays raw PCM from the sandboxed audio helper through
  `appsrc ! audioconvert ! audioresample ! sink`, with no demuxer or decoder in this
  process. Seeking restarts the helper.
- Mobile (`../monogram`) also downloads XMPP attachments completely before playing them.

Most videos recorded by phones and sent by other XMPP clients have the `moov` box after
`mdat`. Such a file cannot start playing from its first bytes. Prosody's
`mod_http_file_share` supports open-ended Range requests (`bytes=N-`) since 2021. ejabberd's
HTTP upload did not support Range as of 2020. Support differs per upload host and can be
lost at any time, so it is checked on every request and never stored.

## When it applies

Only after the user presses play on a video whose download is running or not yet started
(a `Deferred` automatic download is started as a manual one):

- in the media viewer, with the full controls and seek bar;
- in a chat bubble, normal or round. While the video downloads (an automatic download under
  the size limit, or one the user started), tapping the bubble starts it; before a download
  has started, a Play while downloading button next to the download button does. It plays in the bubble with sound, with tap to pause, a spinner, a progress
  line (a ring for round videos); there is no seek bar in a bubble.

One progressive video plays at a time across the app (`Ui::progressive`). Starting another
stops the first. A viewer open on a different item pauses an inline video, and closing the
viewer does not resume it. Opening the viewer on the video that plays inline moves the same
player into the viewer, keeping the helper and the position; closing the viewer moves it
back to its bubble if the bubble still exists. Cancelling the download stops playback, and
scrolling a bubble out of view pauses it.

In a bubble, the verified player takes over at the same position with sound until the end,
then returns to the usual muted looping preview.

A file that is already cached and verified plays as it does today.

## Data flow

### Available bytes

`Status::Running` gains a shared set of available plaintext byte ranges. Without a tail
request it is `[0, committed)`; with one it is `[0, committed) ∪ [tail, end)`.

### Tail request for moov-at-end MP4 and MOV

The first chunk of the download is parsed for top-level boxes, walking at most the first
64 KiB. `ftyp`, `wide`, `free`, `skip` and `uuid` are stepped over; a 64-bit `largesize`
(size 1) is supported. When the first `mdat` is found before any `moov`, the tail starts at
the end of that `mdat`.

No tail request is made when:
- the total size is unknown (no SFS size and no `Content-Length`),
- `mdat` has size 0 (it runs to the end of the file),
- the tail offset is past the end of the file, inside the parsed head, or overflows,
- the tail is larger than 8 MiB,
- the sequential download has already passed the tail offset,
- the file is fragmented MP4 (`moov` first, then `moof`/`mdat`), which plays like faststart.

If play is pressed before the first chunk has arrived, the decision waits for it.

The tail request is a second GET with `Range: bytes=<tail>-` (ciphertext offsets; the
plaintext and ciphertext offsets are equal for GCM) and `Accept-Encoding: identity`. Every
redirect goes through `Link::parse`, as for the main GET. The response is accepted only if:
- the status is `206`,
- `Content-Encoding` is absent or `identity`,
- `Content-Range` is `bytes <tail>-<last>/<total>` with `total` equal to the expected
  ciphertext length (size + 16 for aesgcm) and `last = total - 1`; a `*` total is refused,
- it arrives within the existing 3 s response timeout.

Anything else drops the request as soon as the status line and headers are read, so a
server that ignores Range never sends the whole file twice. The viewer then says "Plays
when the download finishes" and the main download carries on untouched. Single-use or
expiring URLs (`404`, `410` on the second GET) fall back the same way.

The tail ciphertext is kept in memory. For aesgcm its last 16 bytes are the GCM tag and
are kept apart. The rest is decrypted with the keystream at offset `<tail>` and written to
the `.part` at that offset (the file is sparse until the head reaches it). The keystream at
offset N is obtained by running a GCM decryptor with the same key and IV over N zero bytes
and discarding the output: correct for both IV lengths, with no GHASH or counter
arithmetic of our own. It runs on a worker thread, can be cancelled, and is skipped when
N is 0. Buffers holding plaintext or keystream are zeroized.

### Stitching

With a tail in hand, the sequential download stops reading the main GET at `<tail>` and
drops the connection. It then feeds the stored tail ciphertext into its own GCM decryptor,
writes that plaintext over the same range, checks the tag and runs `verify`. The tail
ciphertext is therefore authenticated by the same tag (or, for plain files, the same SFS
hash) as the rest of the file. A tail that differs from what the sender uploaded fails here.

If the download finishes before the tail response arrives, the tail request is cancelled.

### Helper: `monogram-video-preview`

A new binary in `src/bin/`, built like `monogram-audio-preview`, with the same
`helper_hardening` seccomp filter and a `selftest` command.

It runs under bubblewrap through `confined::sandbox_command`, with no network and with the
`.part` file bind-mounted read-only at `/in/source` (`--ro-bind`, a live view of the growing
file, not `--ro-bind-data`, which copies it once). It receives no URL, key or IV. It is
started on the long-lived spawner thread, not inside a `spawn_blocking` job (see
`docs/SANDBOXED_HELPERS.md`).

`play <container> <start_ms>` runs an explicit pipeline with no `decodebin`:
- demuxer: `qtdemux` or `matroskademux`;
- the first video track and the first audio track; subtitle and data tracks are ignored;
- video codecs: H.264, HEVC, VP8, VP9, AV1; audio codecs: AAC, Opus, Vorbis;
- only the plugins for that container and those codecs are mounted.

Inside the helper the video is rotated by its orientation tag (width and height swap for
90° and 270°), scaled to fit 1920×1080, rounded to even dimensions and converted to 8-bit
I420. HDR and 10-bit sources go through plain `videoconvert`, so their colours are only
approximate until the handover. Timestamps are shifted so playback starts at 0 (edit lists,
negative or offset start times). Audio is converted to the existing PCM format: S16LE,
48 kHz, stereo.

Sources larger than 4096×4096, and codecs not listed, are refused with the exit codes the
audio helper uses (6 for a limit, 7 for an unsupported stream, 8 for a missing plugin).

**Control on stdin**, one line each:
- `have <start> <end>`: a plaintext byte range is now available;
- `done`: the file is complete;
- `abort`: stop now.

The source element reads `/in/source` and, when a read falls in a missing range, blocks
until a `have` covers it.

**Records on stdout**, framed as `[kind: u8][pts_ns: u64][len: u32][payload]`, little-endian:

| Kind | Payload |
|---|---|
| `H` | sent once first: width, height, has_audio, duration_ms (0 when unknown) |
| `V` | one I420 frame; `len` must be exactly `width * height * 3 / 2` |
| `A` | PCM; `len` a multiple of 4 and at most 100 ms of samples |
| `P` | playable up to this many milliseconds, from the sample table and the `have` ranges |
| `W` | waiting for this byte offset |

### Main process player

A record parser checks every record against the header and the limits above and kills the
helper on the first record that does not fit. Records feed a single pipeline:

```
appsrc (video/x-raw, I420, fixed caps) ! videoconvert ! gtk4paintablesink
appsrc (audio/x-raw, S16LE, 48 kHz, 2 ch) ! audioconvert ! audioresample ! autoaudiosink
```

The two branches share the pipeline clock, with audio as master; a file without audio has
only the video branch and runs on the system clock. Each `appsrc` has `max-bytes` 64 MiB.
When it is full the main process stops reading the helper's stdout, and the helper blocks
on its write.

**Buffering.** Playback pauses and the viewer shows its spinner when less than 0.5 s is
queued, or when a `W` record arrives. It resumes once 2 s is queued, or the queue reaches
the 64 MiB cap, or `done` has been sent.

**Seeking.** Seeks are clamped to the last `P` value; a seek beyond it lands on it and
shows the spinner. A seek restarts the helper at `start_ms`. Restarts are debounced (the
last seek within 150 ms wins) and limited to 5 in 10 s. When the duration is unknown the
seek bar stays hidden until the handover.

**Handover.** When the download reaches `Ready`, a `Playback::new(VerifiedFile)` is created,
seeked accurately (not to a key frame) to the current position, and given the same volume,
mute and paused state. When its first frame arrives the viewer swaps paintables and the
helper is killed.

**No verification label.** Nothing on screen says the file is unverified; the verified player
takes over at the same position when the download is checked. The spinner is exposed to screen readers. Play, pause and the seek keys
behave the same before and after the handover.

## Failures

Every failure falls back to today's behaviour: the download keeps running and the viewer
shows its progress, with "Plays when the download finishes" where it applies.

| Failure | Result |
|---|---|
| Tail response not accepted, or stalled past 3 s | Drop it; the main download continues |
| Tail larger than 8 MiB | No tail request |
| Helper exits with an error, or sends a record that does not fit | Kill it; the exit code is logged, never a URL or token |
| Helper waiting (`W`) for over 30 s | Kill it |
| Helper output more than 3 s behind the clock for 10 s while data is available | Kill it; "Too heavy to play while downloading" |
| Main GET fails mid-body | Stop playback; the existing download error is shown |
| Download retried | Kill the old helper first; the retry writes a new `.part` |
| Download cancelled or account switched | Send `abort`, kill the helper, close the stream |
| Account removed | Kill the helper before `CACHE_IO` removes the cache directory |
| GCM tag or SFS hash fails at the end | Stop playback, remove the `.part`, show "File authentication failed" |
| Disk full while writing the tail | The download fails with the existing error |
| Viewer closed, or swiped to another item | Kill the helper; the download continues as a normal download |

A `.part` renamed into the cache while bind-mounted is the same inode, and the helper is
killed at the handover in any case. Two messages that share one attachment share one
download task (tasks are keyed by `file.key()`); only one viewer streams at a time.
Suspend pauses the pipeline; if the network is gone afterwards, the main download's error
path applies.

## Security

- No bytes that have not been authenticated reach a demuxer or decoder in this process.
  Only raw I420 frames and S16LE samples with fixed caps do.
- The helper has no network, reads one read-only file, and gets no URL, key or IV.
- The tail request is made only after the user presses play, so nothing is fetched
  in the background, and nothing about upload hosts is stored.
- The `.part` stays 0600 in a 0700 directory and is removed on any failure, as today.
- The user can see tampered frames before the tag is checked; this is unavoidable for
  progressive playback.

## Tests

GTK tests run through `tools/headless-gtk-test.sh`, with `CARGO_BUILD_JOBS=2` and one
target at a time.

- `downloads.rs`, against its local TLS test server:
  - a faststart file reports its available ranges in order;
  - a moov-at-end file sends exactly one `bytes=N-` request, the main GET stops at N, and
    the stitched file verifies: plain, aesgcm with a 12-byte IV, aesgcm with a 16-byte IV;
  - a `200` reply to the tail request is dropped without reading its body;
  - a wrong `Content-Range` start, end or total, and a `*` total, are refused;
  - a tampered tail fails authentication at the end and leaves no file behind;
  - the box walk: `largesize`, `mdat` size 0, `wide`/`free` before `mdat`, fragmented MP4,
    offsets past the end.
- Keystream at offset: decrypting from N with the zero-run method matches a sequential
  decrypt, for both IV lengths.
- Helper: `selftest`; a fixture played from a file that grows in steps blocks and resumes;
  `have` ranges out of order; `done`; `abort`; crafted files fail quickly and never hang.
- Record parser: wrong frame size, oversized PCM, unknown kind and missing header are refused.
- Viewer: playing during a throttled download shows frames before it completes; the
  handover keeps the position within 0.5 s; an authentication failure stops playback and
  removes the `.part`.

## Parity

`docs/FEATURE_PARITY.md` gets a row: desktop implements progressive video playback;
mobile does not yet. Mobile's `FileTransfer` will need the same tail request and stitching.
