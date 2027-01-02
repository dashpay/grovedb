# LigninDB page store of the new design

The page store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign", 2.5 to 2.7): pages of 4 KiB, each written whole to
a free place of a page file, a table from page number to place that every
epoch has a state of, a log of the commits, a journal of the write-backs,
and a manifest that names the base an open starts from.

This document says what the store does and in which order, what it
promises when the file layer fails and across a crash, and which test
shows each rule. The bytes are in [`v2-format.md`](v2-format.md),
[`v2-files.md`](v2-files.md), [`v2-log.md`](v2-log.md) and
[`v2-table-page.md`](v2-table-page.md), and do not change here.

The code is `lignin_store::v2`. It stands beside today's store, and
nothing uses it but its tests, the test kit and the benchmarks. It knows
no tree, no key and no hash: a page is an image that its maker sealed.
It holds a state of the table across a crash (a pin), makes the store of
a checkpoint, which shares its page files, finds out by itself that a
checkpoint is gone (a marker), and gives free places back to the file
system as holes.

## 1. Terms

- **Place.** Where an image lies: a page file and an index in it.
- **Table.** Page number to place. It is immutable; a **state** of it is
  the table of one epoch with the pages that commits adopted since.
- **Epoch.** The number of the last hand-over.
- **Write-back.** The pages that the commits up to one commit, which it
  **covers**, changed, each as a whole image at a free place, and the
  **record** in the journal that names them. It is **in force** once its
  record is durable, and **handed over** when the newest view has it.
- **Load.** Pages that are written outside any write-back and that a
  commit **adopts**: its group names each with its place.
- **Base.** The epoch that the manifest names, as pages: the table, its
  directory and the free map.
- **Pin.** A hold on one state of the table that a crash keeps: the
  places that the state names are neither written nor free until the pin
  is **released**. A pin of the pool (S8) is another thing: the hold of a
  reader on one image in memory.
- **Hole.** A free place that was punched out of its file: it reads as
  zeros and takes no room on the device.
- **Checkpoint.** A store in another directory that **stands on** a pin
  of this one: it is the state of that pin, and the page files of this
  store are its **inherited** files, which it reads and never writes.
- **Marker.** The file by which a store finds out that a checkpoint is
  gone: one file with two names, `pins/<id>.mark` in the store that
  holds the pin and `stands/01.mark` in the checkpoint. It says whether
  the pin is held or released. A **look** is the store counting the
  names of its markers. A marker is no file of the format.
- **Session.** One open store, from its open to its end.
- **Ended.** A session that takes no commit, no load and no write-back
  any more and says why. Reads go on. The store is opened again.

## 2. The calls

| Call | What it is |
| --- | --- |
| `Store::make`, `Making`, `Making::finish` | A store is made in a directory that holds nothing: its pages are written as a load, and the first manifest is the last thing made durable. |
| `Store::open` | The recovery: the base, the records of the journal behind it, the groups of the log above the covered commit. It writes the files that the session appends to. |
| `Store::view`, `View`, `Pages` | The newest state, to read; a view that is held reads its own images. |
| `View::for_background`, `Background` | The same state for the background to read through: a type of its own, so that a reader's path has no branch for it. |
| `Store::commit` | Appends the one whole group of the next commit, and adopts the pages of a load. Makes nothing durable. Where its group fills the file of the log and a file is ready, it turns the log, by one more append. |
| `Store::sync_log` | Makes every commit durable that has happened. |
| `Store::load`, `LoadSession`, `Loaded` | Numbers and places for pages that a commit adopts; `finish` makes their images durable. |
| `Store::write_back`, `WriteSession::carry_out`, `Made::hand_over` | Numbers and places for a write-back; the write-back as one call, in the order of W7; its publication, which brings what it wrote into the pool (W16), and behind which the store looks at its markers where it has any. |
| `Store::base` | Writes the table as its last record left it, with its free map, and replaces the manifest. |
| `Store::cut_log` | Cuts the log: turns it where a turn is due, makes the file that it turns to next where none is ready, and names no file of it that a durable record covers. `Ok` says that the log takes groups and has a file to turn to. A call that finds a file ready, no turn due, no file covered and no replacement of the manifest in doubt makes no call of the file layer. Whoever makes the write-backs calls it behind each, and so does a caller whose commit was answered `Error::NoFileReady`. |
| `Store::pin_epoch`, `EpochPin`, `Store::release_pin`, `Store::epoch_pins` | A pin of the state that a view reads, which stands once the call has answered: it has no marker and is its caller's. Its release, which refuses a pin that has a marker (`Error::CheckpointsPin`). The pins that stand, each with the directory that its checkpoint was made in, or with none for a pin that has no marker. |
| `Store::pinned_pages`, `PinnedPages` | The pages of the state that a pin holds, to read: the numbers, the place of each and its image. |
| `Store::backup` | Makes a backup: a checkpoint that is made of copies wherever its directory lies (MK8). It shares no file with the store it is of, stands on no pin and has no marker, so it is an ordinary store that is copied, moved and restored as the directory of a closed store is. In everything else it is `Store::checkpoint`: it is at the last published commit, commits and write-backs go on beside it, and its pin is released once the copy is made. |
| `Store::give_back`, `GivenBack` | Looks at the markers first, so that what a checkpoint that is gone held can be given back too; where that look is refused and the session goes on, it punches what is free without it and answers the look's error behind that (H6): an error of the call does not say that nothing was punched. Where the session has ended, before the call or in it (where it settles a doubt, or in its look), nothing is punched. Then makes holes of free places, the highest first (H4) and no more than it is told, and says how many it made, in how many calls of the file layer, and how many are left. It counts what a call was made for: a place of a file that was never made needs no hole, and the account has it as one with no call made. The places that it counts are places that the store gave up, and no count of bytes that a device has back (section 14.1). |
| `Store::give_back_spare` | As `Store::give_back`, with the count that the store's rule gives (H5) in place of a count of the caller's: it punches the free places that the next write-backs are not expected to take, the highest first, and leaves the rest. It is the call for whoever gives space back behind each hand-over and has no count of its own. |
| `Store::checkpoint` | Makes, in another directory, the store of a checkpoint of the newest state, and answers it open: it is at the last commit that was published when the call took the state, and no write-back is made for it. Between the record of a write-back and its hand-over the call answers `Error::NotReady` and makes nothing. The call looks at the markers, makes a marker and a pin of that state, copies the groups of the commits that no record covers out of the log, and makes the store that stands on the pin; nobody releases that pin but the store itself, once the checkpoint is gone. An error does not say that there is no checkpoint: the call made again answers `Error::Exists` where the store is there, and where it is not makes it or fails as a making does (`Error::Locked` while another holds the lock of the directory). A store that is no longer at its path makes none (`Error::Moved`). Where the file system makes no link from the store to that directory, the store of the checkpoint is made of copies of the pages of the state and stands on no pin (MK8); the pin of the call is then released by a look that the call makes before it answers, where the turn is free at that moment, and by the store's next look where it is not. |
| `Store::stats`, `StoreStats` | What the store counted: the images it read from a file, all and by the kind of their page (`brought_in_of`), the commits that found no file for the log to turn to (`no_file_ready`), the turns of the log (`log_turns`), the places it made holes (`holes`), and what the pool counted. |
| `Store::take_replayed` | The groups that the open of the session read, as bytes: the groups of the commits above the one that the pages cover, one behind the other, all that the open took and none that it did not. They are what the log of the session begins with. The first call answers them, with no byte where there is none, and every later call `None`. |
| `Store::base_figures`, `BaseFigures` | What a rule for the next base weighs: the bytes of the records of the journal behind the base in force, those of pins and of their releases among them, and the pages that the base lies in. It makes no call of the file layer and waits for no sync. The two figures are read one after the other: beside a thread that appends a record or makes a base they are no pair of one moment. |
| `Store::verify` | The store's check of itself: the base is read again and its free map held to what its table and its own pages leave free, and every page of the newest state is read at its place and held to its number. |

## 3. The rules, with their code and their tests

The rules are stated in full at the head of the module that keeps them.
Here each is one sentence, with the tests that show it. A test name with
no path is in the `tests` module beside the code of its row. "The
campaign" is `lignin-crash v2` (section 7): the name behind it is the
planted defect that takes the rule out, which the campaign has to find.

### 3.1 The seam: numbers, places and images (`seam`, `ledger`, `space`, `table`, `image`)

| Rule | What it says | Tests |
| --- | --- | --- |
| S1 | Whoever makes an image seals it for the place the store gave, and the store holds it against that place and its number before it writes it. | `image`: `an_image_is_held_to_its_place_and_to_its_number`, `a_page_of_every_numbered_kind_is_held_to_its_number`; `seam`: `an_image_is_one_of_its_place_and_a_place_has_one_image`; `write`: `a_load_writes_what_it_was_given_once_and_no_page_of_the_flat_tree` |
| S2 | A number and a place are given out once, and are reserved for the session that asked. | `seam`: `a_number_and_a_place_are_given_out_once`, `places_that_were_taken_before_a_failure_stay_reserved`; `ledger`: `a_session_is_given_the_lowest_places_and_gives_back_what_it_did_not_write`, `the_lack_of_each_rule_fails_a_sequence_of_its_own`; the campaign: `reserved` |
| S3 | The places of a session ascend. | `seam`: `the_places_of_a_session_ascend_past_one_that_becomes_free_below`; `space`: `the_lowest_free_place_is_neither_taken_nor_held` |
| S4 | A page number that is given out is the lowest that nothing names. | `table`: `the_lowest_unused_number_is_found_from_any_number_up`; `seam`: `a_number_and_a_place_are_given_out_once` |
| S5 | A page number is in a write-back once, and a place has one image. | `seam`: `a_page_number_is_in_a_write_back_once`, `an_image_is_one_of_its_place_and_a_place_has_one_image` |
| S6 | A node is in the moved list once, in a page that the write-back writes. | `seam`: `a_node_is_moved_once_and_into_a_page_that_is_written`; `table`: `a_table_answers_for_the_nodes_its_hand_over_gave_a_place`; the campaign compares the list of the last hand-over |
| S7 | The top is named whole in every write-back, and none of it is given up. | `seam`: `the_top_names_a_page_once_at_one_of_its_levels`, `a_number_that_is_given_up_is_no_page_that_stays`; `store`: `the_top_is_kept_in_memory_and_read_with_no_frame_of_the_pool` |
| S8 | A pin keeps its image and its place. | `store`: `a_small_pool_evicts_and_a_pin_keeps_its_image` (with the count of the images read by kind); `pool`: `a_full_pool_evicts_what_was_not_asked_for_and_nothing_that_is_held`, `a_pool_whose_every_frame_is_held_grows` |
| S9 | A place that a write-back replaced is used again only once the record is durable and no state that is held names it. | `ledger`: `a_replaced_place_is_free_after_the_hand_over_where_no_state_is_held`, `a_replaced_place_is_held_while_a_held_state_names_it`, `a_place_that_two_held_states_name_is_free_when_both_are_let_go_of`, `no_place_is_both_free_and_named_and_none_is_lost`, `a_ledger_that_does_not_keep_a_rule_is_found_out`; the campaign: `held-tables`, `free-places` |
| S10 | A load writes each of its numbers and each of its places once, and what it wrote is in no state of the table before a commit adopts it. | `seam`: `a_load_writes_a_number_once_a_place_once_and_only_what_it_was_given`, `what_a_load_wrote_is_in_no_table_before_a_commit_adopts_it`; `ledger`: `a_load_writes_what_it_was_given_once`, `what_a_load_wrote_is_held_until_a_write_back_covers_its_commit` |
| S11 | The lists of a record are the store's to write. | `seam`: `a_write_back_gives_back_what_it_was_given`; `ledger`: `a_write_back_is_held_against_the_ledger_before_anything_changes`; `recover`: `a_record_that_fits_makes_the_table_of_its_epoch` |

That a place is free only once the write-back that freed it is durable
needs no rule of its own to be kept: a place leaves the newest state of
the table at the hand-over, and `Made`, which is what is handed over,
exists only once the record is durable.

### 3.2 The making (`make`, `files`)

| Rule | What it says | Tests |
| --- | --- | --- |
| MK1 | A making starts in a directory that holds nothing, and its first durable act is the marker. | `store`: `a_making_starts_in_a_directory_that_holds_nothing` |
| MK2 | Until the manifest is durable the directory is no store. | `store`: `a_crash_at_any_moment_of_a_making_leaves_the_store_or_none`; the campaign: every state of a making is no store, or the store as it was made |
| MK3 | The manifest is the last thing a making makes durable. | `store`: `a_manifest_that_is_not_the_last_thing_made_durable_is_found_by_a_crash`; the campaign: `manifest-last` |
| MK4 | A making clears only what a making left, and refuses everything else with nothing changed. | `store`: `a_making_makes_again_what_a_making_left_that_did_not_end`, `a_making_refuses_a_store_and_changes_nothing`, `a_store_whose_manifest_was_taken_away_is_not_made_again`, `a_making_refuses_a_directory_that_holds_what_no_making_wrote`, `a_crash_at_any_moment_of_the_clearing_leaves_what_a_making_makes_again`; `files`: `a_directory_holds_nothing_a_store_what_a_making_left_or_something_else`, `what_no_making_writes_is_named` |
| MK5 | Once the manifest is durable it counts, and the open removes the marker. | `store`: `an_open_removes_the_marker_that_a_crash_left_beside_the_manifest` |
| MK7 | The store of a checkpoint is made by the same steps, with links in place of pages, and its manifest is the last thing made durable but one: behind it the markers are given their names (MR2). Its first file of the log holds the groups of the commits above the covered one, and the manifest names that file closed at its whole length. | `write`: `the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited`, `a_crash_at_any_moment_of_the_making_of_a_checkpoint_leaves_a_whole_one_or_no_pin` |
| MK8 | Where the file system makes no link from the store to the directory of a checkpoint, its store is made of copies and stands on no pin. The link of the first page file says so, where it is refused as one that crosses devices, that is not supported or that is not permitted; a state that lies in no page file has nothing to link. Every page that the state names is written where it lies in the store, in a file of the same number that the new store writes; the base of the state is laid out anew in those files, with its free map; the files are durable before the manifest; and no marker gets a second name, so the pin of the call is released at the next look. A backup (`Store::backup`) is made so wherever its directory lies: no link is asked for. | `write`: `a_checkpoint_on_another_file_system_is_made_of_copies_and_stands_on_no_pin`, `a_link_that_is_refused_as_one_that_is_never_made_gives_a_copy_and_any_other_fails_the_call`, `a_copy_is_made_of_a_checkpoint_and_a_checkpoint_of_a_copy`, `a_checkpoint_of_a_store_with_no_page_has_nothing_to_link_and_stands_on_no_pin`, `a_copy_has_every_page_file_up_to_the_last_one_that_holds_a_page_of_the_state`, `a_copy_whose_making_fails_is_there_or_is_not_and_its_pin_is_released`, `a_crash_at_any_moment_of_the_making_of_a_copy_leaves_a_whole_store_or_none_and_no_pin`; the campaign: `copy-synced`; a backup: `a_backup_is_made_of_copies_where_a_checkpoint_is_made_of_links`, `a_backup_of_a_store_in_use_and_its_restore_are_whole` |
| MK6 | A making locks the directory before it makes or clears anything else, and looks again under the lock. | `store`: `a_directory_that_is_filled_between_the_look_and_the_lock_is_refused`, `a_lock_file_that_goes_between_the_look_and_the_lock_is_not_made_again`, `a_lock_that_is_not_the_lock_of_what_the_directory_lists_is_refused`, `what_has_the_name_of_the_manifest_or_of_the_lock_file_and_is_no_file_is_refused`; `files`: `the_lock_of_a_store_is_held_once`, `a_lock_file_that_was_listed_and_went_is_not_made_again`, `what_has_the_name_of_the_lock_file_and_is_no_file_is_not_locked` |

### 3.3 The open and the reads (`store`, `pool`, `base`)

