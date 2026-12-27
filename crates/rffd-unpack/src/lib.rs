//! Static extraction of ordinary SWF streams. No movie scripts are run.
mod recursive;

pub use recursive::{
    Container, Extraction, Issue, Manifest, UnpackLimits, extract_bundle, extract_nested,
    visit_nested,
};
use rffd_core::{CompressionKind, SwfIndex};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by static/dynamic unpacker plugins.
#[derive(Debug, Error)]
pub enum UnpackError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Invalid(#[from] rffd_core::RffdError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("unpacker '{plugin}' failed: {message}")]
    Failed {
        plugin: &'static str,
        message: String,
    },
}

/// Metadata describing a candidate nested SWF found inside a `DefineBinaryData` tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedSwfCandidate {
    pub tag_index: usize,
    pub character_id: u16,
    /// Byte offset of the `FWS`/`CWS`/`ZWS` header inside the binary blob.
    pub offset: usize,
    pub compression: CompressionKind,
    pub version: u8,
    pub declared_uncompressed_length: u32,
    pub available_bytes: usize,
}

/// Unpacked child SWF payload returned by an [`UnpackerPlugin`].
#[derive(Debug, Clone)]
pub struct UnpackedSwf {
    pub label: String,
    pub bytes: Vec<u8>,
}

/// Modular unpacker plugin interface.
pub trait UnpackerPlugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn can_unpack(&self, index: &SwfIndex) -> bool;
    fn unpack(&self, index: &SwfIndex) -> Result<Vec<UnpackedSwf>, UnpackError>;
}

fn blobs(index: &SwfIndex) -> impl Iterator<Item = (usize, u16, &[u8])> {
    index
        .tags()
        .iter()
        .filter(|t| t.code == 87)
        .filter_map(|tag| {
            let (header, data) = index.raw_tag_payload(tag.index)?.split_at_checked(6)?;
            Some((tag.index, u16::from_le_bytes([header[0], header[1]]), data))
        })
}

fn signature(data: &[u8], mut offset: usize) -> Option<(usize, CompressionKind)> {
    while let Some(found) = memchr::memmem::find(data.get(offset + 1..)?, b"WS") {
        offset += found;
        match data[offset] {
            b'F' => return Some((offset, CompressionKind::None)),
            b'C' => return Some((offset, CompressionKind::Zlib)),
            b'Z' => return Some((offset, CompressionKind::Lzma)),
            _ => offset += 2,
        }
    }
    None
}

/// Lightweight signature hints only. Use `visit_nested` for validated boundaries.
pub fn scan_nested_swfs(index: &SwfIndex) -> Vec<EmbeddedSwfCandidate> {
    let mut results = Vec::new();
    for (tag_index, character_id, data) in blobs(index) {
        let mut start = 0;
        while let Some((offset, compression)) = signature(data, start) {
            let Some(header) = data[offset..].first_chunk::<8>() else {
                break;
            };
            let version = header[3];
            let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let available_bytes = data.len() - offset;
            start = offset + 3;
            if !(1..=60).contains(&version)
                || length < 15
                || compression == CompressionKind::None && length as usize > available_bytes
            {
                continue;
            }
            results.push(EmbeddedSwfCandidate {
                tag_index,
                character_id,
                offset,
                compression,
                version,
                declared_uncompressed_length: length,
                available_bytes,
            });
            if results.len() >= 4096 {
                return results;
            }
            if compression == CompressionKind::None {
                start = offset + length as usize;
            }
        }
    }
    results
}

/// Static signature unpacker that extracts nested SWFs embedded inside `DefineBinaryData` tags.
#[derive(Debug, Default)]
pub struct NestedSwfUnpacker;

impl UnpackerPlugin for NestedSwfUnpacker {
    fn name(&self) -> &'static str {
        "nested-binarydata-swf"
    }

    fn can_unpack(&self, index: &SwfIndex) -> bool {
        blobs(index).any(|(_, _, data)| {
            signature(data, 0).is_some() || Container::detect(data) != Container::Raw
        })
    }

    fn unpack(&self, index: &SwfIndex) -> Result<Vec<UnpackedSwf>, UnpackError> {
        let mut unpacked = Vec::new();
        visit_nested(
            index,
            UnpackLimits {
                max_depth: 1,
                ..UnpackLimits::default()
            },
            |entry, bytes| {
                unpacked.push(UnpackedSwf {
                    label: entry.file.clone(),
                    bytes: bytes.to_vec(),
                });
                Ok(())
            },
        )?;
        Ok(unpacked)
    }
}
