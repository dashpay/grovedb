use std::sync::Arc;

use super::*;

fn power_loss<T: Debug>(result: io::Result<T>) {
    let error = result.unwrap_err();
    assert!(SimError::is_power_loss(&error), "{error}");
    assert_eq!(error.kind(), ErrorKind::Other);
}

#[test]
fn the_power_goes_off_after_the_chosen_operation() {
    let fs = sim(1);
    let file = create(&fs, "/file", b"12");
    assert_eq!(fs.stats().ops, 2);
    fs.crash_at(CrashPoint::AfterOp(4));
    assert!(!fs.is_powered_off());

    file.write_at(b"3", 2).unwrap();
    assert!(!fs.is_powered_off());
    file.write_at(b"4", 3).unwrap();
    assert!(fs.is_powered_off());

    power_loss(file.write_at(b"5", 4));
    power_loss(file.read_at(&mut [0; 4], 0));
    power_loss(file.len());
    power_loss(file.set_len(0));
    power_loss(file.sync_data());
    power_loss(file.sync_all());
    power_loss(file.append(b"x"));
    power_loss(fs.open(p("/file"), OpenMode::Read));
    power_loss(fs.rename(p("/file"), p("/other")));
    power_loss(fs.hard_link(p("/file"), p("/other")));
    power_loss(fs.remove_file(p("/file")));
    power_loss(fs.create_dir(p("/dir")));
    power_loss(fs.remove_dir(p("/dir")));
    power_loss(fs.read_dir(p("/")));
    power_loss(fs.sync_dir(p("/")));
    power_loss(fs.lock(p("/LOCK")));

    let stats = fs.stats();
    assert_eq!((stats.ops, stats.changes, stats.faults), (4, 4, 0));
    assert_eq!(fs.trace(), [Event::PowerOff { after_op: 4 }]);
    drop(file);
    check(&fs);

    let image = fs.crash_image();
    assert_eq!(image.ops(), 4);
    assert_eq!(read(&recover(&image, &image.keep_all()), "/file"), b"1234");
}

#[test]
fn the_power_goes_off_after_the_chosen_sync() {
    let fs = sim(2);
    let file = create(&fs, "/file", b"content");
    fs.crash_at(CrashPoint::AfterSync(3));
    file.sync_data().unwrap();
    file.write_at(b"CONTENT", 0).unwrap();
    assert_eq!(kind(fs.sync_dir(p("/missing"))), ErrorKind::NotFound);
    assert_eq!(fs.stats().syncs, 2);
    file.write_at(b"more", 7).unwrap();
    file.sync_all().unwrap();
    power_loss(fs.sync_dir(p("/")));

    assert_eq!(fs.stats().syncs, 3);
    let image = fs.crash_image();
    assert!(image.changes().is_empty());
    assert_eq!(image.names().len(), 1);
    assert_eq!(
        tree(&recover(&image, &image.keep_all())),
        tree_of(&[("file", Some("CONTENTmore"))])
    );
}

#[test]
fn the_power_goes_off_after_the_chosen_change() {
    let fs = sim(3);
    let file = create(&fs, "/file", b"content");
    assert_eq!(fs.stats().changes, 2);
    fs.crash_at(CrashPoint::AfterChange(5));

    file.len().unwrap();
    file.write_at(&[], 0).unwrap();
    file.set_len(7).unwrap();
    fs.rename(p("/file"), p("/file")).unwrap();
    assert_eq!(kind(fs.remove_file(p("/missing"))), ErrorKind::NotFound);
    drop(fs.open(p("/file"), OpenMode::Read).unwrap());
    assert_eq!(fs.stats().changes, 2);

    file.sync_data().unwrap();
    file.sync_data().unwrap();
    assert_eq!(fs.stats().changes, 3);
    fs.sync_dir(p("/")).unwrap();
    fs.sync_dir(p("/")).unwrap();
    assert_eq!(fs.stats().changes, 4);
    drop(fs.lock(p("/file")).unwrap());
    assert_eq!(fs.stats().changes, 4);
    drop(fs.lock(p("/LOCK")).unwrap());
    assert_eq!(fs.stats().changes, 5);
    power_loss(file.len());
}

#[test]
fn a_crash_point_already_passed_takes_the_power_at_once() {
    let fs = sim(4);
    drop(create(&fs, "/file", b""));
    fs.crash_at(CrashPoint::AfterOp(100));
    fs.crash_at(CrashPoint::AfterOp(1));
    assert!(fs.is_powered_off());
    assert_eq!(fs.trace(), [Event::PowerOff { after_op: 2 }]);

    fs.crash_at(CrashPoint::AfterSync(0));
    fs.power_off();
    assert_eq!(fs.trace().len(), 1);

    let fs = sim(4);
    fs.crash_at(CrashPoint::AfterChange(0));
    power_loss(fs.read_dir(p("/")));
    assert_eq!(fs.stats(), SimStats::default());

    let fs = sim(4);
    fs.clone().power_off();
    assert!(fs.is_powered_off());
    assert_eq!(fs.trace(), [Event::PowerOff { after_op: 0 }]);
}

#[test]
fn a_later_crash_point_replaces_an_earlier_one() {
    let fs = sim(5);
    fs.crash_at(CrashPoint::AfterOp(1));
    fs.crash_at(CrashPoint::AfterOp(3));
    fs.read_dir(p("/")).unwrap();
    fs.read_dir(p("/")).unwrap();
    fs.read_dir(p("/")).unwrap();
    power_loss(fs.read_dir(p("/")));
}

fn three_changes(seed: u64) -> (SimVfs, Box<dyn VfsFile>) {
    let fs = sim_with_sectors(seed, 4);
    let file = create_durable(&fs, "/file", b"........");
    file.write_at(b"aaaaaa", 0).unwrap();
    drop(create(&fs, "/other", b""));
    file.set_len(10).unwrap();
    (fs, file)
}

