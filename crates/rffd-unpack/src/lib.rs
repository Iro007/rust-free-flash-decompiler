use rffd_core::{CompressionKind, SwfIndex};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by static/dynamic unpacker plugins.
#[derive(Debug, Error)]
pub enum UnpackError {
    #[error("unpacker '{plugin}' failed: {message}")]
    Failed { plugin: &'static str, message: String },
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

/// Modular unpacker plugin interface (Phase 4 foundation).
pub trait UnpackerPlugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn can_unpack(&self, index: &SwfIndex) -> bool;
    fn unpack(&self, index: &SwfIndex) -> Result<Vec<UnpackedSwf>, UnpackError>;
}

/// Scan all `DefineBinaryData` tags (code 87) in an indexed SWF for nested `FWS`/`CWS`/`ZWS`
/// SWF headers without eagerly decoding other tags.
pub fn scan_nested_swfs(index: &SwfIndex) -> Vec<EmbeddedSwfCandidate> {
    let mut results = Vec::new();
    for entry in index.tags() {
        if entry.code != 87 {
            continue;
        }
        let Some(payload) = index.raw_tag_payload(entry.index) else {
            continue;
        };
        // DefineBinaryData layout: 2-byte character_id (LE), 4-byte reserved (0), then raw data.
        if payload.len() < 6 + 8 {
            continue;
        }
        let character_id = u16::from_le_bytes([payload[0], payload[1]]);
        let data = &payload[6..];

        for offset in 0..=data.len().saturating_sub(8) {
            let magic = &data[offset..offset + 3];
            let compression = match magic {
                b"FWS" => CompressionKind::None,
                b"CWS" => CompressionKind::Zlib,
                b"ZWS" => CompressionKind::Lzma,
                _ => continue,
            };
            let version = data[offset + 3];
            // Valid Flash SWF versions are 1..=60.
            if version == 0 || version > 60 {
                continue;
            }
            let declared_len = u32::from_le_bytes([
                data[offset + 4],
                data[offset + 5],
                data[offset + 6],
                data[offset + 7],
            ]);
            // Minimal valid SWF is at least 12 bytes.
            if declared_len < 12 {
                continue;
            }
            let available_bytes = data.len() - offset;
            // For uncompressed FWS, declared length must not exceed available bytes + slack;
            // for compressed CWS/ZWS, declared uncompressed length is >= 12.
            if compression == CompressionKind::None && (declared_len as usize) > available_bytes {
                continue;
            }

            results.push(EmbeddedSwfCandidate {
                tag_index: entry.index,
                character_id,
                offset,
                compression,
                version,
                declared_uncompressed_length: declared_len,
                available_bytes,
            });
            // Avoid matching spurious overlapping headers inside the same embedded SWF.
            break;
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
        !scan_nested_swfs(index).is_empty()
    }

    fn unpack(&self, index: &SwfIndex) -> Result<Vec<UnpackedSwf>, UnpackError> {
        let candidates = scan_nested_swfs(index);
        let mut unpacked = Vec::with_capacity(candidates.len());
        for cand in candidates {
            let Some(payload) = index.raw_tag_payload(cand.tag_index) else {
                continue;
            };
            if payload.len() < 6 + cand.offset {
                continue;
            }
            let data = &payload[6 + cand.offset..];
            let slice = if cand.compression == CompressionKind::None {
                let end = (cand.declared_uncompressed_length as usize).min(data.len());
                &data[..end]
            } else {
                data
            };
            unpacked.push(UnpackedSwf {
                label: format!("binary_{}_tag{}.swf", cand.character_id, cand.tag_index),
                bytes: slice.to_vec(),
            });
        }
        Ok(unpacked)
    }
}