| Rule | What it says | Tests |
| --- | --- | --- |
| O1 | An open that refuses a directory leaves it as it was, makes no lock file, and looks again under the lock. | `store`: `a_store_of_another_version_is_refused_by_name_with_nothing_written`, `a_store_is_open_once`, `a_lock_that_is_not_the_lock_of_what_the_directory_lists_is_refused` |
| O2 | The base is what its table and its own pages say, and a free map that says otherwise is damage. | `base`: `a_base_is_laid_out_and_read_back`, `a_free_map_that_says_otherwise_than_the_table_is_damage`, `a_base_that_does_not_read_is_refused`, `the_free_map_has_a_page_for_every_32672_places_of_each_file`; `store`: `a_store_at_the_last_entry_of_a_table_page_opens`, `a_store_at_the_last_place_of_a_page_of_the_free_map_opens`; the campaign: `clean-free-map` |
| O3 | A view reads its own images. | `store`: `a_store_is_made_opened_and_read`, `a_page_whose_image_is_damaged_is_refused_by_the_name_of_its_place`, `a_page_file_that_is_shorter_than_the_manifest_says_is_damage`; `write`: `a_commit_adopts_the_pages_of_its_load_and_an_open_finds_them` (a view that was taken before); the campaign: views that are held are read back. A view of the background (`Background`) takes no frame of the pool and counts none as asked for, so a reader's pool is what it is without it: `store`: `a_view_of_the_background_takes_no_frame_of_the_pool`, `a_background_view_beside_a_reader_changes_nothing_of_a_small_pool` (a pool of a twentieth and of a fifth of the pages) |

**What a read holds an image to.** An image that comes from a page file
is held to its checksum with the place it was read from, to its kind, to
what the opener of its kind holds the header to, and to the number that
it was asked by (`image::held`). No record of a spine page, no entry of
a value page and no row of a flat page is read when the page comes into
memory, in a debug build or in a release build: whoever reads a field of
one reads that field and holds it to its form. `Store::verify` reads
every page of the newest state at its place and holds it to the same.
The check that reads every record of a store and holds it to its form,
to its Merk and to what names it is the walk of the maker
(`lignin_tree::maker::check::Walk`; `v2-maker.md`, section 8 and M79).

### 3.4 The log (`log`)

| Rule | What it says | Tests |
| --- | --- | --- |
| L1 | One group is one append to the one file that takes groups, with no sync. The only other call of the file layer that the append of a group can bring is the one append of a turn. | `groups_are_appended_made_durable_and_read_back`, `a_group_is_the_one_whole_group_of_the_commit_after_the_last`; `write`: `a_commit_makes_no_sync_and_every_other_call_as_many_as_its_order_asks_for`, `a_full_file_goes_on_taking_groups_while_no_file_is_ready` |
| L2 | A session appends to files it made. | `write`: `a_commit_is_in_the_log_and_an_open_finds_it`, `what_a_sync_that_failed_left_is_written_again_by_the_next_session_and_is_durable_then`, `a_crash_at_any_moment_of_an_open_leaves_what_the_next_open_takes`, `the_groups_that_an_open_read_are_given_out_once_and_are_what_its_log_begins_with` |
| L3 | A file takes groups only once a durable manifest names it, and a turn to it is one append. The file is made beforehand and named, open, with its header alone; the turn appends its start record, with no sync and no manifest. The log turns behind the group that fills its file, and before a group where its file takes none any more, each time where a file is ready; with none ready it goes on in the file it has. | `the_log_turns_to_another_file_and_drops_what_is_covered`, `with_no_file_ready_the_log_does_not_turn_and_says_so`, `a_turn_whose_append_fails_leaves_no_file_ready`, `a_file_that_cannot_be_made_leaves_the_log_as_it_was_and_uses_up_no_id`; `write`: `a_file_that_the_log_turns_to_is_named_by_a_durable_manifest_first`, `a_crash_at_any_moment_of_a_turn_of_the_log_leaves_a_log_that_reads`, `a_commit_turns_the_log_itself_where_a_file_is_ready_and_says_so_where_none_is`, `a_full_file_goes_on_taking_groups_while_no_file_is_ready`, `a_turn_whose_append_is_refused_leaves_the_commit_and_the_log_as_they_are`, `a_turn_whose_file_cannot_be_named_is_given_up_and_the_log_takes_groups_as_before`; the campaign: `ready-named` |
| L4 | A group whose append failed is not in the log and never will be; one that the file layer failed and left whole is in it; either way the file takes no group behind it. | `a_group_whose_append_failed_is_not_in_the_log_and_never_will_be`, `an_append_that_cannot_be_settled_ends_the_log`; `write`: `a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn`, `a_commit_whose_append_cannot_be_settled_ends_the_session`, `a_commit_whose_append_was_taken_back_is_settled_with_no_lock_of_the_log_held` |
| L5 | A sync that failed cannot be made good: the log makes nothing durable any more in the session. | `a_sync_that_failed_ends_the_log`; `write`: `a_sync_of_the_log_that_failed_ends_the_session_for_every_write` |
| L6 | A log ends at the first group that is not whole; what whole frames hold and cannot be read is no end. | `every_state_a_crash_leaves_reads_as_the_first_groups_and_all_that_were_durable`, `every_state_a_crash_can_leave_of_long_sessions`, `a_torn_end_is_the_end_of_the_log_and_a_fault_in_whole_frames_is_none`, `a_record_of_a_kind_that_is_not_given_refuses_the_store_and_is_no_end`; `write`: `a_log_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut`; the campaign: `known-kinds` |
| L7 | A sync of the log covers the files that the log turned from before the file that takes groups. A manifest names such a file closed only once it is durable to its end, and names a file to turn to only where every file before the one that takes groups is closed: at most two files of the log are open, the last two. | `the_log_turns_to_another_file_and_drops_what_is_covered`, `every_state_a_crash_can_leave_of_long_sessions`, `the_lack_of_each_rule_of_the_turn_fails_a_long_session`, `a_file_with_no_whole_start_record_holds_nothing_where_the_manifest_names_its_header_alone` (three files named open are refused); `write`: `a_crash_at_any_moment_of_cuts_of_the_log_loses_no_commit_that_was_durable`, `a_base_between_a_turn_and_a_sync_leaves_a_log_that_reads`, `a_commit_that_comes_while_the_log_is_rolled_is_taken_and_none_is_lost`; the campaign: `before-first`, `closed-once-durable` |
| L8 | An open follows a start record only where it goes on. A file that the manifest names open with its header alone, and whose first record is cut or does not hold its checksum, holds nothing, whether the file before it is open or closed: the log ends in the file before it. Such a file is the last that a manifest names. A first record that is whole and is no start record is refused, and so is a start record that is not whole where the manifest says that more of the file is durable. A start record that is whole and does not say the end of the file before it ends the log in that file where it is open: its end was lost, or the turn was given up and the log went on in it. Behind a closed file it is damage. | `every_state_a_crash_can_leave_of_long_sessions`, `the_lack_of_each_rule_of_the_turn_fails_a_long_session`, `a_file_with_no_whole_start_record_holds_nothing_where_the_manifest_names_its_header_alone`, `a_turn_whose_append_fails_leaves_no_file_ready`, `a_start_record_of_a_turn_that_was_given_up_ends_the_log_in_the_file_before`, `a_start_record_that_differs_in_the_commit_or_in_the_address_alone_does_not_go_on`, `a_log_whose_files_are_not_what_the_manifest_names_is_refused`; `write`: `a_base_between_a_turn_and_a_sync_leaves_a_log_that_reads`, `a_turn_whose_append_is_refused_leaves_the_commit_and_the_log_as_they_are`; the campaign: `start-goes-on` |

### 3.5 The journal (`journal`)

| Rule | What it says | Tests |
| --- | --- | --- |
| JL1 | One record is one append and one sync, and counts once the sync has answered. | `records_are_made_durable_one_by_one_and_read_back_from_a_position`, `a_crash_while_a_record_is_made_durable_leaves_it_whole_or_not_at_all`; the campaign: `journal-sync` |
| JL2 | A session appends to a file it made. | `write`: `a_crash_at_any_moment_of_an_open_leaves_what_the_next_open_takes`, `a_store_goes_on_through_one_crash_after_another` |
| JL3 | A file takes records only once a durable manifest names it; a base begins one, and the file before is removed only once that manifest is durable. | `a_base_begins_another_file_and_the_one_before_is_removed`; `write`: `a_crash_at_any_moment_of_bases_leaves_the_state_of_the_records_that_are_durable`, `the_figures_of_a_base_are_the_bytes_of_the_journal_behind_it_and_the_pages_it_lies_in`; the campaign: `journal-cut` |
| JL4 | A record whose append failed is not in the journal and never will be; the file takes no record behind an append that the file layer failed. | `a_record_whose_append_failed_is_not_in_the_journal_and_never_will_be`; `write`: `a_record_whose_append_failed_waits_for_the_file_that_a_base_begins` |
| JL5 | A sync that failed cannot be made good: whether the record is in force is not known. | `a_sync_that_failed_leaves_the_record_unsettled_and_ends_the_journal` |
| JL6 | A journal ends at the first record that is not whole; what whole frames hold and cannot be read is no end. | `a_cut_record_is_the_end_of_the_journal`, `a_record_of_a_kind_that_is_not_given_refuses_the_store_and_is_no_end`, `what_whole_frames_hold_and_is_no_record_refuses_the_store`; `write`: `a_journal_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut`; the campaign: `known-kinds` |

### 3.6 The recovery (`recover`, `store`)

| Rule | What it says | Tests |
| --- | --- | --- |
| RC1 | The base, then the records behind its position in the journal, then the groups of the commits above the last covered one; no record from before the position. | `write`: `a_write_back_is_in_force_once_its_record_is_durable_and_an_open_applies_it`, `a_crash_at_any_moment_of_write_backs_leaves_the_state_of_the_records_that_are_durable`; `journal`: `records_are_made_durable_one_by_one_and_read_back_from_a_position`, which reads from a position inside a file with the rule and without it (`Rule::FromPosition`); `log`: `the_log_is_read_from_the_position_of_its_base_and_from_no_other_place`, `a_log_whose_files_are_not_what_the_manifest_names_is_refused` |
| RC2 | One boundary decides for everything: the commit that the last record covers. | `ledger`: `a_ledger_that_is_opened_holds_what_the_log_adopted`; `write`: `a_commit_that_adopts_a_page_beyond_the_border_is_given_its_filler_by_the_write_back_that_covers_it`; the campaign: `above-covered`, `log-first` |
| RC3 | A record is applied only as a whole and only where it fits. | `a_record_that_fits_makes_the_table_of_its_epoch`, `a_record_that_does_not_follow_the_one_before_it_is_damage`, `a_record_frees_exactly_the_places_that_its_pages_left` |
| RC4 | An adoption is nothing new only where number and place both agree with the table; the same number at another place, or the same place under another number, is damage. The base of a checkpoint's store is the table of a pin, which holds the pages that the commits above the covered one adopted: its open finds each of them so. | `an_adoption_is_nothing_new_only_where_number_and_place_agree_with_the_table`; `write`: `a_commit_that_adopts_what_the_table_has_otherwise_is_damage`, `a_checkpoint_is_at_the_last_commit_with_the_groups_that_no_record_covers` |
| RC5 | An open changes nothing before all of this has read; what a session left that no manifest names is removed then. | `write`: `a_log_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut`, `a_page_file_that_no_manifest_names_is_removed_by_the_open_and_made_again`; the campaign: a store that is refused has the fingerprint it had |

| RC6 | The pins that stand are those of the base and those made behind it, less those released, and only their tables are read. A place that a write-back left and did not free is one that a pin holds. | `write`: `a_pin_keeps_its_state_through_write_backs_an_open_and_a_base_until_its_release`, `a_crash_at_any_moment_of_a_pin_and_its_release_leaves_the_pin_whole_or_none`; the campaign: `pinned-kept` |
| RC7 | The record of a pin is held to its lists as far as the open can read what was durable then: a pin that stands takes back what its table names and nothing else named, and a release frees no place that the table names. A release also frees each place that a write-back behind the base left for its pin (RC6). Its list is held to nothing else, since the table of its pin is not read any more: a place more that nothing names, or one less that the pin held from before the base, is not found. No account rests on the list: the account that an open makes is of the table and of the pins that stand. | `write`: `a_pin_of_an_older_state_takes_back_what_a_record_freed_since`, `a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash`, `an_open_takes_its_account_from_the_tables_and_not_from_the_list_of_a_release`; the campaign: `taken-back`, `release-alone` |

The store begins a file of the journal with each base, so the position
of a base is always the first record of a file of its own, and no store
that this code wrote has a record before its position. The format allows
one, and the reader skips it. That is why `Rule::FromPosition` is the one
rule that the campaign does not plant: the test of the journal is the one
that finds it.

### 3.7 Commits, loads, write-backs, bases (`write`)