#[test]
fn an_image_lists_the_unsynced_changes_in_the_order_they_were_made() {
    let (fs, _file) = three_changes(6);
    let image = fs.crash_image();
    assert_eq!((image.seed(), image.ops(), image.sector_size()), (6, 8, 4));

    let [write, set_len] = image.changes() else {
        panic!("{:?}", image.changes());
    };
    assert_eq!(
        (write.op, write.path.as_str(), write.sectors),
        (5, "/file", 2)
    );
    assert_eq!(write.kind, FileChangeKind::Write { offset: 0, len: 6 });
    assert_eq!((set_len.op, set_len.sectors), (8, 0));
    assert_eq!(set_len.kind, FileChangeKind::SetLen { len: 10 });
    assert_eq!(write.file, set_len.file);
    assert!(!write.unknown && !set_len.unknown);
    assert_eq!(format!("{write:?}"), "#5 write offset 0 len 6 /file");

    let [created] = image.names() else {
        panic!("{:?}", image.names());
    };
    assert_eq!((created.op, created.kind), (6, NameChangeKind::Create));
    assert_eq!((created.path.as_str(), &created.to), ("/other", &None));

    let shown = format!("{image:?}");
    assert!(shown.starts_with("CrashImage { seed: 6, ops: 8, names: ["));
    assert!(shown.contains("#8 set_len 10 /file"));
}

#[test]
fn the_plans_of_an_image_cover_the_ways_a_crash_can_go() {
    let (fs, _file) = three_changes(7);
    let image = fs.crash_image();
    let whole = |changes: &[usize]| changes.iter().copied().map(Survivor::whole).collect();
    let plan = |names: &[usize], changes: &[usize]| CrashPlan {
        names: names.to_vec(),
        changes: whole(changes),
    };

    assert_eq!(image.lose_all(), plan(&[], &[]));
    assert_eq!(image.keep_all(), plan(&[0], &[0, 1]));
    assert_eq!(image.keep_through(4), plan(&[], &[]));
    assert_eq!(image.keep_through(5), plan(&[], &[0]));
    assert_eq!(image.keep_through(6), plan(&[0], &[0]));
    assert_eq!(image.keep_through(u64::MAX), image.keep_all());

    let holes: Vec<CrashPlan> = image.holes().collect();
    assert_eq!(
        holes,
        [plan(&[0], &[1]), plan(&[], &[0, 1]), plan(&[0], &[0])]
    );

    let prefixes: Vec<CrashPlan> = image.prefixes().collect();
    let tears = image.tears(0);
    assert_eq!(tears.len(), 4);
    assert_eq!(prefixes.len(), 4 + tears.len());
    assert_eq!(prefixes[0], image.lose_all());
    for (plan, tear) in prefixes[1..5].iter().zip(&tears) {
        assert_eq!(*plan, torn(0, tear.clone()));
    }
    assert_eq!(
        prefixes[5..],
        [plan(&[], &[0]), plan(&[0], &[0]), plan(&[0], &[0, 1])]
    );

    let reorders: Vec<CrashPlan> = image.reorders().collect();
    assert_eq!(reorders, [plan(&[0], &[1, 0])]);
    let states: BTreeSet<Tree> = prefixes
        .iter()
        .chain(&holes)
        .chain(&reorders)
        .map(|plan| tree(&recover(&image, plan)))
        .collect();
    assert_eq!(states.len(), 7);
}

#[test]
fn a_sampled_plan_depends_on_the_seed_the_image_and_the_draw() {
    let (fs, file) = three_changes(8);
    let image = fs.crash_image();
    assert_eq!(image.sample(3), image.sample(3));
    assert_eq!(image.sample(3), fs.crash_image().sample(3));
    assert_eq!(fs.crash(3).fingerprint(), fs.crash(3).fingerprint());
    let plans: BTreeSet<String> = (0..64)
        .map(|draw| format!("{:?}", image.sample(draw)))
        .collect();
    assert!(plans.len() > 8, "{}", plans.len());
    let states: BTreeSet<u64> = (0..64).map(|draw| fs.crash(draw).fingerprint()).collect();
    assert!(states.len() > 8, "{}", states.len());

    let other_seed = three_changes(9).0.crash_image();
    assert!((0..64).any(|draw| other_seed.sample(draw) != image.sample(draw)));
    file.len().unwrap();
    let later = fs.crash_image();
    assert!((0..64).any(|draw| later.sample(draw) != image.sample(draw)));

    let odds = |lose, tear, reorder| CrashOdds {
        lose,
        tear,
        reorder,
    };
    let (never, always) = (Chance::NEVER, Chance::ALWAYS);
    for draw in 0..32 {
        assert_eq!(
            image.sample_with(draw, &odds(never, never, never)),
            image.keep_all()
        );
        assert_eq!(
            image.sample_with(draw, &odds(always, never, always)),
            image.lose_all()
        );
        let torn = image.sample_with(draw, &odds(never, always, never));
        assert!(torn.changes[0].tear.is_some() && torn.changes[1].tear.is_none());
        recover(&image, &torn);
    }
    let reordered = (0..32)
        .map(|draw| image.sample_with(draw, &odds(never, never, always)))
        .filter(|plan| plan.changes[0].change == 1)
        .count();
    assert!((4..28).contains(&reordered), "{reordered}");
    assert_eq!(SimConfig::new(0).crash, CrashOdds::default());
}

