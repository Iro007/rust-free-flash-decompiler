use crate::error::RffdError;
use flate2::{Decompress, FlushDecompress, Status};
use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

/// Maximum decompressed SWF body size (512 MiB) to defend against zip bombs.
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 512 * 1024 * 1024;
const MAX_TAGS: usize = 1_000_000;
const MAX_SPRITE_DEPTH: usize = 16;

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
                Self::build_from_backing(
                    backing,
                    compression,
                    version,
                    file_size,
                    uncompressed_length,
                )
            }
            CompressionKind::Zlib | CompressionKind::Lzma => {
                let (body, _) = decompress_body(
                    compression,
                    mmap.get(8..).unwrap_or(&[]),
                    uncompressed_length,
                    DEFAULT_MAX_DECOMPRESSED_BYTES,
                )?;
                let backing = SwfBacking::Owned(body);
                Self::build_from_backing(
                    backing,
                    compression,
                    version,
                    file_size,
                    uncompressed_length,
                )
            }
        }
    }

    /// Build a [`SwfIndex`] from an in-memory byte slice (useful for nested SWFs and tests).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RffdError> {
        let file_size = bytes.len() as u64;
        let (compression, version, uncompressed_length) = parse_outer_header(bytes)?;
        let rest = bytes.get(8..).unwrap_or(&[]);
        let body = match compression {
            CompressionKind::None if rest.len() > DEFAULT_MAX_DECOMPRESSED_BYTES => {
                return Err(RffdError::DecompressionLimitExceeded {
                    limit: DEFAULT_MAX_DECOMPRESSED_BYTES,
                });
            }
            CompressionKind::None => rest.to_vec(),
            CompressionKind::Zlib | CompressionKind::Lzma => {
                decompress_body(
                    compression,
                    rest,
                    uncompressed_length,
                    DEFAULT_MAX_DECOMPRESSED_BYTES,
                )?
                .0
            }
        };
        Self::build_from_backing(
            SwfBacking::Owned(body),
            compression,
            version,
            file_size,
            uncompressed_length,
        )
    }

    /// Read exactly one complete movie from the start of a larger buffer.
    /// The returned length is the *encoded* length, not the FileLength field.
    pub fn from_prefix(bytes: &[u8], max_bytes: usize) -> Result<(Self, usize), RffdError> {
        let (kind, version, length) = parse_outer_header(bytes)?;
        let limit = max_bytes.min(DEFAULT_MAX_DECOMPRESSED_BYTES);
        if length as usize > limit {
            return Err(RffdError::DecompressionLimitExceeded { limit });
        }
        let (index, consumed) = if kind == CompressionKind::None {
            let movie = bytes.get(..length as usize).ok_or(RffdError::Truncated {
                offset: bytes.len(),
            })?;
            (Self::from_bytes(movie)?, movie.len())
        } else {
            let (body, used) = decompress_body(kind, &bytes[8..], length, limit)?;
            let index = Self::build_from_backing(
                SwfBacking::Owned(body),
                kind,
                version,
                (used + 8) as u64,
                length,
            )?;
            (index, used + 8)
        };
        index.validate_complete()?;
        if let Some(end) = index.tags.last()
            && index.body()[end.data_offset..].iter().any(|&b| b != 0)
        {
            return Err(RffdError::InvalidMovie("non-padding data after End".into()));
        }
        Ok((index, consumed))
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
        let tags = scan_tag_table(body, tags_start_offset)?;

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

    /// RECT, frame rate/count, and the original uncompressed tag stream.
    pub fn body(&self) -> &[u8] {
        self.backing.body()
    }

    /// Inspection can still operate without a final End tag. Editing and nested
    /// extraction require an unambiguous, complete movie instead.
    pub fn validate_complete(&self) -> Result<(), RffdError> {
        if self.body().len() + 8 != self.header.uncompressed_length as usize {
            return Err(RffdError::InvalidMovie(
                "FileLength does not match body".into(),
            ));
        }
        if !self
            .tags
            .last()
            .is_some_and(|tag| tag.code == 0 && tag.data_len == 0)
        {
            return Err(RffdError::InvalidMovie(
                "missing or malformed End tag".into(),
            ));
        }
        Ok(())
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

        let failure = |message| RffdError::TagDecode {
            index,
            code: entry.code,
            message,
        };
        if entry.code == 39 {
            check_sprite(&record[entry.data_offset - entry.header_offset..])
                .map_err(|e| failure(e.to_string()))?;
        }
        std::panic::catch_unwind(|| swf::read::Reader::new(record, self.header.version).read_tag())
            .map_err(|_| failure("tag parser rejected malformed data".into()))?
            .map_err(|err| failure(err.to_string()))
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
        return Err(RffdError::Truncated {
            offset: bytes.len(),
        });
    }
    let compression = match &bytes[0..3] {
        b"FWS" => CompressionKind::None,
        b"CWS" => CompressionKind::Zlib,
        b"ZWS" => CompressionKind::Lzma,
        _ => return Err(RffdError::InvalidSignature),
    };
    let version = bytes[3];
    let uncompressed_length = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version == 0 || uncompressed_length < 13 {
        return Err(RffdError::InvalidMovie(
            "invalid version or FileLength".into(),
        ));
    }
    Ok((compression, version, uncompressed_length))
}

