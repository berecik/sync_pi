//! Chart tiles out of MBTiles files (SQLite: a `metadata` table and
//! `tiles(zoom_level, tile_column, tile_row, tile_data)` with rows counted
//! from the south). Served under `/tiles/<set>/<z>/<x>/<y>` with `y` counted
//! from the north, as web maps do.
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

struct Set {
    name: String,
    db: Connection,
    info: Value,
}

#[derive(Default)]
pub struct Tiles {
    sets: Vec<Set>,
}

fn open(path: &Path, name: String) -> rusqlite::Result<Set> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let meta = |key: &str| db.query_row("SELECT value FROM metadata WHERE name = ?1", [key], |row| row.get::<_, String>(0)).ok();
    let (low, high): (Option<u32>, Option<u32>) =
        db.query_row("SELECT min(zoom_level), max(zoom_level) FROM tiles", [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let number = |key: &str, measured: Option<u32>| meta(key).and_then(|v| v.parse().ok()).or(measured).unwrap_or(0);
    let bounds: Vec<f64> = meta("bounds").map(|b| b.split(',').filter_map(|v| v.trim().parse().ok()).collect()).unwrap_or_default();
    let info = json!({
        "name": name,
        "title": meta("name").unwrap_or_else(|| name.clone()),
        "format": meta("format").unwrap_or_else(|| "png".into()),
        "minzoom": number("minzoom", low),
        "maxzoom": number("maxzoom", high),
        "bounds": if bounds.len() == 4 { json!(bounds) } else { Value::Null },
    });
    Ok(Set { name, db, info })
}

impl Tiles {
    /// Files that cannot be read as MBTiles are left out.
    pub fn open(paths: &[PathBuf]) -> Tiles {
        let mut sets: Vec<Set> = Vec::new();
        for path in paths {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            // The name is part of an address: keep it plain, and unique.
            let plain: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
            let mut name = if plain.is_empty() { "chart".to_string() } else { plain };
            while sets.iter().any(|set| set.name == name) {
                name.push('_');
            }
            if let Ok(set) = open(path, name) {
                sets.push(set);
            }
        }
        Tiles { sets }
    }

    pub fn len(&self) -> usize {
        self.sets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// The list of sets, as `/tiles` and the `hello` message give it.
    pub fn index(&self) -> Value {
        self.sets.iter().map(|set| set.info.clone()).collect()
    }

    /// `address`: `<set>/<z>/<x>/<y>` with an optional extension. Returns
    /// the content type and the tile.
    pub fn get(&self, address: &str) -> Option<(&'static str, Vec<u8>)> {
        let mut parts = address.split('/');
        let (name, z, x, y) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let set = self.sets.iter().find(|set| set.name == name)?;
        let z: u32 = z.parse().ok().filter(|z| *z <= 24)?;
        let x: u32 = x.parse().ok()?;
        let y: u32 = y.split('.').next()?.parse().ok()?;
        let row = (1u32 << z).checked_sub(1)?.checked_sub(y)?;
        let tile: Vec<u8> = set
            .db
            .query_row("SELECT tile_data FROM tiles WHERE zoom_level = ?1 AND tile_column = ?2 AND tile_row = ?3", [z, x, row], |r| r.get(0))
            .ok()?;
        let kind = match tile.as_slice() {
            [0x89, b'P', b'N', b'G', ..] => "image/png",
            [0xff, 0xd8, ..] => "image/jpeg",
            [b'R', b'I', b'F', b'F', ..] => "image/webp",
            _ => "application/octet-stream",
        };
        Some((kind, tile))
    }
}
