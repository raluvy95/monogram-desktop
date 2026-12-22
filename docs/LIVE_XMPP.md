# Initial live XMPP milestone

The desktop now has a real direct-text path, alongside a separate offline demo.
This is the first backend milestone, not full Monogram parity.

## Use

Choose **Sign In** on first launch, enter a bare XMPP address and password,
and choose Connect. The welcome screen stays open until authentication succeeds.
Failed or cancelled first sign-ins do not save an account. Additional profiles
are available from **Main Menu → Accounts → Add Account**. DNS service discovery is the default. The optional
server override changes the endpoint, while TLS identity verification still uses
the XMPP address's service domain. STARTTLS and direct TLS are available; no
unencrypted transport or certificate-verification bypass is exposed.

Use **New Conversation** to open a bare XMPP address. Opening it sends no message
and does not authorize presence. Text, Unicode/emoji, multiline messages,
stable-ID replies, plain-text forwarding and the account's Saved Messages
self-chat use the same transport. Send failures keep the compose draft or expose
Retry on the stored message. Retrying uncertain delivery requires confirmation
because another client/server might not deduplicate it.

Accounts are saved separately. One account can be connected at a time; switching
or disconnecting cancels the old session, fences queued callbacks and clears its
password from the transport on teardown. Passwords are session-only and must be
entered again after restart. Opening the app restores cached local data without
automatically connecting. The offline demo never borrows a live account's history,
drafts, authorization requests or transport.

## Implemented behavior

- Rust runs tokio-xmpp 6.0.0 TLS/SASL/XML on a cancellable Tokio thread.
  The connection adapter keeps handshake failures observable and bounds
  connection attempts and backoff. GTK/model/database changes stay on the main thread. Login can be cancelled by Disconnect or switching
  accounts; socket loss reconnects with backoff. Initial handshake attempts have
  a deadline, and authentication/certificate failures require user intervention.
- Roster names, multi-resource presence and verified PEP or vCard avatar data update direct chats. Incoming subscription
  requests have explicit Accept/Decline controls. Starting a direct conversation
  does not silently subscribe or grant presence access.
- Direct text uses stanza/origin IDs. Trusted own-account carbons and query-bound
  MAM results share the incoming normalization path. Wrappers from foreign
  senders are rejected. Deduplication is scoped by account, conversation and
  direction; only the account's server-assigned stanza IDs are accepted.
- Server history is fetched in pages of 50. The active chat keeps its visible
  rows and two viewport heights on either side, pruning rows wholly outside that
  five-screen span after layout. Local pages use
  timestamp and ID cursors in both directions. Scrolling to the older edge
  requests another server page after local history runs out. Paging preserves
  the visible message position. The complete local history remains in SQLite
  for reply jumps, search and selection.
- Connecting or opening a chat fetches its latest server page once per connection,
  after verified self presence for rooms. It does not sweep other conversations
  or automatically backfill older pages. Scrolling up past local history requests
  one additional server page. **Sync History** checks
  the selected chat back to the last saved archive ID, or the oldest local
  message on first sync. An empty chat starts with one page. Archive search
  can request more pages while the query is active. Incoming
  messages newer than the previous checkpoint (initially the latest local
  timestamp) count as unread outside the focused chat, without replaying
  notifications. Conversations known only to the server are not discovered.
- Only the initial startup page skips archived edits/reactions rejected by action
  validation, without a save-failure toast or a failed sync for that item. The
  rejected action is not stored or applied. Database failures still fail the
  page without advancing its checkpoint; later scrolling, manual sync, reconnects
  and live edits retain normal error reporting.
- Outgoing delivery receipts are requested. The visible Delivered state means
  receipt by another client, never that a person read the message. Receipt sender
  and message ID must match the stored conversation. Sending direct receipts is on by default, with an explicit opt-out
  and follows successful local persistence; archive/carbon replay never generates
  receipt acknowledgements.
- Per-account preferences control typing, delivery receipts, notifications and
  notification previews. Notification bodies hide message content by default.
  Local archive, pin, unread markers, folder rules/order, drafts/reply targets and
  text history survive restart in SQLite. Drafts debounce for 750 ms and flush on
  navigation/close. Draft attachment recovery is not implemented.
- Local deletion retains ID tombstones so fetching the server archive does not
  immediately recreate deleted rows. It does not retract remote messages.

## Security and current limits

Direct chats use the sending policy in **Conversation Security**. Automatic
checks OMEMO 2 and then Legacy OMEMO on the first send and caches the result for
24 hours. Explicit choices constrain outgoing messages. Receiving and
fingerprint review work independently for both versions. Devices still require
approval unless the specific contact has blind trust enabled (on by default after the one-time upgrade). A
connection, timeout or storage failure stops automatic selection. Only a
definitive result for both protocols permits automatic plaintext. A sent or
uncertain message never changes protocol on retry. See [OMEMO 2](OMEMO2.md)
and [Legacy OMEMO](LEGACY_OMEMO.md).

Unsupported or untrusted encrypted payloads remain unavailable. Their outer
fallback bodies never appear as decrypted content.

Live mode implements [direct polls](STRUCTURED_POLLS.md) and
[attributed text/poll forwarding](FORWARDING.md), including explicit OMEMO 2.
Direct files use [real uploads and manual downloads](FILE_TRANSFERS.md). Fictional
media, article, wallet, story, group and call actions remain disabled.
Their offline demo surfaces remain available through Open Offline Demo.
MUC/MIX, complete rich media transfers/playback, Legacy OMEMO attachments, PQ, stream resumption,
proxy configuration, certificate exceptions, keyring-backed credentials and
simultaneous connected accounts remain outstanding. Unsupported discovery/archive
features report their absence without fabricating successful results.

