//! What a marker says, and what reads as one.

use std::{ffi::OsStr, path::PathBuf};

use super::{pin_mark_id, pin_mark_name, stand_mark_name, Mark};

fn mark(through: &[u64], target: &str) -> Mark {
    Mark {
        held: true,
        pin: 12,
        through: through.to_vec(),
        target: PathBuf::from(target),
    }
}

#[test]
fn a_marker_reads_as_what_it_was_made_with() {
    let marks = [
        mark(&[], "/checkpoint"),
        mark(&[5], "relative/dir"),
        mark(&[u64::MAX, 9, 1], "/a name\nof two lines, with spaces"),
        Mark {
            pin: u64::MAX,
            ..mark(&[3], "/")
        },
    ];
    for mark in marks {
        let bytes = mark.encode();
        assert_eq!(bytes[0], b'H');
        assert_eq!(Mark::decode(&bytes), Some(mark.clone()));
        // The release writes one byte, the first, and nothing else of
        // the marker changes with it.
        let mut released = bytes.clone();
        released[0] = b'R';
        let said = Mark {
            held: false,
            ..mark.clone()
        };
        assert_eq!(said.encode(), released);
        assert_eq!(Mark::decode(&released), Some(said));
    }
    // It is text that whoever finds the file can read.
    let text = String::from_utf8(mark(&[5, 9], "/checkpoint").encode()).expect("text");
    assert!(text.starts_with("H is H while the pin is held and R once it is released."));
    assert!(
        text.ends_with("\npin 12\nthrough 5 9\nfor /checkpoint\n"),
        "{text}"
    );
}

#[test]
fn bytes_that_are_no_marker_read_as_none() {
    let bytes = mark(&[5, 9], "/checkpoint").encode();
    // Cut anywhere, it is none.
    for len in 0..bytes.len() {
        assert_eq!(Mark::decode(&bytes[..len]), None, "{len} bytes");
    }
    // Another byte in front, and a byte behind the end.
    for first in [b'h', b'X', 0, b' '] {
        let mut other = bytes.clone();
        other[0] = first;
        assert_eq!(Mark::decode(&other), None, "{first}");
    }
    let mut longer = bytes.clone();
    longer.push(b'x');
    assert_eq!(Mark::decode(&longer), None);

    // Numbers that are not written as a marker writes them, and a pin
    // that is none.
    let with = |from: &str, to: &str| {
        let text = String::from_utf8(bytes.clone()).expect("text");
        assert!(text.contains(from), "{from}");
        Mark::decode(text.replacen(from, to, 1).as_bytes())
    };
    assert!(with("pin 12\n", "pin 13\n").is_some());
    for to in [
        "pin 0\n",
        "pin 012\n",
        "pin +12\n",
        "pin 12 \n",
        "pin \n",
        "pin 18446744073709551616\n",
        "Pin 12\n",
    ] {
        assert_eq!(with("pin 12\n", to), None, "{to:?}");
    }
    for to in [
        "through 5  9\n",
        "through 5 9 \n",
        "through5 9\n",
        "through 05 9\n",
        "through 5 x\n",
    ] {
        assert_eq!(with("through 5 9\n", to), None, "{to:?}");
    }
    assert_eq!(with("\nfor /", "\nat /"), None);
    assert_eq!(
        with("through 5 9\n", "through\n").map(|mark| mark.through),
        Some(Vec::new())
    );
}

#[test]
fn the_names_of_markers_are_read_back_as_they_are_written() {
    for id in [1, 9, 10, 4_294_967_297, u64::MAX] {
        assert_eq!(pin_mark_id(OsStr::new(&pin_mark_name(id))), Some(id));
    }
    for name in [
        "0.mark",
        "01.mark",
        "1.Mark",
        "1.mark.tmp",
        ".mark",
        "x.mark",
        "1",
    ] {
        assert_eq!(pin_mark_id(OsStr::new(name)), None, "{name}");
    }
    assert_eq!(stand_mark_name(1), "01.mark");
    assert_eq!(stand_mark_name(12), "12.mark");
    assert_eq!(stand_mark_name(123), "123.mark");
}
