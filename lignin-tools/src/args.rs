//! The arguments of the command line, parsed by hand.

use std::{ffi::OsString, path::PathBuf, time::Duration};

use lignin_format::PageId;
use lignindb::txn::Subtree;

use crate::ToolError;

/// What `lignin help`, and an argument that is no subcommand, print.
pub const USAGE: &str = "\
usage: lignin SUBCOMMAND DIR [OPTIONS]

  manifest  DIR                      the manifest: format, page size, live files, table checkpoint
  segments  DIR [--blocks]           each segment the manifest names; --blocks lists every block
  pages     DIR [PAGE...] [--cells]  pages of the latest version, every page with none named;
                                     --cells lists the cells and entries of each
  directory DIR                      every entry of the subtree directory
  verify    DIR [--no-hashes] [--beside-background]
                                     the physical invariant checker; every stored hash is made
                                     again by Merk's rules unless --no-hashes. The check runs on
                                     the still store at the close, or with --beside-background
                                     beside the background work of the open, as a node runs it;
                                     reclaiming waits while a check runs
  stats     DIR                      every count of the engine after an open
  compact   DIR [--timeout SECS]     reclaim and clean until a whole pass of the cleaner moves
                                     nothing (at most 600 s unless given)
  dump      DIR (SUBTREE | --all) FILE
                                     a subtree with every subtree below it, or every subtree, to FILE
  load      DIR FILE                 a dump, into a database that has none of its subtrees
  migrate   SOURCE TARGET [--batch MIB] [--progress SECS] [--unreachable refuse|leave|carry]
            [--memory-limit MIB] [--trial-page-store]
                                     a RocksDB GroveDB in SOURCE (the directory of a stopped node,
                                     or a checkpoint) into a new LigninDB database at TARGET. The
                                     source is read and never written. The work is done in the
                                     directory TARGET.migrating, whose database is given the name
                                     TARGET once every record it carries was compared and the
                                     store verified; run again to go on after a stop. The
                                     directory that TARGET is to be in has to be there, and
                                     nothing else is to open TARGET.migrating meanwhile.
                                     --batch is about how much one commit of the load
                                     holds in memory (160 MiB unless given: about 1.5 KB with
                                     its key and value for each node, the same with three
                                     times its key and value for each other record, and a
                                     page for each Merk), and --progress how
                                     often a line says where the load stands (5 s unless
                                     given; 0 is after every commit). A source that a node
                                     left without stopping is migrated as the state that node
                                     would recover to. --unreachable says what becomes of
                                     records under a prefix that no element leads to (a tree
                                     that a batch's plain delete removed while it held an
                                     element leaves its records). Unless given they are left
                                     behind (leave): the run says how many, and the target is
                                     what a database written on LigninDB holds, with the same
                                     root hash. What can answer otherwise than on RocksDB is
                                     a read by the path of such a tree, a tree made again
                                     there, and a cursor that steps from no key (the
                                     documentation of the migrate module says each). A
                                     database written by a caller of GroveDB can hold such
                                     records, and a run that refused them unless told would
                                     refuse it. With refuse a source that holds any is
                                     refused; with carry they are carried as records that no
                                     tree links. In a store that carries them, a write below
                                     a tree that is made again at such a path is refused by
                                     the engine as it stands
                                     A SOURCE with a keyed child under a tree of flat records
                                     (an element put below such a tree, which grove versions 1
                                     to 3 take) is refused: LigninDB keeps such a child as a
                                     node of a Merk beside the tree's records, and this command
                                     does not make that Merk from what RocksDB holds. A record
                                     that such a tree was given itself with the very bytes of
                                     such a node is taken for one.
                                     A Merk is handed over whole, so the largest decides how
                                     much memory a run holds: the run says what peak it
                                     projects, and refuses a SOURCE that projects more than
                                     --memory-limit before it writes anything. Unless it is
                                     given, the limit is half of the machine's memory as
                                     /proc/meminfo states it (in a container that can be the
                                     host's), and none where that file does not state it. A
                                     source whose largest Merk is above the limit needs the
                                     memory: the load of one Merk in parts is not built
                                     --trial-page-store makes a store of pages at TARGET in
                                     place of today's store. IT IS NOT READY FOR A NODE: no
                                     engine opens a store of pages yet, and the last line of
                                     the run says so. It takes no --batch and no --cache. A
                                     SOURCE with a pending drop is refused for it (start the
                                     node once on RocksDB, which drains the drop at its start
                                     or after its next block, and stop it), and so is one with
                                     an item whose value hash is not the hash of its value. A
                                     run that stops before the store is whole leaves no store,
                                     and the next run makes it again from its first page
  migrate   SOURCE --survey [--unreachable refuse|leave|carry] [--memory-limit MIB]
            [--trial-page-store]
                                     what SOURCE holds and whether it can be migrated; writes
                                     nothing
  help                               this text

Every subcommand that opens DIR takes --cache MIB, the buffer pool (64 MiB unless given).
A SUBTREE is its 32 bytes in hex, as `lignin directory` prints them.
No subcommand opens a database that a process has open for writing: run on a stopped node or on a
checkpoint. migrate reads its SOURCE beside other readers, and where SOURCE has a LOCK file it
keeps a node from starting on it while it runs. The node is stopped and nothing else touches
SOURCE during the run: a LOCK file that is replaced while a writer runs says nothing of that
writer (RocksDB itself would start a second writer on such a directory). TARGET is held apart
from SOURCE by their names with links followed and by what each directory is on both paths and
inside SOURCE; what a file system shows as two directories otherwise is not seen.
migrate is in a build with the Cargo feature `migrate`. Its exit status: 0 migrated and verified
(with --survey: SOURCE can be migrated), 1 failed or refused (the run put nothing at TARGET,
unless its error says that the database got that name and the name could not be made durable),
2 the arguments are not a subcommand, 3 the migrated store differs from the source or is not
sound, 4 the device of TARGET is full: the same command goes on once there is room.
";

/// The buffer pool of an open unless `--cache` says another size.
pub const DEFAULT_CACHE: usize = 64 << 20;

/// About how much one commit of `migrate` holds unless `--batch` says:
/// what a node is measured to take with its key and value for each node,
/// the same with three times its key and value for each other record, and
/// a page of the store for each Merk.
pub const DEFAULT_MIGRATE_BATCH: usize = 160 << 20;

/// How often a load of `migrate` says where it stands, unless `--progress`
/// says otherwise.
pub const DEFAULT_MIGRATE_PROGRESS: Duration = Duration::from_secs(5);

/// How long `compact` works at most unless `--timeout` says.
pub const DEFAULT_COMPACT_TIMEOUT: Duration = Duration::from_secs(600);

/// What every subcommand that opens the database is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Common {
    /// The database directory.
    pub dir: PathBuf,
    /// The bytes of the buffer pool.
    pub cache_size: usize,
}

