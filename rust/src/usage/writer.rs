//! Keep a short-lived append handle only while it still names this ledger.
//! A miss (including unsupported filesystems) just reopens the normal path.
use std::fs::{File, Metadata};
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt, io::AsRawHandle};
use std::path::Path;
use windows_sys::Win32::{
    Foundation::MAX_PATH,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_STANDARD_INFO, FileNameInfo,
        FileStandardInfo, GetFileAttributesExW, GetFileExInfoStandard,
        GetFileInformationByHandleEx, WIN32_FILE_ATTRIBUTE_DATA,
    },
};

// FILE_NAME_INFO is a DWORD byte count followed by a variable-length UTF-16
// name. Use a zeroed, DWORD-aligned buffer. No truncation on overflow.
type Name = [u32; 1 + MAX_PATH as usize / 2];
fn handle_name(file: &File) -> Option<Name> {
    let mut name = [0; size_of::<Name>() / size_of::<u32>()];
    // SAFETY: file stays open and the buffer size is given in bytes.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileNameInfo,
            name.as_mut_ptr().cast(),
            size_of::<Name>() as u32,
        )
    };
    (ok != 0 && name[0] > 0 && name[0] <= MAX_PATH * 2).then_some(name)
}

pub(super) struct Target {
    path: Vec<u16>,
    name: Name,
    created: u64,
}

impl Target {
    pub(super) fn capture(path: &Path, file: &File, meta: &Metadata) -> Option<Self> {
        if !path.is_absolute() || meta.creation_time() == 0 {
            return None;
        }
        // A junction can be retargeted without renaming the old open file.
        // Check ancestors once per open and never cache a redirected path.
        for parent in path.ancestors().skip(1) {
            if parent.symlink_metadata().ok()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return None;
            }
        }
        let mut path: Vec<_> = path.as_os_str().encode_wide().collect();
        if path.len() >= MAX_PATH as usize || path.contains(&0) {
            return None;
        }
        path.push(0);
        Some(Self {
            path,
            name: handle_name(file)?,
            created: meta.creation_time(),
        })
    }

    pub(super) fn current(&self, file: &File, len: u64) -> bool {
        let mut attrs = WIN32_FILE_ATTRIBUTE_DATA::default();
        let mut info = FILE_STANDARD_INFO::default();
        // SAFETY: the owned absolute path is NUL-terminated, the borrowed
        // file is open, and the output types match the two information classes.
        let ok = unsafe {
            GetFileAttributesExW(
                self.path.as_ptr(),
                GetFileExInfoStandard,
                (&raw mut attrs).cast(),
            ) != 0
                && GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileStandardInfo,
                    (&raw mut info).cast(),
                    size_of::<FILE_STANDARD_INFO>() as u32,
                ) != 0
        };
        let combine = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        let t = attrs.ftCreationTime;
        ok && !info.DeletePending && info.NumberOfLinks == 1
            && attrs.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
            && combine(t.dwHighDateTime, t.dwLowDateTime) == self.created
            && combine(attrs.nFileSizeHigh, attrs.nFileSizeLow) == len
            && u64::try_from(info.EndOfFile) == Ok(len)
            // After rotation NTFS can reuse both the length and creation time.
            && handle_name(file).as_ref() == Some(&self.name)
    }
}

#[test]
fn ordinary_file_reuses_append_handle_until_rotation() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("ledger.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&path)
        .unwrap();
    let target = Target::capture(&path, &file, &file.metadata().unwrap()).unwrap();
    for len in 1..=50 {
        file.write_all(b"x").unwrap();
        assert!(target.current(&file, len));
    }
    std::fs::rename(&path, path.with_extension("old")).unwrap();
    assert!(!target.current(&file, 50));
}
