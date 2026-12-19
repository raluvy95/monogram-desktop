# Performance investigations

## FLAC audio preview probe — 2026-12-19

Fixture: 5-minute stereo 44.1 kHz 16-bit FLAC (pink noise plus a tone, 52 MB, the
near-incompressible worst case under the 64 MiB limit) and the same audio as WAV. Release
helper running `probe` in bubblewrap with a bare root (decode only, no app-side sandbox
setup); five runs each, wall clock. No `perf` on the box, so stages were timed separately
in a scratch program against the vendored `claxon`.

Baseline: FLAC 3.12-3.24 s (cold 3.71 s), WAV 1.62-1.77 s, GStreamer C `flacdec` chain
1.63-1.69 s. Stages: `claxon` decode 1.09-1.10 s (upstream crate with its `unsafe`
1.02-1.07 s, so removing it costs at most ~4%), plus 0.2 s for the interleave loop, and
libFLAC `flac -t` 0.83 s. The decode ran in `appsrc`'s `need_data` on the same streaming
thread as `audioconvert` and `audioresample`, so decode and resample ran one after the other.

| Idea | Baseline → result | Verdict | Why |
| --- | --- | --- | --- |
| `queue` between `appsrc` and `audioconvert` | 3.12-3.24 s → 2.44-2.53 s (cold 3.71 → 2.81); WAV control 1.56-1.64 s unchanged | Kept | Decode and resample now overlap on two threads |
| Interleave from per-channel slices (`block.channel`) instead of `block.sample` | stage 1.17-1.19 s → 1.22-1.23 s | Rejected | Slower; the loop is ~0.14 s on a thread no longer on the critical path |
| Faster FLAC decoder than `claxon` | libFLAC is ~25% faster | Not tried | Would bring back a C decoder, which the sandboxed helper avoids on purpose |

## Wallet dialog and smoke-gap triage — 2026-12-11 (no code change kept)

Environment: `tools/headless-gtk-test.sh` kwin `--virtual` backend (software GL, cold
Mesa cache in a throwaway HOME), `--smoke-test`. Not comparable with the Xvfb/Cairo
numbers above. Release and debug builds both show a worst main-loop gap of about
1.05 s (release 1046/1050/1058 ms, debug 1109/1156/1115 ms; `GSK_RENDERER=cairo`
1087/1055/1105 ms), so the gap is a blocking wait, not Rust CPU time.

Per-stage body timing (debug): the worst gap equals `ui.wallet()` (~1.05-1.1 s);
`preferences()` ~350 ms; every other stage under 160 ms. Inside the single
`Renderer::new` that runs (the hidden second card never realizes): shader programs
764 ms, PNG decodes ~190 ms, meshes 8 ms, logo bake ~25 ms.

| Idea | Baseline → result | Verdict | Why |
| --- | --- | --- | --- |
| Compile and link all 8 wallet programs before checking any status | programs 764 → 796/806/827 ms | Reverted | No gain; the software driver compiles synchronously in `compile_shader` |
| Memoize mesh parsing across cards | meshes 8 ms total | Not tried | Nothing to save |

