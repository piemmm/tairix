# tairix-browse

Stability tier: **experimental**.

The shared directory-browser engine (`plans/APPWIN.md` AW5): the one
navigation model and themed listing renderer every directory browser in
the system composes, so the `files.app` windowed file manager and the
desktop session's trusted file picker (`plans/CAPABILITY_USE.md` CU6)
can never diverge in navigation semantics, listing policy, or look.

- **Entries** (`Entry`/`EntryKind`): each listed child carries its name,
  its kind — including `Link(LinkTarget)`, which shows a symbolic link
  *and* names what it resolves to, because a file manager needs both
  facts — and the display metadata a file manager needs — apparent
  `size` and the modification `Time64` — mapped straight from the one
  `fs_readdir` stream the source already produced, so no child is opened
  and statted to fill a listing. `EntryKind` refines the VFS's
  file/directory split with the one distinction a manager must make
  structurally: a `<Name>.app` directory is a `Bundle` — a sealed unit the
  user launches, not a folder to descend into — by the ABI's one bundle-name
  test (`tairix_abi::appinfo::is_bundle_name`), which a dragged bundle's own
  picture is checked against too.
- **Content-type registry** (`media`): the one closed registry both the drawn
  file-type icon and the "Open With…" association vocabulary read, so the two
  can never drift apart. `MediaType` names a type by its IANA (or TAIRiX
  vendor) media-type spelling (`as_str` / `from_media_str`, round-tripping
  case-insensitively); `Ending::of(name)`, `lib/path`'s, is what ends a name — a
  RISC OS file type after a comma (`,ff9`) and an extension after a dot, each
  only after a stem, which it also answers — `media_for_name(name)` maps that ending to its type
  (ASCII-case-insensitive, allocating nothing), `name_endings(media)` lists
  the endings a type is known by, and `media_for_entry(entry,
  parent)` classifies a listed entry — `inode/directory` for a directory
  whatever its name, `application/x-tairix-service` for a `<Name>.app` listed
  from the system service store (`tairix_abi::SYSTEM_SERVICE_STORE`) and
  `application/x-tairix-app` elsewhere, and the extension's type for a regular
  file, falling closed to `application/octet-stream`. `MediaType::icon` is the
  `lib/icon` `IconKind` drawn for the type: deliberately **many-to-one** and
  the only part of the registry allowed to be, so two types are never merged
  merely because they draw alike (an application declaring the vanished type
  would silently stop matching its own files). `MediaType::parent` is the
  **subclass relation** the freedesktop.org shared-mime-info database models
  (`text/x-csrc` is a subclass of `text/plain`): every readable-text type names
  `text/plain` as its broader type — `image/svg+xml` reaches it through
  `application/xml` — while everything binary names none, the chain is finite
  and acyclic, and association matching walks it, so naming a format precisely
  never narrows what can open it. The whole registry is a **display and offer
  hint only**: it decides a glyph and which applications are *offered*, never
  an operation; authority stays in the VFS and the launcher. A file its name
  does not type is the type its volume records as its RISC OS filetype
  (`media_for_filetype`, `media_for_document(name, recorded)`), read by the
  listing's `EntryReader` (`plans/ICONS.md` I18).
  `icon_for_entry(entry, parent)` is the one classification both views draw
  through: the registry's glyph, except that a plain directory *known* to hold
  something takes `IconKind::FolderFilled`, and `entry_icon` asks for the
  composite of its `FolderSample` (`folder_sample`, by file `Family`). Only a
  known answer changes the icon, so an unprobed, empty, or unreadable folder is
  the plain one. `drag_picture` is what a drag carries of an entry: its class
  picture, and a bundle's or a RISC OS application's own picture by its path
  (`IconRequest::carried`), a shortcut's by the path it resolves to, a
  thumbnail or a folder's fan crossing as its class.
- **Folder occupancy** (`Occupancy`, `DirectorySource::has_children`,
  `resolve_occupancy`): a directory's `size` is `0` and no VFS surface reports
  a child count, so "what does this folder hold?" is a separate per-child read
  of one batch. An `Entry` carries the four honest answers — `Unprobed`,
  `Empty`, `NonEmpty(sample)`, `Indeterminate` (refused or failed) — and
  `resolve_occupancy` (behind `Browser::resolve_occupancy` and the desktop's
  own) answers only the indices its caller passes, probing only an entry that
  still needs one, so a hundred-thousand-entry directory costs what is on
  screen. It reports an entry only when its picture moved. A refusal is
  recorded rather than retried, and a fresh listing resets every answer. A
  source that does not implement the probe answers `NotImplemented`, which
  reads as `Indeterminate`: the trusted picker takes that default
  deliberately, so it exercises no directory-read authority it does not need.
  A source that probes *elsewhere* answers `Probe::Pending`, which leaves the
  entry unanswered and asks again next resolve — that is what lets a caller
  resolve occupancy from inside a paint while the paint performs no I/O at
  all.
- **Probe desk** (`Probes`, `vfs::probe_batch`, `vfs::probe_directory` under
  `rt`): the deferred probe's policy, shared by the file manager and the
  desktop. Asks are recorded and read by a worker as one batch, one batch in
  flight at a time; a refusal is an answer; a held answer survives one resolve
  pass, so the desk is bounded by the screen; a reported change to a folder,
  or a fresh listing of its parent, drops what is held or in flight for it. A
  `sweep` after a pass over every surface drawing cues drops each wanted
  folder no pass asked about, a landed batch holds the next until it runs,
  and `MAX_WANTED_PROBES` bounds what one pass may want. A stopped desk
  answers as a source that does not probe.
- **Sort** (`SortMode`/`Order`/`sort_entries`): the one listing order every
  view shares — directories first, then a key with a direction, names
  compared as the `Order`'s endings show them, with a case-insensitive
  tiebreak (the name shown, then the name held) so the result never depends
  on the source's incidental order; a watch's merge orders by the same value.
  The default is name-ascending; `Browser::set_sort_mode`, and a presentation
  changing its endings, re-order in place, keeping the selection on the same
  entry.
- **Scrolling columns** (`column::ScrollColumn`): the one offset-plus-bar
  every scrolling surface here holds — the listing, the places rail, the
  chooser, an Info window — moved by the wheel (`wheel`) and by the bar's
  own pointer routing
  (`route`) through one definition. The offset is a request the surface's
  geometry clamps each time it is used, so a resize never leaves it past the
  end. A held end button or track steps again on the bar's own cadence: the
  surface folds `repeat_deadline` into its wait and, when it falls due, steps
  the column through `repeat` (`render::scroll_repeat` and its rail, chooser
  and Info-window counterparts).
- **Model** (`Browser` over the injected `DirectorySource` seam):
  transactional, fail-closed navigation — descend, climb to the parent,
  refresh, a selection cursor, and the shared sort applied to every
  listing. The new directory is listed *before* any state changes, so a
  refused or failing read leaves the browser exactly where it was, and the
  engine never fabricates an entry: it shows exactly what its source
  returns, with every permission decision staying in the VFS behind the
  source under the composing process's own identity.
