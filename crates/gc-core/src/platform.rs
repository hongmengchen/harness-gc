use std::{
    fs, io,
    path::{Path, PathBuf},
};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct FileIdentity(pub u64, pub [u8; 16]);
#[cfg(unix)]
pub fn identity(path: &Path) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    Ok(FileIdentity(m.dev(), (m.ino() as u128).to_le_bytes()))
}
pub struct FileFacts {
    pub id: Option<FileIdentity>,
    pub links: u32,
    pub logical: u64,
    pub allocated: u64,
}
pub trait MetadataProvider: Sync {
    fn inspect(&self, path: &Path) -> io::Result<FileFacts>;
}
pub struct Native;

#[cfg(unix)]
pub fn scan_metadata(path: &Path) -> io::Result<FileFacts> {
    Native.inspect(path)
}

pub fn is_boundary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

// Check the root's ancestors too: OPEN_REPARSE_POINT only protects the last component.
pub fn normal_path(path: &Path) -> io::Result<bool> {
    for p in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if p.as_os_str().is_empty() {
            continue;
        }
        if is_boundary(&fs::symlink_metadata(p)?) {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().replace('/', r"\").to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

#[derive(Default)]
pub struct Processes {
    pub images: Vec<PathBuf>,
    pub acp_running: bool,
    pub browser_running: bool,
    pub claude_running: bool,
}
impl Processes {
    pub fn active(&self, path: &Path, rule: &str) -> bool {
        let normalized = key(path);
        self.images
            .iter()
            .any(|image| image.starts_with(&normalized))
            || match rule {
                "runtime.pyinstaller" => self.acp_running,
                "runtime.playwright" => self.browser_running,
                "claude.debug" | "claude.file_history" | "claude.shell_snapshots" => {
                    self.claude_running
                }
                _ => false,
            }
    }
}

#[cfg(unix)]
impl MetadataProvider for Native {
    fn inspect(&self, path: &Path) -> io::Result<FileFacts> {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path)?;
        if !m.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        Ok(FileFacts {
            id: (m.nlink() > 1).then(|| FileIdentity(m.dev(), (m.ino() as u128).to_le_bytes())),
            links: m.nlink() as u32,
            logical: m.len(),
            allocated: m.blocks() * 512,
        })
    }
}
#[cfg(unix)]
pub fn snapshot() -> io::Result<Processes> {
    Err(io::Error::other("process probe unavailable"))
}
#[cfg(unix)]
pub fn busy(_: &Path) -> io::Result<bool> {
    Err(io::Error::other("lock probe unavailable"))
}
#[cfg(unix)]
pub fn long_name(path: &Path) -> io::Result<PathBuf> {
    Ok(path.into())
}
#[cfg(unix)]
pub fn display_path(path: &Path) -> PathBuf {
    path.to_owned()
}
