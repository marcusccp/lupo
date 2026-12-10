//! A line-oriented download archive and a SHA-256-addressed store for completed files.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Mutex, Once},
    time::SystemTime,
};

use sha2::{Digest, Sha256};

use super::{Scratch, connector::host_allowed_str, web_url};

#[derive(Debug)]
pub struct Archive {
    path: PathBuf,
    entries: HashSet<String>,
    synced_len: u64,
    synced_modified: Option<SystemTime>,
    #[cfg(unix)]
    synced_inode: Option<(u64, u64)>,
    ends_with_newline: bool,
}

#[cfg(unix)]
fn file_inode(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_inode(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

impl Archive {
    /// Opens an existing archive, or starts with an empty one if it doesn't exist yet.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let (entries, synced_len, synced_modified, synced_inode, ends_with_newline) =
            match File::open(&path) {
                Ok(mut file) => {
                    let meta = file.metadata()?;
                    let mut text = String::new();
                    file.read_to_string(&mut text)?;
                    let entries = text
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let ends_with_newline = text.is_empty() || text.ends_with('\n');
                    (
                        entries,
                        text.len() as u64,
                        meta.modified().ok(),
                        file_inode(&meta),
                        ends_with_newline,
                    )
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    (HashSet::new(), 0, None, None, true)
                }
                Err(error) => return Err(error),
            };
        Ok(Self {
            path,
            entries,
            synced_len,
            synced_modified,
            #[cfg(unix)]
            synced_inode,
            ends_with_newline,
        })
    }

    fn sync_tail(&mut self) -> io::Result<()> {
        let meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.entries.clear();
                self.synced_len = 0;
                self.synced_modified = None;
                #[cfg(unix)]
                {
                    self.synced_inode = None;
                }
                self.ends_with_newline = true;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let len = meta.len();
        let modified = meta.modified().ok();
        let inode = file_inode(&meta);
        #[cfg(unix)]
        let same_identity = self.synced_inode.is_some() && inode == self.synced_inode;
        #[cfg(not(unix))]
        let same_identity = self.synced_len > 0;

        if len == self.synced_len && modified == self.synced_modified && same_identity {
            return Ok(());
        }
        if len > self.synced_len && same_identity {
            let mut file = File::open(&self.path)?;
            let file_meta = file.metadata()?;
            if file_inode(&file_meta) == inode {
                file.seek(SeekFrom::Start(self.synced_len))?;
                let mut tail = String::new();
                file.read_to_string(&mut tail)?;
                for line in tail.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    self.entries.insert(line.to_owned());
                }
                if !tail.is_empty() {
                    self.ends_with_newline = tail.ends_with('\n');
                }
                self.synced_len += tail.len() as u64;
                self.synced_modified = file_meta.modified().ok();
                return Ok(());
            }
        }
        *self = Self::open(&self.path)?;
        Ok(())
    }

    pub fn contains(&self, extractor: &str, id: &str) -> bool {
        self.entries.contains(&format!("{extractor} {id}"))
    }

    pub fn contains_url(&self, url: &str) -> bool {
        self.contains("url", &normalize_url(url))
    }

    pub fn record(&mut self, extractor: &str, id: &str) -> io::Result<bool> {
        if extractor.is_empty()
            || id.is_empty()
            || [extractor, id]
                .iter()
                .any(|s| s.chars().any(|c| c.is_control() || c.is_whitespace()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid archive entry",
            ));
        }
        static WRITES: Mutex<()> = Mutex::new(());
        let _write = WRITES.lock().unwrap();
        let entry = format!("{extractor} {id}");
        self.sync_tail()?;
        if self.entries.contains(&entry) {
            return Ok(false);
        }
        if self.synced_modified.is_none()
            && let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        let len = file.metadata()?.len();
        let mut line = String::with_capacity(entry.len() + 2);
        if len > 0 {
            if len == self.synced_len && self.synced_modified.is_some() {
                if !self.ends_with_newline {
                    line.push('\n');
                }
            } else {
                file.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                file.read_exact(&mut last)?;
                if last[0] != b'\n' {
                    line.push('\n');
                }
            }
        }
        line.push_str(&entry);
        line.push('\n');
        file.write_all(line.as_bytes())?;
        self.entries.insert(entry);
        self.ends_with_newline = true;
        if let Ok(meta) = file.metadata() {
            self.synced_len = meta.len();
            self.synced_modified = meta.modified().ok();
            #[cfg(unix)]
            {
                self.synced_inode = file_inode(&meta);
            }
        }
        Ok(true)
    }

    pub fn record_url(&mut self, url: &str) -> io::Result<bool> {
        web_url(url).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        self.record("url", &normalize_url(url))
    }
}

/// Share-tracking parameters, dropped only on the sites that add them: elsewhere a parameter
/// called "si" or "feature" can pick the page.
const SITE_TRACKING: [(&str, &[&str]); 4] = [
    ("youtube.com", &["si", "pp", "feature"]),
    ("youtu.be", &["si", "feature"]),
    ("spotify.com", &["si"]),
    ("instagram.com", &["igshid"]),
];

