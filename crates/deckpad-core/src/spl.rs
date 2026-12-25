//! Clean-room `.spl` (Soundpad soundlist) codec.
//!
//! Full schema details will be filled in during Phase 1 RE (`docs/re/spl-format.md`).

use crate::sound::{Category, SoundEntry};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SplError {
    #[error("unsupported or invalid .spl format: {0}")]
    InvalidFormat(String),
}

/// In-memory representation of a Soundpad `.spl` soundlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SoundList {
    pub categories: Vec<Category>,
    pub sounds: Vec<SoundEntry>,
}

impl SoundList {
    /// Placeholder parser; full XML/binary `.spl` parsing will be implemented from `docs/re/spl-format.md`.
    pub fn parse_spl(_bytes: &[u8]) -> Result<Self, SplError> {
        Err(SplError::InvalidFormat(
            "pending Phase 1 RE specification in docs/re/spl-format.md".into(),
        ))
    }
}
