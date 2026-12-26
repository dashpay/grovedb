//! The moving of live blocks: what a reader is given does not change, a
//! link that is gone is not brought back, and the throttle.

use super::*;

/// Every version a reader can ask for reads the same before and after
/// the cleaner has moved every block it can, from segments alone, with a
/// pin on an old version among them (CL2, T-PN2). The chains have the
/// same links, with the same versions and kinds, in other places.
#[test]
fn every_reader_reads_what_it_read_before_its_blocks_were_moved() {
    let db = churned(13);
    db.commit(&[insert((7, 1), b"long", long(3, 700))]);
    db.wb().pass().expect("a pass");
    let pinned = db.latest();
    db.versions.pin(pinned);
    for round in 14..=22 {
        churn(&db, round);
    }
    db.commit(&[hash((7, 1), 9)]);
    db.wb().pass().expect("a pass");
    db.check_cold();
    let shapes = |db: &Db| [1, 2, 3, 4, 5, 6, 7].map(|id| db.shape(page(id)));
    let versions = |db: &Db| -> Vec<(PageId, CommitVersion)> {
        let links = links_of(db);
        links.iter().map(|(id, link)| (*id, link.version)).collect()
    };
    let (shapes_before, versions_before) = (shapes(&db), versions(&db));
    let places_before: Vec<BlockLocation> = (links_of(&db).iter())
        .filter_map(|(_, link)| link.location())
        .collect();

    let state = CleanerState::new(eager());
    let stats = crate::stats::Stats::new();
    let cleaner = Cleaner::new(db.wb(), &state).with_stats(&stats);
    let done = settle(&cleaner);
    assert!(done.blocks_moved >= 3, "{done:?}");
    assert!(done.dropped >= 2, "{done:?}");
    assert_eq!(done.waiting, 0);
    assert_eq!(done.blocks_lost, 0);

    assert_eq!(shapes(&db), shapes_before);
    assert_eq!(versions(&db), versions_before);
    let places_after: Vec<BlockLocation> = (links_of(&db).iter())
        .filter_map(|(_, link)| link.location())
        .collect();
    assert_ne!(places_after, places_before);
    assert_eq!(db.versions.oldest_pin(), pinned);
    db.check_warm();
    db.check_cold();

    // Nothing dead is left but in the segments that are still written.
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    for segment in &space.segments {
        assert!(
            segment.has_writer || segment.dead_bytes() == 0,
            "{segment:?}"
        );
    }
    assert_eq!(stats.cleaner_bytes(), state.stats().bytes_moved);
    assert_eq!(state.stats().bytes_moved, done.bytes_moved);
    assert_eq!(cleaner.state().stats().blocks_moved, done.blocks_moved);
    // The bytes moved, by the dead share of the segments they came out of.
    let did = state.stats();
    let by_dead: u64 = did.segment_bytes_by_dead.iter().sum();
    assert_eq!(by_dead, did.bytes_moved + did.bytes_lost);
    assert!(did.segments_by_dead.iter().sum::<u64>() > 0, "{did:?}");

    // And the next session reads the same.
    db.versions.unpin();
    cleaner.finish().expect("the cleaner's files are closed");
    let db = db.reopen();
    db.check_cold();
}

/// What a link of a chain is to the cleaner's choice of a segment for
/// its copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// Behind the newest base image, and given to the pinned version.
    Pinned,
    /// Behind the newest base image, and waiting only for its trim.
    Waits,
    /// Of a chain that has half the runs it may have, or more.
    Full,
    /// Of a chain that has fewer.
    Young,
}