| Rule | What it says | Tests |
| --- | --- | --- |
| W1 | A commit has happened when its group is in the log; it makes nothing durable. | `a_commit_is_in_the_log_and_an_open_finds_it`, `a_crash_at_any_moment_of_commits_and_loads_leaves_a_store_at_a_commit_that_happened`; the campaign: `log-sync` |
| W2 | A commit that is answered as failed has not happened and never will; the next is taken once the log has turned. | `a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn`, `a_fault_at_any_operation_of_a_life_leaves_a_store_that_agrees_with_what_it_was_told` |
| W3 | A commit adopts exactly the pages of the load it is given. | `a_commit_adopts_the_pages_of_its_load_and_an_open_finds_them`, `a_group_adopts_what_its_load_wrote_and_nothing_else` |
| W4 | The images of a load are durable before a commit can adopt them, in page files that a durable manifest names. | `a_page_file_that_a_load_fills_is_named_before_its_pages_are_adopted`, `the_end_of_a_load_that_finds_the_turn_taken_names_no_page_file_and_takes_nothing`, `a_load_writes_what_it_was_given_once_and_no_page_of_the_flat_tree`; the campaign: `load-first`, `pages-sync` |
| W5 | A sync that failed ends the session for every write; reads go on. | `a_sync_of_the_log_that_failed_ends_the_session_for_every_write`, `a_sync_of_a_page_file_that_failed_ends_the_session` |
| W6 | Neither the lock over what the store knows of itself nor the log's lock is held over a sync. What is held over a sync is a turn: that of the log's syncs, which go one at a time, so that a second waits for the first; and that of whoever replaces the manifest or records a write-back, which is only ever tried, and whose holder alone takes the journal's lock. | `no_lock_of_the_store_is_held_over_a_sync_of_the_log`, `no_lock_that_a_commit_or_a_reader_takes_is_held_over_the_syncs_of_a_write_back_and_of_a_base`, `a_commit_that_comes_while_the_log_is_rolled_is_taken_and_none_is_lost`, `a_commit_whose_append_was_taken_back_is_settled_with_no_lock_of_the_log_held` |
| W7 | A write-back is made in one order: the log durable up to its commit, the images written, their page files durable and named, the record appended, the journal durable. | `a_write_back_is_in_force_once_its_record_is_durable_and_an_open_applies_it`, `a_write_back_covers_no_commit_that_has_not_happened_and_one_at_a_time_waits`, `a_crash_at_any_moment_of_write_backs_leaves_the_state_of_the_records_that_are_durable`; the campaign: `log-first`, `pages-first`, `file-named-first`, `journal-sync` |
| W8 | A write-back whose images or record could not be written is not made, and is made again. | `a_write_back_that_could_not_be_written_is_not_made_and_is_made_again`, `a_record_whose_append_failed_waits_for_the_file_that_a_base_begins`, `a_write_in_flight_that_is_refused_is_the_answer_and_the_write_back_is_made_again` |
| W9 | The hand-over publishes the write-back's epoch. | `a_write_back_is_in_force_once_its_record_is_durable_and_an_open_applies_it`; `ledger`: `a_replaced_place_is_free_after_the_hand_over_where_no_state_is_held` |
| W10 | A base is the table as its last record left it, with a free map made from that table and its own pages; its pages are durable before its manifest; the base before stays whole until then. A layout that finds no place takes none. | `a_base_is_the_table_as_its_last_record_left_it`, `a_base_that_was_not_installed_leaves_the_one_before_in_force`, `a_crash_at_any_moment_of_bases_leaves_the_state_of_the_records_that_are_durable`; `base`: `a_table_page_that_did_not_change_stays_where_it_lies`, `a_place_that_is_held_above_the_last_taken_one_is_no_place_of_the_base`, `no_place_is_left_for_a_base_in_a_store_that_is_full`; the campaign: `base-as-recorded`, `clean-free-map`, `base-pages-first`, `base-kept`, `journal-cut` |
| W11 | The log is cut up to what a durable record covers, and has a file to turn to: a cut goes on, four rounds at most, until the log takes groups and a durable manifest names the file that it turns to next, also where a commit turned the log under it. `Ok` says that it ended so; where commits took each file as fast as it was made, or the log still has to turn behind turns that the file layer refused, it answers `Error::NotReady` and is made again. | `the_log_is_cut_up_to_what_a_durable_record_covers`, `a_cut_that_a_commit_turns_the_log_under_ends_with_a_file_to_turn_to`, `a_cut_that_one_commit_meets_in_each_round_ends_with_a_file_ready_and_a_turn_due`, `a_cut_whose_turn_is_refused_in_each_round_says_that_the_log_has_to_turn_first`, `a_file_of_the_log_that_no_record_covers_is_kept`, `a_crash_at_any_moment_of_cuts_of_the_log_loses_no_commit_that_was_durable`, `a_turn_whose_file_cannot_be_named_is_given_up_and_the_log_takes_groups_as_before`; `log`: `the_log_turns_to_another_file_and_drops_what_is_covered`; the campaign: `log-cut`, `ready-named` |
| W12 | Several writes of a write-back can be in flight at once, one where the options do not say (section 10); the first that is refused is the answer, and no run is taken up after it. | `the_writes_of_a_write_back_are_in_flight_together_up_to_the_limit`, `a_write_in_flight_that_is_refused_is_the_answer_and_the_write_back_is_made_again` |
| W13 | A replacement of the manifest that did not end is settled, and ends no session; until then nothing is written that only one of the two manifests would bring back, and every call that replaces the manifest settles it first. | `a_base_that_is_left_in_doubt_is_settled_by_the_next_call_and_ends_no_session`, `a_turn_of_the_log_that_is_left_in_doubt_is_settled_before_the_next_commit_is_appended`, `page_files_whose_naming_is_left_in_doubt_are_named_before_a_load_ends`, `a_call_that_comes_while_a_doubt_is_settled_takes_nothing`, `a_doubt_whose_manifest_cannot_be_read_stays_and_one_that_does_not_read_ends_the_session`, `a_doubt_whose_manifest_is_neither_of_the_two_ends_the_session`, `a_crash_while_a_base_is_in_doubt_or_is_settled_leaves_a_base_that_reads`; `files`: `a_manifest_is_replaced_whole`, `a_replacement_that_fails_says_how_far_it_got`; the campaign: `manifest-sync`, `dir-sync` |
| W14 | No commit waits for a turn. A commit turns the log itself, by the one append and with a file that is ready: behind its group where that fills the file, and before it where the file takes no group any more. With no file ready, a file that is full goes on taking groups past its size. Where the file takes none any more and no file is ready, the commit is refused by an error of its own, `Error::NoFileReady`, and is counted; it has changed nothing, and it is taken behind the next cut, in the same session. | `a_commit_turns_the_log_itself_where_a_file_is_ready_and_says_so_where_none_is`, `a_full_file_goes_on_taking_groups_while_no_file_is_ready`, `a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn`, `a_commit_that_comes_while_the_log_is_rolled_is_taken_and_none_is_lost`, `a_turn_is_counted_where_the_commit_behind_it_fails`, `a_crash_at_any_moment_of_a_turn_of_the_log_leaves_a_log_that_reads` |
| W15 | A pass over the table of a pin is made a part at a time: the making of a pin, the plan of a release and the release itself look at every place that the pin's state names, in parts of at most 4,096 places, with the lock over what the store knows of itself held for one part and let go of between two; the images of a pin's table are made with no lock held. A commit, which publishes under that lock, waits for one part and never for a table. | `write`: `a_commit_is_taken_between_two_parts_of_the_passes_of_a_pin_and_of_its_release`, `a_commit_that_is_made_while_a_checkpoint_is_made_is_no_part_of_it` (a commit that adopts a page is made between every two parts, and is taken); the tests of this crate take a part of five places, so every pass of theirs over a pin's table is made in several: `ledger`: `no_place_is_both_free_and_named_and_none_is_lost`; `write`: `a_crash_at_any_moment_of_a_pin_and_its_release_leaves_the_pin_whole_or_none`; `base`: `no_place_is_left_for_a_base_in_a_store_that_is_full` (the places of a pin's table are taken all or none, and its pages are made at them) |
| W16 | What a write-back wrote is in the pool from its hand-over on, with no read, as far as it was there before or is new. The pool is asked by place, and a write-back writes every image at a new place, so the new image comes in at its own place and takes no frame of the image before. Those that come in are said when the record is durable: the image of a page whose image before the pool holds then, and the image of a page whose number is new, which comes in as a page does that is read for the first time; together no more than the pool has room for beside the top, those that were there before first. A page that had an image which the pool does not hold stays out and is read when it is asked for, and so does a filler. The image before leaves the pool once its place is free (S9): at the hand-over where nothing but the store held the state before, and otherwise at the beginning of the first write-back after that state is let go of, unless a session was given the place in between, which then holds another image. Until then a view of the epoch before reads it as before. The frames of the images before leave first and the view keeps its top before the others come in, so a frame that comes in evicts what a read of its page would evict, and never a page of the top. They come in while the newest state is of the epoch of their write-back, with whatever commits adopted since: behind another hand-over, which may have written one of their places again, they stay out, and a read brings in what is asked for. Nothing comes in before the hand-over: a write-back that fails, is left unsettled or waits for its hand-over leaves no frame. A hand-over that cannot read its top answers the error behind its publication and brings in nothing of what it wrote: a read does. The pages of the top are kept as before (S7), and the images of a load or of an adoption come in by reads alone. | `write`: `what_a_write_back_wrote_is_read_behind_its_hand_over_with_no_image_from_a_file` (by the store's counts: no image from a file and none evicted for pages that are touched again; the images before gone from the pool, and kept for a view that is held until the next write-back begins), `a_pool_smaller_than_a_write_back_keeps_its_bound_and_brings_in_no_more_than_it_did` (a pool of eight frames and a write-back of 30 pages), `a_write_back_that_fails_or_is_unsettled_or_waits_leaves_nothing_in_the_pool`, `what_a_write_back_wrote_stays_out_of_the_pool_behind_a_hand_over_that_overtook_its_own`, `what_a_write_back_wrote_comes_in_behind_a_commit_that_adopted_a_page_meanwhile`, `a_place_that_a_load_was_given_since_it_was_free_keeps_its_frame_when_a_write_back_begins`, `a_hand_over_that_cannot_read_its_top_brings_in_nothing_of_what_it_wrote`, `a_write_back_keeps_the_images_of_its_top_from_what_it_was_given` (a page whose image before the pool did not hold is read from its file) |
| F1 | The last page number of every directory range of 1,042,441 numbers is the store's own. | `ledger`: `a_table_whose_lower_range_has_no_page_is_given_its_filler_by_the_next_write_back`; `a_write_back_that_crosses_a_directory_range_writes_the_filler_below_it` |
| F2 | Every directory range below the one with the highest page has a filler, and no other has one. | `a_write_back_that_crosses_a_directory_range_writes_the_filler_below_it`, `a_commit_that_adopts_a_page_beyond_the_border_is_given_its_filler_by_the_write_back_that_covers_it`, `a_crash_while_a_write_back_crosses_a_directory_range_leaves_no_range_without_a_page`, `a_making_whose_pages_lie_beyond_a_border_writes_the_filler_below_them`; `base`: `a_table_with_a_gap_of_a_whole_directory_page_is_not_laid_out` |

### 3.8 Pins (`write`, `ledger`, `recover`)

| Rule | What it says | Tests |
| --- | --- | --- |
| P1 | A pin holds one state of the table whole until it is released, also across a crash; its table is written as pages of its own, which share nothing. | `write`: `a_pin_keeps_its_state_through_write_backs_an_open_and_a_base_until_its_release`, `a_crash_at_any_moment_of_a_pin_and_its_release_leaves_the_pin_whole_or_none`, `what_a_held_state_and_a_pin_cost_in_places_and_in_memory`; `ledger`: `no_place_is_both_free_and_named_and_none_is_lost`; the campaign holds every state of a crash to the pins of its moment |
| P2 | The pages of a pin's table are durable before its record is appended, and the pin stands once the record is durable. What goes wrong before the record is appended leaves no pin and the places as they were; a sync of the record that is refused leaves it to the next open (`Error::Unsettled`). | `write`: `a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash`; `ledger`: `a_pin_that_finds_no_place_for_its_table_leaves_the_places_as_they_were`; the campaign: `pin-pages-first`, and its sessions under faults, where a pin whose record is in doubt stands or does not |
| P3 | A pin takes back, by name, the places that its state names and that a record has freed. | `write`: `a_pin_of_an_older_state_takes_back_what_a_record_freed_since`; `ledger`: `the_lack_of_each_rule_fails_a_sequence_of_its_own`, `a_ledger_that_does_not_keep_a_rule_is_found_out`; the campaign: `taken-back` |
| P4 | A write-back frees no place that the table of a pin names. | `ledger`: the same two; `write`: `a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash`; the campaign: `pinned-kept` |
| P5 | A release frees only what the pin alone held. | `ledger`: the same two; `write`: `a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash`; the campaign: `release-alone` |
| P6 | What a release frees is free only once the record of the release is durable. What goes wrong before the record is appended leaves the pin standing; a sync of the record that is refused leaves it to the next open (`Error::Unsettled`). | `write`: `a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash`; the campaign: `release-durable` |
| P7 | Whoever reads the pages of a pin holds a state like any other, also behind the release. | `write`: `whoever_reads_the_pages_of_a_pin_reads_them_behind_its_release_too` |
| P8 | The log is durable up to the last commit before anything of a pin is written: a pin that a crash keeps is of a commit that the crash keeps. | `write`: `a_crash_at_any_moment_of_a_pin_and_its_release_leaves_the_pin_whole_or_none`, `a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash`; the campaign: `pin-log-first` |

The models of the design derive the free places from what names a
place; the store holds them as state. So the account is held over whole
lives: `no_place_is_both_free_and_named_and_none_is_lost` runs 400
seeded lives of 80 steps (write-backs, loads, held states, pins of new
and of held states, releases, punches) beside an account that the test
keeps by itself, and after every step no place is free and named, none
is held that nothing names, and what a record says is what was asked
for. A life that fails is shrunk to the steps that still fail.

### 3.9 Holes (`write`, `ledger`, `space`, `files`)

| Rule | What it says | Tests |
| --- | --- | --- |
| H1 | A hole is made of a place only while the place is free, and the place is given to nobody while the punch works on it. | `write`: `free_places_are_given_back_as_holes_once_and_given_out_again`, `a_place_of_a_file_that_was_never_made_is_no_hole_that_a_call_made`, `a_place_that_a_held_state_names_is_no_hole_until_the_state_is_let_go_of`; `ledger`: `no_place_is_both_free_and_named_and_none_is_lost`, `the_lack_of_each_rule_fails_a_sequence_of_its_own`; `space`: `a_free_place_is_a_hole_from_its_punch_until_it_is_given_out`; the campaign: `punch-free`, and with a hole made wherever a place is free, `held-tables` and `free-places` |
| H2 | A hole is a free place like any other: nothing durable knows of it, and a crash at any moment of a punch leaves what it would leave without it. | `write`: `a_crash_at_any_moment_of_holes_leaves_the_state_of_the_records_that_are_durable`, `a_punch_that_fails_leaves_the_places_free_and_the_session_going`; the campaign punches in its sessions and behind a recovery |
| H3 | A file layer that makes no holes is asked once, and nothing is changed. | `write`: `a_file_layer_that_makes_no_holes_is_asked_once_and_nothing_changes` |
| H4 | The highest free places are punched first. The free places that a call is to punch are punched from the highest range of them down, a call of the file layer a range, and where one is refused none is made for the ranges of them below it; the places of the range that was refused count as no holes, whatever part of them the file layer made zeros of. A session is given the lowest free places first (S3): one that begins behind the call is given the places that the call left before those that it punched. | `space`: `a_free_place_is_a_hole_from_its_punch_until_it_is_given_out`; `write`: `free_places_are_given_back_as_holes_once_and_given_out_again`, `a_punch_that_is_refused_has_made_holes_of_the_highest_places_first`, `with_no_checkpoint_the_places_of_a_write_back_stay_and_the_rest_goes_back` |
| H5 | What the store has to spare is what its next write-backs do not take (`Store::give_back_spare`). Counted are the places that the write-backs and the tables of the pins of this session took. While no checkpoint stands on a pin of the store, as many free places stay unpunched as the last write-back took. While one stands, as many stay as were taken between the makings of the two newest checkpoints of this session, or since the newest where that is more, and at least a write-back's; a session that has not made two knows no such count and punches nothing. A making that is answered with an error is none for this count, whatever it left in its directory, and one that made copies is none (MK8): what was taken since the newest making runs on, and the rule keeps no less for it. The rule is about cost alone: whatever is punched, H1 and H2 hold. | `write`: `over_cycles_that_are_alike_nothing_is_punched_that_the_next_cycle_takes`, `the_room_of_a_cycle_that_was_heavier_than_those_behind_it_goes_back`, `with_no_checkpoint_the_places_of_a_write_back_stay_and_the_rest_goes_back`, `a_session_that_has_not_made_two_checkpoints_punches_nothing_while_one_stands`, `a_making_that_fails_with_its_names_in_the_checkpoint_is_no_making_for_the_count`; the campaign punches by the rule in its sessions |
| H6 | Room that needs none does not wait for a record that needs some: where the look of `give_back` at the markers is refused and the session goes on, what is free without it is punched all the same, and the look's error is answered behind the punch. So an error of `give_back` does not say that nothing was punched. Where the session has ended, before the call or in it (where it settles a doubt, or in its look), nothing is punched. | `write`: `where_the_look_is_refused_what_is_free_is_punched_and_the_error_answered`, `where_the_look_ends_the_session_nothing_is_punched`, `on_a_device_with_no_room_the_steps_bring_room_back` |

### 3.10 The store of a checkpoint, and inherited files (`write`, `make`, `files`, `space`, `base`)

| Rule | What it says | Tests |
| --- | --- | --- |
| CK1 | The store of a checkpoint stands on a pin of the store it is made of, and its manifest names the pin. The call makes the pin, of the newest state, and the pin has a marker. The checkpoint is at the last commit that was published when the call took the state: the state and the end of the log are taken at one moment, and the groups of the commits that no record covers are copied into the checkpoint's log up to that end. No write-back is made for it, and one that is in force and not handed over is waited for: the call answers `Error::NotReady` there and has made nothing. An error of the call does not say that there is no checkpoint: the call made again answers `Error::Exists` where there is one, and can fail as a making does. Whether a store that is there opens is its markers' to say, and so is whether its pin stands. | `write`: `the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited`, `a_checkpoint_is_at_the_last_commit_with_the_groups_that_no_record_covers`, `a_checkpoint_waits_for_the_hand_over_of_a_write_back_that_is_in_force`, `a_crash_at_any_moment_of_the_making_of_a_checkpoint_leaves_a_whole_one_or_no_pin` (a checkpoint that opens is at the commit it was made at); `log`: `a_sample_of_the_log_gives_the_groups_above_a_commit_up_to_its_moment`; `write`: `a_checkpoint_whose_making_fails_is_there_or_is_not_as_the_call_made_again_says`, `a_checkpoint_into_a_directory_that_another_has_locked_is_refused_each_time_it_is_asked`, `a_store_that_is_no_longer_at_its_path_makes_no_checkpoint`; the campaign: `groups-copied` |
| CK2 | A page file that a store inherited is read and nothing else: no place of it is given out, and none is made a hole. | The type: `files::Readable` has no call that writes, truncates or punches, and a store has nothing else of such a file. `write`: `the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited` (no byte of an inherited file changes through commits, write-backs, holes and a base); `base`: `the_free_map_has_no_page_for_a_file_that_the_store_inherited`; `space`: `a_free_place_is_a_hole_from_its_punch_until_it_is_given_out`; the campaign: its file layer keeps every change of a file through a handle of the store that inherited it as a violation (section 7) |
| CK3 | A file keeps its number in every store that inherits it, and a store's own page files have the numbers that are left; the 64th is refused by name. | `write`: `the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited` (a checkpoint of a checkpoint), `the_sixty_fourth_page_file_is_refused_by_name`, `a_checkpoint_that_has_written_no_page_is_made_a_checkpoint_of` |

### 3.11 The markers of the pins that checkpoints stand on (`mark`, `write`, `store`, `make`)

Whoever removes a checkpoint removes a directory and tells nobody. So a
pin that a checkpoint stands on has a marker: one file with a name in
each of the two directories. The store that holds the pin counts the
names, and the checkpoint opens only with a marker that says that the
pin is held.

```text
<store>/pins/<id>.mark          the marker of the store's pin <id>
<checkpoint>/stands/01.mark     the same file, under its second name
<checkpoint>/stands/02.mark     for a checkpoint of a checkpoint: the
                                marker that the store it was made of
                                stands on, and so on
<store>/pins/<id>.stand/        while the checkpoint is being made: the
                                directory that becomes its `stands`
```

A marker is text, and no file of the format: it has no header, and no
manifest lists it. Its first byte is `H` while the pin is held and `R`
once it is released. Behind it stand the pin's id, the ids of the pins
that the store which holds the pin stands on itself (the nearest first),
and the directory the checkpoint was made in, which is a hint for
whoever reads the file and is never read back.

| Rule | What it says | Tests |
| --- | --- | --- |
| MR1 | A marker says in its first byte whether its pin is held or released, and behind it which pin it is the marker of. All but the first byte is written once; the release writes one byte, so that its write cannot tear. | `mark`: `a_marker_reads_as_what_it_was_made_with`, `bytes_that_are_no_marker_read_as_none`, `the_names_of_markers_are_read_back_as_they_are_written`; `write`: `what_a_marker_reads_as_is_what_it_was_made_with` |
| MR2 | The marker and its name in the store are durable before the record of its pin, and the checkpoint is given the names of its markers by one rename, which is the last thing that its making makes. The names are made in a directory of the store that makes the checkpoint, beside the markers of its pins: the second name of the pin's marker, and for a checkpoint of a checkpoint one name more of each marker that the store stands on itself. A crash before the rename leaves a directory that does not open and holds no name of a marker, of this store's or of a store's behind it. A making that fails before the rename removes the names it made; what is left of them the next open of that store removes, and its look releases the pin. A making that fails behind the rename, at a sync of the two directories, has given the checkpoint its names: the pin stands, and a crash keeps the rename or undoes it whole. | `write`: `a_crash_at_any_moment_of_the_making_of_a_checkpoint_leaves_a_whole_one_or_no_pin` (in every state the pin stands exactly where the checkpoint opens, and no marker is left that no pin has), `a_checkpoint_whose_making_fails_is_there_or_is_not_as_the_call_made_again_says`, `a_crash_at_any_moment_of_the_making_of_a_checkpoint_of_a_checkpoint_leaves_no_pin_to_what_does_not_open` (with the first checkpoint removed behind the crash, the store's pin is held exactly where the second opens), `a_checkpoint_of_a_checkpoint_whose_making_fails_has_no_name_of_a_marker_where_it_does_not_open`, `the_names_that_a_failed_making_could_not_remove_stay_in_its_store_until_the_next_open`; the campaign: `marker-first`, `names-last` |
| MR3 | Whoever uses a marker holds a guard on it: the making alone until the checkpoint has its names, the store of a checkpoint a shared one for as long as it is open, also once its directory was removed under it, and a release alone. | `write`: `a_pin_is_released_at_the_next_look_once_its_checkpoint_is_gone` (a look leaves the pin of a checkpoint that is open with no directory), `the_store_of_a_checkpoint_opens_only_where_its_marker_holds_its_pin` (an open is not ready while a guard is held alone) |
| MR4 | The store looks at the markers of its pins by itself: when it is opened, before it makes a checkpoint, behind each hand-over and before it gives space back. With two names or more a checkpoint has the marker, or names that a making made lie in the store: of a checkpoint that is being made, or of one whose making failed before the rename and could not remove them, which count until the store is opened again. With one, the look asks for its guard alone, and where that is given no checkpoint is there and none can come to be. Nothing has to happen in the store for a pin to be released but one of these. | `write`: `a_pin_is_released_at_the_next_look_once_its_checkpoint_is_gone` (each of the four), `a_hundred_checkpoints_made_and_removed_with_no_write_back_between_leave_what_the_kept_ones_need`, `a_copy_of_a_checkpoint_opens_and_a_copy_with_its_links_kept_holds_the_pin`; the campaign: `one-name`, `guard-asked` |
| MR5 | A release writes into the marker that the pin is released and makes that durable before the record of the release is appended; the name of the marker is removed last. A directory that a crash brings back behind a release has a marker that says released and does not open. A store reads what its markers say when it is opened, and releases a pin whose marker says released whatever names it has. | `write`: `a_crash_at_any_moment_of_a_release_leaves_the_pin_or_what_it_held_free`, `the_store_of_a_checkpoint_opens_only_where_its_marker_holds_its_pin`; the campaign: `released-first` |
| MR6 | The store of a checkpoint opens only where its markers hold its pins: the first is there, says held and names the pin of the manifest; for each pin that it names behind it the next is there, says held, names that pin and the same pins behind it; and the directory holds those markers and no other. Each failure is refused by name (`Error::NotHeld`), before anything of the directory is read further or changed. | `write`: `the_store_of_a_checkpoint_opens_only_where_its_marker_holds_its_pin` (not there, no marker, says released, the marker of another pin, one marker more), `a_checkpoint_of_a_checkpoint_holds_every_marker_that_its_first_one_names` (the second not there, says released, of another pin, with other pins behind it; the two changed for one another, with pins of one id and of two); the campaign: `markers-hold` |
| MR7 | A pin without a marker is its caller's, and no look releases it. A pin with a marker is released by a look alone. A marker that no pin has is removed when the store is opened. A pin whose marker lost its name in the store is released by nothing, and the list of the pins shows it as one without a marker. | `write`: `a_pin_whose_marker_lost_its_name_in_the_store_is_shown_and_released_by_nothing`, `the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited` (`release_pin` refuses a pin with a marker), `a_crash_at_any_moment_of_the_making_of_a_checkpoint_leaves_a_whole_one_or_no_pin` |