pub fn normalize_url(raw: &str) -> String {
    let Ok(mut url) = web_url(raw) else {
        return raw.trim().into();
    };
    // URL already canonicalizes the host, including ASCII case and IDNs.
    // "#/video/1" and "#!/video/1" are pages of a single-page app; other fragments are a spot on one page
    if !url.fragment().is_some_and(|f| f.starts_with('/') || f.starts_with('!')) {
        url.set_fragment(None);
    }
    let host = url.host_str().unwrap_or_default().to_owned();
    let tracking: Vec<&str> = SITE_TRACKING
        .iter()
        .filter(|(site, _)| host_allowed_str(&host, &[site]))
        .flat_map(|(_, keys)| keys.iter().copied())
        .collect();
    let mut query: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| {
            let key = key.to_ascii_lowercase();
            !key.starts_with("utm_") && key != "fbclid" && !tracking.contains(&key.as_str())
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    query.sort();
    url.set_query(None);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    url.into()
}

pub fn archive_path() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("archive.txt"))
}

pub fn content_store_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("content-store"))
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(hex::encode(digest.finalize()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupOutcome {
    /// First file with this content: remembered for later downloads
    StoredNew,
    /// Replaced with a copy of the earlier identical file
    ClonedExisting,
    /// This file is the one already remembered
    AlreadyStored,
}

/// Finished downloads by content. `<sha256>.ref` holds the path of one delivered file with that
/// content, and a later identical download is replaced with a copy of it. On APFS, Btrfs and XFS
/// that copy is a clone sharing the same disk blocks; unlike a hard link, editing one file never
/// changes the other.
pub struct ContentStore {
    root: PathBuf,
}

static STORE: Mutex<()> = Mutex::new(());

impl ContentStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn dedup(&self, file: &Path) -> io::Result<DedupOutcome> {
        let invalid = |what| io::Error::new(io::ErrorKind::InvalidInput, what);
        if !fs::symlink_metadata(file)?.is_file() {
            return Err(invalid("expected a regular file"));
        }
        let path = file.to_str().ok_or_else(|| invalid("path is not UTF-8"))?;
        let digest = sha256_file(file)?;
        let _store = STORE.lock().unwrap();
        fs::create_dir_all(&self.root)?;
        let entry = self.root.join(format!("{digest}.ref"));
        if let Ok(original) = fs::read_to_string(&entry).map(PathBuf::from) {
            if original == file {
                return Ok(DedupOutcome::AlreadyStored);
            }
            // The earlier file may have been edited or replaced since: then this one is remembered
            if fs::symlink_metadata(&original).is_ok_and(|m| m.is_file())
                && sha256_file(&original).is_ok_and(|d| d == digest)
            {
                clone_over(&original, file)?;
                return Ok(DedupOutcome::ClonedExisting);
            }
        }
        let (staging, mut out) = Scratch::create(&self.root)?;
        out.write_all(path.as_bytes())?;
        fs::rename(&staging.0, &entry)?;
        Ok(DedupOutcome::StoredNew)
    }

    /// Forgets files that are gone, and removes what older versions kept here: hard links or
    /// copies named by hash, which kept using disk space after the user deleted the download.
    /// Removing a hard link here never touches the user's own link to the same data.
    pub fn gc(&self) -> io::Result<usize> {
        let _store = STORE.lock().unwrap();
        let mut removed = 0;
        for entry in fs::read_dir(&self.root)?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let stale = match name.strip_suffix(".ref") {
                Some(_) => !fs::read_to_string(entry.path()).is_ok_and(|path| Path::new(&path).is_file()),
                None => name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()),
            };
            if stale && fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Replaces `dest` with a copy of `source`, keeping `dest`'s date. The copy goes to a free name
/// first: macOS clones only onto a name that doesn't exist yet.
fn clone_over(source: &Path, dest: &Path) -> io::Result<()> {
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let modified = fs::metadata(dest)?.modified()?;
    let (staging, file) = Scratch::create(dir)?;
    drop(file);
    fs::remove_file(&staging.0)?;
    fs::copy(source, &staging.0)?;
    File::options().write(true).open(&staging.0)?.set_modified(modified)?;
    fs::rename(&staging.0, dest)
}

/// Saves the space a finished download takes when an identical one was downloaded before. The
/// store is swept on the first use each run. The download stands whatever happens here.
pub fn share_space(file: &Path) {
    static SWEPT: Once = Once::new();
    let Some(store) = content_store_dir().map(ContentStore::new) else { return };
    SWEPT.call_once(|| {
        let _ = store.gc();
    });
    let _ = store.dedup(file);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tracking_and_preserves_values() {
        assert_eq!(
            normalize_url(
                "HTTPS://WWW.YOUTUBE.COM:443/watch?x=b&feature=share&x=a&v=one%2Btwo&UTM_Source=abc#start"
            ),
            "https://www.youtube.com/watch?v=one%2Btwo&x=a&x=b"
        );
        assert_eq!(
            normalize_url("https://youtu.be/abc?si=abc&fbclid=x"),
            "https://youtu.be/abc"
        );
        // Elsewhere these can pick the page; only universal click ids go
        assert_eq!(
            normalize_url("https://example.com/?si=abc&fbclid=x&igshid=y&pp=z&feature=2"),
            "https://example.com/?feature=2&igshid=y&pp=z&si=abc"
        );
        crate::check::cases(200, |r| {
            let mut url = web_url("https://example.com/").unwrap();
            url.query_pairs_mut()
                .append_pair("z", &r.string(30))
                .append_pair("a", &r.string(30));
            let normalized = normalize_url(url.as_str());
            assert_eq!(normalize_url(&normalized), normalized);
        });
    }

    /// I-44: single-page apps keep their route in the fragment; a plain anchor is still dropped.
    #[test]
    fn keeps_app_routes_in_fragments() {
        crate::check::cases(1000, |r| {
            let id = r.below(1000);
            let other = id + 1 + r.below(1000);
            for route in ["#/video/", "#!/video/"] {
                let a = normalize_url(&format!("https://app.example/{route}{id}"));
                let b = normalize_url(&format!("https://app.example/{route}{other}"));
                assert_ne!(a, b, "{route}");
                assert_eq!(normalize_url(&a), a);
            }
            let anchor = format!("https://app.example/page?x={id}#{}", r.string(10).replace(['/', '!'], "a"));
            assert_eq!(normalize_url(&anchor), format!("https://app.example/page?x={id}"));
        });
    }

    #[test]
    fn archives_old_and_new_entries() {
        let dir = super::super::tests::TestDir::new();
        let path = dir.0.join("archive.txt");
        fs::write(&path, "youtube id-without-newline").unwrap();
        let mut first = Archive::open(&path).unwrap();
        let mut second = Archive::open(&path).unwrap();
        assert!(first.contains("youtube", "id-without-newline"));
        assert!(
            first
                .record_url("https://example.com/?id=1&utm_source=x")
                .unwrap()
        );
        assert!(!second.record_url("https://EXAMPLE.com/?id=1#foo").unwrap());
        assert!(second.contains_url("https://example.com/?utm_medium=abc&id=1"));
        assert!(second.record("vimeo", "1234").unwrap());
        assert!(Archive::open(path.clone()).unwrap().contains("vimeo", "1234"));
        assert!(second.record("bad\nline", "x").is_err());

        // External truncation / replacement resets the in-memory index cleanly
        fs::write(&path, "youtube only-remaining\n").unwrap();
        assert!(second.record("vimeo", "1234").unwrap());
        assert!(!second.contains("youtube", "id-without-newline"));
        assert!(second.contains("youtube", "only-remaining"));
        assert!(second.contains("vimeo", "1234"));
    }

    /// I-26: a duplicate becomes a copy of the first file, never a second name for it.
    #[test]
    fn duplicates_stay_independent_and_the_store_is_swept() {
        let dir = super::super::tests::TestDir::new();
        let store = ContentStore::new(dir.0.join("store"));
        let [a, b, c] = ["a", "b", "c"].map(|n| dir.0.join(n));
        for path in [&a, &b, &c] {
            fs::write(path, b"abc").unwrap();
        }
        assert_eq!(
            sha256_file(&a).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(store.dedup(&a).unwrap(), DedupOutcome::StoredNew);
        assert_eq!(store.dedup(&a).unwrap(), DedupOutcome::AlreadyStored);
        assert_eq!(store.dedup(&b).unwrap(), DedupOutcome::ClonedExisting);
        assert_eq!(fs::read(&b).unwrap(), b"abc");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = |p: &Path| fs::metadata(p).unwrap();
            assert_ne!(meta(&a).ino(), meta(&b).ino());
            assert_eq!(meta(&b).nlink(), 1);
        }
        // Editing one copy leaves the other alone; the edited one no longer stands for "abc"
        fs::write(&a, b"edited").unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"abc");
        assert_eq!(store.dedup(&c).unwrap(), DedupOutcome::StoredNew);
        assert_eq!(fs::read(&c).unwrap(), b"abc");
        fs::write(&b, b"edited too").unwrap();
        assert_eq!(fs::read(&c).unwrap(), b"abc");
        assert_eq!(fs::read(&a).unwrap(), b"edited");

        // A deleted download is forgotten; an old hard-link entry goes without touching the file
        let legacy = dir.0.join("store").join("ab".repeat(32));
        fs::hard_link(&a, &legacy).unwrap();
        fs::remove_file(&b).unwrap();
        fs::remove_file(&c).unwrap();
        assert_eq!(store.gc().unwrap(), 2);
        assert_eq!(fs::read(&a).unwrap(), b"edited");
        assert_eq!(fs::read_dir(dir.0.join("store")).unwrap().count(), 0);
        assert_eq!(store.gc().unwrap(), 0);
    }
}