/// Behind the newest base image of a page, a block that a pinned version
/// is given is not copied to the segment of chains soon to end, where the
/// blocks that wait only for their trim go: it lives as long as its pin,
/// and its copy goes with those of the chains that have their life before
/// them. No segment of copies holds a block of each kind.
#[test]
fn a_block_that_a_pin_is_given_is_copied_apart_from_those_that_wait_for_their_trim() {
    let db = churned(13);
    let pinned = db.latest();
    db.versions.pin(pinned);
    for round in 14..=20 {
        churn(&db, round);
    }
    // An operation runs from here on, so no chain is trimmed, and every
    // link that the next rounds supersede waits for its trim in a
    // segment that earlier trims left partly dead.
    db.versions.hold_guard();
    for round in 21..=26 {
        churn(&db, round);
    }

    let is_delta = |link: &Link| matches!(link.kind, crate::table::LinkKind::Delta(_));
    let full_at = small_segments().max_chain_deltas.div_ceil(2);
    let mut parts: BTreeMap<(PageId, CommitVersion), Part> = BTreeMap::new();
    for id in 1..=PAGES {
        let chain = db.chain(page(id));
        let base = (chain.iter().rposition(|link| !is_delta(link))).expect("a base image");
        // What the reader on the pin is given: the newest link at or
        // below its version, and the links before it back to their base
        // image.
        let given = (chain.iter().rposition(|link| link.version <= pinned)).expect("a version");
        let image = (chain[..=given].iter().rposition(|link| !is_delta(link))).expect("its image");
        for (at, link) in chain.iter().enumerate() {
            let part = match at {
                at if at >= base && chain.len() - base > full_at => Part::Full,
                at if at >= base => Part::Young,
                at if (image..=given).contains(&at) => Part::Pinned,
                _ => Part::Waits,
            };
            assert_eq!(parts.insert((page(id), link.version), part), None);
        }
    }
    let places = |db: &Db| -> BTreeMap<(PageId, CommitVersion), BlockLocation> {
        let links = links_of(db);
        let place =
            |(id, link): &(PageId, Link)| ((*id, link.version), link.location().expect("a block"));
        links.iter().map(place).collect()
    };
    let before = places(&db);
    assert_eq!(before.len(), parts.len());

    // The cleaner's segments take every copy of a kind in one file.
    let state = CleanerState::new(CleanerConfig {
        segment_len: 1 << 20,
        ..moving_only()
    });
    let cleaner = Cleaner::new(db.wb(), &state);
    let done = cleaner.pass().expect("a pass");
    assert_eq!(done.links_trimmed, 0, "an operation is running: {done:?}");
    assert_eq!(done.blocks_lost, 0, "{done:?}");

    let mut copies: BTreeMap<FileId, BTreeMap<Part, usize>> = BTreeMap::new();
    for (link, place) in places(&db) {
        if before[&link] != place {
            *(copies.entry(place.file).or_default())
                .entry(parts[&link])
                .or_default() += 1;
        }
    }
    let kinds = |parts: &[Part]| -> Vec<&BTreeMap<Part, usize>> {
        let holds =
            |held: &&BTreeMap<Part, usize>| parts.iter().any(|part| held.contains_key(part));
        copies.values().filter(holds).collect()
    };
    let stay = kinds(&[Part::Pinned, Part::Young]);
    let end = kinds(&[Part::Waits, Part::Full]);
    assert_eq!(
        (stay.len(), end.len(), copies.len()),
        (1, 1, 2),
        "{copies:?}"
    );
    assert!(
        stay[0]
            .get(&Part::Pinned)
            .is_some_and(|blocks| *blocks >= 3),
        "{copies:?}"
    );
    assert!(
        end[0].get(&Part::Waits).is_some_and(|blocks| *blocks >= 3),
        "{copies:?}"
    );

    // Every reader reads what it read, the one on the pin among them.
    db.check_warm();
    db.check_cold();
    // With the operation and the pin gone the chains are trimmed, and
    // nothing is left behind a base image.
    db.versions.release_guard();
    db.versions.unpin();
    let rest = settle(&cleaner);
    assert!(rest.links_trimmed > 0, "{rest:?}");
    for id in 1..=PAGES {
        let chain = db.chain(page(id));
        assert!(
            !is_delta(&chain[0]) && chain[1..].iter().all(is_delta),
            "page {id}: {}",
            db.shape(page(id))
        );
    }
    db.check_cold();
}

