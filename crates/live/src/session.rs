//! [`GridLive`]: a GridCraft session in a live room. It owns the `craft-live` link, the mapping
//! between the engine and the room's document, and the command gate; the host owns the engine
//! [`Session`] and passes it to each call.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use craft_collab::{ClientMsg, Hub, LiveError, Replica};
use craft_live::ordered::{Action, Ordered, Polled};
use craft_live::step::{LockAnswer, StepFailure, StepSent, StepUndo};
use craft_live::{Access, LiveApp, LiveEditing, LiveStatus, uid_of};
use gridcraft_calc::VolatileSource;
use gridcraft_core::CellRef;
use gridcraft_engine::{EditObserver, EditReport, Session};
use gridcraft_model::Workbook;
use serde_json::Value as Json;

use crate::app::{GridApp, Mapping};
use crate::axis::AxisKind;
use crate::doc::GridDoc;
use crate::gate::{Class, NOT_YET_TEXT, class};
use crate::ids::Id;
use crate::kind::{Grid, GridEdit, GridPos};
use crate::ordered::{
    BUSY_TEXT, LOCK_LOST_BROKEN_TEXT, LOCK_LOST_KEPT_TEXT, LOCK_LOST_LINK_TEXT, LOCK_LOST_TEXT, LOCK_LOST_UNRUN_LINK_TEXT, LOCK_LOST_UNRUN_TEXT,
    Pending, SCOPE, TAKEN_BACK_TEXT, Tracked, request, resolve, send_actions,
};
use crate::remote::build;
use crate::styles::{StyleHash, fnv1a64};
use crate::volatile::LiveVolatile;

/// Another editor, with the selection as the host draws it.
pub type Peer = craft_live::Peer<GridPos>;

/// The revision of what the room's keys mean, in the schema string: peers of another revision
/// read the same keys differently and must not share a room. Count it up whenever a key gets a
/// new meaning or a rule old peers would not follow.
///
/// - 1: the M1 schema ([`crate::schema`]).
/// - 2: a cleared cell is written as content with its author and what they saw
///   ([`CellContent::cleared`](crate::CellContent::cleared)), not `null`; range rewrites leave
///   notes in `meta` (`rw/<uid>`, `clash/<uid>`, [`crate::clash`]).
/// - 3: exclusive steps: the `extras` root (tabs, sheet parts, workbook settings,
///   [`crate::extras`]) and the line parts `ol`, `co` (outline level, collapsed).
/// - 4: comment entries carry `ids` and `mentions` in `sheet/<id>/comments` (MN1); a revision 3
///   peer would write the value back without them.
pub const LIVE_REVISION: u32 = 4;

/// The relay's schema string for this build: `gridcraft/1_r<revision>_<build>` (Ruling R1).
/// `gridcraft/1` is the family the relay types the roots by; `<revision>` is [`LIVE_REVISION`];
/// `<build>` is the compile-time `GRIDCRAFT_LIVE_BUILD` (ASCII letters and digits, at most 40),
/// else the crate version, so a room never mixes engine builds or revisions.
#[must_use]
pub fn schema() -> String {
    let build: String = option_env!("GRIDCRAFT_LIVE_BUILD").unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).take(40).collect();
    let build = if build.is_empty() { env!("CARGO_PKG_VERSION").to_owned() } else { build };
    format!("gridcraft/1_r{LIVE_REVISION}_{build}")
}

/// Why a session did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveFail {
    /// The base bytes did not open as a workbook.
    Open(String),
    /// The base bytes are not the file the room was opened on.
    BaseMismatch,
    Live(LiveError),
}

impl std::fmt::Display for LiveFail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LiveFail::Open(e) => write!(f, "the base file did not open: {e}"),
            LiveFail::BaseMismatch => f.write_str("the base is not the file the room was opened on"),
            LiveFail::Live(e) => write!(f, "the live session did not start: {e}"),
        }
    }
}

/// What running a command did.
#[derive(Clone, Debug, PartialEq)]
pub enum Ran {
    Done(Json),
    /// An ordered edit waiting for the structure lock (G9; not produced yet).
    Queued,
}

/// The base file a room is opened on.
#[derive(Clone, Copy, Debug)]
pub struct BaseFile<'a> {
    pub bytes: &'a [u8],
    /// The file's name, for the format (`.xlsx`).
    pub name: &'a str,
    /// The hash the room says the base has; checked before anything is opened.
    pub expected_sha256: Option<[u8; 32]>,
}

/// Hears the engine's reports and queues the ones for this session's document.
struct Tap {
    queue: craft_live::EditQueue<GridEdit>,
    doc: Arc<std::sync::atomic::AtomicU64>,
}

impl EditObserver for Tap {
    fn edited(&mut self, report: EditReport) {
        if report.doc == self.doc.load(std::sync::atomic::Ordering::Relaxed) {
            self.queue.push(GridEdit::Command(Box::new(report)));
        }
    }
}

type SharedClock = Arc<Mutex<Box<dyn FnMut() -> f64 + Send>>>;

/// A GridCraft document edited live.
pub struct GridLive<H: Hub> {
    core: LiveEditing<Tracked<H>, Grid>,
    map: Mapping,
    observed: Arc<std::sync::atomic::AtomicU64>,
    /// uid to the display name last seen in the roster.
    names: HashMap<String, String>,
    /// The engine's undo hook panicked and was dropped.
    undo_notified: bool,
    /// The replica fell out of step for good (told once).
    broken_told: bool,
    /// The structure lock's queue (one ordered edit at a time).
    ordered: Ordered<Pending>,
    /// An ordered edit that has the lock but waits for the engine to catch up.
    deferred: Option<Pending>,
    /// How many join answers the hub has seen, and how many of them were told.
    joins: Arc<AtomicU64>,
    seen_joins: u64,
    /// Whether the link rejoined since the current run started.
    rejoined_in_run: bool,
    /// `map.resets` when the current run started, and when the notices last looked.
    run_resets: u32,
    /// The run was already dropped and told (the rejoin before it ran): nothing more to say.
    run_told: bool,
    /// A lost lock waiting to be told once the run has settled: `resets` when the run began, and
    /// whether the link rejoined during it.
    lost_pending: Option<(u32, bool)>,
    /// The clock the lock's wait runs on (shared with the link's own).
    clock: Option<SharedClock>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    started: Option<std::time::Instant>,
    /// Frames pumped, the clock where there is none.
    frames: u64,
    /// The unlock for a broken replica was sent.
    broken_sent: bool,
    /// The room this session joined, to leave it by name.
    room: String,
    /// The person's local date and time, for the unmerged copy's name (the web host gives one).
    wall: Option<WallClock>,
    /// The names the unmerged copies were given.
    copy_names: crate::unmerged::Names,
    /// Notices gathered and not taken yet ([`GridLive::take_notices`]).
    told: Vec<String>,
    /// An ordered edit was asked for and its run has not ended (asked, waiting, granted, running
    /// or flushing): the structure lock is, or will be, held by this link.
    ordered_open: bool,
    /// That edit ran (its `finish` ends it once its edits are confirmed).
    ordered_ran: bool,
    /// A renewed ticket held back while an ordered edit is open, and since when.
    ticket_waiting: Option<(String, f64)>,
    /// A renewed ticket went to the hub while connected: the hub switches links once the new one
    /// joined. Until then (or [`SWITCH_WAIT_MS`]) a granted edit does not run.
    switch_since: Option<f64>,
    /// Step commands waiting for the room's step lock, oldest first.
    step_queue: VecDeque<StepJob>,
    /// The step command asked for now, from its request until its last answer.
    step_job: Option<StepJob>,
    /// The editor whose step this window's step waits for (a busy answer), by display name.
    step_waiting: Option<String>,
    /// Edits held while another editor's step pauses this window, oldest first.
    held: VecDeque<Held>,
}

