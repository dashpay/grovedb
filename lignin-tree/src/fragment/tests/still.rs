//! A write that moves nothing is made where its cells are, as its plan
//! would make it, and every other write is planned.

use lignin_format::tree_page::{Hash, Side, TreeCell, TreeLink};

use super::{
    errors::{link, node, root, stored, Bare, HASH},
    *,
};

const OTHER: Hash = [9; 32];

/// Applies `write`, which is made in place, and holds it to what its plan
/// makes of copies of the pages, the values and the hints.
fn in_place(bare: &mut Bare, write: &Write<'_>) -> Report {
    let (mut mem, mut log) = (bare.mem.clone(), bare.log.clone());
    let mut fragments = bare.fragments.clone();
    let from = bare.mem.shadow.records.len();
    let made = bare.fragments.counters().in_place;
    let report = bare.apply(write).expect("the write is applied");
    assert_eq!(
        bare.fragments.counters().in_place,
        made + 1,
        "the write is made in place"
    );
    let planned = fragments.apply_planned(&mut mem, &mut log, write);
    assert_eq!(report, planned.expect("the plan takes the write"));
    assert!(bare.mem.frames == mem.frames, "the pages are the plan's");
    assert!(bare.mem.shadow.frames == mem.shadow.frames);
    assert_eq!(
        bare.mem.shadow.records[from..],
        mem.shadow.records[from..],
        "the records are the plan's"
    );
    assert!(bare.log.pending == log.pending && bare.log.logged == log.logged);
    assert_eq!(bare.log.released, log.released);
    for page in bare.mem.frames.keys() {
        let used = bare.fragments.hints().used(*page);
        assert_eq!(used, fragments.hints().used(*page));
        assert_eq!(used, Some(bare.mem.used(*page)), "the hint is exact");
    }
    report
}

/// Applies `write`, which is planned.
fn planned(bare: &mut Bare, write: &Write<'_>) -> Report {
    let made = bare.fragments.counters().in_place;
    let report = bare.apply(write).expect("the write is applied");
    assert_eq!(
        bare.fragments.counters().in_place,
        made,
        "the write is planned"
    );
    report
}

/// The records since `from`, on whatever page.
fn records(bare: &Bare, from: usize) -> Vec<Rec> {
    let records = bare.mem.shadow.records[from..].iter();
    records.map(|(_, rec)| *rec).collect()
}

/// `m` as it is, with the children it has.
fn top(m: CellAddress) -> NodeWrite<'static> {
    NodeWrite {
        left: link(Target::Kept),
        right: link(Target::Kept),
        ..node(Some(m), b"m")
    }
}

