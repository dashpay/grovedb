//! The markers of the pins that checkpoints stand on.
//!
//! ```text
//! <store>/pins/12.mark          the marker of the store's pin 12
//! <checkpoint>/stands/01.mark   the same file, under its second name
//! <store>/pins/12.stand/        while the checkpoint is being made: the
//!                               directory that becomes its `stands`
//! ```
//!
//! The store of a checkpoint shares page files with the store it was made
//! of, and that store keeps a pin for it. Whoever removes a checkpoint
//! removes a directory and tells nobody. So the pin has a marker: one
//! file with two names, one in each directory. The store that holds the
//! pin counts the names, and the checkpoint opens only with a marker that
//! says that the pin is held.
//!
//! A marker is no file of the format: like the lock file and the marker
//! of a making it has no header, and no manifest lists it.
//!
//! # Rules
//!
//! - **MR1. A marker says in its first byte whether its pin is held or
//!   released, and in the bytes behind it which pin it is the marker of.**
//!   Those are written once, when it is made: the pin's id, the pins that
//!   the store which holds the pin stands on itself, and the directory
//!   the checkpoint was made in, which is a hint for whoever reads the
//!   file and is never read back. The first byte is written a second
//!   time, at the release: one byte, so that the write cannot tear.
//! - **MR2. The marker and its name in the store are durable before the
//!   record of its pin, and the checkpoint is given the names of its
//!   markers by one rename, which is the last thing that its making
//!   makes.** The names are made in a directory of the store that makes
//!   the checkpoint, beside the markers of its pins: the second name of
//!   the pin's marker, and for a checkpoint of a checkpoint one name more
//!   of each marker that the store stands on itself. The rename gives
//!   that directory its name in the checkpoint. So a pin of a checkpoint
//!   that a crash keeps has its marker, and what a crash leaves of a
//!   making before the rename is a directory that does not open and
//!   holds no name of a marker, of this store's or of a store's behind
//!   it. The names that were made lie in the store that made them. A
//!   making that fails before the rename removes them; what a crash or
//!   a removal that failed leaves of them, the next open of that store
//!   removes, and its look releases the pin. A making that fails behind
//!   the rename, at a sync of the two directories, has given the
//!   checkpoint its names: the pin stands, and a crash keeps the rename
//!   or undoes it whole.
//! - **MR3. Whoever uses a marker holds a guard on it.** The making holds
//!   it alone from the marker's first byte until the checkpoint has its
//!   names.
//!   The store of a checkpoint holds a shared guard on every marker it
//!   stands on for as long as it is open, also once its directory was
//!   removed under it. A release holds it alone.
//! - **MR4. The store looks at the markers of its pins by itself:** when
//!   it is opened, before it makes a checkpoint, behind each hand-over of
//!   a write-back and before it gives space back
//!   ([`Store::give_back`]). A look counts the names of each marker. With
//!   two or more a checkpoint has it, or names that a making made lie
//!   in the store (MR2): of a checkpoint that is being made, or of one
//!   whose making failed before the rename and could not remove them,
//!   which count until the store is opened again. With one it asks for
//!   the marker's
//!   guard alone: where that is refused, a checkpoint is open that has no
//!   directory any more, or one is being made, and the look leaves the
//!   pin. Where it is given, no checkpoint is there and none can come to
//!   be: a name is made from a name, and the one name is the store's.
//! - **MR5. A release writes into the marker that the pin is released
//!   and makes that durable before the record of the release is
//!   appended** (P6 holds from there). The name of the marker is removed
//!   last. So a directory that a crash brings back behind a release has a
//!   marker that says released, and does not open. What its markers say
//!   a store reads when it is opened: a pin whose marker says released is
//!   released there, whatever names the marker has.
//! - **MR6. The store of a checkpoint opens only where its markers hold
//!   its pins.** Its manifest names the pin of the store it was made of.
//!   The first marker has to be there, say held and name that pin. It
//!   names the pins behind it, those that the store it was made of stands
//!   on, and for each of them the next marker has to be there, say held,
//!   name that pin and name the same pins behind it. And the directory
//!   of its markers has to hold those and no other: two markers that
//!   were changed for one another are found out by that, whatever ids
//!   their pins have. Each is refused by name ([`Error::NotHeld`]).
//! - **MR7. A pin without a marker is its caller's**
//!   ([`Store::pin_epoch`]): no look releases it. A pin with a marker is
//!   released by a look alone, and [`Store::release_pin`] refuses it. A
//!   marker that no pin has is removed when the store is opened. A pin
//!   whose marker lost its name in the store is released by nothing: the
//!   list of the pins shows it as one without a marker
//!   ([`Store::epoch_pins`]).

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use lignin_io::{EntryKind, Vfs, VfsFile, VfsLock};

