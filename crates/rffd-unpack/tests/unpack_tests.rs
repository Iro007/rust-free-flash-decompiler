use rffd_core::{CompressionKind, SwfIndex};
use rffd_unpack::{
    Container, NestedSwfUnpacker, UnpackLimits, UnpackerPlugin, extract_bundle, extract_nested,
    scan_nested_swfs, visit_nested,
};
use std::{fs, io::Write};
use swf::{
    Compression as SwfCompression, DefineBinaryData, FileAttributes, Fixed8, Header, Rectangle,
    Tag, Twips,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn movie(compression: SwfCompression, blobs: &[&[u8]]) -> Result<Vec<u8>> {
    let header = Header {
        compression,
        version: 14,
        stage_size: Rectangle::default(),
        frame_rate: Fixed8::from_f32(24.0),
        num_frames: 1,
    };
    let mut tags = Vec::new();
    for (i, data) in blobs.iter().enumerate() {
        tags.push(Tag::DefineBinaryData(DefineBinaryData {
            id: i as u16 + 1,
            data,
        }));
    }
    tags.push(Tag::ShowFrame);
    let mut out = Vec::new();
    swf::write::write_swf(&header, &tags, &mut out)?;
    Ok(out)
}

fn archive(data: &[u8]) -> Result<Vec<u8>> {
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file(
        "../outside.swf",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )?;
    zip.write_all(data)?;
    zip.start_file(
        "second.bin",
        SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
    )?;
    zip.write_all(b"inside")?;
    zip.write_all(data)?;
    Ok(zip.finish()?.into_inner())
}

#[test]
fn streams_zip_members_without_using_their_names() -> Result {
    let dir = tempfile::tempdir()?;
    let data = movie(SwfCompression::Lzma, &[])?;
    let zip = archive(&data)?;
    let path = dir.path().join("sample.zip");
    let out = dir.path().join("out");
    fs::write(&path, &zip)?;
    let result = extract_bundle(&path, &out, UnpackLimits::default())?;
    assert!(result.bundle && result.issues.is_empty() && result.stopped.is_none());
    assert_eq!(result.movies.len(), 2);
    assert_eq!(result.movies[0].container, Container::Zip);
    assert_eq!(result.movies[0].zip_entry, Some(0));
    assert_eq!(result.movies[1].zip_entry, Some(1));
    assert_eq!(result.movies[1].offset, 6);
    assert_eq!(result.movies[1].duplicate_of, Some(0));
    assert_eq!(fs::read(out.join(&result.movies[0].file))?, data);
    assert!(!dir.path().join("outside.swf").exists());
    let outer = SwfIndex::from_bytes(&movie(SwfCompression::Zlib, &[&zip])?)?;
    let report = visit_nested(&outer, UnpackLimits::default(), |_, _| Ok(()))?;
    assert!(!report.bundle);
    assert_eq!(report.movies.len(), 2);
    assert_eq!(report.movies[0].character_id, 1);
    Ok(())
}

#[test]
fn unsupported_zip_method_does_not_hide_the_next_entry() -> Result {
    let data = movie(SwfCompression::None, &[])?;
    let mut zip = archive(&data)?;
    zip[8..10].copy_from_slice(&12u16.to_le_bytes());
    let outer = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&zip])?)?;
    let result = visit_nested(&outer, UnpackLimits::default(), |_, bytes| {
        assert_eq!(bytes, data);
        Ok(())
    })?;
    assert_eq!(result.issues.len(), 1);
    assert_eq!(result.issues[0].zip_entry, Some(0));
    assert_eq!(result.movies.len(), 1);
    assert_eq!(result.movies[0].zip_entry, Some(1));
    assert_eq!(result.attempts, 3);
    Ok(())
}