/// What `dump` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpWhat {
    /// One subtree, and every subtree below it.
    Subtree(Subtree),
    /// Every subtree that no element hosts, each with every subtree below
    /// it: the whole database.
    All,
}

/// A subcommand with its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `help`.
    Help,
    /// `manifest`.
    Manifest {
        /// The database directory.
        dir: PathBuf,
    },
    /// `segments`.
    Segments {
        /// The database directory.
        dir: PathBuf,
        /// Whether every block is listed.
        blocks: bool,
    },
    /// `pages`.
    Pages {
        /// The directory and the pool.
        common: Common,
        /// The pages to show; every page with none.
        pages: Vec<PageId>,
        /// Whether the cells and entries of each page are listed.
        cells: bool,
    },
    /// `directory`.
    Directory {
        /// The directory and the pool.
        common: Common,
    },
    /// `verify`.
    Verify {
        /// The directory and the pool.
        common: Common,
        /// Whether every stored hash is made again by Merk's rules.
        hashes: bool,
        /// Whether the check runs beside the background work of the open
        /// ([`lignindb::Db::verify`]) and not on the still store at the
        /// close ([`lignindb::Db::close_and_verify`]).
        beside_background: bool,
    },
    /// `stats`.
    Stats {
        /// The directory and the pool.
        common: Common,
    },
    /// `compact`.
    Compact {
        /// The directory and the pool.
        common: Common,
        /// How long it works at most.
        timeout: Duration,
    },
    /// `dump`.
    Dump {
        /// The directory and the pool.
        common: Common,
        /// What is dumped.
        what: DumpWhat,
        /// The file the dump is written to. It must not be there.
        file: PathBuf,
    },
    /// `load`.
    Load {
        /// The directory and the pool.
        common: Common,
        /// The dump.
        file: PathBuf,
    },
    /// `migrate`.
    Migrate {
        /// The directory of the RocksDB GroveDB.
        source: PathBuf,
        /// The directory the LigninDB database is to be at, or `None` for
        /// `--survey`, which writes nothing.
        target: Option<PathBuf>,
        /// The bytes of the buffer pool of the target.
        cache_size: usize,
        /// About how many bytes one commit of the load holds.
        batch_bytes: usize,
        /// How often the load says where it stands.
        progress: Duration,
        /// What becomes of records under a prefix that no element leads
        /// to.
        unreachable: Unreachable,
        /// The most memory the run may project to hold at its peak, in
        /// bytes: `None` for half of the machine's where `/proc/meminfo`
        /// states it, and for no limit where it does not.
        memory_limit: Option<u64>,
        /// Whether the target is a store of pages, which no engine opens
        /// yet, and not today's store.
        trial_page_store: bool,
    },
}