#[test]
fn a_write_that_keeps_every_length_and_pointer_is_made_in_place() {
    let (mut bare, [m, c, x]) = Bare::new();
    assert_eq!(bare.fragments.counters().in_place, 0);
    let (from, touched) = (bare.mem.shadow.records.len(), bare.mem.touched.len());
    let changed = NodeWrite {
        feature: &[4],
        value_hash: &OTHER,
        kv_hash: &OTHER,
        left: Some(LinkWrite {
            hash: &OTHER,
            ..link(Target::Kept).expect("a link")
        }),
        right: Some(LinkWrite {
            heights: (2, 1),
            aggregate: &[5],
            ..link(Target::Node(2)).expect("a link")
        }),
        value: ValueWrite::Inline(b"VALUE"),
        ..node(Some(m), b"m")
    };
    let below = NodeWrite {
        kv_hash: &OTHER,
        ..node(Some(c), b"c")
    };
    let report = in_place(
        &mut bare,
        &Write {
            nodes: &[changed, below, node(Some(x), b"x")],
            roots: &[root(Some(m), Target::At(m))],
            ..Write::default()
        },
    );
    let at: Vec<CellAddress> = report.nodes.iter().map(|node| node.address()).collect();
    assert_eq!(at, [m, c, x]);
    let nothing_else = Report {
        nodes: report.nodes.clone(),
        roots: vec![Some(m)],
        ..Report::default()
    };
    assert_eq!(report, nothing_else);

    // Each part that differs is one record, in the order of the write, and
    // the page is read once and changed in one step.
    let feature_hashes_link_value = [
        Rec::Feature,
        Rec::Hash,
        Rec::Hash,
        Rec::Hash,
        Rec::Link,
        Rec::Value,
    ];
    let mut expected = feature_hashes_link_value.to_vec();
    expected.push(Rec::Hash);
    assert_eq!(records(&bare, from), expected);
    assert_eq!(bare.mem.touched[touched..], [page(1), page(1)]);

    let cell = stored(&bare, m);
    assert_eq!(cell.feature(), [4]);
    assert_eq!(cell.value().inline(), Some(&b"VALUE"[..]));
    let [left, right] = Side::BOTH.map(|side| cell.link(side).expect("a link"));
    assert_eq!((left.child, left.hash, left.heights), (c, &OTHER, (0, 0)));
    assert_eq!(
        (right.child, right.hash, right.heights, right.aggregate),
        (x, &HASH, (2, 1), &[5][..])
    );
    let view = bare.mem.view(m.page());
    let stated = view.node(m.slot()).expect("the cell");
    assert_eq!((stated.value_hash(), stated.kv_hash()), (&OTHER, &OTHER));
    let stated = view.node(c.slot()).expect("the cell");
    assert_eq!((stated.value_hash(), stated.kv_hash()), (&HASH, &OTHER));

    // A write that states what the cells hold tells no record.
    let from = bare.mem.shadow.records.len();
    let same = NodeWrite {
        right: Some(LinkWrite {
            child: Target::At(x),
            ..changed.right.expect("a link")
        }),
        ..changed
    };
    in_place(
        &mut bare,
        &Write {
            nodes: &[below, same],
            ..Write::default()
        },
    );
    assert!(records(&bare, from).is_empty());
    let counters = bare.fragments.counters();
    assert_eq!((counters.writes, counters.in_place), (3, 2));
    assert_eq!((counters.created, counters.removed), (3, 0));
    assert_eq!(counters.carries, Carries::default());
}

/// `m` hosts two Merks, the first with the root `r`.
fn hosting() -> (Bare, CellAddress, CellAddress) {
    let (mut bare, [m, ..]) = Bare::new();
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[Some(Target::Node(1)), None]),
        ..top(m)
    };
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[host, node(None, b"r")],
            roots: &[root(Some(m), Target::Kept)],
            ..Write::default()
        },
    );
    let r = report.nodes[1].address();
    (bare, m, r)
}

fn hosted_roots(bare: &Bare, host: CellAddress) -> Vec<Option<CellAddress>> {
    stored(bare, host).hosted_roots().collect()
}

#[test]
fn a_host_that_names_the_roots_it_has_is_written_in_place() {
    let (mut bare, m, r) = hosting();
    for hosted in [
        HostedWrite::Keep,
        HostedWrite::Set(&[Some(Target::Kept), None]),
        HostedWrite::Set(&[Some(Target::At(r)), None]),
        HostedWrite::Set(&[Some(Target::Node(1)), None]),
        // A pointer that names nothing is kept as it is.
        HostedWrite::Set(&[Some(Target::Kept), Some(Target::Kept)]),
    ] {
        let from = bare.mem.shadow.records.len();
        let host = NodeWrite {
            value_hash: &OTHER,
            hosted,
            ..top(m)
        };
        let below = NodeWrite {
            value_hash: &OTHER,
            ..node(Some(r), b"r")
        };
        let report = in_place(
            &mut bare,
            &Write {
                nodes: &[host, below],
                roots: &[root(Some(m), Target::Kept)],
                ..Write::default()
            },
        );
        assert_eq!(report.nodes[1].address(), r);
        assert_eq!(hosted_roots(&bare, m), [Some(r), None]);
        let hashes = records(&bare, from);
        assert!(hashes.iter().all(|rec| *rec == Rec::Hash), "{hashes:?}");

        // Back to the hashes it had, so that the next form changes them.
        let host = NodeWrite { hosted, ..top(m) };
        in_place(
            &mut bare,
            &Write {
                nodes: &[host, node(Some(r), b"r")],
                ..Write::default()
            },
        );
    }
    assert_eq!(bare.fragments.counters().in_place, 10);
}