#[test]
fn sampled_tears_come_in_every_shape() {
    let fs = sim_with_sectors(10, 2);
    let file = create_durable(&fs, "/file", b"..");
    file.write_at(b"abcdefgh", 1).unwrap();
    let image = fs.crash_image();
    let odds = CrashOdds {
        lose: Chance::NEVER,
        tear: Chance::ALWAYS,
        reorder: Chance::NEVER,
    };

    let mut shapes = BTreeSet::new();
    for draw in 0..400 {
        let plan = image.sample_with(draw, &odds);
        let tear = plan.changes[0].tear.clone().unwrap();
        recover(&image, &plan);
        let sectors: u64 = tear
            .sectors
            .iter()
            .map(|range| range.end - range.start)
            .sum();
        shapes.insert((
            tear.sectors.len().min(2),
            sectors == 5,
            tear.len == 9,
            tear.len == 0,
        ));
    }
    assert!(shapes.contains(&(0, false, false, true)));
    assert!(shapes.contains(&(0, false, true, false)));
    assert!(shapes.contains(&(1, false, false, false)));
    assert!(shapes.contains(&(1, false, true, false)));
    assert!(shapes.contains(&(1, true, false, true)));
    assert!(shapes.contains(&(2, false, true, false)));
    assert!(shapes.contains(&(2, false, false, false)));
}

#[test]
fn a_plan_that_does_not_fit_its_image_is_refused() {
    let (fs, _file) = three_changes(11);
    let image = fs.crash_image();
    let refused = |plan: CrashPlan| image.recover(&plan).unwrap_err().to_string();
    let prefix = "the crash plan does not fit the image: ";

    assert_eq!(
        refused(names_only(vec![1])),
        format!("{prefix}there is no change of names at place 1")
    );
    assert_eq!(
        refused(names_only(vec![0, 0])),
        format!("{prefix}the change of names at place 0 is kept twice")
    );
    assert_eq!(
        refused(changes_only(&[1, 1])),
        format!("{prefix}the change of a file at place 1 is kept twice")
    );
    assert_eq!(
        refused(torn(2, tear(&[], 0))),
        format!("{prefix}there is no change of a file at place 2")
    );
    assert_eq!(
        refused(torn(1, tear(&[], 0))),
        format!("{prefix}the change at place 1 is not a write")
    );
    for sectors in [&[0..3][..], &[1..1], &[1..2, 0..1], &[0..2, 1..2]] {
        let reason = refused(torn(0, tear(sectors, 0)));
        assert!(
            reason.contains("which are not rising ranges within its 2 sectors"),
            "{reason}"
        );
    }
    for len in [7, 5] {
        let reason = refused(torn(0, tear(&[], len)));
        assert!(
            reason.contains(&format!("has length {len}, which is neither 0 nor")),
            "{reason}"
        );
    }
    let unaligned = sim_with_sectors(11, 4);
    create_durable(&unaligned, "/file", b"")
        .write_at(b"abc", 3)
        .unwrap();
    let before_the_write = unaligned.crash_image().recover(&torn(0, tear(&[], 3)));
    assert!(before_the_write
        .unwrap_err()
        .to_string()
        .contains("has length 3"));

    recover(&image, &torn(0, tear(&[0..1, 1..2], 4)));
    recover(&image, &torn(0, tear(&[1..2], 6)));
    let error: Box<dyn std::error::Error> =
        Box::new(image.recover(&names_only(vec![9])).unwrap_err());
    assert!(error.source().is_none());
}

#[test]
fn a_change_of_names_is_kept_and_lost_with_the_changes_built_on_it() {
    let fs = sim(20);
    drop(create_durable(&fs, "/file", b"F"));
    fs.create_dir(p("/dir")).unwrap();
    fs.rename(p("/file"), p("/dir/moved")).unwrap();
    drop(create(&fs, "/file", b""));
    drop(create(&fs, "/apart", b""));

    let image = fs.crash_image();
    let kinds: Vec<_> = image.names().iter().map(|name| name.kind).collect();
    assert_eq!(
        kinds,
        [
            NameChangeKind::CreateDir,
            NameChangeKind::Rename,
            NameChangeKind::Create,
            NameChangeKind::Create
        ]
    );
    let files: Vec<_> = image.names().iter().map(|name| name.file).collect();
    assert_eq!(files[0], None);
    assert!(files[1].is_some() && files[1] != files[2] && files[2] != files[3]);

    let kept = |names: &[usize]| image.names_kept(&names_only(names.to_vec()));
    assert_eq!(kept(&[]), []);
    assert_eq!(kept(&[0]), [0]);
    assert_eq!(kept(&[1]), [0, 1]);
    assert_eq!(kept(&[2]), [0, 1, 2]);
    assert_eq!(kept(&[3]), [3]);
    assert_eq!(kept(&[3, 2]), [0, 1, 2, 3]);

    let holes: Vec<Vec<usize>> = image.holes().map(|plan| plan.names).collect();
    assert_eq!(holes, [vec![3], vec![0, 3], vec![0, 1, 3], vec![0, 1, 2]]);
    for draw in 0..50 {
        let plan = image.sample(draw);
        assert_eq!(image.names_kept(&plan), plan.names);
    }

    let after = recover(&image, &names_only(vec![2]));
    let [Event::Crash(record)] = &after.trace()[..] else {
        panic!("{:?}", after.trace());
    };
    let survive: Vec<bool> = record.names.iter().map(|name| name.survives).collect();
    assert_eq!(survive, [true, true, true, false]);
    assert_eq!(
        tree(&after),
        tree_of(&[("dir", None), ("dir/moved", Some("F")), ("file", Some(""))])
    );
}