/// A block keeps its kind and the way it is stored when it is moved, and
/// its payload byte for byte.
#[test]
fn a_copy_is_a_block_of_the_same_kind_with_the_same_payload() {
    let db = churned(4);
    db.versions.pin(db.latest());
    for round in 5..=7 {
        db.commit(&[hash((1, 1), round)]);
        db.wb().pass().expect("a pass");
    }
    let read = |db: &Db| -> BTreeMap<(PageId, u64, usize), (String, Vec<u8>)> {
        let mut blocks = BTreeMap::new();
        let mut buf = Vec::new();
        let mut nth = BTreeMap::new();
        for (id, link) in links_of(db) {
            let location = link.location().expect("a block");
            let block = (db.segments.read(location, db.size.get(), &mut buf)).expect("a block");
            let kind = format!("{:?} {:?}", block.content(), block.compression());
            let at: &mut usize = nth.entry((id, link.version.get())).or_default();
            let payload = block.payload().expect("a payload").into_owned();
            blocks.insert((id, link.version.get(), *at), (kind, payload));
            *at += 1;
        }
        blocks
    };
    let before = read(&db);
    assert!(before.values().any(|(kind, _)| kind == "Delta Raw"));
    assert!(before.values().any(|(kind, _)| kind == "Base Lz4"));
    let state = CleanerState::new(eager());
    let done = settle(&Cleaner::new(db.wb(), &state));
    assert!(done.blocks_moved > 0);
    assert_eq!(read(&db), before);
}

/// **Test T-PN4.** A block that is superseded and trimmed while it is
/// being copied is not brought back: the switch of its link is refused,
/// and the copy is dead (CL4).
#[test]
fn a_block_that_loses_its_link_while_it_is_copied_is_not_brought_back() {
    let db = std::sync::Arc::new(churned(13));
    db.versions.pin(db.latest());
    for round in 14..=16 {
        churn(&db, round);
    }
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    // While the first block is copied, the pin goes, commits write its
    // page again, and write-back gives the page a new image and trims
    // what was before it. The hook is called on this thread, while the
    // pass holds no lock of the store but the cleaner's own.
    let lost = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, raced) = (lost.clone(), db.clone());
    let meanwhile = super::super::state::AtSwitch(Box::new(move |id, from| {
        if seen.lock().expect("seen").is_some() {
            return;
        }
        raced.versions.unpin();
        for byte in 51..=53 {
            raced.commit(&[hash((id.get(), 1), byte)]);
            raced.wb().pass().expect("a pass");
        }
        assert!(
            !(raced.chain(id).iter()).any(|link| link.location() == Some(from)),
            "the block still has its link"
        );
        *seen.lock().expect("seen") = Some((id, from));
    }));
    *state.at_switch.lock().expect("the hook") = Some(meanwhile);
    let pass = cleaner.pass().expect("a pass");
    *state.at_switch.lock().expect("the hook") = None;
    let (id, from) = lost.lock().expect("seen").expect("a block was copied");
    assert!(pass.blocks_lost >= 1, "{pass:?}");
    assert_eq!(state.stats().blocks_lost, pass.blocks_lost);
    assert!(state.stats().bytes_lost > 0);
    // No link points at the old block or at a copy of it: the page is what
    // its newest commits made it, in the one block write-back gave it.
    let chain = db.chain(id);
    assert_eq!(chain.len(), 1, "{chain:?}");
    assert!(chain.iter().all(|link| link.location() != Some(from)));
    assert_eq!(chain[0].version, db.latest());
    db.check_warm();
    db.check_cold();
    check_space(&db, &cleaner.space().expect("the space"));
    // The copy that nobody points to is dead space, and goes like any.
    settle(&cleaner);
    db.check_cold();
}

