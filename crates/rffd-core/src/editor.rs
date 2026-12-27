//! Copy-on-write tag editing. The immutable source and unmodified records stay borrowed.
use crate::{
    Bitmap, BitmapLibrary, CompressionKind, DEFAULT_MAX_DECOMPRESSED_BYTES, RffdError, SwfIndex,
    TagEntry, abc::Abc, avm1::action_blocks, bitmap::is_bitmap, verify,
};
use flate2::{Compression, write::ZlibEncoder};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};
use swf::avm1::types::Action;
use tempfile::NamedTempFile;

type Result<T> = std::result::Result<T, RffdError>;
const MAX_PATCH: usize = 128 << 20;
const MAX_SCRIPT: usize = 32 << 20;
const MAX_SHAPE: usize = 4 << 20;

fn invalid(message: impl Into<String>) -> RffdError {
    RffdError::InvalidMovie(message.into())
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Replacement {
    Binary,
    Image,
    Shape,
    Actions,
    Abc,
}

impl Replacement {
    pub fn for_code(code: u16) -> Option<Self> {
        match code {
            87 => Some(Self::Binary),
            12 | 59 => Some(Self::Actions),
            72 | 82 => Some(Self::Abc),
            2 | 22 | 32 | 83 => Some(Self::Shape),
            n if is_bitmap(n) => Some(Self::Image),
            _ => None,
        }
    }

    fn limit(self) -> usize {
        match self {
            Self::Actions | Self::Abc => MAX_SCRIPT,
            Self::Shape => MAX_SHAPE,
            _ => MAX_PATCH,
        }
    }
}

fn prefix_len(code: u16, payload: &[u8]) -> Result<usize> {
    let n = match code {
        87 => 6,
        59 => 2,
        82 => {
            5 + payload
                .get(4..)
                .and_then(|name| name.iter().position(|&b| b == 0))
                .ok_or_else(|| invalid("missing DoABC name terminator"))?
        }
        _ => 0,
    };
    if n > payload.len() {
        return Err(invalid("truncated tag prefix"));
    }
    Ok(n)
}

fn validate_actions(bytes: &[u8], version: u8) -> Result<()> {
    let blocks = action_blocks(bytes, version, "replacement");
    for block in &blocks {
        if let Some(reason) = &block.error {
            return Err(invalid(reason));
        }
        if block.parent.is_none() && !block.ops.last().is_some_and(|op| op.opcode == 0) {
            return Err(invalid("missing ActionEnd"));
        }
        if block
            .ops
            .last()
            .is_some_and(|op| op.end != block.code.len())
        {
            return Err(invalid("trailing bytes after ActionEnd"));
        }
        for (i, op) in block.ops.iter().enumerate() {
            let remaining = block.ops.len() - i - 1;
            let skip = match &op.action {
                Action::WaitForFrame(w) => w.num_actions_to_skip,
                Action::WaitForFrame2(w) => w.num_actions_to_skip,
                _ => 0,
            };
            if usize::from(skip) > remaining {
                return Err(invalid("AVM1 skip outside action block"));
            }
            let offset = match &op.action {
                Action::Jump(j) => j.offset,
                Action::If(j) => j.offset,
                _ => continue,
            };
            let valid = op
                .end
                .checked_add_signed(isize::from(offset))
                .is_some_and(|at| {
                    at == block.code.len()
                        || block.ops.binary_search_by_key(&at, |op| op.offset).is_ok()
                });
            if !valid {
                return Err(invalid("AVM1 jump outside instruction boundaries"));
            }
        }
    }
    Ok(())
}

fn image_payload(id: &[u8], bytes: &[u8], version: u8) -> Result<(u16, Vec<u8>)> {
    let bitmap = Bitmap {
        id: 0,
        data: Cow::Borrowed(bytes),
    };
    let mut rgba = bitmap.rgba()?;
    if bytes.starts_with(&[0xff, 0xd8]) && version >= 2 {
        return Ok((21, [id, bytes].concat()));
    }
    if version < 3 {
        return Err(invalid("lossless alpha bitmaps require SWF 3"));
    }
    let mut payload = id.to_vec();
    payload.push(5);
    payload.extend((rgba.width() as u16).to_le_bytes());
    payload.extend((rgba.height() as u16).to_le_bytes());
    for pixel in rgba.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        let premul = |v: u8| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
        pixel.0 = [a, premul(r), premul(g), premul(b)];
    }
    let mut encoder = ZlibEncoder::new(payload, Compression::fast());
    encoder.write_all(&rgba)?;
    Ok((36, encoder.finish()?))
}