#[test]
fn every_plan_of_a_small_image_can_be_listed() {
    let fs = sim_with_sectors(21, 2);
    let file = create_durable(&fs, "/file", b"....");
    file.write_at(b"abc", 0).unwrap();
    file.set_len(2).unwrap();
    drop(create(&fs, "/other", b""));
    drop(create(&fs, "/more", b""));

    let image = fs.crash_image();
    let write_ways = 1 + 4 * 3;
    let orders = 1 + write_ways + 1 + 2 * write_ways;
    let plans = image.every_plan(4 * orders).unwrap();
    assert_eq!(plans.len(), 4 * orders);
    let distinct: BTreeSet<String> = plans.iter().map(|plan| format!("{plan:?}")).collect();
    assert_eq!(distinct.len(), plans.len());
    for plan in &plans {
        recover(&image, plan);
    }
    for plan in image
        .prefixes()
        .chain(image.holes())
        .chain(image.reorders())
    {
        assert!(plans.contains(&plan), "{plan:?}");
    }
    assert!(image.every_plan(4 * orders - 1).is_none());
    assert!(image.every_plan(3).is_none());
    assert!(image.every_plan(0).is_none());

    let empty = sim(21).crash_image();
    assert_eq!(empty.every_plan(1), Some(vec![CrashPlan::default()]));

    let wide = sim_with_sectors(21, 1);
    create_durable(&wide, "/file", b"")
        .write_at(&[1; 40], 0)
        .unwrap();
    assert!(wide.crash_image().every_plan(usize::MAX).is_none());
    let many = sim(21);
    for name in 0..40 {
        drop(create(&many, &format!("/{name}"), b""));
    }
    assert!(many.crash_image().every_plan(usize::MAX).is_none());
}

#[test]
fn every_plan_counts_the_changes_before_it_lists_their_orders() {
    let with_changes = |changes: u64| {
        let fs = sim(23);
        let file = create_durable(&fs, "/file", b"");
        for len in 1..=changes {
            file.set_len(len).unwrap();
        }
        fs.crash_image()
    };
    let one = with_changes(1);
    assert_eq!(one.every_plan(2).map(|plans| plans.len()), Some(2));
    assert!(one.every_plan(1).is_none());
    assert!(with_changes(64).every_plan(usize::MAX).is_none());
}

#[test]
fn every_plan_of_an_image_with_more_changes_than_a_stack_is_deep_is_refused() {
    on_a_small_stack(|| {
        let fs = sim(22);
        let file = create_durable(&fs, "/file", b"");
        for len in 1..=DEEP as u64 {
            file.set_len(len).unwrap();
        }
        let image = fs.crash_image();
        assert_eq!(image.changes().len(), DEEP);
        assert!(image.every_plan(DEEP).is_none());
        assert!(image.every_plan(usize::MAX).is_none());
    });
}

#[test]
fn a_recovered_file_system_starts_afresh_and_remembers_where_it_came_from() {
    let config = SimConfig {
        sector_size: 4,
        max_file_len: 1_000,
        faults: FaultOdds {
            eio: Chance::one_in(1_000),
            ..FaultOdds::NONE
        },
        write_back: WriteBackOdds {
            forgotten: Chance::ALWAYS,
            ..WriteBackOdds::NONE
        },
        crash: CrashOdds {
            lose: Chance::new(1, 3),
            ..CrashOdds::default()
        },
        unknown: UnknownFate::Kept,
        trace_ops: false,
        seed: 12,
    };
    let fs = SimVfs::new(config.clone());
    let file = create_durable(&fs, "/file", b"........");
    file.write_at(b"aaaaaa", 0).unwrap();
    fs.rename(p("/file"), p("/renamed")).unwrap();
    let lock = fs.lock(p("/LOCK")).unwrap();
    fs.add_rule(FaultRule::new(Fault::Eio).forever());
    fs.crash_at(CrashPoint::AfterOp(1_000));

    let image = fs.crash_image();
    let plan = CrashPlan {
        names: vec![1],
        changes: vec![Survivor {
            change: 0,
            tear: Some(image.tears(0)[1].clone()),
        }],
    };
    let after = recover(&image, &plan);
    assert_eq!(after.stats(), SimStats::default());
    assert!(!after.is_powered_off());
    let seed = after.config().seed;
    assert_ne!(seed, 12);
    assert_eq!(after.config(), SimConfig { seed, ..config });
    assert_eq!(seed, recover(&image, &image.lose_all()).config().seed);

    let [Event::Crash(record)] = &after.trace()[..] else {
        panic!("{:?}", after.trace());
    };
    assert_eq!((record.seed, record.ops), (12, image.ops()));
    let names: Vec<_> = record
        .names
        .iter()
        .map(|name| (name.change.kind, name.survives))
        .collect();
    assert_eq!(
        names,
        [
            (NameChangeKind::Rename, false),
            (NameChangeKind::Create, true)
        ]
    );
    assert_eq!(record.names[0].change.to.as_deref(), Some("/renamed"));
    let [change] = &record.changes[..] else {
        panic!("{:?}", record.changes);
    };
    assert_eq!(change.path, "/file");
    assert_eq!(
        change.fate,
        Fate::Survives {
            position: 0,
            tear: Some(Tear {
                sectors: vec![0..1],
                len: 4
            })
        }
    );

    assert_eq!(
        tree(&after),
        tree_of(&[("LOCK", Some("")), ("file", Some("aaaa...."))])
    );
    drop(after.lock(p("/LOCK")).unwrap());
    after.sync_dir(p("/")).unwrap();
    assert_eq!(after.stats().faults, 0);
    assert_eq!(after.trace().len(), 1);
    drop(lock);
}

