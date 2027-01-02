//! What a commit of the new store costs where it turns the log, beside
//! one that does not, for a counter of instructions.
//!
//! The measurement of LigninDB task PERF-12-U4.
//!
//! ```text
//! v2_commit_turn KIND DIR COMMITS PADDING CONTROL ACK
//! ```
//!
//! A store is made in `DIR` and taken through `COMMITS` rounds of a cut
//! of the log and one commit, of a group with no page and `PADDING` bytes
//! of a row. The counter runs while the commit is made and at no other
//! time. The run is started as
//! `perf stat -e instructions:u --delay=-1 --control=fifo:CONTROL,ACK`,
//! and it switches the counter on before the call and off behind it,
//! through the two pipes.
//!
//! The kinds:
//!
//! - `plain`: a file of the log is never full. The commit is the one
//!   append of its group.
//! - `turns`: a file is full at its first group. The cut leaves a file
//!   ready, and the commit appends its group and turns the log behind
//!   it, by the append of that file's start record.
//! - `none`: nothing is done between the two switches: what the
//!   switching itself counts as, which is in the other two as well.
//!
//! It prints the bytes by which the files of the log grew in a round. In
//! `turns` those are the group and the start record, which the commit
//! appends, and the header of the file that the cut made.

use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::Path,
    sync::Arc,
};

use lignin_format::{
    v2::{
        file::FileHeader,
        log::{GroupWriter, FIRST_ITEM_OFFSET},
        long_page, Column, Counter, Generation, Identity, Row,
    },
    CommitVersion,
};
use lignin_io::StdVfs;
use lignin_store::v2::{First, Load, Options, Places, Store};

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// The group of the commit `raw`, with `padding` bytes of a row of the
/// flat tree.
fn group(raw: u64, padding: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let version = CommitVersion::new(raw).expect("a version");
    let counter = Counter::at(Identity::new(4_096 + raw * 8).expect("an identity"));
    let mut writer = GroupWriter::new(version, counter, &mut bytes);
    if padding > 0 {
        let row = Row::Record {
            column: Column::Aux,
            prefix: &[8; 32],
            generation: Generation::new(4).expect("a generation"),
            key: b"padding",
        };
        let key = row.key().expect("a key");
        (writer.flat_put(&key, &vec![0xA5; padding])).expect("a row");
    }
    writer.finish().expect("a group");
    bytes
}

/// The switch of the counter that runs outside.
struct Switch {
    control: File,
    ack: BufReader<File>,
}

impl Switch {
    fn open(control: &str, ack: &str) -> Result<Self, Failure> {
        // For reading and writing, so that neither open waits for the
        // other end.
        let both = |path: &str| OpenOptions::new().read(true).write(true).open(path);
        Ok(Self {
            control: both(control)?,
            ack: BufReader::new(both(ack)?),
        })
    }

    fn say(&mut self, command: &str) -> Result<(), Failure> {
        writeln!(self.control, "{command}")?;
        let mut line = String::new();
        self.ack.read_line(&mut line)?;
        // Each answer comes with the terminator of a C string.
        match line.trim_matches(|c: char| c.is_whitespace() || c == '\0') {
            "ack" => Ok(()),
            other => Err(format!("the counter answered {other:?} to {command}").into()),
        }
    }
}

/// The bytes of the files of the log of the store at `dir`.
fn log_bytes(dir: &Path) -> Result<u64, Failure> {
    let mut bytes = 0;
    for entry in std::fs::read_dir(dir.join("log"))? {
        bytes += entry?.metadata()?.len();
    }
    Ok(bytes)
}

fn main() -> Result<(), Failure> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [kind, dir, commits, padding, control, ack] = arguments.as_slice() else {
        return Err("usage: v2_commit_turn KIND DIR COMMITS PADDING CONTROL ACK".into());
    };
    let (commits, padding): (u64, usize) = (commits.parse()?, padding.parse()?);
    let log_file_bytes = match kind.as_str() {
        "turns" => 1,
        "plain" | "none" => u64::MAX,
        other => return Err(format!("`{other}` is no kind").into()),
    };
    let dir = Path::new(dir);
    let options = Options {
        log_file_bytes,
        ..Options::default()
    };
    let mut making = Store::make(Arc::new(StdVfs), dir, options)?;
    for _ in 0..4 {
        let number = making.number()?;
        let place = making.place()?;
        let image = long_page(number, &number.get().to_le_bytes(), place)?;
        making.write(number, place, &image)?;
    }
    let first = First {
        covers: CommitVersion::EMPTY,
        counter: Counter::NONE,
        flat_root: None,
    };
    let store = making.finish(first)?;
    let groups: Vec<Vec<u8>> = (1..=commits + 1).map(|raw| group(raw, padding)).collect();
    // A round that is not counted: the first cut of a session makes the
    // file to turn to, as every cut behind a turn does.
    store.cut_log()?;
    store.commit(&groups[0], None)?;
    let before = log_bytes(dir)?;
    let mut switch = Switch::open(control, ack)?;
    for group in &groups[1..] {
        store.cut_log()?;
        switch.say("enable")?;
        if kind != "none" {
            store.commit(group, None)?;
        }
        switch.say("disable")?;
    }
    let grew = log_bytes(dir)? - before;
    println!(
        "{kind}: {commits} rounds; the files of the log grew {:.1} bytes a round; a group {} \
         bytes, a start record {} bytes, a file header {} bytes; {} commits found no file ready",
        grew as f64 / commits as f64,
        groups[1].len(),
        FIRST_ITEM_OFFSET - FileHeader::ENCODED_LEN as u64,
        FileHeader::ENCODED_LEN,
        store.stats().no_file_ready
    );
    Ok(())
}
