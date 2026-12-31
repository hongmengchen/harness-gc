use super::*;
use std::{
    ffi::OsString,
    mem::size_of,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{Diagnostics::ToolHelp::*, LibraryLoader::*, Threading::*},
};

pub fn display_path(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    if let Some(Component::Prefix(prefix)) = components.next() {
        let base = match prefix.kind() {
            Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", drive as char)),
            Prefix::VerbatimUNC(host, share) => {
                let mut unc = OsString::from(r"\\");
                unc.push(host);
                PathBuf::from(unc).join(share)
            }
            _ => return path.components().collect(),
        };
        return base.join(
            components
                .filter(|c| !matches!(c, Component::RootDir))
                .collect::<PathBuf>(),
        );
    }
    path.into()
}

pub(crate) fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    // GetFullPathNameW strips a trailing period or space. Entries from the
    // walker already have absolute paths, so preserve their exact UTF-16 names.
    let mut units: Vec<_> = if path.is_absolute() {
        path.as_os_str().encode_wide().collect()
    } else {
        std::path::absolute(path)?
            .as_os_str()
            .encode_wide()
            .collect()
    };
    for unit in &mut units {
        if *unit == b'/' as u16 {
            *unit = std::path::MAIN_SEPARATOR as u16;
        }
    }
    if units.contains(&0) {
        return Err(io::Error::other("embedded NUL"));
    }
    let prefix: Vec<_> = r"\\?\".encode_utf16().collect();
    if !units.starts_with(&prefix) {
        if units.starts_with(&[92, 92]) {
            units.splice(..2, r"\\?\UNC\".encode_utf16());
        } else {
            units.splice(..0, prefix);
        }
    }
    units.push(0);
    Ok(units)
}
const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

// TEMP can use a DOS 8.3 alias for the same directory as LOCALAPPDATA/Temp.
pub fn long_name(path: &Path) -> io::Result<PathBuf> {
    let name = wide_path(path)?;
    let mut buffer = vec![0u16; 32768];
    // SAFETY: input is NUL terminated, output count is in UTF-16 units.
    let len = unsafe { GetLongPathNameW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) }
        as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(display_path(Path::new(&OsString::from_wide(
        &buffer[..len],
    ))))
}

pub(crate) fn open(path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
    let name = wide_path(path)?;
    // SAFETY: the NUL-terminated name is valid for the duration of CreateFileW.
    unsafe {
        let raw = CreateFileW(
            name.as_ptr(),
            access,
            share,
            null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}
pub fn identity(path: &Path) -> io::Result<FileIdentity> {
    handle_id(&open(path, 0, SHARE)?)
}
pub fn handle_id(file: &OwnedHandle) -> io::Result<FileIdentity> {
    let mut id = FILE_ID_INFO::default();
    // SAFETY: FileIdInfo receives exactly one writable FILE_ID_INFO.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(FileIdentity(id.VolumeSerialNumber, id.FileId.Identifier))
}
// FILE_STAT_BASIC_INFORMATION from winnt.h. windows-sys 0.61 does not yet
// expose this class, which returns both the link count and the full file ID.
#[repr(C)]
#[derive(Default)]
struct FileStatBasic {
    file_id: i64,
    timestamps: [i64; 4],
    allocation_size: i64,
    end_of_file: i64,
    attributes: u32,
    reparse_tag: u32,
    links: u32,
    device_type: u32,
    device_characteristics: u32,
    reserved: u32,
    volume_serial: u64,
    file_id_128: [u8; 16],
}

type QueryByName = unsafe extern "system" fn(*const u16, i32, *mut FileStatBasic, u32) -> i32;

fn query_by_name() -> Option<QueryByName> {
    static QUERY: std::sync::OnceLock<Option<QueryByName>> = std::sync::OnceLock::new();
    // SAFETY: kernel32 remains loaded for the process lifetime. Match the
    // documented GetFileInformationByName ABI, or fall back on older Windows.
    *QUERY.get_or_init(|| unsafe {
        let module = GetModuleHandleW(windows_sys::w!("kernel32.dll"));
        if module.is_null() {
            return None;
        }
        let proc = GetProcAddress(module, c"GetFileInformationByName".as_ptr().cast())?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            QueryByName,
        >(proc))
    })
}

fn stat_by_name(path: &Path) -> Option<FileFacts> {
    const FILE_STAT_BASIC_BY_NAME_INFO: i32 = 3;
    let query = query_by_name()?;
    let name = wide_path(path).ok()?;
    let mut info = FileStatBasic::default();
    // SAFETY: the input is NUL-terminated and the buffer matches the requested class.
    let ok = unsafe {
        query(
            name.as_ptr(),
            FILE_STAT_BASIC_BY_NAME_INFO,
            &mut info,
            size_of::<FileStatBasic>() as u32,
        )
    };
    if ok == 0
        || info.links == 0
        || info.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || info.reparse_tag != 0
        || (info.links > 1 && (info.volume_serial == 0 || info.file_id_128 == [0; 16]))
    {
        return None;
    }
    Some(FileFacts {
        id: (info.links > 1).then_some(FileIdentity(info.volume_serial, info.file_id_128)),
        links: info.links,
        logical: info.end_of_file.try_into().ok()?,
        allocated: info.allocation_size.try_into().ok()?,
    })
}

pub fn scan_metadata(path: &Path) -> io::Result<FileFacts> {
    stat_by_name(path).map_or_else(|| Native.inspect(path), Ok)
}

#[test]
fn scan_stat_matches_handle_for_independent_and_shared_files() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("测试.bin");
    fs::write(&file, [0u8; 10001]).unwrap();
    for links in 1..=2 {
        if links == 2 {
            fs::hard_link(&file, dir.path().join("alias")).unwrap();
        }
        let Some(actual) = stat_by_name(&file) else {
            // Older Windows and unsupported volumes use the handle path.
            assert_eq!(scan_metadata(&file).unwrap().links, links);
            continue;
        };
        let expected = Native.inspect(&file).unwrap();
        assert_eq!(actual.links, links);
        assert_eq!(actual.id, expected.id);
        assert_eq!(actual.logical, expected.logical);
        assert_eq!(actual.allocated, expected.allocated);
    }
}