#[test]
fn a_file_the_plan_does_not_touch_is_shared_and_copied_only_when_written() {
    let fs = sim(13);
    let untouched = create_durable(&fs, "/untouched", &[1; 4_096]);
    let changed = create_durable(&fs, "/changed", &[2; 4_096]);
    changed.write_at(b"change", 0).unwrap();
    let buffers = |fs: &SimVfs, path: &str| fs.shared.state().buffers(p(path));

    let image = fs.crash_image();
    let after = recover(&image, &image.keep_all());
    let (before, durable_before) = buffers(&fs, "/untouched");
    let (content, durable) = buffers(&after, "/untouched");
    assert!(!Arc::ptr_eq(&before, &durable_before));
    assert!(Arc::ptr_eq(&durable_before, &durable) && Arc::ptr_eq(&content, &durable));
    let (content, durable) = buffers(&after, "/changed");
    assert!(Arc::ptr_eq(&content, &durable));
    assert!(!Arc::ptr_eq(&durable, &buffers(&fs, "/changed").1));
    drop((content, durable, before, durable_before));

    let reopened = after
        .open(p("/untouched"), OpenMode::Write(Create::Never))
        .unwrap();
    reopened.write_at(b"after", 0).unwrap();
    let (content, durable) = buffers(&after, "/untouched");
    assert!(!Arc::ptr_eq(&content, &durable));
    assert!(Arc::ptr_eq(&durable, &buffers(&fs, "/untouched").1));
    drop((content, durable));

    untouched.write_at(b"before", 0).unwrap();
    untouched.sync_data().unwrap();
    reopened.sync_data().unwrap();
    assert_eq!(read(&fs, "/untouched")[..8], *b"before\x01\x01");
    assert_eq!(read(&after, "/untouched")[..8], *b"after\x01\x01\x01");
    let kept = recover(&image, &image.lose_all());
    assert_eq!(read(&kept, "/untouched"), [1; 4_096]);
}

#[test]
fn a_fingerprint_tells_states_apart() {
    let build = |steps: &dyn Fn(&SimVfs)| {
        let fs = sim(14);
        steps(&fs);
        fs.fingerprint()
    };
    let base = build(&|fs| {
        drop(create(fs, "/a", b"content"));
        fs.create_dir(p("/dir")).unwrap();
        drop(create(fs, "/dir/b", b"content"));
    });
    let same = build(&|fs| {
        fs.create_dir(p("/dir")).unwrap();
        drop(create(fs, "/dir/b", b"content"));
        drop(create(fs, "/temporary", b""));
        fs.rename(p("/temporary"), p("/a")).unwrap();
        let file = fs.open(p("/a"), OpenMode::Append(Create::Never)).unwrap();
        file.append(b"content").unwrap();
        file.sync_data().unwrap();
    });
    assert_eq!(base, same);

    let others = [
        build(&|_| {}),
        build(&|fs| {
            drop(create(fs, "/a", b"content"));
            fs.create_dir(p("/dir")).unwrap();
            drop(create(fs, "/dir/b", b"CONTENT"));
        }),
        build(&|fs| {
            drop(create(fs, "/a", b"content"));
            fs.create_dir(p("/dir")).unwrap();
            fs.hard_link(p("/a"), p("/dir/b")).unwrap();
        }),
        build(&|fs| {
            drop(create(fs, "/a", b"content"));
            fs.create_dir(p("/dir")).unwrap();
            drop(create(fs, "/b", b"content"));
        }),
        build(&|fs| {
            drop(create(fs, "/a", b"content"));
            fs.create_dir(p("/dir")).unwrap();
            fs.create_dir(p("/dir/b")).unwrap();
        }),
        build(&|fs| {
            drop(create(fs, "/a", b"content"));
            fs.create_dir(p("/dir")).unwrap();
            drop(create(fs, "/dir/b", b"content\0"));
        }),
    ];
    let distinct: BTreeSet<u64> = others.into_iter().chain([base]).collect();
    assert_eq!(distinct.len(), 7);
}

#[test]
fn a_file_stops_growing_at_the_longest_the_simulator_holds() {
    let fs = SimVfs::new(SimConfig {
        max_file_len: 100,
        ..SimConfig::new(15)
    });
    let file = create(&fs, "/file", &[1; 60]);
    assert_eq!(kind(file.write_at(&[2; 41], 60)), ErrorKind::FileTooLarge);
    assert_eq!(kind(file.write_at(&[2; 1], 100)), ErrorKind::FileTooLarge);
    assert_eq!(
        kind(file.write_at(&[2; 1], u64::MAX)),
        ErrorKind::FileTooLarge
    );
    file.write_at(&[], 101).unwrap();
    assert_eq!(kind(file.set_len(101)), ErrorKind::FileTooLarge);
    assert_eq!(kind(file.set_len(u64::MAX)), ErrorKind::FileTooLarge);
    file.write_at(&[2; 40], 60).unwrap();
    file.set_len(100).unwrap();
    assert_eq!(file.read_at(&mut [0; 8], u64::MAX).unwrap(), 0);
    drop(file);

    let log = fs
        .open(p("/file"), OpenMode::Append(Create::Never))
        .unwrap();
    assert_eq!(kind(log.append(b"x")), ErrorKind::FileTooLarge);
    assert_eq!(log.append(b"").unwrap(), 100);
    assert_eq!(fs.stats().faults, 0);
    assert_eq!(SimConfig::new(0).max_file_len, 1 << 30);
}

