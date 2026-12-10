# Media send modes: Compressed / Original, metadata removal, editable names

Status: implemented. Fills step 4 of `docs/MEDIA_AUTHORING.md` (video
compression) and extends it to images and audio.

## Goal

When sending media, the user chooses how it is sent, as in Telegram:

- **Compressed**: images, videos and audio are re-encoded to save upload size and
  server storage.
- **Original**: the original bytes, with metadata removed by default.

Each attachment's file name can be edited before sending. Non-media files are always
sent as they are: no compression, no metadata removal, only the editable name.

Out of scope: streaming or progressive playback of received files (since designed in
`2026-12-10-progressive-video-design.md`), video trimming,
HEIC/AVIF input.

## User interface (composer)

The controls follow `docs/GNOME_UI_GUIDELINES.md`.

- Every attachment card that can be compressed (a still JPEG/PNG/WebP picture, a video, or
  audio other than a voice message) has an **SD** toggle in its top-right corner, left of
  the remove button. On means this file is sent compressed; off means original quality.
  GIFs, animated pictures, voice messages and other files have no SD toggle.
- New cards start from the preference `media_send_mode` (`compressed` | `original`,
  default `compressed`). Toggling a card saves its state as that preference, so the
  last choice is remembered.
- Metadata removal for originals is a preference: Preferences → Privacy → **Remove
  metadata from media you send** (`strip_media_metadata`, on by default). Compressed
  files never keep metadata.
- Compression quality is set in Preferences → General → **Compression**, next to
  Automatic Downloads: **Video quality** 480p / 720p / 1080p (854 / 1280 / 1920 px long
  edge at 1.2 / 2.5 / 4.5 Mbit/s, default 720p), **Picture size** Standard 1280 px / High
  2560 px (default High), **Audio quality** 64 / 96 / 128 / 192 kbit/s AAC (default 128).
  **Video bitrate reduction** is a slider from 10 % to 90 % in 5 % steps (default 50 %):
  the compressed video bitrate is the source bitrate (file size × 8 / duration) minus
  that share, capped at the chosen resolution's bitrate above and never below
  250 kbit/s. The helper receives these as `send_prep::Quality`: enum values plus the
  reduction percentage, which it refuses unless it is a multiple of 5 within 10–90.
- Spoilers use the existing **Hide whole message / media as spoiler** formatting action.
- Every attachment card (media or not) has an editable name: a click on the name opens a
  small popover with an entry. The label stays ellipsized inside the card, with the full
  name as its tooltip. The name is cleaned by the existing `uploads::name()` rules. An
  empty name falls back to the original. The extension is kept: if the user removes it,
  the original extension is appended back. After compression the extension is replaced
  by the output format's (`.mp4`, `.jpg`, `.m4a`). The name shown is the name sent.
- While a card is being processed it shows "Compressing… N %" or "Removing
  metadata…" with a cancel button. Cancelling removes nothing from the composer and
  stops the send of that message.

## What happens to each file

All processing runs in the confined `monogram-media-author` helper, never in the main
process. Inputs are identified by their header (`sniff`), not by name or MIME type.

| Kind | Compressed | Original + Remove metadata |
|---|---|---|
| Video (MP4/MOV, Matroska/WebM) | H.264 (`x264enc`, else `openh264enc`) + AAC (`fdkaacenc`, else `avenc_aac`) in MP4, long edge ≤ 1280 px (never upscaled), about 2.5 Mbit/s video, 128 kbit/s audio, `moov` at the front. Rotation metadata is applied to the pixels. | Remux without re-encoding into the same container family; tag events, `udta`/`meta`/XMP boxes and Matroska tags are dropped. Rotation is kept, because it is needed to show the video upright. Only the first video and first audio track are kept, so timed-metadata tracks (GPS telemetry such as Apple `mebx`, GoPro `gpmd`) and subtitles are dropped. |
| Image: JPEG, PNG, WebP (still) | JPEG quality 87, long edge ≤ 2560 px. Images with transparency become PNG at the same limit. EXIF orientation is applied to the pixels. | Lossless: JPEG drops APP1 (EXIF/XMP), APP13 (IPTC), APPn other than JFIF/ICC/Adobe, and COM segments, then writes a minimal EXIF holding only the orientation if it was not 1. PNG drops `tEXt`/`zTXt`/`iTXt`/`eXIf`/`tIME`. WebP drops `EXIF`/`XMP ` chunks and clears their VP8X flags. The ICC colour profile is kept. |
| Image: GIF, animated WebP/PNG, stickers | Sent as Original. | GIF drops comment and application extensions except NETSCAPE looping; animated WebP/PNG are handled as above. |
| Audio (MP3, M4A/AAC, Ogg Vorbis/Opus, FLAC, WAV) | AAC in M4A, 128 kbit/s. Voice messages (`urn:monogram:voice-message:0`) are never re-encoded. | Remux with tags and embedded cover art dropped: ID3v1/v2, APE, Vorbis comments (vendor string kept, as the format requires), FLAC metadata blocks other than STREAMINFO/SEEKTABLE, WAV `LIST`/`id3 ` chunks. |
| Anything else | Not available: sent as is. | Not available: sent as is. The popover says "Metadata can only be removed from pictures, videos and audio". |