/// D-252. **Two cleaners on one store, by a schedule that forces what the
/// second does to the first.** A pass lists the blocks of its victims and
/// then reads them one by one. While it copies a block of a segment of
/// which it has listed another block behind that one, every page with a
/// block in that segment is written again and trimmed, so no link points
/// into the segment, and a cleaner of a second state on the same store
/// retires the segment and drops it. The pass then comes to the block it
/// listed: the store has the segment no more.
///
/// No link points to that block, so nothing is lost and nothing is left
/// to move: the pass counts the segment as gone and goes on, with no
/// error and no segment taken for unreadable. Every version reads as it
/// did.
#[test]
fn a_listed_block_whose_segment_a_second_cleaner_dropped_is_passed_by() {
    let db = std::sync::Arc::new(churned(13));
    db.versions.pin(db.latest());
    for round in 14..=16 {
        churn(&db, round);
    }
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    // The second cleaner moves nothing: it retires what is empty, asks
    // for the table checkpoint a deletion waits for, and drops.
    let second = std::sync::Arc::new(CleanerState::new(CleanerConfig {
        target_dead_percent: 100,
        ..eager()
    }));
    let dropped = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, raced, other) = (dropped.clone(), db.clone(), second.clone());
    let meanwhile = super::super::state::AtSwitch(Box::new(move |_, from| {
        if seen.lock().expect("seen").is_some() {
            return;
        }
        let into: Vec<(PageId, BlockLocation)> = links_of(&raced)
            .into_iter()
            .filter_map(|(id, link)| Some((id, link.location()?)))
            .filter(|(_, location)| location.file == from.file)
            .collect();
        // The pass reads the blocks of a segment in the order of their
        // offsets: one behind this one is listed and not read yet.
        let behind = into.iter().filter(|(_, at)| at.offset > from.offset);
        let Some(&(_, listed)) = behind.max_by_key(|(_, at)| at.offset) else {
            return;
        };
        raced.versions.unpin();
        let pages: std::collections::BTreeSet<u32> = into.iter().map(|(id, _)| id.get()).collect();
        for byte in 51..=53 {
            let changes: Vec<Op> = pages.iter().map(|&id| hash((id, 1), byte)).collect();
            raced.commit(&changes);
            raced.wb().pass().expect("a pass");
        }
        let left = links_of(&raced)
            .into_iter()
            .filter(|(_, link)| link.location().is_some_and(|at| at.file == from.file))
            .count();
        assert_eq!(left, 0, "links into segment {}", from.file);
        let did = settle(&Cleaner::new(raced.wb(), &other));
        assert_eq!((did.blocks_moved, did.blocks_lost), (0, 0), "{did:?}");
        assert!(
            !segment_ids(&raced).contains(&from.file),
            "the second cleaner left segment {}: {did:?}",
            from.file
        );
        *seen.lock().expect("seen") = Some(listed);
    }));
    *state.at_switch.lock().expect("the hook") = Some(meanwhile);
    let pass = cleaner.pass();
    *state.at_switch.lock().expect("the hook") = None;
    let listed = (dropped.lock().expect("seen")).expect("a segment with two listed blocks");
    assert!(second.stats().segments_dropped >= 1);

    let pass = pass.unwrap_or_else(|error| panic!("the pass met {listed:?}: {error}"));
    assert_eq!(pass.gone, 1, "{pass:?}");
    let stats = state.stats();
    assert_eq!(
        (stats.segments_gone, stats.segments_unreadable, stats.errors),
        (1, 0, 0),
        "{stats:?}"
    );
    db.check_warm();
    // What the two left is cleaned by either: the store comes to rest.
    rest(&db, &cleaner);
    db.check_cold();
    assert_eq!(state.stats().segments_gone, 1);
}