#[test]
fn zip_checks_sizes_crc_limits_and_rejects_protected_entries() -> Result {
    let data = movie(SwfCompression::None, &[])?;
    let zip = archive(&data)?;
    let scan = |bytes: &[u8], limits| {
        let outer = SwfIndex::from_bytes(&movie(SwfCompression::None, &[bytes])?)?;
        Ok::<_, Box<dyn std::error::Error>>(visit_nested(&outer, limits, |_, _| Ok(()))?)
    };
    for field in [14, 22] {
        let mut bad = zip.clone();
        bad[field] ^= 1;
        let result = scan(&bad, UnpackLimits::default())?;
        assert_eq!(result.issues.len(), 1);
        assert_eq!(result.movies.len(), 1);
        assert_eq!(result.movies[0].zip_entry, Some(1));
    }
    for flag in [1, 8] {
        let mut unsupported = zip.clone();
        unsupported[6] |= flag;
        let result = scan(&unsupported, UnpackLimits::default())?;
        assert!(result.movies.is_empty());
        assert_eq!(result.issues.len(), 1);
    }
    let capped = scan(
        &zip,
        UnpackLimits {
            max_total_bytes: data.len(),
            ..Default::default()
        },
    )?;
    assert!(capped.movies.is_empty());
    assert_eq!(capped.charged_bytes, data.len());
    assert_eq!(capped.stopped, Some("total bytes"));
    let capped = scan(
        &zip,
        UnpackLimits {
            max_candidates: 1,
            ..Default::default()
        },
    )?;
    assert!(capped.movies.is_empty());
    assert_eq!(capped.stopped, Some("candidate count"));
    for n in 4..zip.len() {
        scan(&zip[..n], UnpackLimits::default())?;
    }
    let truncated = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&zip[..4]; 10])?)?;
    let report = visit_nested(
        &truncated,
        UnpackLimits {
            max_candidates: 3,
            ..Default::default()
        },
        |_, _| Ok(()),
    )?;
    assert_eq!(report.issues.len(), 3);
    assert_eq!(report.stopped, Some("candidate count"));
    Ok(())
}

#[test]
fn binary_bundles_preserve_adjacent_stream_boundaries_and_nested_provenance() -> Result {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sample.bin");
    let out = dir.path().join("out");
    let a = movie(SwfCompression::None, &[])?;
    let b = movie(SwfCompression::Zlib, &[&a])?;
    let c = movie(SwfCompression::Lzma, &[])?;
    fs::write(&path, [b"bundle".as_slice(), &b, &c, &a, b"tail"].concat())?;
    let report = extract_bundle(&path, &out, UnpackLimits::default())?;
    assert!(report.bundle && report.issues.is_empty());
    assert_eq!(report.movies.len(), 4);
    assert_eq!(report.movies[1].parent, Some(0));
    assert_eq!(report.movies[2].offset, 6 + b.len());
    assert_eq!(report.movies[3].duplicate_of, Some(1));
    for (item, expected) in report.movies.iter().zip([&b, &a, &c, &a]) {
        assert_eq!(&fs::read(out.join(&item.file))?, expected);
    }
    assert!(extract_bundle(&path, &out, UnpackLimits::default()).is_err());
    Ok(())
}

#[test]
fn recursive_manifest_preserves_streams_and_occurrences() -> Result {
    let leaf = movie(SwfCompression::Lzma, &[])?;
    let parent = movie(SwfCompression::Zlib, &[&leaf])?;
    let mut blob = b"junkFWS\x09\xfe\xff\xff\xff".to_vec();
    let start = blob.len();
    blob.extend(&parent);
    blob.extend(&leaf);
    blob.extend(b"trailing");
    let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&blob, &parent])?)?;
    let folder = tempfile::tempdir()?;
    let report = extract_nested(&index, folder.path(), UnpackLimits::default())?;
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.movies.len(), 4);
    assert_eq!(report.written_bytes, parent.len() + leaf.len());
    for (i, (bytes, offset, parent_id, duplicate)) in [
        (&parent, start, None, None),
        (&leaf, 0, Some(0), None),
        (&leaf, start + parent.len(), None, Some(1)),
        (&parent, 0, None, Some(0)),
    ]
    .into_iter()
    .enumerate()
    {
        let entry = &report.movies[i];
        assert_eq!(
            (entry.offset, entry.parent, entry.duplicate_of),
            (offset, parent_id, duplicate)
        );
        assert_eq!(&fs::read(folder.path().join(&entry.file))?, bytes);
        assert_eq!(entry.sha256.len(), 64);
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.path().join("manifest.json"))?)?;
    assert_eq!(manifest["movies"][1]["compression"], "ZWS");
    assert!(extract_nested(&index, folder.path(), UnpackLimits::default()).is_err());
    Ok(())
}

