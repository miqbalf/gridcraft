//! GridCraft live co-editing (layer 6).
//!
//! One yrs document per room holds only the changes against the pinned base workbook. This
//! crate holds the yrs schema ([`GridDoc`]), the row and column layout ([`Axis`], [`Layout`]),
//! and the op log ([`Op`]); [`GridLive`] is the session wrapper on top of `craft-live`: it maps the
//! engine's edit reports onto free writes (cells, formats, sizes, hidden flags), applies the other
//! editors' changes in one batch per update, and gates the commands ([`gate`]). Ordered edits
//! (rows and columns) go through the structure lock; per-user undo and redo is [`undo`].
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![forbid(unsafe_code)]

mod app;
pub mod axis;
pub mod cells;
mod clash;
pub mod desktop;
pub mod doc;
pub mod extras;
pub mod gate;
pub mod ids;
pub mod kind;
pub mod layout;
mod local;
#[cfg(feature = "native-hub")]
pub mod native_link;
pub mod op;
mod ops;
pub mod ordered;
mod pin;
pub mod presence;
mod remote;
pub mod reprint;
pub mod schema;
mod seed;
pub mod session;
pub mod split;
mod step;
pub mod styles;
pub mod ticket;
pub(crate) mod undo;
pub mod unmerged;
pub mod volatile;
mod worker;

pub use app::SentCommand;
pub use axis::{Axis, AxisKind, Insertion};
#[cfg(feature = "test-util")]
pub use doc::damage_next_apply;
pub use doc::{CellContent, Entry, GridChange, GridDoc, GridSeed, GridTxn, Meta};
pub use gate::NOT_YET_TEXT;
pub use ids::{Id, cell_key, parse_cell_key};
pub use kind::{Grid, GridCaret, GridEdit, GridPos};
pub use layout::{Hosted, Layout, SheetLayout};
pub use local::{CELLS_MAX, TOO_MANY_CELLS_TEXT};
pub use op::Op;
pub use ops::{LINES_MAX, TOO_MANY_TEXT};
pub use ordered::Tracked;
pub use session::{
    BaseFile, CUT_CANCELLED_TEXT, GridLive, LIVE_REVISION, LiveFail, PAUSED_TEXT, Peer, Ran, STEP_MAKING_TEXT, STEP_NO_SAVER_TEXT, STEP_OFFLINE_TEXT,
    STEP_OLD_PEER_TEXT, STEP_RATE_TEXT, STEP_TARGET_GONE_TEXT, STEP_TOO_LARGE_TEXT, STEP_WAITING_TEXT, schema, volatile_for, workbook_from_state,
};
pub use step::{REDO_REFUSED_TEXT, STEP_FAILED_TEXT, UNDO_REFUSED_TEXT};
pub use unmerged::{RECOVERY_TEXT, TAKE_BACK_TEXTS, UNMERGED_TEXT, UnmergedCopy, unmerged_name};
pub use volatile::LiveVolatile;
pub use worker::{GridWorkerLive, SERVICE_RESYNC_TEXT};

/// The capabilities every GridCraft editor names when it joins a room (desktop and web): it takes
/// part in exclusive steps (`craft_collab::CAP_STEPS`). A join without them is an older editor,
/// and steps pause for the room while one is in it (steps design row 18).
pub const JOIN_CAPS: &[&str] = &[craft_collab::CAP_STEPS];

/// Rows, for callers that name an axis without importing the formula crate.
#[must_use]
pub fn axis_kind_rows() -> AxisKind {
    AxisKind::Rows
}