/// A command run as an exclusive step: what to run, and where the selection was when it was
/// asked for (the command runs there once the room has drained).
#[derive(Clone, Debug)]
struct StepJob {
    id: String,
    params: Json,
    /// Where it was asked for, by ids (the tab, the selection, the places its parameters name):
    /// it runs there, or not at all when that was deleted meanwhile (review C2).
    pin: Option<crate::pin::Pinned>,
    /// An Undo (`Some((false, entry))`) or Redo (`Some((true, entry))`) of an earlier step's
    /// undo entry, not a command.
    undo: Option<(bool, u64)>,
}

/// An edit this window took while another editor's step paused it: run, in order, once the
/// pause ends (steps design 2.7, 4.2; review I2).
#[derive(Clone, Debug)]
struct Held {
    id: String,
    params: Json,
    pin: Option<crate::pin::Pinned>,
}

/// Told on another editor's window while their step runs (steps design 4.1).
pub const PAUSED_TEXT: &str = "{name} is changing the sheets… Your typing continues in a moment.";
/// This window's step waits for another editor's.
pub const STEP_WAITING_TEXT: &str = "Waiting for {name}'s change…";
/// This window's step is being made.
pub const STEP_MAKING_TEXT: &str = "Making this change for everyone…";
/// A queued step's tab or cells were deleted by another editor before it could run.
pub const STEP_TARGET_GONE_TEXT: &str = "The sheet or cells this change was for were deleted by someone else. It wasn't made.";
/// A step larger than the room takes.
pub const STEP_TOO_LARGE_TEXT: &str = "That change is too large to make while others are editing.";
/// A step asked for without the link.
pub const STEP_OFFLINE_TEXT: &str = "This change needs the connection to the other editors. Try again once you are reconnected.";
/// The client-loop guard (not a limit a person meets by working).
pub const STEP_RATE_TEXT: &str = "You are making changes like this too quickly. Try again in a moment.";
/// Steps are off because an older editor is in the room (design row 18).
pub const STEP_OLD_PEER_TEXT: &str =
    "This feature is paused because someone in the file uses an older version of the editor. It works again when they reload.";
/// Steps are off because no document service that saves them is in the room (row 19).
pub const STEP_NO_SAVER_TEXT: &str = "This feature needs the document service, which is not running right now. Try again in a moment.";

/// How long a renewed ticket waits for an open ordered edit to end before it goes to the hub
/// anyway. The page asks for a new ticket 480 s after the last one, which came about 100 s
/// before the old one expires (102 s in the GC1 run); failed fetches retried after 5, 10 and
/// 20 s leave about 65 s. So the hold ends with time left for the new link to join, unless the
/// renewal itself came late (a hidden tab's throttled timers): then the old link drops at its
/// expiry and the edit is told as for any drop.
const TICKET_HOLD_MS: f64 = 60_000.0;
/// How long a granted edit waits for a pending link switch (the new link's join).
const SWITCH_WAIT_MS: f64 = 10_000.0;

type WallClock = Box<dyn FnMut() -> chrono::NaiveDateTime + Send>;

const NOT_ACTIVE: &str = "The live workbook is not open any more";
/// Told when the replica cannot catch up and the file has to be reopened.
pub const RESYNC_TEXT: &str = "This window fell out of step with the other editors. Reopen the file to keep editing.";
/// A cut was cancelled because what it took changed: another editor inserted or deleted a row
/// or column, or wrote into the block, or the window was rebuilt from the room. Pasting it would
/// move the wrong cells or wipe their entry.
pub const CUT_CANCELLED_TEXT: &str = "Your cut was cancelled because the cells it took were changed or moved. Cut again to move them.";
/// Says [`CUT_CANCELLED_TEXT`] once, however many ways the cut was cancelled in one frame.
pub(crate) fn tell_cut_cancelled(notices: &mut Vec<String>) {
    if !notices.iter().any(|n| n == CUT_CANCELLED_TEXT) {
        notices.push(CUT_CANCELLED_TEXT.to_owned());
    }
}

/// Told when the engine's undo hook failed.
pub const UNDO_FAILED_TEXT: &str = "Undo stopped working in this window. Reopen the file to get it back.";

impl<H: Hub> GridLive<H> {
    /// Opens `base` as the session's document, checks its hash when one is given, installs the
    /// edit observer, the live undo hook and the shared random numbers, and seeds the replica.
    ///
    /// `hub` must have joined the room naming [`schema()`] (`NativeHub::connect_as(.., Some(&schema()))`
    /// or the web hub's equivalent), so the relay types the room's top-level roots; [`schema()`] is
    /// the one place the string is made. Give the link a clock with [`GridLive::set_clock`] on the
    /// web, so a lock held for a long run has its lease refreshed.
    ///
    /// # Errors
    /// [`LiveFail`].
    pub fn start(hub: H, room: &str, base: &BaseFile, access: Access, uid: &str, session: &mut Session) -> Result<Self, LiveFail> {
        Self::start_inner(hub, room, base, access, uid, session, fnv1a64)
    }

    /// [`GridLive::start`] with the style key hash given (tests force a collision).
    ///
    /// # Errors
    /// [`LiveFail`].
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn start_with(
        hub: H,
        room: &str,
        base: &BaseFile,
        access: Access,
        uid: &str,
        session: &mut Session,
        hash: StyleHash,
    ) -> Result<Self, LiveFail> {
        Self::start_inner(hub, room, base, access, uid, session, hash)
    }

    fn start_inner(hub: H, room: &str, base: &BaseFile, access: Access, uid: &str, session: &mut Session, hash: StyleHash) -> Result<Self, LiveFail> {
        let (wb, seed) = crate::seed::open_base(base)?;
        let (hub, joins) = Tracked::new(hub);
        let core = LiveEditing::<Tracked<H>, Grid>::start(hub, room, &seed, access).map_err(LiveFail::Live)?;
        let title = std::path::Path::new(base.name).file_name().map_or_else(|| base.name.to_owned(), |n| n.to_string_lossy().into_owned());
        let map = crate::seed::seat(session, wb, &seed, title, uid, hash, base.name)?;
        let doc = map.doc;
        let observed = Arc::new(std::sync::atomic::AtomicU64::new(doc));
        let mut live = GridLive {
            core,
            map,
            observed,
            names: HashMap::new(),
            undo_notified: false,
            broken_told: false,
            ordered: Ordered::new(SCOPE),
            deferred: None,
            joins,
            seen_joins: 0,
            rejoined_in_run: false,
            run_resets: 0,
            run_told: false,
            lost_pending: None,
            clock: None,
            started: None,
            frames: 0,
            broken_sent: false,
            room: room.to_owned(),
            wall: None,
            copy_names: crate::unmerged::Names::default(),
            told: Vec::new(),
            ordered_open: false,
            ordered_ran: false,
            ticket_waiting: None,
            switch_since: None,
            step_queue: VecDeque::new(),
            step_job: None,
            step_waiting: None,
            held: VecDeque::new(),
        };
        if let Err(e) = live.bind(session) {
            // Do not leave the document open in the host's session.
            if let Some(i) = session.document_index(doc) {
                session.close_document(i);
            }
            return Err(LiveFail::Open(e.to_string()));
        }
        Ok(live)
    }

    /// Hooks the engine up to the session's document: the edit observer, the live undo hook and
    /// the shared random numbers. Call again when the document is re-created under a new id (a
    /// reopen), after [`GridLive::document_replaced`].
    fn bind(&mut self, session: &mut Session) -> gridcraft_engine::Result<()> {
        session.set_observer(Some(Box::new(Tap { queue: self.core.queue(), doc: self.observed.clone() })));
        self.bind_undo(session)?;
        let source: Arc<dyn VolatileSource> = self.map.vol.clone();
        session.set_volatile_source(self.map.doc, Some(source))
    }