/// What `migrate` does with the records under a prefix that no element
/// leads to and no pending-drop record names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Unreachable {
    /// A source that holds any is refused, before anything is written.
    Refuse = 0,
    /// They are left behind: the target holds none of them, as a database
    /// that was written on LigninDB holds none. It is what a run does
    /// unless it is told otherwise, since a caller of GroveDB can have left
    /// such records (`migrate`, "Records that nothing leads to").
    #[default]
    Leave = 1,
    /// They are carried, as records that no tree links under a subtree
    /// with no host. The engine of GroveDB as it stands refuses a write
    /// below a tree that is made again at the path of such a subtree.
    Carry = 2,
}

impl Unreachable {
    /// Every choice.
    pub const ALL: [Self; 3] = [Self::Refuse, Self::Leave, Self::Carry];

    /// The word of the choice on the command line.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Refuse => "refuse",
            Self::Leave => "leave",
            Self::Carry => "carry",
        }
    }

    /// The choice that `name` is the word of.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| choice.name() == name)
    }
}

fn usage(what: impl Into<String>) -> ToolError {
    ToolError::Usage(what.into())
}

/// Reads `text` as a subtree: 64 hex digits.
pub fn subtree(text: &str) -> Result<Subtree, ToolError> {
    let bad = || usage(format!("{text:?} is not a subtree: 64 hex digits"));
    if text.len() != 2 * Subtree::LEN || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let mut prefix = [0; Subtree::LEN];
    for (at, byte) in prefix.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).map_err(|_| bad())?;
    }
    Ok(Subtree::new(prefix))
}

fn number<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, ToolError> {
    text.parse()
        .map_err(|_| usage(format!("{text:?} is not {what}")))
}

