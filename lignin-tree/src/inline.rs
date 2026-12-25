//! Bytes that are kept in place while they are few.

use std::{
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash as StdHash, Hasher},
    ops::Deref,
};

/// Bytes that are kept in place where there are no more than `N` of them
/// and no more than 255, and behind a box otherwise.
///
/// It reads as the slice of its bytes, and is compared, ordered and hashed
/// as that slice is, so a map that is keyed by it is asked with a slice.
/// The bytes of a staged node are kept so: a batch asks for no memory for
/// a key, a feature or an aggregate that fits.
#[derive(Clone)]
pub struct InlineBytes<const N: usize>(Held<N>);

#[derive(Clone)]
enum Held<const N: usize> {
    Here { len: u8, bytes: [u8; N] },
    Boxed(Box<[u8]>),
}

impl<const N: usize> InlineBytes<N> {
    /// A copy of `bytes`.
    pub fn new(bytes: &[u8]) -> Self {
        match u8::try_from(bytes.len()) {
            Ok(len) if bytes.len() <= N => {
                let mut here = [0; N];
                here[..bytes.len()].copy_from_slice(bytes);
                Self(Held::Here { len, bytes: here })
            }
            _ => Self(Held::Boxed(bytes.into())),
        }
    }

    /// Whether the bytes are kept in place, and not behind a box.
    pub const fn is_inline(&self) -> bool {
        matches!(self.0, Held::Here { .. })
    }

    /// The bytes.
    pub fn as_slice(&self) -> &[u8] {
        match &self.0 {
            Held::Here { len, bytes } => &bytes[..usize::from(*len)],
            Held::Boxed(bytes) => bytes,
        }
    }
}

impl<const N: usize> Deref for InlineBytes<N> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl<const N: usize> AsRef<[u8]> for InlineBytes<N> {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl<const N: usize> Borrow<[u8]> for InlineBytes<N> {
    fn borrow(&self) -> &[u8] {
        self
    }
}

impl<const N: usize> From<&[u8]> for InlineBytes<N> {
    fn from(bytes: &[u8]) -> Self {
        Self::new(bytes)
    }
}

impl<const N: usize> fmt::Debug for InlineBytes<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<const N: usize> PartialEq for InlineBytes<N> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<const N: usize> Eq for InlineBytes<N> {}

impl<const N: usize> PartialOrd for InlineBytes<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for InlineBytes<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<const N: usize> StdHash for InlineBytes<N> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}