    /// The live undo hook, bound to this session's document by id (not to whichever is active).
    fn bind_undo(&self, session: &mut Session) -> gridcraft_engine::Result<()> {
        let queue = self.core.queue();
        session.set_live_undo_hook_for(
            self.map.doc,
            Some(Box::new(move |redo| {
                queue.push(if redo { GridEdit::Redo } else { GridEdit::Undo });
                true
            })),
        )
    }

    /// The engine document of this session was re-created under `doc` (the host reopened it):
    /// follow it, and set the observer, the undo hook and the random source up again.
    ///
    /// # Errors
    /// The engine refused the new document.
    pub fn document_replaced(&mut self, session: &mut Session, doc: u64) -> Result<(), String> {
        let Some(i) = session.document_index(doc) else { return Err(NOT_ACTIVE.to_owned()) };
        session.set_active(i);
        self.map.doc = doc;
        self.observed.store(doc, std::sync::atomic::Ordering::Relaxed);
        self.bind(session).map_err(|e| e.to_string())
    }

    fn activate(&self, session: &mut Session) -> Result<(), String> {
        let i = session.document_index(self.map.doc).ok_or_else(|| NOT_ACTIVE.to_owned())?;
        if session.active_index() != i {
            session.set_active(i);
        }
        Ok(())
    }

    /// One frame: retries what an open undo group held back, shares the local edits, takes in
    /// the other editors' edits and carets, and says who else is here.
    pub fn pump(&mut self, session: &mut Session) -> Vec<Peer> {
        // A reset the app's hook did not see: nothing of the old undo state may run on the new sheet.
        // Today only the test hook moves the count without the hook: a guard, not a real path.
        self.map.clear_undo_for_resets();
        if self.core.live().unconfirmed_edits() == 0 {
            // Everything this window wrote has been ordered: no delete can have missed it.
            self.map.recent.clear();
        }
        let cut = session.clipboard.as_ref().is_some_and(|c| c.cut && c.doc_uid == self.map.doc);
        let copying = session.clipboard.as_ref().filter(|c| c.doc_uid == self.map.doc).map(crate::ordered::CopyId::of);
        if session.clipboard.is_some() {
            // Copied (again) since: an earlier end of copy mode is no longer what it holds.
            self.map.copy_ended = None;
        }
        let peers = {
            let mut app = GridApp { session, map: &mut self.map };
            self.core.pump(&mut app)
        };
        // After the flush: a refused edit is put back first, so changes held back for an open
        // undo group are applied on top of that and not wiped by it.
        let retry = {
            let mut app = GridApp { session, map: &mut self.map };
            app.retry(self.core.live().doc())
        };
        if let Err(e) = retry {
            log::warn!("gridcraft-live: a held-back change did not land: {e}");
            self.core.end(RESYNC_TEXT);
        }
        for p in &peers {
            self.names.insert(uid_of(&p.id).to_owned(), p.display.clone());
        }
        // The other editors' changes are in: a cut they made stale was cancelled. Checked before
        // this window's own ordered run, whose insert or delete ends cut mode as any local one does.
        if cut && !session.clipboard.as_ref().is_some_and(|c| c.cut && c.doc_uid == self.map.doc) {
            tell_cut_cancelled(&mut self.map.notices);
        }
        // Copy mode ended by those changes, not by the user: a waiting Insert Copied Cells
        // still runs from its copy.
        if copying.is_some() && session.clipboard.is_none() {
            self.map.copy_ended = copying;
        }
        self.drive_ordered(session);
        self.drive_steps(session);
        let now = self.now();
        self.hand_ticket(now);
        self.after_pump(session);
        self.stamp_unmerged();
        peers
    }

    /// A copy handed over in this pump gets the time it was made, for its name.
    fn stamp_unmerged(&mut self) {
        if let Some(u) = self.map.unmerged.as_mut()
            && u.at.is_none()
        {
            u.at = self.wall.as_mut().map(|f| f()).or_else(crate::unmerged::local_now);
        }
    }

    /// The copies of this replica's local edits that craft-live was about to drop (a run taken
    /// back, a resync, damage, a replaced or a refused replica, or a session ended with edits the
    /// room never confirmed): the base with them as `.xlsx`, named uniquely
    /// ([`crate::unmerged_name`]). Empty when none waits. Taken once; every hand-over since the
    /// last take is in it. Hosts call this after every pump, before [`GridLive::take_notices`].
    ///
    /// The person is told only once a copy exists: [`crate::UNMERGED_TEXT`], or for a run taken
    /// back its own notice, which the host gives the copy's Save action. A kept state that builds
    /// into no workbook comes back as a recovery file ([`crate::RECOVERY_TEXT`]): nothing kept is
    /// ever dropped.
    pub fn take_unmerged(&mut self) -> Vec<crate::UnmergedCopy> {
        self.gather_notices();
        self.stamp_unmerged();
        let Some(u) = self.map.unmerged.take() else { return Vec::new() };
        let built = crate::unmerged::build(&self.map.file, &u.states);
        let mut copies = Vec::new();
        for bytes in built.workbooks {
            let name = self.copy_names.next(&self.map.name, u.at, "xlsx");
            copies.push(crate::UnmergedCopy { name, bytes, taken_back: u.taken_back, recovery: false });
        }
        if !copies.is_empty() && !u.taken_back {
            self.told.push(crate::unmerged::UNMERGED_TEXT.to_owned());
        }
        for bytes in built.unbuilt {
            let name = self.copy_names.next(&self.map.name, u.at, "yrs");
            copies.push(crate::UnmergedCopy { name, bytes, taken_back: u.taken_back, recovery: true });
        }
        if copies.iter().any(|c| c.recovery) {
            self.told.push(crate::unmerged::RECOVERY_TEXT.to_owned());
        }
        copies
    }

    /// Keeps `state` as if craft-live had handed it over (an unbuildable state, for the test that
    /// it does not sink the others).
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn keep_unmerged_state(&mut self, state: Vec<u8>) {
        self.map.keep_unmerged(state);
    }

    /// Whether a copy of unmerged edits waits for [`GridLive::take_unmerged`].
    #[must_use]
    pub fn has_unmerged(&self) -> bool {
        self.map.unmerged.is_some()
    }

    /// The person's local date and time, for the unmerged copy's name (a browser host passes
    /// the page's; native hosts have the system's by default).
    pub fn set_wall_clock(&mut self, clock: WallClock) {
        self.wall = Some(clock);
    }

    /// Local edits the room has not confirmed, kept as the unmerged copy before this session goes,
    /// whatever the link's state: an edit sent while connected may still wait for the next chunk
    /// of its ordered run, or for a retry after a refusal, and goes with the session. A copy that
    /// also landed is harmless; a lost one is not. Only a broken link keeps nothing more
    /// (craft-live handed its edits over at the break), and a viewer has none.
    fn keep_unconfirmed(&mut self) {
        if matches!(self.core.status(), LiveStatus::Broken(_) | LiveStatus::ReadOnly) || self.core.live().unconfirmed_edits() == 0 {
            return;
        }
        if let Some(state) = self.core.live().doc().map(GridDoc::state) {
            self.map.keep_unmerged(state);
        }
    }

    /// Ends the link for `reason` when the host says the session is over (the page reopened the
    /// file in another room, or the ticket lost edit access). Queued edits are flushed first, and
    /// every edit the room has not confirmed is kept as the unmerged copy, whatever the status
    /// says: the room is being left, so what was sent to it may never be ordered. Only a link
    /// that is already Broken keeps nothing more: craft-live handed its edits over at that break.
    /// Hosts take the copy with [`GridLive::take_unmerged`].
    pub fn end(&mut self, session: &mut Session, reason: &str) {
        if matches!(self.core.status(), LiveStatus::Broken(_)) {
            return;
        }
        if session.document_index(self.map.doc).is_some() {
            self.flush(session);
        }
        self.keep_unconfirmed();
        self.core.end(reason);
        self.stamp_unmerged();
    }

