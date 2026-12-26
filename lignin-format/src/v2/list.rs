//! Lists of fields of one width, read where they lie: the lists of a
//! write-back record and of the manifest.

use std::{fmt, marker::PhantomData};

use super::{
    error::Fault,
    ids::{Identity, NodePlace, PageNumber, Place},
};

/// A field of a list: what it is read from and written to, and what the
/// list is ordered by.
pub trait Item: Copy + fmt::Debug {
    /// Bytes the field takes.
    const LEN: usize;

    /// Reads the field from its bytes, which are [`Self::LEN`] long.
    fn read(bytes: &[u8]) -> Result<Self, Fault>;

    /// Appends the field's bytes.
    fn write(&self, out: &mut Vec<u8>);

    /// What a list of these is ordered by: it ascends, and no two fields
    /// of a list have one.
    fn order(&self) -> u64;
}

fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    let mut array = [0; N];
    array.copy_from_slice(&bytes[..N]);
    array
}

impl Item for Place {
    const LEN: usize = Place::ENCODED_LEN;

    fn read(bytes: &[u8]) -> Result<Self, Fault> {
        match Place::decode(array(bytes)) {
            Ok(Some(place)) => Ok(place),
            _ => Err(Fault::Place),
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.encode());
    }

    fn order(&self) -> u64 {
        u64::from(u32::from_le_bytes(self.encode()))
    }
}

/// A page number and the place its image has from now on, or no place for
/// a number that is given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePlace {
    /// The page's number.
    pub page: PageNumber,
    /// The place of its image, or `None` where the number is no longer in
    /// use.
    pub place: Option<Place>,
}

impl Item for PagePlace {
    const LEN: usize = PageNumber::ENCODED_LEN + Place::ENCODED_LEN;

    fn read(bytes: &[u8]) -> Result<Self, Fault> {
        Ok(Self {
            page: PageNumber::decode(array(bytes)).ok_or(Fault::NoPage)?,
            place: Place::decode(array(&bytes[4..])).map_err(|_| Fault::Place)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.page.encode());
        out.extend_from_slice(&Place::encode_optional(self.place));
    }

    fn order(&self) -> u64 {
        u64::from(self.page.get())
    }
}

/// A page that a load wrote and a commit adopted, with the place it was
/// written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adopted {
    /// The page's number.
    pub page: PageNumber,
    /// The place of its image.
    pub place: Place,
}

impl Item for Adopted {
    const LEN: usize = PageNumber::ENCODED_LEN + Place::ENCODED_LEN;

    fn read(bytes: &[u8]) -> Result<Self, Fault> {
        Ok(Self {
            page: PageNumber::decode(array(bytes)).ok_or(Fault::NoPage)?,
            place: Place::read(&bytes[4..])?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.page.encode());
        out.extend_from_slice(&self.place.encode());
    }

    fn order(&self) -> u64 {
        u64::from(self.page.get())
    }
}

/// A node and the place its record was given: its first, or a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    /// The node.
    pub identity: Identity,
    /// The place of its record from now on.
    pub place: NodePlace,
}

impl Item for Moved {
    const LEN: usize = Identity::ENCODED_LEN + NodePlace::ENCODED_LEN;

    fn read(bytes: &[u8]) -> Result<Self, Fault> {
        Ok(Self {
            identity: Identity::decode(array(bytes)).ok_or(Fault::NoIdentity)?,
            place: NodePlace::decode(array(&bytes[5..])).ok_or(Fault::NoPage)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.identity.encode());
        out.extend_from_slice(&self.place.encode());
    }

    fn order(&self) -> u64 {
        self.identity.get()
    }
}

/// A list of fields of one width, in the bytes of the record that holds
/// it. Its fields ascend by what orders them, and every one was read once
/// when the record was.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct List<'a, T> {
    bytes: &'a [u8],
    item: PhantomData<T>,
}

impl<'a, T: Item> List<'a, T> {
    /// Takes `bytes` as a list: whole fields, each valid, in ascending
    /// order with none twice.
    pub fn new(bytes: &'a [u8]) -> Result<Self, Fault> {
        if !bytes.len().is_multiple_of(T::LEN) {
            return Err(Fault::Cut);
        }
        let mut before = None;
        for field in bytes.chunks_exact(T::LEN) {
            let order = T::read(field)?.order();
            if before.is_some_and(|before| before >= order) {
                return Err(Fault::Order);
            }
            before = Some(order);
        }
        Ok(Self {
            bytes,
            item: PhantomData,
        })
    }

    /// The bytes of a list of `items`, or [`Fault::Order`] where they do
    /// not ascend.
    pub fn encode(items: &[T], out: &mut Vec<u8>) -> Result<(), Fault> {
        if items
            .windows(2)
            .any(|pair| pair[0].order() >= pair[1].order())
        {
            return Err(Fault::Order);
        }
        out.reserve(items.len() * T::LEN);
        items.iter().for_each(|item| item.write(out));
        Ok(())
    }

    /// How many fields the list has.
    pub const fn len(&self) -> usize {
        self.bytes.len() / T::LEN
    }

    /// Whether the list has no field.
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The bytes of the list.
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// The field at `position`, or `None` past the end.
    pub fn get(&self, position: usize) -> Option<T> {
        let field = self.bytes.chunks_exact(T::LEN).nth(position)?;
        T::read(field).ok()
    }

    /// The fields in their order.
    pub fn iter(&self) -> impl Iterator<Item = T> + 'a {
        (self.bytes.chunks_exact(T::LEN)).filter_map(|field| T::read(field).ok())
    }

    /// The field that `order` orders, by a search of the list.
    pub fn find(&self, order: u64) -> Option<T> {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            let item = self.get(middle)?;
            match item.order().cmp(&order) {
                std::cmp::Ordering::Equal => return Some(item),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        None
    }
}

impl<T: Item> fmt::Debug for List<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
