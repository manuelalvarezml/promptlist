//! Offline builder for the separately licensed MusicBrainz artist genre index.
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Write},
};

#[derive(Deserialize)]
struct Artist {
    name: String,
    g: Vec<(String, i64)>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 {
        return Err("usage: genre-index genres.json artists.jsonl.gz output.tsv.gz".into());
    }
    let doc: serde_json::Value = serde_json::from_reader(File::open(&args[1])?)?;
    let genres: BTreeMap<_, _> = doc["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["id"].as_str().unwrap(), g["name"].as_str().unwrap()))
        .collect();
    let mut index = BTreeMap::<String, Vec<(i64, Vec<&str>)>>::new();
    for line in BufReader::new(GzDecoder::new(File::open(&args[2])?)).lines() {
        let mut a: Artist = serde_json::from_str(&line?)?;
        let name = a.name.trim().to_lowercase();
        if name.is_empty() || name.chars().any(char::is_control) {
            continue;
        }
        a.g.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
        let top = a.g.first().map_or(0, |g| g.1);
        if top < 1 {
            continue;
        }
        let tags =
            a.g.iter()
                .filter(|(_, v)| *v * 2 >= top)
                .filter_map(|(id, _)| genres.get(id.as_str()).copied())
                .take(2)
                .collect();
        index.entry(name).or_default().push((top, tags));
    }
    let mut out = GzEncoder::new(File::create(&args[3])?, Compression::best());
    let mut count = 0;
    for (name, mut matches) in index {
        // Don't pool homonyms. Require a clear leader if the name is ambiguous.
        matches.sort_by_key(|(votes, _)| std::cmp::Reverse(*votes));
        let (votes, tags) = &matches[0];
        if *votes < 2 || tags.is_empty() || matches.get(1).is_some_and(|other| *votes < other.0 * 4)
        {
            continue;
        }
        writeln!(out, "{name}\t{}", tags.join("\t"))?;
        count += 1;
    }
    out.finish()?;
    println!("{count} artist profiles");
    Ok(())
}