/// A block whose link stands and whose segment the store does not have
/// is another matter: something that a reader needs is gone. The segment
/// is taken out of the store by hand here, while the pass copies a block
/// of it and has listed another one behind that. The pass ends with the
/// error of that block, whose link is as it was, and the segment is
/// counted as unreadable and not as gone.
#[test]
fn a_listed_block_that_is_linked_in_a_segment_that_is_gone_is_damage() {
    let db = std::sync::Arc::new(churned(13));
    db.versions.pin(db.latest());
    for round in 14..=16 {
        churn(&db, round);
    }
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let taken = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, raced) = (taken.clone(), db.clone());
    let meanwhile = super::super::state::AtSwitch(Box::new(move |_, from| {
        if seen.lock().expect("seen").is_some() {
            return;
        }
        let behind = links_of(&raced)
            .into_iter()
            .filter_map(|(id, link)| Some((id, link.location()?)))
            .filter(|(_, at)| at.file == from.file && at.offset > from.offset)
            .min_by_key(|(_, at)| at.offset);
        let Some(listed) = behind else {
            return;
        };
        (raced.segments.drop_segment(from.file)).expect("the segment is taken out of the store");
        *seen.lock().expect("seen") = Some(listed);
    }));
    *state.at_switch.lock().expect("the hook") = Some(meanwhile);
    let met = cleaner.pass();
    *state.at_switch.lock().expect("the hook") = None;
    let (page, at) = (taken.lock().expect("seen")).expect("a segment with two listed blocks");

    let met = met.expect_err("a link into a segment that is gone");
    let CleanerError::Block {
        page: of,
        location,
        source,
    } = &met
    else {
        panic!("{met}");
    };
    assert_eq!((*of, *location), (page, at), "{met}");
    assert!(
        matches!(source, crate::segment::SegmentStoreError::UnknownSegment { file } if *file == at.file),
        "{met}"
    );
    assert!(
        (db.chain(page).iter()).any(|link| link.location() == Some(at)),
        "the block of page {page} has no link: {met}"
    );
    let stats = state.stats();
    assert_eq!(
        (stats.segments_gone, stats.segments_unreadable, stats.errors),
        (0, 1, 1),
        "{stats:?}"
    );
}

/// A copy whose link was gone when it was to be switched was written all
/// the same, and counts against the throttle: a pass does not go on
/// copying because its copies come to nothing.
#[test]
fn a_copy_whose_link_is_gone_counts_against_the_throttle() {
    let db = std::sync::Arc::new(churned(13));
    db.versions.pin(db.latest());
    for round in 14..=16 {
        churn(&db, round);
    }
    // Fewer bytes than the smallest block: one copy to a pass.
    let state = CleanerState::new(CleanerConfig {
        max_pass_bytes: 40,
        ..moving_only()
    });
    let cleaner = Cleaner::new(db.wb(), &state);
    let raced = db.clone();
    let mut copied = 0;
    let meanwhile = super::super::state::AtSwitch(Box::new(move |id, _| {
        copied += 1;
        assert_eq!(copied, 1, "a second block was copied in the pass");
        raced.versions.unpin();
        for byte in 51..=53 {
            raced.commit(&[hash((id.get(), 1), byte)]);
            raced.wb().pass().expect("a pass");
        }
    }));
    *state.at_switch.lock().expect("the hook") = Some(meanwhile);
    let pass = cleaner.pass().expect("a pass");
    *state.at_switch.lock().expect("the hook") = None;
    assert_eq!((pass.blocks_lost, pass.blocks_moved), (1, 0), "{pass:?}");
    assert!(pass.bytes_lost > 40 && pass.more, "{pass:?}");
    assert_eq!(state.stats().bytes_lost, pass.bytes_lost);
    // The passes after it finish the work.
    let done = settle(&cleaner);
    assert!(done.blocks_moved > 0, "{done:?}");
    db.check_cold();
}

