//! The maker of one group: each page that the group changed is made once,
//! from its last image and the entries of the group.
//!
//! [`lay_out`] reads the epoch below and the group, and decides where
//! every record lies: it holds no pin when it returns. [`Layout::write`]
//! takes numbers and places from the store and makes the images.
//! [`Written::name_top`] then names the pages of the top through the new
//! images and the pages that stay.
//!
//! # How the layout is restored
//!
//! A new record goes into the page of the record that names it, and one
//! that a root of the group names into a new page. A page that then
//! holds too much gives a subtree to the fullest page near it that takes
//! it, and where none does, to a new page. A page that lost a record and
//! is under half goes into a page near it. Whether a page takes a
//! subtree is judged by what the subtree's records take in the page they
//! lie in, and a page is looked at again while it holds too much. Only
//! what hangs from a record at hand is moved: a subtree whose top is named by a
//! record of the same page, or by a record that the group changed, or
//! that the group changed itself, or that a root of the group names.
//!
//! # Which pages are written
//!
//! So a spine page is made again only where the group changed a record
//! of it, a record came into it, or the value of a record of it went to
//! another value page. A record comes into the page of the record that
//! names it, which the group changed; into a page near its own, once
//! for each subtree that is shared and each page that is joined; or
//! into a new page. The spine pages that are made are therefore no more
//! than the pages that held a record of an entry, the subtrees shared,
//! the pages joined, the new pages and the pages that are made for a
//! value that went to another page alone, together ([`MakeReport`]).
//!
//! # Values outside their records
//!
//! A record is as long whichever page its value lies in. So the values
//! that the group changed are given their value pages when the records
//! lie where they stay, by the rules of the module `outside` of this
//! one: which page of a Merk's own or which shared page takes a value,
//! when such pages share out what they hold, and when a Merk gets pages
//! of its own.

use std::cell::Cell;

use lignin_format::v2::{
    flat,
    long::{self, PageList},
    long_index_page, long_page,
    rows::Row as FlatRow,
    spine::{
        self, Heights, HostedMerk, HostedMerks, Hosting, Lengths, Link, Node, Patch, SpinePage,
        SpineRecord, Value, ValueKind,
    },
    value::{EntryValue, ValueBuilder, ValueEntry, ValuePage},
    Columns, Dropped, Error as FormatError, FlatBranchBuilder, FlatLeafBuilder, Generation, Hash,
    Identity, Image, MerkLen, NamespaceEntry, NodePlace, PageNumber, Slot, SpineBuilder, Unhosted,
};
use lignin_store::v2::{Pages, Places, WriteBack, TOP_LEVELS};

use super::{
    error::{GroupFault, MakeError},
    group::{Change, Group, HostingBy, LinkBy, MerkBy, Named, RecordBy, RootKind, ValueBy},
    values::Body,
};

mod fast;
mod outside;
mod relay;
mod rows;
mod spare;

pub use relay::Pass;

use fast::{Lowest, Map as HashMap, Met, Once, Set as HashSet};

use outside::{Mrk, Next, Vb, Vop, Vp};
use rows::{Fe, Fk, Fp, Fref};

/// The bytes of a slot in a page's directory.
const SLOT_ENTRY: usize = 2;
/// What a record is shorter by for each record it names in its own page.
const NEAR: usize = NodePlace::ENCODED_LEN - Slot::ENCODED_LEN;
/// The bytes that the records of a page and their slots may take.
const CAP: usize = spine::ROOM;

/// The node that a link or a hosted root names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    /// The record at this place of the epoch below.
    Page(NodePlace),
    /// A node that has no record in the epoch below.
    New(Identity),
}

/// Bytes of a record in memory: some of the image of the page that the
/// record was read from, which the layout keeps, or the record's own. A
/// record that is read takes no memory of its own for its key, its
/// feature, its links' aggregates and a value that lies in it.
#[derive(Debug, Clone)]
enum Bytes {
    /// From this byte of the image on, so many.
    Image(u16, u16),
    /// So many of these bytes, which are held in place.
    Few(u8, [u8; FEW]),
    Own(Vec<u8>),
}

/// How many bytes are held in place.
const FEW: usize = 7;
/// The image of no page: what a record that the group made says of the
/// image it was read from.
const NO_IMAGE: u32 = u32::MAX;

impl Bytes {
    /// Bytes that the record holds itself.
    fn own(bytes: &[u8]) -> Self {
        if bytes.len() <= FEW {
            let mut few = [0; FEW];
            few[..bytes.len()].copy_from_slice(bytes);
            Self::Few(bytes.len() as u8, few)
        } else {
            Self::Own(bytes.to_vec())
        }
    }

    /// `bytes` as some of `image`, where they are, and as the record's
    /// own otherwise.
    fn of(image: &Image, bytes: &[u8]) -> Self {
        let from = (bytes.as_ptr() as usize).wrapping_sub(image.as_ptr() as usize);
        if !bytes.is_empty() && from < image.len() && bytes.len() <= image.len() - from {
            Self::Image(from as u16, bytes.len() as u16)
        } else {
            Self::own(bytes)
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Image(_, len) => usize::from(*len),
            Self::Few(len, _) => usize::from(*len),
            Self::Own(bytes) => bytes.len(),
        }
    }

    /// The bytes. `image` is the image of the page that the record was
    /// read from.
    fn get<'a>(&'a self, image: Option<&'a Image>) -> &'a [u8] {
        match self {
            Self::Image(from, len) => {
                let (from, len) = (usize::from(*from), usize::from(*len));
                debug_assert!(image.is_some(), "bytes of an image that is not kept");
                (image.and_then(|image| image.get(from..from + len))).unwrap_or(&[])
            }
            Self::Few(len, few) => &few[..usize::from(*len)],
            Self::Own(bytes) => bytes,
        }
    }
}

#[derive(Debug, Clone)]
struct Lk {
    to: To,
    key_len: u8,
    heights: Heights,
    hash: Hash,
    aggregate: Bytes,
}

#[derive(Debug, Clone)]
struct Mk {
    tree_type: u8,
    generation: Generation,
    unlinked: bool,
    own_value_pages: bool,
    root: Option<To>,
}

#[derive(Debug, Clone)]
enum Host {
    Nothing,
    Under,
    Merks(Vec<Mk>),
}

/// The value page that a record names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vat {
    /// The page with this number in the epoch below.
    At(PageNumber),
    /// The value page in memory with this index.
    In(usize),
    /// None yet: the value waits for its place.
    Waiting,
}

#[derive(Debug, Clone)]
enum Val {
    Inline(Bytes),
    Outside {
        page: Vat,
        len: u32,
        kind: ValueKind,
    },
}

/// How many nodes a record names at the most: two children and the
/// roots of the Merks it may host.
const NAMES: usize = 2 + spine::MAX_HOSTED;
/// The parts of no record: what a record says of its parts that was not
/// taken apart.
const NO_PARTS: u32 = u32::MAX;
/// No record: what a free slot of a page that was read holds.
const NO_REC: u32 = u32::MAX;
/// No hashes: what a record says of which no entry states hashes alone.
const NO_HASHES: u32 = u32::MAX;

/// The hashes that an entry states of a record that it leaves as it is
/// otherwise.
#[derive(Debug, Clone, Copy)]
struct Hashes {
    left: Option<Hash>,
    right: Option<Hash>,
    value: Option<Hash>,
}

/// How a record goes into the image of its page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// By its bytes as the page had them, in a run with the records
    /// beside it that go so too.
    Bytes,
    /// Made from its parts.
    Parts,
    /// By the bytes it was read with, with the places that the records
    /// it names have now and the hashes that an entry stated.
    Patched,
}

/// What a record holds, part by part: of a record that the group states
/// or made, and of a record that was read once something of it is asked
/// for that the nodes it names and its length do not say.
#[derive(Debug)]
struct Parts {
    key: Bytes,
    left: Option<Lk>,
    right: Option<Lk>,
    feature: Bytes,
    value_hash: Option<Hash>,
    hosting: Host,
    value: Val,
}

impl Parts {
    /// The parts of `node`, a record of the page whose image is `image`.
    fn of(image: &Image, node: &Node<'_>) -> Self {
        let link = |link: Option<Link<'_>>| {
            link.map(|link| Lk {
                to: To::Page(link.child),
                key_len: link.key_len,
                heights: link.heights,
                hash: hash_of(link.hash),
                aggregate: Bytes::of(image, link.aggregate),
            })
        };
        Self {
            key: Bytes::of(image, node.key),
            left: link(node.left),
            right: link(node.right),
            feature: Bytes::of(image, node.feature),
            value_hash: node.value_hash.copied(),
            hosting: match node.hosting {
                Hosting::Nothing => Host::Nothing,
                Hosting::Under => Host::Under,
                Hosting::Merks(merks) => Host::Merks(
                    (merks.iter())
                        .map(|merk| Mk {
                            tree_type: merk.tree_type,
                            generation: merk.generation,
                            unlinked: merk.unlinked,
                            own_value_pages: merk.own_value_pages,
                            root: merk.root.map(To::Page),
                        })
                        .collect(),
                ),
            },
            value: match node.value {
                Value::Inline(bytes) => Val::Inline(Bytes::of(image, bytes)),
                Value::Outside { page, len, kind } => Val::Outside {
                    page: Vat::At(page),
                    len,
                    kind,
                },
            },
        }
    }

    /// What two bytes state of the length of Merk's record of the node
    /// with a value of `value_len` bytes, by the links and the feature
    /// that the record has now.
    fn merk_len(&self, value_len: usize) -> MerkLen {
        let links = || self.left.iter().chain(&self.right);
        let lengths = Lengths {
            links: links().count(),
            child_keys: links().map(|link| usize::from(link.key_len)).sum(),
            aggregates: links().map(|link| link.aggregate.len()).sum(),
            feature: self.feature.len(),
            value: value_len,
        };
        MerkLen::of(lengths.merk_record_len())
    }

    /// Takes the hashes that an entry states: each takes the place of
    /// the one the record has.
    fn state(&mut self, hashes: &Hashes) {
        for (link, hash) in [
            (&mut self.left, hashes.left),
            (&mut self.right, hashes.right),
        ] {
            if let (Some(link), Some(hash)) = (link, hash) {
                link.hash = hash;
            }
        }
        if let Some(hash) = hashes.value {
            self.value_hash = Some(hash);
        }
    }

    /// The nodes that the record names: its two children, and behind
    /// them the root of each Merk it hosts.
    fn names(&self) -> [Option<To>; NAMES] {
        let mut names = [None; NAMES];
        names[0] = self.left.as_ref().map(|link| link.to);
        names[1] = self.right.as_ref().map(|link| link.to);
        if let Host::Merks(merks) = &self.hosting {
            for (name, merk) in names[2..].iter_mut().zip(merks) {
                *name = merk.root;
            }
        }
        names
    }

    /// The record of the node `identity` as a page takes it, with the
    /// place of each record it names by `place` and the number of its
    /// value's page by `value_page`. `image` is the image of the page
    /// that the record was read from.
    fn node<'a>(
        &'a self,
        identity: Identity,
        image: Option<&'a Image>,
        place: &dyn Fn(To) -> NodePlace,
        value_page: &dyn Fn(Vat) -> PageNumber,
        merks: &'a mut Vec<HostedMerk>,
    ) -> Node<'a> {
        let link = |link: &'a Option<Lk>| {
            link.as_ref().map(|link| Link {
                child: place(link.to),
                heights: link.heights,
                key_len: link.key_len,
                hash: &link.hash,
                aggregate: link.aggregate.get(image),
            })
        };
        merks.clear();
        let hosting = match &self.hosting {
            Host::Nothing => Hosting::Nothing,
            Host::Under => Hosting::Under,
            Host::Merks(hosted) => {
                merks.extend(hosted.iter().map(|merk| HostedMerk {
                    tree_type: merk.tree_type,
                    generation: merk.generation,
                    root: merk.root.map(place),
                    unlinked: merk.unlinked,
                    own_value_pages: merk.own_value_pages,
                }));
                let merks: &'a [HostedMerk] = merks;
                HostedMerks::new(merks).map_or(Hosting::Nothing, Hosting::Merks)
            }
        };
        Node {
            identity,
            key: self.key.get(image),
            left: link(&self.left),
            right: link(&self.right),
            feature: self.feature.get(image),
            value_hash: self.value_hash.as_ref(),
            hosting,
            value: match &self.value {
                Val::Inline(bytes) => Value::Inline(bytes.get(image)),
                Val::Outside { page, len, kind } => Value::Outside {
                    page: value_page(*page),
                    len: *len,
                    kind: *kind,
                },
            },
        }
    }

    /// The bytes of the record of the node `identity` with everything it
    /// names in other pages. `image` is the image of the page that the
    /// record was read from.
    fn alone(&self, identity: Identity, image: Option<&Image>) -> Result<usize, MakeError> {
        let own = PageNumber::MIN;
        let away = PageNumber::new(2).ok_or(MakeError::Broken("no second page number"))?;
        let elsewhere = NodePlace::new(away, Slot::MIN);
        let mut merks = Vec::new();
        let node = self.node(identity, image, &|_| elsewhere, &|_| away, &mut merks);
        Ok((node.encoded_len(own)).map_err(FormatError::Page)?)
    }
}

