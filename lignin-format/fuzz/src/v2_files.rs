//! What the targets of the new store's flat tree and of its files share.
//!
//! The target of the flat tree takes an input as the targets of the other
//! pages do (`v2`). A target of a file reads its input as the control byte
//! and the file. Bit 0 of the control byte keeps the checksums as the input
//! has them; when it is clear the file header and every frame behind it get
//! their checksums first.

use lignin_format::v2::{
    check_row,
    flat::{common_prefix_len, name_head, shortest_separator, split_name},
    journal::{self, PinMadeParts, PinParts, Record, WriteBackParts},
    log::{self, Entry, Group, GroupWriter, LogHosting, LogRecord, LogStart, LogValue},
    manifest::Manifest,
    read_bound, Dropped, EntryValue, FileHeader, FileKind, FlatBranch, FlatBranchBuilder, FlatLeaf,
    FlatLeafBuilder, FreeMapBuilder, FreeMapPage, Generations, NamespaceEntry, PageNumber, Place,
    Row, FREE_MAP_PLACES,
};

use crate::{
    default_frame_len, sealed_file,
    v2::{ok, refuse_other_lengths, show, Page},
    Input,
};

/// Reads all of a leaf that opened. One that passes its check is made
/// again as the same image, and gives each of its values to its key.
pub fn touch_leaf(leaf: &FlatLeaf<'_>, input: &Page<'_>) {
    let again = FlatLeaf::from_opened(&input.image).expect("an image that opened");
    assert_eq!(
        (again.number(), again.count(), again.prefix()),
        (leaf.number(), leaf.count(), leaf.prefix())
    );
    for position in 0..=leaf.count() {
        ok(leaf.entry(position));
    }
    assert!(leaf.entries().filter(Result::is_ok).count() <= leaf.count());
    // The bytes behind the image are a key: found or not, and the same
    // by both ways.
    let found = ok(leaf.search(input.rest));
    if let (Some(found), Some(value)) = (found, ok(leaf.get(input.rest))) {
        assert_eq!(found.is_ok(), value.is_some());
    }
    if ok(leaf.check()).is_none() {
        return;
    }
    let prefix = leaf.prefix();
    let mut builder = FlatLeafBuilder::new(leaf.number(), prefix).expect("the prefix of a leaf");
    let mut key = prefix.to_vec();
    for (position, entry) in leaf.entries().enumerate() {
        let entry = entry.expect("the check passed");
        (builder.push_suffix(entry.suffix, &entry.value)).expect("an entry of a leaf");
        key.truncate(prefix.len());
        key.extend_from_slice(entry.suffix);
        assert_eq!(leaf.search(&key), Ok(Ok(position)));
        assert_eq!(leaf.get(&key), Ok(Some(entry.value)));
        // What the key says the row is decides what its value may be.
        if let EntryValue::Whole(value) = entry.value {
            let _ = check_row(&key, value);
        }
    }
    assert_eq!(builder.finish(input.place), Ok(input.image));
}

/// Reads all of a branch that opened. One that passes its check is made
/// again as the same image.
pub fn touch_branch(branch: &FlatBranch<'_>, input: &Page<'_>) {
    let again = FlatBranch::from_opened(&input.image).expect("an image that opened");
    assert_eq!(
        (again.number(), again.level(), again.count(), again.prefix()),
        (
            branch.number(),
            branch.level(),
            branch.count(),
            branch.prefix()
        )
    );
    for position in 0..=branch.count() + 1 {
        ok(branch.separator(position));
        ok(branch.child(position));
    }
    // The bytes behind the image are a key: the child it lies under.
    if let Some(index) = ok(branch.child_index(input.rest)) {
        assert!(index <= branch.count());
        let child = ok(branch.child(index));
        if let (Some(child), Some(for_key)) = (child, ok(branch.child_for(input.rest))) {
            assert_eq!(child, Some(for_key));
        }
    }
    if ok(branch.check()).is_none() {
        return;
    }
    let first = branch.child(0).expect("the check passed");
    let mut builder = FlatBranchBuilder::new(
        branch.number(),
        branch.level(),
        branch.prefix(),
        first.expect("a first child"),
    )
    .expect("the head of a branch");
    for position in 0..branch.count() {
        let separator = branch.separator(position).expect("the check passed");
        let (suffix, child) = separator.expect("a separator");
        (builder.push_suffix(suffix, child)).expect("a separator of a branch");
    }
    assert_eq!(builder.finish(input.place), Ok(input.image));
}

