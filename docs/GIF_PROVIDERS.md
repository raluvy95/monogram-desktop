# GIF providers

`src/gif_providers.rs` is the pure provider layer (request URLs, response parsing, URL policy);
`src/gifs.rs` does the network, storage and keyring work.

| Provider | Key | Where to get one | Request shape |
|----------|-----|------------------|---------------|
| GIPHY | required | <https://developers.giphy.com/dashboard/> | `api.giphy.com/v1/gifs/{search,trending}`, `api_key` query, offset paging |
| KLIPY | required | <https://partner.klipy.com/> | `api.klipy.com/api/v1/{key}/gifs/{search,trending}`, key in the path, page paging |
| Gifbox | required | <https://gifbox.me/settings> | Tenor v2 compatible `compat.gifbox.me/v2/{search,featured}`, `key` query, opaque `next` cursor |

No provider offers keyless search that a client may rely on, so each key is entered in the GIF
settings (provider chooser, key field, "Get a key" link) and stored in Secret Service per account.
The newest saved key becomes the search provider.

**Verification status.** GIPHY is the existing, exercised integration. KLIPY's public docs give
the endpoints, the path key and the size tiers but no response example or CDN host list, and
Gifbox's docs say "Tenor V2 schema" without naming the auth parameter. Both parsers follow those
descriptions and are covered by fixtures, but have not been run against a live key. Adjust
`parse_klipy`/`parse_gifbox`/`request_url` if a real response differs.

## Security rules

- Provider responses are untrusted: at most 25 items, 4 MiB, control characters stripped, ids
  restricted to `[A-Za-z0-9._-]`, dimensions bounded, tags capped (12 tags of 32 characters).
- Every asset URL (response, saved item, pasted link, redirect hop) must be https with no
  credentials, port or fragment, on the allowlist (`giphy.com`, `tenor.com`, `gfycat.com`,
  `klipy.com`, `klipy.co`, `gifbox.me` and their subdomains; exactly `cdn.discordapp.com` and
  `media.discordapp.net`), and carry no key-like query parameter.
- Pasted links must name a `.gif` file directly; nothing is scraped. Downloads still verify the
  content type, size, GIF structure and the sandboxed decoder, resolve only public addresses and
  never follow redirects outside the allowlist.
- Keys must match `[A-Za-z0-9_-]{1,256}`, which also stops path injection in KLIPY URLs.
- KLIPY gets a random per-install `customer_id`, never the account address.

## Library

Recents keep the newest 20 GIFs; older ones are removed (a favorite only loses its recent flag)
and their private files are deleted unless another entry shares the bytes. Tags are stored with
each GIF. A favorite has at most one user category (24 categories, 32 characters); no category
means the "Uncategorized" placeholder. Tags only *suggest* filters: a tag is offered once three
favorites share it, at most six at a time. Categories and favorites are not device-synced yet.

## Favorite star

`src/gif_star.rs`: an outline star appears top left while the pointer is anywhere over a GIF
(chat attachments and picker tiles); hovering the star shows it filled and yellow, and a saved
GIF stays filled. Clicking saves the GIF to Favorites (or removes it).

## GIFs in chat links

A link to a GIF site shows the playing GIF in its preview card instead of a text card
(`link_previews.rs`, `link_preview_ui.rs`). The GIF file is found by:

- a direct `.gif` link on an allowlisted host (GIPHY, Tenor, Gfycat, KLIPY, Gifbox, imgur, Discord CDN);
- `giphy.com/gifs/<slug>-<id>` → `media.giphy.com/media/<id>/giphy.gif`;
- `tenor.com/view/...` → the first `media*.tenor.com/...gif` link in the page;
- `i.imgur.com/<id>.gifv` → `.gif`, and `imgur.com/<id>` pages that announce a video;
- any other page whose `og:image` is a GIF on an allowlisted host.

The download goes through the same limits as other previews (6 MiB for GIFs, public addresses
only, no redirects), must have a GIF header and come from an allowlisted host, and is stored as
the original file. It is drawn only by the sandboxed player after a hash check, never by GTK's
own loader. Anything that fails falls back to the text card.

Not covered: KLIPY and Gifbox *page* links need their API (and a key) to find the file, and
KLIPY's site refuses automated clients, so those links keep their normal card; imgur and the
Tenor/GIPHY page patterns have not been run against live pages here.