What stands after a crash, or after a removal that was half made:

| What was left | What stands |
| --- | --- |
| the marker made, no record of the pin | a marker that no pin has: the open removes it |
| the pin stands, the marker has no second name | one name: the pin is released at the open, or at the next look of a session that went on |
| names of the markers made in the store, not yet moved into the checkpoint | they are no checkpoint's: the open of the store removes them and releases the pin; the pins of the stores behind are held by that store as before, and by nothing more |
| the manifest of the checkpoint durable, the names not moved in | a directory that never opens (`Error::NotHeld`) and holds no pin, of the store it was made of or of a store behind that; no making clears it, it is to be removed |
| the names moved in | the checkpoint, whole; its pin stands |
| a copy (MK8), in part or whole | one name at most: the pin is released by the look that the call makes before it answers, by the next look where that one found the turn taken, or at the open; what is there of the copy is no store, or a whole store that stands on no pin |
| a removal half made, the marker's name in the checkpoint gone | released once no open checkpoint holds the guard |
| a removal half made, the marker's name still there, in the checkpoint's `stands` or among names that a making left in its `pins` | the pin stands; the directory opens or does not, and is one to remove again |
| the word released durable, the record of the release not | the open reads the word and writes the record |
| the directory comes back behind a release | its marker says released: it does not open, and neither does a copy that kept its links |

A copy of a checkpoint's directory has files of its own and a marker of
its own, with one name, that says held: it opens, and nobody else
writes its files. It is whole only if the checkpoint stood while it was
copied. A copy that kept the links is more names of the same files and
of the same marker: it holds the pin as the checkpoint does.

A checkpoint of a checkpoint reads the page files of both stores behind
it, so it holds the markers of both pins: its first marker is that of
the pin it was made on, and names the pins behind it. The manifest
names the nearest pin and the markers the rest; the format has one
field for the pin and is not changed. Each store numbers its own pins,
so two pins of one chain may have one id: what tells two markers apart
that were changed for one another is then the pins that each names
behind it.

A store whose directory was removed, renamed or replaced while it was
open makes no checkpoint (`Error::Moved`): its files are linked by their
names. So the store of a checkpoint whose directory is gone reads on and
makes no checkpoint of itself.

## 4. What is durable, and the recovery

A commit appends its group and syncs nothing. `Store::sync_log` makes
every commit durable that has happened, and so does everything that has
to: a write-back for the commits it covers, a cut of the log for the
files it names closed.

A write-back is one call, `WriteSession::carry_out`, in this order (W7):

1. The log is synced up to the commit that the write-back covers.
2. The images are written, sorted by place; those that lie one behind
   the other are one write, and as many writes are in flight as the
   options say, which is one where they say nothing (W12).
3. A page file that the store did not have is named by a durable
   manifest, and the page files that were written are synced.
4. The record is appended to the journal, and the journal is synced.

Before step 4 has answered nothing names the images, and a crash leaves
them in places that are free. Once it has, the write-back is in force:
an open applies its record. The hand-over publishes it to the readers,
and a place that it replaced is free once no view that is held names it
(S9).

A base (`Store::base`, W10) is the table as its last record left it,
without the pages that commits adopted since, whose groups bring them
(RC2). Its free map is made from what that table and the base's own pages
name. Its pages are written and synced, the file that the journal goes on
in is made durable with its name, and the manifest is replaced whole.
Until that manifest is durable the base before is in force and nothing of
it has moved; once it is, the journal's file before it is removed, the
files of the log that a record covers are named no more, and the pages
that only the base before named are free.

The log turns to a file that was made for it beforehand (L3). That file
holds its header alone, is durable with its name, and is named, open, by
a durable manifest before the log can turn to it. The turn is then one
append, of the file's start record, which says where the file before it
ends and which commit it comes after: no sync, and no manifest. The
commit whose group fills the file (`Options::log_file_bytes`) makes that
append behind its group, and a commit that finds a file which takes no
group, since an append to it failed, makes it before its group (W14).
With no file ready, a file that is full goes on taking groups past its
size: no commit is refused or waits for that. A commit that finds a file
which takes no group and no file ready is answered `Error::NoFileReady`.
It has changed nothing, and it is taken behind the next cut.

The log is cut by `Store::cut_log` (W11), which also makes that file
where none is ready. A cut that finds a file ready, no turn due, no file
covered and no replacement of the manifest in doubt makes no call of the
file layer. Any other makes the log durable, turns it where a turn is
due and a file is ready, makes the file to turn to next where none is,
and, where it made a file or a file is covered, replaces the manifest
once: with that file, with every file that the log turned from named
closed where it is durable to its end, and without the files whose every
commit a durable record covers, the record of a write-back that waits
for its hand-over included. It goes on until the log takes groups and
has a file to turn to. An open leaves none, so the
first cut of a session that finds a turn due replaces the manifest
twice where no commit turns the log meanwhile: once to name the file,
and once behind the turn to it, with the next. A commit goes on through
all of it (section 8); one that turns the log while the cut is under way takes the
file that was ready, and the cut makes another in a round more, with a
manifest more. A cut makes four rounds at most. Where it answers `Ok`,
the log takes groups and has a file to turn to. Where commits took each
file as fast as it was made, it answers `Error::NotReady`, with the log
taking groups and no file ready, and is made again. It answers so as
well where the file of the log takes no group any more and the file
layer refused the turn in each round that turned: a file is ready then
and the log is still to be turned, which the next commit does, or the
cut that is made again. The journal is cut by the base only.

Between a turn and the next sync of the log, the file that the log
turned from can hold groups that are not durable. So a sync of the log
covers it before the file that takes groups; a manifest names it closed
only once it is durable to its end, and names no file to turn to behind
it until then, so that the last two files of the log are the only ones
that can be open (L7). An open takes nothing from a file that the
manifest names with its header alone and whose first record is cut or
does not hold its checksum: the log did not turn to it, or the turn was
lost, and the log ends in the file before it, whether that file is open
or closed. A base that is made between a turn and the next sync of the
log leaves just that: the file before is named closed, where it is
durable to its end, and the file that takes groups is named with its
header alone. Such a file is the last that a manifest names, and a first
record in it that is whole and is no start record is refused: no crash
leaves that. A start record that is whole is followed only where it goes
on from the end of what was read. Where it does not, behind a file that
is open, the log ends there: the end of that file was lost, or the turn
was given up, its append answered as failed, and the log went on in the
file before. Behind a file that is closed it is damage (L8).

An open is the recovery (RC1 to RC5): it reads the base, applies the
records of the journal behind the base's position, and takes from the
log, from the position of the base on, the groups of the commits above
the last covered one, whose adopted pages enter the table. The file of
that position is the first it reads, and a group begins at the position
or the file ends there. It refuses a store whose pages cover a commit that
the log does not have, and one whose log begins above the commit that
the pages cover. Then it writes: a file of the log that begins with the
groups it kept, a file of the journal that begins with the records that
no base holds yet, both durable with their names, and one replacement of
the manifest that names them. It makes no file for the log to turn to:
the first cut of the session does. The files of the session before are
removed after that, with the page files that no manifest names. So a
session
appends only to files that it made (L2, JL2), and an open that is crashed
at any moment leaves what the next open takes.

A pin is made in this order (P8, P1, P2): the log is made durable up
to the last commit, which the state is at or below, so that no crash
keeps the pin and loses the commit that its state was published at; the
table of the state is laid
out as pages of the pin's own, and they are written; the page files they
lie in are named by a durable manifest and synced; the record of the pin,
with the places of its directory and the places it takes back, is
appended to the journal, and the journal is synced. The running store
has the places of those pages as taken from their layout on; to a crash
they are free until the record is in the journal, since nothing durable
names them before. Before the record is appended there is no pin and
never will be. Once the sync has answered, the pin stands: an open finds
it in the journal, or in the manifest of a base that was made since, and
reads its table. Between the two a crash keeps the record or loses it,
and so it is behind a sync that was refused, which is `Error::Unsettled`
and ends the session: the open says whether the pin stands, and takes
its places as it finds them. A release is one record, appended and
synced, and only then are its places free in the running store (P6); a
crash between its append and the answer of its sync, and a sync that was
refused, leave the pin standing or released, as the open finds the
record. An open reads the table of no pin that a later record released,
since its pages may hold anything by then: for such a pin it takes the
lists of the two records as they are (RC6).

A hole needs nothing durable (H2): a place that is punched is free, so
nothing that a crash keeps names it, and whether the crash keeps the
punch, loses it or keeps a part of it, the place is free and holds what
no one reads.

A checkpoint is at the last commit that was published when its call
took the state, and nothing of the store it is made of is written for
that but the pin: no write-back is made. The log is durable up to that
commit before the pin's record (P8). The pin holds the table of the
state, with the pages that the commits above the covered one adopted.
The groups of those commits are copied out of the log, up to the end
that was taken with the state, into the first file of the checkpoint's
own log, which is durable before the checkpoint's manifest is given its
name. An open of the checkpoint takes them as any open takes the groups
above the covered commit (RC1, RC2), and finds the pages they adopt in
its table (RC4).

The store of a checkpoint is durable as a store that is made is (MK7):
its manifest is the last thing given a name. From that rename on the
directory may be a store, also where the call that made it answers an
error: the name was not made durable, or the open of the store that was
made failed. The call made again answers `Error::Exists` where the store
is there. Where it is not, it makes the checkpoint or fails as a making
does, with the file layer's error or with `Error::Locked` while another
holds the lock of the directory, and that answer says no more than the
first. The pin it stands on is the other store's to keep, in that
store's journal. Nobody has to know whether the directory holds a
store: the pin stands for as long as its marker has a name there, and
the store that holds it releases it at its next look once it has none
(section 3.11). A store that is there without the marker's name does
not open.

## 5. When the file layer fails

The answers follow `transactions.md` CM9 and `disk-full-and-backup.md`
DF4, DF7, DF8 and DF8a.