/// Reads all of a page of the free map that opened. One that passes its
/// check is made again as the same image.
pub fn touch_free_map(page: &FreeMapPage<'_>, input: &Page<'_>) {
    let again = FreeMapPage::from_opened(&input.image).expect("an image that opened");
    assert_eq!((again.file(), again.first()), (page.file(), page.first()));
    let free = page.free();
    assert!(free <= FREE_MAP_PLACES);
    assert_eq!(page.is_free(page.first() - 1), None);
    if ok(page.check()).is_none() {
        return;
    }
    let number = (page.first() - 1) / FREE_MAP_PLACES as u32;
    let mut builder = FreeMapBuilder::new(page.file(), number).expect("a page of a free map");
    let mut places = 0;
    for place in page.places() {
        assert_eq!(place.file(), page.file());
        assert_eq!(page.is_free(place.index()), Some(true));
        builder.free(place).expect("a place of the page");
        places += 1;
    }
    assert_eq!(places, free);
    assert_eq!(builder.finish(input.place), input.image);
}

/// The rows of the flat tree, on bytes: whatever reads is written again
/// as the bytes it was read from.
pub fn touch_rows(bytes: &[u8]) {
    if let Ok(row) = Row::of(bytes) {
        assert_eq!(row.key().as_deref(), Ok(bytes));
        let _ = row.has_own_entry();
    }
    if let Ok(entry) = NamespaceEntry::read(bytes) {
        let mut out = Vec::new();
        entry.write(&mut out).expect("an entry that was read");
        assert_eq!(out, bytes);
    }
    if let Ok(dropped) = Dropped::read(bytes) {
        let mut out = Vec::new();
        dropped
            .write(&mut out)
            .expect("a drop record that was read");
        assert_eq!(out, bytes);
    }
    if let Ok(generations) = Generations::read(bytes) {
        let all: Vec<_> = generations.iter().collect();
        assert_eq!(all.len(), generations.len());
        assert_eq!(all.is_empty(), generations.is_empty());
        let mut out = Vec::new();
        Generations::write(&all, &mut out);
        assert_eq!(out, bytes);
    }
    if let Ok(bound) = read_bound(bytes) {
        assert_eq!(bound, bytes);
    }
    // A key and a value: the first byte says where the key ends.
    if let Some((&len, rest)) = bytes.split_first() {
        let (key, value) = rest.split_at(usize::from(len).min(rest.len()));
        if let Ok(row) = check_row(key, value) {
            assert_eq!(Row::of(key), Ok(row));
        }
    }
    if let Some((column, prefix, generation, own)) = split_name(bytes) {
        let mut key = name_head(column, prefix, generation).to_vec();
        key.extend_from_slice(own);
        assert_eq!(key, bytes);
    }
    let (left, right) = bytes.split_at(bytes.len() / 2);
    let shared = common_prefix_len(left, right);
    assert_eq!(left[..shared], right[..shared]);
    if left < right {
        let separator = shortest_separator(left, right);
        assert!(left < separator && separator <= right);
    }
}

/// The target `v2_flat`.
pub fn flat(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    refuse_other_lengths(input.bytes);
    let page = Page::split(&input);
    touch_rows(page.rest);
    let Some(number) = PageNumber::new(page.asked(4)) else {
        return;
    };
    if let Some(leaf) = page.opened(FlatLeaf::open(&page.image, number, page.place)) {
        touch_leaf(&leaf, &page);
    }
    if let Some(branch) = page.opened(FlatBranch::open(&page.image, number, page.place)) {
        touch_branch(&branch, &page);
    }
}

