//! The sync group as a Loro document (MS-530), beside and then instead of iroh-docs
//! (`peer_sync.rs`, MS-527).
//!
//! The document holds one flat map, `entries`, with the same entries as the iroh-docs group: its
//! keys are the group's keys (`v1/setting/…`, `v1/tag/…`) and the device that wrote the value,
//! joined by [`SEPARATOR`]; its values the entry's JSON as bytes. Each device writes only its own
//! keys, so no two devices ever write the same Loro key and merging never drops a write: like
//! iroh-docs' authors, a key of the group holds one value per device that wrote it, and readers
//! take the one with the latest `at` (`peer_sync.rs`). Nested maps per key would not do: two
//! devices creating the same child map at once keep only one of them.
//!
//! Devices sync by exchanging their versions ([`LoroGroup::version`]) and then what the other
//! lacks ([`LoroGroup::updates_since`], [`LoroGroup::import`]). Each device edits under a Loro
//! peer id derived from its endpoint key ([`peer_id`]), stable across restarts and distinct per
//! device. The document lives in `peer-sync/loro/<namespace>.loro`, a full snapshot replaced
//! whole on [`LoroGroup::save`].
use std::path::{Path, PathBuf};

use loro::{ExportMode, LoroDoc, LoroValue, ValueOrContainer, VersionVector};

/// Joins a group key and the endpoint id of the device that wrote it. Group keys never hold it.
pub(crate) const SEPARATOR: char = '\u{1f}';
const ENTRIES: &str = "entries";
/// The folder in `peer-sync/`.
pub(crate) const FOLDER: &str = "loro";

/// One device's value for one key of the group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub key: String,
    /// Endpoint id (hex) of the device that wrote it.
    pub author: String,
    pub value: Vec<u8>,
}

/// What failed, for `peer_sync.rs` to report.
type Result<T, E = String> = std::result::Result<T, E>;

fn loro_error(error: impl std::fmt::Display) -> String {
    format!("Device sync store: {error}")
}

/// Loro peer id of the device with endpoint key `endpoint_id` (32 bytes): its first eight bytes.
pub(crate) fn peer_id(endpoint_id: &[u8; 32]) -> u64 {
    u64::from_le_bytes(endpoint_id[..8].try_into().expect("eight bytes"))
}

/// One group's document, open in this process.
pub(crate) struct LoroGroup {
    doc: LoroDoc,
    directory: PathBuf,
    path: PathBuf,
}

impl LoroGroup {
    /// Opens group `namespace`'s document in `peer_sync_directory/loro`, empty the first time,
    /// editing as `peer`.
    pub fn open(peer_sync_directory: &Path, namespace: &str, peer: u64) -> Result<Self> {
        let directory = peer_sync_directory.join(FOLDER);
        let path = directory.join(format!("{namespace}.loro"));
        let doc = match std::fs::read(&path) {
            Ok(bytes) => LoroDoc::from_snapshot(&bytes).map_err(loro_error)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => LoroDoc::new(),
            Err(error) => return Err(loro_error(error)),
        };
        doc.set_peer_id(peer).map_err(loro_error)?;
        Ok(Self { doc, directory, path })
    }

    /// Whether group `namespace` has a document in `peer_sync_directory` yet.
    pub fn exists(peer_sync_directory: &Path, namespace: &str) -> bool {
        peer_sync_directory.join(FOLDER).join(format!("{namespace}.loro")).is_file()
    }

    /// Records `value` as `author`'s for `key`. Only this device's own author writes.
    pub fn put(&self, key: &str, author: &str, value: &[u8]) -> Result<()> {
        debug_assert!(!key.contains(SEPARATOR) && !author.contains(SEPARATOR));
        let entries = self.doc.get_map(ENTRIES);
        entries.insert(&format!("{key}{SEPARATOR}{author}"), LoroValue::Binary(value.to_vec().into())).map_err(loro_error)?;
        self.doc.commit();
        Ok(())
    }

    /// Records many entries in one commit: the first copy of a group's iroh-docs entries
    /// (`peer_sync.rs`, MS-530), each under the author that wrote it there.
    pub fn put_many(&self, entries: &[Entry]) -> Result<()> {
        let map = self.doc.get_map(ENTRIES);
        for entry in entries {
            let key = format!("{}{SEPARATOR}{}", entry.key, entry.author);
            map.insert(&key, LoroValue::Binary(entry.value.clone().into())).map_err(loro_error)?;
        }
        self.doc.commit();
        Ok(())
    }

    /// `author`'s value for `key`, if it wrote one.
    pub fn get(&self, key: &str, author: &str) -> Option<Vec<u8>> {
        match self.doc.get_map(ENTRIES).get(&format!("{key}{SEPARATOR}{author}"))? {
            ValueOrContainer::Value(LoroValue::Binary(bytes)) => Some(bytes.to_vec()),
            _ => None,
        }
    }

    /// Every entry whose key starts with `prefix`, by key and then author.
    pub fn entries(&self, prefix: &str) -> Vec<Entry> {
        let mut found = Vec::new();
        self.doc.get_map(ENTRIES).for_each(|composite, value| {
            let Some((key, author)) = composite.split_once(SEPARATOR) else { return };
            if !key.starts_with(prefix) {
                return;
            }
            if let ValueOrContainer::Value(LoroValue::Binary(bytes)) = value {
                found.push(Entry { key: key.to_string(), author: author.to_string(), value: bytes.to_vec() });
            }
        });
        found.sort_by(|a, b| (&a.key, &a.author).cmp(&(&b.key, &b.author)));
        found
    }