/// One record in memory: a record of a page that was read, or one that
/// the group made.
///
/// Of a record that is read the layout takes what it plans with: the
/// node, the nodes it names, and its length. Its other parts stay in the
/// image of its page until one of them is asked for.
#[derive(Debug)]
struct Rec {
    identity: Identity,
    /// The nodes it names: its two children, and behind them the root of
    /// each Merk it hosts.
    names: [Option<To>; NAMES],
    /// The record in memory that each of them stands for, once it was
    /// looked up and found.
    found: [Cell<u32>; NAMES],
    /// Its parts among those that the layout holds, once it is taken
    /// apart.
    parts: u32,
    /// The hashes that an entry states of it, among those that the
    /// layout holds, while it is not taken apart.
    hashes: u32,
    /// Where the record lay in the epoch below.
    was: Option<NodePlace>,
    /// The image of the page that it was read from, among the images
    /// that the layout keeps: where its bytes lie that are not its own.
    home: u32,
    /// It is as that image has it: the group stated nothing of it, and
    /// its value's page and what it says of the Merks it hosts are what
    /// they were. Where it and what it names keep their places too, it
    /// goes into the new image of its page by its bytes.
    kept: bool,
    /// The page it lies in, by its index here, and its slot once it has
    /// one.
    page: usize,
    slot: Option<Slot>,
    /// The record that names it, where that one is in memory.
    above: Option<usize>,
    /// A root of the group names it.
    rooted: bool,
    /// The group changed it or made it, or the relayout gave it another
    /// page: it is written anew, and so is the record that names it.
    at_hand: bool,
    /// The relayout took a record from under it: it is written again.
    relinked: bool,
    /// It is in no page any more.
    gone: bool,
    /// The bytes of the record with everything it names in other pages.
    alone: usize,
}

/// What a record says of the records that its names stand for before
/// any of them is looked up.
fn not_found() -> [Cell<u32>; NAMES] {
    [const { Cell::new(NO_REC) }; NAMES]
}

/// What a page's record has at and under it in its page, while the
/// page's records are summed ([`Layout::under_each`]).
#[derive(Debug, Clone, Copy, Default)]
struct Sum {
    /// The sum that it is of: one sum of a page's records has one number.
    stamp: u32,
    bytes: usize,
    count: u32,
    /// The records of the page that it names and that are not summed.
    open: u32,
    /// The record of the page that names it, or [`NO_REC`].
    namer: u32,
}

#[cfg(test)]
thread_local! {
    /// A test asked for the walks ([`by_walks`]).
    static BY_WALKS: Cell<bool> = const { Cell::new(false) };
}

/// Does `what` with every layout of this thread summing the records of
/// a page that it cuts by a walk from each of them, as it sums those of
/// a damaged page: for a test that holds the two ways to one another.
#[cfg(test)]
pub(super) fn by_walks<T>(what: impl FnOnce() -> T) -> T {
    BY_WALKS.with(|asked| asked.set(true));
    let done = what();
    BY_WALKS.with(|asked| asked.set(false));
    done
}

/// The most records of a page whose sums a build that checks holds to
/// a walk from each of them.
const HELD_TO_WALKS: usize = 4 * Slot::PER_PAGE;

/// One page in memory.
#[derive(Debug, Default)]
struct Pg {
    /// Its number in the epoch below, or `None` for a new page.
    number: Option<PageNumber>,
    /// Its image as it was read, among the images that the layout keeps.
    home: Option<u32>,
    /// Where its slots begin among the slots of the pages that were
    /// read, and how many slots it had.
    slots_at: usize,
    slots: usize,
    recs: Vec<usize>,
    /// It is made again.
    dirty: bool,
    /// The relayout made it, for the pass that goes on.
    relaid: bool,
    /// It is among the pages that lost a record to the relayout.
    listed: bool,
    /// One more than the bytes that its records take with its
    /// directory, as they were last summed, or zero: no record came into
    /// the page, left it or was stated since.
    summed: Cell<u32>,
}

/// What a layout counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MakeReport {
    /// The value pages that were read.
    pub value_read: u64,
    /// The value pages that are made.
    pub value_made: u64,
    /// Of them, the new ones.
    pub value_new: u64,
    /// The value pages that are given up.
    pub value_given_up: u64,
    /// The times the pages of a Merk's own shared out what they hold
    /// again: into as many pages, into one more, and into one fewer.
    pub value_shared: u64,
    /// See [`Self::value_shared`].
    pub value_split: u64,
    /// See [`Self::value_shared`].
    pub value_joined: u64,
    /// The Merks that were given value pages of their own.
    pub promoted: u64,
    /// The times the page before a page of a Merk's own was found
    /// through the spine: the page had a hint, and it did not lead back.
    pub before_by_spine: u64,
    /// The values whose entry went to another page: the record of each
    /// is written again.
    pub values_moved: u64,
    /// The spine pages that are made for such a record alone: nothing
    /// else of them changed.
    pub spine_for_values: u64,
    /// The value pages that are made for nothing but the length of
    /// Merk's record that an entry of theirs states: the value stayed,
    /// and its record is of another length.
    pub value_for_length: u64,
    /// The pages of values longer than a page that are made, with the
    /// index pages that list them, and those that are given up.
    pub long_made: u64,
    /// See [`Self::long_made`].
    pub long_given_up: u64,
    /// The pages of the flat tree that were read, that are made, of them
    /// the new ones, and those that are given up.
    pub flat_read: u64,
    /// See [`Self::flat_read`].
    pub flat_made: u64,
    /// See [`Self::flat_read`].
    pub flat_new: u64,
    /// See [`Self::flat_read`].
    pub flat_given_up: u64,
    /// The pages of the flat tree that came of one that held too much,
    /// and those that went into the page before them.
    pub flat_split: u64,
    /// See [`Self::flat_split`].
    pub flat_joined: u64,
    /// The spine pages that were read.
    pub read: u64,
    /// The spine pages that are made.
    pub made: u64,
    /// Of them, the new ones.
    pub new: u64,
    /// The spine pages that are given up.
    pub given_up: u64,
    /// The subtrees that went to a page near them, the subtrees that went
    /// to a new page, and the pages that were joined to one near them.
    pub shared: u64,
    /// See [`Self::shared`].
    pub split: u64,
    /// See [`Self::shared`].
    pub joined: u64,
    /// The records that were given another place than they had.
    pub moved: u64,
    /// The records that the layout looked at where it took subtrees out
    /// of pages and joined pages: each record of a page whose subtrees
    /// were summed, each record of a subtree that was walked, and each
    /// record of a page that a subtree left. A record that is looked at
    /// twice is counted twice.
    pub looked: u64,
    /// The subtrees that stayed in their page because the record that
    /// names their top, though in memory, was not at hand: it lies in
    /// another page and the group did not change it.
    pub held_back: u64,
    /// The spine pages that are made for nothing but a subtree that
    /// moved from under a record of theirs. The rule of the record at
    /// hand leaves none.
    pub parents_outside: u64,
    /// The pages that the relayout made, the records that it gave
    /// another page, those of a page that went whole into another among
    /// them, and the spine pages that it read.
    pub relaid: u64,
    /// See [`Self::relaid`].
    pub relay_moved: u64,
    /// See [`Self::relaid`].
    pub relay_read: u64,
    /// The spine pages that are made for nothing but a record that the
    /// relayout took from under a record of theirs.
    pub relay_parents: u64,
    /// The pages that lost records to the relayout and went whole into
    /// another such page.
    pub relay_joined: u64,
    /// The layouts in which the relayout stood still: the record that
    /// it would have taken next lay in a page that holds more records
    /// than a pass takes one out of.
    pub relay_stood: u64,
    /// The nodes that a stated record names and that the group does not
    /// state for whose place no page was read: a page that was read
    /// for another record holds the node's record there, or a record
    /// that the group states anew or removes named the place before,
    /// by the same link or as the root of the same Merk. In the second
    /// case the record at the place is not read, and its identity is
    /// held to nothing.
    pub places_known: u64,
    /// Those for whose place a page was read for the node alone, and
    /// the record there held to the node.
    pub places_read: u64,
}

impl MakeReport {
    /// Adds what another layout counted.
    pub fn add(&mut self, other: &Self) {
        let Self {
            value_read,
            value_made,
            value_new,
            value_given_up,
            value_shared,
            value_split,
            value_joined,
            promoted,
            before_by_spine,
            values_moved,
            spine_for_values,
            value_for_length,
            long_made,
            long_given_up,
            flat_read,
            flat_made,
            flat_new,
            flat_given_up,
            flat_split,
            flat_joined,
            read,
            made,
            new,
            given_up,
            shared,
            split,
            joined,
            moved,
            looked,
            held_back,
            parents_outside,
            relaid,
            relay_moved,
            relay_read,
            relay_parents,
            relay_joined,
            relay_stood,
            places_known,
            places_read,
        } = *other;
        self.value_read += value_read;
        self.value_made += value_made;
        self.value_new += value_new;
        self.value_given_up += value_given_up;
        self.value_shared += value_shared;
        self.value_split += value_split;
        self.value_joined += value_joined;
        self.promoted += promoted;
        self.before_by_spine += before_by_spine;
        self.values_moved += values_moved;
        self.spine_for_values += spine_for_values;
        self.value_for_length += value_for_length;
        self.long_made += long_made;
        self.long_given_up += long_given_up;
        self.flat_read += flat_read;
        self.flat_made += flat_made;
        self.flat_new += flat_new;
        self.flat_given_up += flat_given_up;
        self.flat_split += flat_split;
        self.flat_joined += flat_joined;
        self.read += read;
        self.made += made;
        self.new += new;
        self.given_up += given_up;
        self.shared += shared;
        self.split += split;
        self.joined += joined;
        self.moved += moved;
        self.looked += looked;
        self.held_back += held_back;
        self.parents_outside += parents_outside;
        self.relaid += relaid;
        self.relay_moved += relay_moved;
        self.relay_read += relay_read;
        self.relay_parents += relay_parents;
        self.relay_joined += relay_joined;
        self.relay_stood += relay_stood;
        self.places_known += places_known;
        self.places_read += places_read;
    }
}

/// A root of the group.
#[derive(Debug)]
struct Rooted {
    kind: RootKind,
    /// Its record.
    to: Option<To>,
    /// Its Merk among the Merks that the walk met.
    merk: usize,
    /// What its row holds beside the root, where the maker writes the
    /// row: the type of the tree, the columns, and whether the Merk
    /// holds a record that no node links.
    row: Option<(u8, Columns, bool)>,
}

/// Where every record of the pages that a group changed lies: what
/// [`lay_out`] decided.
#[derive(Debug)]
pub struct Layout {
    recs: Vec<Rec>,
    pages: Vec<Pg>,
    /// The images of the spine pages that were read, each kept for the
    /// bytes of its records.
    images: Vec<Box<Image>>,
    /// The parts of the records that were taken apart.
    parts: Vec<Parts>,
    /// The hashes that entries state of records that are not taken
    /// apart.
    hashes: Vec<Hashes>,
    /// The records that were read, by the slot each had in its page: the
    /// slots of one page that was read behind those of another.
    by_slot: Vec<u32>,
    /// The records that the group made, by their identity.
    fresh: HashMap<Identity, usize>,
    /// Once every record is told which record names it: the records
    /// that name a place whose record is not in memory, by that place.
    /// And the places among them that two records name: a record that
    /// is read at one ends the layout while a record may still move,
    /// until the layout is settled. And the first record that a second
    /// record in memory was found to name while one may still move:
    /// the pass, or the read of a page, ends the layout by it.
    naming: bool,
    dangling: HashMap<NodePlace, usize>,
    twice: Vec<NodePlace>,
    settled: bool,
    second: Option<usize>,
    /// The pages that were read, by their number.
    by_number: HashMap<PageNumber, usize>,
    /// The pages that may hold too much: every page that a record came
    /// into or whose record was stated, until it is found to hold no
    /// more than it may. And the pages that lost a record, until they
    /// are looked at. Each is looked at lowest first.
    suspect: Lowest,
    sparse: Lowest,
    /// What a look at the subtrees of a page keeps for the next look:
    /// the records that a walk met, and the sums of a page's records
    /// with the number of the last sum. Both are as long as the records
    /// are many, so that neither is made anew for each page.
    met: Met,
    sums: Vec<Sum>,
    summed: u32,
    /// The roots of the group, as it named them.
    roots: Vec<Rooted>,
    /// The flat pages in memory, those that were read by their number,
    /// and the root of the flat tree.
    fps: Vec<Fp>,
    by_fnumber: HashMap<PageNumber, usize>,
    flat_root: Option<Fref>,
    /// The Merks that the walk met, and each by its generation.
    merks: Vec<Mrk>,
    by_generation: HashMap<Generation, usize>,
    /// The value pages in memory, and those that were read by their
    /// number.
    vps: Vec<Vp>,
    /// The images of the value pages that were read, each kept for the
    /// keys and the values of its entries.
    vimages: Vec<Box<Image>>,
    by_vnumber: HashMap<PageNumber, usize>,
    /// The pages of long values that are given up.
    long_gone: Vec<PageNumber>,
    /// The records whose value stays in its value page while the length
    /// of Merk's record takes other bytes than it did: the entry of each
    /// is to state them.
    relen: Vec<usize>,
    covers: lignin_format::CommitVersion,
    counter: lignin_format::v2::Counter,
    /// How far a pass of the relayout came.
    doing: Option<relay::Doing>,
    report: MakeReport,
}

