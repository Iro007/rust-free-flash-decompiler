pub mod abc;
pub mod avm1;
pub mod avm2;
pub mod bitmap;
pub mod editor;
pub mod error;
pub mod extract;
pub mod index;
pub mod opcode;
pub mod scripts;
pub mod svg;
mod verify;

pub use avm1::{Avm1Disasm, disassemble_avm1};
pub use avm2::{AbcDisasm, Instruction, MethodDisasm, disassemble_abc};
pub use bitmap::{Bitmap, BitmapLibrary};
pub use editor::{Replacement, SwfEditor};
pub use error::RffdError;
pub use extract::{AssetFilter, ExtractReport, extract_assets};
pub use index::{
    AvmKind, CompressionKind, DEFAULT_MAX_DECOMPRESSED_BYTES, SwfHeaderInfo, SwfIndex, TagEntry,
    peak_rss_kb, tag_code_name,
};
pub use scripts::{Script, Vm};
pub use svg::{shape_to_svg, shape_to_svg_with_bitmaps};
