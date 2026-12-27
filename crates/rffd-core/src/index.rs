use crate::error::RffdError;
use flate2::read::ZlibDecoder;
use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;

/// Maximum decompressed SWF body size (512 MiB) to defend against zip bombs.
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 512 * 1024 * 1024;

/// Backing storage for an indexed SWF.
///
/// For uncompressed `FWS` files opened from disk, `Mmap` avoids copying the file
/// into the Rust heap entirely. Compressed (`CWS`/`ZWS`) files or in-memory buffers
/// use an owned `Vec<u8>` holding the decompressed SWF body starting after the 8-byte
/// outer header.
enum SwfBacking {
    /// Zero-copy memory-mapped uncompressed FWS file; `body_offset` is 8.
    Mmap { mmap: Mmap, body_offset: usize },
    /// Owned uncompressed body bytes (starting at the RECT stage size).
    Owned(Vec<u8>),
}

impl SwfBacking {
    fn body(&self) -> &[u8] {
        match self {
            Self::Mmap { mmap, body_offset } => mmap.get(*body_offset..).unwrap_or(&[]),
            Self::Owned(buf) => buf.as_slice(),
        }
    }
}

/// SWF compression method from the 3-byte magic header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompressionKind {
    /// `FWS` — Uncompressed.
    None,
    /// `CWS` — Zlib (DEFLATE).
    Zlib,
    /// `ZWS` — LZMA.
    Lzma,
}

impl CompressionKind {
    pub fn as_magic(self) -> &'static str {
        match self {
            Self::None => "FWS",
            Self::Zlib => "CWS",
            Self::Lzma => "ZWS",
        }
    }
}

/// Detected ActionScript virtual machine version(s) in an SWF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AvmKind {
    None,
    Avm1,
    Avm2,
    Mixed,
}

/// Parsed SWF header metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwfHeaderInfo {
    pub compression: CompressionKind,
    pub version: u8,
    pub file_size: u64,
    pub uncompressed_length: u32,
    pub stage_width_twips: i32,
    pub stage_height_twips: i32,
    pub stage_width_px: f64,
    pub stage_height_px: f64,
    pub frame_rate: f64,
    pub num_frames: u16,
    pub avm_kind: AvmKind,
}

/// Lightweight index entry for a single SWF tag.
///
/// Only stores offsets and lengths — tag payloads are never decoded until requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagEntry {
    pub index: usize,
    pub code: u16,
    /// Byte offset of the tag record header within the uncompressed body.
    pub header_offset: usize,
    /// Byte offset of the tag payload within the uncompressed body.
    pub data_offset: usize,
    /// Length of the tag payload in bytes.
    pub data_len: usize,
}

impl TagEntry {
    pub fn name(&self) -> &'static str {
        tag_code_name(self.code)
    }
}

/// Lazy, low-memory SWF index.
///
/// Parses only the SWF header and tag framing table. Individual tags are decoded
/// strictly on demand via [`SwfIndex::decode_tag`] or sliced zero-copy via
/// [`SwfIndex::raw_tag_payload`].
pub struct SwfIndex {
    backing: SwfBacking,
    header: SwfHeaderInfo,
    tags: Vec<TagEntry>,
    tags_start_offset: usize,
}

impl SwfIndex {
    /// Open an SWF file from disk using `memmap2`.
    ///
    /// Uncompressed (`FWS`) files remain memory-mapped with zero heap copy.
    /// Compressed (`CWS`/`ZWS`) files are decompressed with a safety size cap.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, RffdError> {
        let file = File::open(path)?;
        let file_size = file.metadata()?.len();
        if file_size < 8 {
            return Err(RffdError::Truncated {
                offset: file_size as usize,
            });
        }

        // SAFETY: The file is opened read-only. If the underlying file is concurrently
        // truncated on disk, OS-level SIGBUS is possible as with any mmap consumer;
        // for standard CLI/file-analysis workflows this is safe and avoids heap copies.
        #[allow(unsafe_code)]
        let mmap = unsafe { Mmap::map(&file)? };

