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
Held epochs across a crash (pins), files that a checkpoint shares, and
the punching of holes are not in it yet.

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
| `Store::write_back`, `WriteSession::carry_out`, `Made::hand_over` | Numbers and places for a write-back; the write-back as one call, in the order of W7; its publication. |
| `Store::base` | Writes the table as its last record left it, with its free map, and replaces the manifest. |
| `Store::cut_log` | Cuts the log: turns it where a turn is due, makes the file that it turns to next where none is ready, and names no file of it that a durable record covers. `Ok` says that the log takes groups and has a file to turn to. A call that finds a file ready, no turn due, no file covered and no replacement of the manifest in doubt makes no call of the file layer. Whoever makes the write-backs calls it behind each, and so does a caller whose commit was answered `Error::NoFileReady`. |
| `Store::stats`, `StoreStats` | What the store counted: the images it read from a file, all and by the kind of their page (`brought_in_of`), the commits that found no file for the log to turn to (`no_file_ready`), the turns of the log (`log_turns`), and what the pool counted. |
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
| L2 | A session appends to files it made. | `write`: `a_commit_is_in_the_log_and_an_open_finds_it`, `what_a_sync_that_failed_left_is_written_again_by_the_next_session_and_is_durable_then`, `a_crash_at_any_moment_of_an_open_leaves_what_the_next_open_takes` |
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
| JL3 | A file takes records only once a durable manifest names it; a base begins one, and the file before is removed only once that manifest is durable. | `a_base_begins_another_file_and_the_one_before_is_removed`; `write`: `a_crash_at_any_moment_of_bases_leaves_the_state_of_the_records_that_are_durable`; the campaign: `journal-cut` |
| JL4 | A record whose append failed is not in the journal and never will be; the file takes no record behind an append that the file layer failed. | `a_record_whose_append_failed_is_not_in_the_journal_and_never_will_be`; `write`: `a_record_whose_append_failed_waits_for_the_file_that_a_base_begins` |
| JL5 | A sync that failed cannot be made good: whether the record is in force is not known. | `a_sync_that_failed_leaves_the_record_unsettled_and_ends_the_journal` |
| JL6 | A journal ends at the first record that is not whole; what whole frames hold and cannot be read is no end. | `a_cut_record_is_the_end_of_the_journal`, `a_record_of_a_kind_that_is_not_given_refuses_the_store_and_is_no_end`, `what_whole_frames_hold_and_is_no_record_refuses_the_store`; `write`: `a_journal_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut`; the campaign: `known-kinds` |

### 3.6 The recovery (`recover`, `store`)