#[test]
fn paths_are_taken_from_the_root_and_must_be_plain() {
    let fs = sim(16);
    fs.create_dir(p("dir")).unwrap();
    drop(create(&fs, "/dir/./file", b"content"));
    assert_eq!(read(&fs, "dir/file"), b"content");
    assert_eq!(read(&fs, "./dir//file"), b"content");

    for path in ["/dir/../dir/file", "..", "/dir/file/.."] {
        assert_eq!(
            kind(fs.open(p(path), OpenMode::Read)),
            ErrorKind::InvalidInput
        );
        assert_eq!(kind(fs.read_dir(p(path))), ErrorKind::InvalidInput);
        assert_eq!(kind(fs.sync_dir(p(path))), ErrorKind::InvalidInput);
        assert_eq!(
            kind(fs.rename(p("/dir/file"), p(path))),
            ErrorKind::InvalidInput
        );
    }
    let error = fs.remove_file(p("/dir/..")).unwrap_err();
    assert!(
        error.to_string().starts_with("/dir/.. has a `..`"),
        "{error}"
    );

    for root in ["/", "", "."] {
        let path = p(root);
        assert_eq!(kind(fs.open(path, OpenMode::Read)), ErrorKind::IsADirectory);
        assert_eq!(kind(fs.lock(path)), ErrorKind::IsADirectory);
        assert_eq!(kind(fs.remove_file(path)), ErrorKind::IsADirectory);
        assert_eq!(kind(fs.rename(path, p("/x"))), ErrorKind::IsADirectory);
        assert_eq!(
            kind(fs.rename(p("/dir/file"), path)),
            ErrorKind::IsADirectory
        );
        assert_eq!(
            kind(fs.hard_link(path, p("/x"))),
            ErrorKind::PermissionDenied
        );
        assert_eq!(
            kind(fs.hard_link(p("/dir/file"), path)),
            ErrorKind::AlreadyExists
        );
        assert_eq!(kind(fs.create_dir(path)), ErrorKind::AlreadyExists);
        assert_eq!(kind(fs.remove_dir(path)), ErrorKind::ResourceBusy);
        assert_eq!(fs.read_dir(path).unwrap().len(), 1);
        fs.sync_dir(path).unwrap();
    }
}

#[test]
fn a_directory_where_a_file_is_needed_and_a_file_where_a_directory_is_needed_are_refused() {
    let fs = sim(17);
    fs.create_dir(p("/dir")).unwrap();
    drop(create(&fs, "/file", b""));

    assert_eq!(
        kind(fs.rename(p("/dir"), p("/file"))),
        ErrorKind::NotADirectory
    );
    assert_eq!(
        kind(fs.rename(p("/file"), p("/dir"))),
        ErrorKind::IsADirectory
    );
    assert_eq!(
        kind(fs.hard_link(p("/dir"), p("/other"))),
        ErrorKind::PermissionDenied
    );
    assert_eq!(kind(fs.remove_file(p("/dir"))), ErrorKind::IsADirectory);
    assert_eq!(kind(fs.lock(p("/dir"))), ErrorKind::IsADirectory);
    let new = OpenMode::Write(Create::New);
    assert_eq!(kind(fs.open(p("/dir"), new)), ErrorKind::AlreadyExists);

    assert_eq!(kind(fs.open(p("/file/x"), new)), ErrorKind::NotADirectory);
    assert_eq!(kind(fs.create_dir(p("/file/x"))), ErrorKind::NotADirectory);
    assert_eq!(
        kind(fs.rename(p("/file"), p("/file/x"))),
        ErrorKind::NotADirectory
    );
    assert_eq!(
        kind(fs.hard_link(p("/file/x"), p("/y"))),
        ErrorKind::NotADirectory
    );
    assert_eq!(kind(fs.read_dir(p("/file/x"))), ErrorKind::NotADirectory);
    assert_eq!(kind(fs.lock(p("/file/LOCK"))), ErrorKind::NotADirectory);
    assert_eq!(
        kind(fs.rename(p("/file"), p("/missing/x"))),
        ErrorKind::NotFound
    );
    assert_eq!(
        kind(fs.hard_link(p("/file"), p("/missing/x"))),
        ErrorKind::NotFound
    );
    assert_eq!(tree(&fs), tree_of(&[("dir", None), ("file", Some(""))]));
    check(&fs);
}

/// A lock is no part of a crash state: locking a file that is there
/// records nothing, whichever call takes the lock, and the file system a
/// crash leaves has the file and no guard on it.
#[test]
fn a_lock_is_not_durable_and_locking_a_file_that_is_there_changes_no_crash_state() {
    let fs = sim(31);
    drop(fs.lock(p("/LOCK")).unwrap());
    let made = fs.crash_image();
    assert_eq!((made.names().len(), made.changes().len()), (1, 0));
    fs.sync_dir(p("/")).unwrap();

    let guard = fs.lock_existing(p("/LOCK")).unwrap();
    assert_eq!(kind(fs.lock_existing(p("/missing"))), ErrorKind::NotFound);
    assert_eq!(kind(fs.lock_existing(p("/LOCK"))), ErrorKind::WouldBlock);
    assert_eq!(kind(fs.lock(p("/LOCK"))), ErrorKind::WouldBlock);
    assert!(guard.is_at(p("/LOCK")).unwrap());
    let image = fs.crash_image();
    assert_eq!((image.names().len(), image.changes().len()), (0, 0));
    for plan in [image.lose_all(), image.keep_all()] {
        let after = recover(&image, &plan);
        assert_eq!(tree(&after), tree_of(&[("LOCK", Some(""))]));
        let taken = after.lock_existing(p("/LOCK")).unwrap();
        assert!(taken.is_at(p("/LOCK")).unwrap());
        assert_eq!(kind(after.lock(p("/LOCK"))), ErrorKind::WouldBlock);
    }
    // The guard of the file system that went on is held there as before,
    // and asking it is no operation.
    let ops = fs.stats().ops;
    assert!(guard.is_at(p("/LOCK")).unwrap() && !guard.is_at(p("/gone/LOCK")).unwrap());
    assert_eq!(fs.stats().ops, ops);
    // With the power off it fails as every call does.
    fs.crash_at(CrashPoint::AfterOp(ops + 1));
    fs.sync_dir(p("/")).unwrap();
    power_loss(fs.read_dir(p("/")));
    power_loss(guard.is_at(p("/LOCK")));
}

