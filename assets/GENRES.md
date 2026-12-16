# Artist genre index

`genres.tsv.gz` is a separate adaptation of [MusicBrainz supplementary data](https://musicbrainz.org/doc/About/Data_License)
from [Soundlore's MusicBrainz extract](https://github.com/aydearcas/Soundlore/tree/45281c6ee20d99817034def445baf5962b174e8b/sources).
Credit: MusicBrainz contributors and Soundlore (aydearcas).
The adapted data is distributed under [CC BY-NC-SA 3.0](https://creativecommons.org/licenses/by-nc-sa/3.0/).
For this noncommercial beta only. Replace the index or secure permission before commercial use.
No Spotify or user data is used in its construction.

Build from the linked revision's `sources/` files:

```sh
cargo run --locked --bin genre-index -- musicbrainz_genres.json musicbrainz/artist_genres_extract.jsonl.gz new-genres.tsv.gz
```

SHA-256 inputs, in order:

- `80ac48723af0e15948f2d63de2a1abeb75e3bbc1c3c02eacce56d11a483589b7`
- `c2fb92805889c13550bec612da5ef14b2220ddb068ced92472b908d1bb2141af`

The Rust builder normalizes case, resolves genre IDs, keeps at most two genres
with at least half the leading vote count, requires at least two votes on the
leading genre, and skips ambiguous names without a fourfold vote lead.
The 23,637 rows have no header: artist, then one or two tab-separated genres.
The runtime adds broad families to subgenres. This is artist-level evidence,
not a recording classification. Namesakes and cross-genre recordings can be wrong.