| What failed | The answer | The session |
| --- | --- | --- |
| The append of a commit's group, and the group is not in the file (CM9 (b)) | `Error::CommitFailed`: the commit has not happened and never will. Where the append was taken back, the file is made durable as it is before that is answered, so that no crash brings the group back; where that sync is refused the log cannot tell, which is the third row | goes on; the next commit turns the log first, by one append, where a file is ready. Where none is, it is `Error::NoFileReady` with nothing changed, until a cut has made the file and turned to it |
| The same, and the whole group is in the file as it was given (CM9 item 2) | `Ok`: the commit has happened | goes on; the log turns behind that group where a file is ready, and before the next group otherwise |
| The same, and the log cannot tell (CM9 (d)) | `Error::Unsettled` | has ended; the open settles it |
| A sync of the log (DF8) | `Error::Io` | has ended: `Error::Ended` for every commit, load, write-back, base and cut; reads go on |
| A write of a load or of a write-back, a file that could not be made (DF7) | `Error::Io`: nothing names what was written, and the places are free again | goes on; the write-back is made again |
| A sync of a page file (DF8) | `Error::Io` | has ended |
| The append of a write-back's record | `Error::Io`: the write-back is not made | goes on; the journal takes no record before a base has begun another file, and a write-back is `Error::NotReady` until then |
| The sync of a write-back's record | `Error::Unsettled`: whether it is in force is not known | has ended; the open settles it |
| The one append of a turn | none of its own: the commit whose group filled the file has happened all the same, and a cut goes on. A commit that had to turn first is `Error::NoFileReady` | goes on in the file the log has. The file that was ready is ready no more: the next manifest names it no more, an open takes nothing from it, and a cut makes another |
| A base or a cut of the log, before the manifest is given its name (DF7) | `Error::Io` or `Error::NotReady`: the manifest before is in force, and what was made for the new one is removed | goes on; it is made again |
| The rename of a new manifest, or the sync of its name (DF8a) | `Error::NotReady`: the replacement is in doubt | goes on; the next commit, load, write-back, base or cut settles it first, and is `Error::NotReady` with nothing taken while it cannot (W13). A manifest that then does not read, or is neither of the two, is damage: the session has ended |
| A write of the pages of a pin's table, or the append of its record | `Error::Io`: there is no pin, and its places are free again | goes on; behind a failed append the journal takes no record before a base has begun another file |
| The sync of the log before a pin, or of a pin's page file | `Error::Io`: there is no pin | has ended |
| The sync of a pin's record, or of the record of a release | `Error::Unsettled`: whether the pin stands is not known | has ended; the open settles it, and the pin's places are as the open finds them |
| The append of the record of a release | `Error::Io`: the pin stands | goes on, as behind a pin's record |
| A punch | `Error::Io`: the places that were not punched are free as they were, and so are those that were | goes on; where the file layer answers that it makes no holes, that is no failure: the call says so and the file layer is not asked again |
| The marker of a checkpoint's pin: its making, its write, its sync, the sync of its name | the file layer's error: there is no pin, and the marker is removed where it was made | goes on |
| The pin of a checkpoint | as a pin: `Error::Io` and no pin, with the marker removed; or `Error::Unsettled`, with the marker left for the open, which releases a pin that stands with a marker of one name | as behind a pin |
| The making of a checkpoint, before its manifest is given its name | the file layer's error: the directory is no store, and a making clears it. A directory that the making refuses by name (`Error::Locked` while another holds its lock, `Error::NotAMaking`) is left as it was | goes on; the call looks at the markers before it answers, and the pin, whose marker has one name, is released |
| The rename of a checkpoint's manifest or the sync of its name | the error as it is. The directory may be a store all the same: the call made again answers `Error::Exists` where it is. Such a store has no marker and never opens (`Error::NotHeld`): it is to be removed | goes on; the pin is released as above |
| The names of a checkpoint's markers, their rename into the checkpoint, their sync, or the open of the store that was made | the error as it is. Where the checkpoint has the names of its markers the directory is a store that an open reads; where it has none, one that never opens | goes on; the pin stands where the checkpoint has its names, and is released by the look of the call where it has none. Where the names could not be removed from the store that made them, the pin stands until that store is opened again |
| A look that finds a checkpoint gone: the word in the marker, its sync, the append of the record | `Error::Io` from `give_back`, which has punched what was free without the release (H6), and from `checkpoint`, which made nothing; a hand-over and an open answer as if there had been no look. The pin stands, and the next look does it again, behind a base where the append of the record was refused | goes on |
| The sync of the record of a look's release | `Error::Unsettled`, also from an open, which then has no store to give; a hand-over answers its view, and the call after it says that the session has ended | has ended; the open settles it |
| An open | the file layer's error, or `Error::Damaged` and its kin by name | there is none; the next open recovers the same store |

A full device is no case of its own: it is the refusal of the operation
that needed room (`lignin_io::sim::Fault::Enospc`), and
`a_fault_at_any_operation_of_a_life_leaves_a_store_that_agrees_with_what_it_was_told`
has each operation of a life of commits, loads, write-backs and a base
refused in turn, as an error of the device and as a full one, and holds
the store that is opened behind it to what the session was told.

`a_fault_at_any_operation_of_a_life_with_checkpoints_leaves_no_checkpoint_half_open`
does the same with a life that makes two checkpoints, removes the first
and goes on. Behind each refusal the store goes on, or it says that it
has ended and opens again; the directory of the second checkpoint is a
store at the state it was made of, with its pin held, or it does not
open; and once the checkpoints are removed and a look is made, the store
has no pin and no marker (a marker whose removal was refused lies there
until the next open, with no pin), as many places are taken as before the
checkpoints, and a write-back is taken.

### 5.1 A device with no room, and room that hangs on pins

What checkpoints hold is in the page files of the store they were made
of. It comes back only through the release of their pins, and a release
needs room: a byte in the marker, and a record in the journal of four
bytes for each place it frees. A caller that keeps a reserve for a full
device (`disk-full-and-backup.md` DF13) keeps it for that record too. The
store keeps none of its own: it leaves the names of a caller's reserve in
its directory alone, as it leaves every name that is not its own, no
checkpoint takes such a file along, and it answers every refusal for room
with an error whose source is the file layer's, which says that the
device is full. The steps, with no room on the device:

1. **Remove the checkpoints that are not needed,** those that do not open
   among them. A removal needs no room.
2. **`Store::give_back`.** It looks at the markers and finds the
   checkpoints gone. Where it has no room for the release, it punches
   what is free without it all the same (H6): a hole needs no room, and
   what a hole gives back is room for the record. It answers the error
   of the look, and the pins stand: an error of this call does not say
   that nothing was punched. Where the session has ended, before the
   call or in it (where it settles a doubt, or in its look at a sync
   that was refused), nothing is punched, and the store is to be opened
   again.
3. **Where that gave no room, the caller lets its reserve go.**
4. **Where the append of the record was refused, a base** (`Store::base`):
   the journal takes no record before a base has begun its next file, and
   the store says so (`Error::NotReady`). A base lays its pages in free
   places and needs room for a file of the journal and for a manifest.
5. **`Store::give_back` again.** The pins are released, what they alone
   held is free, and it is given back.

`on_a_device_with_no_room_the_steps_bring_room_back` makes them on a
device whose capacity is what its files hold, and
`where_the_look_is_refused_what_is_free_is_punched_and_the_error_answered`
has the append of the record refused. The simulated device counts the
lengths of its files, so a hole gives it no room back and a write over
bytes that are there needs room: the tests hold the steps and the places
that were punched, and not the bytes of a device. Section 14 has
those: `on_a_given_device_that_is_full_the_steps_bring_room_back` makes
the steps by hand on a file system that it fills until no write is
taken.

## 6. The tests of today's log beside this store's

Every test of `lignin-store/src/wal/tests/crash.rs` and
`wal/tests/faults.rs` has its counterpart here, or the reason there is
none. The names on the right are in `v2::log::tests` unless they say
`write`, which is `v2::write::tests`.

| Today's test | Here |
| --- | --- |
| `every_state_a_crash_can_leave_reads_as_the_items_that_were_appended` | `every_state_a_crash_leaves_reads_as_the_first_groups_and_all_that_were_durable`, `every_state_a_crash_can_leave_of_long_sessions` |
| `a_database_goes_on_through_one_crash_after_another` | `write`: `a_store_goes_on_through_one_crash_after_another`; the lineages of the campaign |
| `a_power_cut_at_any_operation_of_a_first_roll_leaves_a_log_that_reads` | `write`: `a_crash_at_any_moment_of_a_turn_of_the_log_leaves_a_log_that_reads`, `a_crash_at_any_moment_of_cuts_of_the_log_loses_no_commit_that_was_durable` |
| `an_append_that_was_taken_back_is_cut_off_by_the_next_sync_and_comes_back_in_no_crash_after_it` | `a_group_whose_append_failed_is_not_in_the_log_and_never_will_be`: the file is synced as it is before the failure is answered |
| `a_cut_that_cannot_be_made_durable_leaves_the_append_unsettled` | `an_append_that_cannot_be_settled_ends_the_log`; `write`: `a_commit_whose_append_cannot_be_settled_ends_the_session` |
| `an_append_that_stays_in_the_file_is_in_the_log_exactly_when_all_of_it_is_there` | `a_group_whose_append_failed_is_not_in_the_log_and_never_will_be`: nothing, a part, and all of the group |
| `nothing_is_appended_behind_a_failed_append_until_the_cut_is_made` | the same test: the log asks for its turn; `with_no_file_ready_the_log_does_not_turn_and_says_so`; `write`: `a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn` |
| `an_append_that_a_manifest_has_cut_off_is_settled_whatever_a_later_sync_does` | `the_log_turns_to_another_file_and_drops_what_is_covered`: a file that the log turned from is named closed at the length of its groups, and nothing behind that length is read |
| `a_roll_goes_on_until_the_log_has_a_file_that_takes_items_and_one_to_turn_to` | `write`: `the_log_is_cut_up_to_what_a_durable_record_covers` (the first cut of a session, which finds a turn due and no file ready, makes the file, turns to it and makes the next), `a_commit_turns_the_log_itself_where_a_file_is_ready_and_says_so_where_none_is`, `a_turn_whose_file_cannot_be_named_is_given_up_and_the_log_takes_groups_as_before` |
| `an_append_that_cannot_be_settled_ends_the_session` | `write`: `a_commit_whose_append_cannot_be_settled_ends_the_session` |
| `the_log_says_that_a_sync_failed_and_makes_none_to_say_so` | `a_sync_that_failed_ends_the_log`; `write`: `a_sync_of_the_log_that_failed_ends_the_session_for_every_write` |
| `a_sync_that_fails_is_never_made_good_in_its_session_and_the_next_writes_the_file_again` | `write`: `what_a_sync_that_failed_left_is_written_again_by_the_next_session_and_is_durable_then` |
| `a_file_of_an_earlier_session_is_written_again_until_it_is_durable` | the same test. Here an open copies what it keeps into a file of its own and never writes or syncs a file of an earlier session (L2). |
| `a_turn_that_fails_leaves_the_log_where_it_was` | `a_turn_whose_append_fails_leaves_no_file_ready`; `write`: `a_turn_whose_append_is_refused_leaves_the_commit_and_the_log_as_they_are`, `a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn`, `a_turn_of_the_log_that_is_left_in_doubt_is_settled_before_the_next_commit_is_appended` |
| `a_file_that_cannot_be_created_or_named_or_deleted_leaves_the_log_as_it_was` | `a_file_that_cannot_be_made_leaves_the_log_as_it_was_and_uses_up_no_id` |
| `a_fault_at_any_operation_of_a_session_leaves_a_log_that_agrees_with_what_was_reported` | `write`: `a_fault_at_any_operation_of_a_life_leaves_a_store_that_agrees_with_what_it_was_told` |
| `faults_and_crashes_as_they_fall_leave_a_log_that_agrees_with_what_was_reported` | the runs of the campaign that inject faults (section 7) |
| `what_does_not_fit_in_memory_is_an_error_of_the_reader` | None as a test: the reader answers `Error::Damaged` for a file whose length is no `usize`, which no file of a 64-bit machine has. |
| `an_append_that_leaves_other_bytes_is_settled_by_what_a_recovery_would_take_of_them` | `a_group_whose_append_failed_is_not_in_the_log_and_never_will_be`: bytes of the group's length that are not the group's are no group |
| `a_creation_that_is_refused_again_and_again_uses_up_no_log_file_id` | `a_file_that_cannot_be_made_leaves_the_log_as_it_was_and_uses_up_no_id` |
| `a_log_file_id_is_used_up_by_a_file_that_is_found_under_it` | `a_file_that_a_failed_creation_could_not_remove_uses_up_its_id`, here and in `v2::journal::tests`. An open removes every file that no manifest names before it makes one (RC5), so a file is found under an id only where a creation of the session left it. |
| `a_creation_passes_over_the_file_that_a_failed_one_could_not_remove` | the same tests; for a page file, whose number cannot be passed over, `write`: `a_page_file_that_a_failed_creation_could_not_remove_is_made_again` |
| `an_open_removes_what_a_creation_passed_over_and_what_it_made` | `write`: `a_crash_at_any_moment_of_an_open_leaves_what_the_next_open_takes`, `a_page_file_that_no_manifest_names_is_removed_by_the_open_and_made_again` |
| `log_file_ids_run_out_at_the_largest_one_and_do_not_begin_again` | None as a test: the id after the largest is `Error::Damaged`, by the name of the ids that are used up. |

## 7. The crash campaign

The campaign is `lignin_testkit::crash::v2`, and its module
documentation is the contract: what is run, what a recovered state is
held to, what a violation is, and what is not in it. It stands beside the
campaign of today's store ([`crash-tests.md`](crash-tests.md)) and takes
its choice of crash plans.

```text
cargo run --release -p lignin-testkit --bin lignin-crash -- v2 run --points 1000000 --jobs 4
cargo run --release -p lignin-testkit --bin lignin-crash -- v2 seed --seed 4711
cargo run --release -p lignin-testkit --bin lignin-crash -- v2 planted
```

A run is a function of its seed and of the options that shape it, on
every machine. It makes a store, and then lives a few sessions of drawn
operations on it: commits with and without a load that they adopt, loads
that are dropped, a load that is under way while a write-back takes its
places, syncs and cuts of the log, write-backs that write pages again,
write new ones, give pages up, move nodes, name a top and set, keep or
give up the root of the flat tree, hand-overs that are made at once or
after other operations, bases, views that are held and read back later,
pins of the newest state and of states that a view holds, their
releases, and holes of free places. The file system is frozen at every operation that changed what a
crash can leave. Every state that the crash plans leave of such an image
is opened, and the store that the open returns is held to the model: the
commit it is at and the write-backs in force are among those that the
moment of the image allows, and it has the pages of exactly that state,
with their bytes. The pins that stand in it are those that were answered
as made, less the one whose release was under way, and at most the one
that was being made beside them; each reads the page numbers of the
state it was made of, with the bytes of every page, and each is of a
commit that the store is at or beyond: the model knows the commit that
a pin's state was published at. One state in eight
goes on with a commit, a write-back, holes of every place that is free
then, a cut and a base and is opened once more, and half of those
release a pin or make one on the way; one in sixteen of the others is
given a record of a kind that this version does not write, and has to be
refused with nothing changed; and a few of each lineage go on as lineages
of their own, two crashes deep. Two runs in four inject no fault, one
fails syncs, and one fails every kind of operation. One run in three has
files of the log that are full at their first group: there the commit
behind a cut turns the log behind its group, with nothing synced, so
that a turn can fall between any two groups. A run counts the commits
that turned the log and the turns that its cuts made.

A lineage has up to five stores: the first, and checkpoints that are
made of it and of one another. A session makes a checkpoint of its store
now and then and lives in it at once, as a session lives in any store;
one in four is made on another file system, to which no file is linked,
and is made of copies. A checkpoint that stands is opened and lived in
again, the directory of one is removed name by name with nothing made
durable and nobody told, also under its open store, and the removals are
made durable by a sync of the directory above. In every state that a
crash leaves every store is opened, in the order they were made in or
the last first, and each that opens is held to its own model. Beside
that, a checkpoint that was answered as made opens until its removal
begins; a directory that opens as a checkpoint has its pin in the store
that it was made of, which reads the state the checkpoint was made at,
so that a directory which a crash brings back behind its removal opens
only while its pin stands; no pin is kept for a checkpoint that does not
open, unless one that was made of it opens or its directory is being
removed; and behind what the first store does after its recovery, the
holes of every free place among it, every checkpoint that stands is
read again. A run counts the checkpoints it made, those of a checkpoint
and those of copies, the ones it entered and removed, and the states in
which a checkpoint opened.

