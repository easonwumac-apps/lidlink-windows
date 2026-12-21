use std::path::PathBuf;

use windows::core::w;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    SIGDN_FILESYSPATH,
};

use crate::winfs::com_thread;

/// Opens the system's file chooser on this PC (the phone is watching the screen); the picked files, empty when cancelled.
pub fn pick_files() -> Vec<PathBuf> {
    com_thread(|| -> windows::core::Result<Vec<PathBuf>> {
        unsafe {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST)?;
            dialog.SetOkButtonLabel(w!("Send to Phone"))?;
            dialog.Show(None)?;
            let items = dialog.GetResults()?;
            let mut picked = Vec::new();
            for i in 0..items.GetCount()? {
                let name = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                picked.push(PathBuf::from(name.to_string()?));
                CoTaskMemFree(Some(name.0 as *const _));
            }
            Ok(picked)
        }
    })
    .and_then(Result::ok)
    .unwrap_or_default()
}