| Rule | What it says | Tests |
| --- | --- | --- |
| RC1 | The base, then the records behind its position in the journal, then the groups of the commits above the last covered one; no record from before the position. | `write`: `a_write_back_is_in_force_once_its_record_is_durable_and_an_open_applies_it`, `a_crash_at_any_moment_of_write_backs_leaves_the_state_of_the_records_that_are_durable`; `journal`: `records_are_made_durable_one_by_one_and_read_back_from_a_position`, which reads from a position inside a file with the rule and without it (`Rule::FromPosition`); `log`: `the_log_is_read_from_the_position_of_its_base_and_from_no_other_place`, `a_log_whose_files_are_not_what_the_manifest_names_is_refused` |
| RC2 | One boundary decides for everything: the commit that the last record covers. | `ledger`: `a_ledger_that_is_opened_holds_what_the_log_adopted`; `write`: `a_commit_that_adopts_a_page_beyond_the_border_is_given_its_filler_by_the_write_back_that_covers_it`; the campaign: `above-covered`, `log-first` |
| RC3 | A record is applied only as a whole and only where it fits. | `a_record_that_fits_makes_the_table_of_its_epoch`, `a_record_that_does_not_follow_the_one_before_it_is_damage`, `a_record_frees_exactly_the_places_that_its_pages_left` |
| RC4 | An adoption is nothing new only where number and place both agree with the table; the same number at another place, or the same place under another number, is damage. | `an_adoption_is_nothing_new_only_where_number_and_place_agree_with_the_table`; `write`: `a_commit_that_adopts_what_the_table_has_otherwise_is_damage` |
| RC5 | An open changes nothing before all of this has read; what a session left that no manifest names is removed then. | `write`: `a_log_that_holds_what_a_later_version_wrote_refuses_the_store_and_nothing_is_cut`, `a_page_file_that_no_manifest_names_is_removed_by_the_open_and_made_again`; the campaign: a store that is refused has the fingerprint it had |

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
| W10 | A base is the table as its last record left it, with a free map made from that table and its own pages; its pages are durable before its manifest; the base before stays whole until then. | `a_base_is_the_table_as_its_last_record_left_it`, `a_base_that_was_not_installed_leaves_the_one_before_in_force`, `a_crash_at_any_moment_of_bases_leaves_the_state_of_the_records_that_are_durable`; `base`: `a_table_page_that_did_not_change_stays_where_it_lies`, `a_place_that_is_held_above_the_last_taken_one_is_no_place_of_the_base`; the campaign: `base-as-recorded`, `clean-free-map`, `base-pages-first`, `base-kept`, `journal-cut` |
| W11 | The log is cut up to what a durable record covers, and has a file to turn to: a cut goes on, four rounds at most, until the log takes groups and a durable manifest names the file that it turns to next, also where a commit turned the log under it. `Ok` says that it ended so; where commits took each file as fast as it was made, it answers `Error::NotReady` and is made again. | `the_log_is_cut_up_to_what_a_durable_record_covers`, `a_cut_that_a_commit_turns_the_log_under_ends_with_a_file_to_turn_to`, `a_file_of_the_log_that_no_record_covers_is_kept`, `a_crash_at_any_moment_of_cuts_of_the_log_loses_no_commit_that_was_durable`, `a_turn_whose_file_cannot_be_named_is_given_up_and_the_log_takes_groups_as_before`; `log`: `the_log_turns_to_another_file_and_drops_what_is_covered`; the campaign: `log-cut`, `ready-named` |
| W12 | Several writes of a write-back are in flight at once, four where the options do not say; the first that is refused is the answer, and no run is taken up after it. | `the_writes_of_a_write_back_are_in_flight_together_up_to_the_limit`, `a_write_in_flight_that_is_refused_is_the_answer_and_the_write_back_is_made_again` |
| W13 | A replacement of the manifest that did not end is settled, and ends no session; until then nothing is written that only one of the two manifests would bring back, and every call that replaces the manifest settles it first. | `a_base_that_is_left_in_doubt_is_settled_by_the_next_call_and_ends_no_session`, `a_turn_of_the_log_that_is_left_in_doubt_is_settled_before_the_next_commit_is_appended`, `page_files_whose_naming_is_left_in_doubt_are_named_before_a_load_ends`, `a_call_that_comes_while_a_doubt_is_settled_takes_nothing`, `a_doubt_whose_manifest_cannot_be_read_stays_and_one_that_does_not_read_ends_the_session`, `a_doubt_whose_manifest_is_neither_of_the_two_ends_the_session`, `a_crash_while_a_base_is_in_doubt_or_is_settled_leaves_a_base_that_reads`; `files`: `a_manifest_is_replaced_whole`, `a_replacement_that_fails_says_how_far_it_got`; the campaign: `manifest-sync`, `dir-sync` |
| W14 | No commit waits for a turn. A commit turns the log itself, by the one append and with a file that is ready: behind its group where that fills the file, and before it where the file takes no group any more. With no file ready, a file that is full goes on taking groups past its size. Where the file takes none any more and no file is ready, the commit is refused by an error of its own, `Error::NoFileReady`, and is counted; it has changed nothing, and it is taken behind the next cut, in the same session. | `a_commit_turns_the_log_itself_where_a_file_is_ready_and_says_so_where_none_is`, `a_full_file_goes_on_taking_groups_while_no_file_is_ready`, `a_commit_that_failed_has_not_happened_and_the_next_is_taken_after_a_turn`, `a_commit_that_comes_while_the_log_is_rolled_is_taken_and_none_is_lost`, `a_turn_is_counted_where_the_commit_behind_it_fails`, `a_crash_at_any_moment_of_a_turn_of_the_log_leaves_a_log_that_reads` |
| F1 | The last page number of every directory range of 1,042,441 numbers is the store's own. | `ledger`: `a_table_whose_lower_range_has_no_page_is_given_its_filler_by_the_next_write_back`; `a_write_back_that_crosses_a_directory_range_writes_the_filler_below_it` |
| F2 | Every directory range below the one with the highest page has a filler, and no other has one. | `a_write_back_that_crosses_a_directory_range_writes_the_filler_below_it`, `a_commit_that_adopts_a_page_beyond_the_border_is_given_its_filler_by_the_write_back_that_covers_it`, `a_crash_while_a_write_back_crosses_a_directory_range_leaves_no_range_without_a_page`, `a_making_whose_pages_lie_beyond_a_border_writes_the_filler_below_them`; `base`: `a_table_with_a_gap_of_a_whole_directory_page_is_not_laid_out` |

## 4. What is durable, and the recovery

A commit appends its group and syncs nothing. `Store::sync_log` makes
every commit durable that has happened, and so does everything that has
to: a write-back for the commits it covers, a cut of the log for the
files it names closed.

A write-back is one call, `WriteSession::carry_out`, in this order (W7):

