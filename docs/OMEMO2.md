# Live OMEMO 2 direct messages

Desktop initializes an OMEMO 2 receive identity in the background after a
verified sign-in. Open **Conversation Security → OMEMO 2** to review contact
and own-device fingerprints. Compare them through a trusted channel before
approving. **Sending Encryption** affects outgoing messages only. Automatic
checks OMEMO 2 first and then [Legacy OMEMO](LEGACY_OMEMO.md). Explicit OMEMO 2
never falls back to plaintext. Automatic never falls back to plaintext in a
conversation that has used encryption; choose Unencrypted to send in plain text.
An unreviewed key stops the send. Incoming `urn:xmpp:omemo:2` and its fingerprints
remain available under any sending choice.

## Trust rules

These rules cover trust and sending for OMEMO 2 and [Legacy OMEMO](LEGACY_OMEMO.md).

- Blind trust accepts only the first key seen for a device. A changed key for a
  known device always needs review.
- After you approve any fingerprint of a contact by hand, that contact's new
  devices also need review.
- Turning blind trust off for a contact overrides any shared room's automatic
  trust.
- A key inside an incoming OMEMO 2 message is never trusted by itself. First-use
  trust uses the key published on the sender's own account.
- Automatic sending never falls back to plaintext in a conversation (one-to-one
  or room) that has used encryption. Only Unencrypted, chosen explicitly, sends
  plain text. An unreviewed key stops the send.
- Link previews and automatic media downloads happen only for contacts, joined
  rooms and your own messages. Encryption alone does not count.
- Private messages sent through a room are ignored rather than shown in the room.

## Persistence

A per-account file lock
serializes identity initialization. A durable device manifest and an independent
keyring fingerprint binding detect missing databases, missing keys, incomplete
initialization and changed identities. Recovery preserves the original device;
errors require intervention instead of silently rotating it. Another running
session cannot acquire the same local identity. Removing an account's history
retains its crypto identity/trust for safe reconnection; server devices are not
revoked by local account removal.

Crypto lives under `XDG_STATE_HOME/monogram-desktop/crypto/<account-hash>/` in an
AES-256-GCM record database with account/device/kind/peer/key-ID authenticated
scope. Directories/databases use 0700/0600 permissions. The encryption master key
and identity binding live in Secret Service, with no plaintext file fallback.
**Chat history and drafts remain plaintext locally.** Saved unavailable ciphertext
can be retried after trust approval without displaying an outer fallback body.

## Protocol and lifecycle