/// A shared guard is no part of a crash state either. Counting the names
/// of a file and asking a guard for its file are no operations, and with
/// the power off they fail as every call does.
#[test]
fn shared_guards_and_the_count_of_names_are_no_part_of_a_crash_state() {
    let fs = sim(32);
    drop(create_durable(&fs, "/MARK", b"held"));
    let ops = fs.stats().ops;
    let first = fs.lock_shared_existing(p("/MARK")).unwrap();
    let second = fs.lock_shared_existing(p("/MARK")).unwrap();
    assert_eq!(kind(fs.lock(p("/MARK"))), ErrorKind::WouldBlock);
    assert_eq!(kind(fs.lock_existing(p("/MARK"))), ErrorKind::WouldBlock);
    assert_eq!(
        kind(fs.lock_shared_existing(p("/missing"))),
        ErrorKind::NotFound
    );
    assert_eq!(
        kind(fs.lock_shared_existing(p("/"))),
        ErrorKind::IsADirectory
    );
    // Each of them was an operation, as taking a lock is.
    assert_eq!(fs.stats().ops, ops + 6);
    check(&fs);

    let ops = fs.stats().ops;
    assert_eq!(fs.links(p("/MARK")).unwrap(), 1);
    assert_eq!(kind(fs.links(p("/missing"))), ErrorKind::NotFound);
    assert_eq!(kind(fs.links(p("/"))), ErrorKind::IsADirectory);
    assert_eq!(first.links().unwrap(), 1);
    let file = first.file().expect("its file");
    assert_eq!(fs.stats().ops, ops);
    assert_eq!(read_handle(file), b"held");
    assert_eq!(kind(file.write_at(b"x", 0)), ErrorKind::InvalidInput);
    check(&fs);

    let image = fs.crash_image();
    assert_eq!((image.names().len(), image.changes().len()), (0, 0));
    for plan in [image.lose_all(), image.keep_all()] {
        let after = recover(&image, &plan);
        assert_eq!(tree(&after), tree_of(&[("MARK", Some("held"))]));
        drop(after.lock_existing(p("/MARK")).unwrap());
    }

    // One of the two goes with the file it was given, and the other holds.
    drop(first);
    check(&fs);
    assert_eq!(kind(fs.lock(p("/MARK"))), ErrorKind::WouldBlock);
    let ops = fs.stats().ops;
    fs.crash_at(CrashPoint::AfterOp(ops + 1));
    fs.sync_dir(p("/")).unwrap();
    power_loss(fs.links(p("/MARK")));
    power_loss(second.links());
    power_loss(fs.lock_shared_existing(p("/MARK")));
    // The file is given, since giving it is no call, and does nothing.
    power_loss(second.file().expect("its file").len());
    drop(second);
    check(&fs);
}

/// The number of a file says which names are one file: it is the same
/// under every name, another file has another, and asking for it is no
/// operation.
#[test]
fn a_file_has_one_number_under_every_name_it_has() {
    let fs = sim(34);
    drop(create_durable(&fs, "/a", b"one"));
    drop(create_durable(&fs, "/b", b"two"));
    fs.create_dir(p("/dir")).unwrap();
    fs.hard_link(p("/a"), p("/dir/a")).unwrap();
    let (ops, changes) = (fs.stats().ops, fs.stats().changes);
    let a = fs.file_number(p("/a")).unwrap();
    let b = fs.file_number(p("/b")).unwrap();
    assert_ne!(a, b);
    assert_eq!(fs.file_number(p("/dir/a")).unwrap(), a);
    assert_eq!(kind(fs.file_number(p("/missing"))), ErrorKind::NotFound);
    assert_eq!(kind(fs.file_number(p("/dir"))), ErrorKind::IsADirectory);
    assert_eq!((fs.stats().ops, fs.stats().changes), (ops, changes));

    // A name that is given to another file names that file, and the
    // file that had it keeps its number under the name it has left.
    fs.rename(p("/b"), p("/a")).unwrap();
    assert_eq!(fs.file_number(p("/a")).unwrap(), b);
    assert_eq!(fs.file_number(p("/dir/a")).unwrap(), a);
    // A file that is made later has a number that none had.
    drop(create(&fs, "/c", b""));
    let c = fs.file_number(p("/c")).unwrap();
    assert!(c != a && c != b);
    // What a crash leaves has its names on one file as before, whatever
    // the numbers are there.
    fs.sync_dir(p("/")).unwrap();
    fs.sync_dir(p("/dir")).unwrap();
    fs.hard_link(p("/dir/a"), p("/dir/again")).unwrap();
    fs.sync_dir(p("/dir")).unwrap();
    let image = fs.crash_image();
    let left = recover(&image, &image.lose_all());
    let one = left.file_number(p("/dir/a")).unwrap();
    assert_eq!(left.file_number(p("/dir/again")).unwrap(), one);
    assert_ne!(left.file_number(p("/a")).unwrap(), one);
    fs.power_off();
    power_loss(fs.file_number(p("/a")));
    check(&left);
}