1. The log is synced up to the commit that the write-back covers.
2. The images are written, sorted by place; those that lie one behind
   the other are one write, and up to four writes are in flight (W12).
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
taking groups and no file ready, and is made again. The journal is cut
by the base only.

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
| An open | the file layer's error, or `Error::Damaged` and its kin by name | there is none; the next open recovers the same store |

A full device is no case of its own: it is the refusal of the operation
that needed room (`lignin_io::sim::Fault::Enospc`), and
`a_fault_at_any_operation_of_a_life_leaves_a_store_that_agrees_with_what_it_was_told`
has each operation of a life of commits, loads, write-backs and a base
refused in turn, as an error of the device and as a full one, and holds
the store that is opened behind it to what the session was told.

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
after other operations, bases, and views that are held and read back
later. The file system is frozen at every operation that changed what a
crash can leave. Every state that the crash plans leave of such an image
is opened, and the store that the open returns is held to the model: the
commit it is at and the write-backs in force are among those that the
moment of the image allows, and it has the pages of exactly that state,
with their bytes. One state in eight goes on with a commit, a write-back,
a cut and a base and is opened once more; one in sixteen of the others is
given a record of a kind that this version does not write, and has to be
refused with nothing changed; and a few of each lineage go on as lineages
of their own, two crashes deep. Two runs in four inject no fault, one
fails syncs, and one fails every kind of operation. One run in three has
files of the log that are full at their first group: there the commit
behind a cut turns the log behind its group, with nothing synced, so
that a turn can fall between any two groups. A run counts the commits
that turned the log and the turns that its cuts made.

`lignin-crash v2 planted` is the campaign's own acceptance test. It
plants 25 defects, one at a time, and requires each to be found by a
violation of a kind the defect makes, in a run whose seed is clean with
nothing planted: 20 rules of the store that the feature `planted` of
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
| `log-sync` | a sync of the log behind its first | W1 | a state is before a commit that was reported durable, or the open refuses a file of the log that was named closed and is shorter than the manifest says |
| `journal-sync` | a sync of the journal behind its first | JL1 | a state has fewer write-backs than were in force |
| `pages-sync` | every sync of a page file | W4, W7 | a page file of a recovered state is no file of the store |
| `manifest-sync` | the sync of the new manifest before its rename | W13 | the manifest of a state does not read |
| `dir-sync` | the sync of the store's directory | MK1, W13 | a state of the making is neither no store nor the store |

The one rule that is not planted there is RC1's position in the journal
(section 3.6).

What the campaign does not have yet, because the store does not: pins
and the release of them, files that a checkpoint shares, and holes.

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
manifest or records a write-back has the other turn, which is only ever
tried, never waited for: a call that finds it taken answers
`Error::NotReady`. Its holder keeps it over the syncs it makes, and
alone takes the journal's lock. So a reader goes on whatever is in a
sync, and a commit waits for no sync of a write-back, of a base or of a
cut of the log (W14), with one exception: a commit whose append was
taken back has the log made durable before it answers (section 5), and
waits its turn for that sync. While a replacement in doubt is settled, a
commit takes nothing and says so. The tests of W6 show it by holding
each sync of those calls in turn and making a commit and a read from
another thread meanwhile.

The syncs a call makes, as
`a_commit_makes_no_sync_and_every_other_call_as_many_as_its_order_asks_for`
counts them:

| Call | Syncs |
| --- | --- |
| a commit, also one that turns the log, a hand-over, a read, `verify` | none; a commit whose append was taken back has the log made durable before it answers (section 5) |
| the end of a load | one for each page file it wrote to |
| `sync_log` | one, and none where every commit is durable |
| a write-back | one for each page file it wrote to and one for the journal; one more where the log is not durable up to the commit it covers |
| a cut with a file ready, nothing to turn and nothing to cut | none |
| a cut that makes the file to turn to | four: the file and its name, the new manifest and its name; one more for each file of the log that is not durable, which are two behind a commit that turned the log |
| the first cut of a session that finds a turn due | nine where the log is durable: the four of the file it makes, one for the start of the file it turns to, and the four of the next |
| a base | five with one page file: its pages, the file the journal goes on in and its name, the new manifest and its name |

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
- **One write of a write-back in flight, unless the store is told
  otherwise** (`Options::writes_in_flight`, W12). The design asks for
  several writes in flight from the first version, and the store has
  them: the setting takes any count, and the tests of W12 and a run of
  the crash campaign are made at 4. The default is 1 because more bought
  nothing where it was measured. The maker's sitting on a disk, six
  rounds, had a write-back with 4 in flight no shorter than with 1 by
  more than the rounds differ, and the process took 1.08 to 1.35 times
  the processor time (1.24 in the middle), all of the difference kernel
  time of the threads that write. **Not measured:** a disk on which the
  writes themselves wait. There the writes of a write-back that are in
  flight together can shorten it, and that is what the setting is kept
  for.
