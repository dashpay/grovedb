use lignin_format::{
    delta::{Delta, DeltaRun, DeltaRunWriter},
    tree_page::{CellContent, CellValue, Hash, HashField, Side, TreeLink, TreePage},
    value_log::{PendingValue, ValuePointer},
    CellAddress, FileId, PageId, PageSize, SlotId,
};
use lignin_store::load::FRAME_FORMAT;
use lignin_tree::node::{ChangeSink, Lease, NodePageMut};

use super::{Merges, RunSink};

const SIZE: PageSize = PageSize::DEFAULT;

/// Tells the sink of a copy and a sink that merges nothing of every change.
struct Both<'r> {
    merged: RunSink<'r>,
    plain: &'r mut Vec<u8>,
}

impl ChangeSink for Both<'_> {
    fn created(&mut self, page: PageId, departures: u64) {
        self.merged.created(page, departures);
        self.plain.clear();
        DeltaRunWriter::new(page, Some(departures), self.plain);
    }

    fn changed(&mut self, page: PageId, change: &Delta<'_>) {
        self.merged.changed(page, change);
        change
            .encode_into(self.plain)
            .expect("a record that a page took is one a run takes");
    }
}

fn page_id() -> PageId {
    PageId::new(7).expect("not zero")
}

fn pending(id: u8) -> CellValue<'static> {
    let value = PendingValue::new([id; PendingValue::ID_LEN], u32::from_le_bytes([id; 4]));
    CellValue::Pending(value.expect("a pending value"))
}

fn pointer(file: u8, offset: u64) -> CellValue<'static> {
    let len = u32::from_le_bytes([0x80 | file; 4]);
    let file = FileId::new(file.into()).expect("not zero");
    CellValue::OutOfLine(ValuePointer::new(file, offset, len).expect("a pointer"))
}

fn leaf<'a>(key: &'a [u8], hash: &'a Hash, value: CellValue<'a>) -> CellContent<'a> {
    CellContent {
        key,
        feature: &[0],
        value_hash: hash,
        kv_hash: hash,
        left: None,
        right: None,
        hosted_roots: &[],
        value,
        fragment_root: true,
    }
}

fn link(child: SlotId, hash: &Hash) -> TreeLink<'_> {
    TreeLink {
        child: CellAddress::new(page_id(), child),
        hash,
        heights: (0, 0),
        child_key_len: 1,
        aggregate: &[],
    }
}

fn image(frame: &[u8]) -> Vec<u8> {
    TreePage::from_validated(frame, FRAME_FORMAT)
        .expect("a tree page")
        .to_image()
}

/// The page that each run gives when applied to `base`, or to an empty
/// frame for a run that creates its page.
fn applied(base: &[u8], run: &[u8]) -> Vec<u8> {
    let mut frame = base.to_vec();
    DeltaRun::decode(run, FRAME_FORMAT)
        .expect("a run")
        .apply(&mut frame, SIZE, FRAME_FORMAT)
        .expect("the run applies");
    image(&frame)
}

fn records(run: &[u8]) -> usize {
    DeltaRun::decode(run, FRAME_FORMAT)
        .expect("a run")
        .deltas()
        .count()
}

#[test]
fn a_merged_run_gives_the_page_the_same_bytes_with_fewer_records() {
    let hashes: Vec<Hash> = (1..=12).map(|byte| [byte; 32]).collect();
    let (mut run, mut plain, mut merges) = (Vec::new(), Vec::new(), Merges::default());
    let mut removed = Vec::new();
    let mut frame = vec![0; SIZE.get()];
    let sink = Both {
        merged: RunSink {
            run: &mut run,
            merges: &mut merges,
            removed: &mut removed,
        },
        plain: &mut plain,
    };
    let mut nodes =
        NodePageMut::create(&mut frame, SIZE, page_id(), Lease::take(), sink).expect("a page");
    let a = nodes
        .insert(&leaf(b"a", &hashes[0], pending(1)))
        .expect("fits")
        .address()
        .slot();
    let b = (nodes.insert(&leaf(b"b", &hashes[0], CellValue::Inline(b"v"))))
        .expect("fits")
        .address()
        .slot();
    let c = nodes
        .insert(&leaf(b"c", &hashes[0], pointer(3, 64)))
        .expect("fits")
        .address()
        .slot();

    let mut node = nodes.node_mut(a).expect("a");
    node.set_hash(HashField::Value, &hashes[1]).expect("set");
    node.set_hash(HashField::KeyValue, &hashes[2]).expect("set");
    node.set_hash(HashField::Value, &hashes[3]).expect("merged");
    node.set_value(pending(2)).expect("folded into the insert");
    node.set_value(pending(3)).expect("folded into the insert");

    let mut node = nodes.node_mut(b).expect("b");
    node.set_link(Side::Left, Some(link(a, &hashes[4])))
        .expect("set");
    node.set_hash(HashField::Child(Side::Left), &hashes[5])
        .expect("set");
    node.set_hash(HashField::Child(Side::Left), &hashes[6])
        .expect("merged");
    node.set_link(Side::Left, Some(link(c, &hashes[7])))
        .expect("set");
    node.set_hash(HashField::Child(Side::Left), &hashes[8])
        .expect("not merged over the link");
    node.set_link(Side::Left, None).expect("set");

    let mut node = nodes.node_mut(c).expect("c");
    node.set_value(pointer(4, 128))
        .expect("folded into the insert");
    node.set_value(CellValue::Inline(b"short")).expect("set");
    node.set_value(pending(4)).expect("set");
    node.set_value(pending(5))
        .expect("folded into the record before");
    node.set_hash(HashField::Value, &hashes[9]).expect("set");

    nodes.node_mut(a).expect("a").remove().expect("removed");
    let d = nodes
        .insert(&leaf(b"d", &hashes[0], pending(6)))
        .expect("fits")
        .address()
        .slot();
    assert_eq!(d, a);
    let mut node = nodes.node_mut(d).expect("d");
    node.set_hash(HashField::Value, &hashes[10])
        .expect("not merged over the removal");
    node.set_value(pending(7))
        .expect("folded into the insert of d");

    let empty = vec![0; SIZE.get()];
    assert_eq!(applied(&empty, &run), image(&frame));
    assert_eq!(applied(&empty, &plain), image(&frame));
    assert_eq!(records(&plain) - records(&run), 7);

    let base = frame.clone();
    let (mut run, mut plain, mut merges) = (Vec::new(), Vec::new(), Merges::default());
    let mut removed = Vec::new();
    DeltaRunWriter::new(page_id(), None, &mut run);
    DeltaRunWriter::new(page_id(), None, &mut plain);
    let sink = Both {
        merged: RunSink {
            run: &mut run,
            merges: &mut merges,
            removed: &mut removed,
        },
        plain: &mut plain,
    };
    let mut nodes = NodePageMut::open(&mut frame, SIZE, Lease::take(), sink).expect("a page");
    let mut node = nodes.node_mut(c).expect("c");
    node.set_hash(HashField::KeyValue, &hashes[1]).expect("set");
    node.set_hash(HashField::KeyValue, &hashes[11])
        .expect("merged");
    node.set_value(pointer(5, 256)).expect("set");
    node.set_value(pending(8))
        .expect("folded into the record before");

    assert_eq!(applied(&base, &run), image(&frame));
    assert_eq!(applied(&base, &plain), image(&frame));
    assert_eq!(records(&plain) - records(&run), 2);
}