#[test]
fn a_host_that_names_other_roots_or_is_behind_is_planned() {
    // Another root at a position, no root where there is one, one root
    // more: the plan lets the old root go, or takes the new one in.
    let (mut bare, m, r) = hosting();
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[None, None]),
        ..top(m)
    };
    planned(
        &mut bare,
        &Write {
            nodes: &[host],
            dropped: &[r],
            ..Write::default()
        },
    );
    assert_eq!(hosted_roots(&bare, m), [None, None]);

    let (mut bare, m, r) = hosting();
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[Some(Target::Kept), Some(Target::Node(1))]),
        ..top(m)
    };
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[host, node(None, b"s")],
            ..Write::default()
        },
    );
    let s = report.nodes[1].address();
    assert_eq!(hosted_roots(&bare, m), [Some(r), Some(s)]);
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[Some(Target::At(s)), Some(Target::At(r))]),
        ..top(m)
    };
    planned(
        &mut bare,
        &Write {
            nodes: &[host],
            ..Write::default()
        },
    );
    assert_eq!(hosted_roots(&bare, m), [Some(s), Some(r)]);
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[Some(Target::Kept), Some(Target::Kept), None]),
        ..top(m)
    };
    planned(
        &mut bare,
        &Write {
            nodes: &[host],
            ..Write::default()
        },
    );
    assert_eq!(hosted_roots(&bare, m), [Some(s), Some(r), None]);
    // A node that the write does not have, where the host has no root:
    // the write is the plan's to refuse.
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[
            Some(Target::Kept),
            Some(Target::Kept),
            Some(Target::Node(7)),
        ]),
        ..top(m)
    };
    let error = bare.refused_nodes(&[host]);
    assert_eq!(error, WriteError::NoSuchNode { node: 7 });
    assert_eq!(hosted_roots(&bare, m), [Some(s), Some(r), None]);

    // A root of the write that a dropped root is: the write is the
    // plan's to refuse.
    let error = bare.refused(&Write {
        nodes: &[top(m)],
        dropped: &[r],
        ..Write::default()
    });
    assert_eq!(error, WriteError::Dropped { address: r });

    // A host that is behind keeps the bytes of its pointers, and they are
    // not followed (T3): the plan is asked, as the pages were.
    let (mut bare, m, r) = hosting();
    bare.mem.behind = vec![m];
    let host = NodeWrite {
        kv_hash: &OTHER,
        ..top(m)
    };
    planned(
        &mut bare,
        &Write {
            nodes: &[host],
            ..Write::default()
        },
    );
    assert_eq!(bare.mem.said_behind, 2);
    assert_eq!(hosted_roots(&bare, m), [Some(r), None]);
    // A host of the write that is not behind, beside one that is not of
    // the write.
    bare.mem.behind = vec![r];
    in_place(
        &mut bare,
        &Write {
            nodes: &[host],
            ..Write::default()
        },
    );
    assert_eq!(bare.mem.said_behind, 2);
}

#[test]
fn a_write_that_changes_a_length_or_a_pointer_is_planned() {
    let cases: [fn([CellAddress; 3]) -> NodeWrite<'static>; 7] = [
        // A feature of another length.
        |[_, c, _]| NodeWrite {
            feature: &[0, 0],
            ..node(Some(c), b"c")
        },
        // A value of another length.
        |[_, c, _]| NodeWrite {
            value: ValueWrite::Inline(b"a longer value"),
            ..node(Some(c), b"c")
        },
        // An aggregate of another length.
        |[m, ..]| NodeWrite {
            right: Some(LinkWrite {
                aggregate: &[0, 0],
                ..link(Target::Kept).expect("a link")
            }),
            ..top(m)
        },
        // The children the other way round, by their addresses.
        |[m, c, x]| NodeWrite {
            left: link(Target::At(x)),
            right: link(Target::At(c)),
            ..node(Some(m), b"m")
        },
        // A hosted Merk with no root, where the cell hosts none.
        |[_, c, _]| NodeWrite {
            hosted: HostedWrite::Set(&[None]),
            ..node(Some(c), b"c")
        },
        // No hosted Merk is what the cell has: this one is not planned.
        |[_, c, _]| NodeWrite {
            hosted: HostedWrite::Set(&[]),
            ..node(Some(c), b"c")
        },
        // What the cell holds.
        |[_, c, _]| node(Some(c), b"c"),
    ];
    let mut made = Vec::new();
    for case in cases {
        let (mut bare, at) = Bare::new();
        let write = Write {
            nodes: &[case(at)],
            ..Write::default()
        };
        bare.apply(&write).expect("the write is applied");
        made.push(bare.fragments.counters().in_place);
        for cell in at {
            stored(&bare, cell);
        }
    }
    assert_eq!(made, [0, 0, 0, 0, 0, 1, 1]);

    // A node that is new, and a node that is deleted.
    let (mut bare, [m, c, x]) = Bare::new();
    let host = NodeWrite {
        hosted: HostedWrite::Set(&[Some(Target::Node(1))]),
        ..node(Some(c), b"c")
    };
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[host, node(None, b"r")],
            ..Write::default()
        },
    );
    let r = report.nodes[1].address();
    assert_eq!(hosted_roots(&bare, c), [Some(r)]);
    let alone = NodeWrite {
        right: None,
        ..top(m)
    };
    planned(
        &mut bare,
        &Write {
            nodes: &[alone],
            removed: &[x],
            ..Write::default()
        },
    );
    assert!(bare.mem.view(x.page()).node(x.slot()).is_none());
}

