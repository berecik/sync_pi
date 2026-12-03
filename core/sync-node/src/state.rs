//! The shared objects (waypoints, routes) as this node knows them: for every
//! guid the time of its last change and whether that change was a deletion.
//! The later change wins everywhere; deletions are kept as tombstones so that
//! a node that was away does not bring the object back.
//!
//! Object bodies are opaque here. The application produces them and applies
//! them; the store only compares their hash to notice local edits.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sync_proto::fnv1a;

/// Tombstones older than this are forgotten.
const TOMBSTONE_KEEP_MS: i64 = 90 * 24 * 3600 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: u8,
    /// Milliseconds since the epoch of the last change (1 = was there before
    /// this node first synchronised).
    pub mtime: i64,
    pub deleted: bool,
    pub temporary: bool,
    /// Hash of the body as last seen locally.
    pub sig: u64,
    /// Absent for tombstones and, after a restart, until the first scan.
    pub body: Option<Vec<u8>>,
}

#[derive(Default)]
struct Scan {
    objects: Vec<(u8, String, Vec<u8>, bool)>,
    route_points: HashSet<String>,
}

pub struct Store {
    entries: BTreeMap<String, Entry>,
    /// No state file yet: adopt what the application has without announcing
    /// it as new.
    first_run: bool,
    dirty: bool,
    path: Option<PathBuf>,
    scan: Option<Scan>,
}

impl Store {
    pub fn load(path: Option<&Path>) -> Store {
        let mut store = Store {
            entries: BTreeMap::new(),
            first_run: true,
            dirty: false,
            path: path.map(Path::to_path_buf),
            scan: None,
        };
        let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else {
            return store;
        };
        // One object per line: kind, mtime, deleted, temporary, sig, guid.
        let mut lines = text.lines();
        if lines.next() != Some("sync-state 2") {
            return store;
        }
        for line in lines {
            let mut fields = line.splitn(6, '\t');
            let parsed = (|| {
                let kind = fields.next()?.bytes().next()?;
                let mtime = fields.next()?.parse().ok()?;
                let deleted = fields.next()? == "1";
                let temporary = fields.next()? == "1";
                let sig = u64::from_str_radix(fields.next()?, 16).ok()?;
                let guid = fields.next()?.to_string();
                Some((guid, Entry { kind, mtime, deleted, temporary, sig, body: None }))
            })();
            if let Some((guid, entry)) = parsed {
                store.entries.insert(guid, entry);
            }
        }
        store.first_run = false;
        store
    }

    pub fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            self.dirty = false;
            return Ok(());
        };
        let mut text = String::from("sync-state 2\n");
        for (guid, e) in &self.entries {
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{:016x}\t{}\n",
                e.kind as char, e.mtime, e.deleted as u8, e.temporary as u8, e.sig, guid
            ));
        }
        let tmp = path.with_extension("tmp");
        std::fs::File::create(&tmp)?.write_all(text.as_bytes())?;
        std::fs::rename(&tmp, path)?;
        self.dirty = false;
        Ok(())
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn get(&self, guid: &str) -> Option<&Entry> {
        self.entries.get(guid)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Entry)> {
        self.entries.iter()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Equal on two nodes exactly when they hold the same versions.
    pub fn digest(&self) -> u64 {
        let mut digest = 0u64;
        for (guid, e) in &self.entries {
            let line = format!("{guid}|{}|{}", e.mtime, if e.deleted { 'd' } else { 'l' });
            digest ^= fnv1a(line.as_bytes());
        }
        digest
    }

    // ------------------------------------------------------ local changes

    pub fn scan_begin(&mut self) {
        self.scan = Some(Scan::default());
    }

    /// An object the application currently has.
    pub fn scan_object(&mut self, kind: u8, guid: &str, body: &[u8], temporary: bool) {
        if let Some(scan) = &mut self.scan {
            if !guid.is_empty() {
                scan.objects.push((kind, guid.to_string(), body.to_vec(), temporary));
            }
        }
    }

    /// A waypoint that now travels inside a route: if it was known on its
    /// own, that is not a deletion.
    pub fn scan_route_point(&mut self, guid: &str) {
        if let Some(scan) = &mut self.scan {
            scan.route_points.insert(guid.to_string());
        }
    }

    /// Compares the scan with what is known. Returns the guids whose change
    /// is to be announced.
    pub fn scan_end(&mut self, now: i64) -> Vec<String> {
        let Some(scan) = self.scan.take() else {
            return Vec::new();
        };
        let stamp = if self.first_run { 1 } else { now };
        let mut seen = HashSet::new();
        let mut changed = Vec::new();

        for (kind, guid, body, temporary) in scan.objects {
            let sig = fnv1a(&body);
            seen.insert(guid.clone());
            let old = self.entries.get_mut(&guid);
            if let Some(old) = old {
                if !old.deleted && old.kind == kind && old.sig == sig {
                    if old.body.is_none() {
                        old.body = Some(body); // first scan after a restart
                    }
                    continue;
                }
            }
            let mtime = match self.entries.get(&guid) {
                Some(old) if old.mtime >= stamp => old.mtime + 1,
                _ => stamp,
            };
            self.entries.insert(
                guid.clone(),
                Entry { kind, mtime, deleted: false, temporary, sig, body: Some(body) },
            );
            self.dirty = true;
            changed.push(guid);
        }

        let mut dropped = Vec::new();
        for (guid, entry) in self.entries.iter_mut() {
            if entry.deleted {
                if now - entry.mtime > TOMBSTONE_KEEP_MS {
                    dropped.push(guid.clone());
                }
                continue;
            }
            if seen.contains(guid) {
                continue;
            }
            self.dirty = true;
            if entry.kind == sync_proto::OBJ_WAYPOINT && scan.route_points.contains(guid) {
                dropped.push(guid.clone());
                continue;
            }
            entry.deleted = true;
            entry.body = None;
            entry.mtime = if entry.mtime >= now { entry.mtime + 1 } else { now };
            changed.push(guid.clone());
        }
        for guid in dropped {
            self.entries.remove(&guid);
            self.dirty = true;
        }

        let announce = if self.first_run { Vec::new() } else { changed };
        self.first_run = false;
        announce
    }

    // ----------------------------------------------------- remote changes

    /// Whether a remote version is newer than what is known.
    pub fn is_newer(&self, guid: &str, mtime: i64) -> bool {
        self.entries.get(guid).map_or(true, |known| known.mtime < mtime)
    }

    /// Records a remote change the application has carried out. `body` is the
    /// object as the application now holds it, so that the next scan does not
    /// mistake it for a local edit.
    pub fn applied(&mut self, guid: &str, kind: u8, mtime: i64, deleted: bool, temporary: bool, body: Option<Vec<u8>>) {
        let sig = body.as_deref().map_or(0, fnv1a);
        self.entries.insert(
            guid.to_string(),
            Entry { kind, mtime, deleted, temporary, sig, body: if deleted { None } else { body } },
        );
        self.dirty = true;
    }

    /// For tests and diagnostics.
    pub fn summary(&self) -> HashMap<String, (i64, bool)> {
        self.entries.iter().map(|(g, e)| (g.clone(), (e.mtime, e.deleted))).collect()
    }
}