fn validate_shape(bytes: &[u8], code: u16, movie: &SwfIndex) -> Result<()> {
    let shape_version = match code {
        2 => 1,
        22 => 2,
        32 => 3,
        83 => 4,
        _ => return Err(invalid("expected a shape")),
    };
    let shape = std::panic::catch_unwind(|| {
        let mut reader = swf::read::Reader::new(bytes, movie.header().version);
        let shape = reader
            .read_define_shape(shape_version)
            .map_err(|e| invalid(e.to_string()))?;
        if !reader.get_ref().is_empty() {
            return Err(invalid("trailing shape bytes"));
        }
        Ok(shape)
    })
    .map_err(|_| invalid("malformed shape"))??;
    let mut library = None;
    let styles =
        std::iter::once(&shape.styles).chain(shape.shape.iter().filter_map(
            |record| match record {
                swf::ShapeRecord::StyleChange(change) => change.new_styles.as_ref(),
                _ => None,
            },
        ));
    for style in styles {
        let fills = style
            .fill_styles
            .iter()
            .chain(style.line_styles.iter().map(|line| line.fill_style()));
        for fill in fills {
            if let swf::FillStyle::Bitmap { id, .. } = fill
                && *id != u16::MAX
                && !library
                    .get_or_insert_with(|| BitmapLibrary::new(movie))
                    .contains(*id)
            {
                return Err(invalid(format!(
                    "missing bitmap character {id} in target movie"
                )));
            }
        }
    }
    Ok(())
}

fn record(code: u16, payload: &[u8], long: bool) -> Vec<u8> {
    let mut data = Vec::with_capacity(payload.len() + 6);
    if long || payload.len() >= 63 || is_bitmap(code) {
        data.extend(((code << 6) | 63).to_le_bytes());
        data.extend((payload.len() as u32).to_le_bytes());
    } else {
        data.extend(((code << 6) | payload.len() as u16).to_le_bytes());
    }
    data.extend(payload);
    data
}

/// Clones share the original movie and all replacement bytes. Tag numbers
/// always refer to the original index, even after variable-size edits.
#[derive(Clone)]
pub struct SwfEditor {
    source: Arc<SwfIndex>,
    patches: BTreeMap<usize, Arc<[u8]>>,
    body_len: usize,
}

impl SwfEditor {
    pub fn new(movie: impl Into<Arc<SwfIndex>>) -> Self {
        let source = movie.into();
        Self {
            body_len: source.body().len(),
            source,
            patches: BTreeMap::new(),
        }
    }

    pub fn movie(&self) -> &SwfIndex {
        &self.source
    }

    pub fn changes(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.patches.keys().copied()
    }

    pub fn changed(&self, index: usize) -> bool {
        self.patches.contains_key(&index)
    }

    /// The staged code and payload. No serialization or whole-movie copy is needed.
    pub fn payload(&self, index: usize) -> Result<(u16, &[u8])> {
        if let Some(record) = self.patches.get(&index) {
            let header = u16::from_le_bytes([record[0], record[1]]);
            let start = if header & 63 == 63 { 6 } else { 2 };
            return Ok((header >> 6, &record[start..]));
        }
        self.original(index).map(|(tag, bytes)| (tag.code, bytes))
    }