Real display (owner's session, release build): worst gap 416 ms and 365 ms (older
binary without stage names, probably the wallet's GL build), then 343/340/347 ms
all in stage 9, `preferences()`, which passes the 400 ms limit. The smoke now prints
the stage that owns its worst gap.

`preferences()` breakdown (debug, headless; ~347 ms, same total as the real release
run): main pages ~50 ms, Monero settings ~20, LAN sync ~12, chat groups ~34,
smoke-only placeholder pages ~32, `dialog.present()` ~200 ms. The `present()` cost is
libadwaita creating and measuring the whole dialog; deferring pages would break its
search, so nothing was changed.

Open: whether the 764 ms is cold-cache llvmpipe only. A real-GPU or warm
`MESA_SHADER_CACHE` measurement is needed before deferring or caching programs.

## Startup and uploads — 2026-11-30

Measured in private HOME/XDG, Xvfb/DBus/Secret Service fixtures with Rust 1.98.1,
GTK 4.22.4, libadwaita 1.9.3 and SQLite 3.53.3. Each startup sample receives a
fresh clone of the same fictional 5,000-message, 10,000-reference database;
the new index is absent from every starting clone. Existing history is retained.

| Experiment | Before → after | Decision |
| --- | --- | --- |
| Cover `action_refs(account, peer, message)` for startup orphan lookup | 5,000-message SQL: 1,462 → 2 ms on SQLite 3.51.2; actual-profile-shaped 2,942-message fixture: 524 → 1.7 ms | Kept; query-plan/VM-work regression checks linear work |
| Join pre-ranked legacy unread rows instead of a correlated lookup per updated row | Persisted 5,000-message fixture median 28,472 → 49.25 ms; mixed incoming/outgoing fixture 31,240 → 41.26 ms | Kept; full resulting message bodies match |
| Construct media panel only when requested, then populate the emoji catalog in bounded idle batches | UI-only populated startup median 409 → 193 ms, maximum initial gap 267 → 68 ms | Kept; native shell appears first, full catalog remains available |
| Combine indexed lookup and deferred panel | Same populated fixture startup median 2,001 → 285 ms; initial gap 1,722 → 87 ms (three runs each) | Kept; final on-demand source, same fixture and absent starting index |
| Reuse upload-service discovery within the account/connection for 60 seconds | Four sequential lookups at controlled 100 ms RTT: 12 IQs / 808 ms → 3 IQs / 202 ms, including the cold lookup; subsequent warm lookup 0 ms | Kept; concurrent discovery coalesces, failures/expiry/session changes refresh |
| Defer the entire emoji panel without splitting its initial catalog work | Complete-smoke maximum gap 575 ms | Rejected; replaced with shell-first catalog batches |
| Refactor existing chat-row reuse | Cold switch median 291 ms, warm 29 ms, first feedback about 10 ms | Not justified by the measured fixture |
| Replace idle backend/avatar polling | No repeatable idle stall attributed to callbacks | Unchanged |
| Validate a portal camera descriptor before starting `pipewiresrc` | Non-socket and already-closed socket cases exceeded a 12-second native timeout → immediate error; three focused checks complete in under 10 ms | Kept; open sockets and queued protocol bytes are preserved |

The covering index costs approximately 635 KiB per 10,000 references; measured
insert overhead was about 0.48 µs/reference. Upload reuse caches provider
metadata only: every upload still obtains its own slot and performs unchanged
size, encryption and integrity checks. No keys, ciphertext or permissions are
cached by this change. A two-thread/two-runtime cancellation regression guards
against retaining a Tokio timer from a cancelled upload's destroyed runtime.

The separate legacy unread migration only touches rows lacking the JSON field.
With the existing image-metadata invalidation trigger present, SQLite 3.53.3
repeatedly scanned the ranked CTE in the correlated update. `UPDATE ... FROM`
with a materialized ranked relation restores an automatic covering lookup while
retaining that trigger. Existing true/false/null values, account/chat boundaries,
incoming-only ranks and timestamp/ID ties are preserved; subsequent opens skip
ranking when no legacy rows exist. A 10,000-row mixed fixture completed in
81.5–83.7 ms; the original was interrupted at 45 seconds, so that original value
is a lower bound. Adding `AS MATERIALIZED` alone still took about 6.3 seconds
and was rejected. Native VM-step guards fail on the old query and bound the new
migration's work without relying on a wall-clock threshold.

The first full Nix check also exposed an existing native camera failure path.
With GStreamer 1.28.7/PipeWire 1.6.9, invalid descriptors blocked inside the
transition to Playing, before the fixture could enforce its collection timeout.
The parallel suite terminated with SIGSEGV; a serial run excluding only camera
passed 628 tests. Validate socket metadata and zero-time poll error/hangup flags
before entering GStreamer. The probe never reads protocol bytes, and interrupted
polls alone do not classify a live socket as disconnected. The unchanged real
streaming path remains available. All 639 non-ignored tests then passed together
in 6.73 seconds with no exclusions; 349 tests still require their documented
native/isolated fixtures. Invalid-descriptor timings do not establish a startup
deadline for every possible live PipeWire server.

The retained optimized binary isolated a separate Nix fixture problem: its
ordinary GTK test ran before Xvfb was started in `postCheck`. A genuinely empty
runtime directory reproduced GTK initialization failure and SIGSEGV in CSS
initialization; the same exact binary/test passed under private Xvfb. Earlier
display-unset probes could still auto-discover the host's Wayland socket through
its runtime directory. The Nix fixture now starts and waits for its private
display in `preCheck`, with an isolated runtime directory. Every ordinary and
native test remains enabled; no GUI test was waived to pass packaging.
The strict build also exposed fixture dependencies masked by the development
host: image tests need both Glycin configs and the shared MIME database in
`XDG_DATA_DIRS`, the DST test needs its explicit pinned zone file, and the
descriptor test must allocate non-CLOEXEC descriptors above stdio from a file
present in the sandbox. Those corrections affect test setup only; image
sandboxing, production date handling and descriptor confinement stay intact.

All panel entry paths initialize explicitly: shortcuts, emoji button, GIF
preferences, pack-file activation and `--show-media`. Account switches cannot
populate an unbuilt stack or duplicate named pages. Revision-fenced catalog jobs
stop when a query/category changes; reopening retains the existing widgets.
Native checks cover these paths, alternate panes, high contrast and 200% scale.

Exact final populated startup samples were 383/278/285 ms, with loading feedback
268/194/197 ms and initial gaps 114/83/87 ms. Final complete native UI smoke,
three runs: ready 270/260/249 ms, initial gaps
68/55/54 ms, maximum interaction gaps 112/86/89 ms. Earlier pure-deferral and
delayed-warmup experiments are not the final implementation. Controlled upload
RTT results do not claim a public server's transfer speed. Live-account startup,
GPU performance and physical-device energy use require separate field evidence.

See the mobile repository's `docs/PERFORMANCE.md` for the matching Android
history-query and emulator investigation. Full feature parity remains
tracked in [the ledger](docs/FEATURE_PARITY.md).

## History responsiveness — 2026-11-14

Runtime: Rust 1.98.1, gtk-rs 0.11.5 / GTK 4.22.4, libadwaita 1.9.3.
A private Xvfb/DBus/keyring fixture uses Cairo, 900×520, 720 archived messages,
140 unread, and a 350-item Markdown list in every ninth message. After opening
the latest page it sends upward scroll bursts for three seconds, samples the
main loop every 4 ms, and checks the retained window against the current screen
plus two screens on each side. The archive keeps all 720 messages.

The comparison used the same final sources and fixture; only the long-list
virtualization block was temporarily removed for the baseline and then restored.

| Case | Worst main-loop gap | Retained message rows |
| --- | ---: | ---: |
| Eager list items | 225.24 ms | 5 |
| Recycled list items | 137.16 ms | 21 |

These are single-run measurements, not a general hardware guarantee. A normal
short-text burst previously measured 12.40 ms. The reported complete freeze was
not reproduced in this fixture; it now guards the expensive long-list path and
the 400 ms responsiveness limit. Production GPU/live-account acceptance remains
separate from this Cairo fixture.

Changes retained: lists with more than 16 items recycle rows through the existing
native block scroller. One huge list can no longer bypass the article's top-level
block limit. Sticker decoder disposal sends process reaping to a worker instead
of waiting on GTK. Focus/send read-state archive updates also run on workers.

Additional native production checks cover focused older-history arrival/read
receipts, typing subtitle transitions, icon lookup/preferences/node selection,
whole fitting URLs, compact file rows, and actual asynchronous inline-emoji
texture loading plus renderer disposal. The earlier inline visual probe kept an
Rc renderer in the test itself and therefore could not catch production's
premature renderer disposal; the new test uses the production widget-only API.

A link-only preview regression reproduced 26 px of unused trailing space beyond
the preview's outer edge (48 px if counting only its content). The bubble clamp
now uses the actual allocated preview edge; its content width is 366 px in the
same fixture, matching the card rather than its 392 px width request. Ordinary
bubble padding is unchanged. The regression runs in the native GTK fixture.

Full native smoke also reproduced a 65 px gap after a photo at a narrower
allocation. Aspect images and the bubble clamp now report no fixed vertical
minimum without a width and use the same width cap for height measurement and
allocation. The unchanged 30 px adjacency assertion passes at 1920/960/460 px.
Opening the requested media sidebar after the first conversation paint reduced
the same startup fixture's maximum heartbeat gap from 448 ms to 193 ms; the
complete multi-step native smoke measured 288 ms. Its 4 ms heartbeat is enabled
only by `--smoke-test` and asserts the 400 ms limit.

Reply quotes fill the available card width and elide at a whole-word boundary
with `...`, falling back to a mid-word cut only when that word exceeds the line.
A stable source layout keeps truncation from shrinking and re-expanding the
parent bubble. Preview shaping is bounded to 4096 Unicode scalars. The native
regression exercises the production reply row, ordinary words and one over-wide
word rather than estimating width from a character count.

Like mobile ChatMessageCell's `AndroidUtilities.replaceNewLines`, desktop reply
previews fold source line breaks into spaces. The message itself and stored
reply target/fallback stay intact. The native fixture includes the screenshot's
line break after the parenthetical phrase and verifies it does not force a
short line in the card.

# Reply, draft and send latency — 2026-11-23

`Ui::persist()` ran on the GTK main loop for every draft save (including the one `cancel_reply`
triggers) and for every live send. It serialized each chat's whole message list into a JSON value
only to delete it, then upserted every loaded message of every chat (about six SQL statements
each). Fixture: `storage::tests::bench_persist_cost` (`--ignored --nocapture`), file-backed WAL
database, 20 chats × 200 messages, median of 7, **debug build** (release was not measured).

| Case | Median |
| --- | ---: |
| Full `save_chat_state` (before) | 2804 ms |
| Delta save, nothing changed (`SavedRows`) | 448 ms |
| Delta save, one message edited | 460 ms |
| Narrow save: current chat + one message (`Ui::persist_current`) | 0.8 ms |

Kept: `chat_meta_value` (no message serialization for chat rows), `SavedRows` delta saves for
the remaining full `persist()` callers, and `persist_current` for `save_draft` and the two live
send paths, so replying, drafting and sending no longer scale with loaded history.

Ledger:

| Idea | Baseline → Result | Verdict | Why |
| --- | --- | --- | --- |
| Skip unchanged rows by digest | 2804 ms → 712 ms | kept | The rest was serializing every chat's messages twice. |
| Serialize chat metadata without messages | 712 ms → 448 ms | kept | Cost was proportional to loaded history. |
| Narrow save for draft and send | 448 ms → 0.8 ms | kept | Only one chat and one message change on those paths. |

Open: the remaining full `persist()` callers (chat switch, folder changes) still cost about
450 ms at this size in a debug build, and the digest pass is still linear in loaded history.
Not measured: end-to-end keypress-to-paint latency of replying in the real window, and release
numbers.
