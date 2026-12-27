use crate::{UnpackError, blobs, signature};
use flate2::{Decompress, FlushDecompress, Status, bufread::GzDecoder};
use rffd_core::{CompressionKind, DEFAULT_MAX_DECOMPRESSED_BYTES, SwfIndex};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct UnpackLimits {
    pub max_depth: usize,
    pub max_movies: usize,
    pub max_candidates: usize,
    pub max_movie_bytes: usize,
    pub max_total_bytes: usize,
}

impl Default for UnpackLimits {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_movies: 1024,
            max_candidates: 4096,
            max_movie_bytes: 128 << 20,
            max_total_bytes: 256 << 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    Raw,
    Zlib,
    Gzip,
    Zip,
}

impl Container {
    pub(super) fn detect(data: &[u8]) -> Self {
        match data {
            [cmf, flags, ..]
                if cmf & 0x0f == 8
                    && cmf >> 4 <= 7
                    && u16::from_be_bytes([*cmf, *flags]).is_multiple_of(31) =>
            {
                Self::Zlib
            }
            [0x1f, 0x8b, 8, ..] => Self::Gzip,
            [b'P', b'K', 3, 4, ..] => Self::Zip,
            _ => Self::Raw,
        }
    }

    fn decode(self, input: &[u8], limit: usize, out: &mut Vec<u8>) -> io::Result<usize> {
        let used = if self == Self::Gzip {
            let mut stream = input;
            GzDecoder::new(&mut stream)
                .take((limit - out.len()) as u64 + 1)
                .read_to_end(out)?;
            input.len() - stream.len()
        } else {
            let mut decoder = Decompress::new(true);
            let mut buf = [0; 16384];
            while out.len() <= limit {
                let start = decoder.total_in() as usize;
                let capacity = (limit + 1 - out.len()).min(buf.len());
                let status = decoder.decompress(
                    &input[start..],
                    &mut buf[..capacity],
                    FlushDecompress::None,
                )?;
                let size = decoder.total_out() as usize - out.len();
                out.extend_from_slice(&buf[..size]);
                if status == Status::StreamEnd {
                    break;
                }
                if size == 0 && decoder.total_in() as usize == start {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated zlib wrapper",
                    ));
                }
            }
            decoder.total_in() as usize
        };
        if out.len() > limit {
            return Err(io::Error::other("wrapper expansion limit"));
        }
        Ok(used)
    }
}