File permissions, owner and timestamps are never sent: HTTP upload transfers only the
bytes, and no XEP-0446 `date` is sent (checked: `file_share.rs` writes none). A test
pins this.

## Failure handling

- When metadata removal or compression fails or is refused (unsupported variant,
  limits, helper unavailable), that file is **not** sent and nothing in the message is
  sent. The card shows the reason and offers **Send original with metadata**. That
  choice only applies to this file in this message. Monogram never falls back to the
  original silently.
- If the output of a Compressed job is larger than the input, the original is used
  instead, processed as for Original + Remove metadata.
- Outputs are private temporary files in the edited-copies cache
  (`~/.cache/monogram-desktop/edited`, mode 0600, random names). They follow the same
  lifecycle as edited pictures: deleted after upload, on removal, on conversation
  change, and swept after six hours.

## Helper changes (`monogram-media-author`)

- New job kinds: `compress` and `strip`, each with a `Kind`
  (image/video/audio). `media_authoring.rs` gets `Plan` variants with the limits above,
  validated by the existing `Plan::check`. Unknown fields are still rejected.
- The plugin allowlist is chosen per job and only mounted for that job:
  - strip of video/audio: `coreelements`, `isomp4`, `matroska`, `ogg`, `audioparsers`,
    `videoparsersbad`, `flac`, `wavparse`.
  - compress additionally: `x264` or `openh264`, `fdkaac` or `libav` (only when
    `fdkaac` is missing), `videoconvertscale`, `audioconvert`, `audioresample`,
    `videofilter` (videoflip) and the decoders needed for the source codec.
  - Image strip is a byte-level rewrite in Rust inside the helper; it loads no plugins.
- The deadline grows from a fixed 40 s to `max(40 s, 3 × duration)`, up to 3 hours.
  Cancel kills the helper as now.
- Progress is reported as bounded lines on stdout (`progress <permille>`), parsed
  strictly by the runner.
- Output checks in the main process, as for pictures: a regular non-symlink file within
  the cap, whose header matches the planned format. For video and audio the helper's
  probe of its own output (codec, dimensions, duration within ±1 s of the source) is
  checked against the plan.
- Limits stay as documented (512 MiB input, 1 hour, 4096 px). Output cap 256 MiB.

## Mobile parity

Mobile compresses video through Telegram's converter (`SendMessagesHelper`
`needConvert()`) and compresses pictures. It does not remove metadata from originals
and does not rename files. `docs/FEATURE_PARITY.md` gets a row recording what desktop
does and what mobile lacks.

## Testing

- Unit (everywhere): JPEG/PNG/WebP/GIF/ID3/FLAC strippers on fixtures that contain GPS
  EXIF, XMP, text chunks, ID3 with cover art. Assert the metadata bytes are gone,
  orientation and ICC survive, and the pixels decode identically (same bytes for the
  image data segments). Hostile inputs (truncated segments, lengths past EOF, huge
  chunk counts) are refused.
- Plan validation for compress/strip limits, including duration-based deadlines.
- Name editing: sanitising, extension preservation and replacement after compression.
- Real helper (`--ignored`, needs `cargo build --bins`): compress a 1080p H.264 clip
  with a GPS tag and rotation → MP4 ≤ 1280 px, upright, no tags, `moov` first; remux
  strip keeps codec bytes; audio strip removes ID3 and cover art; cancel stops the
  helper.
- UI through `tools/headless-gtk-test.sh`: SD appears only on compressible media; its
  state is remembered; a long name stays inside the card; with the Privacy preference
  off and SD off a file is sent unprocessed; the failure card offers Send original with
  metadata.
- Upload test: the HTTP PUT carries only the body bytes and the slot request carries no
  date.

## Commits (Conventional Commits, one logical change each)

1. `feat(media-author): remove metadata from pictures without re-encoding`
2. `feat(media-author): remux video and audio without metadata`
3. `feat(media-author): compress pictures, videos and audio for sending`
4. `feat(composer): choose compressed or original media and remove metadata`
5. `feat(composer): rename attachments before sending`
6. `docs: record media send modes in the parity ledger`
