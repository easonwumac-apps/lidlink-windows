//! The computer's files for the phone's Files app. Items are named by NTFS file ids,
//! which stay the same through renames and moves; "" is the shared folder that lists the exposed profile folders.
//! Nothing outside those folders, no hidden or system files, and no link that leads out is reachable.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::filewire::{pack, unpack, Failure, FileEntry, FileReply, FileRequest, Op, PART};
use crate::transfer::{is_format, is_reserved};
use crate::winfs::{self, ATTR_HIDDEN, ATTR_REPARSE, ATTR_SYSTEM};

/// Free space kept on the disk whatever the phone writes.
const SPARE: i64 = 1 << 30;
/// A folder past what one reply can carry fails plainly instead of dropping the link again and again.
const MAX_ENTRIES: usize = 20_000;
/// Swift's `Date.distantPast` in seconds since 2001-01-01.
const DISTANT_PAST: f64 = -63_114_076_800.0;

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Failure {
        match e.kind() {
            io::ErrorKind::NotFound => Failure::Missing,
            io::ErrorKind::AlreadyExists => Failure::Exists,
            io::ErrorKind::PermissionDenied => Failure::Denied,
            _ => Failure::Failed,
        }
    }
}

enum Target {
    Shared,
    Path(PathBuf),
}

pub struct FileService {
    roots: Vec<PathBuf>,
    trash: bool,
    queue: Mutex<()>,
}

impl Default for FileService {
    fn default() -> Self {
        Self::new()
    }
}