The database is `XDG_STATE_HOME/monogram-desktop/history.sqlite3` (normally
`~/.local/state/monogram-desktop/history.sqlite3`), with mode 0600 inside a private
directory. It contains plaintext local message/draft content and account endpoint
details. Attachment URLs/file keys belong to that plaintext message content;
downloaded attachments are also plaintext in an account-scoped cache. Login
passwords and OMEMO identity/ratchet keys are not stored in this history database. Removing an account deletes its
local rows and leaves the server untouched; this is not a forensic secure erase.
Storage-at-rest encryption is a later milestone.

The [OMEMO 2 integration](OMEMO2.md) stores crypto records separately under
`crypto/<account-hash>/`. Removing an account's chat data retains that identity
and trust for safe reconnection. Chat/draft storage remains plaintext.

## Verification

`nix build` / `nix flake check` run model checks, native GTK checks, and an isolated
loopback-only Prosody 13.0.6 fixture with a disposable trusted TLS certificate.
The fixture exercises real login/roster/text/replies/receipts/carbons/MAM/typing,
socket reconnect, invalid-password and certificate/hostname rejection, refusal to
authenticate without TLS, and thread cancellation. A second check drives the real
native Rust window's composer against a fixture peer, then verifies restoration/MAM dedup,
draft+reply restoration, account isolation and stale-callback rejection.
No real accounts or contacts are used. Public-server/provider interoperability,
production notification behavior and end-to-end encryption are not established by
these checks.

References: [tokio-xmpp](https://docs.rs/tokio-xmpp/6.0.0/tokio_xmpp/),
[RFC 6120](https://www.rfc-editor.org/rfc/rfc6120),
[Carbons](https://xmpp.org/extensions/xep-0280.html),
[MAM](https://xmpp.org/extensions/xep-0313.html),
[stable IDs](https://xmpp.org/extensions/xep-0359.html),
[delivery receipts](https://xmpp.org/extensions/xep-0184.html),
[replies](https://xmpp.org/extensions/xep-0461.html).
The Android behavior reference remains the pinned source index; this code does
not embed Android, Telegram services or the Android JVM adapter.

Live [direct-message actions](MESSAGE_ACTIONS.md) now include inline corrections,
reaction replacement sets and best-effort retractions, with durable event replay.

[Structured direct polls](STRUCTURED_POLLS.md) now use explicit XML definitions,
public replacement-set ballots and author closure, with optional body fallbacks.

## Responsiveness regression evidence (2026-11-12)

The reconciliation base lookup used a correlated `IN` query on every incoming
message/alias update. With 651 immutable bases and 25 action events, three
read-only measurements took 2291, 2251 and 2286 ms. The equivalent scoped
`JOIN`/`UNION` lookup returned the same 25 complete bodies in 0.34, 0.28 and
0.27 ms. The indexed uncorrelated lookup is retained; sender/direction/encryption
and collision checks still run during reconciliation. The regression fixture
checks 1000 bases and 25 edits under the 400 ms feedback budget, including an
unrelated peer with identical message IDs.

A native GTK scenario switching into 140 unread messages retains 22 mixed-height
rows within the viewport and two screens on either side, with all 180 fixture
messages preserved in SQLite. Two runs measured maximum GTK callback gaps of
7.7 and 8.5 ms. Existing older-page, reply-jump and incoming-message viewport
checks also pass. Actual account workloads beyond the measured query and these
native fixtures remain a separate acceptance check.

An attempted HTTP/1.1-only media workaround was reverted: four consecutive cold
HTTP/1.1 requests alternated successful headers (217/319 ms) and 10-second
pre-header timeouts. It did not resolve the external response-header stalls.


### Multi-session group joining

A real existing-room managed join reproduced a 22-second timeout even though
discovery succeeded. The room's self presence contained two `muc#user` item
elements for the same bare account, one per connected resource. The former
single-child parser discarded that confirmation. XEP-0045's
[section 19.2 schema](https://xmpp.org/extensions/xep-0045.html#schemas-user)
allows repeated item elements.

The parser now accepts at most 128 matching resource items, requiring identical
bare identities, roles, affiliations and replacement nicknames. Ambiguous data
still fails closed. The same normalization feeds live recipient identity and
historical author validation. Existing sender, account, status-110 and stale
presence checks remain in force.

After this change, the same production discovery/keyring/managed join sequence
confirmed self presence in 1.14 seconds. The diagnostic used a unique resource,
sent no chat messages, and left that resource's room session afterward. Permanent
regressions cover the managed join waiter, recipient lists, conflicting identity
and permissions, missing identity, invalid addresses and bounded resource lists.

The visible group also resumes after reconnect once bookmark credentials and
nicknames have loaded, including bookmarks with autojoin disabled. A private
native GTK fixture checks immediate Joining feedback, no premature room MAM,
and the selected room's latest-page loading only after verified self presence.


### Complete recipient lists after affiliation changes

The subsequent send failure was reproduced without sending chat text: discovery
and all three affiliation IQs succeeded, the complete list included the current
account and every online occupant, but one cached presence said owner while the
fresh list said member. Both are admitted affiliations. Desktop required exact
affiliation equality whereas mobile validates membership in the complete list.
The desktop check now accepts such role changes while retaining complete-list,
identity, revision and revocation checks. A bounded live preflight installed all
18 recipients in 1.33 seconds. Regression coverage includes all combinations of
admitted affiliations plus none/outcast, absent recipients and earlier stale
membership protections.