#[test]
fn wrapper_validation_and_limits_are_aggregate() -> Result {
    use flate2::{
        Compression,
        write::{GzEncoder, ZlibEncoder},
    };
    let a = movie(SwfCompression::None, &[])?;
    let b = movie(SwfCompression::Zlib, &[])?;
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&a)?;
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(b"marker")?;
    z.write_all(&b)?;
    let z = z.finish()?;
    let gz = gz.finish()?;
    let outer = movie(
        SwfCompression::None,
        &[&z, &gz, &z[..z.len() - 2], &gz[..gz.len() - 1]],
    )?;
    let index = SwfIndex::from_bytes(&outer)?;
    let mut output = vec![];
    let report = visit_nested(&index, UnpackLimits::default(), |entry, bytes| {
        output.push((entry.container, entry.offset, bytes.to_vec()));
        Ok(())
    })?;
    assert_eq!(output, [(Container::Zlib, 6, b), (Container::Gzip, 0, a)]);
    assert_eq!(report.issues.len(), 2);
    let report = visit_nested(
        &index,
        UnpackLimits {
            max_total_bytes: 12,
            ..Default::default()
        },
        |_, _| Ok(()),
    )?;
    assert!(report.movies.is_empty() && report.charged_bytes <= 12);
    let report = visit_nested(
        &index,
        UnpackLimits {
            max_movies: 1,
            ..Default::default()
        },
        |_, _| Ok(()),
    )?;
    assert_eq!(report.movies.len(), 1);
    assert_eq!(report.stopped, Some("movie count"));
    Ok(())
}

#[test]
fn zlib_window_sizes_are_not_fixed_to_32k() -> Result {
    use flate2::{Compression, write::ZlibEncoder};
    let inner = movie(SwfCompression::None, &[])?;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&inner)?;
    let mut z = encoder.finish()?;
    for bits in 0..=7 {
        z[0] = (bits << 4) | 8;
        z[1] = 31 - ((u16::from(z[0]) << 8) % 31) as u8;
        let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&z])?)?;
        let report = visit_nested(&index, UnpackLimits::default(), |_, b| {
            assert_eq!(b, inner);
            Ok(())
        })?;
        assert_eq!(report.movies.len(), 1, "CINFO={bits}");
        assert_eq!(report.movies[0].container, Container::Zlib);
        z[1] ^= 1;
        let invalid = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&z])?)?;
        assert_eq!(
            visit_nested(&invalid, UnpackLimits::default(), |_, _| Ok(()))?.attempts,
            0
        );
    }
    Ok(())
}

#[test]
fn first_gzip_movie_has_priority_over_later_members() -> Result {
    use flate2::{Compression, write::GzEncoder};
    let first = movie(SwfCompression::None, &[&[0; 256]])?;
    let mut blob = Vec::new();
    for part in [&first[..], &[0; 2048]] {
        let mut gz = GzEncoder::new(&mut blob, Compression::default());
        gz.write_all(part)?;
        gz.finish()?;
    }
    let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&blob])?)?;
    for (max_candidates, max_total_bytes, stop) in [
        (2, 8192, "candidate count"),
        (10, 2 * first.len(), "total bytes"),
    ] {
        let limits = UnpackLimits {
            max_candidates,
            max_total_bytes,
            ..Default::default()
        };
        let report = visit_nested(&index, limits, |_, child| {
            assert_eq!(child, first);
            Ok(())
        })?;
        assert_eq!(report.movies.len(), 1);
        assert_eq!(report.stopped, Some(stop));
        assert_eq!(report.charged_bytes, 2 * first.len());
        assert_eq!(report.attempts, 2);
    }
    Ok(())
}