fn hash_of(hash: &Hash) -> Hash {
    *hash
}

impl Drop for Layout {
    /// The boxes of the images that it kept are the next layout's.
    fn drop(&mut self) {
        spare::give_back(&mut self.images);
        spare::give_back(&mut self.vimages);
    }
}

impl Layout {
    /// The image that the bytes of `rec` lie in which are not its own.
    fn image_of(&self, rec: &Rec) -> Option<&Image> {
        self.images.get(rec.home as usize).map(|image| &**image)
    }

    /// The record `index` as the image has it that it was read from.
    fn read_of(&self, index: usize) -> Result<SpineRecord<'_>, MakeError> {
        let rec = &self.recs[index];
        let none = MakeError::Broken("a record that was not read is asked for its bytes");
        let (Some(image), Some(was)) = (self.images.get(rec.home as usize), rec.was) else {
            return Err(none);
        };
        SpinePage::from_opened(image)?
            .record(was.slot())?
            .ok_or(none)
    }

    /// The parts of the record `index`, which was taken apart.
    fn parts_of(&self, index: usize) -> Result<&Parts, MakeError> {
        (self.parts.get(self.recs[index].parts as usize)).ok_or(MakeError::Broken(
            "a record that was not taken apart is asked for a part",
        ))
    }

    /// Takes the record `index` apart, where it was not, and gives its
    /// parts by their index: all of the record is read, and held to the
    /// one form a record has. The hashes that an entry stated of it are
    /// its parts' from then on.
    fn apart(&mut self, index: usize) -> Result<usize, MakeError> {
        let held = self.recs[index].parts;
        if held != NO_PARTS {
            return Ok(held as usize);
        }
        let image = (self.images.get(self.recs[index].home as usize))
            .ok_or(MakeError::Broken("a record that was not read has no parts"))?;
        let mut parts = Parts::of(image, &self.read_of(index)?.node()?);
        if let Some(hashes) = self.hashes.get(self.recs[index].hashes as usize) {
            parts.state(hashes);
        }
        let at = self.parts.len();
        let rec = &mut self.recs[index];
        (rec.parts, rec.hashes) = (at as u32, NO_HASHES);
        self.parts.push(parts);
        Ok(at)
    }

    /// The Merks that the record `index` hosts, each as the walk takes
    /// it.
    fn hosted_of(&self, index: usize) -> Result<Vec<Mrk>, MakeError> {
        let rec = &self.recs[index];
        Ok(match self.parts.get(rec.parts as usize) {
            Some(parts) => match &parts.hosting {
                Host::Merks(merks) => (merks.iter().enumerate())
                    .map(|(position, hosted)| {
                        Mrk::new(
                            hosted.generation,
                            hosted.root,
                            Ok((index, position)),
                            hosted.own_value_pages,
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            },
            None => match self.read_of(index)?.hosting()? {
                Hosting::Merks(merks) => (merks.iter().enumerate())
                    .map(|(position, hosted)| {
                        Mrk::new(
                            hosted.generation,
                            hosted.root.map(To::Page),
                            Ok((index, position)),
                            hosted.own_value_pages,
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            },
        })
    }

    /// The key of the record `index`.
    fn key(&self, index: usize) -> Result<&[u8], MakeError> {
        let rec = &self.recs[index];
        match self.parts.get(rec.parts as usize) {
            Some(parts) => Ok(parts.key.get(self.image_of(rec))),
            None => Ok(self.read_of(index)?.key()?),
        }
    }

    /// The value page that the record `index` names for its value, or
    /// `None` where the value lies in the record.
    fn outside(&self, index: usize) -> Result<Option<Vat>, MakeError> {
        let rec = &self.recs[index];
        Ok(match self.parts.get(rec.parts as usize) {
            Some(parts) => match parts.value {
                Val::Inline(_) => None,
                Val::Outside { page, .. } => Some(page),
            },
            None => match self.read_of(index)?.value()? {
                Value::Inline(_) => None,
                Value::Outside { page, .. } => Some(Vat::At(page)),
            },
        })
    }

    /// The record in memory that the record `index` names at `position`
    /// among its names. A record that was found once is not looked up
    /// again: the record of a place and that of a new node stay the same
    /// for as long as the layout lives.
    fn below(&self, index: usize, position: usize) -> Option<usize> {
        let rec = &self.recs[index];
        let known = rec.found[position].get();
        if known != NO_REC {
            return Some(known as usize);
        }
        let found = self.rec_of(rec.names[position]?)?;
        rec.found[position].set(found as u32);
        Some(found)
    }

    /// The records in memory that the record `index` names.
    fn belows(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        (0..NAMES).filter_map(move |position| self.below(index, position))
    }

    fn rec_of(&self, to: To) -> Option<usize> {
        match to {
            To::Page(place) => {
                let held = &self.pages[*self.by_number.get(&place.page())?];
                let slot = place.slot().index();
                let rec = *(self.by_slot).get(held.slots_at + slot)?;
                (slot < held.slots && rec != NO_REC).then_some(rec as usize)
            }
            To::New(identity) => self.fresh.get(&identity).copied(),
        }
    }

    /// Reads the page `number`, if it was not read, and gives its index.
    fn load<P: Pages>(&mut self, pages: &P, number: PageNumber) -> Result<usize, MakeError> {
        if let Some(&index) = self.by_number.get(&number) {
            return Ok(index);
        }
        let index = self.pages.len();
        // The image stays with the layout: the bytes of its records are
        // read from it where they are needed.
        let image = spare::copy_of(&*pages.page(number)?);
        let home = self.images.len() as u32;
        let page = SpinePage::from_opened(&image)?;
        let mut held = Pg {
            number: Some(number),
            home: Some(home),
            slots_at: self.by_slot.len(),
            slots: page.slots(),
            recs: Vec::with_capacity(page.slots()),
            ..Pg::default()
        };
        self.by_slot.resize(held.slots_at + held.slots, NO_REC);
        for slot in (0..held.slots).filter_map(Slot::new) {
            let Some(record) = page.record(slot)? else {
                continue;
            };
            let place = NodePlace::new(number, slot);
            // Of the record only what the layout plans with is read: the
            // node, the nodes it names, and how long it is.
            let names = record.places()?.map(|place| place.map(To::Page));
            // The bytes it takes with everything it names in other
            // pages: those it takes here, and as many more for each
            // record of this page that it names as such a name is
            // shorter by.
            let near = (names.iter().flatten())
                .filter(|to| matches!(to, To::Page(place) if place.page() == number))
                .count();
            let rec = Rec {
                identity: record.identity()?,
                names,
                found: not_found(),
                parts: NO_PARTS,
                hashes: NO_HASHES,
                was: Some(place),
                home,
                kept: true,
                page: index,
                slot: Some(slot),
                above: None,
                rooted: false,
                at_hand: false,
                relinked: false,
                gone: false,
                alone: record.bytes().len() + NEAR * near,
            };
            if cfg!(debug_assertions) {
                // A debug build reads all of every record, holds it to
                // the one form a record has, and holds what was taken of
                // it to that.
                let parts = Parts::of(&image, &record.node()?);
                debug_assert_eq!(parts.names(), rec.names, "the record at {place}");
                let alone = parts.alone(rec.identity, Some(&image))?;
                debug_assert_eq!(alone, rec.alone, "the record at {place}");
            }
            self.by_slot[held.slots_at + slot.index()] = self.recs.len() as u32;
            held.recs.push(self.recs.len());
            self.recs.push(rec);
        }
        self.images.push(image);
        self.by_number.insert(number, index);
        self.pages.push(held);
        self.report.read += 1;
        // The records that name one another across this page and those
        // read before it.
        if self.naming {
            for position in 0..self.pages[index].recs.len() {
                let rec = self.pages[index].recs[position];
                self.name(rec);
                let Some(was) = self.recs[rec].was else {
                    continue;
                };
                if let Some(above) = self.dangling.remove(&was) {
                    self.named_by(rec, above);
                }
                let kept = !self.settled && !self.twice.is_empty() && self.twice.contains(&was);
                if kept && self.second.is_none() {
                    self.second = Some(rec);
                }
            }
            self.named_once()?;
        }
        Ok(index)
    }

    /// Says of every record in memory which record in memory names it.
    /// From then on a page that is read is told the same of its records.
    ///
    /// A record that two records in memory name is refused by its name,
    /// at the end of this pass and of the read of a page, until the
    /// layout is settled. The
    /// walk from the roots holds an entry to one name and passes no
    /// record that the group does not state, and the second record may
    /// be one that the group states or one that a page holds. A record
    /// is told of one record: when it moves, the page of that one is
    /// written, and a second one in a page that nothing else changes
    /// would keep the place that the record left. Behind the settling
    /// no record moves. A root of the group is no record, and is told
    /// to none here.
    fn name_above(&mut self) -> Result<(), MakeError> {
        self.naming = true;
        self.dangling.clear();
        self.twice.clear();
        for index in 0..self.recs.len() {
            if !self.recs[index].gone {
                self.name(index);
            }
        }
        self.named_once()
    }

    /// Tells the record `below` that the record `above` names it. A
    /// record that was told of one before is looked at apart.
    fn named_by(&mut self, below: usize, above: usize) {
        if let Some(other) = self.recs[below].above.replace(above) {
            self.told_before(below, other, above);
        }
    }

    /// The record `below` was told that `other` names it and is told
    /// now that `above` does. Where the two are two records in memory
    /// while a record may still move, `below` is kept as the record
    /// that ends the layout, unless one is kept already.
    #[cold]
    fn told_before(&mut self, below: usize, other: usize, above: usize) {
        let second = other != above && !self.recs[other].gone && !self.settled;
        if second && self.second.is_none() {
            self.second = Some(below);
        }
    }

    /// Ends the layout by the name of the record that two records in
    /// memory were found to name.
    fn named_once(&self) -> Result<(), MakeError> {
        match self.second {
            Some(below) => {
                let identity = self.recs[below].identity;
                Err(GroupFault::ReachedTwice { identity }.into())
            }
            None => Ok(()),
        }
    }

    /// Whether every record in memory that a record in memory names is
    /// told so: what a pass over all of them would say.
    fn named_right(&self) -> bool {
        self.recs.iter().enumerate().all(|(index, rec)| {
            rec.gone || (self.belows(index)).all(|below| self.recs[below].above == Some(index))
        })
    }

    /// Says of the records that the record `index` names that it names
    /// them: of those in memory, and of the others when they are read.
    /// A place with no record in memory that a second record names is
    /// kept for that read.
    fn name(&mut self, index: usize) {
        for position in 0..NAMES {
            let Some(to) = self.recs[index].names[position] else {
                continue;
            };
            match (self.below(index, position), to) {
                (Some(below), _) => self.named_by(below, index),
                (None, To::Page(place)) => {
                    let other = self.dangling.insert(place, index);
                    if other.is_some_and(|other| other != index && !self.recs[other].gone) {
                        self.twice.push(place);
                    }
                }
                (None, To::New(_)) => {}
            }
        }
    }

    /// The record of the node `named` that the epoch below has, read with
    /// its page.
    fn find<P: Pages>(&mut self, pages: &P, named: Named) -> Result<Option<usize>, MakeError> {
        let Some(place) = named.at else {
            return Ok(None);
        };
        let fault = GroupFault::NoRecord {
            identity: named.identity,
            place,
        };
        // A number that the epoch has no page of, and a page that is no
        // spine page, hold no record.
        match self.load(pages, place.page()) {
            Ok(_) => {}
            Err(MakeError::Store(lignin_store::v2::Error::NoPage { .. }))
            | Err(MakeError::Format(FormatError::WrongPageKind { .. })) => return Err(fault.into()),
            Err(error) => return Err(error),
        }
        let index = self.rec_of(To::Page(place)).ok_or(fault)?;
        if self.recs[index].identity != named.identity {
            return Err(fault.into());
        }
        Ok(Some(index))
    }

    /// The bytes the record takes in the page it lies in, with its slot.
    fn size(&self, index: usize) -> usize {
        let rec = &self.recs[index];
        let near = (self.belows(index))
            .filter(|&other| !self.recs[other].gone && self.recs[other].page == rec.page)
            .count();
        rec.alone + SLOT_ENTRY - NEAR * near
    }

    /// The bytes that the records of a page take with its directory: a
    /// slot for each record, and for each slot below the highest that a
    /// record of the page keeps.
    fn used(&self, page: usize) -> usize {
        let held = &self.pages[page];
        // What a record takes in its page depends on the record and on
        // which of the records it names lie in the page: on nothing
        // that changes while the page holds the same records and none
        // of them is stated ([`Self::put`], [`Self::take`],
        // [`Self::touch`]).
        let summed = held.summed.get() as usize;
        if summed != 0 && !cfg!(debug_assertions) {
            return summed - 1;
        }
        let used = self.sum(page);
        debug_assert!(summed == 0 || summed - 1 == used, "page {page}");
        held.summed.set(used as u32 + 1);
        used
    }

    /// Sums [`Self::used`].
    fn sum(&self, page: usize) -> usize {
        let held = &self.pages[page];
        let records: usize = held.recs.iter().map(|&index| self.size(index)).sum();
        let kept = (held.recs.iter())
            .filter_map(|&index| self.recs[index].slot)
            .map(|slot| slot.index() + 1)
            .max()
            .unwrap_or(0);
        records + SLOT_ENTRY * kept.saturating_sub(held.recs.len())
    }

    fn over(&self, page: usize) -> bool {
        self.used(page) > CAP || self.pages[page].recs.len() > Slot::PER_PAGE
    }

    /// Whether `page` holds `bytes` and `count` records more with no more
    /// than `within` used.
    fn takes(&self, page: usize, bytes: usize, count: usize, within: usize) -> bool {
        self.used(page) + bytes <= within && self.pages[page].recs.len() + count <= Slot::PER_PAGE
    }

    /// Puts the record into `page`.
    fn put(&mut self, page: usize, index: usize) {
        self.recs[index].page = page;
        self.recs[index].slot = None;
        self.pages[page].recs.push(index);
        self.pages[page].dirty = true;
        self.pages[page].summed.set(0);
        self.suspect.insert(page);
    }

    /// Takes the record out of its page. The page then holds less: the
    /// record that named it there is longer by a place, and the record
    /// is gone with its slot.
    fn take(&mut self, index: usize) {
        let page = self.recs[index].page;
        let held = &mut self.pages[page];
        held.recs.retain(|&other| other != index);
        held.dirty = true;
        held.summed.set(0);
        self.sparse.insert(page);
    }

    /// The record's page is made again: the record may be longer.
    fn touch(&mut self, index: usize) {
        let page = self.recs[index].page;
        self.pages[page].dirty = true;
        self.pages[page].summed.set(0);
        self.suspect.insert(page);
    }

    /// The records of `page` at and under `top` that the page holds, and
    /// the bytes they take there.
    fn in_page(&self, top: usize, page: usize, members: &mut Met) -> usize {
        members.push(top);
        let mut bytes = self.size(top);
        for position in 0..NAMES {
            if let Some(below) = self.below(top, position) {
                let other = &self.recs[below];
                if !other.gone && other.page == page && !members.has(below) {
                    bytes += self.in_page(below, page, members);
                }
            }
        }
        bytes
    }

    /// What [`Self::in_page`] gives from each record of `page`: the
    /// bytes and the count of the records of the page at and under it,
    /// in the order of the page's records. A walk from each.
    fn walked_each(&self, page: usize, members: &mut Met) -> Vec<(usize, usize)> {
        (self.pages[page].recs.iter())
            .map(|&top| {
                members.clear();
                let bytes = self.in_page(top, page, members);
                (bytes, members.list.len())
            })
            .collect()
    }

    /// The same as [`Self::walked_each`], with each record of the page
    /// looked at once where the records of the page hang from one
    /// another as trees: what lies under a record is then the sum of
    /// what lies under the records that it names. They do unless the
    /// pages that were read are damaged, so that a record of the page is
    /// named twice in it or records name one another in a round; then
    /// each record is walked from. It gives the records it looked at.
    fn under_each(&mut self, page: usize, members: &mut Met) -> (Vec<(usize, usize)>, u64) {
        let mut sums = std::mem::take(&mut self.sums);
        if sums.len() < self.recs.len() {
            sums.resize(self.recs.len(), Sum::default());
        }
        // A number that no sum before it had: the sums of other pages
        // that lie here are told from this page's by it.
        self.summed = self.summed.wrapping_add(1);
        if self.summed == 0 {
            sums.fill(Sum::default());
            self.summed = 1;
        }
        let stamp = self.summed;
        let recs = &self.pages[page].recs;
        for &index in recs {
            sums[index] = Sum {
                stamp,
                bytes: self.size(index),
                count: 1,
                open: 0,
                namer: NO_REC,
            };
        }
        // Each record is told which record of the page names it. One
        // that is named twice, or that the page does not hold though it
        // says so, is of no tree.
        #[cfg(test)]
        let mut trees = !BY_WALKS.with(Cell::get);
        #[cfg(not(test))]
        let mut trees = true;
        for &index in recs {
            for position in 0..NAMES {
                let Some(below) = self.below(index, position) else {
                    continue;
                };
                let other = &self.recs[below];
                if other.gone || other.page != page {
                    continue;
                }
                if sums[below].stamp != stamp || sums[below].namer != NO_REC {
                    trees = false;
                    continue;
                }
                sums[below].namer = index as u32;
                sums[index].open += 1;
            }
        }
        // From the records that name none in the page upwards: a record
        // is summed when every record that it names is. Records in a
        // round are never summed.
        let mut summed = 0;
        if trees {
            let mut ready: Vec<usize> = (recs.iter().copied())
                .filter(|&index| sums[index].open == 0)
                .collect();
            while let Some(index) = ready.pop() {
                summed += 1;
                let Sum {
                    bytes,
                    count,
                    namer,
                    ..
                } = sums[index];
                if namer != NO_REC {
                    let above = &mut sums[namer as usize];
                    above.bytes += bytes;
                    above.count += count;
                    above.open -= 1;
                    if above.open == 0 {
                        ready.push(namer as usize);
                    }
                }
            }
        }
        let each = match trees && summed == recs.len() {
            true => {
                let each: Vec<(usize, usize)> = (recs.iter())
                    .map(|&index| (sums[index].bytes, sums[index].count as usize))
                    .collect();
                // A build that checks holds them to the walks, whose
                // records are not counted.
                if cfg!(debug_assertions) && recs.len() <= HELD_TO_WALKS {
                    assert_eq!(each, self.walked_each(page, members), "page {page}");
                    members.looked();
                }
                (each, recs.len() as u64)
            }
            false => {
                let each = self.walked_each(page, members);
                (each, members.looked())
            }
        };
        self.sums = sums;
        each
    }

    /// Whether the subtree under `top` may leave its page: the record
    /// that names it is at hand. A record that is named by none in memory
    /// stays, whatever the group says of it: nothing could be told where
    /// it went.
    fn movable(&self, top: usize) -> bool {
        let rec = &self.recs[top];
        if rec.rooted {
            return true;
        }
        let Some(above) = rec.above.filter(|&above| !self.recs[above].gone) else {
            return false;
        };
        let above = &self.recs[above];
        rec.at_hand || above.page == rec.page || above.at_hand || above.relinked
    }

    /// Whether the subtree under `top` stays for the rule of the record
    /// at hand alone: the record that names it is in memory, in another
    /// page, and the group changed neither.
    fn held_back(&self, top: usize) -> bool {
        let rec = &self.recs[top];
        let above = rec.above.filter(|&above| !self.recs[above].gone);
        !self.movable(top) && !rec.rooted && above.is_some()
    }

    /// The numbers of the pages that the subtree under `top`, whose
    /// records in its page are `members`, may go to and stay beside its
    /// relatives: the page of the record that names it, the pages of the
    /// records that its own name, and the pages that hold what the
    /// records of that first page name.
    fn near(&self, top: usize, members: &[usize]) -> Vec<Result<usize, PageNumber>> {
        let own = self.recs[top].page;
        let mut near: Once<Result<usize, PageNumber>> = Once::new();
        let add = |rec: usize, position: usize, near: &mut Once<Result<usize, PageNumber>>| {
            let Some(to) = self.recs[rec].names[position] else {
                return;
            };
            let page = match (self.below(rec, position), to) {
                (Some(other), _) if !self.recs[other].gone => Ok(self.recs[other].page),
                (_, To::Page(place)) => Err(place.page()),
                _ => return,
            };
            let page = match page {
                Err(number) => self.by_number.get(&number).copied().ok_or(number),
                read => read,
            };
            if page != Ok(own) {
                near.add(page);
            }
        };
        for &member in members {
            for position in 0..NAMES {
                add(member, position, &mut near);
            }
        }
        if let Some(above) = self.recs[top].above.filter(|&above| !self.recs[above].gone) {
            let upper = self.recs[above].page;
            if upper != own {
                near.add(Ok(upper));
            }
            for &beside in &self.pages[upper].recs {
                for position in 0..NAMES {
                    add(beside, position, &mut near);
                }
            }
        }
        near.list
    }

    /// Reads the pages of `near` that were not read, and gives the index
    /// of each.
    fn read_near<P: Pages>(
        &mut self,
        pages: &P,
        near: Vec<Result<usize, PageNumber>>,
    ) -> Result<Vec<usize>, MakeError> {
        let mut read = Once::new();
        for page in near {
            let index = match page {
                Ok(index) => index,
                Err(number) => self.load(pages, number)?,
            };
            read.add(index);
        }
        Ok(read.list)
    }

    /// Puts the records of `page` at and under `top` into `to`.
    fn move_subtree(&mut self, top: usize, page: usize, to: usize) {
        let mut members = std::mem::take(&mut self.met);
        members.clear();
        self.in_page(top, page, &mut members);
        self.report.looked += members.looked();
        // They leave the page in one pass over its records, as
        // [`Self::take`] takes one: the others keep their order.
        debug_assert!(members
            .list
            .iter()
            .all(|&member| self.recs[member].page == page));
        let held = &mut self.pages[page];
        self.report.looked += held.recs.len() as u64;
        held.recs.retain(|&other| !members.has(other));
        held.dirty = true;
        held.summed.set(0);
        self.sparse.insert(page);
        for &member in &members.list {
            self.put(to, member);
        }
        self.met = members;
        if let Some(above) = self.recs[top].above {
            let upper = self.recs[above].page;
            self.report.parents_outside += u64::from(!self.pages[upper].dirty);
            self.touch(above);
        }
    }

    /// Takes a subtree out of a page that holds too much: the smallest
    /// that makes the room goes to the fullest page near it that takes
    /// it, and where there is none, the one nearest to half of the page
    /// goes to a new page.
    fn split<P: Pages>(&mut self, pages: &P, page: usize) -> Result<(), MakeError> {
        let count = self.pages[page].recs.len();
        let used = self.used(page);
        let (target, excess) = (used / 2, used.saturating_sub(CAP));
        let mut subtrees: Vec<(usize, usize, usize)> = Vec::new();
        let mut members = std::mem::take(&mut self.met);
        let (each, looked) = self.under_each(page, &mut members);
        self.report.looked += looked;
        for (at, (bytes, records)) in each.into_iter().enumerate() {
            let top = self.pages[page].recs[at];
            if records < count && self.movable(top) {
                subtrees.push((bytes, records, top));
            } else if records < count && self.held_back(top) {
                self.report.held_back += 1;
            }
        }
        if subtrees.is_empty() {
            return Err(MakeError::Broken(
                "a page holds too much and nothing of it may leave",
            ));
        }
        // Those that make the room, the smallest first.
        let mut enough: Vec<(usize, usize, usize)> = (subtrees.iter().copied())
            .filter(|&(bytes, _, _)| bytes >= excess)
            .collect();
        enough.sort_unstable();
        for (bytes, records, top) in enough {
            members.clear();
            self.in_page(top, page, &mut members);
            self.report.looked += members.looked();
            let near = self.near(top, &members.list);
            let near = self.read_near(pages, near)?;
            let fullest = (near.into_iter())
                .filter(|&to| self.takes(to, bytes, records, CAP))
                .max_by_key(|&to| (self.used(to), std::cmp::Reverse(to)));
            if let Some(to) = fullest {
                self.met = members;
                self.move_subtree(top, page, to);
                self.report.shared += 1;
                return Ok(());
            }
        }
        self.met = members;
        let nearest =
            (subtrees.iter()).min_by_key(|(bytes, _, top)| (bytes.abs_diff(target), *top));
        let &(_, _, top) = nearest.ok_or(MakeError::Broken("no subtree of a page"))?;
        let to = self.pages.len();
        self.pages.push(Pg::default());
        self.move_subtree(top, page, to);
        self.report.split += 1;
        Ok(())
    }

    /// Puts the records of a page that lost one and is under half into
    /// the fullest page near one of its subtrees that takes them and is
    /// then no more than nineteen twentieths full, where every record of
    /// the page that no record of the page names may leave it.
    fn join<P: Pages>(&mut self, pages: &P, page: usize) -> Result<(), MakeError> {
        let held = &self.pages[page];
        let bytes = self.used(page);
        if held.recs.is_empty() || bytes * 2 >= CAP {
            return Ok(());
        }
        let tops: Vec<usize> = (held.recs.iter().copied())
            .filter(|&index| {
                !(self.recs[index].above)
                    .is_some_and(|above| !self.recs[above].gone && self.recs[above].page == page)
            })
            .collect();
        if !tops.iter().all(|&top| self.movable(top)) {
            let held_back = tops.iter().filter(|&&top| self.held_back(top)).count();
            self.report.held_back += held_back as u64;
            return Ok(());
        }
        let count = held.recs.len();
        let within = CAP * 19 / 20;
        let mut chosen: Option<(usize, usize)> = None;
        let mut members = std::mem::take(&mut self.met);
        for &top in &tops {
            members.clear();
            self.in_page(top, page, &mut members);
            self.report.looked += members.looked();
            let near = self.near(top, &members.list);
            for to in self.read_near(pages, near)? {
                let there = self.used(to);
                let better = chosen.is_none_or(|(most, at)| {
                    (there, std::cmp::Reverse(to)) > (most, std::cmp::Reverse(at))
                });
                if self.takes(to, bytes, count, within) && better {
                    chosen = Some((there, to));
                }
            }
        }
        self.met = members;
        let Some((_, to)) = chosen else {
            return Ok(());
        };
        for top in tops {
            self.move_subtree(top, page, to);
        }
        self.report.joined += 1;
        Ok(())
    }

    /// Restores the layout: pages that hold too much give, pages that
    /// lost a record and hold little are joined.
    fn settle<P: Pages>(&mut self, pages: &P) -> Result<(), MakeError> {
        loop {
            // The lowest page that holds too much: a page that no record
            // came into and whose records are as they were holds no
            // more than it did.
            while let Some(page) = self.suspect.first() {
                if self.over(page) {
                    break;
                }
                self.suspect.remove(page);
            }
            if let Some(page) = self.suspect.first() {
                self.split(pages, page)?;
                continue;
            }
            let Some(page) = self.sparse.pop_first() else {
                debug_assert!((0..self.pages.len()).all(|page| !self.over(page)));
                return Ok(());
            };
            self.join(pages, page)?;
        }
    }
}

fn link_of(link: &LinkBy<'_>) -> Lk {
    Lk {
        to: match link.child.at {
            Some(place) => To::Page(place),
            None => To::New(link.child.identity),
        },
        key_len: link.key_len,
        heights: link.heights,
        hash: *link.hash,
        aggregate: Bytes::own(link.aggregate),
    }
}

fn to_of(named: Named) -> To {
    match named.at {
        Some(place) => To::Page(place),
        None => To::New(named.identity),
    }
}

/// What a walk from the roots still has to visit: a node, the record
/// that names it with the position of the name among that record's
/// names, and its Merk.
struct Visit {
    named: Named,
    from: Option<usize>,
    via: usize,
    merk: usize,
}

/// Decides where every record, every value and every flat row lies after
/// the group `group` over the pages `pages` of the epoch below it, whose
/// flat tree has the root `flat_root`.
///
/// The group is held to its rules (`maker::group`, G1 to G7), and what
/// breaks one is refused by its name ([`GroupFault`]).
pub fn lay_out<P: Pages, G: Group>(
    pages: &P,
    flat_root: Option<PageNumber>,
    group: &G,
) -> Result<Layout, MakeError> {
    lay_out_with(pages, flat_root, group, None)
}

/// As [`lay_out`], and makes the next `count` pages of the relayout
/// whose pass `pass` is: the records of the tree from the top, level by
/// level, in new pages that are nine tenths full (the module `relay` of
/// this one has the rules).
///
/// The pass is not changed: when the write-back of the layout is
/// carried out, the caller tells it with [`Pass::taken`].
pub fn lay_out_relaying<P: Pages, G: Group>(
    pages: &P,
    flat_root: Option<PageNumber>,
    group: &G,
    pass: &Pass,
    count: u32,
) -> Result<Layout, MakeError> {
    lay_out_with(pages, flat_root, group, Some((pass, count)))
}

fn lay_out_with<P: Pages, G: Group>(
    pages: &P,
    flat_root: Option<PageNumber>,
    group: &G,
    relay: Option<(&Pass, u32)>,
) -> Result<Layout, MakeError> {
    let mut layout = Layout {
        // Room for what a layout of a few pages holds, so that it does
        // not grow step by step.
        recs: Vec::with_capacity(256),
        pages: Vec::with_capacity(32),
        images: Vec::with_capacity(32),
        parts: Vec::new(),
        hashes: Vec::new(),
        by_slot: Vec::with_capacity(1024),
        fresh: HashMap::default(),
        naming: false,
        dangling: HashMap::default(),
        twice: Vec::new(),
        settled: false,
        second: None,
        by_number: HashMap::default(),
        suspect: Lowest::default(),
        sparse: Lowest::default(),
        met: Met::default(),
        sums: Vec::new(),
        summed: 0,
        roots: Vec::new(),
        merks: Vec::new(),
        by_generation: HashMap::default(),
        vps: Vec::new(),
        vimages: Vec::new(),
        by_vnumber: HashMap::default(),
        long_gone: Vec::new(),
        relen: Vec::new(),
        fps: Vec::new(),
        by_fnumber: HashMap::default(),
        flat_root: flat_root.map(Fref::At),
        covers: group.covers(),
        counter: group.counter(),
        doing: None,
        report: MakeReport::default(),
    };
    // The entries by the place of their record, for the links of an
    // entry that states hashes alone.
    let mut at_place: HashMap<NodePlace, Identity> = HashMap::default();
    let mut last: Option<Identity> = None;
    // Whether the group removes a node: only then is it asked in which
    // Merk the epoch below named a node, and whether a record that stays
    // names one that is gone.
    let mut removes = false;
    for entry in group.entries() {
        if last.is_some_and(|last| last >= entry.identity) {
            return Err(GroupFault::Order.into());
        }
        last = Some(entry.identity);
        removes |= matches!(entry.change, Change::Removed);
        if let Some(place) = entry.at {
            at_place.insert(place, entry.identity);
        }
    }
    // The roots: the root Merk's once, and each with the row that names
    // it, under the key of a row of its kind and its generation.
    let mut root_rows: Vec<(Vec<u8>, usize)> = Vec::new();
    let mut bases = 0usize;
    for (position, root) in group.roots().enumerate() {
        let generation = root.generation;
        bases += usize::from(root.kind == RootKind::Base);
        match root.row {
            Some(row) => {
                let of_key = match (root.kind, FlatRow::of(row.key)) {
                    (
                        RootKind::Base | RootKind::Unhosted,
                        Ok(FlatRow::Namespace { generation, .. }),
                    )
                    | (RootKind::Dropped, Ok(FlatRow::Drop { generation, .. })) => Some(generation),
                    _ => None,
                };
                if of_key != Some(generation) {
                    return Err(GroupFault::RowKey { generation }.into());
                }
                root_rows.push((row.key.to_vec(), position));
            }
            None if root.root.is_some() || root.kind == RootKind::Base => {
                return Err(GroupFault::NoRow { generation }.into())
            }
            None => {}
        }
    }
    if bases != 1 {
        return Err(GroupFault::Base { named: bases }.into());
    }
    root_rows.sort();
    if root_rows.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(GroupFault::RowOrder.into());
    }
    // The rows: in the order of their keys, each once, none under the
    // key of a root's row and none that names a root. They are held to
    // that before any of them is put.
    let of_root =
        |key: &[u8]| (root_rows.binary_search_by(|(held, _)| held.as_slice().cmp(key))).is_ok();
    let mut before: Option<&[u8]> = None;
    for row in group.rows() {
        if before.is_some_and(|before| before >= row.key) || of_root(row.key) {
            return Err(GroupFault::RowOrder.into());
        }
        before = Some(row.key);
        if row.value.is_some_and(|value| names_root(row.key, value)) {
            return Err(GroupFault::RootRow.into());
        }
    }
    let mut reached: HashSet<Identity> = HashSet::default();
    let mut waiting: Vec<Visit> = Vec::new();
    // The Merk in which the epoch below named a node, by the node's
    // place: of what a record named that the group states anew or
    // removes.
    let mut was_in: HashMap<NodePlace, Generation> = HashMap::default();
    // What the records that the group states anew or removes said, as
    // they were read, of the nodes that they named, by the places; and
    // the nodes with no entry that a stated record names at a place of
    // which nothing that was read says anything yet, each with what
    // the record says of it.
    let mut said_before: HashMap<NodePlace, Was> = HashMap::default();
    let mut unread: Vec<(Named, Option<Was>)> = Vec::new();
    for (position, root) in group.roots().enumerate() {
        let to = root.root.map(to_of);
        let merk = layout.merk(Mrk::new(
            root.generation,
            to,
            Err(position),
            root.own_value_pages,
        ))?;
        layout.roots.push(Rooted {
            kind: root.kind,
            to,
            merk,
            row: root
                .row
                .map(|row| (row.tree_type, row.columns, row.unlinked)),
        });
        if let Some(named) = root.root {
            waiting.push(Visit {
                named,
                from: None,
                via: 0,
                merk,
            });
        }
    }
    waiting.reverse();
    while let Some(visit) = waiting.pop() {
        let Visit {
            named,
            from,
            via,
            merk,
        } = visit;
        let identity = named.identity;
        let Some(entry) = group.entry(identity) else {
            // A node the group did not change: it stays where it is.
            let Some(place) = named.at else {
                return Err(GroupFault::NoEntry { identity }.into());
            };
            // The record at its place is its own: by the entries and
            // the pages that are read, where they say. A root is read
            // here, and a node that a record names waits where they
            // say nothing, until every record that the group states
            // anew or removes was read.
            let there = (at_place.get(&place).copied()).or_else(|| {
                (layout.rec_of(To::Page(place))).map(|index| layout.recs[index].identity)
            });
            if there.is_some_and(|there| there != identity) {
                return Err(GroupFault::NoRecord { identity, place }.into());
            }
            match from {
                None => {
                    if let Some(index) = layout.find(pages, named)? {
                        layout.recs[index].rooted = true;
                    }
                }
                Some(_) if there.is_some() => layout.report.places_known += 1,
                Some(from) => unread.push((named, layout.said_at(from, via))),
            }
            continue;
        };
        if entry.at != named.at {
            return Err(GroupFault::Place { identity }.into());
        }
        if entry.generation != layout.merks[merk].generation {
            return Err(GroupFault::Generation { identity }.into());
        }
        if !reached.insert(identity) {
            return Err(GroupFault::ReachedTwice { identity }.into());
        }
        let found = layout.find(pages, named)?;
        if let (Change::Record(_), Some(index)) = (entry.change, found) {
            let parts = layout.apart(index)?;
            said_in(&layout.parts[parts], &mut said_before);
            if removes {
                names_in(&layout.parts[parts], entry.generation, &mut was_in);
            }
        }
        let index = match (entry.change, found) {
            (Change::Removed, _) => return Err(GroupFault::Removed { identity }.into()),
            (Change::Hashes { .. }, None) => {
                return Err(GroupFault::NothingKept { identity }.into())
            }
            (
                Change::Hashes {
                    left,
                    right,
                    value_hash,
                },
                Some(index),
            ) => {
                let names = layout.recs[index].names;
                if left.is_some() && names[0].is_none() || right.is_some() && names[1].is_none() {
                    return Err(GroupFault::NoLink { identity }.into());
                }
                layout.recs[index].kept = false;
                let stated = Hashes {
                    left: left.copied(),
                    right: right.copied(),
                    value: value_hash.copied(),
                };
                // The record stays in the bytes it was read with, and
                // the hashes wait for the image. Only the hash of a value
                // of which the record keeps none makes the record longer:
                // it is then taken apart.
                let held = layout.recs[index].parts != NO_PARTS;
                let grows =
                    value_hash.is_some() && !held && layout.read_of(index)?.value_hash()?.is_none();
                if held || grows {
                    let parts = layout.apart(index)?;
                    layout.parts[parts].state(&stated);
                    let image = layout.image_of(&layout.recs[index]);
                    let alone = layout.parts[parts].alone(identity, image)?;
                    layout.recs[index].alone = alone;
                } else {
                    layout.recs[index].hashes = layout.hashes.len() as u32;
                    layout.hashes.push(stated);
                }
                index
            }
            (Change::Record(record), found) => {
                layout.state(identity, &record, found, from, merk)?
            }
        };
        layout.recs[index].at_hand = true;
        layout.recs[index].rooted = from.is_none();
        layout.touch(index);
        // The nodes that a stated record names, as it states them: a
        // child by the side of its link, and the root of a Merk that it
        // hosts by the Merk's position. Each is taken by itself: two
        // that are said to lie at one place are two nodes to look for
        // there.
        let (links, roots): ([Option<Named>; 2], &[MerkBy]) = match entry.change {
            Change::Record(record) => {
                let child = |link: &Option<LinkBy<'_>>| link.as_ref().map(|link| link.child);
                let roots = match record.hosting {
                    HostingBy::Merks(merks) => merks,
                    _ => &[],
                };
                ([child(&record.left), child(&record.right)], roots)
            }
            _ => ([None; 2], &[]),
        };
        // Its children and the roots it hosts, where the group changed
        // them or the entry states them; and the Merks it hosts. Each
        // with its position among the names of the record, and with
        // what the entry states of it.
        let mut named: Vec<(To, usize, usize, Option<Named>)> = Vec::new();
        for (side, said) in links.into_iter().enumerate() {
            if let Some(to) = layout.recs[index].names[side] {
                named.push((to, merk, side, said));
            }
        }
        let hosted = layout.hosted_of(index)?;
        for (position, hosted) in hosted.into_iter().enumerate() {
            let root = hosted.root;
            let hosted = layout.merk(hosted)?;
            let said = roots.get(position).and_then(|merk| merk.root);
            named.extend(root.map(|root| (root, hosted, 2 + position, said)));
        }
        for (to, merk, via, said) in named.into_iter().rev() {
            let below = match to {
                To::New(identity) => Named { identity, at: None },
                To::Page(place) => match (said, at_place.get(&place)) {
                    (Some(named), _) => {
                        debug_assert_eq!(named.at, Some(place));
                        named
                    }
                    (None, Some(&identity)) => Named {
                        identity,
                        at: Some(place),
                    },
                    (None, None) => continue,
                },
            };
            waiting.push(Visit {
                named: below,
                from: Some(index),
                via,
                merk,
            });
        }
    }
    // What the group removed leaves its page, and every other entry was
    // reached.
    let mut removed: Vec<(Identity, NodePlace, Generation)> = Vec::new();
    for entry in group.entries() {
        let identity = entry.identity;
        match entry.change {
            Change::Removed if reached.contains(&identity) => {
                return Err(GroupFault::Removed { identity }.into())
            }
            Change::Removed => {
                let named = Named {
                    identity,
                    at: entry.at,
                };
                if let Some(index) = layout.find(pages, named)? {
                    let parts = layout.apart(index)?;
                    names_in(&layout.parts[parts], entry.generation, &mut was_in);
                    said_in(&layout.parts[parts], &mut said_before);
                    removed.extend(entry.at.map(|place| (identity, place, entry.generation)));
                    layout.take(index);
                    layout.recs[index].gone = true;
                    // Its value leaves the page it lay in.
                    if let Val::Outside { page, .. } = layout.parts[parts].value {
                        let merk = (layout.by_generation.get(&entry.generation).copied())
                            .ok_or(GroupFault::NoMerk { identity })?;
                        let key = layout.key(index)?.to_vec();
                        layout.merks[merk].ops.push(Vop {
                            key,
                            identity,
                            rec: None,
                            old: Some(page),
                            new: None,
                        });
                    }
                }
            }
            _ if !reached.contains(&identity) => {
                return Err(GroupFault::Unreached { identity }.into())
            }
            _ => {}
        }
    }
    // A node that a stated record names and that the group does not
    // state lies where the record says (G2). A page that the walk
    // above has read shows it: the record at the place has to be the
    // node's. Where none that was read holds the place, a record that
    // the group states anew or removes may have named the place
    // before and said of the node there what the stated record says,
    // by the same link or as the root of the same Merk. The pages then
    // have at that place the node that they linked so, and the place
    // is taken with no read: the identity that the group says of the
    // node is held to no record. Any other place is read, and the
    // record there has to be the node's. One node is taken for a
    // place at the word of the record before: the page is read for
    // another node that is said there. And a node that is taken at
    // that word is held once more to the pages that were read for the
    // others. A page that is read behind this, where the records are
    // laid out anew, shows nothing of it.
    let mut at_a_word: HashMap<NodePlace, Identity> = HashMap::default();
    for (named, said) in unread {
        let Some(place) = named.at else {
            continue;
        };
        let identity = named.identity;
        let known = match layout.rec_of(To::Page(place)) {
            Some(index) if layout.recs[index].identity != identity => {
                return Err(GroupFault::NoRecord { identity, place }.into());
            }
            Some(_) => true,
            None => {
                let said = said.is_some() && said_before.get(&place) == said.as_ref();
                said && *at_a_word.entry(place).or_insert(identity) == identity
            }
        };
        if known {
            layout.report.places_known += 1;
        } else {
            layout.find(pages, named)?;
            layout.report.places_read += 1;
        }
    }
    for (place, identity) in at_a_word {
        let read = layout.rec_of(To::Page(place));
        if read.is_some_and(|index| layout.recs[index].identity != identity) {
            return Err(GroupFault::NoRecord { identity, place }.into());
        }
    }
    // A removed node is of the Merk in which the epoch below named it.
    for (identity, place, generation) in removed {
        if was_in.get(&place).is_some_and(|&named| named != generation) {
            return Err(GroupFault::Generation { identity }.into());
        }
    }
    // No record that stays names one that is gone: a record is gone
    // only where the group removed its node.
    let gone = (0..layout.recs.len())
        .filter(|&index| removes && !layout.recs[index].gone)
        .flat_map(|index| layout.belows(index))
        .find(|&below| layout.recs[below].gone);
    if let Some(below) = gone {
        let identity = layout.recs[below].identity;
        return Err(GroupFault::Removed { identity }.into());
    }
    layout.name_above()?;
    // The relayout takes its records before the layout is restored: a
    // page that it leaves under half is joined like any other.
    if let Some((pass, count)) = relay {
        layout.relay(pages, pass, count)?;
    }
    layout.settle(pages)?;
    debug_assert!(layout.named_right());
    // Every record lies where it stays.
    layout.settled = true;
    // A record is as long whichever page its value lies in, so the
    // values are laid out when the records lie where they stay.
    layout.lay_values(pages)?;
    // The rows, those of the roots among them, in the order of their
    // keys.
    let mut root_rows = root_rows.into_iter().peekable();
    let mut rows = group.rows().peekable();
    loop {
        let of_root = match (rows.peek(), root_rows.peek()) {
            (None, None) => break,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some(row), Some((key, _))) => key.as_slice() <= row.key,
        };
        let (key, entry) = match (
            of_root,
            rows.next_if(|_| !of_root),
            root_rows.next_if(|_| of_root),
        ) {
            (false, Some(row), _) => {
                let entry = row.value.map(|value| Fe::of(row.key, value)).transpose()?;
                (row.key.to_vec(), entry)
            }
            (true, _, Some((key, root))) => {
                let entry = layout.root_row(&key, root)?;
                (key, Some(entry))
            }
            _ => return Err(MakeError::Broken("a row that was seen is gone")),
        };
        layout.row(pages, &key, entry)?;
    }
    Ok(layout)
}

/// Says of each node that the record `rec` names, as it was read, the
/// generation of the Merk that the node is in: `generation` for a
/// child, and for the root of a Merk that the record hosts that Merk's.
fn names_in(rec: &Parts, generation: Generation, into: &mut HashMap<NodePlace, Generation>) {
    for link in rec.left.iter().chain(&rec.right) {
        if let To::Page(place) = link.to {
            into.insert(place, generation);
        }
    }
    if let Host::Merks(merks) = &rec.hosting {
        for merk in merks {
            if let Some(To::Page(place)) = merk.root {
                into.insert(place, merk.generation);
            }
        }
    }
}

/// What a record says of the node that it names at a place: of a child
/// what its link holds, and of the root of a Merk that it hosts the
/// Merk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Was {
    Child {
        key_len: u8,
        heights: Heights,
        hash: Hash,
    },
    Root(Generation),
}

impl Was {
    fn of(link: &Lk) -> Self {
        Self::Child {
            key_len: link.key_len,
            heights: link.heights,
            hash: link.hash,
        }
    }
}

/// Says of each place that the record `rec` names, as it was read, what
/// the record says of the node there.
fn said_in(rec: &Parts, into: &mut HashMap<NodePlace, Was>) {
    for link in rec.left.iter().chain(&rec.right) {
        if let To::Page(place) = link.to {
            into.insert(place, Was::of(link));
        }
    }
    if let Host::Merks(merks) = &rec.hosting {
        for merk in merks {
            if let Some(To::Page(place)) = merk.root {
                into.insert(place, Was::Root(merk.generation));
            }
        }
    }
}

/// Whether a row with this key and this value names a root: a drop
/// record, or an entry among the namespaces that says no element hosts
/// its Merk.
fn names_root(key: &[u8], value: &[u8]) -> bool {
    match FlatRow::of(key) {
        Ok(FlatRow::Drop { .. }) => true,
        Ok(FlatRow::Namespace { .. }) => {
            NamespaceEntry::read(value).is_ok_and(|entry| entry.unhosted.is_some())
        }
        _ => false,
    }
}

impl Layout {
    /// What the record `index`, which an entry states, says of the node
    /// that is the name `via` among its names: a child by its side, and
    /// behind them the root of each Merk that it hosts.
    fn said_at(&self, index: usize, via: usize) -> Option<Was> {
        let parts = self.parts.get(self.recs[index].parts as usize)?;
        match via {
            0 => parts.left.as_ref().map(Was::of),
            1 => parts.right.as_ref().map(Was::of),
            _ => match &parts.hosting {
                Host::Merks(merks) => {
                    let merk = merks.get(via - 2)?;
                    Some(Was::Root(merk.generation))
                }
                _ => None,
            },
        }
    }

    /// Takes the record that an entry states: over the record `found` of
    /// the epoch below, or as a new record in the page of the record
    /// `from` that names it.
    fn state(
        &mut self,
        identity: Identity,
        record: &RecordBy<'_>,
        found: Option<usize>,
        from: Option<usize>,
        merk: usize,
    ) -> Result<usize, MakeError> {
        let nothing_kept = GroupFault::NothingKept { identity };
        // The record of the epoch below, taken apart: what the entry
        // keeps of it is read there.
        let below = match found {
            Some(index) => Some(self.apart(index)?),
            None => None,
        };
        let hosting = match (record.hosting, below) {
            (HostingBy::Kept, Some(below)) => self.parts[below].hosting.clone(),
            (HostingBy::Kept, None) | (HostingBy::Nothing, _) => Host::Nothing,
            (HostingBy::Under, _) => Host::Under,
            (HostingBy::Merks(merks), _) => {
                if merks.is_empty() || merks.len() > spine::MAX_HOSTED {
                    return Err(MakeError::TooManyHosted { given: merks.len() });
                }
                // Whether a Merk's values lie in pages of its own is said
                // of the image: what the record had stays until the
                // values are laid out.
                let before = match below.map(|below| &self.parts[below].hosting) {
                    Some(Host::Merks(before)) => before.as_slice(),
                    _ => &[],
                };
                Host::Merks(
                    (merks.iter().enumerate())
                        .map(|(position, merk)| Mk {
                            tree_type: merk.tree_type,
                            generation: merk.generation,
                            unlinked: merk.unlinked,
                            own_value_pages: (before.get(position)).is_some_and(|before| {
                                before.generation == merk.generation && before.own_value_pages
                            }),
                            root: merk.root.map(to_of),
                        })
                        .collect(),
                )
            }
        };
        // What the entry of a value that stays outside its record states
        // of the length of Merk's record: the two bytes of the record of
        // the epoch below.
        let stated = match (record.value, below.map(|below| &self.parts[below])) {
            (ValueBy::Kept, Some(below)) => match below.value {
                Val::Outside { len, .. } => Some((len, below.merk_len(len as usize))),
                Val::Inline(_) => None,
            },
            _ => None,
        };
        // The value page that the value of the epoch below lies in, and
        // the value that goes into one now.
        let mut leaves: Option<Vat> = None;
        let mut enters: Option<Vec<u8>> = None;
        let value = match (record.value, below) {
            (ValueBy::Kept, Some(below)) => self.parts[below].value.clone(),
            (ValueBy::Kept, None) => return Err(nothing_kept.into()),
            (ValueBy::Stated(bytes, kind), below) => {
                if let Some(Val::Outside { page, .. }) = below.map(|below| &self.parts[below].value)
                {
                    leaves = Some(*page);
                }
                if bytes.len() <= spine::INLINE_VALUE_MAX {
                    self.merks[merk].own = false;
                    Val::Inline(Bytes::own(bytes))
                } else {
                    enters = Some(bytes.to_vec());
                    let len = u32::try_from(bytes.len()).map_err(|_| MakeError::value_length())?;
                    Val::Outside {
                        page: Vat::Waiting,
                        len,
                        kind,
                    }
                }
            }
        };
        let parts = Parts {
            key: Bytes::own(record.key),
            left: record.left.as_ref().map(link_of),
            right: record.right.as_ref().map(link_of),
            feature: Bytes::own(record.feature),
            value_hash: record.value_hash.copied(),
            hosting,
            value,
        };
        let names = parts.names();
        let (index, at) = match (found, below) {
            (Some(index), Some(at)) => {
                self.parts[at] = parts;
                (index, at)
            }
            _ => {
                // A new record goes into the page of the record that
                // names it, and the root of a Merk that no record hosts
                // into a new page.
                let page = match from {
                    Some(from) => self.recs[from].page,
                    None => {
                        self.pages.push(Pg::default());
                        self.pages.len() - 1
                    }
                };
                let (index, at) = (self.recs.len(), self.parts.len());
                self.parts.push(parts);
                self.recs.push(Rec {
                    identity,
                    names,
                    found: not_found(),
                    parts: at as u32,
                    hashes: NO_HASHES,
                    was: None,
                    home: NO_IMAGE,
                    kept: false,
                    page,
                    slot: None,
                    above: from,
                    rooted: false,
                    at_hand: true,
                    relinked: false,
                    gone: false,
                    alone: 0,
                });
                self.fresh.insert(identity, index);
                self.pages[page].recs.push(index);
                self.pages[page].summed.set(0);
                (index, at)
            }
        };
        let alone = self.parts[at].alone(identity, self.image_of(&self.recs[index]))?;
        let rec = &mut self.recs[index];
        rec.names = names;
        rec.found = not_found();
        rec.kept = false;
        rec.alone = alone;
        // A value that stays under a record of another length: its entry
        // is made again with the length (two bytes that stand for the
        // same are no other length).
        if let Some((len, before)) = stated
            && self.parts[at].merk_len(len as usize) != before
        {
            self.relen.push(index);
        }
        if leaves.is_some() || enters.is_some() {
            self.merks[merk].ops.push(Vop {
                key: record.key.to_vec(),
                identity,
                rec: Some(index),
                old: leaves,
                new: enters,
            });
        }
        Ok(index)
    }

    /// What the layout counted so far.
    pub fn report(&self) -> MakeReport {
        self.report
    }

    /// Makes the images: takes a number for each new page and a place for
    /// each page that is made, the lowest number first, and gives every
    /// record without a slot the lowest free one of its page.
    pub fn write<S: Places>(mut self, places: &mut S) -> Result<Written, MakeError> {
        let mut back = WriteBack::new(self.covers, self.counter);
        // The numbers of the new pages, and what is given up.
        for page in 0..self.pages.len() {
            let held = &mut self.pages[page];
            match (held.number, held.recs.is_empty()) {
                (None, false) => {
                    held.number = Some(places.number()?);
                    self.report.new += 1;
                }
                (Some(number), true) => {
                    back.give_up(number);
                    self.report.given_up += 1;
                }
                _ => {}
            }
        }
        for held in &mut self.vps {
            match (held.number, held.gone) {
                (None, false) => {
                    held.number = Some(places.number()?);
                    self.report.value_new += 1;
                }
                (Some(number), true) => {
                    back.give_up(number);
                    self.report.value_given_up += 1;
                }
                _ => {}
            }
        }
        for held in &mut self.fps {
            match (held.number, held.gone) {
                (None, false) => {
                    held.number = Some(places.number()?);
                    self.report.flat_new += 1;
                }
                (Some(number), true) => {
                    back.give_up(number);
                    self.report.flat_given_up += 1;
                }
                _ => {}
            }
        }
        for &number in &self.long_gone {
            back.give_up(number);
            self.report.long_given_up += 1;
        }
        // What is made, by its number. The pages of a value that is
        // longer than a page get their numbers here, and the value's
        // entry its list of them.
        let mut jobs: Vec<(PageNumber, Job)> = Vec::new();
        for page in 0..self.vps.len() {
            let held = &mut self.vps[page];
            let (Some(number), true, false) = (held.number, held.dirty, held.gone) else {
                continue;
            };
            for entry in &mut held.entries {
                if let (Some(bytes), Vb::Made(body)) = (entry.fresh.take(), &mut entry.body) {
                    long_jobs(places, &bytes, body, &mut jobs)?;
                }
            }
            jobs.push((number, Job::Value(page)));
        }
        for page in 0..self.fps.len() {
            let held = &mut self.fps[page];
            let (Some(number), true, false) = (held.number, held.dirty, held.gone) else {
                continue;
            };
            match &mut held.kind {
                Fk::Leaf(entries) => {
                    for entry in entries {
                        if let Some(bytes) = entry.fresh.take() {
                            long_jobs(places, &bytes, &mut entry.body, &mut jobs)?;
                        }
                    }
                    jobs.push((number, Job::Leaf(page)));
                }
                Fk::Branch { .. } => jobs.push((number, Job::Branch(page))),
            }
        }
        // The slots.
        for page in 0..self.pages.len() {
            if !self.pages[page].dirty {
                continue;
            }
            let members = self.pages[page].recs.clone();
            let mut taken = [false; Slot::PER_PAGE];
            for &index in &members {
                if let Some(slot) = self.recs[index].slot {
                    taken[slot.index()] = true;
                }
            }
            let mut free = (0..Slot::PER_PAGE).filter(|&slot| !taken[slot]);
            for &index in &members {
                if self.recs[index].slot.is_none() {
                    let slot = free.next().and_then(Slot::new);
                    self.recs[index].slot =
                        Some(slot.ok_or(MakeError::Broken("a page with more records than slots"))?);
                }
            }
        }
        for (page, held) in self.pages.iter().enumerate() {
            if let (Some(number), true, false) = (held.number, held.dirty, held.recs.is_empty()) {
                jobs.push((number, Job::Spine(page)));
            }
        }
        // The rows of the roots whose records got their place just now.
        for page in 0..self.fps.len() {
            let Fk::Leaf(entries) = &self.fps[page].kind else {
                continue;
            };
            for position in 0..entries.len() {
                let Fk::Leaf(entries) = &self.fps[page].kind else {
                    continue;
                };
                let Some(root) = entries[position].root else {
                    continue;
                };
                let place = (self.roots[root].to)
                    .map(|to| self.place_of(to))
                    .transpose()?;
                let value = self.root_value(root, place)?;
                if let Fk::Leaf(entries) = &mut self.fps[page].kind {
                    let entry = &mut entries[position];
                    let planned =
                        matches!(&entry.body, Body::Whole(held) if held.len() == value.len());
                    if !planned {
                        return Err(MakeError::Broken(
                            "the row of a root is not as long as planned",
                        ));
                    }
                    entry.body = Body::Whole(value.into_boxed_slice());
                    entry.root = None;
                }
            }
        }
        // The images, the lowest number first.
        jobs.sort_unstable_by_key(|&(number, _)| number);
        for (number, job) in jobs {
            let place = places.place()?;
            let image = match job {
                Job::Spine(page) => {
                    let mut members = self.pages[page].recs.clone();
                    members.sort_unstable_by_key(|&index| self.recs[index].slot);
                    // How each record goes into the image. One that stays
                    // as it is, in its slot, and that names every record
                    // at the place it had, goes by its bytes as the page
                    // had them. One that was taken apart is made from its
                    // parts. Any other goes by the bytes it was read
                    // with, with the places that the records it names
                    // have now and the hashes that an entry stated.
                    let home = self.pages[page].home;
                    let slots_at = self.pages[page].slots_at;
                    let mut ways = Vec::with_capacity(members.len());
                    for &index in &members {
                        let rec = &self.recs[index];
                        let slot = rec
                            .slot
                            .ok_or(MakeError::Broken("a record without a slot"))?;
                        let mut as_read = rec.kept
                            && Some(rec.home) == home
                            && rec.was == Some(NodePlace::new(number, slot));
                        let mut places = [None; NAMES];
                        for (position, now) in places.iter_mut().enumerate() {
                            if let Some(to) = rec.names[position] {
                                let found = self.below(index, position);
                                let place = self.place_found(found, to)?;
                                as_read &= To::Page(place) == to;
                                *now = Some(place);
                            }
                        }
                        let parts = self.parts.get(rec.parts as usize);
                        if let Some(Val::Outside { page, .. }) = parts.map(|parts| &parts.value) {
                            self.value_page_of(*page)?;
                        }
                        let way = match (as_read, parts) {
                            (true, _) => Way::Bytes,
                            (false, Some(_)) => Way::Parts,
                            (false, None) => Way::Patched,
                        };
                        ways.push((slot, way, places));
                    }
                    let read = match home.and_then(|home| self.images.get(home as usize)) {
                        Some(image) => Some(SpinePage::from_opened(image)?),
                        None => None,
                    };
                    let place_of = |to| {
                        self.place_of(to)
                            .unwrap_or(NodePlace::new(number, Slot::MIN))
                    };
                    let value_page_of = |page| self.value_page_of(page).unwrap_or(number);
                    let mut builder = SpineBuilder::new(number);
                    let mut merks = Vec::new();
                    let mut at = 0;
                    while at < members.len() {
                        let (index, (slot, way, places)) = (members[at], ways[at]);
                        let rec = &self.recs[index];
                        at += 1;
                        match way {
                            Way::Bytes => {
                                // The run: the records behind it that go
                                // by their bytes too, as far as the page
                                // held no other record between two of
                                // them.
                                let read = read.as_ref().ok_or(MakeError::Broken(
                                    "a record of no image goes by its bytes",
                                ))?;
                                let mut last = slot;
                                while let Some(&(next, Way::Bytes, _)) = ways.get(at) {
                                    let between =
                                        slots_at + last.index() + 1..slots_at + next.index();
                                    let free = (self.by_slot.get(between))
                                        .is_some_and(|held| held.iter().all(|&rec| rec == NO_REC));
                                    if !free {
                                        break;
                                    }
                                    last = next;
                                    at += 1;
                                }
                                builder.push_records(read, slot, last)?;
                            }
                            Way::Parts => {
                                let node = self.parts_of(index)?.node(
                                    rec.identity,
                                    self.image_of(rec),
                                    &place_of,
                                    &value_page_of,
                                    &mut merks,
                                );
                                builder.push(slot, &node)?;
                            }
                            Way::Patched => {
                                let hashes = self.hashes.get(rec.hashes as usize);
                                let patch = Patch {
                                    places,
                                    left_hash: hashes.and_then(|hashes| hashes.left.as_ref()),
                                    right_hash: hashes.and_then(|hashes| hashes.right.as_ref()),
                                    value_hash: hashes.and_then(|hashes| hashes.value.as_ref()),
                                };
                                builder.push_patched(slot, &self.read_of(index)?, &patch)?;
                            }
                        }
                    }
                    self.report.made += 1;
                    let image = builder.finish(place)?;
                    if cfg!(debug_assertions) {
                        // A debug build takes every record of the page
                        // apart and holds the image to what the parts
                        // make.
                        for &index in &members {
                            self.apart(index)?;
                        }
                        let place_of = |to| {
                            self.place_of(to)
                                .unwrap_or(NodePlace::new(number, Slot::MIN))
                        };
                        let value_page_of = |page| self.value_page_of(page).unwrap_or(number);
                        let made = SpinePage::from_opened(&image)?;
                        for (&index, &(slot, way, _)) in members.iter().zip(&ways) {
                            let rec = &self.recs[index];
                            let node = self.parts_of(index)?.node(
                                rec.identity,
                                self.image_of(rec),
                                &place_of,
                                &value_page_of,
                                &mut merks,
                            );
                            debug_assert_eq!(
                                made.node(slot)?,
                                Some(node),
                                "the record that went into the image ({way:?}) is the one its parts make"
                            );
                        }
                    }
                    image
                }
                Job::Value(page) => {
                    let held = &self.vps[page];
                    let mut builder = match held.own {
                        true => {
                            let next = match held.next {
                                Next::None => None,
                                Next::At(next) => Some(next),
                                Next::In(next) => Some(self.value_page_of(Vat::In(next))?),
                            };
                            ValueBuilder::own(number, next, self.hint_of(page))?
                        }
                        false => ValueBuilder::shared(number),
                    };
                    for entry in &held.entries {
                        // An entry that was read goes as its page has
                        // it, with the length of Merk's record that it
                        // states now.
                        let image = (self.vimages.get(entry.home as usize)).map(|image| &**image);
                        let view = match (&entry.body, image) {
                            (Vb::Made(body), _) => ValueEntry {
                                identity: entry.identity,
                                merk_len: entry.merk_len,
                                key: entry.key.get(image),
                                value: body.value()?,
                            },
                            (Vb::Read(at), Some(image)) => {
                                let read = ValuePage::from_opened(image)?
                                    .entry(usize::from(*at))?
                                    .ok_or(MakeError::Broken("a value page lost an entry"))?;
                                debug_assert_eq!(read.identity, entry.identity);
                                ValueEntry {
                                    merk_len: entry.merk_len,
                                    ..read
                                }
                            }
                            (Vb::Read(_), None) => {
                                return Err(MakeError::Broken("an entry of no image"))
                            }
                        };
                        builder.push(&view)?;
                    }
                    self.report.value_made += 1;
                    builder.finish(place)?
                }
                Job::Leaf(page) => {
                    let Fk::Leaf(entries) = &self.fps[page].kind else {
                        return Err(MakeError::Broken("a leaf is none"));
                    };
                    let (Some(first), Some(last)) = (entries.first(), entries.last()) else {
                        return Err(MakeError::Broken("a leaf with no row stays"));
                    };
                    let shared = flat::common_prefix_len(&first.key, &last.key);
                    let mut builder = FlatLeafBuilder::new(number, &first.key[..shared])?;
                    for entry in entries {
                        let value = match &entry.body {
                            Body::Whole(value) => EntryValue::Whole(value),
                            Body::Long {
                                len,
                                level,
                                list,
                                tail,
                            } => EntryValue::Long {
                                len: *len,
                                level: *level,
                                list: PageList::new(list)
                                    .ok_or(MakeError::Broken("a list of no whole numbers"))?,
                                tail,
                            },
                        };
                        builder.push(&entry.key, &value)?;
                    }
                    self.report.flat_made += 1;
                    builder.finish(place)?
                }
                Job::Branch(page) => {
                    let Fk::Branch { level, first, seps } = &self.fps[page].kind else {
                        return Err(MakeError::Broken("a branch is none"));
                    };
                    let (Some(low), Some(high)) = (seps.first(), seps.last()) else {
                        return Err(MakeError::Broken("a branch with no separator stays"));
                    };
                    let shared = flat::common_prefix_len(&low.0, &high.0);
                    let first = self.flat_number(*first)?;
                    let mut builder =
                        FlatBranchBuilder::new(number, *level, &low.0[..shared], first)?;
                    for (separator, child) in seps {
                        builder.push(separator, self.flat_number(*child)?)?;
                    }
                    self.report.flat_made += 1;
                    builder.finish(place)?
                }
                Job::Long(bytes) => {
                    self.report.long_made += 1;
                    long_page(number, &bytes, place)?
                }
                Job::Index(level, numbers) => {
                    self.report.long_made += 1;
                    long_index_page(number, level, &numbers, place)?
                }
            };
            back.image(number, place, image);
        }
        // The nodes that were given a place.
        for index in 0..self.recs.len() {
            let rec = &self.recs[index];
            if rec.gone {
                continue;
            }
            let now = self.place_of_rec(index)?;
            if rec.was != Some(now) {
                back.moved(rec.identity, now);
                self.report.moved += 1;
            }
        }
        back.set_flat_root(
            (self.flat_root)
                .map(|root| self.flat_number(root))
                .transpose()?,
        );
        let mut roots = Vec::with_capacity(self.roots.len());
        for rooted in &self.roots {
            roots.push(RootMade {
                kind: rooted.kind,
                root: rooted.to.map(|to| self.place_of(to)).transpose()?,
                own_value_pages: self.merks[rooted.merk].own,
            });
        }
        let step = self.doing.as_ref().map(|doing| doing.step(&self.pages));
        Ok(Written {
            made: Made {
                back,
                roots,
                report: self.report,
                step,
            },
        })
    }

    fn place_of_rec(&self, index: usize) -> Result<NodePlace, MakeError> {
        let rec = &self.recs[index];
        let number = self.pages[rec.page].number;
        match (number, rec.slot) {
            (Some(number), Some(slot)) => Ok(NodePlace::new(number, slot)),
            _ => Err(MakeError::Broken("a record that is named has no place")),
        }
    }

    /// The number, after the write-back, of a flat page that a branch or
    /// the store names.
    fn flat_number(&self, at: Fref) -> Result<PageNumber, MakeError> {
        match at {
            Fref::At(number) => Ok(number),
            Fref::In(page) => match (self.fps[page].number, self.fps[page].gone) {
                (Some(number), false) => Ok(number),
                _ => Err(MakeError::Broken("a flat page that is named has no number")),
            },
        }
    }

    /// The place of the record that `to` names, where it is known before
    /// the pages have their numbers: a record that stays where it lay.
    fn known_place(&self, to: To) -> Option<NodePlace> {
        match (self.rec_of(to), to) {
            (Some(index), _) => {
                let rec = &self.recs[index];
                let number = self.pages[rec.page].number?;
                Some(NodePlace::new(number, rec.slot?))
            }
            (None, To::Page(place)) => Some(place),
            (None, To::New(_)) => None,
        }
    }

    /// The bytes of the row that names the root `root` of the group,
    /// with the place `place` of the root's record.
    fn root_value(&self, root: usize, place: Option<NodePlace>) -> Result<Vec<u8>, MakeError> {
        let rooted = &self.roots[root];
        let (tree_type, columns, unlinked) =
            (rooted.row).ok_or(MakeError::Broken("the row of a root that has none"))?;
        let merk = Unhosted {
            root: place,
            own_value_pages: self.merks[rooted.merk].own,
        };
        let mut value = Vec::new();
        let written = match rooted.kind {
            RootKind::Base | RootKind::Unhosted => NamespaceEntry {
                tree_type,
                columns,
                unlinked,
                unhosted: Some(merk),
            }
            .write(&mut value),
            RootKind::Dropped => Dropped {
                tree_type,
                columns,
                unlinked,
                merk,
            }
            .write(&mut value),
        };
        written.map_err(FormatError::Page)?;
        Ok(value)
    }

    /// The row that names the root `root` of the group. Where the root's
    /// record has no place yet, the row waits for it with a place in its
    /// stead.
    fn root_row(&self, key: &[u8], root: usize) -> Result<Fe, MakeError> {
        let (place, waits) = match self.roots[root].to {
            None => (None, false),
            Some(to) => match self.known_place(to) {
                Some(place) => (Some(place), false),
                None => (Some(NodePlace::new(PageNumber::MIN, Slot::MIN)), true),
            },
        };
        let mut entry = Fe::of(key, &self.root_value(root, place)?)?;
        entry.root = waits.then_some(root);
        Ok(entry)
    }

    /// The number, after the write-back, of the value page that a record
    /// names.
    fn value_page_of(&self, at: Vat) -> Result<PageNumber, MakeError> {
        match at {
            Vat::At(number) => Ok(number),
            Vat::In(page) => match (self.vps[page].number, self.vps[page].gone) {
                (Some(number), false) => Ok(number),
                _ => Err(MakeError::Broken(
                    "a value page that is named has no number",
                )),
            },
            Vat::Waiting => Err(MakeError::Broken("a value got no page")),
        }
    }

    /// The hint at the page before a value page of a Merk's own: the
    /// page that is known to be before it, or what the page said when it
    /// was read.
    fn hint_of(&self, page: usize) -> Option<PageNumber> {
        let held = &self.vps[page];
        let known = (held.prev)
            .filter(|&prev| !self.vps[prev].gone && self.vps[prev].next == Next::In(page))
            .and_then(|prev| self.vps[prev].number);
        known
            .or(held.before)
            .filter(|&hint| Some(hint) != held.number)
    }

    /// The place, after the write-back, of the record that `to` names.
    fn place_of(&self, to: To) -> Result<NodePlace, MakeError> {
        self.place_found(self.rec_of(to), to)
    }

    /// The place, after the write-back, of the record that `to` names,
    /// which is the record `found` where it is in memory.
    fn place_found(&self, found: Option<usize>, to: To) -> Result<NodePlace, MakeError> {
        match (found, to) {
            (Some(index), _) if self.recs[index].gone => {
                Err(MakeError::Broken("a record names one that is gone"))
            }
            (Some(index), _) => self.place_of_rec(index),
            (None, To::Page(place)) => Ok(place),
            (None, To::New(identity)) => Err(GroupFault::NoEntry { identity }.into()),
        }
    }
}

/// Gives the pages of a value that is longer than a page their numbers,
/// puts them among the images to make, and gives the value's entry the
/// list of them.
fn long_jobs<S: Places>(
    places: &mut S,
    bytes: &[u8],
    body: &mut Body,
    jobs: &mut Vec<(PageNumber, Job)>,
) -> Result<(), MakeError> {
    let Body::Long { level, list, .. } = body else {
        return Err(MakeError::Broken("bytes for long pages of a short value"));
    };
    let mut listed = Vec::with_capacity(bytes.len().div_ceil(long::LONG_ROOM));
    for chunk in bytes.chunks(long::LONG_ROOM) {
        let number = places.number()?;
        jobs.push((number, Job::Long(chunk.to_vec())));
        listed.push(number);
    }
    for index_level in 1..=*level {
        let mut above = Vec::with_capacity(listed.len().div_ceil(long::INDEX_ENTRIES));
        for chunk in listed.chunks(long::INDEX_ENTRIES) {
            let number = places.number()?;
            jobs.push((number, Job::Index(index_level, chunk.to_vec())));
            above.push(number);
        }
        listed = above;
    }
    let encoded = PageList::encode(&listed);
    if encoded.len() != list.len() {
        return Err(MakeError::Broken(
            "a long value's list is not as long as planned",
        ));
    }
    *list = encoded.into_boxed_slice();
    Ok(())
}

/// One image that a write-back makes.
enum Job {
    /// The spine page with this index.
    Spine(usize),
    /// The value page with this index.
    Value(usize),
    /// The leaf of the flat tree with this index.
    Leaf(usize),
    /// The branch of the flat tree with this index.
    Branch(usize),
    /// A page of a value that is longer than a page, with these bytes.
    Long(Vec<u8>),
    /// An index page of this level that lists these pages.
    Index(u8, Vec<PageNumber>),
}

/// A root that a group named, after the write-back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootMade {
    /// What names the root.
    pub kind: RootKind,
    /// The place of the root's record, or `None` for a Merk with no
    /// node.
    pub root: Option<NodePlace>,
    /// Whether every value of the Merk lies in value pages of the Merk's
    /// own.
    pub own_value_pages: bool,
}

/// What the maker made of a group.
#[derive(Debug)]
pub struct Made {
    back: WriteBack,
    roots: Vec<RootMade>,
    report: MakeReport,
    /// How far a pass of the relayout came.
    step: Option<relay::Step>,
}

/// What a layout wrote, before the top of the spine is named in it: a
/// write-back is whole only with its top.
#[derive(Debug)]
pub struct Written {
    made: Made,
}

/// The pages of the epoch below with the images of a write-back over
/// them: what the next epoch reads.
struct Over<'a, P> {
    below: &'a P,
    back: &'a WriteBack,
    images: HashMap<PageNumber, &'a Image>,
    given_up: HashSet<PageNumber>,
}