use super::{
    error::Error,
    files::io,
    rules::{Rule, Rules},
    store::Store,
};

/// The directory of the markers of a store's own pins.
pub const PINS_DIR: &str = "pins";
/// The directory of the markers that the store of a checkpoint stands on.
pub const STANDS_DIR: &str = "stands";

const HELD: u8 = b'H';
const RELEASED: u8 = b'R';

/// What a marker holds behind its first byte and before the lines of its
/// pin.
const LINE: &[u8] = b" is H while the pin is held and R once it is released. LigninDB: the marker \
                      of a pin that the store of a checkpoint stands on.\n";

/// The most bytes that are read of a file as a marker.
const MOST: u64 = 1 << 16;

/// Why a marker is not what an open needs: it is not there.
pub const MISSING: &str = "it is not there";
/// The marker says that its pin is released.
pub const SAYS_RELEASED: &str = "it says that the pin is released";
/// The file is no marker.
pub const NO_MARKER: &str = "it does not read as a marker";
/// The marker is that of another pin.
pub const OTHER_PIN: &str = "it is the marker of another pin";
/// The marker names other pins behind it than the first marker does.
pub const OTHER_PINS_BEHIND: &str =
    "it names other pins behind it than the first marker says it has";
/// The marker is one more than the first marker says there are.
pub const ONE_MORE: &str = "the first marker says of no pin that it is behind it";

/// Why a call is not ready while the guard of a marker is not given.
pub(crate) const MARK_LOCKED: &str =
    "a marker is locked: its checkpoint is being made, or its pin is being released";

/// The name of the marker of the pin `id` in the store that holds it.
pub fn pin_mark_name(id: u64) -> String {
    format!("{id}.mark")
}

/// The id of the pin whose marker has this name, or `None` for a name
/// that no marker has.
pub fn pin_mark_id(name: &OsStr) -> Option<u64> {
    number(name.to_str()?.strip_suffix(".mark")?.as_bytes())
}

/// The name of the marker `n` that a checkpoint stands on, from 1.
pub fn stand_mark_name(n: usize) -> String {
    format!("{n:02}.mark")
}

/// The name of the directory in which the store that holds the pin `id`
/// makes the names of the markers of the checkpoint that stands on it.
pub fn pin_stand_name(id: u64) -> String {
    format!("{id}.stand")
}

/// The id of the pin whose directory of names has this name, or `None`
/// for a name that no such directory has.
pub fn pin_stand_id(name: &OsStr) -> Option<u64> {
    number(name.to_str()?.strip_suffix(".stand")?.as_bytes())
}

/// The path of the marker of the pin `id` of the store at `dir`.
pub(crate) fn pin_mark(dir: &Path, id: u64) -> PathBuf {
    dir.join(PINS_DIR).join(pin_mark_name(id))
}

/// The path of the marker `n` that the store at `dir` stands on.
pub(crate) fn stand_mark(dir: &Path, n: usize) -> PathBuf {
    dir.join(STANDS_DIR).join(stand_mark_name(n))
}

/// A number as a marker writes it: digits, none in front that is zero.
fn number(digits: &[u8]) -> Option<u64> {
    let plain = !digits.is_empty()
        && digits.len() <= 20
        && digits[0] != b'0'
        && digits.iter().all(u8::is_ascii_digit);
    plain
        .then(|| std::str::from_utf8(digits).ok()?.parse().ok())
        .flatten()
}