/// What a guard's file wrote is a write as any other: a crash may lose it
/// until it is synced and keeps it from then on. And the names of a file
/// are counted as they are now: a name whose removal a crash does not
/// keep is there again.
#[test]
fn a_crash_keeps_what_a_guards_file_wrote_once_it_is_synced() {
    let fs = sim(33);
    let guard = fs.lock(p("/MARK")).unwrap();
    fs.sync_dir(p("/")).unwrap();
    let file = guard.file().expect("its file");
    file.write_at(b"held", 0).unwrap();
    let image = fs.crash_image();
    assert_eq!((image.names().len(), image.changes().len()), (0, 1));
    assert_eq!(read(&recover(&image, &image.lose_all()), "/MARK"), b"");
    assert_eq!(read(&recover(&image, &image.keep_all()), "/MARK"), b"held");
    file.sync_all().unwrap();
    let image = fs.crash_image();
    assert_eq!((image.names().len(), image.changes().len()), (0, 0));
    assert_eq!(read(&recover(&image, &image.lose_all()), "/MARK"), b"held");

    // A second name in another directory, durable, and then removed.
    fs.create_dir(p("/checkpoint")).unwrap();
    fs.sync_dir(p("/")).unwrap();
    fs.hard_link(p("/MARK"), p("/checkpoint/MARK")).unwrap();
    fs.sync_dir(p("/checkpoint")).unwrap();
    assert_eq!(guard.links().unwrap(), 2);
    fs.remove_file(p("/checkpoint/MARK")).unwrap();
    assert_eq!(guard.links().unwrap(), 1);
    file.write_at(b"released", 0).unwrap();
    file.sync_all().unwrap();
    let image = fs.crash_image();
    let lost = recover(&image, &image.lose_all());
    assert_eq!(lost.links(p("/MARK")).unwrap(), 2);
    assert_eq!(read(&lost, "/checkpoint/MARK"), b"released");
    let kept = recover(&image, &image.keep_all());
    assert_eq!(kept.links(p("/MARK")).unwrap(), 1);
    assert_eq!(kind(kept.links(p("/checkpoint/MARK"))), ErrorKind::NotFound);
    fs.sync_dir(p("/checkpoint")).unwrap();
    let image = fs.crash_image();
    let lost = recover(&image, &image.lose_all());
    assert_eq!(lost.links(p("/MARK")).unwrap(), 1);

    // The guard keeps its file when the last name goes, beside a handle
    // that appends to it, and the file goes with the last of them.
    let log = fs
        .open(p("/MARK"), OpenMode::Append(Create::Never))
        .unwrap();
    check(&fs);
    fs.remove_file(p("/MARK")).unwrap();
    assert_eq!(guard.links().unwrap(), 0);
    file.write_at(b"gone", 0).unwrap();
    assert_eq!(log.append(b"!").unwrap(), 8);
    assert_eq!(read_handle(file), b"goneased!");
    check(&fs);
    drop(log);
    check(&fs);
    drop(guard);
    check(&fs);
}

#[test]
fn handles_and_images_show_what_they_are() {
    let fs = sim(18);
    let file = create(&fs, "/file", b"");
    let lock = fs.lock(p("/LOCK")).unwrap();
    assert_eq!(
        format!("{fs:?}"),
        "SimVfs { seed: 18, ops: 3, powered_off: false, .. }"
    );
    assert!(format!("{file:?}").starts_with("SimFile("));
    assert!(format!("{lock:?}").starts_with("SimLock("));
    assert_eq!(fs.config(), SimConfig::new(18));
}

#[test]
#[should_panic(expected = "a sector has at least one byte")]
fn a_sector_has_at_least_one_byte() {
    sim_with_sectors(19, 0);
}

#[test]
#[should_panic(expected = "files of up to 2 GiB")]
fn no_file_is_longer_than_a_small_machine_can_hold() {
    SimVfs::new(SimConfig {
        max_file_len: 1 << 31,
        ..SimConfig::new(19)
    });
}

/// Every plan for the file changes of `image`, found the long way round:
/// every choice of survivors, in every order, each write whole or with any
/// of its sectors and any length a tear may have.
fn every_change_plan_by_hand(image: &CrashImage) -> BTreeSet<String> {
    fn extend(
        ways: &[Vec<Option<Tear>>],
        current: &mut Vec<Survivor>,
        plans: &mut BTreeSet<String>,
    ) {
        plans.insert(format!("{current:?}"));
        for (change, tears) in ways.iter().enumerate() {
            if current.iter().any(|survivor| survivor.change == change) {
                continue;
            }
            for tear in tears {
                current.push(Survivor {
                    change,
                    tear: tear.clone(),
                });
                extend(ways, current, plans);
                current.pop();
            }
        }
    }

    let sector = image.sector_size();
    let mut ways = Vec::new();
    for change in image.changes() {
        let mut tears = vec![None];
        if let FileChangeKind::Write { offset, len } = change.kind {
            let end = offset + len;
            let lens: Vec<u64> = (offset + 1..=end)
                .filter(|at| at.is_multiple_of(sector) || *at == end)
                .chain([0])
                .collect();
            for mask in 0..1u32 << change.sectors {
                let mut sectors: Vec<Range<u64>> = Vec::new();
                for index in (0..change.sectors).filter(|index| mask >> index & 1 == 1) {
                    match sectors.last_mut() {
                        Some(last) if last.end == index => last.end += 1,
                        _ => sectors.push(index..index + 1),
                    }
                }
                tears.extend(lens.iter().map(|len| Some(tear(&sectors, *len))));
            }
        }
        ways.push(tears);
    }
    let mut plans = BTreeSet::new();
    extend(&ways, &mut Vec::new(), &mut plans);
    plans
}

#[test]
fn every_plan_lists_what_an_enumeration_by_hand_lists() {
    for seed in 0..if cfg!(miri) { 2 } else { 40 } {
        let mut rng = SimRng::new(seed);
        let fs = sim_with_sectors(seed, 1 + rng.below(4));
        let file = create_durable(&fs, "/file", b"durable");
        for change in 0..1 + rng.below(2) {
            if rng.below(4) == 0 {
                file.set_len(change + rng.below(9)).unwrap();
            } else {
                let data = vec![b'A' + change as u8; 1 + rng.below(3) as usize];
                file.write_at(&data, rng.below(9)).unwrap();
            }
        }

        let image = fs.crash_image();
        let by_hand = every_change_plan_by_hand(&image);
        let listed = image.every_plan(by_hand.len()).unwrap();
        assert_eq!(listed.len(), by_hand.len(), "seed {seed}");
        assert!(listed.iter().all(|plan| plan.names.is_empty()));
        let listed: BTreeSet<String> = listed
            .iter()
            .map(|plan| format!("{:?}", plan.changes))
            .collect();
        assert_eq!(listed, by_hand, "seed {seed}");
        assert!(by_hand.len() == 1 || image.every_plan(by_hand.len() - 1).is_none());
    }
}