fn decompress_body(
    compression: CompressionKind,
    compressed: &[u8],
    declared_uncompressed_len: u32,
    max_bytes: usize,
) -> Result<(Vec<u8>, usize), RffdError> {
    let expected_body_len = (declared_uncompressed_len as usize).saturating_sub(8);
    if expected_body_len > max_bytes {
        return Err(RffdError::DecompressionLimitExceeded { limit: max_bytes });
    }

    match compression {
        CompressionKind::None => Err(RffdError::InvalidMovie("expected compressed SWF".into())),
        CompressionKind::Zlib => inflate_exact(compressed, expected_body_len),
        CompressionKind::Lzma => {
            // ZWS omits the standard LZMA size field; CompressedLength excludes
            // both its own four bytes and the five properties bytes.
            let raw_len = compressed
                .first_chunk::<4>()
                .ok_or(RffdError::Truncated { offset: 8 })?;
            let used = (u32::from_le_bytes(*raw_len) as usize).saturating_add(9);
            let mut input = compressed.get(4..used).ok_or(RffdError::Truncated {
                offset: 8 + compressed.len(),
            })?;
            let mut out = Vec::with_capacity(expected_body_len.min(64 * 1024));
            let options = lzma_rs::decompress::Options {
                unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(
                    expected_body_len as u64,
                )),
                memlimit: Some(expected_body_len.min(64 * 1024 * 1024)),
                ..Default::default()
            };
            lzma_rs::lzma_decompress_with_options(&mut input, &mut out, &options).map_err(|e| {
                RffdError::Decompression {
                    codec: "lzma",
                    message: e.to_string(),
                }
            })?;
            if out.len() != expected_body_len {
                return Err(RffdError::InvalidMovie("LZMA size mismatch".into()));
            }
            Ok((out, used))
        }
    }
}

/// Unlike `Read::read_to_end`, require the zlib trailer and stop at the
/// stream boundary even when several compressed movies share one blob.
pub(crate) fn inflate_exact(input: &[u8], expected: usize) -> Result<(Vec<u8>, usize), RffdError> {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::with_capacity(expected.min(64 * 1024));
    let mut scratch = [0; 16384];
    let fail = |message| RffdError::Decompression {
        codec: "zlib",
        message,
    };
    loop {
        let before = decoder.total_in() as usize;
        let available = (expected - out.len() + 1).min(scratch.len());
        let status = decoder
            .decompress(
                &input[before..],
                &mut scratch[..available],
                FlushDecompress::None,
            )
            .map_err(|e| fail(e.to_string()))?;
        let used = decoder.total_in() as usize;
        let size = decoder.total_out() as usize;
        if size > expected {
            return Err(fail("output exceeds declared size".into()));
        }
        if size == out.len() && used == before && status != Status::StreamEnd {
            return Err(RffdError::Truncated { offset: used });
        }
        out.extend_from_slice(&scratch[..size - out.len()]);
        if status == Status::StreamEnd {
            return if size == expected {
                Ok((out, used))
            } else {
                Err(fail(format!("expected {expected} bytes, got {size}")))
            };
        }
    }
}

