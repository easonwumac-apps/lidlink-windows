//! The Win32 calls the crate needs: NTFS file ids, known folders, free space, Recycle Bin, the download mark.

use std::ffi::{c_void, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::core::{Error, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, GetDiskFreeSpaceExW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, OpenFileById,
    ExtendedFileIdType, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_128, FILE_ID_DESCRIPTOR,
    FILE_ID_DESCRIPTOR_0, FILE_ID_INFO, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName, SHGetKnownFolderPath, FOFX_RECYCLEONDELETE,
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, KF_FLAG_DEFAULT,
};

pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_REPARSE: u32 = 0x400;

pub fn io_err(e: Error) -> io::Error {
    let code = e.code().0 as u32;
    if code >> 16 == 0x8007 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(e)
    }
}

/// Paths the Win32 file calls would cut at MAX_PATH get the `\\?\` form (std does the same for its own calls).
fn wide(path: &Path) -> Vec<u16> {
    let mut text = path.as_os_str().to_os_string();
    let s = path.to_string_lossy();
    if s.len() > 240 && !s.starts_with(r"\\?\") {
        text = match s.strip_prefix(r"\\") {
            Some(unc) => OsString::from(format!(r"\\?\UNC\{unc}")),
            None => OsString::from(format!(r"\\?\{s}")),
        };
    }
    text.encode_wide().chain(Some(0)).collect()
}

pub fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

pub fn attributes(path: &Path) -> Option<u32> {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| m.file_attributes())
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_attrs(path: &Path) -> io::Result<Handle> {
    let name = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(io_err)?;
    Ok(Handle(handle))
}

fn id_of(handle: &Handle) -> io::Result<(u64, u128)> {
    let mut info = FILE_ID_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            handle.0,
            FileIdInfo,
            &mut info as *mut _ as *mut c_void,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(io_err)?;
    Ok((info.VolumeSerialNumber, u128::from_le_bytes(info.FileId.Identifier)))
}

/// The NTFS (or ReFS) file id as "volume.file" in hex: it stays the same through renames and moves.
pub fn file_id(path: &Path) -> io::Result<String> {
    let (volume, file) = id_of(&open_attrs(path)?)?;
    Ok(format!("{volume:x}.{file:x}"))
}

pub fn parse_id(id: &str) -> Option<(u64, u128)> {
    let (volume, file) = id.split_once('.')?;
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !hex(volume) || !hex(file) {
        return None;
    }
    Some((u64::from_str_radix(volume, 16).ok()?, u128::from_str_radix(file, 16).ok()?))
}

/// Where the file with this id is now; `hints` are folders on the volumes to look on.
pub fn path_by_id(hints: &[PathBuf], volume: u64, file: u128) -> Option<PathBuf> {
    let hint = hints.iter().filter_map(|p| open_attrs(p).ok()).find(|h| id_of(h).is_ok_and(|(v, _)| v == volume))?;
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: ExtendedFileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { ExtendedFileId: FILE_ID_128 { Identifier: file.to_le_bytes() } },
    };
    let handle = unsafe {
        OpenFileById(
            hint.0,
            &descriptor,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    }
    .ok()
    .map(Handle)?;
    let mut buffer = vec![0u16; 1024];
    loop {
        let n = unsafe { GetFinalPathNameByHandleW(handle.0, &mut buffer, FILE_NAME_NORMALIZED) } as usize;
        if n == 0 {
            return None;
        }
        if n < buffer.len() {
            return Some(strip_verbatim(Path::new(&OsString::from_wide(&buffer[..n]))));
        }
        buffer.resize(n + 1, 0);
    }
}

pub fn free_space(folder: &Path) -> i64 {
    let name = wide(folder);
    let mut free = 0u64;
    match unsafe { GetDiskFreeSpaceExW(PCWSTR(name.as_ptr()), Some(&mut free), None, None) } {
        Ok(()) => free.min(i64::MAX as u64) as i64,
        // Unknown counts as full, so a check against it refuses rather than lets anything through.
        Err(_) => 0,
    }
}

pub fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(OsString::from_wide(text.as_wide()));
        CoTaskMemFree(Some(text.0 as *const c_void));
        Some(path)
    }
}

/// Marks a file as coming from the internet (Zone 3), the Windows counterpart of the Mac's quarantine flag.
/// Best effort: file systems without streams just skip it.
pub fn mark_downloaded(path: &Path) {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
}

/// Runs shell work that needs COM on its own apartment-threaded thread.
pub fn com_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let out = work();
        CoUninitialize();
        out
    })
    .join()
    .ok()
}

/// Into the Recycle Bin; fails (rather than deleting for good) when the bin can't take the item.
pub fn recycle(path: &Path) -> io::Result<()> {
    let name = wide(path);
    com_thread(move || -> windows::core::Result<bool> {
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            operation.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOFX_RECYCLEONDELETE)?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
            operation.DeleteItem(&item, None)?;
            operation.PerformOperations()?;
            Ok(operation.GetAnyOperationsAborted()?.as_bool())
        }
    })
    .ok_or_else(|| io::Error::other("shell thread failed"))?
    .map_err(io_err)
    .and_then(|aborted| if aborted { Err(io::Error::other("not recycled")) } else { Ok(()) })
}