    fn after_pump(&mut self, session: &Session) {
        // A reset the app's hook did not see still moved the count: the undo state clears here.
        // Today only the test hook moves the count without the hook: a guard, not a real path.
        self.map.clear_undo_for_resets();
        if self.core.live().doc().is_some_and(GridDoc::needs_resync) && !self.broken_told {
            // craft-live gives no way to replace a replica in place, and a full state must never
            // be applied onto the stuck one: end the link, and the reopened file builds a new one.
            self.broken_told = true;
            self.core.end(RESYNC_TEXT);
        }
        if session.live_undo_failed() && !self.undo_notified {
            self.undo_notified = true;
            self.map.notices.push(UNDO_FAILED_TEXT.to_owned());
        }
        for (uid, rest) in std::mem::take(&mut self.map.ranged) {
            let who = self.names.get(&uid).cloned().unwrap_or(uid);
            self.map.notices.push(format!("{who} {rest}"));
        }
        for (uid, cell) in std::mem::take(&mut self.map.lost) {
            let who = self.names.get(&uid).cloned().unwrap_or(uid);
            self.map.notices.push(format!("{who} also changed {cell}; their value was kept."));
        }
        for (uid, cell, value, what) in std::mem::take(&mut self.map.removed) {
            let who = self.names.get(&uid).cloned().unwrap_or(uid);
            self.map.notices.push(format!("{who} deleted the {what} where you had typed {value}. Your entry in {cell} was removed."));
        }
        for skipped in std::mem::take(&mut self.map.undo_skipped) {
            let named: Vec<(Option<String>, String)> =
                skipped.into_iter().map(|(uid, at)| (uid.map(|u| self.names.get(&u).cloned().unwrap_or(u)), at)).collect();
            self.map.notices.push(crate::undo::skipped_text(&named));
        }
        if self.map.undo.take_trimmed() {
            self.map.notices.push(crate::undo::UNDO_TRIMMED_TEXT.to_owned());
        }
        self.start_replays();
        for n in std::mem::take(&mut self.map.notices) {
            self.core.push_notice(n);
        }
    }

    /// Puts the ordered undos and redos the last flush took off the stacks into the lock's queue,
    /// unless someone else already built on their lines.
    fn start_replays(&mut self) {
        for r in std::mem::take(&mut self.map.replays) {
            if let Some(text) = self.replay_refusal(&r) {
                self.map.notices.push(text);
                self.replay_over();
                continue;
            }
            let crate::undo::Step::Ordered { inverse, region: (sheet, axis, ids), .. } = &r.step else { continue };
            let pending = match &**inverse {
                crate::op::Op::Undelete { .. } => Pending {
                    command: String::new(),
                    anchors: Vec::new(),
                    count: 0,
                    undelete: Some((*sheet, *axis, ids.clone())),
                    undo: Some(r.clone()),
                    clip: None,
                },
                _ => Pending {
                    command: if *axis == AxisKind::Rows { "home.deleteRows" } else { "home.deleteColumns" }.to_owned(),
                    anchors: ids.iter().map(|line| crate::ordered::Slot { sheet: *sheet, axis: *axis, line: *line }).collect(),
                    count: 0,
                    undelete: None,
                    undo: Some(r.clone()),
                    clip: None,
                },
            };
            match self.enqueue(pending) {
                Ok(_) => self.map.replay_busy = true,
                Err(text) => {
                    self.map.undo.put_back(r.step, r.redo);
                    self.map.notices.push(text);
                    self.replay_over();
                }
            }
        }
    }

    /// The ordered undo or redo is over (run, refused or given up): the undos and redos asked
    /// for meanwhile are queued again, in order, for the next flush.
    fn replay_over(&mut self) {
        self.map.replay_busy = false;
        for redo in std::mem::take(&mut self.map.held) {
            self.core.queue().push(if redo { GridEdit::Redo } else { GridEdit::Undo });
        }
    }

    /// An ordered undo or redo that never ran (nothing was written) goes back on its stack,
    /// unless the sheet was reloaded since it was taken off: then the history it belonged to was
    /// cleared (and the user told), so it is dropped.
    fn replay_unrun(&mut self, p: &Pending) {
        if let Some(r) = &p.undo {
            if !self.replay_stale(r) {
                self.map.undo.put_back(r.step.clone(), r.redo);
            }
            self.replay_over();
        }
    }

    /// The replay was taken off its stack before the last reset: its keys and ops belong to the
    /// replaced replica.
    fn replay_stale(&self, r: &crate::undo::Replay) -> bool {
        r.resets != self.map.resets
    }

    /// "Alice changed these rows since; not undone" when a later op by someone else touched the
    /// lines an ordered undo would change.
    fn replay_refusal(&self, r: &crate::undo::Replay) -> Option<String> {
        let crate::undo::Step::Ordered { op, region, .. } = &r.step else { return None };
        let log = self.core.live().doc().map(|d| d.ops_from(0)).unwrap_or_default();
        let what = if region.1 == AxisKind::Rows { "rows" } else { "columns" };
        match crate::undo::touched_by(&log, op, region, &self.map.uid) {
            crate::undo::Touched::No => None,
            crate::undo::Touched::By(uid) => {
                let who = self.names.get(&uid).cloned().unwrap_or(uid);
                Some(format!("{who} changed these {what} since; not undone"))
            }
            crate::undo::Touched::Unknown => Some(format!("These {what} may have been changed since; not undone")),
        }
    }

    /// The gate: LOCAL and FREE commands run now; an ORDERED one waits for the lock, as does a
    /// FREE one that changes whole rows or columns ([`crate::ordered::routed`]); anything else is
    /// refused with [`NOT_YET_TEXT`], and the workbook is untouched.
    ///
    /// # Errors
    /// The refusal, or the command's own error, as text for the user.
    pub fn run(&mut self, session: &mut Session, id: &str, params: Json) -> Result<Ran, String> {
        // A reset the app's hook did not see: a stale undo must not run on the rebuilt sheet.
        self.map.clear_undo_for_resets();
        // A command that changes whole rows or columns with these parameters (or this
        // clipboard) is carried by the ordered command named here, through the lock.
        let routed = crate::ordered::routed(session, id, &params);
        let class = if routed.is_some() { Class::Ordered } else { class(id) };
        // Another editor's step pauses this window: its edits wait, by ids, and run after it.
        let edits = matches!(class, Class::Free | Class::Ordered | Class::Step) || matches!(id, "edit.undo" | "edit.redo");
        if edits && self.core.paused().is_some() && self.core.editable() {
            self.activate(session)?;
            let pin = self.pin_for(session, &params);
            self.held.push_back(Held { id: id.to_owned(), params, pin });
            return Ok(Ran::Queued);
        }
        match class {
            Class::Local => {
                self.activate(session)?;
                if matches!(id, "file.close" | "window.close") {
                    // Edits queued in this frame become updates while the workbook is still open:
                    // after the close nothing can read them.
                    self.flush(session);
                }
                let done = session.execute(id, params).map_err(|e| e.to_string())?;
                self.flush(session);
                Ok(Ran::Done(done))
            }
            Class::Free => self.run_free(session, id, params),
            Class::Ordered => {
                self.activate(session)?;
                if !self.core.editable() {
                    return Err(self.core.not_editable());
                }
                let pending = request(session, &self.map.layout, routed.unwrap_or(id), &params)?;
                self.enqueue(pending)
            }
            Class::Step => self.ask_step(session, id, params, None),
            Class::NotYet => Err(NOT_YET_TEXT.to_owned()),
        }
    }

    /// Why a step command cannot be asked for now, as the text for the person (the greyed
    /// control's tooltip); `None` when it can.
    #[must_use]
    pub fn steps_refusal(&self) -> Option<String> {
        if !self.core.editable() {
            return Some(self.core.not_editable());
        }
        if self.core.steps_available() {
            return None;
        }
        Some(
            match self.core.steps_off_reason() {
                Some(craft_collab::REASON_OLD_PEER) => STEP_OLD_PEER_TEXT,
                Some(craft_collab::REASON_NO_SAVER) => STEP_NO_SAVER_TEXT,
                // Switched off, no step right, or a relay without steps: today's text.
                _ => NOT_YET_TEXT,
            }
            .to_owned(),
        )
    }