#[test]
fn a_value_of_the_length_the_cell_has_for_it_is_put_in_place() {
    let (mut bare, [_, c, _]) = Bare::new();
    let long = [3; TreeCell::VALUE_LOCATION_LEN];
    let value = |value: ValueWrite<'static>| NodeWrite {
        value,
        ..node(Some(c), b"c")
    };
    // As long as a pointer to a value: a write that is planned.
    let nodes = [value(ValueWrite::Inline(
        &[3; TreeCell::VALUE_LOCATION_LEN],
    ))];
    planned(
        &mut bare,
        &Write {
            nodes: &nodes,
            ..Write::default()
        },
    );
    assert_eq!(stored(&bare, c).value().inline(), Some(&long[..]));

    // A value out of line takes its place, and the cell's page owns it.
    let pending = bare.log.pending(&[8; 700]);
    let nodes = [value(ValueWrite::Pending(pending))];
    in_place(
        &mut bare,
        &Write {
            nodes: &nodes,
            ..Write::default()
        },
    );
    assert_eq!(stored(&bare, c).value().pending(), Some(pending));
    assert_eq!(bare.log.pending[&pending.id()].1, Some(c.page()));
    assert!(bare.log.released.is_empty());

    // The same value again is no change. Another one releases the first.
    let from = bare.mem.shadow.records.len();
    in_place(
        &mut bare,
        &Write {
            nodes: &nodes,
            ..Write::default()
        },
    );
    assert!(records(&bare, from).is_empty());
    let next = bare.log.pending(&[9; 900]);
    let nodes = [value(ValueWrite::Pending(next))];
    in_place(
        &mut bare,
        &Write {
            nodes: &nodes,
            ..Write::default()
        },
    );
    assert_eq!(bare.log.released.len(), 1);
    assert!(!bare.log.pending.contains_key(&pending.id()));

    // A value in the cell again, of that length.
    let nodes = [value(ValueWrite::Inline(
        &[4; TreeCell::VALUE_LOCATION_LEN],
    ))];
    in_place(
        &mut bare,
        &Write {
            nodes: &nodes,
            ..Write::default()
        },
    );
    assert_eq!(bare.log.released.len(), 2);
    assert_eq!(records(&bare, from), [Rec::Value, Rec::Value]);
}