/// What a marker says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mark {
    /// Whether it says that the pin is held: else, that it is released.
    pub(crate) held: bool,
    /// The id of the pin, in the store that holds it.
    pub(crate) pin: u64,
    /// The pins that this store stands on itself, the nearest first: the
    /// pins behind this one for a checkpoint that stands on it.
    pub(crate) through: Vec<u64>,
    /// The directory the checkpoint was made in. A hint: nothing rests on
    /// it.
    pub(crate) target: PathBuf,
}

impl Mark {
    /// The bytes of the marker.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = vec![if self.held { HELD } else { RELEASED }];
        out.extend_from_slice(LINE);
        out.extend_from_slice(format!("pin {}\nthrough", self.pin).as_bytes());
        for id in &self.through {
            out.extend_from_slice(format!(" {id}").as_bytes());
        }
        out.extend_from_slice(b"\nfor ");
        out.extend_from_slice(self.target.as_os_str().as_encoded_bytes());
        out.push(b'\n');
        out
    }

    /// Reads the bytes of a marker, or `None` for bytes that are none.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let (word, rest) = bytes.split_first()?;
        let held = match *word {
            HELD => true,
            RELEASED => false,
            _ => return None,
        };
        let rest = rest.strip_prefix(LINE)?;
        let line = |rest: &'_ [u8]| -> Option<(Vec<u8>, usize)> {
            let end = rest.iter().position(|byte| *byte == b'\n')?;
            Some((rest[..end].to_vec(), end + 1))
        };
        let (pin, read) = line(rest)?;
        let rest = &rest[read..];
        let pin = number(pin.strip_prefix(b"pin ")?)?;
        let (through, read) = line(rest)?;
        let rest = &rest[read..];
        let mut ids = through.strip_prefix(b"through")?;
        let mut through = Vec::new();
        while let Some(behind) = ids.strip_prefix(b" ") {
            let end = (behind.iter().position(|byte| *byte == b' ')).unwrap_or(behind.len());
            through.push(number(&behind[..end])?);
            ids = &behind[end..];
        }
        if !ids.is_empty() {
            return None;
        }
        let target = rest.strip_prefix(b"for ")?.strip_suffix(b"\n")?;
        // The hint is read back as bytes of a path only where they are
        // text: it is shown and nothing else.
        let target = PathBuf::from(String::from_utf8_lossy(target).into_owned());
        Some(Self {
            held,
            pin,
            through,
            target,
        })
    }
}

/// The lock file of a guard as a file, which every guard of a file layer
/// with markers gives.
fn file_of(guard: &dyn VfsLock) -> Result<&dyn VfsFile, Error> {
    guard
        .file()
        .ok_or_else(|| io("reading a marker through its guard")(ErrorKind::Unsupported.into()))
}

/// Reads the marker that `guard` is on, or `None` for a file that does
/// not read as one.
pub(crate) fn read(guard: &dyn VfsLock) -> Result<Option<Mark>, Error> {
    let file = file_of(guard)?;
    let len = file
        .len()
        .map_err(io("asking for the length of a marker"))?;
    if len == 0 || len > MOST {
        return Ok(None);
    }
    let mut bytes = vec![0; len as usize];
    (file.read_exact_at(&mut bytes, 0)).map_err(io("reading a marker"))?;
    Ok(Mark::decode(&bytes))
}