/// Parse the SWF RECT, frame rate (8.8 fixed), and frame count from the uncompressed body.
fn parse_inner_header(body: &[u8]) -> Result<(i32, i32, f64, u16, usize), RffdError> {
    if body.is_empty() {
        return Err(RffdError::Truncated { offset: 8 });
    }
    let nbits = usize::from(body[0] >> 3);
    let total_bits = 5usize.saturating_add(nbits.saturating_mul(4));
    let rect_bytes = total_bits.div_ceil(8);
    let header_end = rect_bytes
        .checked_add(4)
        .ok_or(RffdError::Truncated { offset: body.len() })?;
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

fn next_tag(body: &[u8], pos: &mut usize, index: usize) -> Result<TagEntry, RffdError> {
    let header_offset = *pos;
    let truncated = || RffdError::Truncated {
        offset: header_offset + 8,
    };
    let header = body
        .get(*pos..)
        .and_then(<[u8]>::first_chunk::<2>)
        .ok_or_else(truncated)?;
    let packed = u16::from_le_bytes(*header);
    *pos += 2;
    let mut data_len = usize::from(packed & 63);
    if data_len == 63 {
        let length = body[*pos..].first_chunk::<4>().ok_or_else(truncated)?;
        data_len = u32::from_le_bytes(*length) as usize;
        *pos += 4;
    }
    let data_offset = *pos;
    if data_len > body.len() - data_offset {
        return Err(truncated());
    }
    *pos += data_len;
    Ok(TagEntry {
        index,
        code: packed >> 6,
        header_offset,
        data_offset,
        data_len,
    })
}

fn scan_tag_table(body: &[u8], start_offset: usize) -> Result<Vec<TagEntry>, RffdError> {
    let mut tags = Vec::new();
    let mut pos = start_offset;
    while pos < body.len() {
        if tags.len() >= MAX_TAGS {
            return Err(RffdError::Limit("too many SWF tags"));
        }
        let entry = next_tag(body, &mut pos, tags.len())?;
        tags.push(entry);
        if entry.code == 0 {
            break;
        }
    }
    Ok(tags)
}

/// The upstream decoder recursively expands a sprite. Walk only the record
/// boundaries first so recursion and allocations are bounded before it runs.
fn check_sprite(bytes: &[u8]) -> Result<(), RffdError> {
    let mut stack = vec![(bytes, 4usize)];
    let mut count = 0usize;
    while let Some((data, pos)) = stack.last_mut() {
        count += 1;
        if count > 131_072 {
            return Err(RffdError::Limit("too many tags in sprite"));
        }
        let tag = next_tag(data, pos, count)?;
        match tag.code {
            0 => {
                stack.pop();
            }
            39 => {
                let child = &data[tag.data_offset..*pos];
                if stack.len() >= MAX_SPRITE_DEPTH {
                    return Err(RffdError::Limit("sprite nesting too deep"));
                }
                stack.push((child, 4));
            }
            _ => {}
        }
    }
    Ok(())
}

fn sprite_has_actions(data: &[u8]) -> bool {
    let mut pos = 4;
    while let Ok(tag) = next_tag(data, &mut pos, 0) {
        match tag.code {
            0 => break,
            7 | 12 | 34 | 59 => return true,
            26 | 70 | 94 if tag.data_len > 0 && data[tag.data_offset] & 0x80 != 0 => return true,
            _ => {}
        }
    }
    false
}

fn detect_avm_kind(body: &[u8], tags: &[TagEntry]) -> AvmKind {
    let mut has_avm1 = false;
    let mut has_avm2 = false;

    for tag in tags {
        match tag.code {
            // FileAttributes: bit 3 (0x08) = ActionScript3
            69 => {
                if tag.data_len > 0
                    && let Some(first) = body.get(tag.data_offset)
                    && (first & 0x08) != 0
                {
                    has_avm2 = true;
                }
            }
            12 | 59 => has_avm1 = true,
            7 | 34 if !has_avm2 => has_avm1 = true,
            26 | 70 | 94 if tag.data_len > 0 && body[tag.data_offset] & 0x80 != 0 => {
                has_avm1 = true
            }
            39 if !has_avm1 && !has_avm2 => {
                has_avm1 =
                    sprite_has_actions(&body[tag.data_offset..tag.data_offset + tag.data_len]);
            }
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
        94 => "PlaceObject4",
        _ => "UnknownTag",
    }
}