/// An image of the epoch below, or one of the write-back.
enum Either<'a, P: Pages + 'a> {
    Below(P::Pin<'a>),
    Made(&'a Image),
}

impl<'a, P: Pages + 'a> std::ops::Deref for Either<'a, P> {
    type Target = Image;

    fn deref(&self) -> &Image {
        match self {
            Self::Below(pin) => pin,
            Self::Made(image) => image,
        }
    }
}

impl<'b, P: Pages> Pages for Over<'b, P> {
    type Pin<'a>
        = Either<'a, P>
    where
        Self: 'a;

    fn epoch(&self) -> lignin_format::v2::Epoch {
        self.below.epoch()
    }

    fn page(&self, page: PageNumber) -> Result<Self::Pin<'_>, lignin_store::v2::Error> {
        if let Some(image) = self.images.get(&page) {
            return Ok(Either::Made(image));
        }
        if self.given_up.contains(&page) {
            return Err(lignin_store::v2::Error::NoPage { page });
        }
        self.below.page(page).map(Either::Below)
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        (self.back.moved_nodes().iter())
            .find(|moved| moved.identity == identity)
            .map(|moved| moved.place)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        let mut numbers: Vec<PageNumber> = (self.below.numbers())
            .filter(|page| !self.given_up.contains(page) && !self.images.contains_key(page))
            .chain(self.images.keys().copied())
            .collect();
        numbers.sort_unstable();
        numbers.into_iter()
    }
}

