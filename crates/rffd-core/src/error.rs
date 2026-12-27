use thiserror::Error;

/// Unified error type for `rffd-core` operations.
#[derive(Debug, Error)]
pub enum RffdError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid SWF magic signature: expected FWS, CWS, or ZWS")]
    InvalidSignature,

    #[error("truncated SWF header or stream at offset {offset}")]
    Truncated { offset: usize },

    #[error("invalid SWF: {0}")]
    InvalidMovie(String),

    #[error("resource limit exceeded: {0}")]
    Limit(&'static str),

    #[error("decompression error ({codec}): {message}")]
    Decompression {
        codec: &'static str,
        message: String,
    },

    #[error("decompressed SWF exceeds safety limit ({limit} bytes)")]
    DecompressionLimitExceeded { limit: usize },

    #[error("tag index {index} out of bounds (total tags: {total})")]
    TagOutOfBounds { index: usize, total: usize },

    #[error("failed to decode tag #{index} (code {code}): {message}")]
    TagDecode {
        index: usize,
        code: u16,
        message: String,
    },

    #[error("malformed ABC bytecode at offset 0x{offset:x}: {message}")]
    AbcFormat { offset: usize, message: String },

    #[error("malformed AVM1 bytecode at offset 0x{offset:x}: {message}")]
    Avm1Format { offset: usize, message: String },

    #[error("image encoding error: {0}")]
    ImageEncode(String),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}