#[test]
fn split_cws_is_charged_once_even_across_many_members() -> Result {
    use flate2::{Compression, write::GzEncoder};
    let inner = movie(SwfCompression::Zlib, &[&[0; 1024]])?;
    let declared = u32::from_le_bytes(inner[4..8].try_into()?) as usize;
    for chunk in [1, inner.len() / 2 + 1] {
        let mut blob = Vec::new();
        for part in inner.chunks(chunk) {
            let mut gz = GzEncoder::new(&mut blob, Compression::default());
            gz.write_all(part)?;
            gz.finish()?;
        }
        let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&blob])?)?;
        let limits = UnpackLimits {
            max_candidates: inner.len().div_ceil(chunk) + 1,
            max_total_bytes: inner.len() + declared,
            ..Default::default()
        };
        let report = visit_nested(&index, limits, |_, bytes| {
            assert_eq!(bytes, inner);
            Ok(())
        })?;
        assert_eq!(report.movies.len(), 1);
        assert!(report.issues.is_empty());
        assert_eq!(report.attempts, limits.max_candidates);
        assert_eq!(report.charged_bytes, limits.max_total_bytes);
    }
    Ok(())
}

#[test]
fn gzip_member_boundaries_preserve_partial_headers_and_movies() -> Result {
    use flate2::{Compression, write::GzEncoder};
    let sibling = movie(SwfCompression::None, &[])?;
    for kind in [
        SwfCompression::None,
        SwfCompression::Zlib,
        SwfCompression::Lzma,
    ] {
        let inner = movie(kind, &[])?;
        for split in 0..=inner.len() {
            let mut blob = Vec::new();
            for part in [&sibling[..], &inner[..split], &inner[split..], &sibling] {
                let mut gz = GzEncoder::new(&mut blob, Compression::default());
                gz.write_all(part)?;
                gz.finish()?;
            }
            let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&blob])?)?;
            let report = visit_nested(&index, UnpackLimits::default(), |_, _| Ok(()))?;
            assert!(
                report.issues.is_empty(),
                "{kind:?} at {split}: {:?}",
                report.issues
            );
            assert_eq!(
                report.movies.iter().map(|m| m.offset).collect::<Vec<_>>(),
                [0, sibling.len(), sibling.len() + inner.len()],
                "{kind:?} at {split}"
            );
        }
    }
    Ok(())
}

#[test]
fn gzip_members_share_a_stream_and_leave_a_raw_trailer() -> Result {
    use flate2::{Compression, write::GzEncoder};
    let a = movie(SwfCompression::Zlib, &[])?;
    let b = movie(SwfCompression::None, &[])?;
    let mut blob = vec![];
    for part in [b"prefix".as_slice(), &a[..9], &a[9..], &b] {
        let mut gz = GzEncoder::new(&mut blob, Compression::default());
        gz.write_all(part)?;
        gz.finish()?;
    }
    let trailer = blob.len();
    blob.extend(&a);
    let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&blob])?)?;
    let report = visit_nested(&index, UnpackLimits::default(), |_, _| Ok(()))?;
    assert_eq!(
        report
            .movies
            .iter()
            .map(|m| (m.container, m.offset))
            .collect::<Vec<_>>(),
        [
            (Container::Gzip, 6),
            (Container::Gzip, 6 + a.len()),
            (Container::Raw, trailer)
        ]
    );
    let report = visit_nested(
        &index,
        UnpackLimits {
            max_candidates: 2,
            ..Default::default()
        },
        |_, _| Ok(()),
    )?;
    assert_eq!(report.stopped, Some("candidate count"));
    assert_eq!(report.attempts, 2);
    Ok(())
}