/// The throttle: a pass moves no more bytes than it may, says that more
/// is to do, and the passes after it finish.
#[test]
fn a_pass_moves_no_more_than_the_throttle_allows() {
    let db = churned(13);
    db.versions.pin(db.latest());
    for round in 14..=18 {
        churn(&db, round);
    }
    // Fewer bytes than the smallest block: one block to a pass.
    let config = CleanerConfig {
        max_pass_bytes: 40,
        ..moving_only()
    };
    let state = CleanerState::new(config);
    let cleaner = Cleaner::new(db.wb(), &state);
    let to_move = settle_count(&db);
    let mut passes = 0;
    loop {
        let pass = cleaner.pass().expect("a pass");
        passes += 1;
        // The bound is looked at before a block is moved, so a pass that
        // may move anything moves one block.
        assert!(pass.blocks_moved <= 1, "{pass:?}");
        if !pass.more {
            break;
        }
        assert!(pass.progressed());
        assert!(passes < 200, "the passes do not end");
    }
    assert!(to_move >= 4, "{to_move} blocks to move");
    assert_eq!(state.stats().blocks_moved, to_move);
    assert!(passes >= to_move, "{passes} passes for {to_move} blocks");
    db.check_cold();
    assert_eq!(state.stats().passes, passes);
}

/// The target: with dead space below it nothing is moved, and above it
/// the segments with the largest share of dead bytes go first, as many as
/// it takes.
#[test]
fn blocks_are_moved_while_the_dead_space_is_above_the_target() {
    let db = churned(13);
    let measure = CleanerState::new(moving_only());
    let space = Cleaner::new(db.wb(), &measure).space().expect("the space");
    let dead = space.dead_percent();
    assert!(dead > 40.0 && dead < 95.0, "{dead}");

    let lenient = CleanerState::new(CleanerConfig {
        target_dead_percent: 96,
        ..moving_only()
    });
    let pass = Cleaner::new(db.wb(), &lenient).pass().expect("a pass");
    assert_eq!((pass.blocks_moved, pass.blocks_lost), (0, 0), "{pass:?}");

    let half = CleanerState::new(CleanerConfig {
        target_dead_percent: 40,
        ..moving_only()
    });
    let cleaner = Cleaner::new(db.wb(), &half);
    settle(&cleaner);
    let after = cleaner.space().expect("the space");
    check_space(&db, &after);
    assert!(after.dead_percent() <= 40.0, "{}", describe(&db, &after));
    assert!(
        after.dead_bytes() > 0,
        "more was moved than the target asks"
    );
    db.check_cold();
}

/// How many blocks an eager cleaner with no throttle moves in a store
/// that is made as `db` was: the same store, made again.
fn settle_count(db: &Db) -> u64 {
    let again = churned(13);
    again.versions.pin(again.latest());
    for round in 14..=18 {
        churn(&again, round);
    }
    assert_eq!(links_of(&again).len(), links_of(db).len());
    let state = CleanerState::new(moving_only());
    settle(&Cleaner::new(again.wb(), &state)).blocks_moved
}

/// What the links of a chain are, without their places.
fn kinds(chain: &[Link]) -> Vec<(CommitVersion, char)> {
    let kind = |link: &Link| match link.kind {
        crate::table::LinkKind::Base(_) => 'B',
        crate::table::LinkKind::Delta(_) => 'd',
        crate::table::LinkKind::Free => 'F',
    };
    chain
        .iter()
        .map(|link| (link.version, kind(link)))
        .collect()
}