#[test]
fn a_write_that_states_a_tree_wrongly_is_refused_by_its_plan() {
    let (mut bare, [m, c, x]) = Bare::new();
    let free = address(1, 9);
    let child = |left: Target| NodeWrite {
        left: link(left),
        ..node(Some(c), b"c")
    };

    let error = bare.refused_nodes(&[node(Some(free), b"m")]);
    assert_eq!(error, WriteError::NoNode { address: free });
    let error = bare.refused_nodes(&[node(Some(c), b"other")]);
    assert_eq!(error, WriteError::KeyChanged { node: 0 });
    let error = bare.refused_nodes(&[node(Some(c), b"c"), node(Some(c), b"c")]);
    assert_eq!(error, WriteError::Twice { address: c });
    let error = bare.refused_nodes(&[child(Target::Kept)]);
    assert_eq!(error, WriteError::NothingKept { node: 0 });
    let named = NodeWrite {
        left: link(Target::Node(7)),
        ..top(m)
    };
    let error = bare.refused_nodes(&[named]);
    assert_eq!(error, WriteError::NoSuchNode { node: 7 });
    // So does a root pointer that named nothing.
    for anchored in [false, true] {
        let error = bare.refused(&Write {
            nodes: &[top(m)],
            roots: &[RootWrite {
                was: None,
                now: Some(Target::Node(7)),
                anchored,
            }],
            ..Write::default()
        });
        assert_eq!(error, WriteError::NoSuchNode { node: 7 });
    }

    // A root pointer that names a cell another pointer names.
    let error = bare.refused(&Write {
        nodes: &[top(m)],
        roots: &[root(Some(c), Target::Kept)],
        ..Write::default()
    });
    assert_eq!(error, WriteError::TwoPointers { address: Some(c) });
    let error = bare.refused(&Write {
        nodes: &[top(m)],
        roots: &[root(Some(m), Target::Kept), root(Some(m), Target::At(m))],
        ..Write::default()
    });
    assert_eq!(error, WriteError::TwoPointers { address: Some(m) });
    assert_eq!(bare.fragments.counters().in_place, 0);

    // A root pointer that names nothing any more, or names what it did
    // not name: the plan takes the write.
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[top(m)],
            roots: &[RootWrite {
                was: Some(m),
                now: None,
                anchored: false,
            }],
            ..Write::default()
        },
    );
    assert_eq!(report.roots, [None]);
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[top(m)],
            roots: &[root(None, Target::Node(0))],
            ..Write::default()
        },
    );
    assert_eq!(report.roots, [Some(m)]);
    // One that names the root it named, a node of the write that is
    // marked as the root of its fragment, is no change, by each name.
    for now in [Target::Kept, Target::At(m), Target::Node(0)] {
        let report = in_place(
            &mut bare,
            &Write {
                nodes: &[top(m)],
                roots: &[root(Some(m), now)],
                ..Write::default()
            },
        );
        assert_eq!(report.roots, [Some(m)]);
    }
    // So is one that is anchored, whatever it names: the plan leaves the
    // mark of such a root as it is.
    let anchored = RootWrite {
        was: Some(m),
        now: Some(Target::Kept),
        anchored: true,
    };
    let report = in_place(
        &mut bare,
        &Write {
            nodes: &[node(Some(x), b"x")],
            roots: &[anchored],
            ..Write::default()
        },
    );
    assert_eq!(report.roots, [Some(m)]);

    // One that is not anchored and names a root that the write does not
    // write, or a node of the write that has no mark, is the plan's: the
    // plan marks what such a pointer names.
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[node(Some(x), b"x")],
            roots: &[root(Some(m), Target::Kept)],
            ..Write::default()
        },
    );
    assert_eq!(report.roots, [Some(m)]);
    let from = bare.mem.shadow.records.len();
    let report = planned(
        &mut bare,
        &Write {
            nodes: &[node(Some(c), b"c")],
            roots: &[root(Some(c), Target::Kept)],
            ..Write::default()
        },
    );
    assert_eq!(report.roots, [Some(c)]);
    assert_eq!(records(&bare, from), [Rec::Mark]);
}

/// Makes the cell at `from` point at `to` by a left link, whatever else
/// points there: pages that no write leaves.
fn point(bare: &mut Bare, from: CellAddress, to: CellAddress) {
    let link = TreeLink {
        child: to,
        hash: &HASH,
        heights: (0, 0),
        child_key_len: 1,
        aggregate: &[0],
    };
    let pointed = bare.mem.write(from.page(), |page| {
        let mut node = page.node_mut(from.slot()).expect("the cell");
        node.set_link(Side::Left, Some(link))
    });
    pointed.expect("the page takes the link");
}

