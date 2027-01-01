//! The functional core of Atlas: `Runtime::step` is a pure state machine (no threads, OS handles or clock).
//! `executor.rs` feeds it `Input`s and carries out the `Effect`s it returns.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Serialize;
use serde_json::json;

use super::action::{
    receipt, Action, Delivery, Disposition, Hold, KeyCombo, MouseButton, Release, ResolvedAction,
};
use super::actuate::{
    anchor_matches, anchor_of, frame_center, in_row, is_caret_move, is_text_role, is_typed_value,
    tree_look, Actuation, Anchor, TreeLook,
};
use super::confirm::{ConfirmAnswer, ConfirmBook, ConfirmRequest};
use super::epoch::{Attribution, EpochCell, Freshness};
use super::memory::LineId;
pub use super::memory::{
    memory_line, SessionMemory, TaskOutcome, MEMORY_LINE_MAX, MEMORY_MAX, MEMORY_TTL_MS,
};
use super::model::{AppRef, DeskEvent, Epoch, Node, NodeId, Rect, Snapshot, SnapshotId};
use super::refs::identity_of;
use super::resolver::{
    action_for_pick, add_name, has_press_label, is_address_only, parse_choice, parse_follow_up,
    parse_utterance, resolve_utterance, strip_address, web_app_named, Control, FollowUp, Intent,
    Resolution, SEEN,
};
use super::safety::{
    classify, is_risky_label, is_risky_text, is_trash_label, AppPolicy, AppPolicyView, AppStatus,
    BlockReason, NodeFacts, Risk, RiskReason,
};
use super::speech::SpeechEvent;
use super::takeover::{Signal, TakeoverCell};
use super::target::names_app_or_short;

mod clauses;
mod describe;
mod early;
mod ending;
mod gate;
mod meanwhile;
mod notes;
mod phrases;
mod trigger;
mod ui_event;
mod vet;
mod voice;
use crate::atlas::trace::Trace;
use crate::atlas::trigger::{Seen, Trigger};
pub use clauses::ClauseProbe;
use clauses::{not_again, Clauses};
use describe::{clip, describe, describe_as_seen, name_or_role};
use early::{Early, OpenedEarly};
pub(crate) use ending::{is_dialog, MAX_MESSAGE_BOX_H, TERMINALS};
use ending::{End, Ending, REST_MS};
pub use gate::{AppLookup, FoundApp, SpokenYesProbe};
use gate::{Gate, YES_BY_HAND, YES_IN_THE_WINDOW, YES_TOO_EARLY};
pub use meanwhile::{is_aside, MEANWHILE_MARK};
use notes::{
    block_code, collapse, commands_of, delivery_reason, done_not_taken_note, first_unverified_code,
    history_line, log_resolved, look_again_note, only_unverified, other_app_note, plain_refusal,
    DEAD_PRESS, DONE_UNVERIFIED, MAX_HISTORY, SKIPPED, STANDS_STILL, UNDESCRIBED_COMMAND,
};
pub use phrases::{approval_verb_matches, is_addressed};
use phrases::{is_affirmation, norm_words};
pub use ui_event::{
    ConfirmOutcome, CursorPhase, Ink, InkAlign, InkColor, InkShape, InkValign, SayKind,
    TranscriptStage, UiDisposition, UiEvent, UiState, VoiceState,
};
use vet::selection_made_by;

/// Per turn, when the screen keeps changing under it.
const MAX_RETAKES: u8 = 2;
/// Characters quoted in a confirmation summary.
const SUMMARY_CLIP: usize = 60;

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Atlas' own pid: never driven.
    pub own_pid: i32,
    /// From `<app_data>/atlas-apps.json`.
    pub policy: AppPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlannerModel {
    Haiku,
    Sonnet,
}

/// Note prefix: "open X" and no app is called X.
pub const NO_SUCH_APP: &str = "no installed app is named";

/// Note prefix: the app was opened while the user was still speaking.
pub const OPENED_EARLY: &str = "already done while the user was still speaking:";

/// Like `SnapshotId(0)`, and the desk does not wait for the app to come to the front: the loop must keep listening.
pub const OPEN_EARLY: SnapshotId = SnapshotId(u32::MAX);

/// Turn 0 starts a task, later turns are replans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnInfo {
    pub index: u32,
    /// Receipts and refusals, oldest first.
    pub last_turn: Vec<String>,
    /// Always false today: a takeover cancels the planner's task.
    pub user_interacted: bool,
    /// One line per earlier task of this run, oldest first, on every turn.
    pub memory: Vec<String>,
    /// A first turn that carries on an earlier task: what it remembered still holds.
    pub continued: bool,
    /// A command was refused or not delivered, so later lines did not run.
    pub halted: bool,
    /// Not seen to work (`halted` included): a `done` written before that was known is not taken.
    pub unverified: bool,
    /// Heard with the microphone open: for Atlas or not (`Input::PlannerHeard`).
    pub meanwhile: Vec<String>,
    pub asked_if_done: bool,
    /// The planner looks before the small model's done counts. Not while the user is speaking.
    pub check_end: bool,
    /// With `halted`: per command sent, whether seen to work. `None`: part of the failed one may have gone out.
    pub sent: Option<Vec<bool>>,
}

/// Sent right before `PlannerDone`. Not for `done`: only the runtime knows whether it took it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannerEnd {
    /// `None`: only marks drawn.
    Answered(Option<String>),
    /// The sentence the user read.
    Failed(String),
    Asked(String),
    /// The words were for someone else.
    Ignored,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannerRequest {
    pub msg: String,
    pub model: PlannerModel,
    pub epoch: Epoch,
    pub snapshot: Snapshot,
    pub turn: TurnInfo,
}