impl MetadataProvider for Native {
    fn inspect(&self, path: &Path) -> io::Result<FileFacts> {
        let file = open(path, 0, SHARE)?;
        let handle = file.as_raw_handle();
        let mut standard = FILE_STANDARD_INFO::default();
        // SAFETY: each class is paired with its exact writable Win32 structure and size.
        unsafe {
            if GetFileInformationByHandleEx(
                handle,
                FileStandardInfo,
                (&raw mut standard).cast(),
                size_of::<FILE_STANDARD_INFO>() as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            if standard.Directory
                || standard.DeletePending
                || standard.NumberOfLinks == 0
                || standard.EndOfFile < 0
                || standard.AllocationSize < 0
            {
                return Err(io::Error::other("unstable file metadata"));
            }
            let id = if standard.NumberOfLinks > 1 {
                Some(handle_id(&file)?)
            } else {
                None
            };
            Ok(FileFacts {
                id,
                links: standard.NumberOfLinks,
                logical: standard.EndOfFile as u64,
                allocated: standard.AllocationSize as u64,
            })
        }
    }
}

// Only used on sentinels. Close immediately and never request DELETE or write access.
pub fn busy(path: &Path) -> io::Result<bool> {
    match open(path, GENERIC_READ, 0) {
        Ok(_) => Ok(false),
        Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => Ok(true),
        Err(e) => Err(e),
    }
}

pub fn snapshot() -> io::Result<Processes> {
    let mut result = Processes::default();
    // SAFETY: valid snapshot and process handles are wrapped immediately for CloseHandle.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snap = OwnedHandle::from_raw_handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap.as_raw_handle(), &mut entry) == 0 {
            return Err(io::Error::last_os_error());
        }
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|x| *x == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
            match name.as_str() {
                "agy_acp_server.exe" | "localharness_external.exe" => result.acp_running = true,
                "playwright.exe" | "headless_shell.exe" | "chrome-headless-shell.exe" => {
                    result.browser_running = true
                }
                "claude.exe" => result.claude_running = true,
                _ => (),
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
            if !process.is_null() {
                let handle = OwnedHandle::from_raw_handle(process);
                let mut buf = [0u16; 32768];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(handle.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len)
                    != 0
                {
                    result.images.push(key(&PathBuf::from(OsString::from_wide(
                        &buf[..len as usize],
                    ))));
                }
            }
            if Process32NextW(snap.as_raw_handle(), &mut entry) == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                    return Err(e);
                }
                break;
            }
        }
    }
    Ok(result)
}