impl Made {
    /// The write-back.
    pub fn back(&self) -> &WriteBack {
        &self.back
    }

    /// The roots that the group named, in its order, each as it is after
    /// the write-back.
    pub fn roots(&self) -> &[RootMade] {
        &self.roots
    }

    /// What the maker counted.
    pub fn report(&self) -> MakeReport {
        self.report
    }
}

impl Written {
    /// Names the pages of the top of the spine in the write-back, and
    /// gives what was made: the first levels from the page of the root
    /// Merk's root, which every group names, through the images that
    /// were made and the pages of `pages`, the epoch below, that stay.
    pub fn name_top<P: Pages>(self, pages: &P) -> Result<Made, MakeError> {
        let mut made = self.made;
        let base = (made.roots.iter()).find_map(|made| match made.kind {
            RootKind::Base => made.root,
            _ => None,
        });
        let Some(root) = base else {
            return Ok(made);
        };
        let over = Over {
            below: pages,
            back: &made.back,
            images: (made.back.images())
                .map(|((page, _), image)| (page, image))
                .collect(),
            given_up: made.back.given_up().iter().copied().collect(),
        };
        let top = super::check::top(&over, root, TOP_LEVELS)
            .map_err(|_| MakeError::Broken("the top of the spine does not read"))?;
        drop(over);
        for (page, level) in top {
            made.back.top(page, level);
        }
        Ok(made)
    }
}