        let (compression, version, uncompressed_length) = parse_outer_header(&mmap)?;
        match compression {
            CompressionKind::None => {
                let backing = SwfBacking::Mmap {
                    mmap,
                    body_offset: 8,
                };
                Self::build_from_backing(backing, compression, version, file_size, uncompressed_length)
            }
            CompressionKind::Zlib | CompressionKind::Lzma => {
                let body = decompress_body(
                    compression,
                    mmap.get(8..).unwrap_or(&[]),
                    uncompressed_length,
                    DEFAULT_MAX_DECOMPRESSED_BYTES,
                )?;
                let backing = SwfBacking::Owned(body);
                Self::build_from_backing(backing, compression, version, file_size, uncompressed_length)
            }
        }
    }

    /// Build a [`SwfIndex`] from an in-memory byte slice (useful for nested SWFs and tests).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RffdError> {
        let file_size = bytes.len() as u64;
        let (compression, version, uncompressed_length) = parse_outer_header(bytes)?;
        let rest = bytes.get(8..).unwrap_or(&[]);
        let body = match compression {
            CompressionKind::None => rest.to_vec(),
            CompressionKind::Zlib | CompressionKind::Lzma => decompress_body(
                compression,
                rest,
                uncompressed_length,
                DEFAULT_MAX_DECOMPRESSED_BYTES,
            )?,
        };
        Self::build_from_backing(
            SwfBacking::Owned(body),
            compression,
            version,
            file_size,
            uncompressed_length,
        )
    }

    fn build_from_backing(
        backing: SwfBacking,
        compression: CompressionKind,
        version: u8,
        file_size: u64,
        uncompressed_length: u32,
    ) -> Result<Self, RffdError> {
        let body = backing.body();
        let (stage_w, stage_h, frame_rate, num_frames, tags_start_offset) =
            parse_inner_header(body)?;
        let tags = scan_tag_table(body, tags_start_offset);

        let avm_kind = detect_avm_kind(body, &tags);

        let header = SwfHeaderInfo {
            compression,
            version,
            file_size,
            uncompressed_length,
            stage_width_twips: stage_w,
            stage_height_twips: stage_h,
            stage_width_px: f64::from(stage_w) / 20.0,
            stage_height_px: f64::from(stage_h) / 20.0,
            frame_rate,
            num_frames,
            avm_kind,
        };

        Ok(Self {
            backing,
            header,
            tags,
            tags_start_offset,
        })
    }

    /// Parsed SWF header metadata.
    pub fn header(&self) -> &SwfHeaderInfo {
        &self.header
    }

    /// All indexed tag entries (lightweight offsets only).
    pub fn tags(&self) -> &[TagEntry] {
        &self.tags
    }

    /// Byte offset inside the uncompressed body where the tag stream starts.
    pub fn tags_start_offset(&self) -> usize {
        self.tags_start_offset
    }

    /// Zero-copy slice of a tag's raw payload bytes.
    pub fn raw_tag_payload(&self, index: usize) -> Option<&[u8]> {
        let entry = self.tags.get(index)?;
        let end = entry.data_offset.checked_add(entry.data_len)?;
        self.backing.body().get(entry.data_offset..end)
    }

    /// Zero-copy slice of a tag's full record (header + payload).
    pub fn raw_tag_record(&self, index: usize) -> Option<&[u8]> {
        let entry = self.tags.get(index)?;
        let end = entry.data_offset.checked_add(entry.data_len)?;
        self.backing.body().get(entry.header_offset..end)
    }

    /// Decode a single tag on demand using Ruffle's `swf` parser.
    ///
    /// Only the bytes belonging to `index` are read and decoded.
    pub fn decode_tag(&self, index: usize) -> Result<swf::Tag<'_>, RffdError> {
        let entry = self.tags.get(index).ok_or(RffdError::TagOutOfBounds {
            index,
            total: self.tags.len(),
        })?;
        let record = self.raw_tag_record(index).ok_or(RffdError::Truncated {
            offset: entry.header_offset,
        })?;

        let mut reader = swf::read::Reader::new(record, self.header.version);
        reader.read_tag().map_err(|err| RffdError::TagDecode {
            index,
            code: entry.code,
            message: err.to_string(),
        })
    }

    /// Return a tag histogram mapping `tag_name -> count`.
    pub fn tag_histogram(&self) -> BTreeMap<&'static str, usize> {
        let mut map = BTreeMap::new();
        for tag in &self.tags {
            *map.entry(tag.name()).or_insert(0) += 1;
        }
        map
    }
}

fn parse_outer_header(bytes: &[u8]) -> Result<(CompressionKind, u8, u32), RffdError> {
    if bytes.len() < 8 {
        return Err(RffdError::Truncated { offset: bytes.len() });
    }
    let compression = match &bytes[0..3] {
        b"FWS" => CompressionKind::None,
        b"CWS" => CompressionKind::Zlib,
        b"ZWS" => CompressionKind::Lzma,
        _ => return Err(RffdError::InvalidSignature),
    };
    let version = bytes[3];
    let uncompressed_length = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    Ok((compression, version, uncompressed_length))
}