- **A listing may not be ready yet** (`Listing`, `Browser::resume`): a source
  that reads the directory on the calling thread answers `Listing::Ready`; one
  that reads it *elsewhere* — every interactive surface, whose loop must not
  stall on a slow disk — answers `Listing::Pending`, and the embedder asks again
  when its own wake says the answer has landed. Pending is never an error and an
  error is never retried by waiting. A pending navigation has moved **nothing**:
  `resume` commits the location, the entries, and exactly the history change the
  original gesture owed, all at once, so the transactional guarantee above is
  unchanged and a refusal that arrives late is reported in place.
  `Browser::is_listing` / `listing_target` are what a view draws its cue from.
  Nothing in the engine polls, waits, or sleeps.
- **The deferral policy is shared** (`ListingDesk<C>`): one request slot and
  one answer slot per consumer, the staleness rule that drops an answer for
  somewhere the caller has since left, and the round-robin that stops one busy
  consumer starving another. A consumer's reads in flight are kept by what
  each was taken for, so one that moves on while a read hangs on a slow device
  is read where it went at once, and a request already being read is never
  handed out twice. `recorded` counts the reads a take or refresh gave the
  workers, so an embedder wakes one only when a call moves it, never for a
  consumer asking again for a read queued or under way. It holds no lock, no thread, and no syscall, so
  every rule is a host test; the embedder supplies the exclusion and the
  blocking. A consumer is whatever ordered key the program names it by — the
  desktop session's icon column and trusted picker, each file-manager window —
  and gets its own slot the first time it asks, until the program `forget`s it:
  two consumers sharing one slot would each discard the other's answer and
  neither would ever settle.
- **Readers per volume** (`lanes`): every piece of off-loop work runs on the
  lane of the volume it touches (`Lane`), routed by the binding covering its
  place in the namespace's view list (`Routes`, read once per mount change by
  `Routes::read` under `rt`), one worker to a lane at a time (`Serving`), with
  a spare started whenever every worker is busy and a third waiting one
  leaving (`Crew`). So a slow or failing device holds up only the work aimed
  at it. While the memory-pressure band is not normal (`Crew::adopt_band`), a
  worker with nothing to do lets go of what it holds for its work, a decode
  worker among it, before it rests. Work another set of workers does on a volume holds its lane off
  these (`hold`, under `rt`): from the moment the hold waits no worker takes
  work there, and it is the holder's once the work under way there ends, which
  the workers' own wake (`LaneSignal`) tells it apart from theirs. The file
  manager's readers and the desktop session's listing and file work both take
  their volumes from this one definition.
- **Followed bundles** (`follow`): while a listed bundle is shown, the files
  its picture is read from are followed. A reader arms a change wait on its
  manifest, `Resources/` and icon before reading them (`Follower::decode`,
  under `rt`), a thread of the readers' own parks on the waits
  (`Follower::follow`), and a change has the bundle read again, decoded only
  where its files differ. `BundleFollows` — lock-, thread- and syscall-free —
  holds whose waits are armed, keeping a follow only while its desk still
  follows the bundle through the wait it was armed in, lets go of every follow
  on a volume about to be ejected (`release_within`), and hands each follow
  let go to the reader of its own volume's lane to end (`end`). The desktop
  session's icon readers and the file manager's follow bundles through it
  alone.
- **Live listings** (`watch`, `docs/src/filesystem/watch.md`): every directory
  view follows its folder through a kernel directory watch with the one
  implementation here. `WatchedDirectory::list` arms the watch on the
  descriptor before listing through it, so no change falls between the two,
  `join`s its consumer's wait-set once and withdraws that member before its
  descriptor can close, and `drain`s a report into `EntryChange`s decoded
  exactly as a listing's records are. The `Watches<C, H>` desk — lock-,
  thread- and syscall-free like `ListingDesk` — hands a consumer taking a
  listing the watch armed with it (`took`, whose `Took` names what to join and
  what to let go), reads a reload through the watch already held
  (`relisting`), and drops a drain for somewhere the consumer has left. `merge_changes` (behind `Browser::apply_changes`) folds a
  report into a sorted listing in one pass plus a sort of the changes, and a
  reload keeps the focus, the selection and each folder's occupancy cue on
  their entries, so a refresh never blinks. `render::shown_listing` and
  `listing_damage` scope the repaint to the rows a change moved.
- **Navigation history** (`Browser`): a bounded back /
  forward stack (`go_back` / `go_forward`, with `can_go_back` /
  `can_go_forward` supplying the enable state of the Back / Forward toolbar
  controls) and `navigate_to(components)`, the
  jump-to-an-arbitrary-location primitive (neither an ancestor nor a listed
  child — the file manager's "go to Trash" location uses it to reach
  `Library/Trash`). Every one of these is the same transactional, fail-closed
  navigation as descend / climb: the target is listed before any state or
  history changes, a fresh navigation clears the forward branch, and the
  history is a bounded ring that drops the oldest location rather than growing
  without bound. Asking for the folder already shown while a navigation is on
  its way elsewhere gives that navigation up and reads the folder afresh, so
  the source stops reading the place given up, and reports the change.
  `Browser::navigations` counts every navigation begun, so a caller that asked
  for something at one count knows whether the user has gone anywhere since.
- **Frame model** (`chrome`, `plans/NEW-FILEMANAGER.md` FM4b): the pure
  model behind the drawn toolbar, host-proven ahead
  of the chrome it drives. `ToolbarModel::for_browser` snapshots which
  `ToolbarCommand` is actionable — Back / Forward / Up reflect the navigation
  history and depth (`can_go_back` / `can_go_forward` / `!is_root`); Refresh,
  the view toggle, and sort are always available — plus the active view and
  sort so a tool renders disabled (never hidden) when it cannot apply.
  `ToolbarCommand::icon`
  gives each command its `lib/icon` glyph, and `apply_command(browser, cmd)`
  is the one shared, **read-only** dispatch (Back / Forward / Up / Refresh /
  view step / sort cycle over `ViewMode::next` and `SortMode::next`) both
  the toolbar click and its keyboard accelerator run through, so they cannot
  diverge and the read-only picker can drive the same toolbar.
  `ContextMenuModel::for_browser(browser, has_clipboard)` snapshots which
  `ContextCommand` the right-click menu offers is actionable: Open / Open
  With… / Get Info… / Rename / Cut / Copy / Delete act on the selection and sit
  on the submenu the selection's own row opens — `File ‘notes.txt’`, or
  `Selection` for several items, disabled with its reason when nothing is
  selected — Open With… is offered only for a regular file (a directory
  descends and a bundle launches itself, so neither has an application to
  choose), and Select All / Clear Selection / Paste act on the folder, Paste
  needing only the app's held clipboard — threaded in, since the clipboard
  lives in the app, not the browser — and Empty Trash follows them only where
  `showing_trash` says the window shows the user's Trash, greyed while it is
  empty. Each command's `label()` and
  keyboard-`shortcut()` caption drive its declared row, and `CONTEXT_COMMANDS`
  is the one order the rows are declared in. Display ▸ and New ▸ are not
  commands: New ▸ always opens, offering Folder and then each `BlankDocument`
  an installed application writes (`blank_documents`); its rows answer
  `ContextChoice::NewFolder` and `ContextChoice::NewDocument`.
  `is_enabled` is **derived from** `reason`, so a row can never grey out with
  nothing to say — the reason is the text the seat shows as a tooltip when the
  pointer rests on the row, never a caption beside its label. **Nothing here draws a menu**: `context_menu(model, title, quick)`
  declares the row model the desktop's own menu service renders
  (`plans/NEW-MENUS.md`), read back by `context_choice_from_item`, whose
  numbering is that declaration's exact inverse. The files app sends
  it on a secondary-button press and routes the one answer to the same verbs the
  toolbar and keyboard drive.
  The **Open With…** row carries both answers. Its submenu offers the
  highest-ranked candidates a plate can hold (`quick_applications`, bounded by
  `OPEN_WITH_QUICK_MAX`), each naming the bundle whose icon the desktop draws
  beside it. Its own click opens the complete list, which is *not* a menu:
  `open_with::OpenWithChooser` holds the candidates, a selection and a
  `ScrollColumn`, and the renderer's `draw_open_with_chooser` /
  `open_with_row_at` draw a list of `ListRow`s with Open and Cancel, sized to
  the candidates it holds, through one `ListView` the scrolling paths share:
  the wheel (`open_with_scroll_wheel`), the bar (`open_with_scroll_pointer`),
  and the keyboard's reveal (`open_with_reveal`). The list rests at any pixel,
  and a row its edge crosses is drawn whole, cut there, and pressed where it
  shows. A list, because the candidate set grows with the applications a user
  installs and no menu plate can promise to hold it.