The file layer of the sessions holds the stores to what they share, by
the file and not by its name: no handle that was opened in the directory
of a checkpoint writes, appends to, punches or sets the length of a file
that the checkpoint inherited; nobody writes or punches a place that a
checkpoint which stands names in such a file; and nobody sets the length
of a file that has two names. A call that does is passed on and is a
violation of a kind of its own. What a store writes into a marker
through the marker's guard is a write boundary like any other.

A campaign's stores have one write of a write-back in flight, the
store's default, and a run is then one thread and a function of its
seed. `--writes N` gives them more: threads of the store write the
images of a write-back, the order in which their writes come to the file
layer is theirs, and a run is no function of its seed any more. It is
held to the same rules.

`lignin-crash v2 planted` is the campaign's own acceptance test. It
plants 40 defects, one at a time, and requires each to be found by a
violation of a kind the defect makes, in a run whose seed is clean with
nothing planted: 35 rules of the store that the feature `planted` of
`lignin-store` lets a test take out, and five syncs that the file layer
reports and does not make.

| Defect | What is taken out or lied about | Design | How the campaign finds it |
| --- | --- | --- | --- |
| `reserved` | S2: a place that a session was given is reserved for it | 2.6 | the store's account of its places refuses the write-back that is recorded |
| `free-places` | S9: a place is given out only where it is free | 2.6 | the same |
| `held-tables` | S9: a place that a held view names is not free | 2.6 | a view that was held reads another page's image |
| `manifest-last` | MK3 | 2.7 | a state of the making opens as a store and has not the files its manifest names |
| `known-kinds` | L6, JL6: a kind that is not known is no end | the format's Z4 | the store opens where it was to be refused |
| `log-first` | W7: the log before the record | 2.7, 1 | the open refuses a state whose pages cover a commit the log does not have |
| `pages-first` | W7: the images before the record | 2.7, 1 | a page of a recovered state is not read |
| `load-first` | W4: the images of a load before the adoption | 2.7, 3 | the same |
| `file-named-first` | W4, W7: a page file is named before a record names a place in it | 2.7, 1 | the open refuses a table that names a place in a file the manifest does not name |
| `base-as-recorded` | W10: the base without the pages adopted since | 2.7, 2 | a state has the page of a commit it is not at |
| `clean-free-map` | W10: the free map from the base's own table | 2.7, 2 | the open refuses the free map |
| `base-pages-first` | W10: the pages of a base before its manifest | 2.7, 2 | the open does not read the base |
| `above-covered` | RC2: only the commits above the covered one bring their pages | 2.7, 3 | a state has a page that a write-back gave up, or the log is refused |
| `log-cut` | W11: the log is cut only where a durable record covers | 2.7, 4 | the open refuses a log that begins above the commit the pages cover |
| `journal-cut` | JL3: the journal is cut only behind a durable manifest | 2.7, 4 | the manifest in force names a file of the journal that is gone |
| `base-kept` | W10: the base in force keeps its places | 2.7, 4 | the open reads another page where the directory of the base was |
| `ready-named` | L3: the log turns only to a file that a durable manifest names | 2.7, 4 | the manifest of a base behind the turn does not read: it names a file of the log that no manifest counted; or a state is before a commit that was durable |
| `before-first` | L7: a sync of the log covers the file that the log turned from | 2.7, 4 | the open refuses a state whose pages cover a commit the log does not have |
| `closed-once-durable` | L7: a file that the log turned from is named closed only once it is durable to its end | 2.7, 4 | the open refuses a file of the log that is shorter than the manifest says |
| `start-goes-on` | L8: an open follows a start record only where it goes on | 2.7, 4 | a state has not the pages of commits that the open passed over |
| `pinned-kept` | P4: a write-back frees no place that the table of a pin names | 4.7 | the store's account of its places refuses the release of the pin |
| `taken-back` | P3: a pin takes back what its state names and a record freed | 4.7 | the open refuses the record of the pin |
| `release-alone` | P5: a release frees only what the pin alone held | 4.7 | the store's account refuses the next write-back, or the open refuses the record of the release |
| `pin-pages-first` | P2: the pages of a pin's table before its record | 4.7 | the open does not read the table of a pin that stands |
| `pin-log-first` | P8: the log before a pin's record | 2.7 | a pin stands in a state of a crash that is at a commit below the one the pin's state was published at |
| `release-durable` | P6: what a release frees is free only once its record is durable | 4.7 | a pin stands in a state of a crash that was answered as released |
| `punch-free` | H1: a hole is made of a place only while it is free | 4.8 | a view that was held, or a page that a commit adopts, reads zeros |
| `marker-first` | MR2: the marker of a pin is durable, with its name, before the pin's record | 4.7 | a pin stands in a state of a crash with no marker, as a pin of the store's caller that nobody made |
| `names-last` | MR2: a checkpoint is given the names of its markers last | 4.7 | a store keeps a pin for a checkpoint whose directory does not open |
| `one-name` | MR4: a look releases a pin only where its marker has one name | 4.7 | a checkpoint that was made does not open |
| `guard-asked` | MR4: a look releases a pin only where it is given the marker's guard alone | 4.7 | the pin of a checkpoint whose directory was removed under its open store is released |
| `released-first` | MR5: the marker says released before the record of the release | 4.7 | a directory that a crash brings back behind its removal opens, and the store that it was made of keeps no pin for it |
| `markers-hold` | MR6: the store of a checkpoint opens only where its markers hold its pins | 4.7 | the same |
| `groups-copied` | CK1: the groups of the commits that no record covers are copied | 4.7 | a checkpoint that was made is at the commit that the pages cover, and the store was at a later one |
| `copy-synced` | MK8: the files of a copy are durable before its manifest | 4.7 | a page of a checkpoint that is made of copies is not read in a state of a crash |
| `log-sync` | a sync of the log behind its first | W1 | a state is before a commit that was reported durable, or the open refuses a file of the log that was named closed and is shorter than the manifest says |
| `journal-sync` | a sync of the journal behind its first | JL1 | a state has fewer write-backs than were in force |
| `pages-sync` | every sync of a page file | W4, W7 | a page file of a recovered state is no file of the store |
| `manifest-sync` | the sync of the new manifest before its rename | W13 | the manifest of a state does not read |
| `dir-sync` | the sync of the store's directory | MK1, W13 | a state of the making is neither no store nor the store |

The one rule that is not planted there is RC1's position in the journal
(section 3.6).

Beside the campaign, the making of a checkpoint, of a checkpoint of a
checkpoint and of a copy, and the release of a pin, are crashed at every
change with every plan by `lignin-store`'s own tests (MK7, MK8, MR2,
MR5), and each call of the file layer is failed in them in turn.

## 8. Locks, threads and syncs

The store starts no thread of its own, and none of its calls waits for
time: a store that nothing calls does nothing. The one exception to "no
thread" is inside a write-back whose `Options::writes_in_flight` is more
than 1: it has up to that many threads write its images and joins them
before it goes on (W12). With 1, the default, the thread that makes the
write-back writes them itself (section 10).

Neither the lock over what the store knows of itself nor the log's lock
is held over a sync (W6). The first is held over no call of the file
layer. The log's lock is held over an append and over no sync; a sync of
the log is made outside it through a handle that the syncer took under
the lock. What is held over a sync is a turn, and there are two. The
syncs of the log have one and go one at a time: a second sync of the log
waits for the first. That is the one path of every sync of the log: the
sync that settles an append which was taken back and the syncs of a cut
take it as well. The one append of a turn of the log is made under the
log's lock, like the append of a group. Everything that replaces the
manifest or appends a record to the journal has the other turn, which is
only ever tried, never waited for: a call that finds it taken answers
`Error::NotReady`. That is a write-back, a base, a cut of the log, the
end of a load that has a page file named, a pin and its release, and
the pin of a checkpoint; the call that makes holes takes it too, so
that it meets no replacement of the manifest in doubt. Its holder keeps it over the syncs it makes, and
alone takes the journal's lock. So a reader goes on whatever is in a
sync, and a commit waits for no sync of a write-back, of a base or of a
cut of the log (W14), with one exception: a commit whose append was
taken back has the log made durable before it answers (section 5), and
waits its turn for that sync. While a replacement in doubt is settled, a
commit takes nothing and says so. The tests of W6 show it by holding
each sync of those calls in turn and making a commit and a read from
another thread meanwhile.

What a commit waits for under the lock over what the store knows of
itself is short by its construction but for one thing: a pin, its
release and the pin of a checkpoint look at every place that a state of
the table names, which is every page of the store. Those passes are
made a part at a time (W15): 4,096 places in one hold of the lock, the
lock let go of between two parts, and the 4 KiB pages of the pin's
table made with no lock held. Whoever makes a pass has the turn, so no
record is made beside it, and holds the state, so a place that the
state names keeps the state it is in from one part to the next. A
commit takes the log's lock and then that lock, and the call that
makes a checkpoint takes its state and the end of the log in the same
order, under the log's lock, and holds neither over a call of the file
layer.

The syncs a call makes, as
`a_commit_makes_no_sync_and_every_other_call_as_many_as_its_order_asks_for`
counts them:

| Call | Syncs |
| --- | --- |
| a commit, also one that turns the log, a hand-over, a read, `verify` | none; a commit whose append was taken back has the log made durable before it answers (section 5); a hand-over whose look finds the checkpoint of a pin gone makes the two of that release |
| the end of a load | one for each page file it wrote to |
| `sync_log` | one, and none where every commit is durable |
| a write-back | one for each page file it wrote to and one for the journal; one more where the log is not durable up to the commit it covers |
| a cut with a file ready, nothing to turn and nothing to cut | none |
| a cut that makes the file to turn to | four: the file and its name, the new manifest and its name; one more for each file of the log that is not durable, which are two behind a commit that turned the log |
| the first cut of a session that finds a turn due | nine where the log is durable: the four of the file it makes, one for the start of the file it turns to, and the four of the next |
| a base | five with one page file: its pages, the file the journal goes on in and its name, the new manifest and its name |
| a pin | two with one page file: the pages of its table, and its record; before them one for each file of the log that is not durable |
| the release of a pin | one: its record |
| the marker of a checkpoint's pin | two: the marker and its name; one more for the first of a session, for the name of the directory of the markers |
| a look | none, and one call of the file layer for each pin that has a marker; where the checkpoint of a pin is gone, two: the word in the marker, and the record of the release |
| holes | none; the look before them as above |

What the turn costs the commit that makes it, counted on the commit
alone (`lignin-store/examples/v2_commit_turn.rs`: instructions in user
mode on x86_64 Linux, 2,000 commits of each kind, two runs that agree to
two instructions):

| Group | A commit | A commit that turns the log | The turn |
| --- | --- | --- | --- |
| 32 bytes | 2,645 instructions, 32 bytes | 3,561 instructions, 57 bytes | 916 instructions, 25 bytes |
| 2,083 bytes | 4,420 instructions, 2,083 bytes | 5,656 instructions, 2,108 bytes | 1,236 instructions, 25 bytes |

The turn is one more append, of the start record, and no sync. The
header of the file, 20 bytes, is written by the cut that made it.

A store at rest uses no processor time and makes no call of the file
layer: it has no thread, holes are made only by the call that is told
to make them, and the markers are looked at only inside the calls that
section 3.11 names.

## 9. The lock file

A store is open once: a making and an open take the lock of the lock
file that the directory lists, and look at the directory again under it
(MK6, O1). The lock keeps a second process of ours out. It does not
protect against someone who may write in the directory: whoever can
replace the lock file can replace the pages and the manifest as well.

A making leaves one thing in a directory that it refuses: where the
directory listed no lock file and someone else filled it between the
look and the lock, the empty lock file that the making made stays. A lock
file that is removed while something may lock it by its name excludes
nobody, so the file layer forbids removing it.

A marker is a lock file too, with other rules (MR3): it has two names,
it is held alone or shared, and it is removed, by the store that made
it, once its pin is released. Its guard is on the file and not on a
name, so whoever asks by either name is kept out by a guard that was
taken by the other, and an open checkpoint keeps its guard when its
directory is removed.

## 10. Choices made here that the design left open

- **An open writes no base.** It reads the base in force and replays the
  journal behind it. The files that the session appends to are new ones,
  which begin with what the open kept, so no file of an earlier session
  is ever written or synced again.
- **One file of the journal for each base.** The position of a base in
  the journal is the start of a file of its own, and the cut of the
  journal is the removal of the file before. A record whose append failed
  therefore waits for the next base.
- **The log is cut by a call of its own,** `Store::cut_log`, and not
  inside a write-back, so that a write-back that is in force never
  answers an error for something that came after its record. Whoever
  makes the write-backs calls it behind each.
- **An open leaves no file for the log to turn to.** It makes one file
  of the log and replaces the manifest once. The first cut of the
  session makes the file to turn to; a turn that is due then costs two
  replacements of the manifest where no commit turns the log under the
  cut. From then on a cut that answers `Ok` leaves a file ready; one
  that commits outrun through its four rounds answers
  `Error::NotReady`, and is made again.
- **The commit whose group fills the file turns the log,** and not a cut
  alone. A turn that only a cut made would always come behind a sync,
  and no run could meet the rules that hold where it does not (L7, L8).
  What it costs the commit is in section 8.
- **A commit that finds no file ready behind a failed append is refused
  by name,** `Error::NoFileReady`, and makes no file itself: a file of
  the log is made, named and made durable by a cut, outside every
  commit.
- **A filler for a directory range with no page** (F1, F2): the format
  writes no directory page that is empty while a later one is not, so
  the store keeps one page of its own under the last number of every
  range below the highest page. A range is 1,042,441 page numbers, which
  is 4.27 GiB of pages.
- **A refused rename of the manifest is in doubt,** like the refused
  sync of its name (W13), because the file layer does not promise that a
  rename which answered an error renamed nothing.
- **The page files are read with nothing ahead.** A page is read where
  the table says it lies, and the page next to it in its file is as a
  rule no page the read needs. Each page file is told so when it is
  opened or made (`lignin_io::VfsFile::reads_at_random`, a hint that
  changes no byte: on Linux `posix_fadvise(POSIX_FADV_RANDOM)`, elsewhere
  nothing). What it saved a cold read is in
  [`v2-reader.md`](v2-reader.md), section 7.
- **Only the directory and the manifest are synced again after a
  refusal.** A sync of a file that failed is never made again (L5, JL5,
  W5); a sync of a directory may be, by the file layer's contract, and
  the settling of a replacement in doubt is the one place that does.
- **The table of a pin is written anew, and shares no page with a base
  or with another pin** (P1). A pin could name the table pages of the
  base in force where they are the same; then a base that is replaced
  and a pin that is released would each have to ask who else lies in a
  page before it is free. Written anew, the pages of a pin are its own
  and a release frees them all. It costs one page for every 1,021 page
  numbers of the state and their directory (section 11).
- **The id of a pin is the id of the file of the journal that takes
  records, and a count of the pins that the session made.** No id is
  given twice in the life of a store: no file of the journal is given
  an id twice, the files of a session have ids above those of every
  session before it, and the count goes on through the whole session,
  also behind a base, which begins another file.
- **Of what its state stands for, a pin keeps the epoch alone across an
  open,** as the format has it: the commit that the state covers, its
  counter and the root of the flat tree are the checkpoint's to keep, in
  its own manifest. So the pages of a pin are read through a type of
  their own (`PinnedPages`), which shows numbers, places and images and
  no head, and a checkpoint is made by the call that makes its pin.
- **A checkpoint is at the last published commit, and no write-back is
  made for it.** A write-back at the call would put the maker's work
  for every commit that no record covers onto the call. The state and
  the end of the log are taken together under the log's lock, which a
  commit holds from its append to its publication: a commit is in the
  checkpoint whole or not at all, and waits for no more than that.
- **A checkpoint waits for the hand-over of a write-back that is in
  force.** Between the record of a write-back and its hand-over the
  newest view is the state before the write-back, and the log is cut up
  to the commit that the record covers: the groups that the older state
  needs may be named no more. The call answers `Error::NotReady` there,
  as a base and the next write-back do, and has made nothing; its
  caller asks again behind the hand-over, which is the next thing that
  whoever carried the write-back out does.