pub trait PlannerPort: Send {
    fn start(&mut self, req: PlannerRequest);
    fn cancel(&mut self);
    /// A screen read of `app` is coming: start the screenshot off the caller's thread. Never blocks.
    fn prefetch(&mut self, _app: &AppRef) {}
    /// `Some`: wait for the screenshot. `true`: macOS is asking the person for permission, in front of the app;
    /// `false`: none has come back for long and the prompt may still appear.
    fn picture_waits(&self) -> Option<bool> {
        None
    }
    fn snapshot_took(&mut self, _ms: u64) {}
    /// A planner's `wait` counts from here.
    fn action_handled(&mut self) {}
    /// Told before `action_handled`.
    fn turn_halted(&mut self) {}
    /// Has a time limit.
    fn read_point(&mut self, _pid: i32, _x: f64, _y: f64, _name: &str) -> bool {
        false
    }
    fn done_taken(&mut self, _epoch: Epoch) {}
    /// May warm a process; must dispatch nothing and never block.
    fn speculate(&mut self, _req: PlannerRequest) {}
    fn speculates(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// Accessibility is not granted.
    NoPermission,
    /// Why: `Runtime::off_limits`.
    OffLimits(&'static str),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Voice(SpeechEvent),
    Text(String),
    /// `action.target` is a node of snapshot `snap`, re-located by `anchor` in the one acted on. A stale `epoch`
    /// is dropped; a current one is not a new turn (no bump, so the planner and a pending confirmation stay).
    Action {
        action: ResolvedAction,
        snap: SnapshotId,
        anchor: Option<Anchor>,
        epoch: Epoch,
    },
    Desk(DeskEvent),
    /// Raw user input never reaches the runtime.
    Takeover(Signal),
    /// Secure Event Input on/off: the tap cannot see the keyboard, so Esc-Esc cannot kill.
    KeyboardBlind(bool),
    /// A lock ends what Atlas does, like `Stop`; the user is told on unlock.
    Locked(bool),
    /// Atlas' own window included.
    Frontmost(AppRef),
    /// The last front app that is not Atlas: what a command is about while Atlas is in front.
    BehindOwn(AppRef),
    /// The app quit.
    BehindOwnGone {
        pid: i32,
    },
    VoiceStatus(VoiceState),
    /// `there` is false also when nothing may be read.
    PointRead {
        req: u64,
        there: bool,
    },
    /// Only the latest request counts, and only if no resume or perform happened since.
    Snapshot {
        req: u64,
        result: Result<Snapshot, SnapshotError>,
    },
    /// A `when` line of the planner (`runtime/trigger.rs`).
    Trigger {
        epoch: Epoch,
        trigger: Box<Trigger>,
    },
    /// In the order of `Runtime::looks`.
    Looked {
        controls: Vec<Option<Seen>>,
        tree: Option<Box<Snapshot>>,
    },
    /// Comes before its `Delivered`.
    FieldShows {
        action_id: u64,
        shows: String,
    },
    Delivered {
        action_id: u64,
        result: Actuation,
    },
    Confirm {
        req: String,
        answer: ConfirmAnswer,
    },
    /// Ignored from a planner the runtime no longer owns.
    PlannerDone {
        epoch: Epoch,
    },
    /// Sent right BEFORE `PlannerDone` for every end the planner made except `done`.
    PlannerEnded {
        epoch: Epoch,
        end: PlannerEnd,
    },
    /// The turn ended without `done`. Queued behind the planner's `Action`s, so every line has been handled.
    PlannerReplan {
        epoch: Epoch,
    },
    /// The turn sent no command. Not `waited`: its lines were refused or were no commands.
    PlannerIdle {
        epoch: Epoch,
        waited: bool,
    },
    /// About `TurnInfo::meanwhile`. Comes before the turn's commands.
    PlannerHeard {
        epoch: Epoch,
        for_atlas: bool,
    },
    /// For the task's history: a later process has not seen the menu. Screen text: never logged.
    PlannerMenu {
        epoch: Epoch,
        what: String,
        holds: String,
    },
    /// The planner checks the small model's done. Until then the task counts as done, whatever ends the look.
    PlannerChecks {
        epoch: Epoch,
    },
    /// The same, but after a newer screen, which one `PlannerReplan` brings.
    PlannerChecksNext {
        epoch: Epoch,
    },
    /// Sent instead of `PlannerReplan` when a `done` followed a rejected line. Twice in a row with equal `lines`
    /// ends the task.
    PlannerRefusedDone {
        epoch: Epoch,
        lines: Vec<String>,
    },
    /// Taken only when every command of the turn was delivered and verified (`resolve_done`); receipts may still
    /// be on their way. The runtime, not the port, announces it.
    PlannerSaidDone {
        epoch: Epoch,
        summary: Option<String>,
    },
    Settings {
        /// Voice commands must start with the spoken name.
        name_required: bool,
    },
    /// True until told otherwise.
    SpeculationAvailable(bool),
    Tick,
    Stop,
    /// Re-arm after a kill.
    Reset,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `req` is strictly increasing, never 0.
    TakeSnapshot {
        app: AppRef,
        req: u64,
    },
    /// For an approved click on a name no snapshot holds. Comes right before the `TakeSnapshot` with the same `req`.
    ReadPoint {
        pid: i32,
        x: f64,
        y: f64,
        name: String,
        req: u64,
    },
    /// The target node id belongs to snapshot `snap`.
    Perform {
        action_id: u64,
        action: ResolvedAction,
        anchor: Option<Anchor>,
        epoch: Epoch,
        snap: SnapshotId,
    },
    AskConfirm(ConfirmRequest),
    StartPlanner(PlannerRequest),
    /// Only a hint to warm a planner process.
    Speculate(PlannerRequest),
    CancelPlanner,
    /// The `done` really ended the task. No signal means an unknown outcome.
    PlannerDoneTaken {
        epoch: Epoch,
    },
    /// A menu left open would block everything that comes next. `node: None`: an entry of the menu bar.
    CloseMenu {
        snap: SnapshotId,
        node: Option<NodeId>,
        epoch: Epoch,
    },
    Ui(UiEvent),
}

pub const KEYBOARD_BLIND_REASON: &str = "kill switch unavailable: secure input active";

/// How a parked confirmation is re-resolved on a newer snapshot.
#[derive(Clone, Debug)]
enum Source {
    Say(String),
    Do(ResolvedAction),
}

#[derive(Clone, Debug)]
struct Pending {
    source: Source,
    action: ResolvedAction,
    /// The approval carries over only to the element that satisfies it.
    anchor: Option<Anchor>,
    at_points: Vec<Option<Anchor>>,
    snap_id: SnapshotId,
    snap_taken_ms: u64,
    /// Its name is what the HUD shows for the approved act.
    app: AppRef,
    summary: String,
    /// The matched risk word, for the spoken approval.
    detail: Option<String>,
    reason: &'static str,
    /// Speech already begun when it was asked is no answer to it.
    heard: Option<(u64, u64)>,
    /// The user's words; what happens later is remembered under them. `None` for a desk tool.
    user: Option<String>,
    /// Replaced by how the task ends.
    mem_slot: Option<LineId>,
    /// Goes on once the action was delivered, or could not be done (`another_way`).
    carry: Option<Box<Carry>>,
}

/// A planner task that stopped before it was finished.
#[derive(Clone, Debug)]
struct Carry {
    request: String,
    said: Vec<String>,
    history: Vec<String>,
    turns: u32,
    /// `another_way` was used once.
    approved_failed: bool,
}

#[derive(Clone, Debug)]
struct Resumed {
    task: Carry,
    /// Why it stopped.
    note: String,
}

/// The planner looks at the screen first: an app may answer a press that worked with an error. Only once, or
/// question, yes and failure could go on for ever.
fn another_way(mut task: Carry, what: &str, reason: &str) -> Option<Box<Resumed>> {
    let why = match reason {
        "not_performed_invalid_element" | "refused_stale_ref" | "stale_target" => "it is not there",
        "not_performed_illegal_argument" => "it is greyed out, or opens no menu",
        "not_performed_action_unsupported" => "it cannot be pressed",
        _ => return None,
    };
    if std::mem::replace(&mut task.approved_failed, true) {
        return None;
    }
    Some(Box::new(Resumed {
        task,
        note: format!(
            "the user approved this, but it was reported as not done: {what} -> not_delivered ({reason}): {why}. Look at the screen first whether it happened after all; only if it did not, find another way"
        ),
    }))
}

/// Kept until the user's next words.
#[derive(Clone, Debug)]
struct Asked {
    task: Carry,
    question: String,
    at_ms: u64,
}

#[derive(Clone, Debug)]
enum Work {
    Say(String),
    Do {
        action: ResolvedAction,
        anchor: Option<Box<Anchor>>,
    },
    Watch(Box<Trigger>),
    /// Not classified again; re-bound to a fresh snapshot first.
    Approved(Box<Pending>),
    Replan,
    /// The screen decides whether the planner's `done` is taken.
    EndCheck,
    /// Never the local grammar: the text names what already ran, and the grammar could act on that.
    Plan(String),
    /// The app was opened while the words were spoken.
    AfterOpen {
        text: String,
        opened: OpenedEarly,
    },
    /// For the planner only.
    Noted {
        text: String,
        note: String,
    },
    Resume(Box<Resumed>),
    /// A control on screen with that name is pressed first; only else do the follow-up rules apply.
    FollowUp(String),
}

/// Interrupted by a takeover after it had acted.
#[derive(Clone, Debug)]
struct Interrupted {
    task: Carry,
    at_ms: u64,
}

/// A local (grammar) action waiting for its receipt.
#[derive(Clone, Debug)]
struct LocalAct {
    id: u64,
    user: String,
    label: String,
    /// Replaced by the receipt.
    slot: Option<LineId>,
    carry: Option<Box<Carry>>,
}

/// Numbered badges on an ambiguous target.
#[derive(Clone, Debug)]
struct Choosing {
    /// Index k is badge k + 1; the anchor is found again at the pick.
    picks: Vec<(ResolvedAction, Anchor)>,
    until_ms: u64,
}

const CHOOSING_MS: u64 = 10_000;
/// More is too busy a screen to name by number.
const MAX_BADGES: usize = 9;
const WHICH_ONE: &str = "Which one? Say the number.";

/// For "continue".
const INTERRUPTED_TTL_MS: u64 = 10 * 60 * 1000;
/// For an answer to the planner's question.
const ASKED_TTL_MS: u64 = 2 * 60 * 1000;

const TOOK_OVER: &str = "I stopped because you took over. Say \"continue\" to carry on.";
/// Said once the screen is open again.
const LOCKED: &str = "I stopped what I was doing when the screen was locked.";
/// The keys and the epoch tell of a lock a moment before `Input::Locked` does.
const LOCK_TOLD_MS: u64 = 3_000;
const CONTINUE_NOTE: &str = "the user interrupted this task by using the Mac; look at the screen and continue from where it is";

/// State after a `done` that was not taken.
#[derive(Debug, Default)]
struct Unseen {
    screen: Option<Snapshot>,
    told: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Still {
    /// The planner has to hear that the screen stands still.
    Once,
    /// It has, and waited again.
    Again,
}

/// Not performed yet. `awaiting` is false while it is parked.
#[derive(Clone, Debug)]
struct Turn {
    work: Work,
    epoch: Epoch,
    awaiting: bool,
    retakes: u8,
}

#[derive(Clone, Copy, Debug)]
struct Inflight {
    id: u64,
    epoch: Epoch,
    at_ms: u64,
    /// `Runtime::front_changes` when it began.
    front_changes: u64,
    /// For the `[atlas-act]` log line.
    kind: &'static str,
}

/// Opened by Atlas, not in front yet.
struct Coming {
    id: u64,
    at_ms: u64,
    /// Empty for the app of a page.
    name: String,
}

pub struct Runtime {
    own_pid: i32,
    policy: AppPolicy,
    gate: Gate,
    epoch: Arc<EpochCell>,
    kill: Arc<AtomicBool>,
    cell: Arc<TakeoverCell>,
    /// Last set or accepted here; a different `epoch.current()` means somebody else bumped it.
    known_epoch: Epoch,
    killed: bool,
    user_paused: bool,
    blind: bool,
    ui_state: UiState,
    voice: VoiceState,
    /// The app commands aim at: `front_seen`, or `behind` while Atlas is in front.
    frontmost: Option<AppRef>,
    /// Atlas included.
    front_seen: Option<AppRef>,
    behind: Option<AppRef>,
    /// Asked on every way into a turn: the tracker only hears activations.
    probe: Option<FrontmostProbe>,
    trace: Trace,
    /// Unset: every spoken app name is tried.
    app_probe: Option<AppProbe>,
    /// Unset: no app is opened while the user speaks.
    early_probe: Option<EarlyAppProbe>,
    early: Early,
    /// Unset: no clauses run while the user speaks.
    clause_probe: Option<ClauseProbe>,
    clauses: Clauses,
    /// `None` since a clause was started.
    ended_as: Option<TaskOutcome>,
    /// Each snapshot informs one decision (`latest_used`): our action changes the screen.
    latest: Option<Snapshot>,
    latest_used: bool,
    freshness: Freshness,
    last_self_action_ms: Option<u64>,
    next_action_id: u64,
    book: ConfirmBook<Pending>,
    turn: Option<Turn>,
    inflight: Option<Inflight>,
    /// Voided while the executor still had them; a late `Delivered` is "interrupted". Bounded.
    voided: Vec<Inflight>,
    planner_active: bool,
    planner_epoch: Epoch,
    // The planner task in progress.
    planner_msg: String,
    planner_turn: u32,
    planner_notes: Vec<String>,
    /// Later lines of this epoch do not run (asked to confirm, or check dropped).
    asked_epoch: Option<Epoch>,
    planner_halted: bool,
    /// The field the previous command was to fill.
    planner_filling: Option<NodeId>,
    /// The small model ended the task; the planner only looks.
    checking: bool,
    /// One replan comes first.
    check_waits: bool,
    planner_sent: Option<Vec<bool>>,
    /// Said while the task runs.
    asides: Vec<meanwhile::Aside>,
    asides_shown: Vec<meanwhile::Aside>,
    /// What the next `type` replaces. Gone with the task, a pause and an undelivered key.
    planner_types_over: Option<TypesOver>,
    /// Kept until it does something other than type or press a key.
    planner_clicked: Option<(f64, f64)>,
    /// For the note when its `type` is refused.
    planner_text_boxes: Vec<String>,
    /// (kind, reason, same in a row) of the newest refusal.
    planner_fails: Option<(&'static str, String, u32)>,
    /// `performed` when the task began.
    planner_performed_at: u64,
    /// Bit per turn with a delivered action (bit 0: current). `performed` also counts undelivered ones.
    planner_delivered: u32,
    /// Every command of this turn delivered and verified so far.
    planner_clean: bool,
    /// Every command of this turn proves what it did (`vet::proves_itself`).
    planner_proven: bool,
    ending: Ending,
    brought: Option<Box<Anchor>>,
    planner_asked: bool,
    /// A press of this turn changed nothing.
    planner_dead_press: bool,
    /// Control whose menu the last command opens.
    menu_opening: Option<(SnapshotId, Option<NodeId>)>,
    planner_menu: Option<(SnapshotId, Option<NodeId>)>,
    /// A menu was a means of this task, not its result.
    planner_menu_used: bool,
    /// Commands of turns whose `done` got another look.
    planner_looked: Vec<Vec<String>>,
    /// `done` while commands are not all settled.
    planner_done_pending: bool,
    planner_done_summary: Option<String>,
    /// Loop guard: two untaken `done` turns in a row with the same commands end the task.
    planner_refused_done: Option<Vec<String>>,
    planner_app: Option<AppRef>,
    /// (count, time of last change) of `frontmost`.
    front_changes: u64,
    front_since: u64,
    /// (changes, until ms): apps that come to front then were brought by Atlas.
    brings: (u64, u64),
    coming: Vec<Coming>,
    /// The front app came while an opened one was awaited.
    front_awaited: bool,
    /// A `done` untaken only as unverified, and nothing tried since.
    planner_unseen: Option<Unseen>,
    planner_waited: bool,
    /// The same guard for a `done` the port refused (the rejected lines).
    planner_port_refused: Option<Vec<String>>,
    /// `turn k: ...`, the newest `MAX_HISTORY`.
    planner_history: Vec<String>,
    /// Turns a continued task had before it stopped.
    planner_earlier: u32,
    planner_approved_failed: bool,
    /// Opened by the task's words before it began.
    planner_opened: Option<OpenedEarly>,
    planner_noted: Option<String>,
    /// What the line being vetted does, for its receipt note.
    what: Option<String>,
    /// Planner lines in flight: (action id, note text, uncertain delivery halts the turn).
    performing: Vec<(u64, String, bool)>,
    /// When something being done was last ended from outside.
    cut_off_ms: Option<u64>,
    /// A lock did that, and nobody has been told.
    locked_off: bool,
    watch: Option<trigger::Watch>,
    at_once: bool,
    /// The act that is a trigger's first step.
    hurries: Option<u64>,
    /// (action id, what its field showed after it).
    field_shows: Option<(u64, String)>,
    /// (session, now) of the latest `SpeechStart`.
    speech_started: Option<(u64, u64)>,
    /// Per utterance.
    speech_refreshes: u8,
    /// To join the rest of a sentence to it.
    last_spoken: Option<Spoken>,
    /// Counts what ends a command. Not the epoch: the voice thread bumps that on the very final that may join.
    commands: u64,
    /// A joined utterance must not repeat what the first half did.
    performed: u64,
    /// For the `final→planner` log line.
    final_at_ms: Option<u64>,
    point_read: bool,
    next_req: u64,
    /// Cleared by a perform, a pause and a resume.
    want_req: Option<u64>,
    /// Asked of an off-limits app; answered at the end of the step.
    unread: Option<(u64, &'static str)>,
    /// For the pause and kill handlers.
    now_ms: u64,
    /// Holds the user's words: never logged.
    memory: SessionMemory,
    task_user: Option<String>,
    /// Delivered so far by the planner task.
    planner_did: Vec<String>,
    interrupted: Option<Interrupted>,
    asked: Option<Asked>,
    /// Words of the local turn; its memory line starts with them.
    local_user: Option<String>,
    // With `local_user`, from an approved confirmation.
    local_slot: Option<LineId>,
    local_carry: Option<Box<Carry>>,
    /// The newest `MAX_VOIDED`.
    local_acts: Vec<LocalAct>,
    // The tap is told a generation that changes with the first live confirmation.
    confirm_counter: u64,
    confirm_gen: Option<(String, u64)>,
    choosing: Option<Choosing>,
    name_required: bool,
    /// Per utterance.
    speculated: u8,
    speculation_available: bool,
    /// While it stands its snapshot must not change, so partial refreshes wait.
    speculated_text: Option<Vec<String>>,
}

enum FollowUpWork {
    /// Also "undo" with nothing to undo.
    Not,
    Work(Work),
    Answered,
}

pub type FrontmostProbe = Box<dyn FnMut() -> Option<AppRef> + Send>;

pub type AppProbe = Box<dyn Fn(&str) -> bool + Send>;

/// (spoken name, whether "the" stood before it) to the installed app.
pub type EarlyAppProbe = Box<dyn Fn(&str, bool) -> Option<String> + Send>;

/// Joins a sentence cut by a thinking pause. The final comes ~1 s after speech ends, so this covers pauses up to
/// ~2 s: on real speech, nearly all pauses inside a sentence.
pub const CONTINUE_MS: u64 = 1_000;

/// A partial re-reads the screen past this age, so the final ~1 s later finds one under the actable 2000 ms.
const REFRESH_SNAPSHOT_MS: u64 = 1_200;
/// Per utterance.
const MAX_SPECULATIONS: u8 = 2;
/// Per utterance.
const MAX_SPEECH_REFRESHES: u8 = 3;

#[derive(Clone, Debug)]
struct Spoken {
    /// Without the parts of the sentence in `done`.
    text: String,
    /// Said earlier in the same sentence and done.
    done: Vec<String>,
    final_at: u64,
    // `Runtime::commands` and `performed` when it began.
    command: u64,
    performed: u64,
    opened: Option<OpenedEarly>,
}

pub const NOT_FOR_ME: &str = "Atlas: (not for me)";

/// The voice thread bumps the epoch on such a final before forwarding it, so a long perform stops at once.
/// Yes/no are handled without a new epoch.
pub fn final_is_a_command(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !is_filler(text)
        && !is_address_only(text)
        && !matches!(parse_utterance(text), Some(Intent::Control(_)))
        && !is_affirmation(strip_address(text))
}

pub fn is_stop(input: &Input) -> bool {
    let text = match input {
        Input::Stop | Input::Locked(true) => return true,
        Input::Text(t) => t,
        Input::Voice(SpeechEvent::Final { text, .. }) => text,
        _ => return false,
    };
    says_stop(text)
}

pub fn says_stop(text: &str) -> bool {
    matches!(
        parse_utterance(text.trim()),
        Some(Intent::Control(Control::Stop | Control::Wait))
    )
}

/// What a cough, a breath or an "uhm" transcribes to.
fn is_filler(text: &str) -> bool {
    const FILLERS: [&str; 14] = [
        "uh", "um", "uhm", "umm", "hmm", "hm", "mm", "mhm", "ah", "eh", "er", "erm", "oh", "huh",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .all(|w| FILLERS.contains(&w.to_lowercase().as_str()))
}

/// Logs only why and the word count, never the words.
fn log_dropped(session: Option<u64>, why: &str, text: &str) {
    if session.is_some() {
        crate::voice::log_dropped(why, Some(text.split_whitespace().count()));
    }
}

const MAX_VOIDED: usize = 16;
/// The newest.
const MAX_NOTES: usize = 16;
/// What the planner's next typed text replaces.
#[derive(Clone, Debug)]
enum TypesOver {
    /// cmd+a in this element.
    All(Anchor),
    /// Part of the text is selected.
    Part(Spot),
    /// A one-line field selects its text on entry (address bar, tab in a form); the actuator checks.
    /// `None`: whichever has the focus.
    Entered(Option<Spot>),
    /// Return or a new folder in Finder opens the name for editing.
    RenameBox,
}

#[derive(Clone, Debug)]
enum Spot {
    In(Anchor),
    At(f64, f64),
}

pub const ANSWER_MARK: &str = "\n(answer to your question) ";
/// Turn cap of a task that is not progressing.
pub(crate) const MAX_PLANNER_TURNS: u32 = 25;
/// Cap while progressing: a game is played one turn at a time.
const MAX_PLANNER_TURNS_PROGRESS: u32 = 80;
/// Times per task an unseen `done` is questioned.
const MAX_DONE_LOOKS: usize = 2;
/// ms between equal screens, with only waiting in between, to count as standing still.
const STILL_MS: u64 = 1_500;
/// ms after an action of Atlas within which a front app counts as brought by it.
const BRINGS_MS: u64 = 10_000;
const OPENS_MS: u64 = 60_000;
/// Same command refused for the same reason in a row.
const MAX_SAME_FAILURES: u32 = 4;
/// Progressing: one of this many latest turns had a delivered action.
const PROGRESS_TURNS: u32 = 3;

impl Runtime {
    pub fn new(
        cfg: RuntimeConfig,
        epoch: Arc<EpochCell>,
        kill: Arc<AtomicBool>,
        takeover: Arc<TakeoverCell>,
    ) -> Runtime {
        let known_epoch = epoch.current();
        takeover.set_idle(true);
        Runtime {
            own_pid: cfg.own_pid,
            policy: cfg.policy,
            gate: Gate::default(),
            epoch,
            kill,
            cell: takeover,
            known_epoch,
            killed: false,
            user_paused: false,
            blind: false,
            ui_state: UiState::Idle,
            voice: VoiceState::Absent,
            frontmost: None,
            front_seen: None,
            behind: None,
            probe: None,
            trace: Trace::default(),
            app_probe: None,
            early_probe: None,
            early: Early::default(),
            clause_probe: None,
            clauses: Clauses::default(),
            ended_as: None,
            latest: None,
            latest_used: false,
            freshness: Freshness::default(),
            last_self_action_ms: None,
            next_action_id: 1,
            book: ConfirmBook::new(),
            turn: None,
            inflight: None,
            voided: Vec::new(),
            planner_active: false,
            planner_epoch: Epoch(0),
            planner_msg: String::new(),
            planner_turn: 0,
            planner_notes: Vec::new(),
            asked_epoch: None,
            planner_halted: false,
            planner_filling: None,
            checking: false,
            check_waits: false,
            planner_sent: Some(Vec::new()),
            asides: Vec::new(),
            asides_shown: Vec::new(),
            planner_types_over: None,
            planner_clicked: None,
            planner_text_boxes: Vec::new(),
            planner_fails: None,
            planner_performed_at: 0,
            planner_delivered: 0,
            planner_clean: true,
            planner_proven: true,
            ending: Ending::default(),
            brought: None,
            planner_asked: false,
            planner_dead_press: false,
            menu_opening: None,
            planner_menu: None,
            planner_menu_used: false,
            planner_looked: Vec::new(),
            planner_done_pending: false,
            planner_done_summary: None,
            planner_refused_done: None,
            planner_app: None,
            front_changes: 0,
            front_since: 0,
            brings: (0, 0),
            coming: Vec::new(),
            front_awaited: false,
            planner_unseen: None,
            planner_waited: false,
            planner_port_refused: None,
            planner_history: Vec::new(),
            planner_earlier: 0,
            planner_approved_failed: false,
            planner_opened: None,
            planner_noted: None,
            what: None,
            performing: Vec::new(),
            cut_off_ms: None,
            locked_off: false,
            watch: None,
            at_once: false,
            hurries: None,
            field_shows: None,
            speech_started: None,
            speech_refreshes: 0,
            last_spoken: None,
            commands: 0,
            performed: 0,
            final_at_ms: None,
            next_req: 1,
            point_read: false,
            want_req: None,
            unread: None,
            now_ms: 0,
            memory: SessionMemory::new(),
            task_user: None,
            planner_did: Vec::new(),
            interrupted: None,
            asked: None,
            local_user: None,
            local_slot: None,
            local_carry: None,
            local_acts: Vec::new(),
            confirm_counter: 0,
            confirm_gen: None,
            choosing: None,
            name_required: false,
            speculated: 0,
            speculation_available: true,
            speculated_text: None,
        }
    }

    pub fn step(&mut self, input: Input, now_ms: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.now_ms = now_ms;
        self.sync_shared(&mut fx);
        let waits = matches!(input, Input::PlannerChecksNext { .. });
        match input {
            Input::Voice(ev) => self.on_voice(ev, now_ms, &mut fx),
            Input::Text(t) => {
                self.utterance(&t, None, now_ms, &mut fx);
            }
            Input::Action {
                action,
                anchor,
                epoch,
                ..
            } => {
                // A line of a stale epoch is gone without a trace.
                if epoch == self.epoch.current() {
                    let fills = vet::fills(&action);
                    let apart = fills.is_some()
                        && self.planner_filling.is_some()
                        && fills != self.planner_filling;
                    self.checking = false;
                    if self.asked_epoch == Some(epoch) {
                        // The plan ended at the line that asked the user.
                    } else if self.planner_active
                        && epoch == self.planner_epoch
                        && self.planner_halted
                        && !apart
                    {
                        // After a failed line the plan no longer fits; only form fields go on.
                        self.planner_filling = None;
                        self.planner_clean = false;
                        self.note(SKIPPED.to_string());
                    } else {
                        self.what = None;
                        self.planner_filling = fills;
                        self.begin(
                            Work::Do {
                                action,
                                anchor: anchor.map(Box::new),
                            },
                            now_ms,
                            &mut fx,
                        );
                    }
                }
            }
            Input::Trigger { epoch, trigger } => {
                let heard = epoch == self.epoch.current()
                    && self.asked_epoch != Some(epoch)
                    && self.planner_active
                    && epoch == self.planner_epoch;
                if heard {
                    self.checking = false;
                    if self.planner_halted {
                        self.planner_clean = false;
                        self.note(SKIPPED.to_string());
                    } else {
                        self.what = None;
                        self.begin(Work::Watch(trigger), now_ms, &mut fx);
                    }
                }
            }
            Input::Looked { controls, tree } => {
                self.on_looked(controls, tree.map(|t| *t), now_ms, &mut fx)
            }
            Input::PlannerIdle { epoch, waited } => {
                if self.planner_active && epoch == self.planner_epoch {
                    self.planner_waited = waited;
                    self.planner_unseen.take_if(|_| !waited);
                }
            }
            Input::PlannerChecks { epoch } | Input::PlannerChecksNext { epoch } => {
                if self.planner_active && epoch == self.planner_epoch {
                    self.checking = true;
                    self.check_waits = waits;
                    if self.early.hears() {
                        self.drop_check(&mut fx);
                    }
                }
            }
            Input::PlannerHeard { epoch, for_atlas } => {
                if self.planner_active && epoch == self.planner_epoch {
                    self.on_planner_heard(for_atlas, &mut fx);
                }
            }
            Input::PlannerMenu { epoch, what, holds } => {
                if self.planner_active && epoch == self.planner_epoch {
                    // One line per menu: keep the newest.
                    let holds = format!(" did not run: the menu that opened holds {holds}");
                    self.planner_history.retain(|l| !l.ends_with(&holds));
                    let turn = self.planner_earlier + self.planner_turn;
                    self.add_history(format!("turn {turn}: then click {what}{holds}"));
                }
            }
            Input::PlannerReplan { epoch } => {
                if self.planner_active
                    && epoch == self.planner_epoch
                    && epoch == self.epoch.current()
                {
                    self.checking &= std::mem::take(&mut self.check_waits);
                    // Refused dones are no longer consecutive.
                    self.planner_refused_done = None;
                    self.planner_port_refused = None;
                    if !self.replan_waits() {
                        self.replan(now_ms, &mut fx);
                    }
                }
            }
            Input::PlannerRefusedDone { epoch, lines } => {
                if self.planner_active
                    && epoch == self.planner_epoch
                    && epoch == self.epoch.current()
                {
                    self.checking = false;
                    // No done reached the runtime this turn.
                    self.planner_refused_done = None;
                    self.planner_unseen = None;
                    if self.replan_waits() {
                        self.planner_port_refused = None;
                    } else if self.planner_port_refused.as_ref() == Some(&lines) {
                        self.planner_port_refused = None;
                        self.log_done_refused_twice();
                        self.end_task_failed("I couldn't do that.", &mut fx);
                    } else {
                        self.planner_port_refused = Some(lines);
                        self.replan(now_ms, &mut fx);
                    }
                }
            }
            Input::PlannerSaidDone { epoch, summary } => {
                if self.planner_active
                    && epoch == self.planner_epoch
                    && epoch == self.epoch.current()
                {
                    self.checking = false;
                    // Resolved below, once nothing of this turn is in flight.
                    self.planner_port_refused = None;
                    self.planner_done_pending = true;
                    self.planner_done_summary = summary;
                }
            }
            Input::Desk(ev) => self.on_desk(&ev),
            // Only a wake-up: `sync_shared` already folded in the cell, which is authoritative.
            Input::Takeover(_) => {}
            Input::KeyboardBlind(on) => {
                // Only the safe direction is taken from the message.
                if on {
                    self.set_pause_flags(self.user_paused, true, &mut fx);
                }
            }
            Input::Frontmost(app) => {
                let before = self.target_app();
                self.front_seen = Some(app);
                self.retarget();
                if self.target_app() != before {
                    self.emit_state(&mut fx, self.ui_state);
                }
            }
            Input::BehindOwn(app) => {
                if app.pid != self.own_pid {
                    self.behind = Some(app);
                }
            }
            Input::BehindOwnGone { pid } => {
                if self.behind.as_ref().is_some_and(|b| b.pid == pid) {
                    self.behind = None;
                }
            }
            Input::VoiceStatus(s) => self.on_voice_status(s, &mut fx),
            Input::PointRead { req, there } => {
                if self.want_req == Some(req) {
                    self.point_read = there;
                }
            }
            Input::Snapshot { req, result } => self.on_snapshot(req, result, now_ms, &mut fx),
            Input::FieldShows { action_id, shows } => self.field_shows = Some((action_id, shows)),
            Input::Delivered { action_id, result } => {
                self.on_delivered(action_id, result, now_ms, &mut fx)
            }
            Input::Confirm { req, answer } => self.on_confirm(&req, answer, now_ms, &mut fx),
            Input::PlannerDone { epoch } => {
                if self.planner_active && epoch == self.planner_epoch {
                    self.planner_active = false;
                    // No `PlannerEnded`: nothing to remember.
                    self.task_user = None;
                    self.planner_did.clear();
                    self.settle_after_planner(&mut fx);
                }
            }
            Input::PlannerEnded { epoch, end } => {
                if self.planner_active && epoch == self.planner_epoch {
                    self.on_planner_ended(end);
                }
            }
            Input::Settings { name_required } => self.name_required = name_required,
            Input::SpeculationAvailable(on) => {
                self.speculation_available = on;
                if !on {
                    self.speculated_text = None;
                }
            }
            Input::Tick => {
                self.on_tick(now_ms, &mut fx);
                self.open_early(now_ms, &mut fx);
                self.act_on_clauses(now_ms, &mut fx);
            }
            Input::Stop => self.stop(&mut fx),
            Input::Locked(on) => self.on_lock(on, now_ms, &mut fx),
            Input::Reset => self.on_reset(&mut fx),
        }
        self.go_on_watching(now_ms, &mut fx);
        self.resolve_done(now_ms, &mut fx);
        if let Some((req, why)) = self.unread.take() {
            self.on_snapshot(req, Err(SnapshotError::OffLimits(why)), now_ms, &mut fx);
        }
        self.run_asides(now_ms, &mut fx);
        self.epoch.set_goes_on(self.task_goes_on());
        // So the input tap can tell a takeover from the user just being there.
        self.cell.set_idle(!self.is_busy());
        // Which confirmation Return / Esc would answer.
        let generation = self.current_confirm_gen(now_ms);
        self.cell.set_confirm_generation(generation);
        fx
    }

    /// Worked out fresh from the book each time, so a key for a confirmation that just ran out is told apart
    /// from one for the next, even before the expiry is collected.
    fn current_confirm_gen(&mut self, now: u64) -> Option<u64> {
        let first = if self.killed {
            None
        } else {
            self.book.live_ids(now).into_iter().next()
        };
        let Some(id) = first else {
            self.confirm_gen = None;
            return None;
        };
        match &self.confirm_gen {
            Some((current, g)) if *current == id => Some(*g),
            _ => {
                self.confirm_counter += 1;
                self.confirm_gen = Some((id, self.confirm_counter));
                Some(self.confirm_counter)
            }
        }
    }

    /// Remembered once. Returns the line's id, for a task that may be told again.
    fn remember_planner_task(
        &mut self,
        outcome: TaskOutcome,
        last: Option<String>,
    ) -> Option<LineId> {
        let did = std::mem::take(&mut self.planner_did);
        let user = self.task_user.take()?;
        self.ended_as = Some(outcome);
        if self.trace.on() {
            let cut_short = outcome == TaskOutcome::Interrupted;
            self.trace
                .end(self.planner_epoch.0, &format!("{outcome:?}"), cut_short);
        }
        let mut did = did;
        did.extend(last);
        self.memory.record(self.now_ms, &user, &did, outcome)
    }

    /// A task that ended with nothing performed.
    fn remember_task(
        &mut self,
        user: &str,
        did: Vec<String>,
        outcome: TaskOutcome,
        slot: Option<LineId>,
    ) {
        let now = self.now_ms;
        self.ended_as = Some(outcome);
        match slot {
            Some(id) => {
                self.memory.replace(id, now, user, &did, outcome);
            }
            None => {
                self.memory.record(now, user, &did, outcome);
            }
        }
    }

    fn remember_unconfirmed(&mut self, p: &Pending) {
        if let Some(user) = &p.user {
            let did = vec![format!("not confirmed: {}", p.summary)];
            self.remember_task(user, did, TaskOutcome::Failed, p.mem_slot);
        }
    }

    fn on_planner_ended(&mut self, end: PlannerEnd) {
        match end {
            PlannerEnd::Answered(Some(t)) => {
                self.remember_planner_task(TaskOutcome::Done, Some(format!("answered {t:?}")));
            }
            PlannerEnd::Answered(None) => {
                self.remember_planner_task(TaskOutcome::Done, Some("marked the screen".into()));
            }
            PlannerEnd::Failed(r) => {
                self.remember_planner_task(TaskOutcome::Failed, Some(format!("reason {r:?}")));
            }
            PlannerEnd::Asked(q) => {
                self.asked = Some(Asked {
                    task: self.carry(),
                    question: q.clone(),
                    at_ms: self.now_ms,
                });
                self.remember_planner_task(TaskOutcome::Asked, Some(format!("asked {q:?}")));
            }
            PlannerEnd::Ignored => {
                log_dropped(Some(0), "the planner took it for talk", &self.planner_msg);
                self.task_user = None;
                self.planner_did.clear();
            }
        }
    }

    fn carry(&self) -> Carry {
        let mut history = self.planner_history.clone();
        let turn = self.planner_earlier + self.planner_turn;
        history.push(history_line(turn, &self.planner_notes));
        history.drain(..history.len().saturating_sub(MAX_HISTORY));
        Carry {
            request: self.planner_msg.clone(),
            said: self.gate.said.clone(),
            history,
            turns: turn + 1,
            approved_failed: self.planner_approved_failed,
        }
    }

    /// Words that are a command of their own are no answer.
    fn answered(&mut self, text: &str, parsed: Option<&Intent>, now: u64) -> Option<Resumed> {
        let asked = self.asked.take()?;
        let answers = match parsed {
            Some(Intent::Control(Control::Yes | Control::No)) => true,
            Some(_) => false,
            None => parse_follow_up(text).is_none(),
        };
        if !answers
            || !self.book.is_empty()
            || self.choosing.is_some()
            || now.saturating_sub(asked.at_ms) > ASKED_TTL_MS
        {
            return None;
        }
        let mut task = asked.task;
        task.request = format!(
            "{}{ANSWER_MARK}{}",
            task.request,
            strip_address(text).trim()
        );
        task.said.push(text.to_string());
        Some(Resumed {
            task,
            note: format!(
                "you asked {:?} and the user answered; go on with the request. If the answer is a new request instead, do only that",
                clip(&asked.question)
            ),
        })
    }

    /// Closes a menu the task opened, unless it was what the user asked for.
    fn settle_after_planner(&mut self, fx: &mut Vec<Effect>) {
        let idle_acting = self.ui_state == UiState::Acting && self.inflight.is_none();
        let shows_work =
            idle_acting || matches!(self.ui_state, UiState::Thinking | UiState::Waiting);
        if shows_work && self.turn.is_none() {
            self.settle(fx);
        }
        if let Some((snap, node)) = self.planner_menu.take() {
            fx.push(Effect::CloseMenu {
                snap,
                node,
                epoch: self.planner_epoch,
            });
        }
    }

    /// Loop guard: a second untaken `done` in a row with the same commands ends the task as a failure.
    fn resolve_done(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if !self.planner_done_pending {
            return;
        }
        if !self.planner_active {
            self.planner_done_pending = false;
            return;
        }
        if self.turn.is_some() || self.inflight.is_some() || self.watches() {
            return;
        }
        self.planner_done_pending = false;
        if self.planner_clean {
            if commands_of(&self.planner_notes).is_empty() {
                crate::atlas::logfile::line(&format!(
                    "[atlas] task {} turn {} done taken unseen (no commands)",
                    self.planner_epoch.0, self.planner_turn
                ));
                return self.take_done(fx);
            }
            if self.menu_opening.is_some() {
                return self.ask_if_done("menu", now, fx);
            }
            self.refresh_frontmost();
            let Some(app) = self.frontmost.clone() else {
                return self.ask_if_done("no_app", now, fx);
            };
            self.turn = Some(self.end_check());
            return self.request_snapshot(app, fx);
        }
        self.planner_done_summary = None;
        let commands = commands_of(&self.planner_notes);
        if !commands.is_empty() && self.planner_refused_done.as_ref() == Some(&commands) {
            self.planner_refused_done = None;
            if only_unverified(&self.planner_notes) {
                // All went out, nothing observed: accept, admitting it. No `PlannerDoneTaken`, as the work is unverified.
                self.accept_unverified_done(fx);
            } else {
                self.log_done_refused_twice();
                self.end_task_failed("I couldn't do that.", fx);
            }
            return;
        }
        // Codes only: no labels or screen text in the log.
        crate::atlas::logfile::line(&format!(
            "[atlas] task {} turn {} done not taken ({})",
            self.planner_epoch.0,
            self.planner_turn,
            first_unverified_code(&self.planner_notes)
        ));
        self.planner_refused_done = Some(commands);
        self.planner_unseen = only_unverified(&self.planner_notes).then(Unseen::default);
        let note = done_not_taken_note(&self.planner_notes);
        self.note(note);
        self.replan(now, fx);
    }

    fn take_done(&mut self, fx: &mut Vec<Effect>) {
        let summary = self.planner_done_summary.take();
        self.keep_the_menu_asked_for();
        self.planner_active = false;
        self.remember_planner_task(TaskOutcome::Done, None);
        fx.push(Effect::PlannerDoneTaken {
            epoch: self.planner_epoch,
        });
        fx.push(Effect::Ui(UiEvent::Transcript {
            session: None,
            text: format!("Atlas: {}", summary.as_deref().unwrap_or("done")),
            stage: TranscriptStage::Final,
        }));
        fx.push(Effect::Ui(UiEvent::Say {
            text: summary.unwrap_or_else(|| "Done".to_string()),
            kind: SayKind::Say,
        }));
        self.settle_after_planner(fx);
    }

    fn is_checking(&self) -> bool {
        self.checking && self.planner_active
    }

    /// Do not wait for the planner's look: the task ends as the small model said.
    fn drop_check(&mut self, fx: &mut Vec<Effect>) {
        let checking = self.is_checking();
        self.checking = false;
        if !checking {
            return;
        }
        fx.push(Effect::CancelPlanner);
        self.turn.take_if(|t| matches!(t.work, Work::Replan));
        // Its lines still on the way do not run.
        self.asked_epoch = Some(self.planner_epoch);
        self.take_done(fx);
    }

    /// Not twice for the same commands, not for ever, never past the turn cap: then the task ends, saying it is not
    /// sure.
    fn ask_if_done(&mut self, why: &str, now: u64, fx: &mut Vec<Effect>) {
        self.planner_done_summary = None;
        let did = commands_of(&self.planner_notes);
        if self.planner_looked.len() >= MAX_DONE_LOOKS
            || self.planner_looked.contains(&did)
            || self.planner_turn + 1 >= MAX_PLANNER_TURNS_PROGRESS
        {
            crate::atlas::logfile::line(&format!(
                "[atlas] task {} turn {} done not asked about again ({why})",
                self.planner_epoch.0, self.planner_turn
            ));
            return self.accept_unverified_done(fx);
        }
        crate::atlas::logfile::line(&format!(
            "[atlas] task {} turn {} done looked at first ({why})",
            self.planner_epoch.0, self.planner_turn
        ));
        self.planner_looked.push(did);
        self.note(look_again_note(&self.planner_notes));
        self.planner_asked = true;
        self.replan(now, fx);
    }

    fn end_check(&self) -> Turn {
        Turn {
            work: Work::EndCheck,
            epoch: self.planner_epoch,
            awaiting: true,
            retakes: 0,
        }
    }

    /// A done whose last effect is an open menu: the user asked for that menu.
    fn keep_the_menu_asked_for(&mut self) {
        if !self.planner_menu_used {
            self.planner_menu = None;
        }
    }

    /// The loop guard's softer end.
    fn accept_unverified_done(&mut self, fx: &mut Vec<Effect>) {
        crate::atlas::logfile::line(&format!(
            "[atlas] task {} turn {} done accepted unverified",
            self.planner_epoch.0, self.planner_turn
        ));
        self.keep_the_menu_asked_for();
        self.planner_active = false;
        self.remember_planner_task(TaskOutcome::DoneUnverified, None);
        fx.push(Effect::Ui(UiEvent::Transcript {
            session: None,
            text: format!("Atlas: {DONE_UNVERIFIED}"),
            stage: TranscriptStage::Final,
        }));
        fx.push(Effect::Ui(UiEvent::Say {
            text: DONE_UNVERIFIED.to_string(),
            kind: SayKind::Say,
        }));
        self.settle_after_planner(fx);
    }

    fn log_done_refused_twice(&self) {
        crate::atlas::logfile::line(&format!(
            "[atlas] task {} turn {} done refused twice, task ended",
            self.planner_epoch.0, self.planner_turn
        ));
    }

    /// A failure the runtime itself decided on.
    fn end_task_failed(&mut self, text: &str, fx: &mut Vec<Effect>) {
        if self.is_checking() {
            return self.drop_check(fx);
        }
        self.planner_active = false;
        self.remember_planner_task(TaskOutcome::Failed, None);
        fx.push(Effect::Ui(UiEvent::Transcript {
            session: None,
            text: format!("Atlas: {text}"),
            stage: TranscriptStage::Final,
        }));
        fx.push(Effect::Ui(UiEvent::Say {
            text: text.to_string(),
            kind: SayKind::Error,
        }));
        self.settle_after_planner(fx);
    }

    /// While the person answers a macOS prompt a task waits for, their input is no takeover.
    pub fn hands_are_expected(&self, yes: bool) {
        self.cell.set_idle(yes || !self.is_busy());
    }

    fn is_busy(&self) -> bool {
        self.turn.is_some() || self.inflight.is_some() || self.planner_active
    }

    pub fn planner_halted(&self) -> bool {
        self.planner_active && self.planner_halted
    }

    /// The tracker only learns an app when one is ACTIVATED, so right after launch or after a missed one the
    /// target is absent or stale: the probe is asked on every way into a turn.
    pub fn set_frontmost_probe(&mut self, probe: FrontmostProbe) {
        self.probe = Some(probe);
    }

    pub fn trace_to(&mut self, trace: Trace) {
        self.trace = trace;
    }

    /// "open <name>" that is no app ("open my last email") goes to the planner instead of failing.
    pub fn set_app_probe(&mut self, probe: AppProbe) {
        self.app_probe = Some(probe);
    }

    pub fn set_early_open_probe(&mut self, probe: EarlyAppProbe) {
        self.early_probe = Some(probe);
    }

    pub fn epoch(&self) -> Epoch {
        self.epoch.current()
    }

    /// An epoch bump by the voice thread does not void it; a kill, a stop and a new command do.
    pub fn is_pending(&self, req_id: &str, now_ms: u64) -> bool {
        !self.killed && self.book.contains(req_id, now_ms)
    }

    pub fn policy(&self) -> &AppPolicy {
        &self.policy
    }

    /// A pending confirmation is untouched.
    pub fn set_policy(&mut self, policy: AppPolicy) {
        self.policy = policy;
    }

    /// First thing in every step.
    fn sync_shared(&mut self, fx: &mut Vec<Effect>) {
        let current = self.epoch.current();
        if current != self.known_epoch {
            // The voice thread bumps before a new command reaches us: turn, planner and perform are void.
            // A pending confirmation is not: the utterance itself voids it.
            self.known_epoch = current;
            if !self.killed {
                self.void_flow(fx);
            }
        }
        if (self.cell.killed() || self.kill.load(Ordering::SeqCst)) && !self.killed {
            self.kill_now(fx);
        }
        self.set_pause_flags(self.cell.paused(), self.cell.keyboard_blind(), fx);
        // The swallowed key is always taken, so a stale one cannot approve a later ask.
        if let Some((generation, answer)) = self.cell.take_confirm_answer() {
            self.apply_key_answer(generation, answer, fx);
        }
    }

    /// A key meant for one confirmation never approves another. Approval needs exactly one live; denial denies
    /// all. The log has codes only.
    fn apply_key_answer(&mut self, generation: u64, answer: ConfirmAnswer, fx: &mut Vec<Effect>) {
        let now = self.now_ms;
        let live = self.book.live_ids(now).len();
        let deny = answer == ConfirmAnswer::Deny;
        let current = self.current_confirm_gen(now);
        let dropped = if self.killed {
            Some("killed")
        } else if live == 0 {
            Some("none_pending")
        } else if current != Some(generation) {
            Some("stale_gen")
        } else if !deny && live != 1 {
            Some("not_one")
        } else {
            None
        };
        crate::atlas::logfile::line(&format!(
            "[atlas] confirm key answer={} live={live} {}",
            if deny { "deny" } else { "once" },
            match dropped {
                Some(reason) => format!("dropped reason={reason}"),
                None => "applied".to_string(),
            }
        ));
        if dropped.is_some() {
            return;
        }
        if deny {
            self.deny_all(fx);
        } else {
            self.approve_by_voice(now, fx);
        }
    }

    fn paused_now(&self) -> bool {
        self.user_paused || self.blind
    }

    fn set_pause_flags(&mut self, user: bool, blind: bool, fx: &mut Vec<Effect>) {
        let was = self.paused_now();
        let blind_changed = blind != self.blind;
        self.user_paused = user;
        self.blind = blind;
        if self.killed {
            return;
        }
        match (was, self.paused_now()) {
            (false, true) => self.enter_pause(fx),
            // The reason shown changed.
            (true, true) if blind_changed => self.emit_state(fx, UiState::Paused),
            (true, false) => self.resume(fx),
            _ => {}
        }
    }

    /// A pending confirmation stays: the mouse is on its way to the sheet.
    fn enter_pause(&mut self, fx: &mut Vec<Effect>) {
        if !self.user_paused {
            self.note_cut_off();
        }
        self.drop_check(fx);
        self.clear_choosing(fx);
        self.planner_types_over = None;
        self.known_epoch = self.epoch.bump();
        self.void_inflight();
        self.want_req = None;
        // `speech_started` stays: typing while talking must not stop the sentence joining its first half.
        if let Some(t) = self.turn.as_mut() {
            t.awaiting = false;
        }
        // "continue" goes on with the task of an approved action.
        let approved = self
            .local_acts
            .iter_mut()
            .find_map(|a| Some((a.carry.take()?, a.label.clone())));
        if let Some((mut task, label)) = approved {
            if self.user_paused && !self.cell.pause_from_notice() {
                let turn = task.turns.saturating_sub(1);
                task.history.push(format!(
                    "turn {turn}: the user approved {label} and took over while it was being done: it may have been done, look before doing it again"
                ));
                self.interrupted = Some(Interrupted {
                    task: *task,
                    at_ms: self.now_ms,
                });
                fx.push(Effect::Ui(UiEvent::Say {
                    text: TOOK_OVER.to_string(),
                    kind: SayKind::Say,
                }));
            }
        }
        if self.planner_active {
            self.planner_active = false;
            fx.push(Effect::CancelPlanner);
            // Only a task that has not acted restarts at resume: rerunning one could do a part twice.
            let untouched = self.planner_turn == 0 && self.performed == self.planner_performed_at;
            if untouched {
                // Not an end: it restarts as a new task.
                self.task_user = None;
                self.planner_did.clear();
                if self.turn.is_none() {
                    let request = std::mem::take(&mut self.planner_msg);
                    // A continued task goes on: its done part must not run twice.
                    let work = if self.planner_earlier > 0 {
                        Work::Resume(Box::new(Resumed {
                            task: Carry {
                                request,
                                said: self.gate.said.clone(),
                                history: std::mem::take(&mut self.planner_history),
                                turns: self.planner_earlier,
                                approved_failed: self.planner_approved_failed,
                            },
                            note: "the user used the Mac for a moment before you acted; look at the screen and go on".to_string(),
                        }))
                    } else if let Some(opened) = self.planner_opened.take() {
                        Work::AfterOpen {
                            text: request,
                            opened,
                        }
                    } else if let Some(note) = self.planner_noted.take() {
                        Work::Noted {
                            text: request,
                            note,
                        }
                    } else {
                        Work::Plan(request)
                    };
                    self.turn = Some(Turn {
                        work,
                        epoch: self.known_epoch,
                        awaiting: false,
                        retakes: 0,
                    });
                }
            } else {
                // Neither Secure Event Input nor the OS's tap-disable notice is a takeover: nobody is told.
                if self.user_paused && !self.cell.pause_from_notice() {
                    self.interrupted = Some(Interrupted {
                        task: self.carry(),
                        at_ms: self.now_ms,
                    });
                    fx.push(Effect::Ui(UiEvent::Say {
                        text: TOOK_OVER.to_string(),
                        kind: SayKind::Say,
                    }));
                }
                self.remember_planner_task(TaskOutcome::Interrupted, None);
            }
        }
        self.emit_state(fx, UiState::Paused);
    }

    /// A parked turn restarts from a new snapshot.
    fn resume(&mut self, fx: &mut Vec<Effect>) {
        // Reads from during the takeover are stale.
        self.want_req = None;
        let Some(mut turn) = self.turn.take() else {
            self.settle(fx);
            return;
        };
        // A parked command never asked which app is in front. A parked approval is not re-targeted.
        let app = match &turn.work {
            Work::Approved(p) => Some(self.approved_app(p)),
            _ => {
                self.refresh_frontmost();
                self.frontmost.clone()
            }
        };
        let Some(app) = app else {
            self.refuse(fx, "no_target_app");
            return;
        };
        turn.epoch = self.known_epoch;
        turn.awaiting = true;
        turn.retakes = 0;
        self.turn = Some(turn);
        self.request_snapshot(app, fx);
        self.emit_state(fx, UiState::Thinking);
    }

    fn would_be_missed(&self) -> bool {
        // A last look at a done task is no task.
        let task = self.planner_active && !self.checking;
        let turn = self.turn.as_ref();
        task || self.inflight.is_some()
            || turn.is_some_and(|t| !matches!(t.work, Work::Replan)) && !self.checking
    }

    fn note_cut_off(&mut self) {
        if self.would_be_missed() {
            self.cut_off_ms = Some(self.now_ms);
        }
    }

    fn on_lock(&mut self, on: bool, now: u64, fx: &mut Vec<Effect>) {
        if on {
            let just_now = |t: u64| now.saturating_sub(t) <= LOCK_TOLD_MS;
            self.locked_off |=
                self.would_be_missed() || self.cut_off_ms.take().is_some_and(just_now);
            self.stop(fx);
        } else if std::mem::take(&mut self.locked_off) && !self.killed {
            self.say(fx, LOCKED, SayKind::Say);
        }
    }

    /// Absorbing until `Input::Reset`.
    fn kill_now(&mut self, fx: &mut Vec<Effect>) {
        self.killed = true;
        self.asked = None;
        self.early.forget();
        self.abandon_clauses(true);
        self.clear_choosing(fx);
        // The flag first: the executor checks it before every OS call, the epoch after.
        self.kill.store(true, Ordering::SeqCst);
        self.known_epoch = self.epoch.bump();
        self.commands += 1;
        self.void_all(fx);
        // A planner may be alive that we did not start this turn (warm spare, desk tools).
        if !fx.iter().any(|e| matches!(e, Effect::CancelPlanner)) {
            fx.push(Effect::CancelPlanner);
        }
        self.emit_state(fx, UiState::Killed);
    }

    fn on_reset(&mut self, fx: &mut Vec<Effect>) {
        if !self.killed {
            return;
        }
        self.killed = false;
        self.kill.store(false, Ordering::SeqCst);
        self.cell.reset();
        self.user_paused = false;
        self.settle(fx);
    }

    fn bump_and_void(&mut self, fx: &mut Vec<Effect>) {
        self.clear_choosing(fx);
        self.early.forget();
        self.known_epoch = self.epoch.bump();
        self.commands += 1;
        self.void_all(fx);
    }

    fn clear_choosing(&mut self, fx: &mut Vec<Effect>) {
        if let Some(c) = self.choosing.take() {
            Self::remove_badges(c.picks.len(), fx);
        }
    }

    fn remove_badges(n: usize, fx: &mut Vec<Effect>) {
        for k in 1..=n {
            fx.push(Effect::Ui(UiEvent::InkRemove {
                id: format!("amb{k}"),
            }));
        }
    }

    /// A pick is vetted like a planner action on a fresh screen (a risky one still asks). `false`: no pick.
    fn pick_badge(&mut self, text: &str, now: u64, fx: &mut Vec<Effect>) -> bool {
        let Some(k) = self
            .choosing
            .as_ref()
            .and_then(|c| parse_choice(text, c.picks.len()))
        else {
            return false;
        };
        let Some(c) = self.choosing.take() else {
            return false;
        };
        Self::remove_badges(c.picks.len(), fx);
        crate::atlas::logfile::line(&format!("[atlas-choose] picked={k}"));
        let (action, anchor) = c.picks[k - 1].clone();
        // Like a command of its own.
        self.bump_and_void(fx);
        self.what = None;
        self.begin(
            Work::Do {
                action,
                anchor: Some(Box::new(anchor)),
            },
            now,
            fx,
        );
        true
    }

    /// 2..=9 framed candidates get numbered badges; anything else is `not_understood`.
    fn ask_which(
        &mut self,
        text: String,
        ids: &[NodeId],
        snap: &Snapshot,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        let badged: Option<Vec<(Rect, (ResolvedAction, Anchor))>> =
            if (2..=MAX_BADGES).contains(&ids.len()) {
                ids.iter()
                    .map(|&id| {
                        let frame = snap.nodes.get(id.0 as usize)?.frame?;
                        let action = action_for_pick(&text, snap, id)?;
                        Some((frame, (action, anchor_of(snap, id))))
                    })
                    .collect()
            } else {
                None
            };
        let Some(badged) = badged else {
            return self.not_understood(text, true, fx);
        };
        self.clear_choosing(fx);
        self.local_user = None;
        fx.push(Effect::Ui(UiEvent::NotUnderstood {
            text,
            ambiguous: true,
        }));
        let mut picks = Vec::with_capacity(badged.len());
        for (k, (frame, pick)) in badged.into_iter().enumerate() {
            fx.push(Effect::Ui(UiEvent::Ink(Ink {
                id: format!("amb{}", k + 1),
                shape: InkShape::Label,
                x: frame.x,
                y: frame.y,
                w: frame.w,
                h: frame.h,
                x2: None,
                y2: None,
                text: Some((k + 1).to_string()),
                color: InkColor::Accent,
                size: None,
                points: None,
            })));
            picks.push(pick);
        }
        crate::atlas::logfile::line(&format!("[atlas-choose] n={}", picks.len()));
        self.choosing = Some(Choosing {
            picks,
            until_ms: now.saturating_add(CHOOSING_MS),
        });
        self.say(fx, WHICH_ONE, SayKind::Ask);
        self.settle(fx);
    }

    /// A late `Delivered` is "interrupted", never retried.
    fn void_inflight(&mut self) {
        if let Some(f) = self.inflight.take() {
            self.voided.push(f);
            if self.voided.len() > MAX_VOIDED {
                self.voided.remove(0);
            }
        }
    }

    /// Keeps pending confirmations and a given approval (`Work::Approved`), which ends only loudly
    /// (`void_approval`) or by a perform. Callers have already moved `known_epoch`.
    fn void_flow(&mut self, fx: &mut Vec<Effect>) {
        self.note_cut_off();
        self.asides.clear();
        self.asides_shown.clear();
        match self.turn.as_mut() {
            Some(t) if matches!(t.work, Work::Approved(_)) => t.epoch = self.known_epoch,
            _ => self.turn = None,
        }
        self.void_inflight();
        // The task behind an approved action does not go on.
        for act in &mut self.local_acts {
            act.carry = None;
        }
        if self.planner_active {
            self.planner_active = false;
            fx.push(Effect::CancelPlanner);
            // Cut short, unless it was only being looked at once more.
            let outcome = if std::mem::take(&mut self.checking) {
                TaskOutcome::Done
            } else {
                TaskOutcome::Interrupted
            };
            self.remember_planner_task(outcome, None);
        }
    }

    fn void_book(&mut self, fx: &mut Vec<Effect>) {
        for (id, _) in self.book.drain() {
            crate::atlas::logfile::line("[atlas] confirm voided");
            self.not_delivered(fx, "cancelled", false);
            fx.push(Effect::Ui(UiEvent::ConfirmClosed {
                id,
                outcome: ConfirmOutcome::Cancelled,
            }));
        }
    }

    /// The human said yes, so it never disappears without a receipt.
    fn void_approval(&mut self, fx: &mut Vec<Effect>) {
        if matches!(
            &self.turn,
            Some(Turn {
                work: Work::Approved(_),
                ..
            })
        ) {
            self.turn = None;
            self.not_delivered(fx, "cancelled", false);
        }
    }

    fn void_all(&mut self, fx: &mut Vec<Effect>) {
        self.void_approval(fx);
        self.void_flow(fx);
        self.void_book(fx);
    }

    fn stop(&mut self, fx: &mut Vec<Effect>) {
        if self.killed {
            return;
        }
        self.asked = None;
        self.abandon_clauses(true);
        self.bump_and_void(fx);
        // Wanted, not cut off.
        self.cut_off_ms = None;
        self.settle(fx);
    }

    /// `session` is set for a voice final.
    fn utterance(&mut self, text: &str, session: Option<u64>, now: u64, fx: &mut Vec<Effect>) {
        let text = text.trim();
        let opened = self.early.take_for(session);
        if text.is_empty() || (session.is_some() && is_filler(text)) {
            log_dropped(session, "a filler", text);
            return;
        }
        // Just the name: the user getting attention. A running task is left alone.
        if is_address_only(text) {
            // The way back from Esc-Esc.
            if self.killed {
                self.revive(fx);
                fx.push(Effect::Ui(UiEvent::Say {
                    text: "I'm back.".to_string(),
                    kind: SayKind::Say,
                }));
            }
            log_dropped(session, "only the name", text);
            return;
        }
        // Only this utterance's own speech start: a late final of the previous one must not use up the start of
        // the one being heard. Taken below, so an ignored final leaves it.
        let started = match (self.speech_started, session) {
            (Some((ss, _)), Some(s)) if ss == s => self.speech_started,
            _ => None,
        };
        let parsed_alone = parse_utterance(text);
        let then = super::clause::goes_on(text)
            && !matches!(parsed_alone, None | Some(Intent::Control(_)));
        // The rest of a sentence a thinking pause cut off.
        let joined = match (&self.last_spoken, session, started) {
            // While badges are up the next words answer them.
            (Some(prev), Some(s), Some((ss, at)))
                if self.choosing.is_none()
                    && ss == s
                    && prev.command == self.commands
                    && at.saturating_sub(prev.final_at) <= CONTINUE_MS
                    // A whole command is not the rest of anything, but "then ..." must not push aside what was cut off.
                    && (parsed_alone.is_none() || (then && self.is_cut_off()))
                    && parse_follow_up(text).is_none()
                    && !is_affirmation(text) =>
            {
                Some(prev.clone())
            }
            _ => None,
        };
        // With the name required, unaddressed words (a TV, a colleague) change nothing. Not even the rest of an
        // addressed sentence is joined, or a colleague's words could restart the task.
        if session.is_some()
            && self.name_required
            && !is_addressed(text)
            && !self.exempt_from_name(text)
        {
            crate::atlas::logfile::line(&format!(
                "[atlas] unaddressed final ignored words={}",
                text.split_whitespace().count()
            ));
            return;
        }
        if started.is_some() {
            self.speech_started = None;
        }
        if let Some(s) = session.filter(|_| self.task_goes_on() && is_aside(text)) {
            return self.say_aside(text, s, joined.is_some(), now, fx);
        }
        let opened = opened.or_else(|| joined.as_ref()?.opened.clone());
        let unfinished = joined.is_some() && self.clauses.unfinished();
        let acted = joined
            .as_ref()
            .is_some_and(|p| self.performed > p.performed);
        let done = matches!(
            self.ended_as,
            Some(TaskOutcome::Done | TaskOutcome::DoneUnverified)
        ) && !self.is_busy();
        // `acted_before`: what is left has done something.
        let (text, before, left, acted_before) = match &joined {
            Some(prev) => {
                let (mut before, mut left) = (prev.done.clone(), format!("{} {text}", prev.text));
                let whole = [&before.join(" "), &*left].join(" ").trim().to_string();
                if acted && done && !unfinished {
                    before.push(prev.text.clone());
                    left = text.to_string();
                }
                (whole, before, left, acted && !done)
            }
            None => (text.to_string(), Vec::new(), text.to_string(), false),
        };
        let work = match &joined {
            None => None,
            // Clauses run one by one: not all may be done.
            Some(_) if unfinished => {
                let note = self.clauses.note(self.performed);
                Some(Work::Noted {
                    text: text.clone(),
                    note,
                })
            }
            Some(prev) if acted_before => {
                let mut note = format!(
                    "\"{}\" was begun and not finished: look at the screen to see what of it is there, do only what is missing, then the rest of the request",
                    clip(&prev.text)
                );
                // Behind: a note starting with what is done lets the small model try, and it reads no note.
                if !before.is_empty() {
                    note = format!("{note}. {}", not_again(&before));
                }
                let text = left.clone();
                Some(Work::Noted { text, note })
            }
            Some(_) if !before.is_empty() => {
                Some(match super::clause::request_by_itself(&left) {
                    // Apart, so it is not taken for the user's words.
                    Some(request) => Work::Noted {
                        text: request.to_string(),
                        note: not_again(&before),
                    },
                    // Explicit: with a vaguer note the planner redid the done half (77 + 3).
                    None => Work::Plan(format!(
                        "The user said: \"{text}\". \"{}\" is already done: do not do it again. \
                         Do only the rest: \"{left}\".",
                        before.join(" ")
                    )),
                })
            }
            // The grammar would take two commands for one long name.
            Some(_) if then && opened.is_none() => Some(Work::Plan(text.clone())),
            Some(_) => None,
        };
        let text = text.as_str();
        self.final_at_ms = session.map(|_| now);
        let stage = if session.is_some() {
            TranscriptStage::Final
        } else {
            TranscriptStage::Typed
        };
        fx.push(Effect::Ui(UiEvent::Transcript {
            session,
            text: text.to_string(),
            stage,
        }));
        let parsed = if joined.is_some() {
            parse_utterance(text)
        } else {
            parsed_alone
        };
        // "open the calculator stop": as if only the last words were said.
        if session.is_some() && super::clause::taken_back(strip_address(text)) {
            self.last_spoken = None;
            return self.stop(fx);
        }
        // The planner's question first.
        if joined.is_none() {
            if let Some(resumed) = self.answered(text, parsed.as_ref(), now) {
                self.bump_and_void(fx);
                self.begin(Work::Resume(Box::new(resumed)), now, fx);
                self.last_spoken = None;
                return;
            }
        }
        // With nothing pending, "do it" never starts anything.
        let said = strip_address(text);
        let approving = match &parsed {
            Some(Intent::Control(Control::Yes)) => true,
            // A verb must name what the one pending sheet asks. "Open it" would else be an app called "it".
            None | Some(Intent::OpenApp { .. }) => {
                is_affirmation(said)
                    || self
                        .single_pending_request(now)
                        .is_some_and(|req| approval_verb_matches(text, &req))
            }
            _ => false,
        };
        if approving {
            // Speech begun before the question is no answer to it.
            let asked_while = |id: &String| {
                self.book.peek(id, now).is_some_and(|p| {
                    let same = |heard: (u64, u64)| {
                        Some(heard.0) == session && started.is_none_or(|s| s == heard)
                    };
                    p.heard.is_some_and(same)
                })
            };
            if self.book.live_ids(now).iter().any(asked_while) {
                crate::atlas::logfile::line(
                    "[atlas] confirm yes not taken, began before the question",
                );
                self.say(fx, YES_TOO_EARLY, SayKind::Say);
                return self.settle(fx);
            }
            // Without the key held, a room voice or loudspeaker could say yes.
            let by_hand = session.is_some() && !self.book.is_empty() && !self.spoken_yes_counts();
            if by_hand && !self.is_for_the_window(now) {
                crate::atlas::logfile::line(
                    "[atlas] confirm spoken yes not taken, the mode is not hold",
                );
                self.say(fx, YES_BY_HAND, SayKind::Say);
                return self.settle(fx);
            }
            return self.approve_by_voice(now, fx);
        }
        match parsed {
            Some(Intent::Control(Control::No)) => {
                self.clear_choosing(fx);
                self.deny_all(fx);
                self.back_to_the_sheet(fx);
            }
            Some(Intent::Control(Control::Stop | Control::Wait)) => self.stop(fx),
            _ if self.pick_badge(text, now, fx) => {}
            _ => {
                // A new command after Esc-Esc re-arms first.
                if self.killed {
                    self.revive(fx);
                }
                self.abandon_clauses(false);
                self.bump_and_void(fx);
                let follows = parse_follow_up(text).is_some();
                self.gate.hear(text, follows);
                // Decided once the screen is read: a control named like the word wins.
                let work = if follows {
                    Work::FollowUp(text.to_string())
                } else {
                    work.unwrap_or_else(|| Work::Say(text.to_string()))
                };
                // Before `begin`: on a prefetched screen it performs at once.
                let performed_before = self.performed;
                self.ended_as = None;
                // First words may have been acted on already (`runtime/early.rs`).
                let done = opened.as_ref().and_then(|o| Some((o, o.more_in(text)?)));
                match (work, done) {
                    (Work::Say(text), Some((o, true))) => {
                        let opened = o.clone();
                        self.begin(Work::AfterOpen { text, opened }, now, fx)
                    }
                    // Opening the app was all they wanted.
                    (Work::Say(text), Some((o, false))) => {
                        self.refresh_frontmost();
                        let front = self.frontmost.as_ref().map_or("", |f| &f.name);
                        let (outcome, disposition) = if o.is_called(front) {
                            (TaskOutcome::Done, UiDisposition::DeliveredVerified)
                        } else {
                            let unseen = UiDisposition::DeliveredUnverified;
                            (TaskOutcome::DoneUnverified, unseen)
                        };
                        self.remember_task(&text, vec![o.what()], outcome, None);
                        self.emit_state(fx, UiState::Acting);
                        fx.push(Effect::Ui(UiEvent::Receipt {
                            action_id: self.alloc_id(),
                            epoch: self.known_epoch.0,
                            disposition,
                            retry_safe: false,
                            reason: None,
                            ms: 0,
                        }));
                        self.settle(fx);
                    }
                    (work, _) => self.begin(work, now, fx),
                }
                self.last_spoken = session.map(|_| Spoken {
                    text: left,
                    done: before,
                    final_at: now,
                    command: self.commands,
                    performed: match &joined {
                        Some(prev) if acted_before || unfinished => prev.performed,
                        _ => performed_before,
                    },
                    opened,
                });
            }
        }
    }

    /// Still going, cut off, or waiting on a question.
    fn is_cut_off(&self) -> bool {
        use TaskOutcome::{Done, DoneUnverified, Failed};
        self.is_busy() || !matches!(self.ended_as, Some(Done | DoneUnverified | Failed))
    }

    /// Count without the spoken name: a stop must always work. Approving needs the name: a TV's "yeah" must not
    /// send a mail.
    fn exempt_from_name(&self, text: &str) -> bool {
        let parsed = parse_utterance(text);
        if matches!(parsed, Some(Intent::Control(Control::Stop | Control::Wait))) {
            return true;
        }
        let denies_sheet =
            !self.book.is_empty() && matches!(parsed, Some(Intent::Control(Control::No)));
        denies_sheet
            || self
                .choosing
                .as_ref()
                .is_some_and(|c| parse_choice(text, c.picks.len()).is_some())
    }

    /// Its text is too long for the bubble.
    fn is_for_the_window(&self, now: u64) -> bool {
        self.single_pending_request(now)
            .is_some_and(|r| r.in_window())
    }

    /// Only when exactly one is live.
    fn single_pending_request(&self, now: u64) -> Option<ConfirmRequest> {
        let ids = self.book.live_ids(now);
        let [id] = ids.as_slice() else {
            return None;
        };
        let p = self.book.peek(id, now)?;
        Some(ConfirmRequest {
            id: id.clone(),
            summary: p.summary.clone(),
            app: p.app.name.clone(),
            reason: p.reason.to_string(),
            detail: p.detail.clone(),
            expires_at_ms: 0,
            rect: None,
        })
    }

    /// Same as `Input::Reset`.
    fn revive(&mut self, fx: &mut Vec<Effect>) {
        crate::atlas::logfile::line("[atlas] re-armed by the user's words");
        self.on_reset(fx);
    }

    /// Runs after the running task was voided (so it is remembered) and no control on screen had the word's name.
    fn follow_up_work(&mut self, text: &str, now: u64, fx: &mut Vec<Effect>) -> FollowUpWork {
        let Some(follow) = parse_follow_up(text) else {
            return FollowUpWork::Not;
        };
        let has_memory = !self.memory.is_empty(now);
        match follow {
            // "undo" is cmd+z until the session has something to undo.
            FollowUp::Again if !has_memory && parse_utterance(text).is_some() => FollowUpWork::Not,
            FollowUp::Again if !has_memory => self.say_and_idle("Nothing to repeat yet.", fx),
            // The planner reads the session memory.
            FollowUp::Again => FollowUpWork::Work(Work::Plan(text.to_string())),
            FollowUp::Continue => {
                let interrupted = self
                    .interrupted
                    .take()
                    .filter(|i| now.saturating_sub(i.at_ms) <= INTERRUPTED_TTL_MS);
                match interrupted {
                    Some(i) => FollowUpWork::Work(Work::Resume(Box::new(Resumed {
                        task: i.task,
                        note: CONTINUE_NOTE.to_string(),
                    }))),
                    None if has_memory => FollowUpWork::Work(Work::Plan(text.to_string())),
                    None => self.say_and_idle("Nothing to continue yet.", fx),
                }
            }
        }
    }

    fn follow_up_is_local_shortcut(&mut self, text: &str, now: u64) -> bool {
        matches!(parse_follow_up(text), Some(FollowUp::Again))
            && self.memory.is_empty(now)
            && parse_utterance(text).is_some()
    }

    /// Only the user's own words: none for planner or desk tool lines.
    fn set_local_words(&mut self, work: &Work) {
        (self.local_user, self.local_slot, self.local_carry) = match work {
            Work::Say(text)
            | Work::FollowUp(text)
            | Work::AfterOpen { text, .. }
            | Work::Noted { text, .. } => (Some(text.clone()), None, None),
            Work::Approved(p) => (p.user.clone(), p.mem_slot, p.carry.clone()),
            _ => (None, None, None),
        };
    }

    fn say_and_idle(&mut self, text: &str, fx: &mut Vec<Effect>) -> FollowUpWork {
        fx.push(Effect::Ui(UiEvent::Say {
            text: text.to_string(),
            kind: SayKind::Say,
        }));
        self.settle(fx);
        FollowUpWork::Answered
    }

    /// Approves only when exactly one is pending: with two, "yes" would be a guess. A question only the main
    /// window shows whole is approved there.
    fn approve_by_voice(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if self.is_for_the_window(now) {
            crate::atlas::logfile::line(
                "[atlas] confirm yes not taken, only the window shows it all",
            );
            self.say(fx, YES_IN_THE_WINDOW, SayKind::Say);
            return self.settle(fx);
        }
        if let [id] = self.book.live_ids(now).as_slice() {
            let id = id.clone();
            self.on_confirm(&id, ConfirmAnswer::Once, now, fx);
        }
        self.back_to_the_sheet(fx);
    }

    /// Ends the "listening" look.
    fn back_to_the_sheet(&mut self, fx: &mut Vec<Effect>) {
        if self.ui_state == UiState::Listening {
            self.settle(fx);
        }
    }

    fn deny_all(&mut self, fx: &mut Vec<Effect>) {
        let denied = self.book.drain();
        if denied.is_empty() {
            return;
        }
        for (id, p) in denied {
            crate::atlas::logfile::line("[atlas] confirm denied");
            self.not_delivered(fx, "denied", false);
            fx.push(Effect::Ui(UiEvent::ConfirmClosed {
                id,
                outcome: ConfirmOutcome::Denied,
            }));
            self.remember_unconfirmed(&p);
        }
        // A refused command is no part of a sentence that goes on.
        self.last_spoken = None;
        self.settle(fx);
    }

    fn request_snapshot(&mut self, app: AppRef, fx: &mut Vec<Effect>) {
        let req = self.next_req;
        self.next_req += 1;
        self.want_req = Some(req);
        self.point_read = false;
        if let Some(Turn {
            work: Work::Approved(p),
            ..
        }) = &self.turn
        {
            if let (Some(asked), Action::ClickAt { x, y, .. }) = (read_name(p), &p.action.action) {
                fx.push(Effect::ReadPoint {
                    pid: app.pid,
                    x: *x,
                    y: *y,
                    name: asked.identity.title,
                    req,
                });
            }
        }
        match self.off_limits(&app) {
            Some(why) => self.unread = Some((req, why)),
            None => fx.push(Effect::TakeSnapshot { app, req }),
        }
    }

    /// `None`: may be looked at and touched.
    fn off_limits(&self, app: &AppRef) -> Option<&'static str> {
        if app.pid == self.own_pid {
            Some("blocked_own_process")
        } else if self.policy.status(&app.bundle_id) == AppStatus::Denied {
            Some("blocked_denied_app")
        } else {
            None
        }
    }

    /// Replaces any waiting turn.
    fn begin(&mut self, work: Work, now: u64, fx: &mut Vec<Effect>) {
        if self.killed {
            return;
        }
        // A given approval is cancelled out loud: a planner `Action` arrives without the bump a command makes.
        self.void_approval(fx);
        self.turn = None;
        let mut turn = Turn {
            work,
            epoch: self.known_epoch,
            awaiting: false,
            retakes: 0,
        };
        if self.paused_now() {
            // Parked. A refusal before the resume must be remembered under its own words.
            self.set_local_words(&turn.work);
            self.turn = Some(turn);
            return;
        }
        self.refresh_frontmost();
        self.set_local_words(&turn.work);
        let off = self.frontmost.as_ref().and_then(|app| self.off_limits(app));
        let Some(app) = self.frontmost.clone().filter(|_| off.is_none()) else {
            // No screen: the follow-up rules alone decide.
            if let Work::FollowUp(text) = &turn.work {
                let text = text.clone();
                let next = match self.follow_up_work(&text, now, fx) {
                    FollowUpWork::Not => Work::Say(text),
                    FollowUpWork::Work(w) => w,
                    FollowUpWork::Answered => return,
                };
                return self.begin(next, now, fx);
            }
            // Only the user's own words may launch an app without a screen to vouch for them.
            if let Work::Say(text) = &turn.work {
                if let Some(Intent::OpenApp { name }) = parse_utterance(text) {
                    return self.open_without_target(name, SnapshotId(0), turn.epoch, now, fx);
                }
                // A bare app name is "open <name>".
                if let Some(name) = self.bare_app_name(text) {
                    return self.open_without_target(name, SnapshotId(0), turn.epoch, now, fx);
                }
            }
            self.refuse(fx, off.unwrap_or("no_target_app"));
            return;
        };
        self.emit_state(fx, self.planner_state());
        // A just opened app may have been read while starting.
        let new_app = matches!(turn.work, Work::AfterOpen { .. });
        match self.usable_snapshot(now).filter(|_| !new_app) {
            Some(snap) => self.advance(turn, snap, now, fx),
            None => {
                turn.awaiting = true;
                self.turn = Some(turn);
                self.request_snapshot(app, fx);
            }
        }
    }

    /// Asked even when a target is known: a missed activation once kept Teams as target after the user left it.
    /// Never for an approved action.
    fn refresh_frontmost(&mut self) {
        if let Some(probe) = self.probe.as_mut() {
            if let Some(app) = probe() {
                self.front_seen = Some(app);
            }
        }
        self.retarget();
    }

    /// A task keeps its app when Atlas comes to the front.
    fn retarget(&mut self) {
        let Some(seen) = self.front_seen.clone() else {
            return;
        };
        let target = if seen.pid != self.own_pid {
            Some(seen)
        } else if self.planner_active && self.frontmost.is_some() {
            self.frontmost.clone()
        } else {
            Some(self.behind.clone().unwrap_or(seen))
        };
        let Some(app) = target else { return };
        if self.frontmost.as_ref().map(|f| f.pid) != Some(app.pid) {
            crate::atlas::logfile::line(&format!("[atlas] target app now pid {}", app.pid));
            self.front_changes += 1;
            self.front_since = self.now_ms;
            self.has_come(&app);
        }
        self.frontmost = Some(app);
    }

    /// The app it was asked in: a "yes" must not follow the focus elsewhere.
    fn approved_app(&self, p: &Pending) -> AppRef {
        AppRef {
            pid: p.action.pid,
            bundle_id: p.action.bundle_id.clone(),
            name: p.app.name.clone(),
        }
    }

    /// No snapshot behind it. Launching is safe-class: nothing is asked.
    fn open_without_target(
        &mut self,
        name: String,
        snap: SnapshotId,
        epoch: Epoch,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        if self.opens_denied_app(&name) {
            return self.refuse(fx, "blocked_denied_app");
        }
        let label = format!("Open {}", clip(&name));
        let action = ResolvedAction {
            action: Action::OpenApp(name),
            target: None,
            pid: 0,
            bundle_id: String::new(),
        };
        self.what = Some(label);
        self.perform(action, None, snap, epoch, now, fx);
    }

    fn open_named(
        &mut self,
        a: ResolvedAction,
        snap: &Snapshot,
        epoch: Epoch,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        if matches!(&a.action, Action::OpenApp(name) if self.opens_denied_app(name)) {
            return self.refuse(fx, "blocked_denied_app");
        }
        self.what = Some(describe(&a, snap));
        self.perform(a, None, snap.id, epoch, now, fx);
    }

    fn usable_snapshot(&self, now: u64) -> Option<Snapshot> {
        let snap = self.latest.as_ref()?;
        let front = self.frontmost.as_ref()?;
        let usable = !self.latest_used
            && snap.app.pid == front.pid
            && self.off_limits(front).is_none()
            && self.freshness.may_act(snap.taken_ms, now).is_ok();
        usable.then(|| snap.clone())
    }

    fn on_snapshot(
        &mut self,
        req: u64,
        result: Result<Snapshot, SnapshotError>,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        // Not kept either: a resume takes a new one.
        if self.killed || self.paused_now() {
            return;
        }
        if self.want_req != Some(req) {
            return;
        }
        self.want_req = None;
        // Id 0 is never handed out, so it is a failed read.
        let result = match result {
            Ok(s) if s.id == SnapshotId(0) => {
                Err(SnapshotError::Failed("snapshot id 0".to_string()))
            }
            // Forbidden since it was asked for.
            Ok(s) => self
                .off_limits(&s.app)
                .map_or(Ok(s), |why| Err(SnapshotError::OffLimits(why))),
            e => e,
        };
        match result {
            Ok(snap) => {
                self.latest = Some(snap.clone());
                self.latest_used = false;
                if let Some(turn) = self.turn.take() {
                    if turn.awaiting {
                        self.advance(turn, snap, now, fx);
                    } else {
                        self.turn = Some(turn);
                    }
                }
            }
            Err(e) => {
                if !self.turn.as_ref().is_some_and(|t| t.awaiting) {
                    return;
                }
                let checks = self.turn.as_ref().map(|t| &t.work);
                // The planner looks for itself.
                if matches!(checks, Some(Work::EndCheck))
                    && matches!(e, SnapshotError::Failed(_))
                    && self.planner_active
                {
                    // A quitting app is briefly in front: `on_tick` reads once more.
                    if self.ending.read_failed(now) {
                        return;
                    }
                    self.turn = None;
                    return self.ask_if_done("unread", now, fx);
                }
                // Nobody can look, and the task is done.
                if self.is_checking() && matches!(checks, Some(Work::Replan)) {
                    if matches!(e, SnapshotError::Failed(_)) {
                        self.frontmost = None;
                        self.front_seen = None;
                    }
                    return self.drop_check(fx);
                }
                // A planner waiting for its next screen would wait for ever.
                if matches!(
                    self.turn.as_ref().map(|t| &t.work),
                    Some(Work::Replan | Work::EndCheck)
                ) {
                    self.end_planner(fx);
                }
                self.turn = None;
                match e {
                    SnapshotError::NoPermission => {
                        self.not_delivered(fx, "no_permission", false);
                        // Only the user can fix this, so say it whoever asked.
                        if let Some(text) = plain_refusal("no_permission") {
                            self.say(fx, text, SayKind::Error);
                        }
                        self.emit_state(fx, UiState::NeedsPermission);
                    }
                    SnapshotError::OffLimits(why) => self.refuse(fx, why),
                    SnapshotError::Failed(_) => {
                        // The app may have quit unannounced: forget it so the next command asks the probe.
                        self.frontmost = None;
                        self.front_seen = None;
                        self.refuse(fx, "snapshot_failed");
                    }
                }
            }
        }
    }

    fn advance(&mut self, mut turn: Turn, snap: Snapshot, now: u64, fx: &mut Vec<Effect>) {
        if !self.cell.may_act() {
            // The flags lag: park; the resume re-snapshots.
            turn.awaiting = false;
            self.turn = Some(turn);
            return;
        }
        if self.killed {
            return;
        }
        if turn.epoch != self.epoch.current() {
            // Never silently.
            return self.refuse(fx, "interrupted");
        }
        // An approved action stays in its own app.
        let approved_app = match &turn.work {
            Work::Approved(p) => Some(self.approved_app(p)),
            _ => None,
        };
        let moved = approved_app.is_none()
            && self
                .frontmost
                .as_ref()
                .is_some_and(|f| f.pid != snap.app.pid);
        // What a trigger watches changes all the time.
        let changes = matches!(turn.work, Work::Watch(_));
        if moved || !changes && self.freshness.may_act(snap.taken_ms, now).is_err() {
            match approved_app.or_else(|| self.frontmost.clone()) {
                Some(app) if turn.retakes < MAX_RETAKES => {
                    turn.retakes += 1;
                    turn.awaiting = true;
                    self.turn = Some(turn);
                    self.request_snapshot(app, fx);
                }
                // Read too slowly to say anything about the `done`.
                _ if matches!(turn.work, Work::EndCheck) && self.planner_active => {
                    self.ask_if_done("stale", now, fx)
                }
                _ if self.is_checking() && matches!(turn.work, Work::Replan) => self.drop_check(fx),
                _ => {
                    if matches!(turn.work, Work::Replan | Work::EndCheck) {
                        self.end_planner(fx);
                    }
                    self.refuse(fx, "not_fresh");
                }
            }
            return;
        }
        let epoch = turn.epoch;
        self.latest_used = true;
        // Set again: a parked turn gets here long after `begin`.
        self.set_local_words(&turn.work);
        match turn.work {
            Work::FollowUp(text) => {
                // A control named like the word wins; "undo" with nothing to undo is the local shortcut.
                let shortcut = self.follow_up_is_local_shortcut(&text, now);
                // "Atlas, next" names the button "next".
                let click = format!("click {}", strip_address(&text).trim());
                if let Resolution::Local(a) = resolve_utterance(&click, &snap) {
                    if !shortcut {
                        log_resolved("local");
                        return self.vet(a, Source::Say(click), &snap, epoch, now, fx);
                    }
                }
                let next = match self.follow_up_work(&text, now, fx) {
                    FollowUpWork::Not => Work::Say(text),
                    FollowUpWork::Work(w) => w,
                    FollowUpWork::Answered => return,
                };
                // Ordinary work now, on this same snapshot.
                self.advance(
                    Turn {
                        work: next,
                        epoch,
                        awaiting: false,
                        retakes: 0,
                    },
                    snap,
                    now,
                    fx,
                )
            }
            Work::Say(text) if self.opens_web_app(&text, &snap) => {
                let address = web_app_named(&text).map_or("", |(a, _)| a);
                let open = ResolvedAction {
                    action: Action::OpenUrl(address.to_string()),
                    target: None,
                    pid: snap.app.pid,
                    bundle_id: snap.app.bundle_id.clone(),
                };
                log_resolved("local");
                self.vet(open, Source::Say(text), &snap, epoch, now, fx)
            }
            Work::Say(text) => match resolve_utterance(&text, &snap) {
                // Launching is safe-class: the front app is not touched, so its policy has no say.
                Resolution::Local(a) if matches!(&a.action, Action::OpenApp(n) if self.is_app(n)) =>
                {
                    log_resolved("local");
                    self.open_named(a, &snap, epoch, now, fx)
                }
                // No such app, or ambiguous: the planner goes straight to Spotlight.
                Resolution::Local(ResolvedAction {
                    action: Action::OpenApp(name),
                    ..
                }) => {
                    // JSON string, so the parser reads the same name back.
                    let quoted = serde_json::to_string(&name).unwrap_or_default();
                    let note = format!("{NO_SUCH_APP} \"{name}\"; use spotlight {quoted}");
                    log_resolved("planner");
                    self.start_planner_with(text, epoch, snap, vec![note], now, fx)
                }
                Resolution::Local(a) => {
                    log_resolved("local");
                    self.vet(a, Source::Say(text), &snap, epoch, now, fx)
                }
                Resolution::Ambiguous(ids) => {
                    log_resolved("ambiguous");
                    self.ask_which(text, &ids, &snap, now, fx)
                }
                // Web content, icons and canvases are only in the screenshot.
                Resolution::NoMatch if text.split_whitespace().count() > 1 => {
                    log_resolved("planner");
                    self.start_planner(text, epoch, snap, now, fx)
                }
                Resolution::NoMatch => {
                    log_resolved("not_understood");
                    self.stray_word(text, fx)
                }
                // One unknown word is a mishearing, not a task for the planner; one naming a control presses it.
                Resolution::NeedsPlanner if text.split_whitespace().count() <= 1 => {
                    let click = format!("click {}", text.trim());
                    match resolve_utterance(&click, &snap) {
                        Resolution::Local(a) => {
                            log_resolved("local");
                            self.vet(a, Source::Say(click), &snap, epoch, now, fx)
                        }
                        // Else a bare app name is "open <name>".
                        _ => match self
                            .bare_app_name(&text)
                            .map(|n| resolve_utterance(&format!("open {n}"), &snap))
                        {
                            Some(Resolution::Local(a))
                                if matches!(a.action, Action::OpenApp(_)) =>
                            {
                                log_resolved("local");
                                self.open_named(a, &snap, epoch, now, fx)
                            }
                            _ => {
                                log_resolved("not_understood");
                                self.stray_word(text, fx)
                            }
                        },
                    }
                }
                Resolution::NeedsPlanner => {
                    log_resolved("planner");
                    self.start_planner(text, epoch, snap, now, fx)
                }
                Resolution::Control(_) => self.settle(fx),
            },
            Work::Do { action, anchor } => {
                // Named before relocating, so a `stale_target` notes the real command.
                if self.planner_active {
                    self.what = Some(describe_as_seen(&action, &snap, anchor.as_deref()));
                    let stranger = self.stranger(&snap.app).is_some();
                    match &action.action {
                        Action::OpenApp(name) if names_app_or_short(name, &snap.app.name) => {
                            self.planner_app = Some(snap.app.clone())
                        }
                        a if stranger && !opens(a.kind()) => return self.refuse(fx, "other_app"),
                        _ => {}
                    }
                }
                match relocate(action, anchor.as_deref(), &snap) {
                    Ok(a) => {
                        let mut snap = snap;
                        add_name(&mut snap, &a, anchor.as_deref());
                        self.brought = anchor;
                        self.vet(a.clone(), Source::Do(a), &snap, epoch, now, fx)
                    }
                    Err(reason) => self.refuse(fx, reason),
                }
            }
            Work::Watch(trigger) => self.set_trigger(*trigger, snap, now, fx),
            Work::Approved(p) => {
                let mut snap = snap;
                // Only `ReadPoint` says the name is still true.
                let there = std::mem::take(&mut self.point_read);
                add_name(
                    &mut snap,
                    &p.action,
                    read_name(&p).filter(|_| there).as_ref(),
                );
                self.rebind(*p, &snap, epoch, now, fx)
            }
            Work::Plan(text) => self.start_planner(text, epoch, snap, now, fx),
            Work::AfterOpen { text, opened } => {
                let note = opened.note(&snap.app.name);
                self.start_planner_with(text, epoch, snap, vec![note.clone()], now, fx);
                // A later turn may run in a process that has not seen this one.
                self.planner_history.push(format!("turn 0: {note}"));
                self.planner_opened = Some(opened);
            }
            Work::Noted { text, note } => {
                self.start_planner_with(text, epoch, snap, vec![note.clone()], now, fx);
                self.planner_history.push(format!("turn 0: {note}"));
                self.planner_noted = Some(note);
            }
            Work::Resume(r) => {
                crate::atlas::logfile::line(&format!(
                    "[atlas] resuming a task after {} turns",
                    r.task.turns
                ));
                self.launch_planner(
                    r.task.request.clone(),
                    epoch,
                    snap,
                    vec![r.note],
                    Some(r.task),
                    now,
                    fx,
                )
            }
            Work::EndCheck => {
                if !self.planner_active || epoch != self.planner_epoch {
                    return self.settle(fx);
                }
                match self.ending.judge(&snap, self.planner_proven) {
                    // `on_tick` asks for the next reading.
                    End::Wait => self.turn = Some(self.end_check()),
                    End::Take => {
                        crate::atlas::logfile::line(&format!(
                            "[atlas] task {} turn {} done taken, nothing on the screen speaks against it",
                            self.planner_epoch.0, self.planner_turn
                        ));
                        self.take_done(fx)
                    }
                    End::Ask(why) => {
                        // The planner gets this very screen.
                        self.latest_used = false;
                        self.ask_if_done(why, now, fx)
                    }
                }
            }
            Work::Replan => {
                // The task may have ended while this waited.
                if !self.planner_active || epoch != self.planner_epoch {
                    return self.settle(fx);
                }
                let still = self.stands_still(&snap);
                if still == Some(Still::Again) {
                    return self.accept_unverified_done(fx);
                }
                let notes = std::mem::take(&mut self.planner_notes);
                let mut last_turn = self.planner_history.clone();
                let turn = self.planner_earlier + self.planner_turn;
                self.add_history(history_line(turn, &notes));
                last_turn.extend(collapse(&notes));
                if std::mem::take(&mut self.planner_dead_press) {
                    last_turn.push(DEAD_PRESS.to_string());
                }
                if still.is_some() {
                    last_turn.push(STANDS_STILL.to_string());
                }
                if let Some(own) = self.stranger(&snap.app) {
                    last_turn.push(other_app_note(&snap.app.name, &own));
                }
                self.planner_turn += 1;
                self.planner_delivered <<= 1;
                let halted = std::mem::take(&mut self.planner_halted);
                let unverified = !std::mem::replace(&mut self.planner_clean, true);
                self.planner_proven = true;
                self.ending = Ending::of(&snap);
                self.menu_opening = None;
                let memory = self.memory.lines(now);
                let meanwhile = self.asides_for_the_turn();
                fx.push(Effect::StartPlanner(PlannerRequest {
                    msg: self.planner_msg.clone(),
                    model: PlannerModel::Haiku,
                    epoch,
                    snapshot: snap,
                    turn: TurnInfo {
                        index: self.planner_turn,
                        last_turn,
                        user_interacted: false,
                        memory,
                        continued: false,
                        halted,
                        unverified,
                        meanwhile,
                        asked_if_done: std::mem::take(&mut self.planner_asked),
                        check_end: !self.early.hears(),
                        sent: self.planner_sent.replace(Vec::new()),
                    },
                }));
                self.emit_state(fx, self.planner_state());
            }
        }
    }

    fn add_history(&mut self, line: String) {
        self.planner_history.push(line);
        if self.planner_history.len() > MAX_HISTORY {
            self.planner_history.remove(0);
        }
    }

    /// The task's app name when `front` came by itself. One that Atlas brought becomes the task's.
    fn stranger(&mut self, front: &AppRef) -> Option<String> {
        let own = self.planner_app.as_ref()?;
        let same = same_app(own, front);
        if !same && !self.brought() {
            crate::atlas::logfile::line("[atlas] another app came to the front by itself");
            return Some(own.name.clone());
        }
        self.planner_app = Some(front.clone());
        None
    }

    /// Came while an action of Atlas could bring it.
    fn brought(&self) -> bool {
        let (changes, until) = self.brings;
        self.front_awaited || (self.front_changes > changes && self.front_since <= until)
    }

    fn comes_with(&mut self, action: &Action, id: u64, at_ms: u64) {
        let name = match action {
            Action::OpenApp(name) | Action::Spotlight(name) => name.clone(),
            Action::OpenUrl(_) => String::new(),
            _ => return,
        };
        self.coming.retain(|c| !names_app_or_short(&name, &c.name));
        let front = self.frontmost.as_ref();
        if !front.is_some_and(|f| names_app_or_short(&name, &f.name)) {
            self.coming.push(Coming { id, at_ms, name });
        }
    }

    /// Match by name, else a page's, else the first awaited (the Mac may call it something else).
    fn has_come(&mut self, app: &AppRef) {
        let now = self.now_ms;
        self.coming.retain(|c| now <= c.at_ms + OPENS_MS);
        // A still running command may not go out.
        let running = self.inflight.as_ref().map(|f| f.id);
        self.front_awaited = self.coming.iter().any(|c| Some(c.id) != running);
        if self.front_awaited {
            self.brings.1 = self.brings.1.max(now + BRINGS_MS);
        }
        let called = |c: &Coming| names_app_or_short(&c.name, &app.name);
        let own = self
            .planner_app
            .as_ref()
            .is_some_and(|own| same_app(own, app));
        if let Some(i) = self.coming.iter().position(called) {
            self.coming.remove(i);
        } else if own || app.pid == self.own_pid {
            return;
        } else if !self.coming.is_empty() && self.coming.iter().all(|c| !c.name.is_empty()) {
            self.coming.remove(0);
        }
        self.coming.retain(|c| !c.name.is_empty());
    }

    /// Only waited after an untaken `done` and the screen is unchanged. `None`: otherwise, or unknown.
    fn stands_still(&mut self, now: &Snapshot) -> Option<Still> {
        let waited = std::mem::take(&mut self.planner_waited);
        let unseen = self.planner_unseen.as_mut()?;
        let Some(before) = &unseen.screen else {
            unseen.screen = Some(now.clone());
            return None;
        };
        if !self.planner_notes.is_empty() {
            self.planner_unseen = None;
            return None;
        }
        let whole = |s: &Snapshot| !(s.cut && s.view_cut);
        let same = whole(before) && whole(now);
        if !same || tree_look(before, || Some(now.clone())) != TreeLook::Same {
            (unseen.screen, unseen.told) = (Some(now.clone()), false);
            return None;
        }
        // A look of the small model in between counts for nothing.
        if !waited || now.taken_ms.saturating_sub(before.taken_ms) < STILL_MS {
            return None;
        }
        unseen.screen = Some(now.clone());
        Some(match std::mem::replace(&mut unseen.told, true) {
            true => Still::Again,
            false => Still::Once,
        })
    }

    /// Acting once the task has acted, also between turns.
    fn planner_state(&self) -> UiState {
        if self.waits() {
            UiState::Waiting
        } else if self.planner_active && self.performed > self.planner_performed_at {
            UiState::Acting
        } else {
            UiState::Thinking
        }
    }

    fn shows_work(&self) -> bool {
        use UiState::*;
        matches!(self.ui_state, Thinking | Acting | Waiting)
    }

    fn replan(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if self.killed || self.paused_now() {
            return;
        }
        // Turn cap.
        let steps = self.planner_turn + 1;
        let window = (1 << PROGRESS_TURNS) - 1;
        let progressing = self.planner_delivered & window != 0;
        if steps >= MAX_PLANNER_TURNS_PROGRESS || (steps >= MAX_PLANNER_TURNS && !progressing) {
            crate::atlas::logfile::line(&format!(
                "[atlas] task {} stopped at the turn cap after {steps} steps",
                self.planner_epoch.0
            ));
            return self.end_task_failed(&format!("I stopped after {steps} steps"), fx);
        }
        if let Some((kind, reason, n)) = &self.planner_fails {
            if *n >= MAX_SAME_FAILURES {
                crate::atlas::logfile::line(&format!(
                    "[atlas] task {} stopped: {kind} failed {n} times ({reason})",
                    self.planner_epoch.0
                ));
                let text = plain_refusal(reason)
                    .unwrap_or("I tried that several times and it didn't work.");
                return self.end_task_failed(text, fx);
            }
        }
        self.refresh_frontmost();
        let Some(app) = self.frontmost.clone() else {
            if self.is_checking() {
                return self.drop_check(fx);
            }
            self.end_planner(fx);
            return self.refuse(fx, "no_target_app");
        };
        let turn = Turn {
            work: Work::Replan,
            epoch: self.planner_epoch,
            awaiting: true,
            retakes: 0,
        };
        match self.usable_snapshot(now) {
            Some(snap) => self.advance(turn, snap, now, fx),
            None => {
                self.turn = Some(turn);
                self.request_snapshot(app, fx);
            }
        }
    }

    /// Over without the planner saying so: the port is told to stop.
    fn end_planner(&mut self, fx: &mut Vec<Effect>) {
        self.end_planner_as(TaskOutcome::Failed, None, fx);
    }

    fn end_planner_as(
        &mut self,
        outcome: TaskOutcome,
        last: Option<String>,
        fx: &mut Vec<Effect>,
    ) -> Option<LineId> {
        if !self.planner_active {
            return None;
        }
        self.planner_active = false;
        fx.push(Effect::CancelPlanner);
        self.remember_planner_task(outcome, last)
    }

    /// Says what helps, and counts the same refusal in a row.
    fn count_failure(&mut self, kind: &'static str, reason: &str) {
        if reason == "not_performed_not_a_text_box" {
            let boxes = self.planner_text_boxes.join(", ");
            self.note(if boxes.is_empty() {
                "no text box is on the screen: open one or scroll to it before you type".to_string()
            } else {
                format!("the focus is in no text box; name the box: type @N \"text\". Text boxes on the screen: {boxes}")
            });
        }
        let times = match self.planner_fails.take() {
            Some((k, r, n)) if k == kind && r == reason => n + 1,
            _ => 1,
        };
        self.planner_fails = Some((kind, reason.to_string(), times));
        if times > 1 {
            self.note(
                "the same thing failed twice or more: do not repeat it, do it another way"
                    .to_string(),
            );
        }
    }

    /// No cursor glide: its moment is now.
    pub fn hurries(&self, action_id: u64) -> bool {
        self.hurries == Some(action_id)
    }

    /// A key or button may stay down only within a planner turn. Turn ends are handled by `Executor::drain`.
    pub fn may_hold(&self) -> bool {
        self.planner_active && !self.planner_halted && !self.killed && !self.paused_now()
    }

    fn note(&mut self, line: String) {
        if !self.planner_active {
            return;
        }
        self.planner_notes.push(line);
        // Counted collapsed: twenty presses of one key are one line.
        while collapse(&self.planner_notes).len() > MAX_NOTES {
            self.planner_notes.remove(0);
        }
    }

    fn start_planner(
        &mut self,
        text: String,
        epoch: Epoch,
        snap: Snapshot,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        self.start_planner_with(text, epoch, snap, Vec::new(), now, fx)
    }

    /// With lines for the first turn's "last turn" section.
    fn start_planner_with(
        &mut self,
        text: String,
        epoch: Epoch,
        snap: Snapshot,
        last_turn: Vec<String>,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        self.launch_planner(text, epoch, snap, last_turn, None, now, fx)
    }

    /// `from`: the task is carried on.
    #[allow(clippy::too_many_arguments)]
    fn launch_planner(
        &mut self,
        text: String,
        epoch: Epoch,
        snap: Snapshot,
        notes: Vec<String>,
        from: Option<Carry>,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        if let Some(at) = self.final_at_ms.take() {
            crate::atlas::logfile::line(&format!(
                "[atlas] final→planner {}ms",
                now.saturating_sub(at)
            ));
        }
        self.planner_active = true;
        self.planner_epoch = epoch;
        self.asked_epoch = None;
        self.planner_msg = text.clone();
        self.planner_turn = 0;
        self.planner_notes.clear();
        let continued = from.is_some();
        self.planner_approved_failed = from.as_ref().is_some_and(|c| c.approved_failed);
        if let Some(c) = &from {
            self.gate.said = c.said.clone();
        }
        (self.planner_history, self.planner_earlier) =
            from.map_or((Vec::new(), 0), |c| (c.history, c.turns));
        let mut last_turn = self.planner_history.clone();
        if continued {
            // Why it stopped stays in the history: a later process has not seen it.
            let turn = self.planner_earlier.saturating_sub(1);
            self.planner_history
                .extend(notes.iter().map(|n| format!("turn {turn}: {n}")));
            let over = self.planner_history.len().saturating_sub(MAX_HISTORY);
            self.planner_history.drain(..over);
        }
        last_turn.extend(notes);
        self.planner_refused_done = None;
        self.planner_unseen = None;
        self.planner_waited = false;
        self.planner_app = Some(snap.app.clone());
        self.planner_port_refused = None;
        self.planner_done_summary = None;
        self.planner_halted = false;
        self.checking = false;
        self.planner_sent = Some(Vec::new());
        self.planner_types_over = None;
        self.planner_clicked = None;
        self.planner_text_boxes.clear();
        self.planner_fails = None;
        self.planner_clean = true;
        self.planner_proven = true;
        self.ending = Ending::of(&snap);
        self.planner_asked = false;
        self.planner_dead_press = false;
        self.planner_menu = None;
        self.planner_menu_used = false;
        self.menu_opening = None;
        self.planner_looked.clear();
        self.planner_done_pending = false;
        self.planner_opened = None;
        self.planner_noted = None;
        self.planner_performed_at = self.performed;
        self.planner_delivered = 0;
        // No longer a local action.
        self.local_user = None;
        self.local_carry = None;
        self.asked = None;
        self.task_user = Some(text.clone());
        self.planner_did.clear();
        let memory = self.memory.lines(now);
        let meanwhile = self.asides_for_the_turn();
        fx.push(Effect::StartPlanner(PlannerRequest {
            msg: text,
            model: PlannerModel::Haiku,
            epoch,
            snapshot: snap,
            turn: TurnInfo {
                last_turn,
                memory,
                continued,
                meanwhile,
                ..TurnInfo::default()
            },
        }));
        self.emit_state(fx, UiState::Thinking);
    }

    /// Only a sentence that asks for nothing else: "open Chrome, go to YouTube" is the planner's.
    fn opens_web_app(&self, text: &str, snap: &Snapshot) -> bool {
        let named = web_app_named(text).filter(|_| !self.clauses.are_begun());
        named.is_some_and(|(_, open)| {
            // "Go to Drive" may mean a place in the front app: needs a complete read to know.
            (snap.complete || !open.place)
                && !has_press_label(snap, &open.name)
                && !self.is_app(&open.name)
        })
    }

    /// Without a probe every name is tried.
    fn is_app(&self, name: &str) -> bool {
        self.app_probe.as_ref().is_none_or(|p| p(name))
    }

    /// Needs a probe: without one a one-word mishearing would open an app.
    fn bare_app_name(&self, text: &str) -> Option<String> {
        let name = text.trim().trim_matches(|c: char| !c.is_alphanumeric());
        if name.is_empty()
            || name.split_whitespace().count() != 1
            || parse_utterance(text).is_some()
        {
            return None;
        }
        self.app_probe
            .as_ref()
            .is_some_and(|p| p(name))
            .then(|| name.to_string())
    }

    /// Without the key held a stray word is likely room talk: no answer.
    fn stray_word(&mut self, text: String, fx: &mut Vec<Effect>) {
        if self.final_at_ms.is_none() || self.spoken_yes_counts() {
            return self.not_understood(text, false, fx);
        }
        log_dropped(Some(0), "one word that means nothing here", &text);
        self.local_user = None;
        fx.push(Effect::Ui(UiEvent::Transcript {
            session: None,
            text: NOT_FOR_ME.to_string(),
            stage: TranscriptStage::Final,
        }));
        self.settle(fx);
    }

    fn not_understood(&mut self, text: String, ambiguous: bool, fx: &mut Vec<Effect>) {
        self.local_user = None;
        // Echo what was heard, so a mishearing is told from a refusal.
        let said = if ambiguous {
            "Which one? Say it with a number, like \"click the second Reply\".".to_string()
        } else {
            format!(
                "Sorry, I didn't get \"{}\". Try again, or tell me what to do.",
                clip(&text)
            )
        };
        fx.push(Effect::Ui(UiEvent::NotUnderstood { text, ambiguous }));
        fx.push(Effect::Ui(UiEvent::Say {
            text: said,
            kind: SayKind::Error,
        }));
        self.settle(fx);
    }

    /// The only place a `Perform` is emitted. The epoch is compared with the shared cell right here; a later
    /// bump is the executor's to catch.
    fn perform(
        &mut self,
        action: ResolvedAction,
        anchor: Option<Anchor>,
        snap: SnapshotId,
        turn_epoch: Epoch,
        now: u64,
        fx: &mut Vec<Effect>,
    ) {
        if self.killed {
            return;
        }
        let epoch = self.epoch.current();
        let allowed = turn_epoch == epoch
            && epoch == self.known_epoch
            && self.inflight.is_none()
            && !self.kill.load(Ordering::SeqCst)
            && self.cell.may_act();
        if !allowed {
            return self.refuse(fx, "interrupted");
        }
        self.planner_types_over = if self.planner_active {
            selection_made_by(&action, anchor.as_ref())
        } else {
            None
        };
        self.planner_clicked = match &action.action {
            Action::ClickAt { x, y, .. } => Some((*x, *y)),
            Action::Press => anchor
                .as_ref()
                .and_then(|a| a.frame.as_ref())
                .and_then(frame_center),
            Action::TypeText(_)
            | Action::ReplaceText(_)
            | Action::TypeOver { .. }
            | Action::SelectText(_)
            | Action::Key(_) => self.planner_clicked,
            _ => None,
        };
        let role = anchor.as_ref().map(|a| a.identity.role.as_str());
        let opens = self.planner_active && vet::opens_a_menu(&action.action, role);
        self.menu_opening = opens.then_some((snap, action.target));
        self.note_typed(&action, anchor.as_ref());
        let id = self.alloc_id();
        self.hurries = self.at_once.then_some(id);
        self.comes_with(&action.action, id, now);
        self.inflight = Some(Inflight {
            id,
            epoch,
            at_ms: now,
            front_changes: self.front_changes,
            kind: action.action.kind(),
        });
        let what = self
            .what
            .take()
            .unwrap_or_else(|| UNDESCRIBED_COMMAND.to_string());
        let user = self.local_user.take();
        let slot = self.local_slot.take();
        let carry = self.local_carry.take();
        if self.planner_active {
            let halts_uncertain = matches!(
                action.action,
                Action::TypeText(_)
                    | Action::ReplaceText(_)
                    | Action::SetValue(_)
                    | Action::TypeOver { .. }
                    | Action::SelectText(_)
                    | Action::Spotlight(_)
            );
            self.performing.push((id, what, halts_uncertain));
            if self.performing.len() > MAX_VOIDED {
                self.performing.remove(0);
            }
        } else if let Some(user) = user {
            self.local_acts.push(LocalAct {
                id,
                user,
                label: what,
                slot,
                carry,
            });
            if self.local_acts.len() > MAX_VOIDED {
                self.local_acts.remove(0);
            }
        }
        // Our action changes the screen: the snapshot is spent, and earlier reads cannot vouch for it.
        self.latest_used = true;
        self.want_req = None;
        self.performed += 1;
        // Emitted before the perform, which keeps the executor busy. No sound for an early open.
        if snap != OPEN_EARLY {
            self.emit_state(fx, UiState::Acting);
        }
        fx.push(Effect::Perform {
            action_id: id,
            action,
            anchor,
            epoch,
            snap,
        });
    }

    fn on_delivered(&mut self, id: u64, result: Actuation, now: u64, fx: &mut Vec<Effect>) {
        let (f, interrupted) = match self.inflight {
            Some(f) if f.id == id => {
                self.inflight = None;
                (f, f.epoch != self.epoch.current())
            }
            // Voided while the executor had it.
            _ => match self.voided.iter().position(|v| v.id == id) {
                Some(i) => (self.voided.remove(i), true),
                None => return,
            },
        };
        let shows = self.field_shows.take().filter(|(of, _)| *of == id);
        let (disposition, retry_safe) = receipt(result.delivery, result.verify);
        // The final of its own sentence moves the epoch but does not take an early open back.
        let interrupted = !self.early.ended(id, disposition) && interrupted;
        let unseen_select = f.kind == "SelectText" && disposition != Disposition::DeliveredVerified;
        if interrupted || disposition == Disposition::NotDelivered || unseen_select {
            self.planner_types_over = None;
        }
        let mut goes_on = None;
        // Interrupted: the click may have landed, so keep the disposition and never retry.
        let (reason, retry_safe) = if interrupted {
            (Some("interrupted".to_string()), false)
        } else {
            (
                (disposition == Disposition::NotDelivered)
                    .then(|| delivery_reason(result.delivery)),
                retry_safe,
            )
        };
        // Variant name only, never its payload.
        crate::atlas::logfile::line(&format!(
            "[atlas-act] task {} {} -> {}{}",
            f.epoch.0,
            f.kind,
            UiDisposition::from(disposition).name(),
            reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        ));
        if let Some(at) = self.performing.iter().position(|(i, _, _)| *i == id) {
            let (_, what, halts_uncertain) = self.performing.remove(at);
            if interrupted || disposition != Disposition::DeliveredVerified {
                self.planner_clean = false;
            }
            if !interrupted {
                let why = reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                let shows = shows
                    .map(|(_, s)| format!("; the field shows: {}", clip(&s)))
                    .unwrap_or_default();
                self.note(format!(
                    "{what} -> {}{why}{shows}",
                    UiDisposition::from(disposition).name()
                ));
                if disposition != Disposition::NotDelivered {
                    self.planner_menu_used |= match self.menu_opening {
                        Some(_) => !self.planner_looked.is_empty(),
                        None => self.planner_menu.is_some(),
                    };
                    self.planner_menu = self.menu_opening.or(self.planner_menu);
                    self.planner_dead_press |=
                        f.kind == "Press" && disposition == Disposition::DeliveredUnverified;
                    self.planner_delivered |= 1;
                    if let Some(sent) = &mut self.planner_sent {
                        sent.push(disposition == Disposition::DeliveredVerified);
                    }
                    self.planner_did.push(what);
                    self.planner_fails.take_if(|(kind, _, _)| *kind == f.kind);
                } else if let Some(r) = &reason {
                    self.count_failure(f.kind, r);
                }
                // `SentUncertain` may have left part of the text: a following `key enter` would send it truncated.
                // Blind typing (`Sent`) carries on.
                let in_part = halts_uncertain && result.delivery == Delivery::SentUncertain;
                if disposition == Disposition::NotDelivered || in_part {
                    self.planner_halted = true;
                }
                if in_part {
                    self.planner_filling = None;
                    self.planner_sent = None;
                }
            }
        } else if let Some(at) = self.local_acts.iter().position(|a| a.id == id) {
            let act = self.local_acts.remove(at);
            let outcome = if interrupted {
                TaskOutcome::Interrupted
            } else {
                match disposition {
                    Disposition::DeliveredVerified => TaskOutcome::Done,
                    Disposition::DeliveredUnverified => TaskOutcome::DoneUnverified,
                    Disposition::NotDelivered => TaskOutcome::Failed,
                }
            };
            // The planner task of an approved action goes on.
            if !interrupted {
                goes_on = act.carry.and_then(|task| {
                    if disposition == Disposition::NotDelivered {
                        return another_way(*task, &act.label, reason.as_deref()?);
                    }
                    Some(Box::new(Resumed {
                        task: *task,
                        note: format!(
                            "the user approved this and it was done: {} -> {}. Never do it again; go on with the rest of the request, or write done if nothing is left",
                            act.label,
                            UiDisposition::from(disposition).name()
                        ),
                    }))
                });
            }
            let did = if disposition == Disposition::NotDelivered {
                Vec::new()
            } else {
                vec![act.label]
            };
            self.remember_task(&act.user, did, outcome, act.slot);
            if let Some(text) = reason.as_deref().and_then(plain_refusal) {
                self.say(fx, text, SayKind::Error);
            }
        }
        fx.push(Effect::Ui(UiEvent::Receipt {
            action_id: id,
            epoch: f.epoch.0,
            disposition: disposition.into(),
            retry_safe,
            reason,
            ms: u32::try_from(now.saturating_sub(f.at_ms)).unwrap_or(u32::MAX),
        }));
        self.last_self_action_ms = Some(now);
        if disposition == Disposition::NotDelivered {
            self.coming.retain(|c| c.id != id);
        } else {
            self.brings = (f.front_changes, now + BRINGS_MS);
        }
        // Not for a late receipt, nor while the user is still being heard.
        if !interrupted && self.ui_state != UiState::Listening {
            self.settle(fx);
        }
        if let Some(resumed) = goes_on.filter(|_| self.turn.is_none() && !self.planner_active) {
            // A new epoch: nothing the ended planner still sends may count.
            self.bump_and_void(fx);
            self.begin(Work::Resume(resumed), now, fx);
        }
    }

    fn on_tick(&mut self, now: u64, fx: &mut Vec<Effect>) {
        let checks_end = self
            .turn
            .as_ref()
            .is_some_and(|t| t.awaiting && matches!(t.work, Work::EndCheck));
        let read_ms = self.latest.as_ref().map_or(0, |s| s.taken_ms);
        if checks_end
            && self.want_req.is_none()
            && now.saturating_sub(read_ms) >= REST_MS
            && self.ending.may_read(now)
        {
            self.refresh_frontmost();
            if let Some(app) = self.frontmost.clone() {
                self.request_snapshot(app, fx);
            }
        }
        if self.choosing.as_ref().is_some_and(|c| now > c.until_ms) {
            crate::atlas::logfile::line("[atlas-choose] expired");
            self.clear_choosing(fx);
        }
        let expired = self.book.expire(now);
        if expired.is_empty() {
            return;
        }
        for (id, p) in expired {
            crate::atlas::logfile::line("[atlas] confirm expired");
            self.not_delivered(fx, "confirm_timeout", false);
            fx.push(Effect::Ui(UiEvent::ConfirmClosed {
                id,
                outcome: ConfirmOutcome::Expired,
            }));
            self.remember_unconfirmed(&p);
        }
        // Once, however many ran out.
        if let Some(text) = plain_refusal("confirm_timeout") {
            self.say(fx, text, SayKind::Error);
        }
        self.settle(fx);
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_action_id;
        self.next_action_id += 1;
        id
    }

    fn reason(&self) -> Option<String> {
        (self.ui_state == UiState::Paused && self.blind && !self.killed)
            .then(|| KEYBOARD_BLIND_REASON.to_string())
    }

    /// For the status line.
    fn target_app(&self) -> Option<String> {
        self.frontmost
            .as_ref()
            .map(|a| a.name.clone())
            .filter(|n| !n.is_empty())
    }

    fn emit_state(&mut self, fx: &mut Vec<Effect>, state: UiState) {
        self.ui_state = state;
        fx.push(Effect::Ui(UiEvent::State {
            state,
            voice: self.voice,
            reason: self.reason(),
            target_app: self.target_app(),
        }));
    }

    fn settle(&mut self, fx: &mut Vec<Effect>) {
        let state = if self.killed {
            UiState::Killed
        } else if self.paused_now() {
            UiState::Paused
        } else if !self.book.is_empty() {
            UiState::Confirming
        } else if self.inflight.is_some() {
            UiState::Acting
        } else if self.planner_active {
            self.planner_state()
        } else {
            UiState::Idle
        };
        self.emit_state(fx, state);
    }

    fn say(&mut self, fx: &mut Vec<Effect>, text: &str, kind: SayKind) {
        fx.push(Effect::Ui(UiEvent::Say {
            text: text.to_string(),
            kind,
        }));
    }

    /// Still takes an action id.
    fn not_delivered(&mut self, fx: &mut Vec<Effect>, reason: &str, retry_safe: bool) {
        let action_id = self.alloc_id();
        fx.push(Effect::Ui(UiEvent::Receipt {
            action_id,
            epoch: self.epoch.current().0,
            disposition: UiDisposition::NotDelivered,
            retry_safe,
            reason: Some(reason.to_string()),
            ms: 0,
        }));
    }

    /// Only transient causes are safe to retry.
    fn refuse(&mut self, fx: &mut Vec<Effect>, reason: &str) {
        self.refuse_with_hint(fx, reason, reason);
    }

    /// The planner is told `hint` instead of the reason code.
    fn refuse_with_hint(&mut self, fx: &mut Vec<Effect>, reason: &str, hint: &str) {
        // The code only, never the hint.
        crate::atlas::logfile::line(&format!("[atlas] refused {reason}"));
        // Planner refusals are the planner's to handle, not announced.
        if !self.planner_active {
            if let Some(text) = plain_refusal(reason) {
                self.say(fx, text, SayKind::Error);
            }
            // Remembered as failed, so "try again" has something to retry.
            let slot = self.local_slot.take();
            if let Some(user) = self.local_user.take() {
                self.remember_task(
                    &user,
                    vec![reason.replace('_', " ")],
                    TaskOutcome::Failed,
                    slot,
                );
            }
        }
        if self.planner_active {
            let what = self
                .what
                .take()
                .unwrap_or_else(|| UNDESCRIBED_COMMAND.to_string());
            self.note(format!("{what} -> not_delivered ({hint})"));
            self.planner_halted = true;
            self.planner_clean = false;
        }
        let transient = matches!(
            reason,
            "not_fresh" | "stale_target" | "snapshot_failed" | "no_target_app" | "no_focus"
        );
        self.not_delivered(fx, reason, transient);
        self.settle(fx);
    }
}

fn same_app(a: &AppRef, b: &AppRef) -> bool {
    a.pid == b.pid || (!a.bundle_id.is_empty() && a.bundle_id == b.bundle_id)
}

/// Kinds that name what they bring to the front.
fn opens(kind: &str) -> bool {
    matches!(kind, "OpenApp" | "OpenUrl" | "Spotlight")
}

/// `Err` is the receipt reason.
fn prepare(mut a: ResolvedAction, snap: &Snapshot) -> Result<ResolvedAction, &'static str> {
    if a.target.is_some_and(|t| t.0 as usize >= snap.nodes.len()) {
        return Err("stale_target");
    }
    // The secure field is never typed into.
    let types = matches!(
        a.action,
        Action::TypeText(_) | Action::SetValue(_) | Action::ReplaceText(_) | Action::SelectText(_)
    );
    if types && snap.secure_focus {
        return Err("blocked_secure_field");
    }
    if matches!(
        a.action,
        Action::TypeText(_) | Action::ReplaceText(_) | Action::SelectText(_)
    ) && a.target.is_none()
    {
        a.target = Some(snap.focus.ok_or("no_focus")?);
    }
    // The act-time focus check needs a target. With nothing focused it stays unbound.
    if matches!(a.action, Action::Key(_)) && a.target.is_none() {
        a.target = snap.focus;
    }
    if a.pid != snap.app.pid || a.bundle_id != snap.app.bundle_id {
        return Err("stale_target");
    }
    Ok(a)
}

/// Zero or several matches: `None`.
fn locate(snap: &Snapshot, anchor: &Anchor) -> Option<NodeId> {
    let mut found = None;
    for i in 0..snap.nodes.len() {
        let id = NodeId(i as u32);
        if identity_of(snap, id) == anchor.identity && anchor_matches(anchor, &anchor_of(snap, id))
        {
            if found.is_some() {
                return None;
            }
            found = Some(id);
        }
    }
    found
}

/// The node id is from another snapshot, so the target is re-found by its anchor, else `stale_target`.
fn relocate(
    mut a: ResolvedAction,
    anchor: Option<&Anchor>,
    snap: &Snapshot,
) -> Result<ResolvedAction, &'static str> {
    if a.target.is_some() {
        let id = anchor
            .and_then(|an| locate(snap, an))
            .ok_or("stale_target")?;
        a.target = Some(id);
        // Move the point with the element.
        if let Action::ClickAt { x, y, .. } | Action::DragAt { from: (x, y), .. } = &mut a.action {
            let frame = snap.nodes.get(id.0 as usize).and_then(|n| n.frame);
            (*x, *y) = frame
                .as_ref()
                .and_then(frame_center)
                .ok_or("stale_target")?;
        }
    }
    Ok(a)
}

/// Smallest frame holding the global point; among equals the later (deeper) node.
pub(crate) fn node_at(snap: &Snapshot, x: f64, y: f64) -> Option<NodeId> {
    let mut best: Option<(f64, NodeId)> = None;
    for n in &snap.nodes {
        let Some(f) = n.frame else { continue };
        let inside =
            f.w > 0.0 && f.h > 0.0 && x >= f.x && x <= f.x + f.w && y >= f.y && y <= f.y + f.h;
        if inside && best.is_none_or(|(area, _)| f.w * f.h <= area) {
            best = Some((f.w * f.h, n.id));
        }
    }
    best.map(|(_, id)| id)
}

/// Where the actuator falls back to a click, for a target without that AX action.
fn press_click_point(snap: &Snapshot, a: &ResolvedAction) -> Option<(f64, f64)> {
    let own_action = match a.action {
        Action::Press => "press",
        Action::ShowMenu => "menu",
        _ => return None,
    };
    let n = snap.nodes.get(a.target?.0 as usize)?;
    if n.actions.iter().any(|x| x == own_action) {
        return None;
    }
    frame_center(&n.frame?)
}

/// What lies at the bare points: an approval holds only while the same things are there.
fn point_anchors(a: &ResolvedAction, snap: &Snapshot) -> Vec<Option<Anchor>> {
    let at = |p: &(f64, f64)| node_at(snap, p.0, p.1).map(|n| anchor_of(snap, n));
    match &a.action {
        Action::ClickAt { x, y, .. } if a.target.is_none() => {
            let mut on = at(&(*x, *y));
            // A name from outside the tree (`add_name`): what it is on counts too.
            let read = on.as_ref().is_some_and(is_read_name);
            if let (true, Some(on)) = (read, &mut on) {
                on.row_text = snap.nodes.last().and_then(|n| n.value.clone());
            }
            let under = snap.nodes.last().and_then(|n| n.parent);
            let under = read.then(|| under.map(|n| anchor_of(snap, n)));
            std::iter::once(on).chain(under).collect()
        }
        Action::DragAt { from, to } if a.target.is_none() => vec![at(from), at(to)],
        Action::DragAt { to, .. } => vec![at(to)],
        _ => Vec::new(),
    }
}

/// A name no element of the snapshot has.
fn is_read_name(a: &Anchor) -> bool {
    a.identity.identifier == SEEN
}

/// Only a new look at the point knows if such a name is still there.
fn read_name(p: &Pending) -> Option<Anchor> {
    let mut a = p.at_points.first()?.clone().filter(is_read_name)?;
    // Hidden words are not in the title (`point_anchors`).
    if let Some(words) = a.row_text.take() {
        a.identity.title = words;
    }
    Some(a)
}

/// Ignores where the element is now.
fn same_action(now: &ResolvedAction, asked: &ResolvedAction) -> bool {
    let mut now = now.clone();
    if now.target.is_some() && asked.target.is_some() {
        match (&mut now.action, &asked.action) {
            (Action::ClickAt { x, y, .. }, Action::ClickAt { x: ax, y: ay, .. }) => {
                (*x, *y) = (*ax, *ay);
            }
            (Action::DragAt { from, .. }, Action::DragAt { from: asked, .. }) => *from = *asked,
            _ => {}
        }
    }
    now.action == asked.action
}

/// The one a person would use first; a value only where the planner may see it.
pub(super) fn names_of(n: &Node, secure_focus: bool) -> impl Iterator<Item = &str> {
    let value = super::serialize::value_as_name(n, secure_focus).unwrap_or("");
    [n.title.as_str(), n.desc.as_str(), value]
        .into_iter()
        .filter(|t| !t.trim().is_empty())
}

/// What is in them is not at every point of them.
pub(super) const CONTAINER_ROLES: [&str; 9] = [
    "AXWindow",
    "AXWebArea",
    "AXScrollArea",
    "AXSplitGroup",
    "AXList",
    "AXOutline",
    "AXTable",
    "AXBrowser",
    "AXApplication",
];

/// Nearest first, with its contents (a row's word is often only in a text inside it); containers only their own.
fn names_in(snap: &Snapshot, id: NodeId) -> Vec<String> {
    names_within(snap, id, snap.secure_focus)
}

/// `secure_focus` leaves out values the planner may not see.
fn names_within(snap: &Snapshot, id: NodeId, secure_focus: bool) -> Vec<String> {
    let mut names = Vec::new();
    let mut todo = VecDeque::from([id]);
    for _ in 0..40 {
        let Some(n) = todo.pop_front() else { break };
        let Some(n) = snap.nodes.get(n.0 as usize) else {
            continue;
        };
        names.extend(names_of(n, secure_focus).map(str::to_string));
        if !CONTAINER_ROLES.contains(&n.role.as_str()) {
            todo.extend(&n.children);
        }
    }
    names
}

/// Nearest first, the window last.
fn names_at(snap: &Snapshot, (x, y): (f64, f64)) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = node_at(snap, x, y);
    // Bounded against a cyclic parent chain.
    for step in 0..snap.nodes.len() {
        let Some((id, n)) = at.and_then(|id| Some((id, snap.nodes.get(id.0 as usize)?))) else {
            break;
        };
        if step == 0 || matches!(n.role.as_str(), "AXRow" | "AXCell" | "AXButton") {
            names.extend(names_in(snap, id));
        } else {
            names.extend(names_of(n, snap.secure_focus).map(str::to_string));
        }
        at = n.parent;
    }
    names
}

/// A drop on the trash asks.
fn trash_at(snap: &Snapshot, p: (f64, f64)) -> Option<String> {
    names_at(snap, p).into_iter().find(|n| is_trash_label(n))
}

/// Safe < Confirm < Block.
fn risk_rank(r: &Risk) -> u8 {
    match r {
        Risk::Safe => 0,
        Risk::Confirm(_) => 1,
        Risk::Block(_) => 2,
    }
}

/// Risky text inside a nameless control. Rows and text fields only hold what somebody wrote.
fn risky_inner_text(snap: &Snapshot, n: &Node) -> Option<String> {
    let blank = |t: &str| !t.chars().any(char::is_alphanumeric);
    let role = n.role.as_str();
    let holds_text = matches!(role, "AXRow" | "AXCell" | "AXStaticText")
        || is_text_role(role)
        || CONTAINER_ROLES.contains(&role);
    let control = matches!(
        role,
        "AXButton" | "AXLink" | "AXMenuButton" | "AXPopUpButton" | "AXMenuItem" | "AXCheckBox"
    ) || n.actions.iter().any(|a| a == "press");
    if holds_text || !control || !blank(&n.title) || !blank(&n.desc) {
        return None;
    }
    let name = names_within(snap, n.id, false)
        .into_iter()
        .find(|t| !blank(t))?;
    // A link or group may only mention a word; a button's text is its name.
    is_risky_text(&name, role != "AXButton").then_some(name)
}

/// Judged unredacted even while a password field has focus: only the lexicon word ever leaves the risk rules.
pub(super) fn facts_of(snap: &Snapshot, id: Option<NodeId>) -> Option<NodeFacts> {
    let n = snap.nodes.get(id?.0 as usize)?;
    let risky = super::serialize::value_as_name(n, false)
        .filter(|v| n.role == "AXStaticText" && is_risky_text(v, in_row(snap, n)));
    let title = match risky {
        Some(shown) => shown.to_string(),
        None => risky_inner_text(snap, n).unwrap_or_else(|| n.title.clone()),
    };
    Some(NodeFacts {
        role: n.role.clone(),
        subrole: n.subrole.clone(),
        title,
        desc: n.desc.clone(),
    })
}
