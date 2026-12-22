//! File transfer and the Files app service for the Windows host: files from the phone into Downloads, files to the
//! phone, the phone's view of the profile folders, and the file chooser.

mod filewire;
mod pick;
mod service;
mod transfer;
mod winfs;

#[cfg(test)]
mod testutil;

pub use filewire::FileEntry;
pub use pick::pick_files;
pub use service::FileService;
pub use transfer::{downloads_folder, send_file, send_files, FileReceiver};