    /// Queues `id` (or an Undo or Redo of a step) as an exclusive step: it runs once the room's
    /// step lock is this window's and the room has drained ([`GridLive::pump`]).
    fn ask_step(&mut self, session: &mut Session, id: &str, params: Json, undo: Option<(bool, u64)>) -> Result<Ran, String> {
        self.activate(session)?;
        if let Some(why) = self.steps_refusal() {
            return Err(why);
        }
        let pin = if undo.is_some() { None } else { self.pin_for(session, &params) };
        self.step_queue.push_back(StepJob { id: id.to_owned(), params, pin, undo });
        self.next_step();
        Ok(Ran::Queued)
    }

    /// Where a command asked for now acts, by ids.
    fn pin_for(&self, session: &Session, params: &Json) -> Option<crate::pin::Pinned> {
        let d = session.documents().iter().find(|d| d.uid == self.map.doc)?;
        crate::pin::Pinned::capture(&self.map.layout, d.wb.active_sheet(), &d.selection, params)
    }

    /// Puts the window where `pin` says (its tab and selection) and gives the parameters as
    /// they read now; `None` (told) when the place was deleted.
    fn go_to_pin(&mut self, session: &mut Session, pin: Option<&crate::pin::Pinned>, params: &Json) -> Option<Json> {
        let Some(pin) = pin else { return Some(params.clone()) };
        let Ok((si, sel, params)) = pin.resolve(&self.map.layout, params) else {
            self.map.notices.push(STEP_TARGET_GONE_TEXT.to_owned());
            return None;
        };
        if session.active().is_some_and(|d| d.wb.active_sheet() != si)
            && session.execute("sheet.activate", serde_json::json!({ "sheet": si })).is_err()
        {
            self.map.notices.push(STEP_TARGET_GONE_TEXT.to_owned());
            return None;
        }
        let _ = session.set_selection_quiet(self.map.doc, sel);
        Some(params)
    }

    /// Runs the edits held during another editor's step, in order, once no step pauses this
    /// window.
    fn replay_held(&mut self, session: &mut Session) {
        if self.core.paused().is_some() {
            return;
        }
        while let Some(h) = self.held.pop_front() {
            let Some(params) = self.go_to_pin(session, h.pin.as_ref(), &h.params) else { continue };
            if let Err(why) = self.run(session, &h.id, params) {
                self.map.notices.push(why);
            }
            if self.core.paused().is_some() {
                break;
            }
        }
    }

    /// Asks for the lock for the next queued step when none is open.
    fn next_step(&mut self) {
        if self.step_job.is_some() {
            return;
        }
        let Some(job) = self.step_queue.pop_front() else { return };
        self.core.step_request(crate::gate::STEP_KIND, crate::gate::is_slow(&job.id));
        self.step_job = Some(job);
    }

    /// The step machine's answers since the last frame: run the step once the room drained,
    /// end it once ordered or failed, then ask for the next.
    fn drive_steps(&mut self, session: &mut Session) {
        if let Some((redo, entry)) = self.map.step_undo.take() {
            let id = if redo { "edit.redo" } else { "edit.undo" };
            if let Err(why) = self.ask_step(session, id, Json::Null, Some((redo, entry))) {
                self.map.notices.push(why);
            }
        }
        // The pause and transition events are the machine's; this window reads the pause state.
        let _ = self.core.take_step_events();
        while let Some(answer) = self.core.step_poll() {
            match answer {
                LockAnswer::Busy { holder } => self.step_waiting = Some(holder),
                LockAnswer::Granted { .. } => self.step_waiting = None,
                LockAnswer::Drained { token } => self.run_step(session, token),
                LockAnswer::Ordered { .. } => self.end_step(None),
                LockAnswer::Failed(why) => self.end_step(Some(why)),
            }
        }
        self.replay_held(session);
        self.next_step();
    }

    /// This window's step ended: told when it failed.
    fn end_step(&mut self, failed: Option<StepFailure>) {
        self.step_job = None;
        self.step_waiting = None;
        if let Some(why) = failed {
            let text = self.failure_text(why);
            if !self.map.notices.contains(&text) {
                self.map.notices.push(text);
            }
        }
    }

    fn failure_text(&self, why: StepFailure) -> String {
        match why {
            StepFailure::TooLarge => STEP_TOO_LARGE_TEXT.to_owned(),
            StepFailure::Offline => STEP_OFFLINE_TEXT.to_owned(),
            StepFailure::Rate => STEP_RATE_TEXT.to_owned(),
            StepFailure::Unavailable | StepFailure::NoRight | StepFailure::ReadOnly => {
                self.steps_refusal().unwrap_or_else(|| crate::step::STEP_FAILED_TEXT.to_owned())
            }
            _ => crate::step::STEP_FAILED_TEXT.to_owned(),
        }
    }

    /// The room drained for this window's step: run its command once, where it was asked for,
    /// and send the whole change as the step's one op.
    fn run_step(&mut self, session: &mut Session, token: u64) {
        let Some(job) = self.step_job.clone() else {
            self.core.step_release(Some(token));
            return;
        };
        // What was typed before goes out first, on its own.
        self.flush(session);
        // The engine must hold everything the replica holds before the command runs on it: a
        // remote change held back for an open undo group is applied now, or the step waits for
        // nothing and is not made (it would write older values over others' cells; review M6).
        if !self.map.pending.is_empty() {
            let done = {
                let mut app = GridApp { session, map: &mut self.map };
                app.retry(self.core.live().doc())
            };
            if done.is_err() || !self.map.pending.is_empty() {
                self.core.step_release(Some(token));
                self.step_job = None;
                self.map.notices.push(crate::step::STEP_FAILED_TEXT.to_owned());
                return;
            }
        }
        if let Err(e) = self.activate(session) {
            self.core.step_release(Some(token));
            self.step_job = None;
            self.map.notices.push(e);
            return;
        }
        // The command runs where it was asked for, by ids; not at all when that went.
        let Some(params) = self.go_to_pin(session, job.pin.as_ref(), &job.params) else {
            self.core.step_release(Some(token));
            self.step_job = None;
            return;
        };
        self.map.step = Some(job.id.clone());
        let ran = match job.undo {
            Some((redo, entry)) => {
                self.map.undo_target = Some(entry);
                self.core.queue().push(if redo { GridEdit::Redo } else { GridEdit::Undo });
                Ok(())
            }
            None => session.execute(&job.id, params).map(|_| ()).map_err(|e| e.to_string()),
        };
        // A command that refused may still have changed the workbook before it did (the
        // engine keeps what it changed): what it changed goes out as the step all the same, so
        // every window ends as this one (sweep, review I1). Its error is told.
        if let Err(e) = ran {
            self.map.notices.push(e);
        }
        let sent = {
            let mut app = GridApp { session, map: &mut self.map };
            self.core.step_flush(&mut app, StepUndo::Untracked)
        };
        self.map.step = None;
        match sent {
            Ok(StepSent::Sent { .. }) => {}
            Ok(_) => self.end_step(None),
            Err(e) => {
                let why = e.why();
                // A refusal the mapping already worded (an undo refused) is not told twice.
                let worded = why == StepFailure::NotShared
                    && self.map.notices.iter().any(|n| n == crate::step::UNDO_REFUSED_TEXT || n == crate::step::REDO_REFUSED_TEXT);
                self.end_step(if worded { None } else { Some(why) });
            }
        }
        self.after_pump(session);
    }

    /// Another editor's step this window is paused for: their display name.
    #[must_use]
    pub fn paused_by(&self) -> Option<String> {
        self.core.paused().map(|p| p.holder.clone())
    }

