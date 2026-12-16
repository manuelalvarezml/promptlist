//! Artist names are exact catalogue keys, never prompt features. See assets/GENRES.md.
use flate2::read::GzDecoder;
use std::{collections::HashMap, io::Read, sync::LazyLock};

static DATA: LazyLock<String> = LazyLock::new(|| {
    let mut text = String::new();
    GzDecoder::new(&include_bytes!("../assets/genres.tsv.gz")[..])
        .read_to_string(&mut text)
        .expect("bundled genre catalogue");
    text
});
static INDEX: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
    DATA.lines()
        .filter_map(|line| line.split_once('\t'))
        .collect()
});

pub fn lookup(artist: &str) -> Vec<String> {
    let Some(row) = INDEX.get(artist.trim().to_lowercase().as_str()) else {
        return vec![];
    };
    let mut tags = Vec::new();
    for tag in row.split('\t') {
        let tag = normalize(tag);
        tags.push(tag.clone());
        for family in [
            "metal",
            "metalcore",
            "rock",
            "punk",
            "pop",
            "jazz",
            "house",
            "techno",
            "trance",
            "disco",
            "soul",
            "ambient",
            "rap",
            "hip hop",
        ] {
            if tag.ends_with(&format!(" {family}")) {
                tags.push(family.into());
            }
        }
        match tag.as_str() {
            "nwobhm" | "deathcore" | "djent" | "metalcore" | "grindcore" => {
                tags.push("metal".into())
            }
            "hip hop music" | "trap music" => tags.push("hip hop".into()),
            _ => {}
        }
    }
    tags
}

pub fn normalize(tag: &str) -> String {
    tag.to_lowercase()
        .replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalogue_uses_exact_artist_keys_and_separates_homonyms() {
        assert!(INDEX.len() > 20_000);
        assert!(lookup(" Iron MAIDEN ").contains(&"metal".into()));
        assert!(lookup("Drake").contains(&"hip hop".into()));
        assert!(!lookup("Drake").contains(&"metal".into()));
        assert!(lookup("Metallica tribute fixture").is_empty());
    }
}