/// A page that a commit frees while one of its blocks is copied stays
/// freed. A move adds no link: it points the link the block had at the
/// copy, which is what the readers below the freeing version read by, and
/// the free link stays the newest of the chain (the owner's decision
/// D-116).
#[test]
fn a_page_that_is_freed_while_its_block_is_copied_stays_freed() {
    let db = std::sync::Arc::new(churned(13));
    let pinned = db.latest();
    db.versions.pin(pinned);
    for round in 14..=16 {
        churn(&db, round);
    }
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let freed = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, raced) = (freed.clone(), db.clone());
    let meanwhile = super::super::state::AtSwitch(Box::new(move |id, from| {
        if seen.lock().expect("seen").is_some() {
            return;
        }
        let before = raced.chain(id);
        raced.commit(&[Op::Free { page: id }]);
        raced.wb().pass().expect("a pass");
        *seen.lock().expect("seen") = Some((id, from, before));
    }));
    *state.at_switch.lock().expect("the hook") = Some(meanwhile);
    let pass = cleaner.pass().expect("a pass");
    *state.at_switch.lock().expect("the hook") = None;

    let (id, from, before) = (freed.lock().expect("seen").take()).expect("a block was copied");
    let after = db.chain(id);
    // The chain has what the reader below the freeing version is given
    // and the free link, which is its newest.
    let mut expected = kinds(&before);
    expected.retain(|(born, _)| *born <= pinned);
    expected.push((db.latest(), 'F'));
    assert_eq!(kinds(&after), expected);
    assert_eq!(db.table.newest(id), Some(Link::free(db.latest())));
    // The block was moved, for the reader that is below the freeing
    // version: its link points at the copy.
    assert_eq!(pass.blocks_lost, 0, "{pass:?}");
    assert!(after.iter().all(|link| link.location() != Some(from)));
    let cold = crate::flush::tests::new_pool(db.size);
    let loader = crate::load::PageLoader::new(&cold, &db.table, &db.segments, db.size);
    let loader = loader.expect("a loader");
    assert!(loader.get(id, pinned, &mut Default::default()).is_ok());
    let gone = loader.get(id, db.latest(), &mut Default::default());
    assert!(matches!(gone, Err(crate::load::LoadError::NoPage { .. })));
    db.check_warm();
    db.check_cold();

    // With no reader below the freeing version, the chain goes whole.
    db.versions.unpin();
    settle(&cleaner);
    assert_eq!(db.shape(id), "");
    db.check_cold();
}

/// The same for a page that was made under the id of a freed page and
/// that no block holds yet: the commit that frees it again finds the free
/// link of the page before it and pushes no second one. A block of the
/// page before it, which a reader below that free link still reads, is
/// moved meanwhile, and the id is left with no link that says it is in
/// use (D-116).
#[test]
fn a_move_gives_no_link_to_an_id_that_is_freed_again_before_it_was_written_back() {
    let db = std::sync::Arc::new(Db::with(small_segments()));
    // The image of page 1 lies beside one of page 3 that dies.
    db.commit(&[
        insert((1, 1), b"a", inline(&noise(1, 120))),
        insert((3, 1), b"c", inline(&noise(3, 120))),
    ]);
    db.wb().pass().expect("a pass");
    for round in 1..=3 {
        db.commit(&[hash((3, 1), round)]);
        db.wb().pass().expect("a pass");
    }
    let pinned = db.latest();
    db.versions.pin(pinned);
    db.commit(&[Op::Free { page: page(1) }]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BF");
    // The id names another page, which only the pool and the log hold.
    db.commit(&[insert((1, 1), b"again", inline(&noise(8, 90)))]);
    let made = db.latest();

    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let hit = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, raced) = (hit.clone(), db.clone());
    let meanwhile = super::super::state::AtSwitch(Box::new(move |id, from| {
        if id == page(1) && seen.lock().expect("seen").is_none() {
            raced.commit(&[Op::Free { page: id }]);
            *seen.lock().expect("seen") = Some(from);
        }
    }));
    *state.at_switch.lock().expect("the hook") = Some(meanwhile);
    let pass = cleaner.pass().expect("a pass");
    *state.at_switch.lock().expect("the hook") = None;
    let from = hit
        .lock()
        .expect("seen")
        .expect("the block of page 1 was copied");
    assert!(pass.blocks_moved >= 1, "{pass:?}");

    // The chain is what it was, in another place: an image and the free
    // link of the first page. Nothing says that the id is in use.
    let chain = db.chain(page(1));
    assert_eq!(kinds(&chain), [(version(1), 'B'), (version(5), 'F')]);
    assert_ne!(chain[0].location(), Some(from));
    // Write-back owes nothing of the page that was made and freed, and a
    // pass leaves the chain as it is.
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BF");
    assert_eq!(
        db.model
            .lock()
            .expect("the model")
            .at(page(1), made)
            .map(|at| at.0),
        Some(6)
    );
    db.check_warm();
    db.versions.unpin();
    settle(&cleaner);
    assert_eq!(db.shape(page(1)), "");
    db.check_warm();
}