#[test]
fn cells_that_point_at_each_other_wrongly_are_left_to_the_plan() {
    let both = |m: CellAddress, c: CellAddress| {
        let below = NodeWrite {
            left: link(Target::Kept),
            ..node(Some(c), b"c")
        };
        [top(m), below]
    };

    // Two cells point at one.
    let (mut bare, [m, c, x]) = Bare::new();
    point(&mut bare, c, x);
    let error = bare.refused_nodes(&both(m, c));
    assert_eq!(error, WriteError::TwoPointers { address: Some(x) });

    // Two cells point at each other.
    let (mut bare, [m, c, _]) = Bare::new();
    point(&mut bare, c, m);
    let error = bare.refused_nodes(&both(m, c));
    assert_eq!(error, WriteError::Cycle);

    // A cell points at itself.
    let (mut bare, [m, c, _]) = Bare::new();
    point(&mut bare, c, c);
    let error = bare.refused_nodes(&both(m, c)[1..]);
    assert_eq!(error, WriteError::TwoPointers { address: Some(c) });
    assert_eq!(bare.fragments.counters().in_place, 0);
}

/// A cell: its address, its key and the sides it has a link on.
type Stated = (CellAddress, Vec<u8>, [bool; 2]);

/// Pages with a cell in each of two, and one cell of each page.
fn two_pages() -> (Bare, Vec<Stated>) {
    let (mut bare, [_, c, _]) = Bare::new();
    let mut above = (c, b"c".to_vec());
    for round in 0u8.. {
        if bare.mem.frames.len() > 1 {
            break;
        }
        let key = [b'd', round];
        let parent = NodeWrite {
            left: link(Target::Node(1)),
            ..node(Some(above.0), &above.1)
        };
        let child = NodeWrite {
            value: ValueWrite::Inline(&[round; 1200]),
            ..node(None, &key)
        };
        let report = bare.apply(&Write {
            nodes: &[parent, child],
            ..Write::default()
        });
        let report = report.expect("the write is applied");
        above = (report.nodes[1].address(), key.to_vec());
    }
    let cells = bare.mem.frames.keys().map(|id| {
        let view = bare.mem.view(*id);
        let node = view.nodes().next().expect("a page with a cell");
        let links = Side::BOTH.map(|side| node.link(side).is_some());
        (node.address(), node.key().to_vec(), links)
    });
    let cells = cells.collect();
    (bare, cells)
}

#[test]
fn a_failure_of_the_pages_is_passed_on_from_a_write_in_place() {
    let (bare, cells) = two_pages();
    let nodes: Vec<NodeWrite<'_>> = cells
        .iter()
        .map(|(at, key, links)| NodeWrite {
            kv_hash: &OTHER,
            left: links[0].then(|| link(Target::Kept)).flatten(),
            right: links[1].then(|| link(Target::Kept)).flatten(),
            ..node(Some(*at), key)
        })
        .collect();
    let write = Write {
        nodes: &nodes,
        ..Write::default()
    };
    let [first, second] = [cells[0].0.page(), cells[1].0.page()];
    assert!(first < second);
    let mut outcomes = Vec::new();
    for writes in 0..3 {
        let mut closing = Bare {
            mem: bare.mem.clone(),
            log: bare.log.clone(),
            fragments: bare.fragments.clone(),
        };
        closing.mem.writes_left = Some(writes);
        let made = closing.fragments.counters().in_place;
        let result = closing.apply(&write);
        if let Err(error) = &result {
            assert_eq!(error.to_string(), "pages: the pages are closed");
        }
        // The pages are changed in their order, each in one step.
        let changed =
            [first, second].map(|page| closing.mem.frames[&page] != bare.mem.frames[&page]);
        let made = closing.fragments.counters().in_place - made;
        outcomes.push((result.is_ok(), changed, made));
    }
    assert_eq!(
        outcomes,
        [
            (false, [false, false], 0),
            (false, [true, false], 0),
            (true, [true, true], 1),
        ]
    );

    // A page that is not there fails the read, before any change.
    let (mut bare, _) = Bare::new();
    let error = bare.apply(&Write {
        nodes: &[node(Some(address(7, 1)), b"m")],
        ..Write::default()
    });
    let error = error.expect_err("the page is not there");
    assert!(matches!(error, FragmentError::Pages(_)), "{error}");
    assert!(bare.mem.shadow.records.len() == 3 + 1);
}