- **The groups are copied, not linked.** They are read through the
  handles that wrote them, with no lock held, up to the lengths that
  were taken, so commits and a cut of the log go on beside the copy. A
  checkpoint inherits no file of the log: there is one way to make one,
  whatever file the log is in, and no file that is ready for the log to
  turn to is used up. What is copied is at most what the commits since
  the last write-back wrote. The file is named closed at its whole
  length, so that a group that is not whole there refuses the store;
  the first open of the checkpoint, which the call makes, copies the
  groups into the file of its session, as every open of a store does
  (L2), and so does each open after it until a write-back of the
  checkpoint covers them.
- **A marker is a file outside the format, and the manifest keeps its
  one field for the pin.** The format is frozen (`v2-format.md`, section
  7), and a list of pins in the manifest or a kind in the record of a
  pin would be a later version of it. So the manifest of a checkpoint
  names the nearest pin, the markers name the rest, and whether a pin is
  a checkpoint's is said by its marker's name in `pins/`, which is
  durable before the pin's record. It is weaker than a kind in the
  record in one case: a marker whose name in the store someone removed
  by hand. Such a pin is released by nothing but `release_pin`, and
  `epoch_pins` shows it as a pin with no marker.
- **The word of a marker is one byte.** A release has to say durably
  that the pin is released before it frees anything, since a crash can
  bring a removed directory back; a word of one byte is written whole
  or not at all on any device.
- **A look in a session counts names and reads nothing.** It is one
  call of the file layer for each pin with a marker, behind every
  hand-over. What a marker says is read when the store is opened, which
  is when a crash can have left a marker that says released under two
  names.
- **The names of a checkpoint's markers are moved into it by one
  rename.** A checkpoint of a checkpoint needs a name of every marker
  behind it, and a name is made by one call. Made in the checkpoint one
  after the other, a making that stopped between two of them would
  leave a directory that never opens and has a name of a marker of a
  store further behind, which that store counts and nobody removes. So
  the names are made in the store that makes the checkpoint, which
  holds those pins itself for as long as it is there, and its directory
  of names is given its name in the checkpoint by a rename: the
  checkpoint has all of its names or none. While the names lie in the
  store, the marker of the new pin has two names and no checkpoint: a
  look of the session leaves that pin, and the open of the store
  removes the names before it looks.
- **The pin of a checkpoint is made before the directory is looked
  at.** A directory that is refused (a store is there, another holds
  its lock) costs a marker, a pin and its release. The order is the one
  that needs no second way to fail: a call that fails at any step
  leaves a pin whose marker has one name, and the look that the call
  makes before it answers releases it.
- **Every page file of the store is linked into a checkpoint,** also one
  that the state names no place in: a file keeps its number, and the
  checkpoint's own files begin behind all of them. The files are those
  that the store has behind the pin of the call: a store that has
  written no page of its own, the store of a checkpoint among them,
  writes the table of the pin into a file that the pin is the first to
  name.
- **A copy is made of the pages of the state, not of the files** (MK8).
  The page files copied whole would carry every place that is free in
  the store and the pages of its own base and of its pins, and the new
  store could give out no place of them without a free map of its own.
  So the pages are written at the places they lie at, since an image is
  held to its place, and a base is laid out for them. What comes out is
  a store as any other: it has the room of an ordinary pool
  (`Options::pool_bytes`), gives out what the state left free, and its
  files hold the state, its base and nothing else. A file with a number
  below the last one that holds a page of the state is made too, and is
  the store's own with nothing in it. A page is read through the store
  that the call is made on, one read a page, and pages that follow one
  another are written with one call, 256 at most.
- **Whether links can be made is not asked beforehand: the first link
  says so.** By the manuals of `link(2)`, Linux and Apple's systems
  refuse a link between two file systems as one that crosses devices;
  a file system that has no links refuses it on Linux as not permitted
  and on Apple's systems as not supported. The three are taken alike. A
  link that is not permitted for another reason leads to a copy as
  well, which is a checkpoint all the same and costs the bytes of the
  state; a link that fails in any other way fails the call. The tests
  make these refusals in a file layer over the simulated one. One test
  more makes the call through the file layer of the system, from one
  file system to another; it needs a directory on a second file system
  and is run by hand
  (`a_checkpoint_across_two_file_systems_of_the_system_is_made_of_copies`).
- **The store of a checkpoint has a pool of 32 MiB unless it is told
  otherwise** (`Options::checkpoint_pool_bytes`). It is the room of
  every store that stands on a pin, in place of `Options::pool_bytes`,
  and a checkpoint of a checkpoint has it too. No pool is shared between
  stores (`write`: `the_store_of_a_checkpoint_has_a_pool_of_its_own_size`).
- **A hole is no durable knowledge** (H2). The free map of a base says
  which places are free and not which of them are holes, so the first
  calls behind an open punch what was punched before. The store makes
  holes only when it is told to, and of as many places as it is told:
  how many free places are kept unpunched, and when, is the caller's.
- **No holes where the file layer has none.** The std backend of
  `lignin-io` makes holes on Linux and answers `Unsupported` on every
  other system, macOS among them: a store there keeps the length of its
  page files, and `GivenBack::holes` says so.
- **One write of a write-back in flight, unless the store is told
  otherwise** (`Options::writes_in_flight`, W12). The design asks for
  several writes in flight from the first version, and the store has
  them: the setting takes any count, and the tests of W12 and a run of
  the crash campaign are made at 4. The default is 1 because more bought
  nothing where it was measured. The maker's sitting on a disk, six
  rounds, had a write-back with 4 in flight no shorter than with 1 by
  more than the rounds differ, and the process took 1.08 to 1.35 times
  the processor time (1.24 in the middle), all of the difference kernel
  time of the threads that write. The writes of that sitting were
  buffered, so only the sync waited, and that is one call whatever is in
  flight. **Not measured:** a disk on which the writes themselves wait
  (direct I/O, a page cache under pressure, a device whose syncs are
  slow). There the writes of a write-back that are in flight together
  can shorten it, and that is what the setting is kept for.
- **What stays unpunched is counted by what was taken, and nothing
  that is durable holds the count.** The rule of `give_back_spare` (H5)
  keeps as many free places as the write-backs and the pins' tables took
  between the makings of the two newest checkpoints of the session, or
  since the newest. The makings count whether or not the older
  checkpoint still stands, so that a store that keeps one checkpoint is
  served as one that keeps three. Every place a cycle takes is counted,
  also one that the same cycle frees again, so the count is at least what
  the free places fall by over a cycle and usually more: the rule errs
  toward keeping. An open begins the count at nothing and knows of no
  hole; while a checkpoint stands it punches nothing until the session
  has made two.
- **Behind a punch of what a heavier cycle left, the pages move down.**
  A write-back is given the lowest free place (S3), whether or not it is
  a hole. Where room has gone back and places are freed above the holes
  afterwards, the next write-backs are given holes while free places
  that are none lie higher, and the rule then punches those: each hole is
  given out once. S3 is not changed for it: a session that took the
  places that are no holes first could find none above the last place it
  was given and would then grow the file.

## 11. What a held state and a pin cost

`what_a_held_state_and_a_pin_cost_in_places_and_in_memory` counts both
on a store of 2,500 pages, whose table has three parts.

**A held state** (a view that is not let go of) costs nothing until a
later state leaves a place that it names. From then on it costs:

- **in places,** each place that it names and that the newest state
  names no more: one for every page that was written again or given up
  since. Such a place is neither written nor punched, and is free once
  the state is let go of;
- **in memory,** the parts of its table that the newest state does not
  share. A part is the places of 1,021 page numbers, 4,088 bytes, in one
  block of 4,104 with its count of holders; a state shares every part
  that no write-back or adoption changed since. Beside its parts a state
  is 96 bytes and 8 for each part: 2 KiB for a GiB of pages.

**A pin** holds its state as a view does, and costs what that costs. It
also costs:

- **in places,** the pages of its table, written anew: one for every
  1,021 page numbers of the state and one directory page for every 1,021
  of those, which is 258 places, 1.0 MiB, for a GiB of pages. Its
  release frees them;
- **in the journal,** one record when it is made and one when it is
  released: the places of its directory and the places it takes back,
  then the places its release frees, four bytes each;
- **in memory,** where those pages lie, four bytes each.

A pin of an older state takes its places back and keeps them taken, so
they are counted with what the store holds on disk until the release.

**A store that makes checkpoints and no base grows by its journal.** The
records of the pins and of their releases stay in the journal like those
of the write-backs, until a base begins the next file of it: the page
files of such a store grow with its state and with nothing else, and the
journal grows without end. Whoever calls the store makes a base by a rule
of its own over `Store::base_figures`.

## 12. What a checkpoint costs, beside RocksDB's

`lignin-testkit/examples/v2_checkpoint.rs` counts it, and its head says
how: each figure is of one phase of one process, counted from outside by
`perf stat`, which the process switches on as the phase begins and off as
it ends. The state is the reference workload with two properties
(1,000,000 documents, the index by owner and time of creation, aged by
2,020,000 state transitions). The store of pages holds it in 260,957
pages: its directory is 1,086.5 MB on the device, 1,077.8 MB of them one
page file. The directory of the GroveDB on RocksDB is 1,313.0 MB, with
26 table files. Both are as the run of section 12.3 counts them at its
start, behind the open of each. Every run has a fresh copy of the state,
the two engines are taken in turn, and the figure is the middle of the
rounds with the least and the most behind it.

The host is a virtual machine with eight cores of a Xeon E5-2696 v4 and
16 GB, Linux 6.8, a release build with rustc 1.101.0, and the runs were
made on 28 December 2026. *In memory* has the
files in a file system of the memory, five rounds. *On the disk* has them
on ext4 on the machine's virtual disk, thirty rounds; one sync of 4 KiB
that were written took 0.23 ms there (0.18 to 0.28, the tenth and the
ninetieth part of 200), one with nothing written 0.08 ms, and one of a
directory that got a new name 0.55 ms (0.46 to 0.93). The machine shares
its host with others, and one of them was building during the rounds on
the disk. What that did to the figures was not measured apart: over the
rounds the instructions lie close together and the times do not, as the
least and the most behind each figure say.

The build of these runs had the store and the file layer of the commit
`0efe4f60f`, and everything else that the runs use, the maker among it,
of the commit `2e06788d0`. The maker has changed since. It built and
aged the state of these runs and ran the cycles of section 12.3, so the
number of pages of the state, and what the store holds on the device
above and in 12.3, are those of the maker as it was.

The layer is what the store holds above its pages: nothing; the groups
of 40 commits that no write-back has written, each of 32 rows of 2,000
bytes, 2.63 MB of groups, called 2.6 MB here; and those of 159 commits,
10.45 MB, called 10.4 MB. RocksDB's side of a layer is rows of the same
length, committed in transactions of 32 and not flushed: 41 of them,
2.64 MB of keys and values, and 162, 10.43 MB. Each side is filled until
its own count reaches the bytes that were asked for, 2,600,000 and
10,400,000, so RocksDB's side has 32 and 96 rows more.

### 12.1 The call beside what a caller of GroveDB does

Who makes a checkpoint of a GroveDB on RocksDB and serves reads from it
makes it (`create_checkpoint`) and opens it. `Store::checkpoint` is one
call for both: it answers the store of the checkpoint open. So the row is
the store's call over RocksDB's making and the first open of what it
made, together:

| Layer | Instructions, in memory | Time, in memory | Instructions, on the disk | Time, on the disk |
| --- | --- | --- | --- | --- |
| none | 0.878 (0.875 to 0.881) | 0.412 (0.356 to 0.577) | 0.908 (0.879 to 0.916) | 0.691 (0.382 to 1.065) |
| 2.6 MB | 0.770 (0.767 to 0.776) | 0.400 (0.315 to 0.409) | 0.813 (0.787 to 0.819) | 0.701 (0.431 to 1.190) |
| 10.4 MB | 0.719 (0.701 to 0.719) | 0.627 (0.527 to 0.881) | 0.780 (0.752 to 0.784) | 0.777 (0.572 to 1.039) |

Instructions are those of the user's side and the kernel's. An earlier
run of thirty rounds on the disk, on the same states, had the time at
0.62, 0.64 and 0.74. In it one call of the store took 1.48 s, where its
other twenty-nine took 0.07 to 0.17, and one making of RocksDB's took
0.71 s, where its other twenty-nine took 4 to 17 ms. Each was seen once
in thirty, neither is explained, and the run of the figures here has no
such round: its longest call of the store took 0.26 s.

### 12.2 The parts

On the disk, the middle of thirty: instructions in millions, the time,
the bytes that the process wrote, and the calls that sync (`fsync` and
`fdatasync`).

| Layer | | The store's call | RocksDB's making | RocksDB's open of the checkpoint | A later open of the store's checkpoint |
| --- | --- | --- | --- | --- | --- |
| none | instructions | 178.6 | 2.1 | 194.6 | 116.6 |
| | time, ms | 78.5 (52.7 to 117.9) | 6.1 (4.2 to 23.1) | 105.5 (83.3 to 147.8) | 37.1 (24.7 to 52.6) |
| | written, MB | 1.19 | 0.02 | 0.10 | 0.07 |
| | syncs | 27 | 3 | 7 | 7 |
| 2.6 MB | instructions | 199.5 | 13.9 | 231.5 | 136.8 |
| | time, ms | 95.4 (64.4 to 200.5) | 16.4 (11.8 to 39.3) | 124.0 (91.6 to 161.7) | 51.0 (39.4 to 77.5) |
| | written, MB | 6.45 | 2.71 | 0.10 | 2.70 |
| | syncs | 27 | 4 | 9 | 7 |
| 10.4 MB | instructions | 296.1 | 40.3 | 339.6 | 197.4 |
| | time, ms | 175.1 (132.2 to 257.9) | 60.0 (32.4 to 77.8) | 168.9 (129.7 to 249.9) | 96.1 (78.8 to 148.4) |
| | written, MB | 22.10 | 10.65 | 0.10 | 10.52 |
| | syncs | 27 | 4 | 9 | 7 |

**The making alone is not within the bound.** The store's call has no
making without the open of what it made. Held against RocksDB's making
alone it is 86, 14 and 7.3 times the instructions and 13, 6.0 and 3.1
times the time on the disk (150, 21 and 11 times, and 44, 5.6 and 5.2
times, in memory). RocksDB's making of a checkpoint of a database that
has nothing to flush is a link for each table file and one small file,
2.1 million instructions; with a layer it first writes what the layer
holds. The store's call less a later open, the middles of each, is 41, 44
and 79 ms on the disk, beside 6.1, 16 and 60 ms of RocksDB's making.

What the store's call does:

- **A pin and its table:** the table of the state is written anew, 257
  pages for these 260,957, 1.05 MB, and read again into the base of the
  checkpoint's store. The manifest of the checkpoint's store is written
  by the making and again by the open inside the call, 67 kB each time.
  The two are nearly all of the 1.19 MB that are written with no layer.
- **The groups, twice:** the call copies the groups of the commits that
  no record covers into the first file of the checkpoint's log, and the
  open inside the call writes them again into the file of its session,
  as every open of a store does (L2). 2.6 MB of groups are 6.45 MB
  written, 10.4 MB are 22.10 MB.
- **27 calls that sync,** of files and of directories: 19 of the making
  and 8 of the open inside it.
- **The open of a store,** which is most of the instructions: a later
  open is 117 million of them, 450 for each page of this state, and the
  rest of the call is 240 for each.

**A later open of the checkpoint** takes 0.60, 0.59 and 0.58 of the
instructions of RocksDB's open of its checkpoint and 0.35, 0.42 and 0.57
of its time on the disk. It writes the groups again each time: 2.70 MB
and 10.52 MB.

### 12.3 What the checkpoints hold on the device

`v2_checkpoint cycles` and `rocks-cycles` age the same state further in
cycles of 10,000 state transitions, make a checkpoint at the end of each,
open it and keep it open, and then remove the oldest of more than three:
four stand for a moment, three from one making to the next. The
store makes a base where the journal behind the base in force holds more
bytes than the pages of that base, and at least 1 MiB. Counted is what
the directories hold on the device, each file once whatever names it
has, every 200 state transitions and at a cycle's end: behind each
write-back of the store and behind the same blocks of RocksDB.

