//! The Files app's requests and replies: `[u32 JSON length][JSON][bytes]`.

use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// Largest read answered in one reply, and the size the phone asks for.
pub const PART: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    List,
    Stat,
    Read,
    Write,
    Delete,
    Move,
    Folder,
}

/// Swift requires the keys that have defaults when it decodes; this side only reads, so they are optional here.
#[derive(Debug, Clone, Deserialize)]
pub struct FileRequest {
    pub id: u32,
    pub op: Op,
    #[serde(default)]
    pub item: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub replace: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub offset: i64,
    #[serde(default)]
    pub length: i64,
    #[serde(default)]
    pub last: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileEntry {
    pub id: String,
    pub parent: String,
    pub name: String,
    pub folder: bool,
    pub size: i64,
    /// Seconds since 2001-01-01, as Swift's `Date` encodes.
    pub modified: f64,
    pub created: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Failure {
    Missing,
    Exists,
    Denied,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileReply {
    pub id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<FileEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<FileEntry>,
}

pub fn pack<T: Serialize>(header: &T, bytes: &[u8]) -> Vec<u8> {
    let json = serde_json::to_vec(header).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + json.len() + bytes.len());
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(bytes);
    out
}

pub fn unpack<T: DeserializeOwned>(data: &[u8]) -> Option<(T, &[u8])> {
    let length = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
    let json = data.get(4..4usize.checked_add(length)?)?;
    Some((serde_json::from_slice(json).ok()?, &data[4 + length..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Probe {
        a: u32,
    }

    #[test]
    fn pack_then_unpack() {
        let packed = pack(&Probe { a: 7 }, b"tail");
        assert_eq!(&packed[..4], &[0, 0, 0, 7]);
        let (probe, bytes) = unpack::<Probe>(&packed).unwrap();
        assert_eq!(probe, Probe { a: 7 });
        assert_eq!(bytes, b"tail");
        assert!(unpack::<Probe>(&packed[..5]).is_none());
        assert!(unpack::<Probe>(&[0, 0, 0, 200, 1]).is_none());
        assert!(unpack::<Probe>(&[0, 0]).is_none());
    }

    #[test]
    fn swift_request_decodes_and_reply_keeps_every_key() {
        let json = br#"{"id":5,"op":"write","item":"a.b","name":"x","offset":3,"length":4,"last":true}"#;
        let request: FileRequest = serde_json::from_slice(json).unwrap();
        assert_eq!((request.id, request.op, request.offset, request.last), (5, Op::Write, 3, true));
        let bare: FileRequest = serde_json::from_slice(br#"{"id":1,"op":"list","item":""}"#).unwrap();
        assert_eq!((bare.offset, bare.length, bare.last), (0, 0, false));

        let entry = FileEntry { id: "1.2".into(), parent: String::new(), name: "n".into(), folder: false, size: 9, modified: 1.5, created: 2.0 };
        let value = serde_json::to_value(FileReply { id: 5, error: None, entries: None, entry: Some(entry) }).unwrap();
        assert!(value.get("error").is_none() && value.get("entries").is_none());
        for key in ["id", "parent", "name", "folder", "size", "modified", "created"] {
            assert!(value["entry"].get(key).is_some(), "{key}");
        }
        let denied = serde_json::to_value(FileReply { id: 1, error: Some(Failure::Denied), entries: None, entry: None }).unwrap();
        assert_eq!(denied["error"], "denied");
    }
}