impl FileService {
    /// The profile folders the Mac's home also holds: Desktop, Documents, Downloads, Pictures, Music, Videos.
    pub fn new() -> FileService {
        use windows::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos,
        };
        let folders = [FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Music, FOLDERID_Videos];
        FileService::with_roots(folders.iter().filter_map(winfs::known_folder).collect())
    }

    /// Exactly these folders (that exist) are shared.
    pub fn with_roots(roots: Vec<PathBuf>) -> FileService {
        let mut real: Vec<PathBuf> = Vec::new();
        for root in roots {
            if let Ok(path) = fs::canonicalize(&root) {
                let path = winfs::strip_verbatim(&path);
                if path.is_dir() && !real.iter().any(|r| same_path(r, &path)) {
                    real.push(path);
                }
            }
        }
        FileService { roots: real, trash: true, queue: Mutex::new(()) }
    }

    /// A FILES frame payload in, the FILES_REPLY payload out; empty when the request is malformed (nothing is sent).
    pub fn handle(&self, request: &[u8]) -> Vec<u8> {
        let Some((request, bytes)) = unpack::<FileRequest>(request) else { return Vec::new() };
        let _serial = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut reply = FileReply { id: request.id, error: None, entries: None, entry: None };
        let mut contents = Vec::new();
        // A negative offset must not reach a seek.
        let outcome = if request.offset < 0 { Err(Failure::Denied) } else { self.run(&request, bytes, &mut reply, &mut contents) };
        if let Err(failure) = outcome {
            reply.error = Some(failure);
            contents.clear();
        }
        pack(&reply, &contents)
    }

    /// A file copied on this computer, offered to the phone by its id; None outside what the phone may read.
    pub fn offer(&self, path: &Path) -> Option<FileEntry> {
        if self.reachable(path) { self.entry(path, None, None).ok() } else { None }
    }

    fn run(&self, req: &FileRequest, bytes: &[u8], reply: &mut FileReply, contents: &mut Vec<u8>) -> Result<(), Failure> {
        let target = self.resolve(&req.item)?;
        match req.op {
            Op::Stat => reply.entry = Some(self.entry_of(&target)?),
            Op::List => {
                reply.entries = Some(match &target {
                    Target::Shared => self.roots.iter().filter_map(|r| self.entry(r, None, None).ok()).collect(),
                    Target::Path(dir) => self.list(dir)?,
                })
            }
            Op::Read => {
                let path = self.path_of(&target)?;
                let mut file = File::open(path)?;
                file.seek(SeekFrom::Start(req.offset as u64))?;
                file.take(req.length.clamp(0, PART as i64 * 4) as u64).read_to_end(contents)?;
                reply.entry = Some(self.entry(path, None, None)?);
            }
            Op::Write => self.write(&target, req, bytes, reply)?,
            Op::Folder => {
                let made = self.child(self.path_of(&target)?, req.name.as_deref().unwrap_or("")).ok_or(Failure::Denied)?;
                if exists(&made) {
                    return Err(Failure::Exists);
                }
                fs::create_dir(&made)?;
                reply.entry = Some(self.entry(&made, None, None)?);
            }
            Op::Move => {
                let to = self.path_of(&target).ok().and_then(|f| self.child(f, req.name.as_deref().unwrap_or(""))).ok_or(Failure::Denied)?;
                let from = match self.resolve(req.source.as_deref().unwrap_or("")) {
                    Ok(Target::Path(from)) if !self.is_root(&from) => from,
                    _ => return Err(Failure::Denied),
                };
                if !same_path_exact(&from, &to) {
                    // Only the case changing (a.txt to A.txt) is the same file, not a clash.
                    if !same_path(&from, &to) && exists(&to) {
                        return Err(Failure::Exists);
                    }
                    fs::rename(&from, &to)?;
                }
                reply.entry = Some(self.entry(&to, None, None)?);
            }
            Op::Delete => {
                let path = self.path_of(&target)?;
                if self.is_root(path) {
                    return Err(Failure::Denied);
                }
                if self.trash {
                    winfs::recycle(path)?;
                } else if fs::symlink_metadata(path)?.is_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
        }
        Ok(())
    }

    /// Parts go to a hidden file beside the target; the file appears or changes only with the last part.
    fn write(&self, target: &Target, req: &FileRequest, bytes: &[u8], reply: &mut FileReply) -> Result<(), Failure> {
        let file = if let Some(replace) = &req.replace {
            match self.resolve(replace)? {
                Target::Path(path) if !self.is_root(&path) && !path.is_dir() => path,
                _ => return Err(Failure::Denied),
            }
        } else {
            let made = self.child(self.path_of(target)?, req.name.as_deref().unwrap_or("")).ok_or(Failure::Denied)?;
            // A new file never replaces one of the same name (Files renames and tries again).
            if req.offset == 0 && exists(&made) {
                return Err(Failure::Exists);
            }
            made
        };
        let folder = file.parent().ok_or(Failure::Denied)?;
        let name = file.file_name().ok_or(Failure::Denied)?.to_string_lossy();
        let part = folder.join(format!(".{name}.lidlink-part"));
        // Each part follows the last: an offset past the end would make a huge sparse file the space check never saw.
        if req.offset > 0 && fs::metadata(&part).map_or(true, |m| req.offset as u64 > m.len()) {
            return Err(Failure::Failed);
        }
        if bytes.len() as i64 >= winfs::free_space(folder).saturating_sub(SPARE) {
            let _ = fs::remove_file(&part);
            return Err(Failure::Failed);
        }
        let written = (|| -> io::Result<()> {
            let mut options = OpenOptions::new();
            options.write(true);
            if req.offset == 0 {
                options.create(true).truncate(true);
            }
            let mut handle = options.open(&part)?;
            handle.seek(SeekFrom::Start(req.offset as u64))?;
            handle.write_all(bytes)
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&part);
            return Err(e.into());
        }
        if req.last {
            // A new file whose name was taken while it uploaded doesn't overwrite what is there now.
            if req.replace.is_none() && exists(&file) {
                let _ = fs::remove_file(&part);
                return Err(Failure::Exists);
            }
            if let Err(e) = fs::rename(&part, &file) {
                let _ = fs::remove_file(&part);
                return Err(e.into());
            }
            winfs::mark_downloaded(&file);
            reply.entry = Some(self.entry(&file, None, None)?);
        }
        Ok(())
    }

    fn list(&self, dir: &Path) -> Result<Vec<FileEntry>, Failure> {
        let mut names = Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            if item.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let md = item.metadata()?;
            if md.file_attributes_bits() & (ATTR_HIDDEN | ATTR_SYSTEM) == 0 {
                names.push((item.path(), md));
            }
            if names.len() > MAX_ENTRIES {
                return Err(Failure::Failed);
            }
        }
        let parent = winfs::file_id(dir)?;
        let mut entries = Vec::new();
        for (path, md) in names {
            // Only links need their destination checked: anything else sits in a folder that is already real.
            let md = if md.file_attributes_bits() & ATTR_REPARSE == 0 {
                md
            } else if self.reachable(&path) {
                match fs::metadata(&path) {
                    Ok(real) => real,
                    Err(_) => continue,
                }
            } else {
                continue;
            };
            if let Ok(entry) = self.entry(&path, Some(md), Some(parent.clone())) {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    fn entry_of(&self, target: &Target) -> io::Result<FileEntry> {
        match target {
            Target::Shared => Ok(FileEntry {
                id: String::new(),
                parent: String::new(),
                name: "Files".into(),
                folder: true,
                size: 0,
                modified: 0.0,
                created: 0.0,
            }),
            Target::Path(path) => self.entry(path, None, None),
        }
    }

    fn entry(&self, path: &Path, md: Option<Metadata>, parent: Option<String>) -> io::Result<FileEntry> {
        let md = match md {
            Some(md) => md,
            None => fs::metadata(path)?,
        };
        let parent = if self.is_root(path) {
            String::new()
        } else {
            match parent {
                Some(parent) => parent,
                None => winfs::file_id(path.parent().ok_or(io::ErrorKind::NotFound)?)?,
            }
        };
        Ok(FileEntry {
            id: winfs::file_id(path)?,
            parent,
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            folder: md.is_dir(),
            size: if md.is_dir() { 0 } else { md.len().min(i64::MAX as u64) as i64 },
            modified: swift_date(md.modified()),
            created: swift_date(md.created()),
        })
    }

    fn path_of<'a>(&self, target: &'a Target) -> Result<&'a Path, Failure> {
        match target {
            Target::Path(path) => Ok(path),
            Target::Shared => Err(Failure::Denied),
        }
    }

    /// "" is the shared folder; otherwise "volume.file", looked up by file id and checked to be inside the roots.
    fn resolve(&self, id: &str) -> Result<Target, Failure> {
        if id.is_empty() {
            return Ok(Target::Shared);
        }
        let (volume, file) = winfs::parse_id(id).ok_or(Failure::Missing)?;
        let path = winfs::path_by_id(&self.roots, volume, file).ok_or(Failure::Missing)?;
        if self.reachable(&path) { Ok(Target::Path(path)) } else { Err(Failure::Missing) }
    }

    fn is_root(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| same_path(root, path))
    }

    /// Inside and allowed both as named and where it really leads: a junction such as Documents\x to C:\Windows
    /// opens what it points to.
    fn reachable(&self, path: &Path) -> bool {
        let named = winfs::strip_verbatim(path);
        let real = match fs::canonicalize(&named) {
            Ok(real) => Some(real),
            // Not there yet (a file or folder about to be made): where its folder really is, plus its name.
            Err(_) => named.parent().zip(named.file_name()).and_then(|(dir, name)| fs::canonicalize(dir).ok().map(|d| d.join(name))),
        };
        self.allowed(&named) && real.is_some_and(|real| self.allowed(&winfs::strip_verbatim(&real)))
    }

    /// Below a root, with no dot names, hidden or system files on the way (the root itself is always fine).
    fn allowed(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| {
            let Some(below) = below(root, path) else { return false };
            let mut current = root.clone();
            below.iter().all(|part| match part {
                Component::Normal(name) => {
                    current.push(name);
                    !name.to_string_lossy().starts_with('.')
                        && winfs::attributes(&current).is_none_or(|a| a & (ATTR_HIDDEN | ATTR_SYSTEM) == 0)
                }
                _ => false,
            })
        })
    }

    fn child(&self, folder: &Path, name: &str) -> Option<PathBuf> {
        let bad = name.is_empty()
            || name.len() > 240
            || name.starts_with('.')
            || name.ends_with([' ', '.'])
            || name.chars().any(|c| c.is_control() || is_format(c) || "\\/:<>\"|?*".contains(c))
            || is_reserved(name);
        if bad {
            return None;
        }
        let path = folder.join(name);
        self.allowed(&path).then_some(path)
    }
}