/// Parses the arguments after the program's name.
pub fn parse(args: &[OsString]) -> Result<Command, ToolError> {
    let mut words = Vec::with_capacity(args.len());
    for arg in args {
        let word = arg
            .to_str()
            .ok_or_else(|| usage(format!("{arg:?} is not UTF-8")))?;
        words.push(word);
    }
    let Some((&name, rest)) = words.split_first() else {
        return Err(usage("no subcommand"));
    };
    let mut flags = Flags::default();
    let mut operands = Vec::new();
    let mut rest = rest.iter();
    while let Some(&word) = rest.next() {
        let mut value = |flag: &str| {
            rest.next()
                .copied()
                .ok_or_else(|| usage(format!("{flag} takes a value")))
        };
        match word {
            "--blocks" => flags.blocks = true,
            "--cells" => flags.cells = true,
            "--no-hashes" => flags.no_hashes = true,
            "--beside-background" => flags.beside_background = true,
            "--all" => flags.all = true,
            "--survey" => flags.survey = true,
            "--trial-page-store" => flags.trial_page_store = true,
            "--unreachable" => {
                let choice = Unreachable::named(value(word)?);
                let choice =
                    choice.ok_or_else(|| usage("--unreachable takes refuse, leave or carry"))?;
                flags.unreachable = Some(choice);
            }
            "--memory-limit" => {
                let mib: u64 = number(value(word)?, "a size in MiB")?;
                let bytes = mib.checked_mul(1 << 20).filter(|&bytes| bytes > 0);
                let bytes = bytes.ok_or_else(|| usage("--memory-limit takes 1 MiB or more"))?;
                flags.memory_limit = Some(bytes);
            }
            "--batch" => {
                let mib: usize = number(value(word)?, "a size in MiB")?;
                let bytes = mib.checked_mul(1 << 20).filter(|&bytes| bytes > 0);
                flags.batch = Some(bytes.ok_or_else(|| usage("--batch takes 1 MiB or more"))?);
            }
            "--cache" => {
                let mib: usize = number(value(word)?, "a size in MiB")?;
                let bytes = mib.checked_mul(1 << 20).filter(|&bytes| bytes > 0);
                flags.cache = Some(bytes.ok_or_else(|| usage("--cache takes 1 MiB or more"))?);
            }
            "--timeout" => {
                let seconds: u64 = number(value(word)?, "a number of seconds")?;
                flags.timeout = Some(Duration::from_secs(seconds));
            }
            "--progress" => {
                let seconds: u64 = number(value(word)?, "a number of seconds")?;
                flags.progress = Some(Duration::from_secs(seconds));
            }
            flag if flag.starts_with("--") => return Err(usage(format!("no option {flag}"))),
            operand => operands.push(operand),
        }
    }
    let command = flags.command(name, &operands)?;
    Ok(command)
}

#[derive(Debug, Default)]
struct Flags {
    blocks: bool,
    cells: bool,
    no_hashes: bool,
    beside_background: bool,
    all: bool,
    survey: bool,
    trial_page_store: bool,
    unreachable: Option<Unreachable>,
    memory_limit: Option<u64>,
    batch: Option<usize>,
    cache: Option<usize>,
    timeout: Option<Duration>,
    progress: Option<Duration>,
}