#[test]
fn bad_length_and_fake_headers_do_not_hide_later_siblings() -> Result {
    let good = movie(SwfCompression::None, &[])?;
    let mut fake = good.clone();
    fake[4..8].copy_from_slice(&(2 * good.len() as u32).to_le_bytes());
    fake.extend(&good);
    let mut header_spam = b"CWS\x0a\x0f\x00\x00\x00".repeat(100);
    header_spam.extend(b"FWS");
    let index = SwfIndex::from_bytes(&movie(SwfCompression::None, &[&fake, &header_spam])?)?;
    let report = visit_nested(
        &index,
        UnpackLimits {
            max_candidates: 10,
            ..Default::default()
        },
        |_, bytes| {
            assert_eq!(bytes, good);
            Ok(())
        },
    )?;
    assert_eq!(report.movies.len(), 1);
    assert_eq!(report.issues.len(), 9);
    assert_eq!(report.stopped, Some("candidate count"));
    Ok(())
}

#[test]
fn depth_limit_does_not_leak_grandchildren_as_direct_children() -> Result {
    let mut data = movie(SwfCompression::None, &[])?;
    for _ in 0..12 {
        data = movie(SwfCompression::None, &[&data])?;
    }
    let index = SwfIndex::from_bytes(&data)?;
    let report = visit_nested(
        &index,
        UnpackLimits {
            max_depth: 3,
            ..Default::default()
        },
        |_, _| Ok(()),
    )?;
    assert_eq!(report.movies.len(), 3);
    assert_eq!(report.issues[0].reason, "nesting depth limit");
    assert_eq!(NestedSwfUnpacker.unpack(&index)?.len(), 1);
    Ok(())
}

#[test]
fn detects_and_unpacks_nested_swf_in_binary_data() {
    let inner_header = Header {
        compression: SwfCompression::None,
        version: 9,
        stage_size: Rectangle {
            x_min: Twips::ZERO,
            x_max: Twips::from_pixels(200.0),
            y_min: Twips::ZERO,
            y_max: Twips::from_pixels(200.0),
        },
        frame_rate: Fixed8::from_f32(24.0),
        num_frames: 1,
    };
    let mut inner_bytes = Vec::new();
    let _ = swf::write::write_swf(
        &inner_header,
        &[Tag::FileAttributes(FileAttributes::empty()), Tag::ShowFrame],
        &mut inner_bytes,
    );

    let outer_header = Header {
        compression: SwfCompression::None,
        version: 10,
        stage_size: inner_header.stage_size,
        frame_rate: Fixed8::from_f32(30.0),
        num_frames: 1,
    };
    let mut outer_bytes = Vec::new();
    let _ = swf::write::write_swf(
        &outer_header,
        &[
            Tag::FileAttributes(FileAttributes::IS_ACTION_SCRIPT_3),
            Tag::DefineBinaryData(DefineBinaryData {
                id: 7,
                data: &inner_bytes,
            }),
            Tag::ShowFrame,
        ],
        &mut outer_bytes,
    );

    let Ok(index) = SwfIndex::from_bytes(&outer_bytes) else {
        panic!("outer index failed");
    };
    let candidates = scan_nested_swfs(&index);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].character_id, 7);
    assert_eq!(candidates[0].compression, CompressionKind::None);
    assert_eq!(candidates[0].version, 9);

    let unpacker = NestedSwfUnpacker;
    assert!(unpacker.can_unpack(&index));
    let Ok(unpacked) = unpacker.unpack(&index) else {
        panic!("unpack failed");
    };
    assert_eq!(unpacked.len(), 1);
    let Ok(inner_index) = SwfIndex::from_bytes(&unpacked[0].bytes) else {
        panic!("unpacked inner SWF should parse cleanly");
    };
    assert_eq!(inner_index.header().version, 9);
}
