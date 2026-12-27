use rffd_core::{CompressionKind, SwfIndex};
use rffd_unpack::{NestedSwfUnpacker, UnpackerPlugin, scan_nested_swfs};
use swf::{
    Compression as SwfCompression, DefineBinaryData, FileAttributes, Fixed8, Header, Rectangle,
    Tag, Twips,
};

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