impl Flags {
    fn command(self, name: &str, operands: &[&str]) -> Result<Command, ToolError> {
        let common = |dir: &str| Common {
            dir: PathBuf::from(dir),
            cache_size: self.cache.unwrap_or(DEFAULT_CACHE),
        };
        let opens = !matches!(name, "help" | "manifest" | "segments");
        let allowed: &[(&str, bool)] = &[
            ("--blocks", self.blocks && name != "segments"),
            ("--cells", self.cells && name != "pages"),
            ("--no-hashes", self.no_hashes && name != "verify"),
            (
                "--beside-background",
                self.beside_background && name != "verify",
            ),
            ("--all", self.all && name != "dump"),
            ("--survey", self.survey && name != "migrate"),
            (
                "--trial-page-store",
                self.trial_page_store && name != "migrate",
            ),
            (
                "--unreachable",
                self.unreachable.is_some() && name != "migrate",
            ),
            ("--batch", self.batch.is_some() && name != "migrate"),
            (
                "--memory-limit",
                self.memory_limit.is_some() && name != "migrate",
            ),
            ("--progress", self.progress.is_some() && name != "migrate"),
            ("--cache", self.cache.is_some() && !opens),
            ("--timeout", self.timeout.is_some() && name != "compact"),
        ];
        if let Some((flag, _)) = allowed.iter().find(|(_, misplaced)| *misplaced) {
            return Err(usage(format!("{name} takes no {flag}")));
        }
        fn one<'a>(name: &str, operands: &[&'a str]) -> Result<&'a str, ToolError> {
            match operands {
                [dir] => Ok(dir),
                _ => Err(usage(format!("{name} takes one directory"))),
            }
        }
        Ok(match name {
            "help" | "--help" | "-h" if operands.is_empty() => Command::Help,
            "manifest" => Command::Manifest {
                dir: PathBuf::from(one(name, operands)?),
            },
            "segments" => Command::Segments {
                dir: PathBuf::from(one(name, operands)?),
                blocks: self.blocks,
            },
            "pages" => {
                let Some((dir, pages)) = operands.split_first() else {
                    return Err(usage("pages takes a directory"));
                };
                let pages = pages.iter().map(|page| {
                    let raw: u32 = number(page, "a page id")?;
                    PageId::new(raw).ok_or_else(|| usage("page ids begin at 1"))
                });
                Command::Pages {
                    common: common(dir),
                    pages: pages.collect::<Result<_, _>>()?,
                    cells: self.cells,
                }
            }
            "directory" => Command::Directory {
                common: common(one(name, operands)?),
            },
            "verify" => Command::Verify {
                common: common(one(name, operands)?),
                hashes: !self.no_hashes,
                beside_background: self.beside_background,
            },
            "stats" => Command::Stats {
                common: common(one(name, operands)?),
            },
            "compact" => Command::Compact {
                common: common(one(name, operands)?),
                timeout: self.timeout.unwrap_or(DEFAULT_COMPACT_TIMEOUT),
            },
            "dump" => {
                let (dir, what, file) = match (self.all, operands) {
                    (true, [dir, file]) => (*dir, DumpWhat::All, *file),
                    (false, [dir, prefix, file]) => {
                        (*dir, DumpWhat::Subtree(subtree(prefix)?), *file)
                    }
                    _ => return Err(usage("dump takes DIR, a SUBTREE or --all, and FILE")),
                };
                Command::Dump {
                    common: common(dir),
                    what,
                    file: PathBuf::from(file),
                }
            }
            "load" => match operands {
                [dir, file] => Command::Load {
                    common: common(dir),
                    file: PathBuf::from(file),
                },
                _ => return Err(usage("load takes DIR and FILE")),
            },
            "migrate" => {
                let (source, target) = match (self.survey, operands) {
                    (true, [source])
                        if self.batch.is_none()
                            && self.cache.is_none()
                            && self.progress.is_none() =>
                    {
                        (*source, None)
                    }
                    (false, [source, target]) => (*source, Some(PathBuf::from(target))),
                    (true, _) => {
                        return Err(usage("migrate --survey takes SOURCE and no other argument"));
                    }
                    (false, _) => return Err(usage("migrate takes SOURCE and TARGET")),
                };
                // A store of pages is made with no commit and no buffer
                // pool of today's store.
                if self.trial_page_store && (self.batch.is_some() || self.cache.is_some()) {
                    return Err(usage(
                        "migrate --trial-page-store takes no --batch and no --cache",
                    ));
                }
                Command::Migrate {
                    source: PathBuf::from(source),
                    target,
                    cache_size: self.cache.unwrap_or(DEFAULT_CACHE),
                    batch_bytes: self.batch.unwrap_or(DEFAULT_MIGRATE_BATCH),
                    progress: self.progress.unwrap_or(DEFAULT_MIGRATE_PROGRESS),
                    unreachable: self.unreachable.unwrap_or_default(),
                    memory_limit: self.memory_limit,
                    trial_page_store: self.trial_page_store,
                }
            }
            other => return Err(usage(format!("no subcommand {other:?}"))),
        })
    }
}