fn decompress_body(
    compression: CompressionKind,
    compressed: &[u8],
    declared_uncompressed_len: u32,
    max_bytes: usize,
) -> Result<Vec<u8>, RffdError> {
    let expected_body_len = (declared_uncompressed_len as usize).saturating_sub(8);
    if expected_body_len > max_bytes {
        return Err(RffdError::DecompressionLimitExceeded { limit: max_bytes });
    }

    let mut out = Vec::with_capacity(expected_body_len.min(4 * 1024 * 1024));
    match compression {
        CompressionKind::None => {
            if compressed.len() > max_bytes {
                return Err(RffdError::DecompressionLimitExceeded { limit: max_bytes });
            }
            out.extend_from_slice(compressed);
        }
        CompressionKind::Zlib => {
            let decoder = ZlibDecoder::new(compressed);
            let mut limited = decoder.take((max_bytes as u64).saturating_add(1));
            limited.read_to_end(&mut out).map_err(|e| RffdError::Decompression {
                codec: "zlib",
                message: e.to_string(),
            })?;
            if out.len() > max_bytes {
                return Err(RffdError::DecompressionLimitExceeded { limit: max_bytes });
            }
        }
        CompressionKind::Lzma => {
            // SWF ZWS layout after the 8-byte header:
            //   4 bytes: compressed length (u32 LE)
            //   5 bytes: LZMA properties (lc/lp/pb + dict size)
            //   N bytes: raw LZMA stream
            // Standard LZMA header expects 5-byte props + 8-byte uncompressed size (LE).
            if compressed.len() < 9 {
                return Err(RffdError::Truncated {
                    offset: 8 + compressed.len(),
                });
            }
            let props = &compressed[4..9];
            let lzma_payload = &compressed[9..];
            let mut synth = Vec::with_capacity(13 + lzma_payload.len());
            synth.extend_from_slice(props);
            synth.extend_from_slice(&(expected_body_len as u64).to_le_bytes());
            synth.extend_from_slice(lzma_payload);

            let mut cursor = Cursor::new(synth);
            lzma_rs::lzma_decompress(&mut cursor, &mut out).map_err(|e| {
                RffdError::Decompression {
                    codec: "lzma",
                    message: e.to_string(),
                }
            })?;
            if out.len() > max_bytes {
                return Err(RffdError::DecompressionLimitExceeded { limit: max_bytes });
            }
        }
    }
    Ok(out)
}

/// Parse the SWF RECT, frame rate (8.8 fixed), and frame count from the uncompressed body.
fn parse_inner_header(body: &[u8]) -> Result<(i32, i32, f64, u16, usize), RffdError> {
    if body.is_empty() {
        return Err(RffdError::Truncated { offset: 8 });
    }
    let nbits = usize::from(body[0] >> 3);
    let total_bits = 5usize.saturating_add(nbits.saturating_mul(4));
    let rect_bytes = total_bits.div_ceil(8);
    let header_end = rect_bytes.checked_add(4).ok_or(RffdError::Truncated {
        offset: body.len(),
    })?;
    if body.len() < header_end {
        return Err(RffdError::Truncated { offset: body.len() });
    }

    let mut bit_pos = 5usize;
    let x_min = read_sb(body, &mut bit_pos, nbits);
    let x_max = read_sb(body, &mut bit_pos, nbits);
    let y_min = read_sb(body, &mut bit_pos, nbits);
    let y_max = read_sb(body, &mut bit_pos, nbits);

    let frame_rate_fixed = u16::from_le_bytes([body[rect_bytes], body[rect_bytes + 1]]);
    let frame_rate = f64::from(frame_rate_fixed) / 256.0;
    let num_frames = u16::from_le_bytes([body[rect_bytes + 2], body[rect_bytes + 3]]);

    let width = x_max.saturating_sub(x_min);
    let height = y_max.saturating_sub(y_min);
    Ok((width, height, frame_rate, num_frames, header_end))
}

fn read_sb(data: &[u8], bit_pos: &mut usize, nbits: usize) -> i32 {
    if nbits == 0 {
        return 0;
    }
    let mut val: u32 = 0;
    for _ in 0..nbits {
        let byte_idx = *bit_pos / 8;
        let bit_idx = 7 - (*bit_pos % 8);
        let bit = data
            .get(byte_idx)
            .map_or(0, |b| u32::from((b >> bit_idx) & 1));
        val = (val << 1) | bit;
        *bit_pos = bit_pos.saturating_add(1);
    }
    let shift = 32usize.saturating_sub(nbits);
    ((val << shift) as i32) >> shift
}