    pub fn decode_tag(&self, index: usize) -> Result<swf::Tag<'_>> {
        let Some(record) = self.patches.get(&index) else {
            return self.source.decode_tag(index);
        };
        let version = self.source.header().version;
        std::panic::catch_unwind(|| swf::read::Reader::new(record, version).read_tag())
            .map_err(|_| invalid("invalid staged tag"))?
            .map_err(|e| invalid(e.to_string()))
    }

    pub fn scripts_at(&self, index: usize) -> Result<Vec<crate::Script<'_>>> {
        if !self.changed(index) {
            return self.source.scripts_at(index);
        }
        let mut scripts = Vec::new();
        if crate::scripts::is_script_tag(self.payload(index)?.0) {
            crate::scripts::collect(
                &self.decode_tag(index)?,
                self.source.header().version,
                index,
                "",
                &mut scripts,
            )?;
        }
        Ok(scripts)
    }

    pub fn revert(&mut self, index: usize) -> bool {
        if let Some(old) = self.patches.remove(&index) {
            let tag = &self.source.tags()[index];
            self.body_len =
                self.body_len - old.len() + (tag.data_offset - tag.header_offset) + tag.data_len;
            true
        } else {
            false
        }
    }

    fn original(&self, index: usize) -> Result<(&TagEntry, &[u8])> {
        let tag = self
            .source
            .tags()
            .get(index)
            .ok_or(RffdError::TagOutOfBounds {
                index,
                total: self.source.tags().len(),
            })?;
        let data = self
            .source
            .raw_tag_payload(index)
            .ok_or(RffdError::Truncated {
                offset: tag.data_offset,
            })?;
        Ok((tag, data))
    }

    /// Export an original item in the format accepted by `replace`. Other
    /// tag types can be inspected as raw payloads but not replaced.
    pub fn original_item(&self, index: usize) -> Result<Cow<'_, [u8]>> {
        let (tag, payload) = self.original(index)?;
        if is_bitmap(tag.code) {
            return Ok(BitmapLibrary::new(&self.source).at_tag(index)?.data);
        }
        Ok(Cow::Borrowed(&payload[prefix_len(tag.code, payload)?..]))
    }

    pub fn item(&self, index: usize) -> Result<Cow<'_, [u8]>> {
        let (code, payload) = self.payload(index)?;
        if is_bitmap(code) {
            return Ok(BitmapLibrary::for_editor(self).at_tag(index)?.data);
        }
        Ok(Cow::Borrowed(&payload[prefix_len(code, payload)?..]))
    }

    fn abc_data(&self, index: usize) -> Result<&[u8]> {
        let (code, payload) = self.payload(index)?;
        if !matches!(code, 72 | 82) {
            return Err(invalid("expected DoABC or DoABC2"));
        }
        Ok(&payload[prefix_len(code, payload)?..])
    }

    pub fn method_code(&self, index: usize, method: usize) -> Result<&[u8]> {
        let abc = Abc::parse(self.abc_data(index)?).map_err(invalid)?;
        abc.body(method)
            .map(|b| b.code)
            .ok_or_else(|| invalid("missing ABC method body"))
    }

    /// Change AVM2 code, preserving the pool, signature, frame limits and all
    /// other method bytes. Replace the entire ABC to change exception ranges.
    pub fn replace_method(&mut self, index: usize, method: usize, code: &[u8]) -> Result<()> {
        let data = self.abc_data(index)?;
        let abc = Abc::parse(data).map_err(invalid)?;
        let body = abc
            .body(method)
            .ok_or_else(|| invalid("missing ABC method body"))?;
        if !body.exceptions.is_empty() && body.code.len() != code.len() {
            return Err(invalid(
                "changing exception ranges requires a full ABC replacement",
            ));
        }
        let size = (data.len() - body.code.len()).saturating_add(code.len());
        if size > MAX_SCRIPT {
            return Err(RffdError::Limit("replacement script size"));
        }
        let mut updated = Vec::with_capacity(size + 5);
        updated.extend(&data[..body.length_offset]);
        let mut n = code.len();
        while n >= 128 {
            updated.push((n as u8 & 127) | 128);
            n >>= 7;
        }
        updated.push(n as u8);
        updated.extend(code);
        updated.extend(&data[body.code_offset + body.code.len()..]);
        self.replace_item(index, &updated, Some(method))
    }

    pub fn replace_file(&mut self, index: usize, method: Option<usize>, path: &Path) -> Result<()> {
        let (tag, _) = self.original(index)?;
        let limit = Replacement::for_code(tag.code)
            .ok_or_else(|| invalid("unsupported tag"))?
            .limit();
        let mut bytes = Vec::new();
        File::open(path)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(RffdError::Limit("replacement file size"));
        }
        match method {
            Some(m) => self.replace_method(index, m, &bytes),
            None => self.replace(index, &bytes),
        }
    }

    /// Replace a top-level binary blob, action stream, ABC, image or shape.
    /// Keep the target's ID, action context and ABC flags/name, not the donor's.
    pub fn replace(&mut self, index: usize, bytes: &[u8]) -> Result<()> {
        self.replace_item(index, bytes, None)
    }

    fn replace_item(&mut self, index: usize, bytes: &[u8], method: Option<usize>) -> Result<()> {
        let (tag, original) = self.original(index)?;
        let kind = Replacement::for_code(tag.code).ok_or_else(|| invalid("unsupported tag"))?;
        if bytes.len() > kind.limit() {
            return Err(RffdError::Limit("replacement size"));
        }
        let version = self.source.header().version;
        let id = || {
            original
                .get(..2)
                .ok_or_else(|| invalid("missing character ID"))
        };
        let (code, payload) = match kind {
            Replacement::Image => image_payload(id()?, bytes, version)?,
            Replacement::Shape => {
                validate_shape(bytes, tag.code, &self.source)?;
                (tag.code, [id()?, &bytes[2..]].concat())
            }
            _ => {
                let prefix = &original[..prefix_len(tag.code, original)?];
                if prefix.len().saturating_add(bytes.len()) > MAX_PATCH {
                    return Err(RffdError::Limit("tag size"));
                }
                if kind == Replacement::Actions {
                    validate_actions(bytes, version)?;
                } else if kind == Replacement::Abc {
                    verify::abc(bytes, method).map_err(invalid)?;
                }
                (tag.code, [prefix, bytes].concat())
            }
        };
        if code == tag.code && payload == original {
            self.revert(index);
            return Ok(());
        }
        let updated = record(code, &payload, tag.data_offset - tag.header_offset == 6);
        let old = self
            .patches
            .get(&index)
            .map_or(tag.data_len + tag.data_offset - tag.header_offset, |r| {
                r.len()
            });
        let new_len = (self.body_len - old).saturating_add(updated.len());
        if new_len > DEFAULT_MAX_DECOMPRESSED_BYTES {
            return Err(RffdError::Limit("edited SWF size"));
        }
        self.patches.insert(index, updated.into());
        self.body_len = new_len;
        Ok(())
    }

    fn attributes_on_upgrade(&self, version: u8) -> Result<Vec<u8>> {
        if version < 8 || version == self.source.header().version {
            return Ok(Vec::new());
        }
        let mut flags = 0u32;
        for tag in self.source.tags() {
            match tag.code {
                69 if tag.index == 0 && tag.data_len == 4 => return Ok(Vec::new()),
                69 => return Err(invalid("invalid or misplaced FileAttributes")),
                72 | 82 if version >= 9 => flags |= 0x08,
                77 => flags |= 0x10,
                _ => {}
            }
        }
        Ok(record(69, &flags.to_le_bytes(), false))
    }

    fn segments<'a>(&'a self, attributes: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
        let body = self.source.body();
        let mut pos = self.source.tags_start_offset();
        let prefix = [&body[..pos], attributes];
        let records =
            self.patches
                .iter()
                .map(Some)
                .chain([None])
                .flat_map(move |patch| match patch {
                    Some((&i, data)) => {
                        let tag = &self.source.tags()[i];
                        let before = &body[pos..tag.header_offset];
                        pos = tag.data_offset + tag.data_len;
                        [before, data.as_ref()]
                    }
                    None => [&body[pos..], &[]],
                });
        prefix.into_iter().chain(records).filter(|s| !s.is_empty())
    }

    fn encode(
        &self,
        out: &mut (impl Write + Seek),
        compression: CompressionKind,
        version: u8,
        attributes: &[u8],
    ) -> Result<()> {
        out.write_all(compression.as_magic().as_bytes())?;
        out.write_all(&[version])?;
        out.write_all(&((self.body_len + attributes.len() + 8) as u32).to_le_bytes())?;
        match compression {
            CompressionKind::None => {
                for bytes in self.segments(attributes) {
                    out.write_all(bytes)?;
                }
            }
            CompressionKind::Zlib => {
                let mut stream = ZlibEncoder::new(&mut *out, Compression::default());
                for bytes in self.segments(attributes) {
                    stream.write_all(bytes)?;
                }
                stream.finish()?;
            }
            CompressionKind::Lzma => {
                out.write_all(&[0; 4])?;
                let mut reader = BufReader::new(Segments {
                    current: &[],
                    rest: self.segments(attributes),
                });
                let options = lzma_rs::compress::Options {
                    unpacked_size: lzma_rs::compress::UnpackedSize::SkipWritingToHeader,
                };
                lzma_rs::lzma_compress_with_options(&mut reader, out, &options)?;
                let size = out.stream_position()? - 17;
                out.seek(SeekFrom::Start(8))?;
                out.write_all(&(size as u32).to_le_bytes())?;
            }
        }
        out.flush()?;
        Ok(())
    }

    /// Reopen the temporary file and compare every uncompressed byte before
    /// publishing to a new path. Never overwrite a source, hard link or symlink.
    pub fn save_as(&self, path: &Path, compression: CompressionKind) -> Result<()> {
        self.save_with_version(path, compression, self.source.header().version)
    }

    pub fn save_with_version(
        &self,
        path: &Path,
        compression: CompressionKind,
        version: u8,
    ) -> Result<()> {
        self.source.validate_complete()?;
        let attributes = self.attributes_on_upgrade(version)?;
        if self.body_len + attributes.len() > DEFAULT_MAX_DECOMPRESSED_BYTES {
            return Err(RffdError::Limit("edited SWF size"));
        }
        let original = self.source.header();
        if version < original.version {
            return Err(invalid("cannot downgrade SWF version"));
        }
        match compression {
            CompressionKind::Zlib if version < 6 => {
                return Err(invalid("CWS requires SWF 6 or newer"));
            }
            CompressionKind::Lzma if version < 13 => {
                return Err(invalid("ZWS requires SWF 13 or newer"));
            }
            _ => {}
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = NamedTempFile::new_in(parent)?;
        self.encode(
            &mut BufWriter::new(temp.as_file_mut()),
            compression,
            version,
            &attributes,
        )?;
        temp.as_file().sync_all()?;
        {
            let output = SwfIndex::open(temp.path())?;
            output.validate_complete()?;
            let mut remaining = output.body();
            for bytes in self.segments(&attributes) {
                remaining = remaining
                    .strip_prefix(bytes)
                    .ok_or_else(|| invalid("output byte mismatch"))?;
            }
            if !remaining.is_empty()
                || output.tags().len()
                    != self.source.tags().len() + usize::from(!attributes.is_empty())
                || output.header().compression != compression
                || output.header().version != version
            {
                return Err(invalid("output verification failed"));
            }
        }
        temp.persist_noclobber(path).map_err(|e| e.error)?;
        Ok(())
    }
}

struct Segments<'a, I> {
    current: &'a [u8],
    rest: I,
}

impl<'a, I: Iterator<Item = &'a [u8]>> Read for Segments<'a, I> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.current.is_empty() {
            self.current = self.rest.next().unwrap_or_default();
        }
        self.current.read(buf)
    }
}