/// Makes the marker of `mark`'s pin in the store at `dir`: the file with
/// what it says and its name are durable when this returns (MR2), and the
/// guard that is answered is alone on it (MR3). `named` says that the
/// directory of the markers has a durable name already.
pub(crate) fn make(
    vfs: &dyn Vfs,
    dir: &Path,
    mark: &Mark,
    named: bool,
    rules: Rules,
) -> Result<Box<dyn VfsLock>, Error> {
    // The defect, where the rule is out: neither the marker nor its name
    // is made durable here.
    let durable = rules.holds(Rule::MarkerFirst);
    let pins = dir.join(PINS_DIR);
    match vfs.create_dir(&pins) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io("making the directory of the markers")(error)),
    }
    if !named {
        (vfs.sync_dir(dir)).map_err(io("syncing the name of the directory of the markers"))?;
    }
    let path = pins.join(pin_mark_name(mark.pin));
    let guard = vfs.lock(&path).map_err(|error| match error.kind() {
        ErrorKind::WouldBlock => Error::NotReady { why: MARK_LOCKED },
        _ => io("making the marker of a pin")(error),
    })?;
    let bytes = mark.encode();
    let written = file_of(&*guard).and_then(|file| {
        (file.write_at(&bytes, 0))
            .and_then(|()| file.set_len(bytes.len() as u64))
            .and_then(|()| match durable {
                true => file.sync_all(),
                false => Ok(()),
            })
            .map_err(io("writing the marker of a pin"))
    });
    let made = written.and_then(|()| match durable {
        true => vfs
            .sync_dir(&pins)
            .map_err(io("syncing the name of a marker")),
        false => Ok(()),
    });
    match made {
        Ok(()) => Ok(guard),
        Err(error) => {
            // No pin has it, and none will: the next open would remove it.
            let _ = vfs.remove_file(&path);
            Err(error)
        }
    }
}

/// What the store of a checkpoint stands on.
#[derive(Debug, Default)]
pub(crate) struct Stands {
    /// The guards of its markers, which it holds for as long as it is
    /// open.
    pub(crate) guards: Vec<Box<dyn VfsLock>>,
    /// The pins, the nearest first.
    pub(crate) pins: Vec<u64>,
}

/// A marker that is held: its guard, and what it says.
type Held = (Box<dyn VfsLock>, Mark);

/// Takes the markers that the store at `dir` stands on, which `nearest`
/// says it does: the pin that its manifest names (MR6).
pub(crate) fn stand(
    vfs: &dyn Vfs,
    dir: &Path,
    nearest: Option<u64>,
    rules: Rules,
) -> Result<Stands, Error> {
    let Some(nearest) = nearest else {
        return Ok(Stands::default());
    };
    let hold = |n: usize| -> Result<Held, Error> {
        let not_held = |why| Error::NotHeld { marker: n, why };
        let guard = (vfs.lock_shared_existing(&stand_mark(dir, n))).map_err(|error| match error
            .kind()
        {
            ErrorKind::NotFound => not_held(MISSING),
            ErrorKind::WouldBlock => Error::NotReady { why: MARK_LOCKED },
            _ => io("taking the guard of a marker")(error),
        })?;
        let mark = read(&*guard)?.ok_or(not_held(NO_MARKER))?;
        if !mark.held && rules.holds(Rule::MarkersHold) {
            return Err(not_held(SAYS_RELEASED));
        }
        Ok((guard, mark))
    };
    let (guard, first) = hold(1)?;
    if first.pin != nearest {
        return Err(Error::NotHeld {
            marker: 1,
            why: OTHER_PIN,
        });
    }
    let mut guards = vec![guard];
    let mut pins = vec![nearest];
    for (at, pin) in first.through.iter().enumerate() {
        let n = at + 2;
        let (guard, mark) = hold(n)?;
        if mark.pin != *pin {
            return Err(Error::NotHeld {
                marker: n,
                why: OTHER_PIN,
            });
        }
        if mark.through != first.through[at + 1..] {
            return Err(Error::NotHeld {
                marker: n,
                why: OTHER_PINS_BEHIND,
            });
        }
        guards.push(guard);
        pins.push(*pin);
    }
    // Those, and no other.
    let listed = (vfs.read_dir(&dir.join(STANDS_DIR)))
        .map_err(io("listing the markers that a checkpoint stands on"))?;
    let known = |name: &OsStr| (1..=pins.len()).any(|n| name == OsStr::new(&stand_mark_name(n)));
    if listed.iter().any(|entry| !known(&entry.name)) {
        return Err(Error::NotHeld {
            marker: pins.len() + 1,
            why: ONE_MORE,
        });
    }
    Ok(Stands { guards, pins })
}

