//! A line-oriented download archive and a SHA-256-addressed store for completed files.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use sha2::{Digest, Sha256};

use super::{copy_to, scratch_file, web_url};

#[derive(Debug)]
pub struct Archive {
    path: PathBuf,
    entries: HashSet<String>,
}

impl Archive {
    /// Opens an existing archive, or starts with an empty one if it doesn't exist yet.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let entries = match fs::read_to_string(&path) {
            Ok(text) => text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashSet::new(),
            Err(error) => return Err(error),
        };
        Ok(Self { path, entries })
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
        let mut latest = Self::open(&self.path)?;
        if !latest.entries.insert(entry.clone()) {
            self.entries = latest.entries;
            return Ok(false);
        }
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        let mut line = String::new();
        let len = file.metadata()?.len();
        if len > 0 {
            use std::io::{Seek, SeekFrom};
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                line.push('\n');
            }
        }
        line.push_str(&entry);
        line.push('\n');
        file.write_all(line.as_bytes())?;
        self.entries = latest.entries;
        Ok(true)
    }

    pub fn record_url(&mut self, url: &str) -> io::Result<bool> {
        web_url(url).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        self.record("url", &normalize_url(url))
    }
}

pub fn normalize_url(raw: &str) -> String {
    let Ok(mut url) = web_url(raw) else {
        return raw.trim().into();
    };
    // URL already canonicalizes the host, including ASCII case and IDNs.
    url.set_fragment(None);
    let mut query: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| {
            let key = key.to_ascii_lowercase();
            !key.starts_with("utm_")
                && !matches!(key.as_str(), "si" | "pp" | "feature" | "fbclid" | "igshid")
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
    StoredNew,
    HardlinkedExisting,
    AlreadyLinked,
}

/// A store entry and its duplicates share an inode where the filesystem supports links.
/// Recheck the stored hash because editing a delivered hardlink also edits the store entry.
pub fn deduplicate_file(store_root: &Path, dest: &Path) -> io::Result<DedupOutcome> {
    if !fs::symlink_metadata(dest)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let digest = sha256_file(dest)?;
    static STORE: Mutex<()> = Mutex::new(());
    let _store = STORE.lock().unwrap();
    fs::create_dir_all(store_root)?;
    let stored = store_root.join(&digest);
    match fs::symlink_metadata(&stored) {
        Ok(metadata) if metadata.is_file() => {
            if same_file(&stored, dest)? {
                return Ok(DedupOutcome::AlreadyLinked);
            }
            if sha256_file(&stored)? == digest {
                replace_with_link(&stored, dest)?;
                return Ok(DedupOutcome::HardlinkedExisting);
            }
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid content store entry",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    match replace_with_link(dest, &stored) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::CrossesDevices | io::ErrorKind::Unsupported
            ) =>
        {
            let (staging, file) = scratch_file(store_root)?;
            let result = copy_to(dest, file).and_then(|()| fs::rename(&staging, &stored));
            if result.is_err() {
                let _ = fs::remove_file(staging);
            }
            result?;
        }
        Err(error) => return Err(error),
    }
    Ok(DedupOutcome::StoredNew)
}

fn replace_with_link(source: &Path, dest: &Path) -> io::Result<()> {
    let dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let (link, file) = scratch_file(dir)?;
    drop(file);
    fs::remove_file(&link)?;
    fs::hard_link(source, &link)?;
    let result = fs::rename(&link, dest);
    if result.is_err() {
        let _ = fs::remove_file(link);
    }
    result
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (fs::metadata(a)?, fs::metadata(b)?);
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

#[cfg(windows)]
fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    use std::{
        mem::MaybeUninit,
        os::windows::io::{AsRawHandle, RawHandle},
    };

    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        times: [u32; 6],
        volume_serial: u32,
        size: [u32; 2],
        link_count: u32,
        index: [u32; 2],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: RawHandle, info: *mut FileInformation) -> i32;
    }

    fn identity(path: &Path) -> io::Result<(u32, [u32; 2])> {
        let file = File::open(path)?;
        let mut info = MaybeUninit::<FileInformation>::uninit();
        // The handle stays open for the call. Windows initializes the struct on success.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        Ok((info.volume_serial, info.index))
    }
    Ok(identity(a)? == identity(b)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tracking_and_preserves_values() {
        assert_eq!(
            normalize_url(
                "HTTPS://EXAMPLE.COM:443/watch?x=b&feature=share&x=a&v=one%2Btwo&UTM_Source=abc#start"
            ),
            "https://example.com/watch?v=one%2Btwo&x=a&x=b"
        );
        assert_eq!(
            normalize_url("https://example.com/?si=abc&fbclid=x&igshid=y&pp=z"),
            "https://example.com/"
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
        assert!(second.contains_url("https://example.com/?si=abc&id=1"));
        assert!(second.record("vimeo", "1234").unwrap());
        assert!(Archive::open(path).unwrap().contains("vimeo", "1234"));
        assert!(second.record("bad\nline", "x").is_err());
    }

    #[test]
    fn hardlinks_duplicates_and_repairs_modified_store_entries() {
        let dir = super::super::tests::TestDir::new();
        let store = dir.0.join("store");
        let a = dir.0.join("a");
        let b = dir.0.join("b");
        let c = dir.0.join("c");
        for path in [&a, &b, &c] {
            fs::write(path, b"abc").unwrap();
        }
        let digest = sha256_file(&a).unwrap();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            deduplicate_file(&store, &a).unwrap(),
            DedupOutcome::StoredNew
        );
        assert_eq!(
            deduplicate_file(&store, &b).unwrap(),
            DedupOutcome::HardlinkedExisting
        );
        assert!(same_file(&a, &b).unwrap());
        assert_eq!(
            deduplicate_file(&store, &b).unwrap(),
            DedupOutcome::AlreadyLinked
        );
        fs::write(&a, b"edited").unwrap();
        assert_eq!(
            deduplicate_file(&store, &c).unwrap(),
            DedupOutcome::StoredNew
        );
        assert!(same_file(&c, &store.join(digest)).unwrap());
        assert_eq!(fs::read(&b).unwrap(), b"edited");
    }
}
