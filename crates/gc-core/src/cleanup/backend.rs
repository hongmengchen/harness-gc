use super::DisposalStrategy;
use crate::platform::{self, FileIdentity};
use std::{io, path::Path};

pub(super) fn verify(path: &Path, id: FileIdentity) -> io::Result<()> {
    if !path.is_absolute()
        || path.parent().is_none()
        || !platform::normal_path(path)?
        || platform::identity(path)? != id
    {
        return Err(io::Error::other("identity or boundary changed"));
    }
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        ffi::OsString,
        fs,
        mem::size_of,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, OwnedHandle},
        },
        path::PathBuf,
    };
    use windows_sys::Win32::Storage::FileSystem::*;

    fn attributes(handle: &OwnedHandle) -> io::Result<u32> {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: handle is live and FileAttributeTagInfo matches the writable structure.
        if unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                FileAttributeTagInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.FileAttributes)
    }

    // Pin each parent against rename and replacement until the child operation returns.
    pub(super) fn parents(path: &Path) -> io::Result<Vec<OwnedHandle>> {
        let mut pins = vec![];
        for parent in path
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            if parent.parent().is_none() {
                continue;
            }
            let handle = platform::open(
                parent,
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
            )?;
            if attributes(&handle)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other("reparse ancestor"));
            }
            pins.push(handle);
        }
        Ok(pins)
    }

    pub(super) fn remove_tree_no_follow(
        path: &Path,
        expected: Option<FileIdentity>,
        changed: &mut bool,
    ) -> io::Result<()> {
        let handle = platform::open(
            path,
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
        )?;
        let attr = attributes(&handle)?;
        let link = attr & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        if let Some(id) = expected {
            if link || platform::handle_id(&handle)? != id {
                return Err(io::Error::other("target replaced"));
            }
        }
        let directory = attr & FILE_ATTRIBUTE_DIRECTORY != 0;
        if directory && !link {
            let wide = platform::wide_path(path)?;
            let extended = PathBuf::from(OsString::from_wide(&wide[..wide.len() - 1]));
            for entry in fs::read_dir(extended)? {
                let entry = entry?;
                if entry.file_name().eq_ignore_ascii_case(".git") {
                    return Err(io::Error::other("unexpected Git marker"));
                }
                if attributes(&handle)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::Error::other("directory changed"));
                }
                remove_tree_no_follow(&entry.path(), None, changed)?;
            }
        }
        // Unlink by handle. Bypass READONLY only for an approved ordinary file;
        // changing its attributes would also change surviving pnpm hard links.
        let mut flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS;
        if !directory && !link && attr & FILE_ATTRIBUTE_READONLY != 0 {
            flags |= FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
        }
        let info = FILE_DISPOSITION_INFO_EX { Flags: flags };
        // SAFETY: the handle was opened with DELETE and OPEN_REPARSE_POINT.
        if unsafe {
            SetFileInformationByHandle(
                handle.as_raw_handle(),
                FileDispositionInfoEx,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        *changed = true;
        Ok(())
    }
}

#[cfg(windows)]
pub(super) fn dispose(
    path: &Path,
    id: FileIdentity,
    strategy: DisposalStrategy,
    changed: &mut bool,
) -> io::Result<()> {
    let _pins = windows::parents(path)?;
    verify(path, id)?;
    match strategy {
        DisposalStrategy::Trash => trash::delete(path).map_err(io::Error::other)?,
        DisposalStrategy::Permanent => windows::remove_tree_no_follow(path, Some(id), changed)?,
    }
    *changed = true;
    if !std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(io::Error::other("removal not confirmed"));
    }
    Ok(())
}
#[cfg(not(windows))]
pub(super) fn dispose(
    _: &Path,
    _: FileIdentity,
    _: DisposalStrategy,
    _: &mut bool,
) -> io::Result<()> {
    Err(io::Error::other("cleanup requires Windows"))
}
