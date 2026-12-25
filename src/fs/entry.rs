use std::path::{Path, PathBuf};

use std::time::SystemTime;

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub is_hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SortColumn {
    Name,
    Size,
    Date,
}

impl FileEntry {
    pub fn from_path(path: &Path) -> Option<Self> {
        let meta = path.metadata().ok()?;
        let name = path.file_name()?.to_string_lossy().to_string();
        let is_hidden = name.starts_with('.');

        #[cfg(windows)]
        let is_hidden = is_hidden || {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x2 != 0 // FILE_ATTRIBUTE_HIDDEN
        };

        let modified = meta.modified().ok();

        Some(Self {
            name,
            path: path.to_path_buf(),
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified,
            is_hidden,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Listing {
    pub dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub skipped: usize,
}

pub fn read_directory(dir: &Path) -> Vec<FileEntry> {
    scan_directory(dir)
        .map(|list| list.entries)
        .unwrap_or_default()
}

pub(crate) fn scan_directory(dir: &Path) -> std::io::Result<Listing> {
    // Resolve parent components in the worker. A literal ".." would otherwise
    // become part of the next Backspace target and of every child path.
    let dir = if dir.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) {
        crate::util::clean_canonicalize(dir)?
    } else {
        dir.to_owned()
    };
    let mut entries = Vec::new();
    let mut skipped = 0;
    for item in dir.read_dir()? {
        if let Some(entry) = item
            .ok()
            .and_then(|item| FileEntry::from_path(&item.path()))
        {
            entries.push(entry);
        } else {
            skipped += 1;
        }
    }
    sort_entries(&mut entries, SortColumn::Name, true);
    Ok(Listing {
        dir,
        entries,
        skipped,
    })
}

pub fn sort_entries(entries: &mut [FileEntry], column: SortColumn, ascending: bool) {
    if matches!(column, SortColumn::Name) {
        if ascending {
            entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
        } else {
            entries.sort_by_cached_key(|e| (!e.is_dir, std::cmp::Reverse(e.name.to_lowercase())));
        }
        return;
    }
    entries.sort_by(|a, b| {
        // Dirs always first
        let dir_cmp = b.is_dir.cmp(&a.is_dir);
        if dir_cmp != std::cmp::Ordering::Equal {
            return dir_cmp;
        }

        let cmp = match column {
            SortColumn::Name => unreachable!(),
            SortColumn::Size => a.size.cmp(&b.size),
            SortColumn::Date => a.modified.cmp(&b.modified),
        };

        if ascending { cmp } else { cmp.reverse() }
    });
}