- **In-place rename** (`rename`, `Browser::prepare_rename` /
  `Browser::finish_rename`): the model of the file manager's first write
  operation (`plans/NEW-FILEMANAGER.md` FM5), host-tested without a kernel.
  `validate_new_name` spells the typed name through the one shared
  `tairix_path::validate_file_name` rule and rejects a clash with an existing
  sibling or a no-op rename to the same name; `Browser::prepare_rename`
  validates and spells both paths, the caller runs the `fs_rename` wherever it
  may wait (the file manager's reader thread), and `Browser::finish_rename`
  applies the answer, transactional and fail-closed — validated before any
  syscall, a VFS refusal leaves the listing untouched, and a rename that took
  re-lists and follows the entry to its new name unless the view has left that
  folder, answering which. The engine adds no authority (the write is the
  caller's own permission-checked `fs_rename`, no new capability), so the
  read-only picker composes the same `Browser` and never calls it.
- **Activation** (`activate`, `Browser::activate_selected` /
  `activate_index`): the one dispatch-by-kind decision behind a double-click
  or `Enter` (`plans/NEW-FILEMANAGER.md` FM6), so the file manager and the
  picker act identically. Exhaustive over the entry kinds, a link activated
  as what it names: a directory is *descended into* by the engine itself (its
  own fail-closed navigation); a RISC OS application — a `!Name` directory
  anywhere but the catalog of attached volumes, whose entries are volumes — is
  named as `Activation::LaunchRiscOsApplication` for the caller to run where
  it holds `!Run`, found as HostFS finds a name (`document::open_application`),
  and to show as a folder otherwise; a bundle is named as
  `Activation::LaunchBundle` for the caller to launch through the ordinary
  signed app-load gate; a file is named as `Activation::OpenFile` for the
  caller to open in the associated viewer, or as `Activation::MountImage`
  where it holds a volume. A bundle, like a RISC OS application, is both a
  program and a directory, so the caller passes a `BundleIntent`: `Launch`
  runs it, `Browse` descends into it and returns `Descended` like any other
  directory — the caller names what the *gesture* meant, never the kind. The
  target's absolute path is spelled through the one shared `absolute_path`, so
  a launch or open can never name a different node than the browser shows, and
  a name that cannot be spelled fails closed. The engine holds no launch or
  open authority of its own — it decides *what* and *what should happen*, never
  performs the spawn or the `fs_open` (so the read-only picker never launches).
- **Double-click detection is not here.** The pairing rule a pointer
  double-click runs an `Activation` through (`plans/NEW-FILEMANAGER.md` FM12)
  is `tairix_input`'s `DoubleClickTracker`, because its subjects are not only
  this engine's rows — the window manager pairs presses on a window's title
  bar with the same rule. A consumer imports it from `lib/input` and hands
  this engine the item the second press resolved to.
- **"Open With…" association** (`open_with`, `plans/NEW-FILEMANAGER.md` FM6b):
  the pure type→bundle model behind offering a file to a chosen application.
  `association_of` builds an `AppAssociation` from one bundle the shared store
  walk (`lib/appstore`) found, and is the one rule for which bundles open
  documents: a command or an application, in a place its signed kind may run
  from, whose declared MIME table decodes. Anything else, or a corrupt table,
  is skipped rather than offered on a guess. `AppAssociation::opens` is the one
  matching rule: the file's own type, from the shared registry
  (`media_for_document`), or any broader type it is a subclass of
  (`MediaType::parent`), declarations matched however they are cased, so an
  editor declaring `text/plain` opens a `.rs` file. `applications_for` ranks
  the bundles that open a file by how specifically they claim it and, at one
  specificity, keeps the table's order, which a table built from the walk has
  in store precedence. No match is an honest empty answer, never a fabricated
  default, and the declared types are a display hint only: the load gate still
  verifies and capability-checks whichever bundle the user picks. The engine
  never spawns. The renderer draws the candidate list as the scrolled
  `OpenWithChooser` panel above, so the files app can offer the full list —
  however long — where the default open picks the first. `note_handed`,
  `note_application_handed` and `Unclaimed` are the records a surface makes of
  an open, under `DOCUMENT_HANDED` (the bundle and whether it may write),
  `APPLICATION_HANDED` (a RISC OS application folder handed with all it holds:
  the bundle and whether it may write) and `DOCUMENT_UNCLAIMED` (the type) in
  the crate's `38000..38100` event range, never the document's or the
  folder's name.
- **Multi-selection** (`select`, `Browser` selection methods,
  `plans/NEW-FILEMANAGER.md` FM7): the per-listing set of marked entries the
  management verbs act on. `Selection` models a plain click (`single`), a
  `Ctrl`-click (`toggle`), a `Shift`-click range (`range_to`, grown from the
  anchor), and Select All (`select_all`); `Browser::toggle_selection` /
  `extend_selection_to` / `select_all` / `clear_selection` bounds-check every
  index against the live listing. A reload, a re-sort and a watch's report
  keep the selection on the entries it named, a fresh location clears it, and
  an unmodified keyboard move collapses it — standard file-manager semantics.
  `deselect_handed` clears it after a hand-off only while the entry handed,
  by path and node, is still the one chosen.
- **Cut/copy clipboard** (`clipboard`, `Browser::clipboard`,
  `plans/NEW-FILEMANAGER.md` FM7): the cross-directory set the move/copy verbs
  act on. `Browser::clipboard(op)` captures the selected entries onto a
  `Clipboard` (`None` when nothing is selected) as `Listed` — each absolute
  component path and the node the listing showed there — so it survives
  navigating to the paste target and a paste refuses a name that has come to
  hold another node. `plan_paste(clipboard, target)`
  resolves each source to a destination in the target directory, **fail
  closed**: a target inside one of the moved items is `PasteError::WouldRecurse`
  (an exact component-prefix test — `/a/b` is within `/a`, `/ab` is not), and a
  paste back into an item's own directory is flagged
  (`PasteItem::overwrites_source`) for the app to confirm rather than silently
  clobber. The model names *what* would move where; the app carries each item
  out as an operation of the shared engine (`lib/fscopy`) under the user's own
  identity, so composing it grants nothing and the read-only picker never
  builds a clipboard.
- **Paste execution** (`execute`, `plans/NEW-FILEMANAGER.md` FM7b): the pure
  model of *how* a planned paste is carried out, host-proven ahead of the app
  verbs. `paste_strategy(op, source, dest)` decides from the clipboard
  operation and the two items' `VolumeId`s (the 16-byte `fs_stat` volume id):
  a `Copy` streams, a `Cut` within one volume is a single `Rename`, a `Cut`
  across volumes is `CopyThenDelete` — the one `mv`/`st_dev` decision. Each
  file is copied by the shared copy engine (`lib/fscopy`), its holes and
  extended attributes with it. The model does no I/O and the source is deleted
  only after a cross-volume copy fully succeeds — the app performs every
  syscall under the user's own identity, so the read-only picker never runs
  it.
- **Delete** (`delete`, `Browser::plan_delete`, `plans/NEW-FILEMANAGER.md`
  FM7b): the model of *what* a Delete removes, host-proven ahead of the app
  verb. `Browser::plan_delete()` captures the selection into a `DeletePlan`
  (`None` when nothing is selected) whose `DeleteTarget`s each carry the entry
  as `Listed`, so a removal finding another node under the name leaves it
  alone, and whether it was listed as directory-backed — a directory *or* a
  bundle, removed with everything in it, which the confirmation warns of. `DeletePlan::new` is **fail closed**: an
  empty selection, or any target naming the root (an empty component list),
  yields no plan rather than one that could remove nothing or the root.
  `len`/`has_directories` are the honest figures a delete confirmation reports. The
  model names the removals; the app carries them out through the shared engine
  (`lib/fscopy`) under the user's own identity (no new capability), so composing
  it grants nothing and the read-only picker never builds one. The question
  asked first is the renderer's `delete_alert`, a desktop alert naming the honest
  target count and warning about folders; its answers are indexed by
  `DELETE_CONFIRM_INDEX` and `DELETE_CANCEL_INDEX`. Only the write-capable file
  manager builds and carries out a plan — the read-only picker never deletes.
- **Move to Trash** (`trash`, `plans/NEW-FILEMANAGER.md` FM10): the pure model
  of a *recoverable* delete — a delete is reversible when that costs nothing.
  `trash_strategy` decides, from the item's and the Trash directory's
  `VolumeId`s, whether the removal is a cheap `TrashStrategy::Move` (a single
  same-volume rename into Trash, recoverable until emptied) or must fall
  back to the irreversible `TrashStrategy::Unlink` (a cross-volume removal — a
  rename cannot span volumes — an ordinary permanent delete), reusing the same
  volume identity `execute::paste_strategy` compares. `trash_dest_path` resolves
  a collision-free home inside the Trash directory: the original leaf when free,
  otherwise the smallest ` (n)` disambiguation inserted before the extension
  (`notes (2).txt`), reusing the registry's one extension split. It is fail
  closed — it never overwrites an existing trashed item and refuses a root Trash
  dir (`RootTrash`), an invalid original name (`InvalidName`), a disambiguation
  past the per-name limit (`TooLong`), or a search past `MAX_TRASH_NAME_ATTEMPTS`
  (`NoFreeName`). It touches no filesystem and holds no authority (the app
  performs the stat and the rename, one move of the shared engine per target,
  under the user's own identity), so the read-only picker never runs it. `trash_dir` spells the fixed `Library/Trash`
  subtree of the user's home — the one definition the app and its QEMU witness
  share so where a trashed item lands cannot drift. The delete question is
  disposition-aware: `DeleteDisposition` (passed to `delete_alert`) asks a
  recoverable *Move to Trash*, its default answer, or warns of a destructive
  *Delete Permanently*, which `Enter` never chooses, so what the question
  promises always matches what the confirmed delete does (the app decides the disposition from the targets' and
  Trash's `VolumeId`s via `trash_strategy`, FM10b). `empty_trash_plan`
  (`plans/NEW-FILEMANAGER.md` FM11) models the irreversible counterpart —
  emptying the Trash: it turns the Trash directory's listing into a
  `DeletePlan` over its *contents* (never the Trash directory itself), carried
  out by the same recursive removal a permanent delete uses (§2.2), so
  emptying leaves the now-empty Trash folder in place. It returns `None` for an
  already-empty Trash (a no-op, not an error) and is fail closed: a root Trash
  dir (`RootTrash`) or an invalid child leaf (`InvalidName`) refuses the whole
  empty rather than remove outside Trash or silently skip an item. It touches
  no filesystem and holds no authority, so the read-only picker never builds one.
  The file manager wires both verbs through the manager-only toolbar tools
  (FM11b): `ManagerTool::Trash` navigates (`navigate_to`) to the user's Trash —
  the navigable Trash location — and `ManagerTool::EmptyTrash`, enabled only in
  a non-empty Trash (`ManagerToolModel`), builds the `empty_trash_plan`,
  confirms it with the `DeleteDisposition::Permanent` dialog, and hands the plan
  to the same operations worker a delete uses.
- **Drops** (`plans/FILES-INTERACTION.md` FI9): `drop_operation` is the one
  policy a drag's drop is decided by — a copy, or a move with `Shift`; a link
  for `/Storage` volumes alone, which are never copied or moved; and nothing
  for a drop that would put a folder inside itself, leave every item where it
  is, or mix volumes with files. `render::drop_folder_at` resolves the folder a drop at a point
  lands in (a folder under it, else the listing's own folder, and nothing off
  the listing or mid-navigation), and `Browser::set_drop_mark` lights that
  folder's entry, drawn as the shared drop-target look; any change to the
  listing puts the mark out.
- **The band** (`marquee`, `plans/FILES-INTERACTION.md` FI8): a drag across
  the listing's ground. `begin` anchors it in layout coordinates, `sweep`
  selects every entry it covers (`ViewLayout::band_cells`, arithmetic over the
  view's lines and slots) and releases those it leaves unless it began with
  them, touching only the entries that change; `autoscroll` says how fast a
  head held in either end's strip of the window scrolls the listing, `step`
  scrolls and re-sweeps, `cancel` takes back what it selected, and `draw` / `report_band`
  paint it and report the pixels it moved.
- **New ▸** (`create`, `Browser::prepare_entry` / `finish_entry`,
  `plans/FILES-INTERACTION.md` FI10): creating a folder or a blank document in
  the current listing. `validate_new_entry_name` spells the name through the
  one shared `tairix_path::validate_file_name` rule and refuses one a sibling
  holds (`CreateError::Clash`), both before any syscall.
  `Browser::prepare_entry` spells the child path as a `PendingEntry`, making
  nothing; the app makes it (`fs_mkdir`, or an exclusive `fs_open` for a
  document) off its loop, and `finish_entry` takes the answer — re-listing and
  following the selection onto the new entry, ready for the inline rename, if
  the view is still where it was made; a refusal leaves the listing as it was
  (`CreateError::Refused`). The create is the caller's own permission-checked
  call, so the read-only picker never calls it. `NewEntry::suggest_name` gives
  the first free name — `New Folder`, `New Text Document.txt`, then ` 2`, ` 3`
  before any extension — in one pass over the listing. A `BlankDocument` is a
  type whose empty file is a complete document (`MediaType::blank_noun`).
- **Disk images** (`mount`, `plans/DISK-IMAGES.md`): what opening a disk
  image means for every surface that offers it. `Activation::MountImage` names
  a file whose type holds a volume (`MediaType::holds_a_volume`); `MountAct`
  is a mount or an eject, both carried out by `carry_out` over the `rt`
  feature's `image_attach_path` and `volume_detach` — a mount on a
  `MountWorker`, the runtime's one queued worker (`tairix_rt::work::Worker`),
  because an attach waits for a driver, and an eject wherever the launcher's
  own holds on the volume have let go (`files.app`'s reader); and
  `MountDone::shown` answers where the volume is or the refusal, in the one
  wording `files.app` states. `MountAct::eject_chosen` and
  `MountAct::read_only_of` decide what the menu's *Eject* and *Mount
  Read-Only* ask for, the latter refusing an image no path can name; an eject
  of a lost volume asks `lost_eject_question` first and detaches with
  `DetachMode::Lost`; and `within` is the one rule for a place lying on a
  volume being ejected. Why an eject is asked (`EjectAsked`) decides its
  detach mode: an image the user has finished with (`MountAct::finished`) is
  asked `DetachMode::Idle`, and its in-use answer is shown as nothing at all.
  `MountDone::attached` names the volume an attach made, which is the only
  one its surface may let go; `MOUNT_SWITCH` is the file manager's switch for
  an image to attach and show, spelled once for the desktop that starts it so.
- **Drives and volume shortcuts** (`volume`, `plans/PINBOARD.md` §4):
  `locate` is the one resolution of a link to `id::<identity>/` over the
  volumes a caller was handed — Present (preferring the attachment keyed by
  the identity), Absent, or Withheld for one attached for another principal —
  and `Located::refusal` its wording. `DriveClass` and `DesktopDrives` are the
  `files.desktop.*` classes (`/` as the system drive, each `/Storage` entry by
  what backs it), `drive_entry` the icon the desktop draws for one, and
  `shortcuts` the links a drop of volumes makes, by content identity, never a
  twin's key.
- **Settings** (`preferences`, `plans/NEW-FILEMANAGER.md` FM23):
  `FilerPreferences`, the file manager's closed `tairix_appconf` registry of
  `files.*` keys — where a new window opens (`Start`), its view, order, rail
  and toolbar, the presentation, whether a move to the Trash asks, whether an
  image opened is unmounted once closed, and which drives the desktop shows
  (`DesktopDrives`). The desktop session keeps the keys
  in its document, the Settings application edits them in the pane
  `SETTINGS_PANE` names, and `reorder` is the one rule for where a window's own
  order puts its folders.
- **Places / devices rail** (`places`, `layout::SidebarView`,
  `plans/NEW-FILEMANAGER.md`): the shortcut column down the leading edge of a
  file-manager window — the user's own places above, every mounted volume
  they can open below. `Places::new(home, volumes)` is **pure**: it takes the home
  directory's path components and the volumes the caller has already learned
  about and returns an ordered, validated, deduplicated list, so the model
  cannot open, stat, or list anything and is host-proven without a kernel.
  Reading the live mount table is the composing app's job — the file manager
  reads `MOUNT_LIST` through `lib/procinfo`; a volume that is not available,
  or is another principal's withheld one, is no row (`Volume::offered`), so
  none is drawn that would fail on the first click, but its root is still a
  drive wherever it is listed.
  - **One fixed order**, so the rail never reshuffles between two paints of
    the same state: Home — the user's own files — and Desktop, the fixed user
    places, offered whether or not their directories
    exist, since the model does no I/O and a shortcut that silently vanishes is
    less honest than one that says why it cannot open — then a drawn
    separation at `volume_start`, then the accepted storage rows — the
    `/Storage` catalog and each volume directly beneath it, never the root or
    the system tree's own mounts — sorted stably by label. They are sorted *before* deduplication, so which row survives a
    duplicated target depends only on the set of volumes, never on the order
    the mount table happened to page them out in. An empty `home` drops the
    three home-derived rows rather than spelling a row that navigates nowhere.
  - **Fail closed on every offered volume.** A mount record is text this
    process did not author, so `Volume` is validated, never trusted: an empty
    label, one longer than `MAX_PLACE_LABEL`, or one carrying a control
    character is dropped; a target that is not absolute or does not parse into
    components is dropped; a target an already-accepted row (fixed or volume)
    covers is dropped. A malformed volume is never repaired, truncated, or
    guessed at into a row that would navigate somewhere else, and no stale
    volume row is ever fabricated.
  - **The medium is real data.** Each volume carries the storage medium its
    backing device actually declares (the mount record's `BlkMedium`), and
    `tairix_icon::disk_icon` draws only what that reported: a disk whose
    medium rotates is a hard disk on an ATA bus or behind a USB bridge and a
    non-rotating ATA one an SSD, an NVMe namespace and an SD card have their
    own pictures, a USB unit is a flash stick once it reported a non-rotating
    medium and the external drive, which shows no medium, while it reported
    neither, and an undeclared or paravirtual device is the generic drive.
    Nothing here classifies a device by its name or by guesswork.
  - **Below the toolbar, on the listing's row grid.** The command toolbar is
    *window* chrome: its band spans the full window width at the top, so it
    reaches the window's leading edge and aligns with the rest of the
    desktop's chrome. `sidebar_view` therefore insets the rail's top by the
    toolbar band, which puts the rail's first row top exactly at the path
    bar's top and every later row on the same `row_height` grid as the
    listing rows beside it — the rail reads as a navigation pane for the
    whole content region rather than a strip on a grid of its own.
  - **Geometry defined once** (`layout::SidebarView`): the rail's width is
    derived from the theme metrics and the theme's own body face — the padded
    row height plus the measured `WIDEST_FIXED_LABEL`, clamped to a third of
    the window — never a magic constant, so every fixed label fits at any UI
    density.
    `rail_rect`, `row_rect`, and `separator_rect` place the paint and
    `index_at` inverts exactly those rectangles, so the row drawn and the row a
    click resolves to can never disagree; a point outside the rail, on its bar,
    past the last row, or on the separation band resolves to nothing.
  - **A rail longer than the window scrolls** rather than dropping the rows
    past its end, so a machine with many volumes reaches every one. The rows
    are laid out unscrolled (`row_rect`, `separator_rect`) and shown through a
    `lib/controls` `ScrollView` (`view`); while `content_height` exceeds the
    rail, `bar_rect` carves a bar from its trailing edge and `rows_area` is
    what the rows keep. `shown_row_rect` is the part of a row the window shows
    and `index_at` takes a window point, so a row the edge cuts is hit on
    whatever part of it shows; `visible_range` names the rows that show from
    the offset alone, so the paint costs the rows it draws, not the rows the
    rail holds. The offset is the rail's own `ScrollColumn`
    (`Places::scroll`), moved by `render::sidebar_scroll_pointer` (the bar),
    `sidebar_scroll_wheel`, and `sidebar_reveal` (the least scroll that shows
    the cursor's row whole), each reporting the rows and the bar it moved.
  - **Drawn through the shared control.** Each row is a `lib/controls`
    `ListRow`, so it inherits the artwork seam (a volume shows its medium's
    shipped artwork and falls back to the built-in glyph) and every state the
    control offers is real: hover from the pointer, focus from the rail's own
    keyboard cursor while the rail holds the focus field, selected for the row
    matching the browser's current location (`index_of`, an **exact** component
    match — standing inside a subdirectory of a place highlights nothing rather
    than claiming the user is at the place itself), and disabled for a row
    `set_unavailable` marked after a navigation to it was actually refused,
    never a row assumed dead in advance.
  - **The interaction state lives on the model** (`cursor` / `move_cursor`,
    which clamps rather than wraps so a held arrow cannot cycle the rail
    endlessly; `is_focused` / `set_focused`; `hovered` / `set_hovered`;
    `scroll` / `scroll_mut`), so the paint, the hit-test, and the app's key
    routing all read one state. Where the pointer is belongs to the composing
    window, which hands it in; the model never guesses it. The volume rows are
    rebuilt when the kernel's mount notice says the table moved, or when the
    user asks the window to re-read what is there — never by a poll or a timer.
  - The trusted file picker passes no rail (`ManagerChrome::none`), and that
    emptiness is deliberate rather than unfinished: the picker's whole purpose
    is bounded to the directory tree the requesting application was authorised
    to be shown, so a rail offering one-click jumps to arbitrary mounted
    volumes would widen the pick beyond what was asked for. With no rail the
    window is laid out exactly as it is with no sidebar at all.
- **Item-view geometry** (`layout`): three displays over one selection and one
  scroll offset — `ListView` (a column of full-width rows under a column
  header) and `GridView` (a wrapped grid of large or small icon tiles,
  `render::Tiles`) — behind the `ViewLayout` dispatch, the
  one definition of which items show for a given scroll offset, where each is
  laid out, and the point-to-index hit-test. The offset is in pixels along the
  scroll axis: the items are laid out unscrolled at their natural size and
  shown through a `lib/controls` `ScrollView` (`view(offset)`), so the view
  rests at any pixel and an item its edge crosses is drawn whole and cut
  there, never squeezed into what shows or skipped. `row_rect` / `cell_rect`
  are the unscrolled layout, `shown_rect` the part the window shows, and
  `index_at` resolves a window point through the view, so an item is hit on
  whatever part of it shows. Both clamp through the shared
  `scroll::ScrollRange` and share one `reveal` rule — the least scroll that
  shows the selection whole — so the renderer and the pointer hit-test can
  never disagree. `ViewMode` selects the display — `LargeIcons`, `SmallIcons`
  or `List` — and switching preserves the selection and re-reads nothing.
  A line holds only whole tiles (`cells_per_line`), because a tile cut across
  its line could never be scrolled whole. `GridFill` (`tairix_geometry`, whose
  `GridRun` is the one line arithmetic every grid shares) is the
  grid's policy for the space a line has left over, and it is a property of
  the *view*: a **resizable** grid takes `Spread`, sharing the leftover width
  out along the row so the gaps widen by equal amounts and the two end margins
  match — only the space between the tiles moves, a tile never stretches —
  while a **fixed** field, the desktop's icon column, takes `FixedPitch` and
  keeps one tile-plus-gap pitch from the edge its icons hug so an icon does
  not drift when the area's extent changes. The pitch is the floor under
  either policy, so a line that fits its tiles exactly is laid out
  identically, and the axis a grid *scrolls* along is never spread: the lines
  follow one another at their pitch, and the space past the last whole line
  shows the next one cut, one scroll from whole. A trailing desktop column is
  laid out in a frame as long as all its lines, and its view rests on the
  trailing edge at offset zero; the desktop never scrolls it.
- **Column formatting** (`format`): `format_size` (binary units — `1.5
  MiB`), `format_minute` (the listing's modified column, `YYYY-MM-DD
  HH:MM`, blank at the epoch so a stampless file is never given a
  fabricated date), and `format_datetime` (the properties view's
  `YYYY-MM-DD HH:MM:SS` date-and-time spelling, blank at the epoch for the
  same reason) — the file-listing convention shared by both views.
- **Properties** (`properties`, `plans/NEW-FILEMANAGER.md` FM8): the pure
  view model behind the Properties panel. `Properties::from_stat` turns an
  entry's name, its browser
  `EntryKind`, and the node's `fs_stat` `FileStat` into the display fields the
  panel shows — a human kind label (`Folder` / `File` / `Application`), the
  apparent and on-disk sizes (via `format_size`), the raw and octal mode, the
  ten-character permission string (the shared `tairix_abi::fs::mode_string`
  spelling, so it never disagrees with `ls -l`), the owning uid/gid, and the
  four `Time64` stamps rendered with `format_datetime` (blank when the backing
  keeps none — no fabricated wall time), the spelling a symbolic link stores,
  and the node's extended attributes (`Attributes`: `Unread` when the consumer
  never asked, `Unsupported` for a volume that stores none, `Refused` with the
  reason, or the `Visible` set — four distinct facts, never one empty list).
  It reads nothing and holds no authority: the app performs the one
  capability-checked `fs_stat` under the user's own identity and hands the
  result here, so the read-only picker builds the same view.
  `Browser::chosen_target_path` is the shared spelling of the chosen
  node's absolute path the `fs_stat` acts on. The closed `Field` vocabulary is
  the one definition of which facts the General section states and how each
  reads, so the display order, each label, each value, and which facts a given
  node shows cannot drift apart.
- **The Info window** (opened by Get Info…). The trusted picker shows none. The
  file manager's is a **window** of its own
  (`render::draw_properties_window`, sized by `properties_window_extent`), so
  several nodes are inspected at once and the listing stays usable while they
  are: the client is the fields, the permission and ownership controls, and
  the extended-attribute list, with no second panel header inside a window
  that already has a title bar. A section taller than the body — the window
  may be dragged down to its declared floor — is laid out at its natural
  height and shown through it, with a bar beside it, cut at its edges: the
  wheel (`properties_scroll_wheel`), the bar (`properties_scroll_pointer`),
  and the keyboard's reveal of the row a cursor lands on
  (`properties_reveal`) move one `ScrollColumn` per window, and a section
  switch starts the new section at its top. `render::PropertiesFrame` is what it
  draws — `Reading` while the read is in flight, `Refused` with the reason, or
  `Ready` — because the read leaves the loop (one `fs_stat` plus one call per
  attribute key) and an empty summary would be a claim the reader cannot
  check. `render::properties_hit` is the one hit-test over the whole client,
  so the precedence between the controls is stated once: the capability-free
  permission toggles resolve before the privileged ownership control, and a
  press on nothing resolves to nothing.
- **Permission edit** (`mode_edit`, `plans/NEW-FILEMANAGER.md`
  FM8b): the model of committing a new permission mode to a named node,
  host-proven ahead of the drawn permission control. `validate_mode` fails
  closed on any bit above `tairix_abi::fs::FS_MODE_MASK` (the settable
  `rwx`/setuid/setgid/sticky word) — refused, never masked into a different
  mode, so the mode applied is exactly the one asked for. The app validates
  before it asks for the call, a word it refuses being `InvalidMode`; a VFS
  refusal leaves the node's mode unchanged and the app words the kernel's own
  answer. The change is the caller's own permission-checked
  `fs_set_mode` (no new capability), so the read-only picker never calls it.
  The drawn control is the Permissions section, composed of the shared
  `lib/controls` form family with no layout arithmetic of its own: an
  **ACCESS** group — the mode as a `Reading` row over one `Owner`/`Group`/
  `Other` row per class, each slot a `FlagSet` of labelled `Read`/`Write`/
  `Execute` `Checkbox`es — over an **OWNERSHIP** group, stacked by the shared
  plate column (`tairix_controls::stack`). `render::PERMISSION_BITS` /
  `permission_cells` are the one definition of the nine owner/group/other
  `rwx` bits; the paint, `properties_hit` and `properties_permissions_key` all
  read one placement, so a press and a key reach the same toggle. The
  setuid/setgid/sticky bits stay in the octal/symbolic display and are edited
  via `chmod` — a deliberate scope boundary, and a toggle preserves them.
- **Ownership edit** (`owner_edit`, `plans/NEW-FILEMANAGER.md`
  FM8b): the model of committing a new owning user and/or group to a named
  node (the `chown(2)` / `chgrp(2)` shape), host-proven ahead of the drawn
  ownership control. Unlike rename, mode, and mkdir — the user's own
  per-inode-checked writes — reassigning the owner is a **privileged**
  operation: the kernel's secured VFS requires the dedicated `CAP_FS_CHOWN` to
  change the uid or set a group the caller is not a member of, and clears the
  set-*id* bits on any change. The engine models none of that policy — it
  names *what* to change via `OwnerChange` (each field `None` = unchanged,
  `Some(id)` = set), and `validate_owner` fails closed on a field set to the
  reserved `FS_OWNER_UNCHANGED` sentinel as an explicit target. `owner_ids`
  validates and maps `None` onto the sentinel, giving the ids the app asks
  `fs_set_owner` for; a VFS refusal (including the missing-`CAP_FS_CHOWN`
  denial) leaves the ownership unchanged and is stated as
  `OwnerError::Refused`. The drawn control is the Permissions section's
  ownership group: `render::OwnerField` and the `Owner` arm of
  `render::properties_hit` resolve a click to the uid or gid plate it edits,
  and `render::properties_owner_editor_rect` is the row slot the active
  `lib/controls` `TextField` takes. The plates are editable only where the
  launching user holds `CAP_FS_CHOWN` (read from the kernel-attested
  `self_origin`); a session without it is shown them refused, wearing the
  Authority Mark with the reason in the group's footnote, and resolves nothing
  on them.
- **Extended attributes** (`properties::Attribute`, `render::AttrAction`,
  `plans/ARXFS-METADATA.md`): the Properties window lists a node's visible
  extended attributes as selectable rows and applies a typed
  `key = value` line through `fs_attr_set` / `fs_attr_remove`. Keys are
  validated through the shared `tairix_fsmeta::attr::parse_assignment` grammar
  before the call, so a malformed or unknown-namespace key is refused in the
  app rather than by the kernel; the kernel still owns every authorisation
  (write permission on the node, a writable mount, the size bounds, the
  privileged namespaces). Values are opaque bytes shown through the shared
  `tairix_fsmeta::attr::display_value` escaping, so nothing a volume stored
  reaches a surface raw, and a value whose bytes a typed line could not
  reproduce is offered back by key alone. The rows scroll in pixels in the
  band above the `key = value` editor, which stays put; the cursor over them
  is the shared `RowList`.
- **Counting the whole** (`survey`, `plans/NEW-FILEMANAGER.md` FM7b): a
  `Survey` totals the items beneath an operation's sources and the bytes of
  their files, one look at a source or one directory listing a step, before
  the operation begins; a tree it cannot count in full leaves the whole
  uncounted rather than estimated.
- **Progress + cancel** (`progress`, `plans/NEW-FILEMANAGER.md` FM7b): the
  pure display + cancel *state* of a long file operation the file manager
  runs off its event loop. `ProgressModel` carries the operation kind
  (`ProgressOp::Delete`/`Copy`/`Move`/`Trash`, each with the title a refusal
  that stops it is stated under), what it acts on and where to, what is done
  of the counted whole (`Tally`: items, and the bytes a copy streams), the
  item in hand, a smoothed rate, and a *latched* cancel; `fraction` is a share
  only of a counted whole, `headline` and `figures` say what is moving where
  and how far it has got, the rate and time left once its readings have held,
  and an operation waiting for those before it says so. The drawn surface is
  the renderer's `draw_progress_window`, which fills the operation's own
  progress window at `progress_window_extent` with those lines, the window's
  own uncaptioned `Progress` bar (its state from `progress_state`, its motion
  its owner's to clock) and a Cancel `Button`, with `progress_cancel_at` the
  mirror hit-test resolving a click to the drawn Cancel (fail closed off it)
  and `progress_bar_rect` what a frame of the bar's motion repaints. An
  operation asking about a name already taken holds its `Clash`
  (`set_asking`, `question`), its bar still meanwhile, and the window draws in
  place of the figures and Cancel the question and a `ClashPanel` — the
  `Checkbox` answering every later one the same way, then Stop, Replace
  (Merge for a folder) and Skip, the default — answered by pointer and by
  keyboard with a `ClashAnswer`; `progress_window_extent` sizes the window for
  either. The model holds no authority and does no I/O, so the read-only
  picker (which never deletes or copies) never builds one.
  The delete, copy/paste, and move-to-Trash drives are all wired end to end in
  the files app, each in a progress window of its own.
- **Renderer** (`render`): every entry point takes the desktop's
  `tairix_geometry::Scale` and the active `Theme`, and nothing takes a
  typeface: each resolves the body face the theme's own ladder names at that
  scale, so a caller cannot substitute a face the desktop does not draw with,
  and every chrome length — row pitch, tile size, toolbar strip, scrollbar
  gutter, panel and dialog bounds, menu placement — is authored logically and
  converted through that one scale, so the chrome tracks the display density
  the text does. `render_into` paints the current directory
  into a caller-owned `lib/raster` `Surface` in the browser's `ViewMode` — list
  entries as shared `lib/controls` `TableRow`s under a `TableHeader`
  (name/size/modified/type, or name/free/filesystem/health for a listing of
  drives alone — `ListColumns`; a press on a title asks `header_sort_at` for the
  order it means), grid entries as shared `IconTile`s, each carrying the icon of its
  registry-classified type above the label and no plate of its own (only a
  hovered, selected, or focused entry paints a panel behind its icon) — so the
  file manager and the trusted picker render one coherent themed surface, the
  selected item carrying the shared selection state. Both views paint through
  their scrolled `ScrollView`, confined to the item area, so an item can never
  mark the chrome above it or the scrollbar gutter beside it whatever it draws
  inside its own rectangle.
  The caller owns that surface and holds it for the life of its window, so a
  repaint clipped to what one round changed (`Surface::with_clip`) leaves the
  pixels outside the clip standing; `entry_rect` and `item_area` name the
  rectangles such a round reports. `render_into`'s trailing
  `artwork: &mut dyn tairix_icon::IconArtwork` is the
  draw-site icon lookup: for each grid tile it is asked for the classified
  `IconKind` at exactly the side its `Tiles::layout` reserves (the cell
  `Tiles::metrics` sizes as tall as the picture and its name and no taller, the
  large tile shared with the desktop's icon field), and the tile
  blits what it returns or draws the built-in vector glyph when it returns
  `None` — so a missing, oversize, or refused asset degrades to a meaningful
  icon and can never blank the tile. A caller with no cache passes
  `tairix_icon::NoArtwork`; a list row carries the same classified kind in
  its name cell, drawn as the built-in glyph, so a folder and a file are told
  apart without the artwork lookup. `visible_range` is the one definition of
  which entry indices are on screen — dispatching on the view mode over the
  same list/grid geometry both painters use — so what a caller probes and what
  it draws cannot disagree. A vertical `lib/controls` `ScrollBar` is drawn in
  a reserved right-edge gutter over the same `ScrollRange`. `scroll_wheel`
  moves the listing by the wheel's scroll units through the browser's own bar
  — a fixed distance a detent, with what is short of a pixel carried to the
  next turn — and reports the bar and the items it slid; `scroll_pointer`
  routes the bar's own presses and drags and answers whether they repainted
  anything; `reveal_selection` scrolls the least that shows the selection
  whole; and `entry_index_at` is the shared item point hit-test. The in-place
  rename editor is drawn by `draw_rename_field` at the name's laid-out place,
  so it scrolls with its item and is cut with it, while `selection_name_rect`
  names the part that shows. Above the item view it draws
  the command toolbar (`chrome::TOOLBAR_COMMANDS` as a `lib/controls`
  `Toolbar` of themed `IconButton`s, disabled tools muted from the
  `ToolbarModel`); `toolbar_command_at` is that strip's hit-test, returning
  only an *enabled* command (fail closed). The toolbar band is the one piece
  of window chrome here, so `toolbar_bounds` and the three hit-tests that
  invert it (`toolbar_command_at`, `manager_tool_at`, `manager_tool_rect`)
  take the **whole window**, while `content_area` — the window less the rail —
  is what the item view, the scrollbar, and every overlay
  occupy. With no rail (the picker) `content_area` *is* the window, so that
  window is laid out exactly as it always was. Because a *write* action must never
  reach the read-only picker that shares this toolbar, the manager-only write
  tools live in a separate `chrome::ManagerTool` vocabulary (`MANAGER_TOOLS`,
  `ManagerTool::icon`): New Folder, the Trash location (go to the user's Trash),
  and Empty Trash (permanently remove the Trash's contents). A write-capable
  consumer hands `render` a `ManagerChrome`: its tools, a
  `chrome::ManagerToolModel` enable snapshot, and its places rail (the file
  manager passes `MANAGER_TOOLS`, a live model, and its `Places`; the picker
  passes `ManagerChrome::none()`), grouped into one value so a caller cannot
  draw a rail's rows while hit-testing a window that has none. The tools draw
  in their own toolbar group after the read-only commands, each rendered
  disabled (muted, never hidden) when the model reports it inactive — Empty
  Trash is offered only when the current directory is the user's non-empty
  Trash, a fact the file manager computes from `HOME` and threads in.
  `manager_tool_at` is their mirror
  hit-test, resolving only an *enabled* tool (fail closed), so the picker can
  neither draw nor resolve a write tool. `chrome_height` (the toolbar strip)
  is the one header offset the item views, the scrollbar
  gutter, and every hit-test share. `entry_rect` is
  `entry_index_at`'s inverse — the rectangle an item is drawn in, which is what
  a damage report names — and `selection_name_rect` is the narrower rectangle
  the selected item's **name** occupies, read from the drawn controls
  themselves (`TableRow::cell_text_rect` for a list row's name cell,
  `TileLayout::label_rect` for a tile's label band) so the in-place rename editor
  sits on the name rather than over the icon and the columns beside it.
  `draw_properties_window` is the file manager's Properties
  surface, laid out from its own window's client: the metadata fields, the
  Permissions section's labelled `Read`/`Write`/`Execute` flags for each of
  `Owner`/`Group`/`Other`, the uid/gid values editable for a `CAP_FS_CHOWN`
  holder, and the extended-attribute list with its `key = value` editor —
  every one of them placed and hit-tested through the one shared layout.
  When the chrome carries a places rail, `render` paints the rail down the
  leading edge, below the window-wide toolbar band, and lays the listing out
  inside `content_area`: the list or grid and its scrollbar gutter are inset by
  the rail, and their hit-tests (`entry_index_at`, the scrollbar) resolve
  against that same inset area, while the toolbar's (`toolbar_command_at`,
  `manager_tool_at`) take the whole window it spans. `sidebar_index_at` is the
  rail's own mirror, through the rail's scroll. With no rail `content_area` is
  the viewport unchanged, so a window without one is pixel-for-pixel what it
  was before the rail existed. `WIN_WIDTH`/`WIN_HEIGHT` are the one
  browser-view geometry the files app, the picker, and the QEMU vertical's
  host-side assertions share; the files app opens its window `resizable` and
  re-maps this surface on a `WindowEvent::Resized`, laying the same renderer out
  to the new viewport.
- **Path spelling** (`vfs`): `absolute_path` (root-first components into
  a bounded, validated absolute path — each component checked by the shared
  `tairix_path::validate_file_name` rule, the same rule the rename editor
  spells a new name through, before any syscall) and `VfsDirectorySource`,
  the composition over an injected `fetch(path) -> stream` primitive so
  the engine is host-proven end to end without a kernel. A window title is a
  bounded field and a name is not: `spell_title_location` fits a folder's path
  to it by dropping leading components, and `write_document_title` writes a
  document window's whole title — the name, marked while it holds changes and
  when it may only be read, then the application's — cutting the name first,
  so any name makes a title the channel accepts.

`no_std` (with `alloc`); depends only on `lib/abi`, `lib/path`,
`lib/geometry`, `lib/theme`, `lib/raster`, `lib/font`, `lib/controls`, and
`lib/icon` — never a kernel, driver, or window-manager crate. No `unsafe`.