trait Attributes {
    fn file_attributes_bits(&self) -> u32;
}

impl Attributes for Metadata {
    fn file_attributes_bits(&self) -> u32 {
        std::os::windows::fs::MetadataExt::file_attributes(self)
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn lower(part: Component) -> String {
    part.as_os_str().to_string_lossy().to_lowercase()
}

/// The parts of `path` below `root`, compared as Windows does (case-insensitively); None when it is not below it.
fn below<'a>(root: &Path, path: &'a Path) -> Option<Vec<Component<'a>>> {
    let mut parts = path.components();
    for want in root.components() {
        if lower(parts.next()?) != lower(want) {
            return None;
        }
    }
    Some(parts.collect())
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.components().map(lower).eq(b.components().map(lower))
}

fn same_path_exact(a: &Path, b: &Path) -> bool {
    a.components().eq(b.components())
}

fn swift_date(time: io::Result<SystemTime>) -> f64 {
    match time {
        Ok(t) => {
            let unix = match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_secs_f64(),
                Err(e) => -e.duration().as_secs_f64(),
            };
            unix - 978_307_200.0
        }
        Err(_) => DISTANT_PAST,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use serde_json::{json, Value};

    fn service(dir: &TempDir) -> FileService {
        let mut service = FileService::with_roots(vec![dir.path.clone()]);
        service.trash = false;
        service
    }

    fn call(service: &FileService, request: Value, bytes: &[u8]) -> (Value, Vec<u8>) {
        let mut request = request;
        request["id"] = json!(1);
        let reply = service.handle(&pack(&request, bytes));
        let (value, contents) = unpack::<Value>(&reply).unwrap();
        (value, contents.to_vec())
    }

    fn error(service: &FileService, request: Value) -> String {
        call(service, request, b"").0["error"].as_str().unwrap_or("none").to_string()
    }

    fn root_id(service: &FileService) -> String {
        call(service, json!({"op": "list", "item": ""}), b"").0["entries"][0]["id"].as_str().unwrap().to_string()
    }

    fn id_of(service: &FileService, folder: &str, name: &str) -> String {
        let (list, _) = call(service, json!({"op": "list", "item": folder}), b"");
        list["entries"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
    }

    fn hide(path: &Path) {
        assert!(std::process::Command::new("attrib").arg("+h").arg(path).status().unwrap().success());
    }

    #[test]
    fn shared_folder_lists_the_roots() {
        let dir = TempDir::new();
        let service = service(&dir);
        let (list, _) = call(&service, json!({"op": "list", "item": ""}), b"");
        let entries = list["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["parent"], "");
        assert_eq!(entries[0]["folder"], true);
        assert_eq!(entries[0]["name"].as_str().unwrap(), dir.path.file_name().unwrap().to_str().unwrap());
        let (stat, _) = call(&service, json!({"op": "stat", "item": ""}), b"");
        assert_eq!(stat["entry"]["id"], "");
        let root = root_id(&service);
        assert_eq!(call(&service, json!({"op": "stat", "item": root}), b"").0["entry"]["parent"], "");
        assert_eq!(error(&service, json!({"op": "delete", "item": ""})), "denied");
        assert_eq!(error(&service, json!({"op": "delete", "item": root})), "denied");
        assert_eq!(error(&service, json!({"op": "folder", "item": "", "name": "x"})), "denied");
        assert_eq!(error(&service, json!({"op": "list", "item": "garbage"})), "missing");
        assert!(service.handle(b"nope").is_empty());
    }

    #[test]
    fn list_stat_read_and_hidden_files() {
        let dir = TempDir::new();
        fs::write(dir.path.join("a.txt"), "hello world").unwrap();
        fs::create_dir(dir.path.join("sub")).unwrap();
        fs::write(dir.path.join(".dot"), "x").unwrap();
        fs::write(dir.path.join("hidden.txt"), "x").unwrap();
        hide(&dir.path.join("hidden.txt"));
        let service = service(&dir);
        let root = root_id(&service);

        let (list, _) = call(&service, json!({"op": "list", "item": root}), b"");
        let mut names: Vec<_> = list["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["a.txt", "sub"]);
        let a = id_of(&service, &root, "a.txt");
        let (stat, _) = call(&service, json!({"op": "stat", "item": a}), b"");
        assert_eq!((stat["entry"]["size"].as_i64(), stat["entry"]["parent"].as_str()), (Some(11), Some(root.as_str())));
        assert!(stat["entry"]["modified"].as_f64().unwrap() > 7.0e8);

        let (read, bytes) = call(&service, json!({"op": "read", "item": a, "offset": 6, "length": 100}), b"");
        assert_eq!(bytes, b"world");
        assert_eq!(read["entry"]["name"], "a.txt");
        assert_eq!(call(&service, json!({"op": "read", "item": a, "offset": 50, "length": 5}), b"").1, b"");
        assert_eq!(error(&service, json!({"op": "read", "item": a, "offset": -1, "length": 5})), "denied");

        let hidden = winfs::file_id(&dir.path.join("hidden.txt")).unwrap();
        assert_eq!(error(&service, json!({"op": "stat", "item": hidden})), "missing");
        let dotted = winfs::file_id(&dir.path.join(".dot")).unwrap();
        assert_eq!(error(&service, json!({"op": "read", "item": dotted, "length": 1})), "missing");
    }

    #[test]
    fn write_new_in_parts_and_replace() {
        let dir = TempDir::new();
        let service = service(&dir);
        let root = root_id(&service);
        let (first, _) = call(&service, json!({"op": "write", "item": root, "name": "n.bin", "offset": 0, "last": false}), b"abc");
        assert!(first.get("entry").is_none() && first.get("error").is_none());
        assert!(!dir.path.join("n.bin").exists());
        assert!(dir.path.join(".n.bin.lidlink-part").exists());
        let (done, _) = call(&service, json!({"op": "write", "item": root, "name": "n.bin", "offset": 3, "last": true}), b"def");
        assert_eq!(done["entry"]["size"], 6);
        assert_eq!(fs::read(dir.path.join("n.bin")).unwrap(), b"abcdef");
        assert!(!dir.path.join(".n.bin.lidlink-part").exists());
        assert_eq!(error(&service, json!({"op": "write", "item": root, "name": "n.bin", "offset": 0, "last": true})), "exists");
        assert_eq!(fs::read(dir.path.join("n.bin")).unwrap(), b"abcdef");

        let id = done["entry"]["id"].as_str().unwrap().to_string();
        let (replaced, _) = call(&service, json!({"op": "write", "item": "", "replace": id, "offset": 0, "last": true}), b"new");
        assert_eq!(replaced["entry"]["size"], 3);
        assert_eq!(fs::read(dir.path.join("n.bin")).unwrap(), b"new");
        let mut stream = dir.path.join("n.bin").into_os_string();
        stream.push(":Zone.Identifier");
        assert!(fs::read_to_string(stream).unwrap().contains("ZoneId=3"));
        assert_eq!(error(&service, json!({"op": "write", "item": "", "replace": root, "offset": 0, "last": true})), "denied");
    }

    #[test]
    fn folder_move_delete_and_stable_ids() {
        let dir = TempDir::new();
        fs::write(dir.path.join("a.txt"), "a").unwrap();
        fs::write(dir.path.join("b.txt"), "b").unwrap();
        let service = service(&dir);
        let root = root_id(&service);

        let (made, _) = call(&service, json!({"op": "folder", "item": root, "name": "docs"}), b"");
        let docs = made["entry"]["id"].as_str().unwrap().to_string();
        assert_eq!(made["entry"]["folder"], true);
        assert_eq!(error(&service, json!({"op": "folder", "item": root, "name": "docs"})), "exists");

        let a = id_of(&service, &root, "a.txt");
        let (moved, _) = call(&service, json!({"op": "move", "item": root, "name": "renamed.txt", "source": a}), b"");
        assert_eq!(moved["entry"]["id"], a.as_str());
        let (stat, _) = call(&service, json!({"op": "stat", "item": a}), b"");
        assert_eq!(stat["entry"]["name"], "renamed.txt");
        let (into, _) = call(&service, json!({"op": "move", "item": docs, "name": "renamed.txt", "source": a}), b"");
        assert_eq!(into["entry"]["parent"], docs.as_str());
        assert!(dir.path.join("docs").join("renamed.txt").exists());
        assert_eq!(call(&service, json!({"op": "stat", "item": a}), b"").0["entry"]["parent"], docs.as_str());

        let b = id_of(&service, &root, "b.txt");
        assert_eq!(error(&service, json!({"op": "move", "item": root, "name": "docs", "source": b})), "exists");
        let (case, _) = call(&service, json!({"op": "move", "item": root, "name": "B.TXT", "source": b}), b"");
        assert_eq!(case["entry"]["name"], "B.TXT");
        assert_eq!(error(&service, json!({"op": "move", "item": root, "name": "x", "source": root})), "denied");

        assert_eq!(error(&service, json!({"op": "delete", "item": b})), "none");
        assert!(!dir.path.join("B.TXT").exists());
        assert_eq!(error(&service, json!({"op": "stat", "item": b})), "missing");
        assert_eq!(error(&service, json!({"op": "delete", "item": docs})), "none");
        assert!(!dir.path.join("docs").exists());
    }

    #[test]
    fn refuses_bad_names_and_anything_outside_the_roots() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        fs::write(outside.path.join("secret.txt"), "s").unwrap();
        fs::write(dir.path.join("moveme.txt"), "a").unwrap();
        let service = service(&dir);
        let root = root_id(&service);

        for name in ["..", ".hidden", "a/b", "a\\b", "a:stream", "", "CON", "x.", "bad|name", "ctl\u{7}"] {
            assert_eq!(error(&service, json!({"op": "folder", "item": root, "name": name})), "denied", "{name:?}");
            assert_eq!(error(&service, json!({"op": "write", "item": root, "name": name, "last": true})), "denied", "{name:?}");
        }
        let a = id_of(&service, &root, "moveme.txt");
        assert_eq!(error(&service, json!({"op": "move", "item": root, "name": "..", "source": a})), "denied");
        assert!(!dir.path.parent().unwrap().join("moveme.txt").exists());

        let secret = winfs::file_id(&outside.path.join("secret.txt")).unwrap();
        assert_eq!(error(&service, json!({"op": "stat", "item": secret})), "missing");
        assert_eq!(error(&service, json!({"op": "read", "item": secret, "length": 1})), "missing");
        assert_eq!(error(&service, json!({"op": "delete", "item": secret})), "missing");
        assert_eq!(error(&service, json!({"op": "move", "item": root, "name": "s", "source": secret})), "denied");
        assert!(outside.path.join("secret.txt").exists());
        assert!(service.offer(&outside.path.join("secret.txt")).is_none());
        assert!(service.offer(&dir.path.join("moveme.txt")).is_some());
        assert!(service.offer(&dir.path.join("..").join("x")).is_none());

        let link = dir.path.join("escape");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&outside.path).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stdout));
        let (list, _) = call(&service, json!({"op": "list", "item": root}), b"");
        let names: Vec<_> = list["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["moveme.txt"]);
        let junction = winfs::file_id(&link).unwrap();
        assert_eq!(error(&service, json!({"op": "list", "item": junction})), "missing");
        assert!(service.offer(&link.join("secret.txt")).is_none());
        let _ = fs::remove_dir(&link);
    }

    #[test]
    #[ignore = "puts one tiny file in the Recycle Bin"]
    fn recycles() {
        let dir = TempDir::new();
        fs::write(dir.path.join("lidlink-recycle-test.txt"), "x").unwrap();
        let service = FileService::with_roots(vec![dir.path.clone()]);
        let root = root_id(&service);
        let id = id_of(&service, &root, "lidlink-recycle-test.txt");
        assert_eq!(error(&service, json!({"op": "delete", "item": id})), "none");
        assert!(!dir.path.join("lidlink-recycle-test.txt").exists());
    }
}