    /// Whether this window has a step asked for or running.
    #[must_use]
    pub fn step_open(&self) -> bool {
        self.step_job.is_some() || !self.step_queue.is_empty()
    }

    fn run_free(&mut self, session: &mut Session, id: &str, params: Json) -> Result<Ran, String> {
        self.activate(session)?;
        if !self.core.editable() {
            return Err(self.core.not_editable());
        }
        // Rows or columns this command's own report inserts or deletes would go out unordered:
        // the mapping refuses them while this names it.
        self.map.free_run = Some(id.to_owned());
        // The UI names no `range` (the engine takes the selection or the current region): the
        // range a rewrite acts on is resolved now, before it runs, for the note it leaves.
        self.map.free_range = if params.get("range").is_none() { gridcraft_engine::cmd::data::acted_range(session, id, &params) } else { None };
        let done = session.execute(id, params);
        if done.is_ok() {
            if id == "formulas.calculateNow" {
                self.core.queue().push(GridEdit::CalculateNow);
            }
            self.flush(session);
        }
        self.map.free_run = None;
        self.map.free_range = None;
        Ok(Ran::Done(done.map_err(|e| e.to_string())?))
    }

    /// Runs `id` as a free command whatever the gate says (the test that a free run's own rows or
    /// columns are refused).
    ///
    /// # Errors
    /// As [`GridLive::run`].
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn run_free_for_test(&mut self, session: &mut Session, id: &str, params: Json) -> Result<Ran, String> {
        self.run_free(session, id, params)
    }