/// The header of a file: what reads is written again as it was read, and
/// is of one kind.
fn touch_header(file: &[u8]) {
    let Some(header) = ok(FileHeader::decode(file)) else {
        return;
    };
    assert_eq!(header.encode()[..], file[..FileHeader::ENCODED_LEN]);
    assert_eq!(
        FileHeader::new(header.kind(), header.sequence()),
        Ok(header)
    );
    for kind in FileKind::ALL {
        let as_kind = FileHeader::decode_as(file, kind);
        assert_eq!(ok(as_kind).is_some(), kind == header.kind());
    }
    assert_eq!(
        header.page_file().is_some(),
        header.kind() == FileKind::Pages
    );
    let has_id = matches!(header.kind(), FileKind::Log | FileKind::Journal);
    assert_eq!(header.file_id().is_some(), has_id);
}

/// Reads every list of a record of the journal.
fn touch_record(record: &Record<'_>) {
    match record {
        Record::WriteBack(record) => {
            assert_eq!(record.pages.iter().count(), record.pages.len());
            assert_eq!(record.freed.iter().count(), record.freed.len());
            assert_eq!(record.adopted.iter().count(), record.adopted.len());
            assert_eq!(record.moved.iter().count(), record.moved.len());
            for moved in record.moved.iter() {
                let found = record.moved.find(moved.identity.get());
                assert_eq!(found, Some(moved));
            }
        }
        Record::PinMade(made) => {
            assert_ne!(made.pin.id, 0);
            assert!(made.pin.places().count() <= made.pin.directory.len());
            assert_eq!(made.taken_back.iter().count(), made.taken_back.len());
        }
        Record::PinReleased(released) => {
            assert_ne!(released.id, 0);
            assert_eq!(released.freed.iter().count(), released.freed.len());
        }
    }
}

/// Writes a record that was read, with the crate's writers.
fn write_record(record: &Record<'_>, out: &mut Vec<u8>) {
    let written = match record {
        Record::WriteBack(record) => {
            let pages: Vec<_> = record.pages.iter().collect();
            let freed: Vec<_> = record.freed.iter().collect();
            let adopted: Vec<_> = record.adopted.iter().collect();
            let moved: Vec<_> = record.moved.iter().collect();
            let parts = WriteBackParts {
                epoch: record.epoch,
                covers: record.covers,
                counter: record.counter,
                flat_root: record.flat_root,
                pages: &pages,
                freed: &freed,
                adopted: &adopted,
                moved: &moved,
            };
            parts.write(out)
        }
        Record::PinMade(made) => {
            let directory: Vec<Place> = made.pin.places().collect();
            let taken_back: Vec<Place> = made.taken_back.iter().collect();
            let parts = PinMadeParts {
                pin: PinParts {
                    id: made.pin.id,
                    epoch: made.pin.epoch,
                    directory: &directory,
                },
                taken_back: &taken_back,
            };
            parts.write(out)
        }
        Record::PinReleased(released) => {
            let freed: Vec<Place> = released.freed.iter().collect();
            journal::write_pin_released(released.id, &freed, out)
        }
    };
    written.expect("a record that was read");
}

/// The target `v2_journal`.
pub fn journal(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    let file = sealed_file(&input, default_frame_len);
    touch_header(&file);
    // The body of a record with no frame around it, of the kind that the
    // bits 1 and 2 of the control byte name.
    if let Some(record) = ok(Record::decode(input.control >> 1 & 3, input.bytes)) {
        touch_record(&record);
    }
    let Some((header, mut scan)) = ok(journal::scan(&file)) else {
        return;
    };
    assert_eq!(header.kind(), FileKind::Journal);
    loop {
        let begins = scan.valid_len();
        let Some((at, framed)) = scan.next() else {
            break;
        };
        assert_eq!(at, begins);
        assert!(scan.valid_len() > begins && framed.parts() >= 1);
        let record = framed.record().expect("a record that the scan gave");
        touch_record(&record);
        // Written again, the record reads as the one it was.
        let mut again = Vec::new();
        journal::write_file_start(&header, &mut again).expect("the header of a journal");
        write_record(&record, &mut again);
        let (_, mut rescan) = journal::scan(&again).expect("the header of a journal");
        let (_, reframed) = rescan.next().expect("the record that was written");
        assert_eq!(reframed.record(), Ok(record));
        assert_eq!(rescan.valid_len(), again.len() as u64);
    }
    assert!(scan.next().is_none());
    match scan.failure() {
        Some(error) => show(&error),
        None => assert_eq!(scan.valid_len(), file.len() as u64),
    }
    assert!(scan.valid_len() <= file.len() as u64);
}