Over ten cycles on the disk the store with its checkpoints holds
1,957.1 MB at its largest, behind the last making and before the oldest
of its four checkpoints is removed: 1,955.6 MB of page files, 0.9 MB of
journal, 0.2 MB of log, and 0.3 MB that are the checkpoints' own. The
GroveDB on RocksDB with its checkpoints holds 2,906.4 MB at its largest,
inside the ninth cycle, between two makings, where it has three
checkpoints. That is 0.67 at the largest of each, and
0.58 to 0.73 cycle by cycle. In an earlier run on the same states the
store held the same bytes and RocksDB 2,968.2 MB at its largest: its
size moves with its compactions.

A checkpoint of the store holds the places of its state through its
pin: at the last making the newest state names 275,321 places and the
pins of the three older checkpoints hold 199,983 beside it. A checkpoint
of RocksDB holds table files, which the database gives up as it
compacts.

### 12.4 What a commit waits for

`v2_checkpoint beside` and `rocks-beside` have a second thread commit
back to back while the first makes a checkpoint: groups of 16,000 bytes,
with no write-back and no sync of its own. Timed is the call that
commits and nothing around it. On RocksDB the first thread opens the
checkpoint behind the making. A call that ran beside the making and
beside the open is counted with the making. A run has 20 commits or 150
before the making, and each kind has thirty runs on the disk and ten in
memory. One sync of 4 KiB took 0.24 to 0.42 ms on the disk at the time
of these runs. In the tables a cell with two figures has the runs with
20 commits before the making first and those with 150 second, each the
middle of its runs.

On the disk:

| The commit calls of a run that ran | How many, about | The middle of a call | The longest of a run, the middle of the runs | The longest of all runs |
| --- | --- | --- | --- | --- |
| beside the store's call (102 and 130 ms) | 2,200 and 2,800 | 25 and 25 µs | 1.7 and 2.5 ms | 13.3 ms |
| beside nothing, on the store | 50 and 310 | 26 and 25 µs | 0.1 and 0.3 ms | 3.1 ms |
| beside RocksDB's making (9 and 21 ms) | 70 and 120 | 95 and 99 µs | 0.4 and 0.8 ms | 12.4 ms |
| beside the open of RocksDB's checkpoint (109 and 129 ms) | 750 and 820 | 96.5 and 102 µs | 1.6 and 1.5 ms | 19.4 ms |
| beside nothing, on RocksDB | 40 and 300 | 94.5 and 100.5 µs | 0.4 and 0.5 ms | 2.4 ms |

In memory:

| The commit calls of a run that ran | How many, about | The middle of a call | The longest of a run, the middle of the runs | The longest of all runs |
| --- | --- | --- | --- | --- |
| beside the store's call (40 and 54 ms) | 1,200 and 1,500 | 18 and 17.5 µs | 0.4 and 0.5 ms | 2.9 ms |
| beside nothing, on the store | 50 and 310 | 18 and 18 µs | 0.1 and 0.2 ms | 9.9 ms |
| beside RocksDB's making (2 and 6 ms) | 20 and 50 | 73.5 and 81 µs | 0.1 and 0.1 ms | 0.9 ms |
| beside the open of RocksDB's checkpoint (92 and 88 ms) | 680 and 740 | 77.5 and 81 µs | 1.0 and 0.2 ms | 2.2 ms |
| beside nothing, on RocksDB | 40 and 300 | 79.5 and 78.5 µs | 43.6 and 43.7 ms | 71.5 ms |

**What the runs show.** The middle of a commit's call is the same
within a few microseconds beside a checkpoint and beside nothing, on
both engines. On the disk the longest call of a run is longer beside the
store's call, and beside the open of RocksDB's checkpoint, than beside
nothing; in memory it is so beside the store's call. How much of that is
the checkpoint's the runs do not say: they time the call and not what it
waits for, and a run has 2,200 calls beside the store's call and 50
beside nothing, so the longest of the one kind is not held against the
longest of the other like against like. In memory the store's longest
call of all, 9.9 ms, ran beside nothing. In memory every run of RocksDB
has a call of 36 to 72 ms beside nothing, and on the disk none has: that
was not looked into.

**The longest call of a commit beside a making** took 13.3 ms in 60
makings on the disk, where RocksDB's longest took 12.4 ms beside its
making and 19.4 ms beside the open of its checkpoint. An earlier run of
as many makings had 29.6 ms, and 14.5 and 16.2 ms; it counted a call of
RocksDB's that ran beside the making and beside the open with both.

**What the store's locks hold of a commit is bounded work, and no
bounded time.** A making holds the log's lock, under which a commit
appends, for the moment at which the state and the end of the log are
taken, and the lock under which a commit publishes for a part of at
most 4,096 places at a time of a pass over the table of the pin (W15).
Neither is held over a sync (W6).

**On a disk an append can wait in the file system while the making
writes.** At the time of the earlier run, one run on the disk and one in
memory were made under a trace of the system's calls, which slows them.
The long calls of the thread
that commits were its appends to the log's file, held by the file
system; the longest, 24.8 ms on the disk, ran beside a write of the
other thread into the page file that was held for 22 ms at the same
moment. The thread waited for a lock twice on the disk, 3.4 ms at the
longest under the trace, and eight times in memory, 0.14 ms at the
longest. Of the longest calls of the runs without a trace, those of the
tables, it is not known what they waited for.

Commits that are each made durable by a sync of their own: not measured.
A caller that makes its checkpoint behind a commit, on the thread that
writes, has no commit beside the making.

## 13. Not built: an open that writes nothing

An open of a store makes the files of its session before it answers (L2,
JL2): it syncs the directory, removes what an unfinished making or open
left, makes a file of the log that begins with the groups above the
commit that the pages cover and a file of the journal with the records
that no base holds, syncs both with their directories, and installs a
manifest that names them. For the store of a checkpoint that is 8 of the
27 calls that sync in `Store::checkpoint`, one of the two writes of the
groups in that call, and the write of the groups at every later open
(section 12.2). No figure asks for less, so nothing of what follows is
built. It is here for the day on which a figure does.

An open that writes nothing until the first write of its session would
hold by these rules:

1. **The groups are read from the files of the log that the manifest
   names,** from the position of the base on, as an open reads them
   today. For the store of a checkpoint that was not opened since its
   making that is the one file that the making wrote and made durable.
   The state that is served is the same.
2. **The open takes the store's lock and the guards of its markers as it
   does today.** A second opener is refused whether the first has
   written or not.
3. **The first call that writes begins the session.** A commit, a load
   of pages, a pin, a write-back, a base, a release, a cut of the log
   and a punch of what is free each write a file of the store, and so
   does every call that is added later. Whichever comes first does what
   the open does today before it writes anything of its own, under the
   store's locks. Until then nothing of an earlier session is appended
   to.
4. **What an unfinished making or open left is removed at that first
   write** and not at the open: a store that was only read leaves its
   directory as it found it.
5. **Nothing durable rests on a read,** so the sync of the directory at
   the open goes with the rest: the first call that writes makes it
   before it relies on the name of the manifest.

Two points are open. The look at the markers at the open writes in
three ways: it removes the names that an unfinished making of a
checkpoint left, it removes a marker that no pin has, and it releases
the pins whose checkpoint is gone or whose marker says that they are
released. Whether each of the three begins the session or waits for the
first call that writes is to be said. And what `Store::versions` and
`Store::sync_log` answer before the session has begun is to be said.

## 14. The file systems it was run on

The tests of this document make their calls through a simulated file
layer, but for three of `lignin-store` that make them through the file
layer of the system (`lignin_io::StdVfs`). One of the three runs with
the others, in the temporary directory:
`a_checkpoint_through_the_file_layer_of_the_system_holds_its_pin_until_it_is_gone`.
Two are run by hand, on a directory that whoever runs them names
(`lignin-store/src/v2/write/tests/file_systems.rs` says how, and what
the second needs):

- `on_a_given_file_system_a_checkpoint_holds_its_pin_and_its_room_comes_back`
  first asks the file system, apart from any store, whether it makes a
  second name for a file and whether the file layer makes a hole there,
  and holds the store to those answers. It makes a store of 4,096 pages
  and a checkpoint of it where a node makes one, in a directory of the
  caller's inside the store's own. It holds the names of the marker and
  of the page file to their counts and to one file, the marker to the
  guard of the open checkpoint and to its two names once that is
  closed, the removal of the checkpoint's directory under its handle,
  the release, and each of three calls of `Store::give_back` to the
  places that it was to punch and to the blocks that the system says
  the page file holds (`st_blocks`).
- `on_a_given_device_that_is_full_the_steps_bring_room_back` writes a
  file until the device takes no write more, and makes the steps of
  section 5.1 as a caller that goes on as the store answers. It probes
  the device's room by writing a second file until a write is refused,
  in pieces of 1 MiB, then of 4 KiB, then of one byte, and removing it.
  What the probe counts are writes that the system took into its cache
  with room promised for them. It is no count of the device's free
  blocks, and it does not tell apart what gave the room.

A third that is run by hand,
`a_checkpoint_across_two_file_systems_of_the_system_is_made_of_copies`
(`copied.rs`), is given two directories.

They were run on 2026-12-29 on Linux 6.8 on x86-64, as a user that is
not root. Each file system was made for the run by its tool with that
tool's defaults (e2fsprogs 1.47.0, xfsprogs 6.6.0, btrfs-progs 6.6.3),
in a file of its own, and mounted through a loop device: ext4; xfs;
btrfs; btrfs mounted with `nodatacow`; an overlay whose lower, upper
and work directories were new directories on ext4, and one whose
directories were on xfs. The second test ran on four more, of 512 MiB
and one of each of the first four kinds, which held nothing else. The
first test was also run on macOS 27 on arm64, on an APFS volume.

| Where | Names, guard, removal, release | The three calls of `give_back`: places punched, and 512-byte blocks that the system counted fewer in the page file | Second test: the release | Second test: what the probe wrote at the end |
| --- | --- | --- | --- | --- |
| ext4 | held | 1,024: 8,192; 0: 0; 1,030: 8,240 | at the first look | 8,445,952 bytes |
| xfs | held | the same. Before the first call the system counted 100,352 blocks where the length of the file comes to 49,264: 51,088 more, of a file that the store had open and had grown. They were still counted behind the second call. In this run they were not behind the close of the checkpoint, which had the same file open. That is of the run and not of xfs: one more run of the test, on xfs with its defaults under Linux 7.0, came to the same counts of places, counted 49,040 such blocks before the first call and 40,848 behind it, and counted them still behind the close of the checkpoint and behind the release. With `allocsize=64k` at the mount they were 16 | at the first look. The device did not take the name of one more file | 8,425,472 bytes |
| btrfs | held | the same | at the second look. The first was refused, `writing into a marker that its pin is released: No space left on device`, with the pin standing, and had punched 1,024 places all the same (H6) | 4,210,688 bytes; 4,194,304 behind the first look |
| btrfs, `nodatacow` | held | the same | at the first look | 4,231,168 bytes |
| overlay, directories on ext4 | held | the same | not run | not run |
| overlay, directories on xfs | held | as on xfs with its defaults | not run | not run |
| macOS, APFS | held | the file layer makes no hole on macOS and says so, and the store with it: 0 places and 0 calls each time, 1,024 and then 2,054 places left, the blocks as they were. Nothing was asked of APFS | not run | not run |

**Names, guard, removal, release** is what the first test asserts, in
this order. The marker and the page file of the checkpoint have two
names each, and both names of each lead to one file. Nobody takes the
marker of the open checkpoint alone (`WouldBlock`, by either name),
and whoever asks for a shared guard beside it is given one. Once the
checkpoint is closed, the marker is taken alone; it has its two names
still, and a look leaves the pin. With the checkpoint's directory
removed under its open handle the marker and the page file have one
name each, the pin stands through a look, and the checkpoint, whose
pool holds one image, reads every page from its files and passes
`Store::verify`; its close makes nothing again. The next look releases
the pin, the marker is gone, and an open of the store finds no pin,
the last commit and the store's state. The sync of a directory
answered on each. What is held is of the files that stay with the
store, the marker and the page file; the files of a checkpoint's own
were not looked at.

**The places** of the three calls are, in the store of the test: the
1,024 that a write-back had written, one behind the other in the file,
and that the next write-back had freed, with no pin in it; none; and
what the released pin alone had held, which is the 1,024 places that
those pages had when the checkpoint was made and the 6 that the pin's
own table lay in. Every one of them had been written.

**In the second test,** on each of the four devices, the filler was
refused a write and a new file then took no byte; the removal of the
checkpoint was not refused; the release was made at the look that the
table names; 2,054 places were punched in all, 8,413,184 bytes at
4,096 a place, and the system counted 16,432 blocks fewer in the page
file. The caller's reserve was not needed, no base was asked for and
no session ended: the runs show those steps of section 5.1 and no
others. Behind them the store made a commit and a write-back of four
pages beside the file that filled the device, and opened. What the
probe wrote at the end is room of several kinds that it does not tell
apart: that of the punched places, that of the removed checkpoint's
own files (12,288 bytes by the system's count), and what else the
removal and the release freed, less what the release wrote.

**Where the system refuses the first link** as MK8 has it, the
checkpoint is made of copies and stands on no pin. The third test
found that between xfs and each of the other file systems of Linux
above, in both directions, from each overlay onto the file system that
its directories lay on, and from xfs onto a second mount of itself, a
directory of it bound to another path: the system makes no link from
one mount to another. On vfat, which answers a link with "not
permitted", the first test found a checkpoint of copies beside the
store. vfat is no file system for a store, and the test of the marker
that runs with the others, which asks for a pin, does not pass there.

The tests of the file layer itself (`lignin-io`, built with all its
features) passed with their temporary directory on each of the six of
Linux and on xfs with `allocsize=64k`: 523 passed and 1 ignored on
each.

**Not shown here:** whether what a sync made durable, of a file or of
a directory, is there behind a power cut. No run had a device that
loses what was not synced: an open behind a close shows what the files
hold, and not what a crash would keep. The crash campaign (section 7)
holds the order of the store's syncs on the simulated file layer, and
the documentation of the file layer's backend over the system's files
says for which file systems its contract is written.

### 14.1 What a hole gives the device

`GivenBack::places` counts places that the store gave up. It is no
count of bytes: a place that never held a block gives none, and what
becomes of the blocks of the others is the file system's. In the runs
above every punched place had been written, and on each file system
where holes are made the system counted exactly a place's blocks fewer
in the page file for each. That is the file's count. What the device
had back differed.

- **ext4 and xfs gave the blocks back.** With the system's tools (`dd`,
  `fallocate -p`, `df`): a file of 64 MiB is written and synced, and a
  hole is made of its first 16 MiB. The bytes that the file system says
  are used fall by 16,777,216, and are what they were once the range is
  written again. In the second test the probe wrote 8,445,952 bytes on
  ext4 and 8,425,472 on xfs behind steps that had punched 2,054 places.
- **btrfs kept them where the rest of their extent was in use.** With
  the tools the same hole changes the used bytes by 0, while
  `st_blocks` of the file falls by 32,768. `compsize` then says of the
  file that 67,108,864 bytes are on the device and that 50,331,648 of
  them are referenced. Once the range is written again, the used bytes
  are 16,809,984 more than before the hole. With `nodatacow` the
  figures are 0, the same two of `compsize`, and 16,777,216. In the
  second test the probe wrote 4,210,688 bytes at the end, and 4,231,168
  with `nodatacow`, behind the same 2,054 places. With copy on write
  the two halves show apart: behind the first look, which had punched
  the 1,024 places that were free with no pin in it, the probe wrote
  4,194,304 bytes; behind the second, which released the pin and
  punched the 1,030 that it had held, 16,384 more. That fits the
  tools' figures: the first 1,024 had been written and freed together,
  and the others were a part of what the making wrote. The runs did
  not look at the extents of the store's files.
- **With `nodatacow` a hole cost room when its range was written
  again.** A range that was written again with no hole before it
  changed the used bytes by 0 there, and by 16,809,984 with copy on
  write. With the hole first, the same writing took 16,777,216 bytes
  more. That is of this file, this range and this mount.

So ext4 and xfs are the file systems to put a store on
(`disk-full-and-backup.md`, section 10.3). On btrfs the store passed
every check of the table, and it relies on no byte coming back: a hole
is made there of a free place, as anywhere (H1). What differs is the
room on the device. The free places and the holes of this document are
counts of places, and on btrfs a count of places is no count of the
device's bytes. How large a store gets on a device there was not
measured.