    /// Lowers the most cells one command may write ([`crate::local::CELLS_MAX`]). For tests only.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn set_cells_max(&mut self, n: usize) {
        self.map.cells_max = n;
    }

    /// How many range-rewrite notes and answers the room holds (`crate::clash`). For tests only.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    #[must_use]
    pub fn notes_held(&self) -> (usize, usize) {
        self.core.live().doc().map_or((0, 0), |d| (d.meta_entries(crate::clash::RW).len(), d.meta_entries(crate::clash::CLASH).len()))
    }

    /// Cells holding a formula written while a range it names was rewritten by someone else
    /// (a sort, a shift of cells): the host marks them until the formula is written again.
    /// (sheet index, cell).
    #[must_use]
    pub fn marked_cells(&self) -> Vec<(usize, CellRef)> {
        self.map.clash.marked(&self.map.layout)
    }

    /// Brings deleted lines back (the undo of a delete, G11's, and tests): an `Undelete` op,
    /// through the same lock as any ordered edit.
    ///
    /// # Errors
    /// The refusal, as text for the user.
    pub fn undelete_lines(&mut self, session: &mut Session, sheet: Id, axis: AxisKind, ids: Vec<Id>) -> Result<Ran, String> {
        self.activate(session)?;
        if !self.core.editable() {
            return Err(self.core.not_editable());
        }
        self.enqueue(Pending { command: String::new(), anchors: Vec::new(), count: 0, undelete: Some((sheet, axis, ids)), undo: None, clip: None })
    }

    fn enqueue(&mut self, pending: Pending) -> Result<Ran, String> {
        let now = self.now();
        match self.ordered.request(pending, now) {
            Ok(actions) => {
                self.ordered_open = true;
                self.ordered_ran = false;
                self.send(&actions);
                Ok(Ran::Queued)
            }
            Err(_) => Err(BUSY_TEXT.to_owned()),
        }
    }

    fn now(&mut self) -> f64 {
        if let Some(c) = &self.clock {
            return c.lock().map_or(0.0, |mut f| f());
        }
        self.native_ms().unwrap_or(self.frames as f64 * 16.0)
    }

    /// Milliseconds since the first call; none on the web, which has no clock (the host gives one
    /// with [`GridLive::set_clock`], and frames stand in for it).
    #[cfg(not(target_arch = "wasm32"))]
    fn native_ms(&mut self) -> Option<f64> {
        #[allow(clippy::disallowed_methods)] // off wasm only, as clippy.toml asks
        let start = *self.started.get_or_insert_with(std::time::Instant::now);
        Some(start.elapsed().as_secs_f64() * 1000.0)
    }

    #[cfg(target_arch = "wasm32")]
    fn native_ms(&mut self) -> Option<f64> {
        None
    }

    fn send(&mut self, actions: &[Action]) {
        send_actions(&mut self.core, actions);
    }

    /// One frame of the ordered edit's queue: the relay's word on the lock, a rejoin, the edit
    /// itself when it may run, and the unlock once the edit is ordered.
    fn drive_ordered(&mut self, session: &mut Session) {
        self.frames = self.frames.saturating_add(1);
        let now = self.now();
        if matches!(self.core.status(), LiveStatus::Broken(_)) && !self.broken_sent {
            self.broken_sent = true;
            let actions = self.ordered.replica_broken();
            self.send(&actions);
        }
        for ev in self.core.take_lock_events() {
            let actions = self.ordered.on_lock(&ev, now);
            self.send(&actions);
        }
        let joins = self.joins.load(std::sync::atomic::Ordering::Relaxed);
        if joins > self.seen_joins {
            if self.seen_joins > 0 {
                let actions = self.ordered.rejoined(now);
                self.send(&actions);
                self.rejoined_in_run = true;
                // The relay gave the lock back with the old link, so a run that has not started
                // would be refused: it is dropped here, and `finish` gives the grant back.
                if let Some(p) = self.deferred.take() {
                    self.replay_unrun(&p);
                    self.run_told = true;
                    self.map.notices.push(LOCK_LOST_UNRUN_LINK_TEXT.to_owned());
                }
            }
            self.seen_joins = joins;
            self.switch_since = None;
        }
        if self.switch_since.is_some_and(|since| now - since >= SWITCH_WAIT_MS) {
            // The new link never joined (refused, or another room): the hub kept the old one.
            self.switch_since = None;
        }
        if self.switch_since.is_some() {
            // A grant on the link about to close would be freed with it: wait for the new one.
            self.finish_ordered();
            return;
        }
        let polled = self.ordered.poll(self.core.newest_seq(), now);
        let polled = match polled {
            Polled::Nothing => self.deferred.take().map_or(Polled::Nothing, Polled::Run),
            other => other,
        };
        match polled {
            Polled::Nothing => {}
            Polled::Run(p) => {
                self.ordered_ran = true;
                self.rejoined_in_run = false;
                self.run_told = false;
                self.run_resets = self.map.resets;
                self.run_pending(session, p);
            }
            Polled::GaveUp { holder, item } => {
                self.ordered_open = false;
                self.replay_unrun(&item);
                let who = self.holder_name(&holder);
                self.map.notices.push(format!("{who} is still changing the sheet's structure. Your change was not made; try again in a moment."));
            }
            Polled::Refused { item, code, .. } => {
                // The relay refused the structure lock outright (a later relay's code): nobody
                // holds it, so the edit is not made and the queue is free again at once.
                log::warn!("gridcraft-live: the structure lock was refused ({})", code.as_deref().unwrap_or("no code"));
                self.ordered_open = false;
                self.replay_unrun(&item);
                self.map.notices.push(LOCK_LOST_UNRUN_TEXT.to_owned());
            }
            Polled::LockLost { .. } | Polled::RunRefused { .. } => {
                if let Some(p) = self.deferred.take() {
                    // It never ran, but free edits made while it waited were under the lock too.
                    self.replay_unrun(&p);
                    if !self.run_told {
                        let text = if self.rejoined_in_run { LOCK_LOST_UNRUN_LINK_TEXT } else { LOCK_LOST_UNRUN_TEXT };
                        self.map.notices.push(text.to_owned());
                    }
                } else if matches!(self.core.status(), LiveStatus::Broken(_)) {
                    // The replica broke: the relay never answered for the edit.
                    if !self.run_told {
                        self.map.notices.push(LOCK_LOST_BROKEN_TEXT.to_owned());
                    }
                } else {
                    // Whether the edit was kept or taken back is only known once the run has
                    // settled (the relay's answer to its last submit): told below, once.
                    self.lost_pending = Some((self.run_resets, self.rejoined_in_run));
                }
            }
        }
        if let Some((resets, rejoined)) = self.lost_pending {
            let moved = self.map.resets != resets;
            if self.run_told {
                // A dropped edit was told when it was dropped; edits typed meanwhile that were
                // taken back were warned of there.
                self.lost_pending = None;
            } else if moved || self.core.local_settled() {
                self.lost_pending = None;
                let text = if !moved {
                    // Nothing was taken back: the lock report came after the edits were ordered.
                    LOCK_LOST_KEPT_TEXT
                } else if rejoined {
                    LOCK_LOST_LINK_TEXT
                } else {
                    // The relay refused the edit; the link took it out of the replica, and
                    // `LiveApp::reset` and `resync` put the engine back at the room's state.
                    LOCK_LOST_TEXT
                };
                self.map.notices.push(text.to_owned());
            }
        }
        self.finish_ordered();
    }

    /// Unlocks once the run's edits settled (`Ordered::finish`, every frame until it does), and
    /// notes that the ordered edit ended: its state then goes back to idle.
    fn finish_ordered(&mut self) {
        if self.deferred.is_none() {
            let settled = self.core.local_settled();
            if self.broken_sent || (self.ordered_ran && settled) {
                self.ordered_open = false;
                self.ordered_ran = false;
            }
            let actions = self.ordered.finish(settled);
            self.send(&actions);
        }
    }

    fn holder_name(&self, holder: &str) -> String {
        let uid = uid_of(holder);
        self.names
            .get(uid)
            .cloned()
            .filter(|_| !holder.is_empty())
            .unwrap_or_else(|| if holder.is_empty() { "The relay".to_owned() } else { "Another editor".to_owned() })
    }

    /// Runs an ordered edit that holds the lock: its lines are found again by id, the command runs
    /// on today's positions, and its edit is shared in one transaction.
    fn run_pending(&mut self, session: &mut Session, p: Pending) {
        if !self.core.editable() {
            let why = self.core.not_editable();
            self.map.notices.push(why);
            self.replay_unrun(&p);
            return;
        }
        if !self.map.pending.is_empty() || self.map.restore.is_some() || session.in_group(self.map.doc) {
            // The engine has not applied everything the room holds, or an undo group is open.
            self.deferred = Some(p);
            return;
        }
        if let Err(e) = self.activate(session) {
            self.map.notices.push(e);
            self.replay_unrun(&p);
            return;
        }
        if let Some(r) = &p.undo {
            if self.replay_stale(r) {
                // The sheet was reloaded while it waited: the history was cleared, so it never runs.
                self.replay_over();
                return;
            }
            // Checked again now the lock is held: an op may have come in while it waited.
            if let Some(text) = self.replay_refusal(r) {
                self.map.notices.push(text);
                self.replay_over();
                return;
            }
            // Anything else queued goes out first, so it is not taken into the undo's step.
            self.flush(session);
        }
        // The command an undo runs lands on the other stack and does not clear redo.
        self.map.replay = p.undo.clone();
        if let Some((sheet, axis, ids)) = p.undelete {
            self.core.queue().push(GridEdit::Undelete { sheet, axis, ids });
            self.flush(session);
        } else {
            match crate::ordered::clipboard_kept(&p, session, &self.map.layout, self.map.copy_ended.as_ref())
                .and_then(|()| resolve(&p, &self.map.layout))
            {
                Err(text) => self.map.notices.push(text),
                Ok(params) => match session.execute(&p.command, params) {
                    Ok(_) => self.flush(session),
                    Err(e) => self.map.notices.push(e.to_string()),
                },
            }
        }
        self.map.replay = None;
        if p.undo.is_some() {
            self.replay_over();
        }
    }

    fn flush(&mut self, session: &mut Session) {
        let mut app = GridApp { session, map: &mut self.map };
        self.core.flush(&mut app);
        self.after_pump(session);
    }

    /// Whether the host may offer `id` now: LOCAL and FREE commands (ordered ones from G9).
    #[must_use]
    pub fn allows(&self, id: &str) -> bool {
        match class(id) {
            Class::Local | Class::Free | Class::Ordered => true,
            Class::Step => self.steps_refusal().is_none(),
            Class::NotYet => false,
        }
    }

    /// Why `id` is not offered now, for the greyed control's tooltip; `None` when it is.
    #[must_use]
    pub fn refusal(&self, id: &str) -> Option<String> {
        match class(id) {
            Class::Local | Class::Free | Class::Ordered => None,
            Class::Step => self.steps_refusal(),
            Class::NotYet => Some(NOT_YET_TEXT.to_owned()),
        }
    }

    #[must_use]
    pub fn status(&self) -> &LiveStatus {
        self.core.status()
    }

    /// "Waiting for Bob's change…" while an ordered edit waits for another editor's lock.
    #[must_use]
    pub fn status_line(&self) -> Option<String> {
        self.status_parts().map(|(text, name)| text.replace("{name}", &name))
    }

    /// [`status_line`](Self::status_line) as its text (an English key with `{name}`, to translate
    /// before filling) and the name that goes in it.
    #[must_use]
    pub fn status_parts(&self) -> Option<(&'static str, String)> {
        if let Some(p) = self.core.paused() {
            return Some((PAUSED_TEXT, p.holder.clone()));
        }
        if let Some(who) = &self.step_waiting {
            return Some((STEP_WAITING_TEXT, who.clone()));
        }
        if self.step_job.is_some() {
            return Some((STEP_MAKING_TEXT, String::new()));
        }
        let holder = self.ordered.waiting_for()?;
        Some((STEP_WAITING_TEXT, self.holder_name(holder)))
    }

    /// Builds the engine from a checkpoint's state, as the link does when the room's snapshot
    /// replaces the replica: nothing is replayed, and the applied-ops count is the log's length.
    /// For tests.
    ///
    /// # Errors
    /// The state did not decode, or did not build.
    #[doc(hidden)]
    pub fn apply_checkpoint(&mut self, session: &mut Session, state: &[u8]) -> Result<(), String> {
        let doc = GridDoc::from_state(state).map_err(|e| e.to_string())?;
        self.activate(session)?;
        let space = self.map.space;
        let mut app = GridApp { session, map: &mut self.map };
        LiveApp::reset(&mut app, space);
        LiveApp::resync(&mut app, &doc)
    }

    /// How many times an ordered change made the engine rebuild from the document instead of
    /// applying the ops (for tests: it should stay 0).
    #[doc(hidden)]
    #[must_use]
    pub fn ordered_rebuilds(&self) -> u32 {
        self.map.rebuilds
    }

    /// How many op-log entries the engine has applied (equal to the log's length when it is
    /// caught up, or was built from the state).
    #[must_use]
    pub fn applied_ops(&self) -> u32 {
        self.map.applied_ops
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        self.gather_notices();
        std::mem::take(&mut self.told)
    }

    /// Moves what this crate and the link have to say into `told`, and marks a waiting copy as a
    /// run taken back when a notice says one was.
    fn gather_notices(&mut self) {
        for n in std::mem::take(&mut self.map.notices) {
            self.core.push_notice(n);
        }
        let mut notices = self.core.take_notices();
        // An ordered run taken back: the link words it in terms of its scope (it names `SCOPE`);
        // this crate says it for a user, once, in `drive_ordered`. When nothing of ours explains
        // it (a lock lost while still waiting), say that edits were taken back.
        let before = notices.len();
        notices.retain(|n| !n.contains(SCOPE));
        if notices.len() < before && self.lost_pending.is_none() && !self.run_told {
            let told = notices.iter().any(|n| {
                [LOCK_LOST_TEXT, LOCK_LOST_LINK_TEXT, LOCK_LOST_BROKEN_TEXT, LOCK_LOST_UNRUN_TEXT, LOCK_LOST_UNRUN_LINK_TEXT, TAKEN_BACK_TEXT]
                    .contains(&n.as_str())
            });
            if !told {
                notices.push(TAKEN_BACK_TEXT.to_owned());
            }
        }
        if let Some(u) = self.map.unmerged.as_mut()
            && notices.iter().any(|n| crate::unmerged::TAKE_BACK_TEXTS.contains(&n.as_str()))
        {
            u.taken_back = true;
        }
        self.told.extend(notices);
    }

    /// Moves the reset count without the app's reset hook, as a rebuild the hook does not see
    /// would. For tests only.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn count_reset_without_hook(&mut self) {
        self.map.resets = self.map.resets.saturating_add(1);
    }

    /// Notes a line another peer deleted under this window's entry, as a remote delete does, for
    /// the next frame to tell. For tests only.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn note_removed(&mut self, by: &str, cell: &str, value: &str, row: bool) {
        self.map.removed.push((by.to_owned(), cell.to_owned(), value.to_owned(), if row { "row" } else { "column" }));
    }

    /// How many times the replica was replaced under this window (a refused run taken back, the
    /// room's checkpoint). The undo log must clear its steps when this changes: every local edit
    /// that was not ordered is out of the document.
    #[must_use]
    pub fn resets(&self) -> u32 {
        self.map.resets
    }

    /// Whether the host may take an edit now.
    #[must_use]
    pub fn editable(&self) -> bool {
        self.core.editable()
    }

    /// Tells the room where this window's selection is (held to five a second by the link).
    pub fn send_selection(&mut self, session: &Session) {
        let Some(d) = session.documents().iter().find(|d| d.uid == self.map.doc) else { return };
        let editing = self.map.editor.is_some();
        let sel = &d.selection;
        if let Some(p) = crate::presence::payload(&self.map.layout, d.wb.active_sheet(), sel.active, &sel.ranges, editing) {
            self.core.send_presence(p);
        }
    }

    /// Marks the cell the editor is open on (or none), by slot, so it stays on its content when
    /// rows or columns move.
    pub fn anchor_editor(&mut self, at: Option<(usize, CellRef)>) {
        self.map.editor = at.and_then(|(sheet, cell)| {
            let (r, c) = self.map.layout.slot_at(sheet, cell)?;
            Some((self.map.layout.sheets.get(sheet)?.id, r, c))
        });
    }

    /// Where the cell the editor is open on is now, or `None` when it is gone.
    #[must_use]
    pub fn editor_at(&self, _session: &Session) -> Option<(usize, CellRef)> {
        let (sheet, r, c) = self.map.editor?;
        let i = self.map.layout.sheet_index(sheet)?;
        Some((i, self.map.layout.cell_at(i, r, c)?))
    }

    /// The room this session joined.
    #[must_use]
    pub fn room(&self) -> &str {
        &self.room
    }

    /// The engine document (`DocState::uid`) this session edits.
    #[must_use]
    pub fn doc(&self) -> u64 {
        self.map.doc
    }

    pub fn set_clock(&mut self, clock: Box<dyn FnMut() -> f64 + Send>) {
        let shared = Arc::new(Mutex::new(clock));
        let link = shared.clone();
        self.core.set_clock(Box::new(move || link.lock().map_or(0.0, |mut f| f())));
        self.clock = Some(shared);
    }

    /// A renewed ticket from the host (the page's ticket refresh), for the hub.
    ///
    /// With a hub that switches links on a new ticket (`craft_collab::Handover`, as on the web)
    /// the switch is a rejoin, and the relay frees the structure lock with the old link. So
    /// while an ordered (row or column) edit is asked, waiting or running, the ticket is held and
    /// handed over on the first frame after that edit ended ([`TICKET_HOLD_MS`] at most), and a
    /// lock granted while the switch is pending is not used until the new link joined: the
    /// rejoin then asks again. A ticket for a link that is down goes over at once (it is the one
    /// the reconnect needs).
    pub fn renew_ticket(&mut self, ticket: String) {
        let now = self.now();
        // A ticket resent while one is held replaces it, but the hold still counts from the
        // first: resends must not push the hand-over towards the old ticket's expiry.
        let since = self.ticket_waiting.as_ref().map_or(now, |(_, since)| *since);
        self.ticket_waiting = Some((ticket, since));
        self.hand_ticket(now);
    }

    /// Hands a held ticket to the hub when nothing holds it back.
    fn hand_ticket(&mut self, now: f64) {
        let Some((_, since)) = &self.ticket_waiting else { return };
        let connected = self.core.hub().connected();
        if self.ordered_open && connected && now - since < TICKET_HOLD_MS {
            return;
        }
        if let Some((ticket, _)) = self.ticket_waiting.take() {
            self.core.hub_mut().set_token(ticket);
            if connected {
                self.switch_since = Some(now);
            }
        }
    }

    #[must_use]
    pub fn core(&self) -> &LiveEditing<Tracked<H>, Grid> {
        &self.core
    }

    pub fn core_mut(&mut self) -> &mut LiveEditing<Tracked<H>, Grid> {
        &mut self.core
    }

    /// The commands sent since the last call: each is one group (one logical step for undo) even
    /// when it went out as several updates.
    pub fn take_commands(&mut self) -> Vec<crate::app::SentCommand> {
        std::mem::take(&mut self.map.sent)
    }

    /// The replica, for tests and the worker.
    #[must_use]
    pub fn replica(&self) -> Option<&GridDoc> {
        self.core.live().doc()
    }

    /// Ends the session: queued edits are shared, every edit the room has not confirmed is kept,
    /// the window leaves the room by name (so the other editors stop drawing it at once), and the
    /// engine's observer, undo hook and random source come off, so the workbook is an ordinary
    /// one again. Returns the unmerged copies ([`GridLive::take_unmerged`]): the host saves them,
    /// as any other copy.
    #[must_use = "the unmerged copies hold edits the other editors never got"]
    pub fn stop(mut self, session: &mut Session) -> Vec<crate::UnmergedCopy> {
        // Queued edits go out first (a close runs through `run`, which flushes before it), then
        // what the room lacks is kept, and only then is the room left.
        if session.document_index(self.map.doc).is_some() {
            self.flush(session);
        }
        self.keep_unconfirmed();
        let _ = self.core.hub_mut().send(ClientMsg::Leave { doc: self.room.clone() });
        session.set_observer(None);
        if session.live_undo_doc() == Some(self.map.doc) {
            // `set_live_undo_hook_for` refuses a closed document; this clears the hook either way.
            session.set_live_undo_hook(None);
        }
        if session.document_index(self.map.doc).is_some() {
            // Clearing a source cannot fail for a document that is open.
            let _ = session.set_volatile_source(self.map.doc, None);
        }
        self.take_unmerged()
    }
}

/// The workbook the worker saves and the tests compare against: `base` with the replica state
/// applied, laid out and recalculated. `source` supplies the random numbers (see
/// [`volatile_for`]); `None` uses this process's own.
///
/// # Errors
/// [`LiveError`] when the state does not decode or does not apply.
pub fn workbook_from_state(base: &Workbook, state: &[u8], source: Option<Arc<dyn VolatileSource>>) -> Result<Workbook, LiveError> {
    let doc = GridDoc::from_state(state)?;
    build(base, &doc, source)
}

/// The shared random source for the room `state` holds, over `base`.
///
/// # Errors
/// [`LiveError`] when the state does not decode.
pub fn volatile_for(base: &Workbook, state: &[u8]) -> Result<Arc<dyn VolatileSource>, LiveError> {
    let doc = GridDoc::from_state(state)?;
    let base = crate::remote::effective(base, &doc.extras());
    let source: Arc<dyn VolatileSource> = LiveVolatile::new(&doc, &base);
    Ok(source)
}