/// The target `v2_manifest`.
pub fn manifest(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    let file = sealed_file(&input, default_frame_len);
    touch_header(&file);
    if let Some(manifest) = ok(Manifest::decode(&file)) {
        assert_eq!(manifest.encode(), Ok(file));
    }
}

/// What a group says, each value joined from the entries that hold its
/// bytes: the entry with no byte of its value, and the value.
fn said<'a>(group: &Group<'a>) -> Vec<(Entry<'a>, Vec<u8>)> {
    let mut said: Vec<(Entry<'a>, Vec<u8>)> = Vec::new();
    for entry in group.entries() {
        let stated = |len| LogValue::Stated { len, here: &[] };
        said.push(match entry {
            Entry::ValueBytes(bytes) => {
                let (_, value) = said.last_mut().expect("the entry of the value");
                value.extend_from_slice(bytes);
                continue;
            }
            Entry::Record(LogRecord {
                value: LogValue::Stated { len, here },
                ..
            }) => {
                let Entry::Record(record) = entry else {
                    unreachable!("matched as a record");
                };
                let value = stated(len);
                (Entry::Record(LogRecord { value, ..record }), here.to_vec())
            }
            Entry::FlatPut {
                key,
                value: LogValue::Stated { len, here },
            } => {
                let value = stated(len);
                (Entry::FlatPut { key, value }, here.to_vec())
            }
            other => (other, Vec::new()),
        });
    }
    said
}

/// Writes the group that says `said` with the crate's writer.
fn write_group(group: &Group<'_>, said: &[(Entry<'_>, Vec<u8>)], out: &mut Vec<u8>) {
    let mut writer = GroupWriter::new(group.version(), group.counter(), out);
    for (entry, value) in said {
        let written = match *entry {
            Entry::Counter(counter) => {
                assert_eq!(counter, group.counter());
                continue;
            }
            Entry::Merk(merk) => writer.merk(merk),
            Entry::Record(record) => match record.value {
                LogValue::Stated { .. } => {
                    let value = LogValue::whole(value);
                    writer.record(&LogRecord { value, ..record })
                }
                LogValue::Kept { .. } => writer.record(&record),
            },
            Entry::Change(change) => {
                let _ = change.hash_only();
                writer.change(&change)
            }
            Entry::Removed {
                identity,
                hint,
                key,
            } => writer.removed(identity, hint, key),
            Entry::FlatPut { key, .. } => {
                assert!(matches!(Row::of(key), Ok(row) if !row.has_own_entry()));
                writer.flat_put(key, value)
            }
            Entry::FlatRemove(key) => {
                assert!(Row::of(key).is_ok());
                writer.flat_remove(key)
            }
            Entry::Adopted(adopted) => writer.adopted(adopted),
            Entry::Namespace(entry) => writer.namespace(&entry),
            Entry::Dropped(record) => writer.dropped(&record),
            Entry::ValueBytes(_) => unreachable!("joined to the entry of its value"),
        };
        written.expect("an entry that was read");
    }
    writer.finish().expect("a group that was read");
}

/// The target `v2_log`.
pub fn log(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    let file = sealed_file(&input, default_frame_len);
    touch_header(&file);
    let Some((header, start, mut scan)) = ok(log::scan(&file)) else {
        return;
    };
    assert_eq!(header.kind(), FileKind::Log);
    assert_eq!(scan.version(), start.after);
    loop {
        let (begins, after) = (scan.valid_len(), scan.version());
        let Some((at, group)) = scan.next() else {
            break;
        };
        assert_eq!(at, begins);
        assert_eq!(scan.valid_len(), begins + group.encoded_len() as u64);
        assert_eq!(scan.version(), group.version());
        assert_eq!(group.version().get(), after.get() + 1);
        let said = said(&group);
        for (entry, _) in &said {
            if let Entry::Record(record) = entry
                && let LogHosting::Merks(merks) = record.hosting
            {
                assert_eq!(merks.iter().count(), merks.len());
                assert!(!merks.is_empty());
            }
        }
        // Written again from what it says, the group says the same.
        let mut again = Vec::new();
        let start = LogStart {
            base: start.base,
            after,
        };
        log::write_file_start(&header, &start, &mut again).expect("the start of a log");
        write_group(&group, &said, &mut again);
        let (_, _, mut rescan) = log::scan(&again).expect("the start of a log");
        let (_, regroup) = rescan.next().expect("the group that was written");
        assert_eq!(self::said(&regroup), said);
        assert_eq!(rescan.valid_len(), again.len() as u64);
    }
    assert!(scan.next().is_none());
    match scan.failure() {
        Some(error) => show(&error),
        None => assert_eq!(scan.valid_len(), file.len() as u64),
    }
    assert!(scan.valid_len() <= file.len() as u64);
}

