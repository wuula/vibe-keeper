use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use uuid::Uuid;

use crate::is_unsafe_link;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveFileCacheError {
    Io,
    Unsafe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
    #[cfg(windows)]
    attributes: u32,
    #[cfg(windows)]
    creation_time: u64,
    #[cfg(windows)]
    last_write_time: u64,
}

impl FileStamp {
    fn new(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt as _;

        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed_seconds: metadata.ctime(),
            #[cfg(unix)]
            changed_nanoseconds: metadata.ctime_nsec(),
            #[cfg(windows)]
            attributes: metadata.file_attributes(),
            #[cfg(windows)]
            creation_time: metadata.creation_time(),
            #[cfg(windows)]
            last_write_time: metadata.last_write_time(),
        }
    }
}

pub(crate) enum FileLookup<T> {
    Hit(Option<T>),
    Miss(FileStamp),
}

/// Instance-owned cache for the paths and parsed summaries of a native tool's active sessions.
///
/// Directory identities invalidate the path index when entries are added, removed or replaced.
/// Selected file identities independently invalidate parsed summaries when a transcript changes.
pub(crate) struct ActiveFileCache<T> {
    initialized: bool,
    active: HashSet<Uuid>,
    directories: Vec<(PathBuf, FileStamp)>,
    files: Vec<PathBuf>,
    summaries: HashMap<PathBuf, (FileStamp, Option<T>)>,
}

impl<T> Default for ActiveFileCache<T> {
    fn default() -> Self {
        Self {
            initialized: false,
            active: HashSet::new(),
            directories: Vec::new(),
            files: Vec::new(),
            summaries: HashMap::new(),
        }
    }
}

impl<T: Clone> ActiveFileCache<T> {
    pub(crate) fn set_empty(&mut self) {
        self.initialized = true;
        self.active.clear();
        self.directories.clear();
        self.files.clear();
        self.summaries.clear();
    }

    pub(crate) fn files_if_fresh(
        &self,
        active: &HashSet<Uuid>,
    ) -> Result<Option<Vec<PathBuf>>, ActiveFileCacheError> {
        if !self.initialized || &self.active != active {
            return Ok(None);
        }
        for (path, expected) in &self.directories {
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(ActiveFileCacheError::Io),
            };
            if is_unsafe_link(&metadata) {
                return Err(ActiveFileCacheError::Unsafe);
            }
            if !metadata.is_dir() || FileStamp::new(&metadata) != *expected {
                return Ok(None);
            }
        }
        Ok(Some(self.files.clone()))
    }

    pub(crate) fn replace_index(
        &mut self,
        active: &HashSet<Uuid>,
        directories: Vec<(PathBuf, FileStamp)>,
        files: Vec<PathBuf>,
    ) {
        self.initialized = true;
        self.active.clone_from(active);
        self.directories = directories;
        self.summaries.retain(|path, _| files.contains(path));
        self.files = files;
    }

    pub(crate) fn lookup(&self, path: &Path) -> Result<FileLookup<T>, ActiveFileCacheError> {
        let metadata = fs::symlink_metadata(path).map_err(|_| ActiveFileCacheError::Io)?;
        if is_unsafe_link(&metadata) {
            return Err(ActiveFileCacheError::Unsafe);
        }
        if !metadata.is_file() {
            return Err(ActiveFileCacheError::Io);
        }
        let stamp = FileStamp::new(&metadata);
        if let Some((cached, value)) = self.summaries.get(path)
            && cached == &stamp
        {
            return Ok(FileLookup::Hit(value.clone()));
        }
        Ok(FileLookup::Miss(stamp))
    }

    pub(crate) fn store(&mut self, path: PathBuf, stamp: FileStamp, value: Option<T>) {
        self.summaries.insert(path, (stamp, value));
    }
}

pub(crate) fn directory_stamp(path: &Path) -> Result<(PathBuf, FileStamp), ActiveFileCacheError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| ActiveFileCacheError::Io)?;
    if is_unsafe_link(&metadata) {
        return Err(ActiveFileCacheError::Unsafe);
    }
    if !metadata.is_dir() {
        return Err(ActiveFileCacheError::Io);
    }
    Ok((path.to_path_buf(), FileStamp::new(&metadata)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn cached_file_replaced_by_a_link_is_rejected_before_reuse() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let selected = directory.path().join("selected.jsonl");
        let outside = directory.path().join("outside.jsonl");
        fs::write(&selected, b"selected").expect("selected file");
        fs::write(&outside, b"outside").expect("outside file");
        let mut cache = ActiveFileCache::default();
        let FileLookup::Miss(stamp) = cache.lookup(&selected).expect("initial lookup") else {
            panic!("uncached file must miss");
        };
        cache.store(selected.clone(), stamp, Some("summary"));
        fs::remove_file(&selected).expect("remove selected file");
        symlink(&outside, &selected).expect("replace with link");

        assert!(matches!(
            cache.lookup(&selected),
            Err(ActiveFileCacheError::Unsafe)
        ));
    }
}