// CWS has no encoded length field. Probe only new bytes between members so a
// split stream costs one candidate, without repeatedly inflating its prefix.
fn incomplete_cws(probe: &mut Decompress, input: &[u8], expected: usize) -> bool {
    let mut scratch = [0; 8192];
    loop {
        let pos = probe.total_in() as usize;
        let size = probe.total_out();
        let result = probe.decompress(&input[pos..], &mut scratch, FlushDecompress::None);
        if matches!(result, Ok(Status::StreamEnd) | Err(_)) || probe.total_out() > expected as u64 {
            return false;
        }
        if pos == probe.total_in() as usize && size == probe.total_out() {
            return true;
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Extraction {
    pub id: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    pub tag_index: usize,
    pub character_id: u16,
    pub container: Container,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zip_entry: Option<usize>,
    /// Relative to the start of the blob after wrapper decompression.
    pub offset: usize,
    pub compression: &'static str,
    pub version: u8,
    pub encoded_bytes: usize,
    pub uncompressed_bytes: usize,
    pub sha256: String,
    pub file: String,
    pub duplicate_of: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Issue {
    pub parent: Option<usize>,
    pub tag_index: usize,
    pub container: Container,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zip_entry: Option<usize>,
    pub offset: usize,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub limits: UnpackLimits,
    /// Top-level bundle records have no enclosing SWF tag or character.
    pub bundle: bool,
    pub movies: Vec<Extraction>,
    pub issues: Vec<Issue>,
    pub attempts: usize,
    pub charged_bytes: usize,
    pub written_bytes: usize,
    pub stopped: Option<&'static str>,
}

#[derive(Clone, Copy)]
struct Origin {
    parent: Option<usize>,
    depth: usize,
    tag_index: usize,
    character_id: u16,
    container: Container,
    zip_entry: Option<usize>,
}

#[derive(Clone, Copy)]
enum Root<'a> {
    Movie(&'a SwfIndex),
    Bundle(&'a Path),
}

struct Walker<F> {
    report: Manifest,
    seen: HashMap<String, (usize, usize)>,
    tags_left: usize,
    visit: F,
}

impl<F: FnMut(&Extraction, &[u8]) -> Result<(), UnpackError>> Walker<F> {
    fn issue(&mut self, origin: Origin, offset: usize, reason: impl ToString) {
        self.report.issues.push(Issue {
            parent: origin.parent,
            tag_index: origin.tag_index,
            container: origin.container,
            zip_entry: origin.zip_entry,
            offset,
            reason: reason.to_string(),
        });
    }

    fn allowance(&mut self) -> Option<usize> {
        let report = &mut self.report;
        let limits = report.limits;
        let remaining = limits.max_total_bytes.saturating_sub(report.charged_bytes);
        if report.movies.len() >= limits.max_movies {
            report.stopped = Some("movie count");
        } else if report.attempts >= limits.max_candidates {
            report.stopped = Some("candidate count");
        } else if remaining == 0 {
            report.stopped = Some("total bytes");
        }
        if report.stopped.is_some() {
            return None;
        }
        report.attempts += 1;
        Some(remaining.min(limits.max_movie_bytes))
    }

    fn walk(
        &mut self,
        index: &SwfIndex,
        parent: Option<usize>,
        depth: usize,
    ) -> Result<(), UnpackError> {
        for (tag_index, character_id, data) in blobs(index) {
            if self.report.stopped.is_some() {
                break;
            }
            let origin = Origin {
                parent,
                depth,
                tag_index,
                character_id,
                container: Container::detect(data),
                zip_entry: None,
            };
            if depth > self.report.limits.max_depth {
                if origin.container != Container::Raw || signature(data, 0).is_some() {
                    if self.allowance().is_none() {
                        break;
                    }
                    self.issue(origin, 0, "nesting depth limit");
                }
                continue;
            }
            self.blob(origin, data)?;
        }
        Ok(())
    }

    fn bundle(&mut self, path: &Path) -> Result<(), UnpackError> {
        let file = fs::File::open(path)?;
        let cap = DEFAULT_MAX_DECOMPRESSED_BYTES as u64;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular bundle up to 512 MiB",
            )
            .into());
        }
        let mut reader = BufReader::new(file.take(cap + 1));
        let origin = Origin {
            parent: None,
            depth: 1,
            tag_index: 0,
            character_id: 0,
            container: Container::detect(reader.fill_buf()?),
            zip_entry: None,
        };
        if self.report.limits.max_depth == 0 {
            self.issue(origin, 0, "nesting depth limit");
            return Ok(());
        }
        if origin.container == Container::Zip {
            return self.zip(origin, reader);
        }
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        if data.len() as u64 > cap {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "bundle grew past 512 MiB").into(),
            );
        }
        self.blob(origin, &data)
    }

    // Walk local headers without allocating an untrusted central directory.
    // Archive names never become filesystem paths, even for stored entries.
    fn zip(&mut self, mut origin: Origin, mut reader: impl Read) -> Result<(), UnpackError> {
        for i in 0.. {
            if self.report.stopped.is_some() {
                break;
            }
            origin.zip_entry = Some(i);
            let mut header = [0; 30];
            let read = reader.read_exact(&mut header);
            if read.is_ok() && &header[..4] == b"PK\x01\x02" {
                break;
            }
            let Some(limit) = self.allowance() else { break };
            if let Err(e) = read {
                self.issue(origin, 0, e);
                break;
            }
            // The stream API errors before constructing a draining ZipFile for
            // unsupported methods. Skip only when the local boundary is known.
            let method = u16::from_le_bytes([header[8], header[9]]);
            let compressed = u32::from_le_bytes([header[18], header[19], header[20], header[21]]);
            if &header[..4] == b"PK\x03\x04"
                && !matches!(method, 0 | 8)
                && header[6] & 0x09 == 0
                && compressed != u32::MAX
            {
                let name = u16::from_le_bytes([header[26], header[27]]);
                let extra = u16::from_le_bytes([header[28], header[29]]);
                let skip = u64::from(compressed) + u64::from(name) + u64::from(extra);
                self.issue(
                    origin,
                    0,
                    format!("unsupported ZIP compression method {method}"),
                );
                if io::copy(&mut reader.by_ref().take(skip), &mut io::sink())? != skip {
                    break;
                }
                continue;
            }
            let mut stream = header.as_slice().chain(&mut reader);
            let entry = match zip::read::read_zipfile_from_stream(&mut stream) {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(e) => {
                    self.issue(origin, 0, e);
                    break;
                }
            };
            let declared = entry.size();
            if declared > limit as u64 {
                self.issue(origin, 0, "ZIP entry exceeds remaining byte budget");
                continue;
            }
            let mut bytes = Vec::new();
            let result = entry.take(declared + 1).read_to_end(&mut bytes);
            self.report.charged_bytes += bytes.len().min(limit);
            if let Err(e) = result {
                self.issue(origin, 0, e);
            } else if bytes.len() as u64 != declared {
                self.issue(origin, 0, "incorrect ZIP entry length");
            } else {
                self.scan(origin, &bytes, 0, None)?;
            }
        }
        Ok(())
    }

    fn blob(&mut self, mut origin: Origin, data: &[u8]) -> Result<(), UnpackError> {
        let container = origin.container;
        if container == Container::Zip {
            return self.zip(origin, data);
        }
        let mut raw_start = 0;
        if container != Container::Raw {
            let mut decoded = Vec::new();
            let mut cursor = 0;
            let mut probe = None;
            while let Some(limit) = self.allowance() {
                let prior = decoded.len();
                let cap = (prior + limit).min(self.report.limits.max_movie_bytes);
                let input = &data[raw_start..];
                let result = container.decode(&input[..input.len().min(limit)], cap, &mut decoded);
                self.report.charged_bytes += (decoded.len() - prior).min(cap - prior);
                match result {
                    Ok(used) => raw_start += used,
                    Err(e) => {
                        decoded.truncate(prior);
                        self.issue(origin, raw_start, e);
                        break;
                    }
                }
                if container != Container::Gzip
                    || Container::detect(&data[raw_start..]) != Container::Gzip
                {
                    break;
                }
                // Visit complete movies before another member spends their budget.
                let decoder = probe.get_or_insert_with(|| Decompress::new(true));
                cursor = self.scan(origin, &decoded, cursor, Some(decoder))?;
            }
            self.scan(origin, &decoded, cursor, None)?;
            origin.container = Container::Raw;
        }
        self.scan(origin, data, raw_start, None)?;
        Ok(())
    }

    fn scan(
        &mut self,
        origin: Origin,
        data: &[u8],
        mut start: usize,
        mut more: Option<&mut Decompress>,
    ) -> Result<usize, UnpackError> {
        while let Some((offset, kind)) = signature(data, start) {
            let input = &data[offset..];
            if more.is_some() && input.len() < 8 {
                return Ok(offset);
            }
            let Some(limit) = self.allowance() else { break };
            start = offset + 3;
            let Some(head) = input.first_chunk::<8>() else {
                self.issue(origin, offset, "truncated movie header");
                break;
            };
            let declared = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            if !(1..=60).contains(&head[3]) || declared < 15 {
                self.issue(origin, offset, "invalid version or length");
                continue;
            }
            if declared > limit {
                if let Some(probe) = more.as_deref_mut()
                    && kind == CompressionKind::Zlib
                {
                    probe.reset(true);
                }
                self.issue(origin, offset, "movie exceeds remaining byte budget");
                continue;
            }
            if let Some(probe) = more.as_deref_mut() {
                let partial = match kind {
                    CompressionKind::None => input.len() < declared,
                    CompressionKind::Lzma => input[8..].first_chunk::<4>().is_none_or(|bytes| {
                        input.len() < (u32::from_le_bytes(*bytes) as usize).saturating_add(17)
                    }),
                    CompressionKind::Zlib => {
                        input.len() < limit && incomplete_cws(probe, &input[8..], declared - 8)
                    }
                };
                if partial {
                    self.report.attempts -= 1;
                    return Ok(offset);
                }
                if kind == CompressionKind::Zlib {
                    probe.reset(true);
                }
            }
            // Charge failed as well as successful expansion attempts.
            self.report.charged_bytes += declared;
            let (child, used) = match SwfIndex::from_prefix(&input[..input.len().min(limit)], limit)
            {
                Ok(movie) => movie,
                Err(e) => {
                    self.issue(origin, offset, e);
                    continue;
                }
            };
            self.report.charged_bytes += used.saturating_sub(declared);
            let Some(left) = self.tags_left.checked_sub(child.tags().len()) else {
                self.report.stopped = Some("aggregate tag count");
                break;
            };
            self.tags_left = left;
            start = offset + used;
            let bytes = &input[..used];
            let sha256 = format!("{:x}", Sha256::digest(bytes));
            let id = self.report.movies.len();
            let prior = self.seen.get(&sha256).copied();
            let file = match prior {
                Some((first, _)) => self.report.movies[first].file.clone(),
                None => format!(
                    "movie_{id:04}_tag{}_id{}.swf",
                    origin.tag_index, origin.character_id
                ),
            };
            let entry = Extraction {
                id,
                parent: origin.parent,
                depth: origin.depth,
                tag_index: origin.tag_index,
                character_id: origin.character_id,
                container: origin.container,
                zip_entry: origin.zip_entry,
                offset,
                compression: child.header().compression.as_magic(),
                version: child.header().version,
                encoded_bytes: used,
                uncompressed_bytes: declared,
                sha256: sha256.clone(),
                file,
                duplicate_of: prior.map(|p| p.0),
            };
            if prior.is_none() {
                (self.visit)(&entry, bytes)?;
                self.report.written_bytes += used;
            }
            self.report.movies.push(entry);
            if prior.is_none_or(|(_, depth)| origin.depth < depth) {
                self.seen
                    .insert(sha256, (prior.map_or(id, |p| p.0), origin.depth));
                self.walk(&child, Some(id), origin.depth + 1)?;
            }
            if self.report.stopped.is_some() {
                break;
            }
        }
        // Keep a possible one- or two-byte signature prefix across the boundary.
        Ok(start.max(data.len().saturating_sub(2)))
    }
}

