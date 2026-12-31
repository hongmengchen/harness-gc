use super::{ExecutionReport, Scope, platform};
use crate::platform::{MetadataProvider, Native};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    time::SystemTime,
};

pub(super) fn open(scope: &Scope) -> io::Result<File> {
    let base = scope
        .local_app_data
        .clone()
        .unwrap_or_else(|| scope.home.join(".local/share"));
    let folder = base.join("hmck/harness-gc");
    if !folder.is_absolute() {
        return Err(io::Error::other("audit path is relative"));
    }
    for parent in folder.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(parent) {
            Ok(m) if m.is_dir() && !platform::is_boundary(&m) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(parent)?,
            _ => return Err(io::Error::other("unsafe audit directory")),
        }
    }
    let path = folder.join("audit.jsonl");
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(&path)?;
    if !platform::normal_path(&path)? || Native.inspect(&path)?.links != 1 {
        return Err(io::Error::other("unsafe audit log"));
    }
    Ok(file)
}

pub(super) fn append(log: &mut File, report: &ExecutionReport, index: usize) -> io::Result<()> {
    let item = &report.items[index];
    let line = ExecutionReport {
        schema_version: report.schema_version,
        dry_run: false,
        timestamp: humantime::format_rfc3339(SystemTime::now()).to_string(),
        complete: true,
        estimated_bytes: item.estimated_bytes,
        items: vec![item.clone()],
        recommendations: report.recommendations.clone(),
        issues: vec![],
    };
    let mut bytes = serde_json::to_vec(&line)?;
    bytes.push(b'\n');
    log.write_all(&bytes)?;
    log.sync_data()
}
