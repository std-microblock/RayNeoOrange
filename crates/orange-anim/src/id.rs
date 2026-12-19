//! Compile-time and runtime animation identifiers backed by 64-bit FNV-1a hashing.

/// Standard 64-bit FNV-1a offset basis.
pub const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// Standard 64-bit FNV-1a prime.
pub const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Stable 64-bit identifier for a retained animation slot inside [`crate::AnimBank`].
///
/// Identifiers can be computed at compile time via [`AnimId::from_str`],
/// [`AnimId::indexed`], or the [`crate::anim_id!`] macro with zero heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct AnimId(pub u64);

impl AnimId {
    /// Compute an [`AnimId`] from an arbitrary byte slice using 64-bit FNV-1a.
    #[inline]
    pub const fn from_bytes(bytes: &[u8]) -> Self {
        let mut hash = FNV1A_OFFSET_BASIS;
        let mut i = 0;
        while i < bytes.len() {
            hash ^= bytes[i] as u64;
            hash = hash.wrapping_mul(FNV1A_PRIME);
            i += 1;
        }
        Self(hash)
    }

    /// Compute an [`AnimId`] from a UTF-8 key string using 64-bit FNV-1a.
    #[inline]
    pub const fn from_str(s: &str) -> Self {
        Self::from_bytes(s.as_bytes())
    }

    /// Derive a unique [`AnimId`] for an indexed element (e.g., list row or tab item).
    ///
    /// Uses byte `0xFF` (never valid in UTF-8) as a domain separator between `base`
    /// and the little-endian `index` bytes so indexed IDs cannot collide with plain
    /// UTF-8 [`AnimId::from_str`] keys.
    #[inline]
    pub const fn indexed(base: &str, index: u32) -> Self {
        Self::from_str(base).with_index(index)
    }

    /// Mix an additional `u32` index into an existing [`AnimId`].
    #[inline]
    pub const fn with_index(self, index: u32) -> Self {
        let mut hash = self.0;
        // 0xFF never appears in valid UTF-8, ensuring domain separation.
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV1A_PRIME);
        let bytes = index.to_le_bytes();
        let mut i = 0;
        while i < 4 {
            hash ^= bytes[i] as u64;
            hash = hash.wrapping_mul(FNV1A_PRIME);
            i += 1;
        }
        Self(hash)
    }

    /// Mix an additional string sub-tag into an existing [`AnimId`].
    #[inline]
    pub const fn with_tag(self, tag: &str) -> Self {
        let mut hash = self.0;
        // 0xFE never appears in valid UTF-8, ensuring domain separation from `with_index`.
        hash ^= 0xfe;
        hash = hash.wrapping_mul(FNV1A_PRIME);
        let bytes = tag.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            hash ^= bytes[i] as u64;
            hash = hash.wrapping_mul(FNV1A_PRIME);
            i += 1;
        }
        Self(hash)
    }

    /// Return the underlying raw 64-bit hash value.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Ergonomic helper to construct an [`AnimId`] at compile time (when given string literals)
/// or at runtime.
///
/// # Forms
/// - `anim_id!("nav_pill_x")` -> compile-time [`AnimId::from_str`]
/// - `anim_id!("card_y", idx)` -> compile-time base hash + `idx` mixed via [`AnimId::with_index`]
/// - `anim_id!(dynamic_str)` -> runtime [`AnimId::from_str`]
/// - `anim_id!(dynamic_str, idx)` -> runtime [`AnimId::indexed`]
#[macro_export]
macro_rules! anim_id {
    ($key:literal) => {
        const { $crate::AnimId::from_str($key) }
    };
    ($key:literal, $index:expr) => {
        const { $crate::AnimId::from_str($key) }.with_index(($index) as u32)
    };
    ($key:expr) => {
        $crate::AnimId::from_str($key)
    };
    ($key:expr, $index:expr) => {
        $crate::AnimId::indexed($key, ($index) as u32)
    };
}