/// Call the visitor once per distinct validated movie, in depth-first order.
pub fn visit_nested(
    index: &SwfIndex,
    limits: UnpackLimits,
    visit: impl FnMut(&Extraction, &[u8]) -> Result<(), UnpackError>,
) -> Result<Manifest, UnpackError> {
    visit_root(Root::Movie(index), limits, visit)
}

fn visit_root(
    root: Root<'_>,
    mut limits: UnpackLimits,
    visit: impl FnMut(&Extraction, &[u8]) -> Result<(), UnpackError>,
) -> Result<Manifest, UnpackError> {
    limits.max_depth = limits.max_depth.min(24);
    limits.max_movie_bytes = limits.max_movie_bytes.min(DEFAULT_MAX_DECOMPRESSED_BYTES);
    limits.max_candidates = limits.max_candidates.min(65_536);
    limits.max_total_bytes = limits.max_total_bytes.min(DEFAULT_MAX_DECOMPRESSED_BYTES);
    let mut walker = Walker {
        report: Manifest {
            limits,
            bundle: matches!(root, Root::Bundle(_)),
            movies: Vec::new(),
            issues: Vec::new(),
            attempts: 0,
            charged_bytes: 0,
            written_bytes: 0,
            stopped: None,
        },
        seen: HashMap::new(),
        tags_left: 1_000_000,
        visit,
    };
    match root {
        Root::Movie(index) => {
            index.validate_complete()?;
            walker.walk(index, None, 1)?;
        }
        Root::Bundle(path) => walker.bundle(path)?,
    }
    Ok(walker.report)
}

fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

/// Write validated, unchanged streams under generated names and publish the
/// manifest last. Never follow or replace a pre-existing destination file.
pub fn extract_nested(
    index: &SwfIndex,
    output: &Path,
    limits: UnpackLimits,
) -> Result<Manifest, UnpackError> {
    extract(Root::Movie(index), output, limits)
}

/// Scan a non-SWF binary or an unencrypted ZIP with local entry lengths.
pub fn extract_bundle(
    path: &Path,
    output: &Path,
    limits: UnpackLimits,
) -> Result<Manifest, UnpackError> {
    extract(Root::Bundle(path), output, limits)
}

fn extract(root: Root<'_>, output: &Path, limits: UnpackLimits) -> Result<Manifest, UnpackError> {
    fs::create_dir_all(output)?;
    if fs::read_dir(output)?.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "unpack needs an empty directory",
        )
        .into());
    }
    let report = visit_root(root, limits, |entry, bytes| {
        publish(&output.join(&entry.file), bytes)?;
        Ok(())
    })?;
    publish(
        &output.join("manifest.json"),
        &serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}
