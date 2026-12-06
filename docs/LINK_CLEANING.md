# Clean pasted links

Desktop-only so far; mobile has no equivalent and this has not been compared with it.

Pasting text into the message composer removes tracking from every `http://` and `https://`
link in it. A short notice, "Removed tracking from the pasted link", says when something changed.
Preferences → Privacy and Notifications → **Clean pasted links** turns it off (on by default,
stored as `clean_pasted_links`); off, text pastes exactly as copied.

## What is removed

Only the query string is edited, in place (`src/link_cleaner.rs`). The scheme, host, path,
fragment, the order of the remaining parameters and their exact spelling stay as they were, so a
cleaned link is never re-encoded or normalised. A parameter is removed only when it is on a known
tracking list, never because it looks unfamiliar:

- **On every site:** `utm_*`, `pk_*`, `mtm_*`, `piwik_*`, `hsa_*`, and `fbclid`, `gclid`, `dclid`,
  `gbraid`, `wbraid`, `msclkid`, `yclid`, `twclid`, `ttclid`, `mc_eid`, `mc_cid`, `igshid`,
  `mkt_tok`, `_ga`, `_gl`, `srsltid` and similar click identifiers.
- **Only on the named site (and its subdomains):** YouTube `si`, `feature`, `pp`; Spotify `si`;
  X/Twitter `s`, `t`; Instagram `igsh`; Reddit `share_id`; TikTok share identifiers; Amazon `tag`,
  `ref`, `pf_rd_*`, `pd_rd_*` and related. These names mean something else elsewhere, so they are
  left alone on other sites. YouTube's `t=` (start time) is kept.
- A link with a username or password, a non-http(s) link and a link in a URL fragment are left alone.
  A closing bracket that belongs to the link, as in `Rust_(language)`, is kept; sentence
  punctuation after a link is not treated as part of it.

## Limits

- Only pasting into the main composer. The message editor, search fields and typed or dragged text
  are not cleaned, and links already in the conversation are not changed.
- Redirect wrappers (`google.com/url?q=…`) and shortened links are not unwrapped or followed; the
  app never fetches a link to clean it.
- The tracking lists are fixed in the code, not downloaded.