#[cfg(test)]
mod tests {
    use super::{journal, log, manifest};
    use crate::v2::v2_pages;

    /// A generator of its own: the run is the same every time.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    /// Without a fuzzer: every target of a file takes each file as a seed,
    /// under every control byte, and some thousand inputs made of it by
    /// changing bytes and cutting it, and panics on none.
    #[test]
    fn every_target_takes_the_files_and_what_is_made_of_them() {
        let targets: [fn(&[u8]); 3] = [journal, manifest, log];
        let mut rng = Rng(0xF023);
        for (_, file) in v2_pages::files() {
            for control in 0..=u8::MAX {
                let mut input = vec![control];
                input.extend_from_slice(&file);
                targets.iter().for_each(|target| target(&input));
            }
            for _ in 0..6000 {
                let mut input = vec![(rng.next() as u8) & 0b1111_1110];
                input.extend_from_slice(&file);
                for _ in 0..1 + rng.below(3) {
                    let at = 1 + rng.below(file.len());
                    match rng.below(3) {
                        0 => input[at] = rng.next() as u8,
                        1 => input[at] = 0,
                        _ => input[at] ^= 1 << rng.below(8),
                    }
                }
                if rng.below(20) == 0 {
                    input.truncate(1 + rng.below(input.len()));
                }
                if rng.below(20) == 0 {
                    // A second copy of what lies behind the header.
                    let tail = file[20..].to_vec();
                    input.extend_from_slice(&tail);
                }
                targets.iter().for_each(|target| target(&input));
            }
        }
    }

    /// Without a fuzzer: each target of the new store takes every input
    /// that fuzzing found for it and that is kept in `found/`, beside the
    /// seeds made of the golden files, and panics on none.
    ///
    /// Of a target of pages at least one input is an image of a kind that
    /// the target reads: inputs that all end at the page's first byte
    /// would run nothing of the target's readers.
    #[test]
    fn every_target_takes_what_fuzzing_found() {
        use crate::v2::{long, spine, table, value};
        use lignin_format::v2::PageKind;
        const NO_PAGES: &[PageKind] = &[];
        let targets: [(&str, fn(&[u8]), &[PageKind]); 8] = [
            ("v2_spine", spine, &[PageKind::Spine]),
            (
                "v2_value",
                value,
                &[PageKind::ValueOwn, PageKind::ValueShared],
            ),
            ("v2_long", long, &[PageKind::Long, PageKind::LongIndex]),
            (
                "v2_table",
                table,
                &[PageKind::Table, PageKind::TableDirectory, PageKind::FreeMap],
            ),
            (
                "v2_flat",
                super::flat,
                &[PageKind::FlatLeaf, PageKind::FlatBranch],
            ),
            ("v2_journal", journal, NO_PAGES),
            ("v2_manifest", manifest, NO_PAGES),
            ("v2_log", log, NO_PAGES),
        ];
        let found = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("found");
        for (name, target, kinds) in targets {
            let kept = std::fs::read_dir(found.join(name)).expect("the inputs of a target");
            let (mut inputs, mut of_a_kind) = (0, 0);
            for input in kept {
                let path = input.expect("an input").path();
                let bytes = std::fs::read(&path).expect("an input");
                target(&bytes);
                inputs += 1;
                // The image begins behind the control byte, with its kind.
                let kind = (bytes.get(1)).and_then(|&code| PageKind::from_code(code).ok());
                of_a_kind += usize::from(kind.is_some_and(|kind| kinds.contains(&kind)));
            }
            assert!(inputs > 0, "{name} has no input");
            assert!(
                kinds.is_empty() || of_a_kind > 0,
                "no input of {name} gets past the page's kind"
            );
        }
    }
}