/// Scan the tag record stream without decoding any tag payloads.
///
/// Stops gracefully on `End` (code 0) or if a malformed tag runs past EOF.
fn scan_tag_table(body: &[u8], start_offset: usize) -> Vec<TagEntry> {
    let mut tags = Vec::new();
    let mut pos = start_offset;
    let mut index = 0usize;

    while pos.saturating_add(2) <= body.len() {
        let header_offset = pos;
        let tag_code_and_len = u16::from_le_bytes([body[pos], body[pos + 1]]);
        let code = tag_code_and_len >> 6;
        let short_len = usize::from(tag_code_and_len & 0x3f);
        pos += 2;

        let data_len = if short_len == 0x3f {
            if pos.saturating_add(4) > body.len() {
                break;
            }
            let len = u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]])
                as usize;
            pos += 4;
            len
        } else {
            short_len
        };

        let data_offset = pos;
        let clamped_len = data_len.min(body.len().saturating_sub(data_offset));

        tags.push(TagEntry {
            index,
            code,
            header_offset,
            data_offset,
            data_len: clamped_len,
        });
        index += 1;

        pos = data_offset.saturating_add(clamped_len);
        if code == 0 {
            break;
        }
    }

    tags
}

fn detect_avm_kind(body: &[u8], tags: &[TagEntry]) -> AvmKind {
    let mut has_avm1 = false;
    let mut has_avm2 = false;

    for tag in tags {
        match tag.code {
            // FileAttributes: bit 3 (0x08) = ActionScript3
            69 => {
                if let Some(first) = body.get(tag.data_offset)
                    && (first & 0x08) != 0
                {
                    has_avm2 = true;
                }
            }
            // DoAction (12), DoInitAction (59)
            12 | 59 => has_avm1 = true,
            // DoAbc (72), DoAbc2 (82)
            72 | 82 => has_avm2 = true,
            _ => {}
        }
    }

    match (has_avm1, has_avm2) {
        (true, true) => AvmKind::Mixed,
        (true, false) => AvmKind::Avm1,
        (false, true) => AvmKind::Avm2,
        (false, false) => AvmKind::None,
    }
}

/// Measure the current process peak resident set size (RSS) in kilobytes.
///
/// On Linux, reads `VmHWM` from `/proc/self/status`. Falls back to `0` on
/// unsupported platforms without using unsafe code.
pub fn peak_rss_kb() -> u64 {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:")
                && let Some(num) = rest.split_whitespace().next()
                && let Ok(kb) = num.parse::<u64>()
            {
                return kb;
            }
        }
    }
    0
}

/// Human-readable SWF tag name for standard tag codes.
pub fn tag_code_name(code: u16) -> &'static str {
    match code {
        0 => "End",
        1 => "ShowFrame",
        2 => "DefineShape",
        4 => "PlaceObject",
        5 => "RemoveObject",
        6 => "DefineBits",
        7 => "DefineButton",
        8 => "JpegTables",
        9 => "SetBackgroundColor",
        10 => "DefineFont",
        11 => "DefineText",
        12 => "DoAction",
        13 => "DefineFontInfo",
        14 => "DefineSound",
        15 => "StartSound",
        17 => "DefineButtonSound",
        18 => "SoundStreamHead",
        19 => "SoundStreamBlock",
        20 => "DefineBitsLossless",
        21 => "DefineBitsJpeg2",
        22 => "DefineShape2",
        23 => "DefineButtonCxform",
        24 => "Protect",
        26 => "PlaceObject2",
        28 => "RemoveObject2",
        32 => "DefineShape3",
        33 => "DefineText2",
        34 => "DefineButton2",
        35 => "DefineBitsJpeg3",
        36 => "DefineBitsLossless2",
        37 => "DefineEditText",
        39 => "DefineSprite",
        43 => "FrameLabel",
        45 => "SoundStreamHead2",
        46 => "DefineMorphShape",
        48 => "DefineFont2",
        56 => "ExportAssets",
        57 => "ImportAssets",
        58 => "EnableDebugger",
        59 => "DoInitAction",
        60 => "DefineVideoStream",
        61 => "VideoFrame",
        62 => "DefineFontInfo2",
        64 => "EnableDebugger2",
        65 => "ScriptLimits",
        66 => "SetTabIndex",
        69 => "FileAttributes",
        70 => "PlaceObject3",
        71 => "ImportAssets2",
        72 => "DoAbc",
        73 => "DefineFontAlignZones",
        74 => "CsmTextSettings",
        75 => "DefineFont3",
        76 => "SymbolClass",
        77 => "Metadata",
        78 => "DefineScalingGrid",
        82 => "DoAbc2",
        83 => "DefineShape4",
        84 => "DefineMorphShape2",
        86 => "DefineSceneAndFrameLabelData",
        87 => "DefineBinaryData",
        88 => "DefineFontName",
        89 => "StartSound2",
        90 => "DefineBitsJpeg4",
        91 => "DefineFont4",
        93 => "EnableTelemetry",
        _ => "UnknownTag",
    }
}