The reference is mobile `be6876c045163e32fe07a84416621770b0964b30`, specifically
`Omemo2{Device,Bundle,Payload,IncomingJournal}.java`, `XmppOmemo2.java`,
`omemo2_jni.cpp`, and `crypto_provider.c`. The wire profile follows
[XEP-0384 0.9.1](https://xmpp.org/extensions/xep-0384.html) and
[XEP-0420](https://xmpp.org/extensions/xep-0420.html). The linked libomemo-c source
is identical to mobile's pin; see [native notices](../native/NOTICE.md).

- Key lifecycle, unsigned 32-bit remote prekey IDs, signature/point validation,
  signed-key retention and exact-fingerprint trust use the mobile policy.
  Changed/stale approvals fail atomically. Denial never removes previously
  decrypted history. Legacy/PQ identities, ratchets and trust are not shared.
- Public-key setup uses bounded, account-scoped IQs with sender checks, deadlines
  and disconnect cancellation. Failed own-list reads abort publication; bounded
  read/merge/verify retries preserve other clients' entries/metadata. Public access
  is verified, and access repair changes only its configuration field. Sends fetch
  current device lists/bundles and include every nonblocked target and eligible
  own-device copy. Unreviewed valid identities block sending.
  Only invalid/missing auxiliary public bundles may be skipped; own-device
  storage or network failures still block the send.
- A dedicated cancellable crypto worker keeps IQ waits off GTK and the transport
  loop. A bounded incoming frame queue persists overflow ciphertext for later
  retry; it does not send acknowledgements for dropped/deferred work. Callback
  generation/account fences prevent stale sessions from changing another account.
- The HKDF/AES-CBC/HMAC payload and SCE routing affixes are authenticated. Decrypted
  XML has independent byte/depth/node bounds and must be one complete document.
  Plaintext fallback bodies cannot become decrypted content. Ratchet/ciphertext
  transactions roll back on authentication or persistence failure.
- Live, own-carbon and query-bound MAM frames share decryption. Sender bundles are
  refreshed before incoming prekey messages. Stable encrypted digest aliases and
  account/peer/direction-scoped IDs deduplicate replay, including deleted rows.
- Ratchet changes, consumed prekeys, plaintext, original archive/time/receipt
  context and heartbeat acknowledgements commit in one encrypted journal
  transaction. GTK accepts the token only after durable history/alias persistence.
  Heartbeats and prekey replenishment follow acceptance. Pending content/acks
  survive restart; capacity/storage errors do not advance the ratchet. Recovered
  messages replace unavailable rows without duplicating unread state or replacing
  authenticated text with a replayed placeholder.
- Uncertain socket delivery is labelled accordingly and retry requires the existing
  duplicate-delivery confirmation. There is no automatic plaintext retransmission.

## Verification and remaining work

The package runs Rust tests, the unchanged mobile Java/JNI ratchet comparison,
fixed payload vectors from freshly compiled mobile Java, and real GNOME Secret
Service tests on disposable private D-Bus/keyring/state directories. Lifecycle
checks cover process locking, reconnect identity preservation, missing/deleted
stores and initialization recovery. The packaged fixtures use disposable accounts and keyrings.

Disposable Prosody checks cover public PEP setup, preserved auxiliary devices,
actual encrypted wire text/replies, own-device copies and heartbeat exchange.
The integrated service checks unreviewed-send rejection, saved-ciphertext retry
following approval, crash recovery, preserved trust/identity, MAM digest aliases
and denial. A separate real desktop-to-mobile Java/JNI fixture received a sent
carbon on a second resource and decrypted it after approving the sender fingerprint. Native GTK checks activate the real setup/review/encryption controls,
send from the composer, receive a protected reply, persist/reconnect and send again.
[Structured direct polls](STRUCTURED_POLLS.md), including bodyless definitions,
are also inside authenticated SCE. Native controls verify protected inline corrections, reaction replacement
sets and original-device retraction/reload; see [message actions](MESSAGE_ACTIONS.md).
History failure/replay checks exercise the real receive/persistence path. Prior
native layout/composer and transport/TLS rejection checks remain required.

Remaining encryption parity includes the complete PEP watch/invalidation lifecycle and richer cached review,
receive-only restore/migration and explicit revocation/reset, complete rich-content
and formatting recovery, PQ and group encryption.
Ciphertext retry currently processes a bounded 128-row batch after setup or trust
changes; complete background pagination/retry remains open. Provider/federation
coverage, a mobile app UI exchange and an independent security audit are not
established by these local tests. Unsupported encrypted rich content remains
unavailable/pending rather than being presented as plaintext.

### Foreground sending and background key discovery

PQ fingerprint reviews fetch and validate PEP data in up to four cancellable
background tasks, leaving the ratchet actor available for sends. Review requests
coalesce by conversation. Responses from older reviews or connections are
ignored, and an identity learned while a fetch was pending fences its result.
Only the actor applies observations, using the current trust policy; explicit
blocks and fingerprint-bound decisions remain authoritative. Missing, malformed
and refused bundles still invalidate older cached data. Confirmed absence shares
the existing one-minute cache, while forced refreshes bypass it.

Bootstrap/recovery recipient availability probes and the bounded encrypted fallback remain.
The `stale_own_bundle_does_not_block_conversation_blind_trust` regression still
requires a fresh probe to recover republished keys; negative caching removes its
duplicate missing-bundle query. Native tests also cover sends during stalled
background discovery and rejection of a delayed observation after identity change.

Established sessions also precede per-send discovery: the actor first checks
stored fingerprint-bound, unblocked ratchets, using the cached authoritative list
or the persisted verified list when its memory cache is empty. Previously observed
contact sessions can bootstrap a cache, while own copies always require a verified
device list. A missing/changed/untrusted
session still needs discovery. Send/probe completion does not schedule background
metadata checks; a failed review does not gate an existing usable ratchet. A cryptographic failure may
refresh keys and retry encryption once before network transmission; wire-send
uncertainty is never retried or downgraded. The original bounded availability
fallback remains for conversations without usable sessions.

### Idle-send follow-up

Successful sends no longer schedule key discovery. Authenticated incoming ratchet
messages carry the protocol's normal key exchange. Existing pinned sessions remain
usable when an unrelated background metadata refresh fails; metadata failures do
not revoke the local identity or ratchet. Explicit review and bootstrap/recovery
can still discover keys. Tests cover a failed background refresh followed by a
send with zero key IQs, in addition to stalled discovery and empty memory caches.
For mixed device lists, expiry of the bundle cache only triggers bundle requests
for devices without a usable pinned session. Forced recovery still refreshes all
eligible devices.
