use super::*;
use image::ImageFormat;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Cursor, Read};
use std::time::UNIX_EPOCH;

const MAX_BYTES: u64 = 20 * 1024 * 1024;
const HOUR: i64 = 3600;

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true; // Includes directory junctions.
        }
    }
    meta.is_symlink()
}

// Check the opened handle before reading bytes: the cache may replace an entry after enumeration.
#[cfg(windows)]
fn opened_path(file: &File, _: &Path) -> Option<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0; 512];
    loop {
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
        } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            return Some(std::ffi::OsString::from_wide(&buf[..len]).into());
        }
        buf.resize(len + 1, 0);
    }
}
#[cfg(target_os = "linux")]
fn opened_path(file: &File, _: &Path) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}
#[cfg(not(any(windows, target_os = "linux")))]
fn opened_path(_: &File, path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok()
}

struct Entry {
    path: PathBuf,
    at: i64,
    size: u64,
}

pub(super) struct Photo {
    pub digest: String,
    pub bytes: Vec<u8>,
    pub format: ImageFormat,
    pub at: i64,
}

fn modified(meta: &fs::Metadata) -> Option<i64> {
    Some(
        meta.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs() as i64,
    )
}

impl Entry {
    fn read(&self, root: &Path) -> Option<Photo> {
        let mut file = File::open(&self.path).ok()?;
        if !opened_path(&file, &self.path)?.starts_with(root) {
            return None;
        }
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() != self.size || modified(&meta)? != self.at {
            return None;
        }
        let mut header = [0; 8];
        file.read_exact(&mut header).ok()?;
        let format = image::guess_format(&header).ok()?;
        if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.size as usize);
        bytes.extend(header);
        file.take(MAX_BYTES + 1 - 8).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 != self.size {
            return None;
        }
        Some(Photo {
            digest: format!("{:x}", Sha256::digest(&bytes)),
            bytes,
            format,
            at: self.at,
        })
    }
}

// Legacy previews and forwarded photos can have pixel-derived names instead of a byte digest.
pub(super) fn identity(root: &Path, path: &Path) -> Option<(String, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if linked(&meta) || !meta.is_file() || !(8..=MAX_BYTES).contains(&meta.len()) {
        return None;
    }
    let entry = Entry {
        path: path.to_owned(),
        at: modified(&meta)?,
        size: meta.len(),
    };
    Some((entry.read(&root.canonicalize().ok()?)?.digest, entry.size))
}

impl Photo {
    pub fn decode(&self) -> Result<image::DynamicImage> {
        image::ImageReader::with_format(Cursor::new(&self.bytes), self.format)
            .decode()
            .map_err(|_| bad("缓存图片无法解码，请刷新候选列表"))
    }
}

pub(super) struct Window {
    root: PathBuf,
    files: Vec<Entry>,
}

impl Window {
    pub fn scan(settings: &Settings, known: &Known, created: i64) -> Result<Self> {
        let configured = Path::new(
            settings.values["wecom_cache_root"]
                .as_str()
                .unwrap_or_default(),
        );
        if !configured.is_absolute()
            || !fs::symlink_metadata(configured).is_ok_and(|m| m.is_dir() && !linked(&m))
        {
            return Err(bad("请在设置中指定可读取的企业微信文件目录"));
        }
        let root = configured.canonicalize().map_err(failure)?;
        let mut dirs = vec![root.clone()];
        let mut files = Vec::new();
        while let Some(dir) = dirs.pop() {
            if !dir.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
                continue;
            }
            let children = match fs::read_dir(&dir) {
                Ok(v) => v,
                Err(e) if dir == root => return Err(failure(e)),
                Err(_) => continue,
            };
            for child in children.flatten() {
                let path = child.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if linked(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    dirs.push(path);
                } else if meta.is_file()
                    && (8..=MAX_BYTES).contains(&meta.len())
                    && let Some(at) = modified(&meta)
                {
                    files.push(Entry {
                        path,
                        at,
                        size: meta.len(),
                    });
                }
            }
        }
        let mut anchors = BTreeSet::new();
        for entry in &files {
            if (known.sizes.contains(&entry.size) || known.unknown_size)
                && let Some(photo) = entry.read(&root)
                && known.originals.contains(&photo.digest)
            {
                anchors.insert(entry.at);
            }
        }
        files.retain(|f| {
            if anchors.is_empty() {
                (created - 3 * HOUR..=created + HOUR).contains(&f.at)
            } else {
                anchors
                    .range(f.at - 3 * HOUR..=f.at + 3 * HOUR)
                    .next()
                    .is_some()
            }
        });
        files.sort_by_key(|f| std::cmp::Reverse(f.at));
        Ok(Self { root, files })
    }

    pub fn photos(&self, size: Option<u64>) -> impl Iterator<Item = Photo> + '_ {
        self.files
            .iter()
            .filter(move |f| size.is_none_or(|n| n == f.size))
            .filter_map(|f| f.read(&self.root))
    }

    pub fn selected(
        &self,
        wanted: &BTreeSet<String>,
    ) -> Result<impl Iterator<Item = Result<Photo>> + '_> {
        let mut found = BTreeMap::new();
        for (i, file) in self.files.iter().enumerate() {
            if let Some(photo) = file.read(&self.root)
                && wanted.contains(&photo.digest)
            {
                found.entry(photo.digest).or_insert(i);
                if found.len() == wanted.len() {
                    break;
                }
            }
        }
        let stale = || bad("照片已不在这张工单的候选列表中，请刷新后重选");
        if found.len() != wanted.len() {
            return Err(stale());
        }
        Ok(found.into_iter().map(move |(hash, i)| {
            self.files[i]
                .read(&self.root)
                .filter(|p| p.digest == hash)
                .ok_or_else(stale)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opened_file_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let inside = tmp.path().join("cache");
        fs::create_dir(&inside).unwrap();
        let path = tmp.path().join("photo.png");
        image::RgbImage::new(8, 8).save(&path).unwrap();
        let meta = fs::metadata(&path).unwrap();
        let entry = Entry {
            path,
            at: modified(&meta).unwrap(),
            size: meta.len(),
        };
        assert!(entry.read(&tmp.path().canonicalize().unwrap()).is_some());
        assert!(entry.read(&inside.canonicalize().unwrap()).is_none());
    }
}