/// Removes the directory `made` of names that the making of a checkpoint
/// left in its store, with the names in it. One that is not there is
/// removed already.
fn clear_stand(vfs: &dyn Vfs, made: &Path) -> std::io::Result<()> {
    let entries = match vfs.read_dir(made) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        vfs.remove_file(&made.join(&entry.name))?;
    }
    vfs.remove_dir(made)
}

/// Gives the markers of the checkpoint at `to` their names, which is the
/// last step of its making (MR2). The names are made in a directory of
/// the store at `from`: of the markers that the store stands on itself,
/// `behind` of them, and of the marker of the pin `pin` that it made for
/// the checkpoint. One rename then gives that directory its name in the
/// checkpoint, and the names are durable when this returns.
///
/// Where it fails before the rename, the checkpoint has no name of a
/// marker, and what was made of the names is removed; what cannot be
/// removed stays in the store until its next open.
pub(crate) fn name_in(
    vfs: &dyn Vfs,
    from: &Path,
    pin: u64,
    behind: usize,
    to: &Path,
) -> Result<(), Error> {
    let made = from.join(PINS_DIR).join(pin_stand_name(pin));
    let moved = (|| {
        (vfs.create_dir(&made)).map_err(io("making the directory of a checkpoint's markers"))?;
        for n in 1..=behind {
            (vfs.hard_link(&stand_mark(from, n), &made.join(stand_mark_name(n + 1))))
                .map_err(io("giving a marker its name for a checkpoint"))?;
        }
        (vfs.hard_link(&pin_mark(from, pin), &made.join(stand_mark_name(1))))
            .map_err(io("giving the marker of a pin its second name"))?;
        // A rename makes nothing durable in the directory it moves.
        (vfs.sync_dir(&made)).map_err(io("syncing the names of a checkpoint's markers"))?;
        (vfs.rename(&made, &to.join(STANDS_DIR)))
            .map_err(io("giving a checkpoint the names of its markers"))
    })();
    if let Err(error) = moved {
        let _ = clear_stand(vfs, &made);
        return Err(error);
    }
    (vfs.sync_dir(to))
        .and_then(|()| vfs.sync_dir(&from.join(PINS_DIR)))
        .map_err(io("syncing the names of a checkpoint's markers"))
}

/// What a look at the markers did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Looked {
    /// The pins it released: those whose checkpoint is gone.
    pub released: u64,
    /// The pins of checkpoints that stand behind it.
    pub standing: u64,
}