    /// This replica's version, for another device to send what it lacks.
    pub fn version(&self) -> VersionVector {
        self.doc.oplog_vv()
    }

    /// Everything this replica holds that a replica at `theirs` lacks; empty when it lacks nothing.
    pub fn updates_since(&self, theirs: &VersionVector) -> Result<Vec<u8>> {
        if self.doc.oplog_vv().partial_cmp(theirs).is_some_and(|order| order.is_le()) {
            return Ok(Vec::new());
        }
        self.doc.export(ExportMode::updates(theirs)).map_err(loro_error)
    }

    /// Takes in updates from another replica; true when they brought anything new.
    pub fn import(&self, updates: &[u8]) -> Result<bool> {
        if updates.is_empty() {
            return Ok(false);
        }
        let before = self.doc.oplog_vv();
        self.doc.import(updates).map_err(loro_error)?;
        Ok(self.doc.oplog_vv() != before)
    }

    /// Writes the document to its file, replacing it whole.
    pub fn save(&self) -> Result<()> {
        let snapshot = self.doc.export(ExportMode::Snapshot).map_err(loro_error)?;
        crate::files::replace(&self.directory, &self.path, &snapshot).map_err(loro_error)
    }

    /// Deletes group `namespace`'s document from `peer_sync_directory`.
    pub fn remove(peer_sync_directory: &Path, namespace: &str) -> Result<()> {
        match std::fs::remove_file(peer_sync_directory.join(FOLDER).join(format!("{namespace}.loro"))) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(loro_error(error)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OAuthConfig;
    use crate::testkit::config;

    const GROUP: &str = "997b86bfdc1623c762df08456a2d02f053e50ea16d4a0ab3177af06eae4a74cc";

    fn group(directory: &Path, peer: u64) -> LoroGroup {
        LoroGroup::open(directory, GROUP, peer).unwrap()
    }

    /// Syncs `a` and `b` both ways, as two devices that meet do.
    fn meet(a: &LoroGroup, b: &LoroGroup) {
        let to_b = a.updates_since(&b.version()).unwrap();
        let to_a = b.updates_since(&a.version()).unwrap();
        b.import(&to_b).unwrap();
        a.import(&to_a).unwrap();
    }

    #[test]
    fn two_devices_editing_offline_keep_every_write_once_they_meet() {
        let (dir_a, dir_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
        let (a, b) = (group(&dir_a.support_directory, 1), group(&dir_b.support_directory, 2));
        a.put("v1/setting/autoRead.days", "aa", br#"{"value":3,"at":100}"#).unwrap();
        b.put("v1/setting/autoRead.days", "bb", br#"{"value":5,"at":200}"#).unwrap();
        b.put("v1/trusted/alice@example.com", "bb", br#"{"trusted":true,"at":150}"#).unwrap();
        meet(&a, &b);

        let expected = vec![
            Entry { key: "v1/setting/autoRead.days".into(), author: "aa".into(), value: br#"{"value":3,"at":100}"#.to_vec() },
            Entry { key: "v1/setting/autoRead.days".into(), author: "bb".into(), value: br#"{"value":5,"at":200}"#.to_vec() },
        ];
        assert_eq!(a.entries("v1/setting/"), expected);
        assert_eq!(b.entries("v1/setting/"), expected);
        assert_eq!(a.entries("v1/").len(), 3);
        assert_eq!(a.get("v1/trusted/alice@example.com", "bb").as_deref(), Some(&br#"{"trusted":true,"at":150}"#[..]));

        // Nothing left to send once both hold the same.
        assert!(a.updates_since(&b.version()).unwrap().is_empty());
        let everything = a.updates_since(&VersionVector::default()).unwrap();
        assert!(!everything.is_empty());
        assert!(!b.import(&everything).unwrap(), "re-importing what it holds changes nothing");
    }

    #[test]
    fn a_device_overwriting_its_value_replaces_it_everywhere() {
        let (dir_a, dir_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
        let (a, b) = (group(&dir_a.support_directory, 1), group(&dir_b.support_directory, 2));
        a.put("v1/cloud", "aa", br#"{"enabled":true,"at":1}"#).unwrap();
        meet(&a, &b);
        a.put("v1/cloud", "aa", br#"{"enabled":false,"at":2}"#).unwrap();
        meet(&a, &b);
        assert_eq!(b.entries("v1/cloud"), vec![Entry { key: "v1/cloud".into(), author: "aa".into(), value: br#"{"enabled":false,"at":2}"#.to_vec() }]);
    }

    #[test]
    fn a_saved_document_reopens_as_it_was_and_keeps_syncing() {
        let (dir_a, dir_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
        let (path_a, path_b) = (dir_a.support_directory.as_path(), dir_b.support_directory.as_path());
        let a = group(path_a, 1);
        a.put("v1/tag/abc", "aa", br#"{"at":1}"#).unwrap();
        a.save().unwrap();
        assert!(LoroGroup::exists(path_a, GROUP));
        drop(a);

        let a = group(path_a, 1);
        assert_eq!(a.entries("v1/tag/").len(), 1);
        a.put("v1/tag/def", "aa", br#"{"at":2}"#).unwrap();
        let b = group(path_b, 2);
        meet(&a, &b);
        assert_eq!(b.entries("v1/tag/").iter().map(|entry| entry.key.as_str()).collect::<Vec<_>>(), ["v1/tag/abc", "v1/tag/def"]);

        LoroGroup::remove(path_a, GROUP).unwrap();
        assert!(!LoroGroup::exists(path_a, GROUP));
    }
}