impl Store {
    /// Reads the markers that the directory of the store holds, once,
    /// when it is opened (MR7): the names that the making of a checkpoint
    /// left are removed (MR2), a marker that no pin has is removed, and
    /// each pin that has one is known as a checkpoint's from here on.
    /// Answered are the pins whose markers say that they are released
    /// (MR5).
    pub(super) fn survey_marks(&self) -> Result<Vec<u64>, Error> {
        let (vfs, dir) = (&*self.core.vfs, &self.core.dir);
        let pins = dir.join(PINS_DIR);
        let entries = match vfs.read_dir(&pins) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io("listing the markers of a store")(error)),
        };
        let standing: Vec<u64> = self.state().ledger.pins().collect();
        let mut marked = BTreeMap::new();
        let mut said_released = Vec::new();
        for entry in entries {
            let path = pins.join(&entry.name);
            // The names of a checkpoint whose making did not end (MR2):
            // no checkpoint has them, and no making of this store is
            // under way while it is opened.
            if entry.kind == EntryKind::Dir && pin_stand_id(&entry.name).is_some() {
                (clear_stand(vfs, &path)).map_err(io(
                    "removing the names that the making of a checkpoint left",
                ))?;
                continue;
            }
            let Some(id) = (pin_mark_id(&entry.name)).filter(|_| entry.kind == EntryKind::File)
            else {
                continue;
            };
            if !standing.contains(&id) {
                (vfs.remove_file(&path)).map_err(io("removing a marker that no pin has"))?;
                continue;
            }
            // What it says is read beside whoever holds it: an open
            // checkpoint does. One that is held alone is read by nobody
            // else, and is a checkpoint's all the same.
            let mark = match vfs.lock_shared_existing(&path) {
                Ok(guard) => read(&*guard)?.filter(|mark| mark.pin == id),
                Err(error) if error.kind() == ErrorKind::WouldBlock => None,
                Err(error) => return Err(io("taking the guard of a marker")(error)),
            };
            if mark.as_ref().is_some_and(|mark| !mark.held) {
                said_released.push(id);
            }
            marked.insert(id, mark.map(|mark| mark.target).unwrap_or_default());
        }
        self.state().marked = marked;
        Ok(said_released)
    }

    /// Looks at the markers of the store's pins (MR4), and releases each
    /// pin whose checkpoint is gone (MR5). Whoever calls has the turn.
    /// `said_released` are the pins whose markers said that they are
    /// released when the store was opened: their names are not counted.
    ///
    /// A pin is left where its marker has a second name and says held,
    /// where the marker's guard is not given, and where the file is not
    /// its marker. What goes wrong with a release is answered as
    /// [`Store::release_pin`] answers it, and the pins behind it in the
    /// look stay as they are.
    pub(super) fn look(&self, said_released: &[u64]) -> Result<Looked, Error> {
        let (vfs, dir) = (&*self.core.vfs, &self.core.dir);
        let rules = self.options().rules;
        let ids: Vec<u64> = {
            let state = self.state();
            let standing: Vec<u64> = state.ledger.pins().collect();
            (state.marked.keys().copied())
                .filter(|id| standing.contains(id))
                .collect()
        };
        let mut looked = Looked::default();
        for id in ids {
            let path = pin_mark(dir, id);
            let gone = |store: &Self| {
                // The store's name of it is gone: the pin has no marker
                // any more, and no look releases it (MR7).
                store.state().marked.remove(&id);
            };
            match vfs.links(&path) {
                Ok(1) => {}
                Ok(_) if said_released.contains(&id) => {}
                // The defect, where the rule is out: the names are not
                // counted.
                Ok(_) if !rules.holds(Rule::OneName) => {}
                Ok(_) => {
                    looked.standing += 1;
                    continue;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    gone(self);
                    continue;
                }
                Err(error) => return Err(io("counting the names of a marker")(error)),
            }
            let guard = match vfs.lock_existing(&path) {
                Ok(guard) => guard,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && !rules.holds(Rule::GuardAsked) =>
                {
                    // The defect, where the rule is out: the pin is
                    // released beside whoever holds its marker.
                    self.release_with_turn(id)?;
                    self.state().marked.remove(&id);
                    let _ = vfs.remove_file(&path);
                    looked.released += 1;
                    continue;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    looked.standing += 1;
                    continue;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    gone(self);
                    continue;
                }
                Err(error) => return Err(io("taking the guard of a marker")(error)),
            };
            let names = guard
                .links()
                .map_err(io("counting the names of a marker"))?;
            let mark = read(&*guard)?.filter(|mark| mark.pin == id);
            // With one name nobody has it. With more, only what the
            // marker itself says releases the pin.
            let one = names == 1 || !rules.holds(Rule::OneName);
            if !mark.is_some_and(|mark| one || !mark.held) {
                looked.standing += 1;
                continue;
            }
            // The word, durable, before the record (MR5). It is written
            // where it stands already too: whether it is durable there is
            // not known.
            if rules.holds(Rule::ReleasedFirst) {
                let file = file_of(&*guard)?;
                (file.write_at(&[RELEASED], 0))
                    .and_then(|()| file.sync_all())
                    .map_err(io("writing into a marker that its pin is released"))?;
            }
            self.release_with_turn(id)?;
            self.state().marked.remove(&id);
            let _ = vfs.remove_file(&path);
            drop(guard);
            looked.released += 1;
        }
        Ok(looked)
    }

    /// A look where the turn is free, for whoever does not answer for it:
    /// behind a hand-over. What it could not do the next look does.
    pub(super) fn look_in_passing(&self) {
        if self.ended().is_some() || self.state().marked.is_empty() {
            return;
        }
        if let Ok(_turn) = self.turn.try_lock()
            && self.settle(true).is_ok()
        {
            let _ = self.look(&[]);
        }
    }
}

#[cfg(test)]
mod tests;
