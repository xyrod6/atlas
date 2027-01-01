//! Runtime core: the functional core of Atlas. `Runtime::step(input, now_ms)` is a pure
//! state machine: it owns no thread, no socket, no OS handle and reads no clock. The imperative
//! shell (`executor.rs`) feeds it `Input`s (voice events, typed commands, observer events, takeover
//! input, snapshot results, delivery results, confirm answers) and carries out the `Effect`s it
//! returns. The OS is reached only through effects: `TakeSnapshot` (the `Desktop` seam) and
//! `Perform` (the `ActOs`/`actuate` seam); the planner through `PlannerPort`.
//!
//! The tests in `runtime_tests.rs` are the spec; the rules below are the decisions they pin.
//!
//! # Shared state with the executor
//! `Runtime::new(cfg, epoch, kill, takeover)` takes the `Arc<EpochCell>`, the kill `Arc<AtomicBool>`
//! the executor reads before every OS call, and the `Arc<TakeoverCell>` the input tap publishes. The
//! runtime bumps the epoch itself (below). At the start of every `step` it takes in what the other
//! threads changed (`sync_shared`):
//! - `epoch.current()` differs from the epoch it last set: somebody else bumped it (the voice thread
//!   bumps on arrival of a final that is a new command, `final_is_a_command`). The turn, the planner
//!   and an in-flight perform are void. A pending confirmation is NOT (below).
//! - the kill flag is raised (the executor's shutdown, or anything else): handled exactly like
//!   an Esc-Esc from the cell. The flag stays set until `Input::Reset`. A kill the runtime made itself
//!   is not news the second time.
//! - the takeover cell (below).
//!
//! This closes the check-to-perform window: a `Perform` is only emitted after the runtime has
//! compared the turn's epoch with `epoch.current()` in the same `step`; `Perform.epoch` is
//! `epoch.current()` at that moment, and the executor re-checks it atomically before the OS call.
//!
//! # Snapshot requests
//! Each `TakeSnapshot` carries `req`: 1, 2, 3, ... strictly increasing, never 0. `Input::Snapshot{req,
//! ..}` is accepted only if `req` is the latest request, and no perform, pause or resume happened since
//! it was issued (those forget the outstanding request: the read began before the screen changed under
//! it). Any other answer is dropped without a trace; an accepted one is consumed. A snapshot with id 0
//! ("no snapshot": the desktop never hands it out) counts as a failed read (`snapshot_failed`).
//! `Perform.snap` is the id of the snapshot the target node id belongs to.
//!
//! # Turn lifecycle (local path)
//! 1. An utterance is `Voice(Final{text})`, `Text(text)` (both trimmed; empty is ignored with no
//!    effect) or `Input::Action{..}` (an already-resolved action: planner lines, `desk_*` tools).
//!    Each emits a `Ui(Transcript)` (stage `Final`, `Typed`; `Action` none). `Voice(Partial)` emits
//!    `Transcript{stage: Partial, text: committed + tentative}` and, but for an early open and a clause, nothing else.
//!    `parse_utterance` decides first: `Control(Yes)` and `Control(No)` are handled without a new
//!    turn (below); `Control(Stop|Wait)` act as `Input::Stop`; everything else starts a new turn.
//!    `Input::Action{action, snap, anchor, epoch}`: an `epoch` other than `epoch.current()`
//!    drops the action with no effect at all. Otherwise it is NOT a new utterance: no bump (so a
//!    planner line does not cancel its own planner), no effect on a pending confirmation. Its target
//!    (a node id of the producer's snapshot `snap`) is re-located on the snapshot the runtime acts on:
//!    exactly one node whose anchor matches `anchor` (`anchor_matches`); zero or several, or a target
//!    without an anchor, is `stale_target`.
//! 2. A new command (a typed text, a final that is not yes/no/stop) voids every pending confirmation
//!    (each gets a `NotDelivered` receipt reason `cancelled` and `ConfirmClosed{Cancelled}`), bumps
//!    the epoch (voids an in-flight turn), emits `CancelPlanner` when a planner turn is active, and sets
//!    state `Thinking`. A voice `Final` bumps like `Text` (the voice thread may have bumped already;
//!    the runtime bumps again, which is harmless).
//! 3. The target app (`Input::Frontmost` may never be sent, which is the normal case when the
//!    app in front was there before Atlas started): the probe (`set_frontmost_probe`) is asked on every way
//!    into a turn (the start of a command, a `speech_start`, a resume, a replan), whether or not an app
//!    is known, because the tracker hears only activations. An approved action is never re-targeted: it
//!    is snapshotted in the app it was asked in. Still none: "open/launch/switch to <app>" (the
//!    user's words, `Work::Say` only) is performed with no snapshot (`Perform.snap` = `SnapshotId(0)`,
//!    `OpenApp`, safe-class, a receipt like any act); anything else gets no `TakeSnapshot` and a
//!    `Receipt` `NotDelivered` reason `no_target_app`. An `OpenApp` the grammar resolves on a snapshot
//!    is performed without classification too (launching is safe whatever app is in front). Neither starts an app
//!    that the user has denied (`blocked_denied_app`). Otherwise a snapshot at least as new as the last
//!    unexpected change and at most 2000 ms old (`Freshness::may_act`), e.g. the one prefetched at
//!    `speech_start`, is used at once; else `TakeSnapshot{app: frontmost}`.
//! 4. On a usable snapshot, in this order:
//!    - `Snapshot(Err(NoPermission))`: `Receipt` `NotDelivered` reason `no_permission`, state
//!      `NeedsPermission`; `Err(Failed)`: reason `snapshot_failed`. No perform either way.
//!    - Freshness: not fresh -> another `TakeSnapshot`; at most 2 re-takes per turn, then a
//!      `NotDelivered` receipt reason `not_fresh`. `SelectedText` events and events of other pids
//!      never make a snapshot stale (see `epoch.rs`).
//!    - The turn's epoch must equal `epoch.current()`, the kill flag must be clear and takeover must
//!      allow acting, else no `Perform` (an epoch mismatch ends the turn with a `NotDelivered` receipt
//!      reason `interrupted`, a pause parks it).
//!    - Resolve with `resolver::resolve_utterance`: `Local(a)` continues; `Ambiguous` emits
//!      `Ui(NotUnderstood{text, ambiguous})` and state `Idle`; `NoMatch` (the grammar parsed it but
//!      the element table has no such element) goes to the planner like `NeedsPlanner`, which has the
//!      screenshot;
//!      `NeedsPlanner` emits `StartPlanner(PlannerRequest{msg: the utterance, model: Haiku, epoch,
//!      snapshot})` and state `Thinking`; the planner turn is "active" until `Input::PlannerDone`,
//!      `CancelPlanner` or a new turn. `PlannerDone{epoch}` ends the turn only when `epoch` is the
//!      active planner's: a done from a cancelled or replaced planner is ignored. A one-word
//!      `NeedsPlanner` utterance never reaches the planner: it is `NoMatch` ("Didn't catch that").
//!    - Binding: a `TypeText` with `target: None` gets `target = snapshot.focus` (the live
//!      focused element). No focus node: `NotDelivered` receipt reason `no_focus` unless the
//!      snapshot says `secure_focus` (then it is blocked, below). The `Perform` carries the bound
//!      target and `anchor: Some(actuate::anchor_of(snapshot, target))`. An `Action::Key` with
//!      `target: None` is bound the same way (so the act-time focus check has a target to enforce);
//!      with nothing focused it stays unbound.
//!    - A snapshot with `secure_focus == true` blocks every `TypeText`/`SetValue` (target given or
//!      not): the secure field is never typed into.
//!    - `action.pid != snapshot.app.pid` or `bundle_id` mismatch: `NotDelivered` reason `stale_target`.
//!    - Classify with `safety::classify` and the runtime's own `AppPolicy` (`own_pid` from config).
//!      Target facts come from the snapshot node of `target`; for `Action::Key` they come from the
//!      LIVE focused element (`snapshot.focus`), whatever `target` says; no focus means no facts.
//!      `runtime/gate.rs` (`weigh`) goes round it: a key that presses a control is judged like the click on it, and
//!      a return that sends, a command, an address with data and a program from an unusual folder ask unless the
//!      person's words (`Gate::said`: the final transcript of the request and of the answers and follow-ups to it)
//!      want them.
//!      `Block(r)`: `NotDelivered` receipt reason `blocked_own_process`, `blocked_denied_app`,
//!      `blocked_path` or `blocked_secure_field`; nothing is asked. Before all that, anything that would answer a
//!      question of macOS about a permission or a password ends the task: `blocked_macos_question`, said aloud.
//!      `Confirm(r)`: park in the `ConfirmBook` and emit `AskConfirm(ConfirmRequest)` (ttl
//!      `CONFIRM_TTL_MS`), state `Confirming`. If the book is full: `NotDelivered` reason
//!      `too_many_pending`.
//!      `Safe`: emit `Perform{action_id, action, anchor, epoch, snap}` (ids start at 1, strictly
//!      increasing, never reused, shared with receipts of actions that were never performed), state
//!      `Acting`. One Perform is in flight at a time: another one that comes up meanwhile is not
//!      emitted; it ends as a `NotDelivered` receipt reason `interrupted` and the state settles.
//! 5. `Delivered{action_id, result}` for the in-flight Perform of the current epoch emits
//!    `Ui(Receipt{action_id, epoch, disposition, retry_safe, reason, ms})` with
//!    `(disposition, retry_safe) = action::receipt(result.delivery, result.verify)`, `ms` = now at
//!    delivery minus now at the Perform (saturating, u32), and state `Idle` (or what the UI shows
//!    otherwise: the sheet, a planner still working, an `Acting` for another perform). A `NotDelivered`
//!    receipt always has `reason: Some(..)`. The runtime never performs an action again after
//!    `DeliveredUnverified` (`Sent`/`SentUncertain` without evidence): the receipt is terminal.
//!    The delivery also marks `last_self_action_ms` for event attribution (`Attribution`).
//!    A Perform that was VOIDED (a new command, a stop, a pause, a kill, an epoch bump) may still
//!    have landed, so its late `Delivered` is reported once as a receipt with the actuation's own
//!    disposition, `retry_safe: false`, the Perform's epoch and timing, and reason `"interrupted"`
//!    (whatever the disposition). It emits no state event (it must not pull the UI out of a pause or
//!    away from the newer turn) and is never retried. An unknown id, a second delivery of the same
//!    id, or a delivery with nothing in flight emits NOTHING.
//! 6. `Desk(ev)` feeds `Freshness::on_event` with `Attribution{target_pid: pid of the newest
//!    snapshot's app (else frontmost), last_self_action_ms}`; no effect.
//!
//! # Confirmations
//! - A pending confirmation SURVIVES a `speech_start` and every epoch bump made by the voice
//!   thread: the user may be answering it. It is voided only by what the final turns out to be (a new
//!   command: see turn lifecycle 2), by `Stop` / a spoken "stop" or "never mind", by a new typed
//!   command, by a kill, or by its timeout. `Perform.epoch` of an approval is the epoch current at
//!   the approval, not the one the sheet was asked in.
//! - The same holds for an approval already given but not yet performed (it waits for its snapshot
//!   or for the resume, `Work::Approved`): a `speech_start` or any epoch bump made by the voice thread
//!   leaves it alone. It ends only by a perform, or loudly by `void_all` (a new command, a stop, a
//!   kill) and by a planner `Action` taking its place: `NotDelivered` reason `cancelled`. It is never
//!   dropped without a receipt.
//! - Confirmation is by voice, by a key or by the buttons of the sheet. A SPOKEN yes counts only where the probe of
//!   `set_spoken_yes_probe` says so (Atlas listens while the shortcut is held); elsewhere a voice from a loudspeaker
//!   could say it: the sheet stays, and Atlas says how to answer. A spoken no always counts.
//!   Nor does one whose speech began before the question was there. A "yes" (`Control(Yes)`: yes, yeah, yep, go ahead, do it), an affirmation ("yeah, go ahead",
//!   "ok", "sure", "please do it") or "<verb> it" ("send it", "post it", "delete it": only while something is
//!   pending) approves the ONE pending confirmation exactly as `Confirm{Once}` does (below). With two
//!   pending it approves neither (a guess), and with nothing pending it does nothing at all (no epoch
//!   bump, no receipt, only the UI goes back from `Listening`). `Control(No)` (no, nope, no thanks,
//!   don't, do not) denies the pending confirmation (receipt `NotDelivered` reason `denied`,
//!   `ConfirmClosed{Denied}`); stop, cancel and never mind void it (`cancelled`); with nothing pending
//!   they do nothing. Any OTHER utterance voids the pending confirmation (`ConfirmClosed{Cancelled}`,
//!   receipt `cancelled`) and runs as a new command: it is denied, never approved, and the new command is
//!   classified from scratch (so a risky one asks again).
//! - `Confirm{req, answer}`: unknown id (also one handed out by another runtime: ids carry a random
//!   per-instance prefix), expired, voided (a new command, a stop, a kill) or already answered
//!   emits NOTHING. `Deny`: receipt `NotDelivered` reason `denied` and `ConfirmClosed{Denied}`.
//!   `Once` emits `ConfirmClosed{Approved}`, then:
//!   - the approved action is NOT classified again; it is re-bound to a snapshot at least as new as
//!     the last unexpected change and at most 2000 ms old: if the one it was asked on is still that
//!     fresh it is `Perform`ed at once, else `TakeSnapshot` first and, on the new snapshot, the
//!     action is found again (the utterance re-resolved, or the producer's action re-located by its
//!     anchor) and performed only if it is the same action kind on an element whose anchor matches
//!     the one asked about (`anchor_matches`: identical labels are told apart by their place;
//!     the target may have a new `NodeId`). Otherwise `NotDelivered` reason `stale_target`, nothing
//!     performed. While takeover is paused the approval waits and the re-snapshot happens at resume.
//!     A click on a name that no snapshot holds (`resolver::add_name`) is never performed at once:
//!     `ReadPoint` goes before the `TakeSnapshot`, and only the same name read again there counts.
//! - `Tick`: every confirmation whose time ran out is denied: receipt `NotDelivered` reason
//!   `confirm_timeout` and `ConfirmClosed{Expired}`; the book's `now >= expires_at_ms` rule.
//! - A pause does NOT void a pending confirmation (the user's mouse must reach the sheet).
//! - The sheet's text is untrusted UI text: `summary` and `app` are one line, control characters become
//!   spaces, characters that nobody sees (`hidden.rs`) are written as `\uXXXX`. A quoted name is cut at 60 source
//!   characters; a message, a command and an address that are asked about are whole.
//! - `set_policy(policy)` replaces the book for the next classification (Settings); a pending
//!   confirmation is untouched.
//! - `is_pending(id, now)` is what `atlas_confirm_respond` returns.
//!
//! # Voice events
//! - `SpeechStart` cancels nothing: the final decides. It notes when the utterance began;
//!   unless a task is thinking or acting, and unless killed or paused, it shows `Listening`
//!   and prefetches `TakeSnapshot{app: frontmost}` when a frontmost app is known.
//! - A voice `Final` that is empty or only fillers ("uh", "hmm") changes nothing: a cough or an "uhm"
//!   during a task leaves the task alone. Any other final is handled as an utterance, except that the
//!   rest of a sentence joins its first half: when the previous voice command's final came at most
//!   `CONTINUE_MS` before this utterance's `SpeechStart`, no other command began since, and the new
//!   words are no command of their own (the grammar does not parse them alone), the two are one command ("write a mail to Anna" + "about the meeting"), cancelling the first half's task. If
//!   the first half already performed an action, the planner gets the new words with the first half
//!   named as already done, so nothing runs twice.
//! - An app named first is opened before the sentence is over ("open my notes and ..."): `runtime/early.rs`. Other
//!   harmless parts of a sentence are done while the next one is spoken: `runtime/clauses.rs`.
//! - `End` while `Listening` -> state `Idle` (or `Confirming` when a sheet is up). While a turn is in
//!   progress it changes nothing.
//! - `Hello` and `Error` change nothing.
//! - `VoiceStatus(s)` emits `Ui(State{voice: ..})`: Disconnected -> Absent, Connected -> Connected.
//!
//! # Takeover (the machine runs in the tap callback, not here)
//! The runtime never sees raw `UserInput`. It consumes `Input::Takeover(Signal)` (rare transitions:
//! Pause, Resume, Kill), `Input::KeyboardBlind(bool)` and reads the shared `TakeoverCell`. The cell is
//! authoritative: at the start of EVERY `step` the runtime compares it with its own view and, when
//! a signal was lost, handles the difference exactly as if the signal had arrived first (cell
//! `killed` -> Kill; `paused` or `keyboard_blind` newly true -> Pause; both false again -> Resume).
//! A signal is only a wake-up: after the cell has been folded in, `Input::Takeover(_)` does
//! nothing more. A stale signal the cell does not confirm (a Pause the cell already resumed from, a
//! Kill it never saw) is ignored: no epoch bump, no parking, no kill flag. A signal that matches what
//! the cell already shows is a no-op, so a signal followed by the same cell state never handles a
//! transition twice. There is no idle timer in the runtime: Resume is whenever the cell says active
//! again (the slice loop ticks the `Takeover` machine and publishes it). An OS tap-disable notice
//! counts as a pause in the tap itself (`tap.rs`), so it reaches the runtime through the cell.
//! - `Pause` (user took over): bump the epoch (an in-flight Perform is void: its late `Delivered` is
//!   reported as "interrupted"),
//!   `CancelPlanner` when a planner turn is active, state `Paused`. A local turn that has not been
//!   performed yet (waiting for a snapshot, or the newest utterance) is PARKED, not dropped. No
//!   `TakeSnapshot`, `Perform`, `AskConfirm` or `StartPlanner` is emitted while paused, and a new
//!   utterance while paused is parked in place of the older one.
//! - `Resume`: the parked turn (or approved action) restarts from the snapshot stage with a NEW
//!   `TakeSnapshot` (never the stored one); with nothing parked, state `Idle`. Not while the cell
//!   still says `paused`, `killed` or `keyboard_blind`: a user Resume during Secure Event Input
//!   changes nothing until the blind ends.
//! - `KeyboardBlind(true)` (or the cell's `keyboard_blind`): a pause for every purpose above (epoch
//!   bump, parking, nothing acts), with state `Paused` and the UI reason
//!   `KEYBOARD_BLIND_REASON` = "kill switch unavailable: secure input active" in
//!   `UiEvent::State.reason` (every other state event has `reason: None`). It has no idle timer:
//!   `KeyboardBlind(false)` resumes at once (if the user is not paused too).
//! - `Kill` (Esc, Esc in the cell, or the shared kill flag raised from outside): set the kill
//!   flag, bump the epoch, ALWAYS emit `CancelPlanner`, void every pending confirmation (cancelled
//!   receipts) and the parked turn, state `Killed`. An in-flight Perform's late `Delivered` is
//!   reported as "interrupted". Absorbing: until
//!   `Input::Reset` nothing but transcript/status UI events is emitted (no `TakeSnapshot`,
//!   `Perform`, `AskConfirm`, `StartPlanner`), no Resume. `Reset` clears the kill flag, calls
//!   `TakeoverCell::reset`, state `Idle`.
//! - `Input::Stop` (the `atlas_stop` command; a spoken stop): bump the epoch, `CancelPlanner`
//!   when a planner turn is active, void the turn and every pending confirmation, state `Idle`. It
//!   is not absorbing.
//!
//! # Planner loop
//! A task is one `StartPlanner` with `turn.index` 0 and the replans after it. While a planner is
//! active the runtime keeps a note per command of the current turn (what it did and how it ended:
//! `Press "Reply" -> delivered_verified`, or `-> not_delivered (stale_target)`; the newest
//! `MAX_NOTES`).
//! - `Input::PlannerReplan{epoch}` (the port: its turn ended with lines run, no `done`) takes a fresh
//!   snapshot of the frontmost app (usable one or `TakeSnapshot`) and emits `StartPlanner` for the
//!   same task: same epoch and `msg`, `turn.index` + 1, `turn.last_turn` = one line per earlier turn
//!   of the task (`turn k: <its notes>`, at most `HISTORY_LINE_MAX` characters each, the newest
//!   `MAX_HISTORY`, oldest first) followed by the notes of the turn just ended (handed over once).
//!   Ignored unless the planner is active, `epoch` is its epoch and the epoch is current.
//! - `Input::PlannerSaidDone{epoch, summary}` (the port: the planner wrote `done`) is taken once
//!   nothing of the turn is in flight, by `planner_clean` (every command of the turn was delivered and
//!   verified, so far; a turn with no commands is clean). Clean: the task ends and the runtime says
//!   "Done" (or the summary) once. After a turn with commands the screen is read first (`Work::EndCheck`), and
//!   the planner sees it once more when something there speaks against the end (`ending`), or when the reading
//!   fails twice; where it must not be asked again (`ask_if_done`), the task ends with "please check".
//!   Not clean: nothing is said, the task replans with a
//!   `done not taken: <command> was not verified; ...` note. Two such turns in a row with the same
//!   commands end the task instead with the error "I couldn't confirm it worked" (the turn cap
//!   still applies to every task). When all of it went out and was only not verified, a planner that then just waits
//!   hears once that the screen stands still; if it does so again, that `done` counts ("please check").
//! - The app: a task works in the app it began in. It goes on in another that came to the front shortly after an action
//!   of Atlas (after an opening one it may take its time), or when the planner names it (`open`). Into one that came by
//!   itself it presses and types nothing (`other_app`), and every turn hears which app that is.
//! - The turn cap: a task ends with "I stopped after N steps" (N = turns run) instead of starting turn
//!   N + 1 once N reaches 25, unless one of its last 3 turns had a delivered action; such a
//!   task goes on, up to 80 turns.
//!   If no screen can be had (no app, a failed read, never fresh) the planner is cancelled and the
//!   task ends; a pause, stop or kill that comes first ends it too (`Work::Replan` is never started
//!   for a planner that is no longer active).
//! - A command of the planner that is refused or not delivered halts the turn: later `Input::Action`s
//!   of that epoch are dropped (noted as skipped) until the next `StartPlanner`. So does a `type`
//!   that came back `SentUncertain` (part of the text may be in the field).
//! - A command that needs a human answer (`ask`) cancels the planner: the sheet is the end of
//!   the plan, and lines of it that are still queued do not run. Once the approved action was delivered the
//!   task goes on with a new planner turn (`Work::Resume`), which knows what was done; so it does after an
//!   answered question, after "continue", and once in a task after an approved action that could not be done
//!   (`another_way`).
//!
//! # UI events
//! `UiEvent` is what the windows consume; `to_json` is its wire form and `channel` the suffix
//! of the Tauri event name `atlas://<channel>`. See the table at `UiEvent`.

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

/// Snapshots re-taken for one turn when the screen keeps changing under it.
const MAX_RETAKES: u8 = 2;
/// Longest label or typed text quoted in a confirmation summary.
const SUMMARY_CLIP: usize = 60;

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Atlas' own pid: never driven.
    pub own_pid: i32,
    /// The app allow/deny book as loaded from `<app_data>/atlas-apps.json`.
    pub policy: AppPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlannerModel {
    Haiku,
    Sonnet,
}

/// How the note begins that an "open X" request takes along when no app is called X.
pub const NO_SUCH_APP: &str = "no installed app is named";

/// How the note begins that a request takes along whose app was opened while the user was still speaking, and is
/// in front.
pub const OPENED_EARLY: &str = "already done while the user was still speaking:";

/// `Perform.snap` of an app opened while the user is still speaking: no snapshot, like `SnapshotId(0)`, and the
/// desk does not wait for the app to come to the front, because the loop has the user to listen to.
pub const OPEN_EARLY: SnapshotId = SnapshotId(u32::MAX);

/// Where a request sits in its task: turn 0 starts a task, later turns are replans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnInfo {
    /// 0 for the first turn of a task; each replan adds one.
    pub index: u32,
    /// What happened to the previous turn's lines, oldest first (receipts and refusals).
    pub last_turn: Vec<String>,
    /// The user touched the mouse or keyboard since the planner's last commands. Always false today:
    /// a takeover cancels the planner's task, so no turn follows one.
    pub user_interacted: bool,
    /// The session memory: one line per earlier task of this run, oldest first, on EVERY turn
    /// of a task. The runtime owns it; the port only renders it.
    pub memory: Vec<String>,
    /// A first turn that carries on an earlier task (after a takeover or an answered confirmation): what
    /// that task remembered still holds.
    pub continued: bool,
    /// A command of the last turn was refused or not delivered, so the lines after it did not run.
    pub halted: bool,
    /// A command of the last turn was not seen to work (`halted` included): a `done` written before that
    /// was known is not to be taken.
    pub unverified: bool,
    /// What was said since the last turn while the microphone was open to the room: a wish about the task, or words to
    /// somebody else. The port says which (`Input::PlannerHeard`).
    pub meanwhile: Vec<String>,
    /// The planner said `done` and is asked whether the result is on the screen (`Runtime::ask_if_done`).
    pub asked_if_done: bool,
    /// When the small model says in this turn that all is done, the planner looks first (`Input::PlannerChecks`). Not
    /// while the user is speaking.
    pub check_end: bool,
    /// With `halted`: the commands of that turn that went out before the one that did not, `true` for each that was
    /// seen to work. `None`: a part of that one may have gone out.
    pub sent: Option<Vec<bool>>,
}

/// How a task the planner ended on its own ended: the port reports it right before the
/// `PlannerDone` of that task, so the runtime can remember it. Not sent for `done`: the runtime records
/// that itself, since only it knows whether it took the done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannerEnd {
    /// `answer` (the text) or only marks drawn (`None`).
    Answered(Option<String>),
    /// `fail`, a cap, a usage limit or a planner that could not run: the sentence the user read.
    Failed(String),
    /// `ask`: the question.
    Asked(String),
    /// `ignore`: the words were for someone else, nothing to remember.
    Ignored,
}

/// What the runtime hands to the planner (`plan::port` implements it).
#[derive(Clone, Debug, PartialEq)]
pub struct PlannerRequest {
    /// The utterance, trimmed, verbatim.
    pub msg: String,
    pub model: PlannerModel,
    pub epoch: Epoch,
    /// The fresh snapshot the decision was made on.
    pub snapshot: Snapshot,
    pub turn: TurnInfo,
}

/// The planner seam. The executor maps `Effect::StartPlanner` / `CancelPlanner` onto it.
pub trait PlannerPort: Send {
    fn start(&mut self, req: PlannerRequest);
    fn cancel(&mut self);
    /// The executor is about to read the screen of `app` (the prefetch at `speech_start`, a replan): a
    /// planner that sees the screen starts its screenshot now, off the caller's thread, so it is ready
    /// when the turn begins. Never blocks; the default does nothing.
    fn prefetch(&mut self, _app: &AppRef) {}
    /// Something while nothing may be read, done or planned because of the picture of the screen. `Some(true)`: macOS
    /// asks the person whether Atlas may take it, in front of the app; the picture may be there already.
    /// `Some(false)`: none has come back for long, and the one under way may still be asked about. The default waits
    /// for nothing.
    fn picture_waits(&self) -> Option<bool> {
        None
    }
    /// The executor's accessibility read of the screen took `ms` (for the planner's turn line).
    fn snapshot_took(&mut self, _ms: u64) {}
    /// The executor is done with one `Input::Action` (delivered, refused or dropped): a planner's `wait`
    /// counts from there. The default does nothing.
    fn action_handled(&mut self) {}
    /// The turn's plan stopped at a command that did not go through: none of its later commands runs. Told before
    /// `action_handled`. The default does nothing.
    fn turn_halted(&mut self) {}
    /// Whether what lies at a point now is called `name` (`Effect::ReadPoint`). Has a time limit; the default
    /// sees nothing.
    fn read_point(&mut self, _pid: i32, _x: f64, _y: f64, _name: &str) -> bool {
        false
    }
    /// The runtime took the `done` of the task of `epoch` (`Effect::PlannerDoneTaken`). The session
    /// memory is the runtime's now, so no planner needs it; the default does nothing.
    fn done_taken(&mut self, _epoch: Epoch) {}
    /// `req` is what `start` would get if the utterance ended as said (`Effect::Speculate`).
    /// A planner may warm a process for it; it must dispatch nothing and never block. The default does
    /// nothing.
    fn speculate(&mut self, _req: PlannerRequest) {}
    /// Whether `speculate` can do anything at all, as of now. The executor tells the runtime
    /// (`Input::SpeculationAvailable`) at launch and when the settings change. The default is no.
    fn speculates(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// Accessibility is not granted.
    NoPermission,
    /// The app is not looked at: `Runtime::off_limits` says why.
    OffLimits(&'static str),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Voice(SpeechEvent),
    Text(String),
    /// An action that is already resolved (planner lines): it goes through the
    /// same snapshot -> classify -> confirm -> perform path.
    ///
    /// `action.target` names a node of the snapshot `snap` (the producer's view of
    /// the screen); `anchor` is `anchor_of(that snapshot, target)` (`None` for an action without a
    /// target). The runtime re-locates the target in the snapshot it acts on (the one node whose own
    /// anchor satisfies `anchor_matches(anchor, ..)`) or refuses with `stale_target`. `epoch` is the
    /// epoch the producer worked in (a planner line: the `PlannerRequest.epoch`): an action from a
    /// stale epoch is dropped without any effect, and one from the current epoch is NOT a new turn
    /// (no bump, so it does not cancel its own planner and does not void a pending confirmation).
    Action {
        action: ResolvedAction,
        snap: SnapshotId,
        anchor: Option<Anchor>,
        epoch: Epoch,
    },
    Desk(DeskEvent),
    /// A takeover transition from the input tap's slice loop. Raw user input never
    /// reaches the runtime.
    Takeover(Signal),
    /// Secure Event Input switched on (`true`) or off (`false`): the tap cannot see the
    /// keyboard, so Esc-Esc cannot kill. Published to the cell by `set_keyboard_blind` too. (A
    /// `Signal::KeyboardBlind` variant would be equivalent but breaks the exhaustive match at
    /// `takeover_tests.rs:378`, which stays as it is.)
    KeyboardBlind(bool),
    /// The app in front, Atlas' own window included (its pid is `own_pid`).
    Frontmost(AppRef),
    /// The last app in front that is not Atlas: what a command is about while Atlas is the one in front. Silent: it
    /// changes no state and emits nothing; Atlas' own pid is ignored.
    BehindOwn(AppRef),
    /// The app with this pid is gone (it quit). If it is the behind app, it is forgotten (silently).
    BehindOwnGone {
        pid: i32,
    },
    VoiceStatus(VoiceState),
    /// The answer to the `ReadPoint` with the same `req`: `there` is false also when nothing may be read.
    PointRead {
        req: u64,
        there: bool,
    },
    /// The answer to the `TakeSnapshot` with the same `req`: only the answer to the
    /// latest request counts, and only if no resume or perform happened since it was issued.
    Snapshot {
        req: u64,
        result: Result<Snapshot, SnapshotError>,
    },
    /// A `when` line of the planner: steps for the moment when a control shows something (`runtime/trigger.rs`).
    Trigger {
        epoch: Epoch,
        trigger: Box<Trigger>,
    },
    /// The controls of `Runtime::looks` as they are now, in that order (`None`: no answer), and the window if that
    /// was asked for and read.
    Looked {
        controls: Vec<Option<Seen>>,
        tree: Option<Box<Snapshot>>,
    },
    /// What the field of this act shows now. Comes before its `Delivered`.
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
    /// The planner turn ended (done, failed or asked). `epoch` is the
    /// `PlannerRequest.epoch` of the planner that ended; the runtime ignores a done from a planner it
    /// no longer owns (cancelled, or a newer planner turn started since).
    PlannerDone {
        epoch: Epoch,
    },
    /// How the task of `epoch` ended, sent by the port right BEFORE its `PlannerDone` for every
    /// end the planner made itself except `done`. The runtime remembers the task (each task exactly once)
    /// only when `epoch` is the active planner's.
    PlannerEnded {
        epoch: Epoch,
        end: PlannerEnd,
    },
    /// The planner's turn ended without `done` after it ran some lines (or wrote bad ones): show
    /// it the screen as it is now. Queued behind the planner's own `Action`s, so every line has been
    /// performed (or refused) when it is handled. Ignored unless `epoch` is the active planner's.
    PlannerReplan {
        epoch: Epoch,
    },
    /// The turn that ended with the next `PlannerReplan` sent no command. `waited`: it was only a wait; else its lines
    /// were refused or were no commands, which the runtime does not hear otherwise.
    PlannerIdle {
        epoch: Epoch,
        waited: bool,
    },
    /// The words of `TurnInfo::meanwhile` were for Atlas, or they were not. Comes before the turn's commands.
    PlannerHeard {
        epoch: Epoch,
        for_atlas: bool,
    },
    /// `then click <what>` did not find its name in the menu that had just opened, which holds `holds`: a line of the
    /// task's history, for a later turn runs in a process that has not seen it. Both are screen text: never logged.
    PlannerMenu {
        epoch: Epoch,
        what: String,
        holds: String,
    },
    /// The small model says that all is done, and the planner looks at the screen before that counts. What it finds
    /// arrives like any turn of its own. Until then the task is as good as done: whatever ends the look, a user who
    /// speaks too, ends it as that.
    PlannerChecks {
        epoch: Epoch,
    },
    /// The same, but the look waits for a screen that is newer: one `PlannerReplan` brings it, and that is no other end.
    PlannerChecksNext {
        epoch: Epoch,
    },
    /// The port refused the planner's `done` itself, because it followed a line the port rejected,
    /// and asks for a replan: sent INSTEAD of `PlannerReplan` for such a turn. `lines` are
    /// the rejected lines. The runtime replans exactly as for `PlannerReplan`; a second one in a row
    /// with equal `lines` (no `PlannerReplan` between) ends the task like the loop guard of
    /// `resolve_done`.
    PlannerRefusedDone {
        epoch: Epoch,
        lines: Vec<String>,
    },
    /// The planner wrote the `done` command (and only that: fail, ask, answer, ignore, a cap and
    /// a planner error stay `PlannerDone`, which always ends the task). Queued behind the turn's own
    /// `Action`s, but their receipts may still be on their way. The task ends only when every command
    /// of the turn was delivered and verified; otherwise it replans exactly as after `PlannerReplan`,
    /// with a note that the done was not taken (see `Runtime::resolve_done`). `summary` is the text
    /// written after `done` (`None` for a bare or blank one); the runtime, not the port, announces the
    /// done ("Done" or the summary), once it took it.
    PlannerSaidDone {
        epoch: Epoch,
        summary: Option<String>,
    },
    /// The Atlas settings that change how voice is read. Silent: no effect, no state change.
    Settings {
        /// Voice commands count only when they start with the spoken name (see `Runtime::utterance`).
        name_required: bool,
    },
    /// Whether the planner can make use of a speculative start (the setting is on and the
    /// planner is `claude`); true until told otherwise. Silent. Without it no `Effect::Speculate` is
    /// emitted and the partial refreshes are never held back for a speculation.
    SpeculationAvailable(bool),
    Tick,
    Stop,
    /// Re-arm after a kill.
    Reset,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `req` identifies the request (1, 2, 3, ...: strictly increasing, never 0); the executor echoes
    /// it in `Input::Snapshot`.
    TakeSnapshot {
        app: AppRef,
        req: u64,
    },
    /// Is what lies at the global point (x, y) of the app `pid` still called `name`? Comes right before the
    /// `TakeSnapshot` with the same `req`, for an approved click on a name that no snapshot holds;
    /// `Input::PointRead` answers it.
    ReadPoint {
        pid: i32,
        x: f64,
        y: f64,
        name: String,
        req: u64,
    },
    /// `snap` is the snapshot the action's target node id belongs to (the executor acts through that
    /// snapshot's element table).
    Perform {
        action_id: u64,
        action: ResolvedAction,
        anchor: Option<Anchor>,
        epoch: Epoch,
        snap: SnapshotId,
    },
    AskConfirm(ConfirmRequest),
    StartPlanner(PlannerRequest),
    /// The request the planner would get if the final came now with these words. Only a hint
    /// to warm a planner process: nothing is dispatched until the final's `StartPlanner` adopts it.
    Speculate(PlannerRequest),
    CancelPlanner,
    /// The runtime took the planner's `done` for the task of `epoch` (the clean branch of
    /// `resolve_done`, nowhere else). The planner port learns from it that the done really ended the
    /// task, which is what lets it become session memory; no signal means an unknown outcome.
    PlannerDoneTaken {
        epoch: Epoch,
    },
    /// The planner's task is over: the menu its press of `node` (of the snapshot `snap`; `None`: of an entry of
    /// the menu bar) opened is closed if it is still open, or it would stay in the way of everything that comes next.
    CloseMenu {
        snap: SnapshotId,
        node: Option<NodeId>,
        epoch: Epoch,
    },
    Ui(UiEvent),
}

/// `UiEvent::State.reason` while Secure Event Input blinds the keyboard tap.
pub const KEYBOARD_BLIND_REASON: &str = "kill switch unavailable: secure input active";

/// How a parked confirmation can be re-resolved on a newer snapshot: the words, or the action that
/// was already resolved (its target already re-located on the snapshot it was asked on).
#[derive(Clone, Debug)]
enum Source {
    Say(String),
    Do(ResolvedAction),
}

/// A confirmation waiting in the book: everything needed to carry the approval out later.
#[derive(Clone, Debug)]
struct Pending {
    source: Source,
    /// The action as it was asked about, target bound.
    action: ResolvedAction,
    /// `anchor_of(snapshot it was asked on, action.target)`: the approval carries over only to the
    /// element that satisfies it.
    anchor: Option<Anchor>,
    /// `point_anchors` of the snapshot it was asked on.
    at_points: Vec<Option<Anchor>>,
    snap_id: SnapshotId,
    snap_taken_ms: u64,
    /// The app of the snapshot it was asked on: its name is the one the HUD shows for the approved act.
    app: AppRef,
    /// What the sheet said will happen (`describe`), for the session memory of the approved act.
    summary: String,
    /// The matched risk lemma of the sheet (`send`, `empty trash`, ...), for the spoken approval.
    detail: Option<String>,
    /// The risk code the sheet carried (`lexicon`, `key_combo`, ...).
    reason: &'static str,
    /// The speech that had begun when it was asked (`Runtime::speech_started`): no answer to it.
    heard: Option<(u64, u64)>,
    /// The user's own words of the task this confirmation belongs to (the planner task's, or the local
    /// command's; none for a desk tool), whatever happens to it later is remembered under them.
    user: Option<String>,
    /// The memory line the task already has ("asked to confirm ..."), which how it ends replaces.
    mem_slot: Option<LineId>,
    /// The planner task that wanted this action: it goes on once the approved action was delivered, or could
    /// not be done (`another_way`).
    carry: Option<Box<Carry>>,
}

/// A planner task that stopped before it was finished, with what a planner needs to go on with it.
#[derive(Clone, Debug)]
struct Carry {
    request: String,
    /// `Gate::said` of the task.
    said: Vec<String>,
    /// `turn k: ...` for every turn it had.
    history: Vec<String>,
    /// How many turns those were.
    turns: u32,
    /// It went on once already after an approved action that could not be done (`another_way`).
    approved_failed: bool,
}

/// A stopped task that starts again.
#[derive(Clone, Debug)]
struct Resumed {
    task: Carry,
    /// Why it stopped, for the planner's "last turn" section.
    note: String,
}

/// How `task` goes on after its approved action `what` was refused for `reason`: the planner may find another way,
/// which is vetted and asked about like anything else. It looks at the screen first: an app may answer a press that
/// worked with an error. `None`: the task ends; so it does the second time, or question, yes and failure could go
/// on for ever.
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

/// The question a planner task ended with, until the user's next words.
#[derive(Clone, Debug)]
struct Asked {
    task: Carry,
    question: String,
    at_ms: u64,
}

#[derive(Clone, Debug)]
enum Work {
    /// Words to resolve on the snapshot.
    Say(String),
    /// An action already resolved by a producer, with its anchor: re-located on the snapshot.
    Do {
        action: ResolvedAction,
        anchor: Option<Box<Anchor>>,
    },
    /// A trigger to be set.
    Watch(Box<Trigger>),
    /// Approved by the human; not classified again, re-bound to a fresh snapshot first.
    Approved(Box<Pending>),
    /// The planner's next turn, once there is a fresh snapshot to show it.
    Replan,
    /// The planner said `done`: the screen decides whether it is taken (`ending`).
    EndCheck,
    /// Words for the planner only, never the local grammar (the rest of a sentence whose first half
    /// already ran: the text names it, and the grammar could act on that).
    Plan(String),
    /// Words for the planner that begin with opening an app, which was done while they were spoken.
    AfterOpen { text: String, opened: OpenedEarly },
    /// Words for the planner only, with a note of what was done of their sentence while it was spoken.
    Noted { text: String, note: String },
    /// A stopped task goes on: "continue" after an interruption, an approved action that was
    /// delivered, an answered question.
    Resume(Box<Resumed>),
    /// A one-word follow-up ("again", "next", "continue", "try again"): a control on the screen with
    /// that name is pressed; only when there is none do the follow-up rules apply (`follow_up_work`).
    FollowUp(String),
}

/// A planner task the user interrupted by taking over after it had acted: "continue" starts its
/// request again.
#[derive(Clone, Debug)]
struct Interrupted {
    task: Carry,
    at_ms: u64,
}

/// A local (grammar) action in flight, waiting for its receipt to be remembered.
#[derive(Clone, Debug)]
struct LocalAct {
    id: u64,
    user: String,
    /// What it does (`describe`).
    label: String,
    /// The memory line its task already has, which the receipt replaces (an approved planner line).
    slot: Option<LineId>,
    /// The planner task that goes on when this was delivered, or could not be done (`another_way`).
    carry: Option<Box<Carry>>,
}

/// An ambiguous target is up as numbered badges and the next number the user says picks one.
#[derive(Clone, Debug)]
struct Choosing {
    /// What badge k + 1 does, and the element it stands on (found again on a screen read at the pick).
    picks: Vec<(ResolvedAction, Anchor)>,
    /// The badges go once a tick comes after this.
    until_ms: u64,
}

/// How long the badges wait for a number.
const CHOOSING_MS: u64 = 10_000;
/// Most candidates that are numbered; more is a screen too busy to name by number.
const MAX_BADGES: usize = 9;
const WHICH_ONE: &str = "Which one? Say the number.";

/// How long "continue" can still resume an interrupted task.
const INTERRUPTED_TTL_MS: u64 = 10 * 60 * 1000;
/// How long the user's next words can still answer the planner's question.
const ASKED_TTL_MS: u64 = 2 * 60 * 1000;

/// What the user hears when a takeover ended a task that had already acted.
const TOOK_OVER: &str = "I stopped because you took over. Say \"continue\" to carry on.";
/// The note a continued task starts with, in the planner's "last turn" section.
const CONTINUE_NOTE: &str = "the user interrupted this task by using the Mac; look at the screen and continue from where it is";

/// After a `done` that was not taken: the last screen the planner got, and whether it was told that it stands still.
#[derive(Debug, Default)]
struct Unseen {
    screen: Option<Snapshot>,
    told: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Still {
    /// The planner has to hear it.
    Once,
    /// It has, and waited again.
    Again,
}

/// The local turn that has not been performed yet. `awaiting` is false while it is parked.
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
    /// The `Action` variant that was performed (`Action::kind`), for the `[atlas-act]` log line.
    kind: &'static str,
}

/// An app that Atlas opened and that has not come to the front yet.
struct Coming {
    /// The command, and when it began.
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
    /// The epoch this runtime last set or accepted. A different `epoch.current()` means somebody
    /// else bumped it.
    known_epoch: Epoch,
    killed: bool,
    user_paused: bool,
    blind: bool,
    ui_state: UiState,
    voice: VoiceState,
    /// The app commands aim at: `front_seen`, or `behind` while Atlas is the one in front.
    frontmost: Option<AppRef>,
    /// The app in front as the desk last reported it, Atlas included.
    front_seen: Option<AppRef>,
    /// The last app in front that is not Atlas (`Input::BehindOwn`).
    behind: Option<AppRef>,
    /// Reads the app in front right now (the platform's answer). Asked on every way into a turn.
    probe: Option<FrontmostProbe>,
    trace: Trace,
    /// Whether a spoken app name is an installed app (`set_app_probe`); none: every name is tried.
    app_probe: Option<AppProbe>,
    /// Which app of this name may be opened while the user is still speaking (`set_early_open_probe`); unset: none.
    early_probe: Option<EarlyAppProbe>,
    early: Early,
    /// Whether clauses may run while the user is still speaking (`set_clause_probe`); unset: no.
    clause_probe: Option<ClauseProbe>,
    clauses: Clauses,
    /// How the newest task ended, as it was remembered; none since a clause was started.
    ended_as: Option<TaskOutcome>,
    /// The newest snapshot; `latest_used` once a turn decided on it (each snapshot informs one
    /// decision: our own action changes the screen, and after a stop nobody vouches for it).
    latest: Option<Snapshot>,
    latest_used: bool,
    freshness: Freshness,
    last_self_action_ms: Option<u64>,
    next_action_id: u64,
    book: ConfirmBook<Pending>,
    turn: Option<Turn>,
    inflight: Option<Inflight>,
    /// Performs that were voided while the executor still had them: their late `Delivered` is
    /// reported as "interrupted". Bounded; the oldest is forgotten first.
    voided: Vec<Inflight>,
    planner_active: bool,
    /// The `PlannerRequest.epoch` of the planner that is active.
    planner_epoch: Epoch,
    /// The planner task in progress: its utterance, the turns started, what happened to the
    /// lines of the current turn, and whether a line failed (the rest of the turn is dropped).
    planner_msg: String,
    planner_turn: u32,
    planner_notes: Vec<String>,
    /// The epoch of a planner task that ended by asking the user to confirm, or whose check was dropped: its later lines
    /// do not run.
    asked_epoch: Option<Epoch>,
    planner_halted: bool,
    /// The field that the command before this one was to fill (`vet::fills`), `None` when it was another command.
    planner_filling: Option<NodeId>,
    /// The small model has ended the task, and the planner only looks at it (`Input::PlannerChecks`).
    checking: bool,
    /// One replan comes before it does (`Input::PlannerChecksNext`).
    check_waits: bool,
    /// `TurnInfo::sent` of the current turn.
    planner_sent: Option<Vec<bool>>,
    /// Said while the task runs: what waits for the planner's next turn, and what its turn of now was given.
    asides: Vec<meanwhile::Aside>,
    asides_shown: Vec<meanwhile::Aside>,
    /// What text the planner types next replaces (`vet`), after its newest action. Gone with the task, a pause and
    /// a key that was not delivered.
    planner_types_over: Option<TypesOver>,
    /// Where the planner last clicked, until it does something other than type or press a key.
    planner_clicked: Option<(f64, f64)>,
    /// The text boxes on the screen its newest `type` was meant for, for the note when that is refused.
    planner_text_boxes: Vec<String>,
    /// The kind and reason of its newest refusal, and how many in a row were the same.
    planner_fails: Option<(&'static str, String, u32)>,
    /// `performed` when the planner task began: unchanged means it has not acted yet.
    planner_performed_at: u64,
    /// Which of the latest planner turns had a delivered action, one bit per turn (bit 0: the current
    /// one). The turn cap reads it: `performed` alone also counts performs that never arrived.
    planner_delivered: u32,
    /// Every command of the current planner turn was delivered and verified so far (a turn with
    /// no commands is clean). Reset at the start of each turn, never carried over.
    planner_clean: bool,
    /// Every command of the current planner turn proves what it did (`vet::proves_itself`); reset like
    /// `planner_clean`.
    planner_proven: bool,
    /// What they have shown so far.
    ending: Ending,
    /// The anchor that came with the action being vetted.
    brought: Option<Box<Anchor>>,
    /// The next turn is asked whether the result is there (`TurnInfo::asked_if_done`).
    planner_asked: bool,
    /// A press of this turn went out and changed nothing.
    planner_dead_press: bool,
    /// The control whose menu the last command of this turn opens, if it does, and the one whose menu the task
    /// opened last.
    menu_opening: Option<(SnapshotId, Option<NodeId>)>,
    planner_menu: Option<(SnapshotId, Option<NodeId>)>,
    /// A menu was a means of this task and not its result: something was done after one was opened, or it was
    /// opened when the planner was asked whether the result is there.
    planner_menu_used: bool,
    /// The commands of the turns of this task whose `done` was not taken before another look (`ask_if_done`).
    planner_looked: Vec<Vec<String>>,
    /// The planner said `done` and the turn's commands are not all settled yet.
    planner_done_pending: bool,
    /// The summary of that `done` (`None`: bare).
    planner_done_summary: Option<String>,
    /// The commands of the previous turn when its `done` was not taken; `None` when the previous turn
    /// had no such done. Two such turns in a row with the same commands end the task (the loop guard).
    planner_refused_done: Option<Vec<String>>,
    /// The app the planner task works in.
    planner_app: Option<AppRef>,
    /// How often `frontmost` has changed, and when it did last.
    front_changes: u64,
    front_since: u64,
    /// Any app that comes was brought by Atlas: after so many changes, until then.
    brings: (u64, u64),
    coming: Vec<Coming>,
    /// The app in front came while an opened one was awaited.
    front_awaited: bool,
    /// A `done` was not taken only because its commands could not be verified, and the planner has tried nothing since.
    planner_unseen: Option<Unseen>,
    /// The turn just ended was only a wait (`Input::PlannerIdle`).
    planner_waited: bool,
    /// The same guard for a `done` the PORT refused (`Input::PlannerRefusedDone`): the rejected lines
    /// of the previous turn when that turn ended so; `None` after any other kind of turn.
    planner_port_refused: Option<Vec<String>>,
    /// One compact line per finished turn of this task (`turn k: ...`), the newest `MAX_HISTORY`; the
    /// replan hands them over ahead of the last turn's own notes.
    planner_history: Vec<String>,
    /// The turns a continued task had before it stopped: its history lines count on from there.
    planner_earlier: u32,
    /// `Carry::approved_failed` of the task.
    planner_approved_failed: bool,
    /// The app the task's own words had opened before it began.
    planner_opened: Option<OpenedEarly>,
    /// The note the task began with (`Work::Noted`).
    planner_noted: Option<String>,
    /// What the line being vetted does, for its receipt note (the confirm sheet's own summary).
    what: Option<String>,
    /// The note text of each Perform in flight, by action id.
    /// (action id, what it was, does an uncertain delivery halt the turn: a `type` or a `spotlight`): the planner's lines in flight, for their notes.
    performing: Vec<(u64, String, bool)>,
    /// The triggers of the turn, and whether the step that is being vetted is the first one of a trigger.
    watch: Option<trigger::Watch>,
    at_once: bool,
    /// The act that is such a step.
    hurries: Option<u64>,
    /// What the field of an act showed after it, by action id (`Input::FieldShows`).
    field_shows: Option<(u64, String)>,
    /// (session, now) of the latest `SpeechStart`: when the utterance being heard began.
    speech_started: Option<(u64, u64)>,
    /// Snapshot refreshes the partials of the utterance being heard have asked for; starts over at its `SpeechStart`.
    speech_refreshes: u8,
    /// The latest voice command and when its final came, to join the rest of a sentence to it.
    last_spoken: Option<Spoken>,
    /// Counts what ends a command (a new one, a stop, a kill): a `Spoken` from another count is over.
    /// Not the epoch: the voice thread bumps that on the very final that may join.
    commands: u64,
    /// Performs emitted so far (a joined utterance must not repeat what the first half did).
    performed: u64,
    /// When the voice final of the utterance being resolved came, until a planner task starts from it
    /// (the `final→planner` log line). Reset by every utterance.
    final_at_ms: Option<u64>,
    /// The answer to the `ReadPoint` that belongs to the snapshot being waited for.
    point_read: bool,
    /// The number the next `TakeSnapshot` gets (never 0).
    next_req: u64,
    /// The only request whose answer is accepted; cleared by a perform, a pause and a resume.
    want_req: Option<u64>,
    /// A snapshot asked for in this step of an app that is not looked at: answered at the end of the step.
    unread: Option<(u64, &'static str)>,
    /// The `now_ms` of the step being handled (the pause and kill handlers have no clock argument).
    now_ms: u64,
    /// The tasks of this run. Holds the user's words: never logged.
    memory: SessionMemory,
    /// The user's words of the planner task under way, until it ends and is remembered.
    task_user: Option<String>,
    /// What the planner task under way has delivered so far (`describe` of each command).
    planner_did: Vec<String>,
    /// The planner task a takeover cut short, for "continue".
    interrupted: Option<Interrupted>,
    /// The planner's question the user has not answered yet.
    asked: Option<Asked>,
    /// The user's own words of the local turn being resolved, until it performs, refuses or goes to the
    /// planner: what the memory line of a local action starts with.
    local_user: Option<String>,
    /// With `local_user`: the memory line the approved confirmation's task already has.
    local_slot: Option<LineId>,
    /// With `local_user`: the task the approved action belongs to.
    local_carry: Option<Box<Carry>>,
    /// Local performs in flight (the newest `MAX_VOIDED`), remembered when their receipt comes.
    local_acts: Vec<LocalAct>,
    /// The generation counter the tap is told: bumped whenever another confirmation becomes the
    /// first live one, and the (id, generation) of the one that is.
    confirm_counter: u64,
    confirm_gen: Option<(String, u64)>,
    /// The numbered badges that are up, if any.
    choosing: Option<Choosing>,
    /// Voice commands need the spoken name (`Input::Settings`).
    name_required: bool,
    /// Speculations made for the utterance being heard; starts over at its `SpeechStart`.
    speculated: u8,
    /// Whether a speculation can happen at all (`Input::SpeculationAvailable`).
    speculation_available: bool,
    /// The words of the speculation made for the utterance being heard, while it still stands: the
    /// snapshot it was made on must stay as it is, so the partial refreshes wait. A partial that
    /// differs from these words ends that (the speculation is moot); the next `SpeechStart` too.
    speculated_text: Option<Vec<String>>,
}

/// What `Runtime::follow_up_work` decided for an utterance.
enum FollowUpWork {
    /// Not a follow-up (or "undo" with nothing to undo): the usual path.
    Not,
    /// Start this work.
    Work(Work),
    /// Already answered, nothing more to do.
    Answered,
}

/// A synchronous read of the app to drive (see `Runtime::set_frontmost_probe`).
pub type FrontmostProbe = Box<dyn FnMut() -> Option<AppRef> + Send>;

/// Whether a spoken name is an installed app (see `Runtime::set_app_probe`).
pub type AppProbe = Box<dyn Fn(&str) -> bool + Send>;

/// The installed app a spoken name means, and whether "the" stood before it (see `Runtime::set_early_open_probe`).
pub type EarlyAppProbe = Box<dyn Fn(&str, bool) -> Option<String> + Send>;

/// A voice command whose final came this long before the next utterance began, with nothing else in
/// between, gets that utterance as its continuation (a thinking pause cut the sentence in two). The
/// final comes ~1 s after the speech ended (the 0.8 s endpoint and the transcription), so this joins
/// pauses up to ~2 s: measured on real speech, nearly all pauses inside a sentence.
pub const CONTINUE_MS: u64 = 1_000;

/// A partial transcript re-prefetches the snapshot once the newest is older than this (the actable age is
/// 2000 ms, so the final that follows ~1 s later finds one younger than that). A speculation is made
/// only on a snapshot no older than this either.
const REFRESH_SNAPSHOT_MS: u64 = 1_200;
/// At most this many speculative starts per utterance.
const MAX_SPECULATIONS: u8 = 2;
/// At most this many of those refreshes per utterance.
const MAX_SPEECH_REFRESHES: u8 = 3;

/// A voice command, kept to join the rest of its sentence to it.
#[derive(Clone, Debug)]
struct Spoken {
    /// Without the parts of the sentence in `done`.
    text: String,
    /// What was said before it in the same sentence and is done.
    done: Vec<String>,
    final_at: u64,
    /// `Runtime::commands` when it began.
    command: u64,
    /// `performed` when it began.
    performed: u64,
    /// The app it began with, opened while it was spoken.
    opened: Option<OpenedEarly>,
}

/// Atlas' own quiet line under words that were said to someone else.
pub const NOT_FOR_ME: &str = "Atlas: (not for me)";

/// Whether a voice final starts a new command (and so ends the running one): the voice thread bumps
/// the epoch on such a final before forwarding it, so a long perform stops at once. Not an empty or
/// filler final, and not yes/no (the runtime handles those without a new epoch). A stop is no command, and the voice
/// thread bumps for it too (`says_stop`).
pub fn final_is_a_command(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !is_filler(text)
        && !is_address_only(text)
        && !matches!(parse_utterance(text), Some(Intent::Control(_)))
        && !is_affirmation(strip_address(text))
}

/// The user's stop, by button, typed or spoken.
pub fn is_stop(input: &Input) -> bool {
    let text = match input {
        Input::Stop => return true,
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

/// Only fillers and noise words: what a cough, a breath or an "uhm" transcribes to.
fn is_filler(text: &str) -> bool {
    const FILLERS: [&str; 14] = [
        "uh", "um", "uhm", "umm", "hmm", "hm", "mm", "mhm", "ah", "eh", "er", "erm", "oh", "huh",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .all(|w| FILLERS.contains(&w.to_lowercase().as_str()))
}

/// Most voided performs remembered for an "interrupted" receipt.
const MAX_VOIDED: usize = 16;
/// Receipt notes kept for the planner's next turn (the newest).
const MAX_NOTES: usize = 16;
/// What the planner's next typed text replaces.
#[derive(Clone, Debug)]
enum TypesOver {
    /// It selected all of this element (cmd+a).
    All(Anchor),
    /// It selected a part of the text there.
    Part(Spot),
    /// It went into the field there (`None`: whichever has the focus now): a one-line field selects its text then (an
    /// address bar, a form after tab). The actuator looks whether it did.
    Entered(Option<Spot>),
    /// It pressed return in Finder, or made a folder there, which opens the name of the file for a new one.
    RenameBox,
}

/// Where that text is.
#[derive(Clone, Debug)]
enum Spot {
    In(Anchor),
    At(f64, f64),
}

/// Between a request and the user's answer to the planner's question about it.
pub const ANSWER_MARK: &str = "\n(answer to your question) ";
/// A task that is not progressing runs planner turns 0..MAX_PLANNER_TURNS; the replan after the last
/// one ends it.
pub(crate) const MAX_PLANNER_TURNS: u32 = 25;
/// The cap of a task that is progressing (`PROGRESS_TURNS`): a game is played one turn at a time.
const MAX_PLANNER_TURNS_PROGRESS: u32 = 80;
/// A `done` that nobody has seen the effect of is questioned this often in a task (`Runtime::may_ask_if_done`).
const MAX_DONE_LOOKS: usize = 2;
/// Two equal screens at least this far apart (ms), with a planner that only waited in between, stand still.
const STILL_MS: u64 = 1_500;
/// An app that comes to the front this soon (ms) after an action of Atlas was brought by it, and after an opening one
/// this soon: a big app takes its time to start.
const BRINGS_MS: u64 = 10_000;
const OPENS_MS: u64 = 60_000;
/// The same command refused for the same reason this often in a row ends the task.
const MAX_SAME_FAILURES: u32 = 4;
/// Progressing: one of this many latest turns had a delivered action (the others may wait or look).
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
                // A line from a planner (or tool call) of a stale epoch is gone without a trace.
                if epoch == self.epoch.current() {
                    let fills = vet::fills(&action);
                    let apart = fills.is_some()
                        && self.planner_filling.is_some()
                        && fills != self.planner_filling;
                    self.checking = false;
                    if self.asked_epoch == Some(epoch) {
                        // Queued behind the line that asked the user: the plan ended there.
                    } else if self.planner_active
                        && epoch == self.planner_epoch
                        && self.planner_halted
                        && !apart
                    {
                        // An earlier line of this turn failed; the plan no longer fits the screen. Only a field of a
                        // form that could not be filled leaves the others to be filled.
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
                    // The same menu again: the newest name says as much.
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
                    // A turn without a done in it: refused dones are no longer consecutive.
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
                    // No done reached the runtime this turn, so its own guard starts over.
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
                    // Resolved below, once nothing of this turn is in flight any more.
                    self.planner_port_refused = None;
                    self.planner_done_pending = true;
                    self.planner_done_summary = summary;
                }
            }
            Input::Desk(ev) => self.on_desk(&ev),
            // A signal is only a wake-up. `sync_shared` above already folded in the cell, which is
            // authoritative; a signal the cell does not confirm (a pause that is over, a kill it never
            // saw) is stale and must not void anything.
            Input::Takeover(_) => {}
            Input::KeyboardBlind(on) => {
                // Only the safe direction is taken from the message; the end of the blindness
                // comes from the cell (`sync_shared`).
                if on {
                    self.set_pause_flags(self.user_paused, true, &mut fx);
                }
            }
            Input::Frontmost(app) => {
                let before = self.target_app();
                self.front_seen = Some(app);
                self.retarget();
                // The user is told where Atlas will act as soon as that changes.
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
                // A done from a planner that was cancelled or replaced says nothing about the current one.
                if self.planner_active && epoch == self.planner_epoch {
                    self.planner_active = false;
                    // No end was reported for it (see `PlannerEnded`): nothing to remember.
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
            Input::Reset => self.on_reset(&mut fx),
        }
        self.go_on_watching(now_ms, &mut fx);
        self.resolve_done(now_ms, &mut fx);
        if let Some((req, why)) = self.unread.take() {
            self.on_snapshot(req, Err(SnapshotError::OffLimits(why)), now_ms, &mut fx);
        }
        self.run_asides(now_ms, &mut fx);
        self.epoch.set_goes_on(self.task_goes_on());
        // What the input tap needs to know to tell a takeover from the user simply being at the machine.
        self.cell.set_idle(!self.is_busy());
        // And which confirmation a Return / Esc would answer.
        let generation = self.current_confirm_gen(now_ms);
        self.cell.set_confirm_generation(generation);
        fx
    }

    /// The generation of the first live confirmation, `None` when there is none or the runtime is
    /// killed. It changes whenever another confirmation becomes the first (a new ask, or the first one
    /// answered or run out with another behind it) and never while the same one stays up. Worked out
    /// fresh from the book each time it is asked, so a key meant for a confirmation that has just run
    /// out is told apart from one for the next, even before the expiry has been collected.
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

    // ---- session memory

    /// The planner task under way ends as `outcome`: it becomes a line of the memory, once (the task is
    /// then no longer open, so a later end of the same task adds nothing). `last` is the final thing it
    /// did or said, after the commands it delivered. The line's id, for a task that may be told again.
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

    /// A task of the user's that ended without anything being performed under its words (a refusal, a
    /// confirmation that was not given): one line, `did` says why. `slot` is the line it already had.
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

    /// A confirmation that was denied or ran out: its task is remembered as not done.
    fn remember_unconfirmed(&mut self, p: &Pending) {
        if let Some(user) = &p.user {
            let did = vec![format!("not confirmed: {}", p.summary)];
            self.remember_task(user, did, TaskOutcome::Failed, p.mem_slot);
        }
    }

    /// The port reports how the planner ended the active task on its own.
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
                self.task_user = None;
                self.planner_did.clear();
            }
        }
    }

    /// The planner task under way as another planner can carry it on.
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

    /// The planner's question the user's words `text` answer: the one it ended with a moment ago. Words
    /// that are a command of their own are no answer.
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

    /// The planner task just ended on its own: the HUD leaves Thinking / Acting unless something of
    /// the runtime's own is still going, and a menu the task opened does not stay open
    /// (but see `keep_the_menu_asked_for`).
    fn settle_after_planner(&mut self, fx: &mut Vec<Effect>) {
        let idle_acting = self.ui_state == UiState::Acting && self.inflight.is_none();
        if (self.ui_state == UiState::Thinking || idle_acting) && self.turn.is_none() {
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

    /// A `done` of the planner is taken once nothing of its turn is waiting (no turn for a
    /// snapshot, no perform at the executor). A clean turn ends the task, and only now is "Done" (or the
    /// planner's summary) said. An unclean one replans, with a note telling the planner why the done was
    /// not taken. Loop guard (the turn cap still applies): a second turn in a row whose done is not taken and whose
    /// commands are the same as the first's ends the task as a failure, so a planner that insists on
    /// repeating one unverifiable command cannot loop.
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
                // Everything went out and nothing could be observed: not a failure the user must redo by
                // hand. The done is accepted, in words that admit it. Not `PlannerDoneTaken`: the work is
                // not verified, so the port must not remember it as a done task.
                self.accept_unverified_done(fx);
            } else {
                self.log_done_refused_twice();
                self.end_task_failed("I couldn't do that.", fx);
            }
            return;
        }
        // Codes only: no command label and no screen text reach the log.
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

    /// The planner's look at the end of a task (`Input::PlannerChecks`) is not waited for: the task ends as the small
    /// model said.
    fn drop_check(&mut self, fx: &mut Vec<Effect>) {
        let checking = self.is_checking();
        self.checking = false;
        if !checking {
            return;
        }
        fx.push(Effect::CancelPlanner);
        // The screen it waited for is for nobody.
        self.turn.take_if(|t| matches!(t.work, Work::Replan));
        // Lines of its that are on their way do not run.
        self.asked_epoch = Some(self.planner_epoch);
        self.take_done(fx);
    }

    /// The planner sees the screen once more before its `done` counts; `why` is for the log. Not twice for the same
    /// commands, not for ever, and never when the turn after this one would be one too many: then the task ends, in
    /// words that say it is not sure.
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

    /// The turn that waits for the next reading of the screen.
    fn end_check(&self) -> Turn {
        Turn {
            work: Work::EndCheck,
            epoch: self.planner_epoch,
            awaiting: true,
            retakes: 0,
        }
    }

    /// A done whose last effect is an open menu: that menu is what the user asked for, and stays open.
    fn keep_the_menu_asked_for(&mut self) {
        if !self.planner_menu_used {
            self.planner_menu = None;
        }
    }

    /// The loop guard's softer end: the planner's `done` is accepted though no receipt verified
    /// it. Said as a plain `Say` and a transcript line, then idle.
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

    /// The planner task ends as a failure the runtime itself decided on (the loop guard, the turn
    /// cap): said once, and shown in the transcript strip like a port failure.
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

    /// Something is in flight or queued: a turn waiting for its snapshot or a resume, a perform at the
    /// executor, or a planner task. Only then can the user's input take anything over (a pending
    /// confirmation is not counted: the mouse is on its way to the sheet).
    /// While the person answers a question of macOS that a task waits for, what their hands do is no takeover.
    pub fn hands_are_expected(&self, yes: bool) {
        self.cell.set_idle(yes || !self.is_busy());
    }

    fn is_busy(&self) -> bool {
        self.turn.is_some() || self.inflight.is_some() || self.planner_active
    }

    /// The planner's turn stopped at a command that did not go through.
    pub fn planner_halted(&self) -> bool {
        self.planner_active && self.planner_halted
    }

    /// Install the synchronous front-app read. The tracker only learns an app when one is ACTIVATED,
    /// so a user who speaks right after Atlas started has no target yet, and one it missed
    /// leaves a stale one: the runtime asks the probe on every way into a turn (see `refresh_frontmost`)
    /// and refuses with `no_target_app` only when it finds nothing and none is known. Its answer is
    /// the target from then on (activations replace it).
    pub fn set_frontmost_probe(&mut self, probe: FrontmostProbe) {
        self.probe = Some(probe);
    }

    /// Where how each task ends is written (`trace`).
    pub fn trace_to(&mut self, trace: Trace) {
        self.trace = trace;
    }

    /// Install the installed-app check: "open <name>" with a name that is no app is free speech
    /// ("open YouTube dot com", "open my last email") and goes to the planner instead of failing.
    pub fn set_app_probe(&mut self, probe: AppProbe) {
        self.app_probe = Some(probe);
    }

    /// Install the check that lets an app be opened while the user is still speaking: with the setting on, the
    /// installed app that is called so (`target::early_app`). Unset: nothing is opened early.
    pub fn set_early_open_probe(&mut self, probe: EarlyAppProbe) {
        self.early_probe = Some(probe);
    }

    /// The epoch of the shared cell.
    pub fn epoch(&self) -> Epoch {
        self.epoch.current()
    }

    /// A confirmation with this id is waiting and live at `now_ms`. An epoch bump made outside the
    /// runtime (the voice thread on a `speech_start`) does not void it; a kill, a stop and a new
    /// command do.
    pub fn is_pending(&self, req_id: &str, now_ms: u64) -> bool {
        !self.killed && self.book.contains(req_id, now_ms)
    }

    /// The runtime's current app policy.
    pub fn policy(&self) -> &AppPolicy {
        &self.policy
    }

    /// Replace the policy book (Settings changed it; `Executor::set_policy` calls this): the next
    /// classification uses the new book, a pending confirmation is untouched.
    pub fn set_policy(&mut self, policy: AppPolicy) {
        self.policy = policy;
    }

    // ---- shared state with the executor and the input tap

    /// First thing in every step: take in what the other threads changed (the epoch, the kill flag,
    /// the cell).
    fn sync_shared(&mut self, fx: &mut Vec<Effect>) {
        let current = self.epoch.current();
        if current != self.known_epoch {
            // The voice thread bumps on a final that is a new command before the event reaches us:
            // the turn, the planner and an in-flight perform are void. A pending confirmation is
            // not: the utterance itself voids it. (The state is the business of the event that
            // follows.)
            self.known_epoch = current;
            if !self.killed {
                self.void_flow(fx);
            }
        }
        // The executor (shutdown) or anything else may raise the shared kill flag.
        if (self.cell.killed() || self.kill.load(Ordering::SeqCst)) && !self.killed {
            self.kill_now(fx);
        }
        self.set_pause_flags(self.cell.paused(), self.cell.keyboard_blind(), fx);
        // The key the tap swallowed (Return approves, Esc denies). Always taken, so an answer that
        // finds nothing to answer (or a killed runtime) is dropped and cannot approve a later ask.
        if let Some((generation, answer)) = self.cell.take_confirm_answer() {
            self.apply_key_answer(generation, answer, fx);
        }
    }

    /// A key answer for the confirmation of generation `generation`: applied only if that is the
    /// confirmation up right now, so a key meant for one never approves another. Like a spoken "yes",
    /// an approval needs exactly one live confirmation; a denial denies them all. One log line with
    /// codes only: what happened and why, never what was asked.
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

    /// Apply the user-pause and Secure Event Input flags and act on the transition they make.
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
            // Still paused, but the reason shown to the user changed.
            (true, true) if blind_changed => self.emit_state(fx, UiState::Paused),
            (true, false) => self.resume(fx),
            _ => {}
        }
    }

    /// The user took over: whatever is in flight at the executor is void. A pending confirmation
    /// stays (the mouse is on its way to the sheet); a local turn not yet performed is parked.
    fn enter_pause(&mut self, fx: &mut Vec<Effect>) {
        self.drop_check(fx);
        self.clear_choosing(fx);
        self.planner_types_over = None;
        self.known_epoch = self.epoch.bump();
        self.void_inflight();
        self.want_req = None;
        // `speech_started` stays: it is only when the utterance being heard began, and the user
        // typing while they talk must not stop the rest of their sentence joining its first half.
        if let Some(t) = self.turn.as_mut() {
            t.awaiting = false;
        }
        // An approved action of a planner task was under way: "continue" goes on with that task.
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
            // A task that has not acted yet starts again at the resume (it was only thinking: the
            // user moving the mouse while it thinks must not lose the command). One that acted
            // does not: running it again could do the done part twice.
            let untouched = self.planner_turn == 0 && self.performed == self.planner_performed_at;
            if untouched {
                // Not an end: it starts again at the resume, as a new task.
                self.task_user = None;
                self.planner_did.clear();
                if self.turn.is_none() {
                    let request = std::mem::take(&mut self.planner_msg);
                    // A task that was going on goes on again: what it did before must not be done twice.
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
                // The task ended after it acted. A user who took over is told so, and "continue"
                // can start the request again; Secure Event Input is no takeover, so nobody is told, and
                // neither is a pause the OS's tap-disable notice caused: that was not the user's hands.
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

    /// The user is idle again (and Secure Event Input is off): a parked turn restarts from a new snapshot.
    fn resume(&mut self, fx: &mut Vec<Effect>) {
        // Whatever was read while the user had the controls cannot serve a resumed turn.
        self.want_req = None;
        let Some(mut turn) = self.turn.take() else {
            self.settle(fx);
            return;
        };
        // A command given while the user had the controls was parked before anything asked which app is
        // in front (`begin` returns first): ask now, as every other way into a turn does. A parked
        // approval is not re-targeted: it belongs to the app it was asked in.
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
        // The new request replaces whatever was outstanding before the pause.
        self.request_snapshot(app, fx);
        self.emit_state(fx, UiState::Thinking);
    }

    /// Esc, Esc: absorbing until `Input::Reset`.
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
        // A planner may be alive although we never started one this turn (warm spare, desk tools).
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

    // ---- turns

    fn bump_and_void(&mut self, fx: &mut Vec<Effect>) {
        // A new command, a stop or a pick: the badges, if any, are done with.
        self.clear_choosing(fx);
        self.early.forget();
        self.known_epoch = self.epoch.bump();
        self.commands += 1;
        self.void_all(fx);
    }

    /// The badges come down and nothing is being chosen any more.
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

    /// A number that names a badge runs the command on that candidate like a planner action:
    /// found again on a screen read now, then vetted (a risky pick still asks, a moved one is refused).
    /// `false`: the words are no pick (the caller treats them as a command).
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
        // Like a command of its own: the voice thread has bumped the epoch already on a final.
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

    /// 2..=9 candidates that all have a frame get numbered badges and the question; anything else
    /// is the plain sentence (`not_understood`).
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

    /// The perform the executor may still be running is void; its late `Delivered` is reported as
    /// "interrupted", never retried.
    fn void_inflight(&mut self) {
        if let Some(f) = self.inflight.take() {
            self.voided.push(f);
            if self.voided.len() > MAX_VOIDED {
                self.voided.remove(0);
            }
        }
    }

    /// Drop the turn, the in-flight perform and the planner. Pending confirmations are not touched,
    /// and neither is an approval the human already gave: it is `Work::Approved`, carried over to
    /// the epoch the caller just made current, and ends only through `void_approval` (loudly) or a
    /// perform. The callers have already moved `known_epoch` when they get here.
    fn void_flow(&mut self, fx: &mut Vec<Effect>) {
        // Said about a task that is over now.
        self.asides.clear();
        self.asides_shown.clear();
        match self.turn.as_mut() {
            Some(t) if matches!(t.work, Work::Approved(_)) => t.epoch = self.known_epoch,
            _ => self.turn = None,
        }
        self.void_inflight();
        // A stop or a new command: the task behind an approved action does not go on.
        for act in &mut self.local_acts {
            act.carry = None;
        }
        if self.planner_active {
            self.planner_active = false;
            fx.push(Effect::CancelPlanner);
            // A new command, a stop or a kill cut the task short, unless it was only looked at once more.
            let outcome = if std::mem::take(&mut self.checking) {
                TaskOutcome::Done
            } else {
                TaskOutcome::Interrupted
            };
            self.remember_planner_task(outcome, None);
        }
    }

    /// Every pending confirmation is cancelled (a new command, a stop, a kill).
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

    /// An approved action that has not run yet (waiting for its snapshot or for the resume) is
    /// cancelled, and says so: the human said yes, so it never disappears without a receipt.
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

    /// Drop the turn, the in-flight perform, the planner, an approval that has not run and every
    /// pending confirmation.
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
        self.settle(fx);
    }

    /// A spoken or typed utterance (`session` is set for a voice final).
    fn utterance(&mut self, text: &str, session: Option<u64>, now: u64, fx: &mut Vec<Effect>) {
        let text = text.trim();
        let opened = self.early.take_for(session);
        if text.is_empty() || (session.is_some() && is_filler(text)) {
            return;
        }
        // Just the name ("Atlas."): the user getting attention. No transcript line, no planner turn,
        // no "Didn't catch that", and a running task is left alone.
        if is_address_only(text) {
            // The way back from Esc-Esc. Not killed: nothing to say.
            if self.killed {
                self.revive(fx);
                fx.push(Effect::Ui(UiEvent::Say {
                    text: "I'm back.".to_string(),
                    kind: SayKind::Say,
                }));
            }
            return;
        }
        // Only this utterance's own speech start: a late final of the previous utterance must not
        // use up the start of the one being heard (it may be the rest of its sentence). Looked at
        // here, taken below: an ignored final leaves it.
        let started = match (self.speech_started, session) {
            (Some((ss, _)), Some(s)) if ss == s => self.speech_started,
            _ => None,
        };
        let parsed_alone = parse_utterance(text);
        let then = super::clause::goes_on(text)
            && !matches!(parsed_alone, None | Some(Intent::Control(_)));
        // The rest of a sentence a thinking pause cut off (see the module doc, "Voice events").
        let joined = match (&self.last_spoken, session, started) {
            // While badges are up the next words answer them: never the rest of the command that put
            // them there.
            (Some(prev), Some(s), Some((ss, at)))
                if self.choosing.is_none()
                    && ss == s
                    && prev.command == self.commands
                    && at.saturating_sub(prev.final_at) <= CONTINUE_MS
                    // A whole command of its own ("click plus" after "click 7", "stop", "yes") is
                    // not the rest of anything. But "then open the calculator" must not push aside what was
                    // cut off before it.
                    && (parsed_alone.is_none() || (then && self.is_cut_off()))
                    && parse_follow_up(text).is_none()
                    && !is_affirmation(text) =>
            {
                Some(prev.clone())
            }
            _ => None,
        };
        // With the name required, words not said to Atlas are nobody's command (a TV, a
        // colleague): no transcript, no state change, nothing voided. Only a count is logged. Even the
        // rest of an addressed sentence: it is not joined (the user says it again with the name), or a
        // colleague's words after a command could restart the task.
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
        // The whole sentence, what of it is done, and what is left. `acted_before`: what is left has done something.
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
            // Of a sentence whose clauses run one by one not everything may be done.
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
                // Behind it: a note that begins with what is done lets the small model try, which reads none.
                if !before.is_empty() {
                    note = format!("{note}. {}", not_again(&before));
                }
                let text = left.clone();
                Some(Work::Noted { text, note })
            }
            Some(_) if !before.is_empty() => {
                Some(match super::clause::request_by_itself(&left) {
                    // Apart from it, so that these words are not taken for the user's.
                    Some(request) => Work::Noted {
                        text: request.to_string(),
                        note: not_again(&before),
                    },
                    // Explicit: told only "(said right after ..., which is already done)" the planner
                    // redid the done half (pressed 7 again: 77 + 3).
                    None => Work::Plan(format!(
                        "The user said: \"{text}\". \"{}\" is already done: do not do it again. \
                         Do only the rest: \"{left}\".",
                        before.join(" ")
                    )),
                })
            }
            // Two commands in one, which the grammar would take for one long name.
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
        // Its last words take it back ("open the calculator stop"): as if only they had been said.
        if session.is_some() && super::clause::taken_back(strip_address(text)) {
            self.last_spoken = None;
            return self.stop(fx);
        }
        // The planner's question first: "yes" and "no" answer it when no confirmation is up.
        if joined.is_none() {
            if let Some(resumed) = self.answered(text, parsed.as_ref(), now) {
                self.bump_and_void(fx);
                self.begin(Work::Resume(Box::new(resumed)), now, fx);
                self.last_spoken = None;
                return;
            }
        }
        // Confirmation is by voice: a "yes" (or an affirmation, or "send it" while something waits) approves the one
        // pending confirmation. With nothing pending it is a no-op, so "do it" never starts anything.
        // Seen through the spoken name: "Atlas, yeah go ahead" approves like "yeah go ahead".
        let said = strip_address(text);
        let approving = match &parsed {
            Some(Intent::Control(Control::Yes)) => true,
            // A verb must name what the one pending sheet asks (none or two open: nothing to match). "Open it" alone
            // would be an app called "it".
            None | Some(Intent::OpenApp { .. }) => {
                is_affirmation(said)
                    || self
                        .single_pending_request(now)
                        .is_some_and(|req| approval_verb_matches(text, &req))
            }
            _ => false,
        };
        if approving {
            // What began before the question was there is no answer to it. The question stays.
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
            // While Atlas listens without the key held, a voice from the room or a loudspeaker could say it. The
            // question stays.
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
                // A new command after Esc-Esc re-arms first and is then handled as usual.
                if self.killed {
                    self.revive(fx);
                }
                self.abandon_clauses(false);
                // A new command voids the turn, the planner, the in-flight perform and the sheet.
                self.bump_and_void(fx);
                // "Again" and "continue" are about what was said before them.
                let follows = parse_follow_up(text).is_some();
                self.gate.hear(text, follows);
                // A one-word follow-up is decided once the screen is read: a control on it named like
                // the word wins over the follow-up.
                let work = if follows {
                    Work::FollowUp(text.to_string())
                } else {
                    work.unwrap_or_else(|| Work::Say(text.to_string()))
                };
                // Counted before `begin`: on a prefetched screen it performs at once, and that
                // perform is this utterance's own, which the rest of its sentence must not redo.
                let performed_before = self.performed;
                self.ended_as = None;
                // Its first words may have been acted on while it was spoken (`runtime/early.rs`).
                let done = opened.as_ref().and_then(|o| Some((o, o.more_in(text)?)));
                match (work, done) {
                    (Work::Say(text), Some((o, true))) => {
                        let opened = o.clone();
                        self.begin(Work::AfterOpen { text, opened }, now, fx)
                    }
                    // Opening the app was all they wanted: it ends like an open that is done now.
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

    /// The last command is still going on, or was cut off or put a question before it was over.
    fn is_cut_off(&self) -> bool {
        use TaskOutcome::{Done, DoneUnverified, Failed};
        self.is_busy() || !matches!(self.ended_as, Some(Done | DoneUnverified | Failed))
    }

    /// Words that count without the spoken name even when it is required: a stop (it must always
    /// work), a "no" to a pending confirmation and a number for the badges. Approving needs the name:
    /// a TV's "yeah" must not send a mail.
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

    /// The one confirmation that is up has a text that is too long for the bubble.
    fn is_for_the_window(&self, now: u64) -> bool {
        self.single_pending_request(now)
            .is_some_and(|r| r.in_window())
    }

    /// The confirmation that is up, as the sheet showed it, when exactly one is live.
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

    /// Re-arm after Esc-Esc, exactly as `Input::Reset` does.
    fn revive(&mut self, fx: &mut Vec<Effect>) {
        crate::atlas::logfile::line("[atlas] re-armed by the user's words");
        self.on_reset(fx);
    }

    /// A one-word follow-up ("again", "continue", ...) never ends as "Didn't catch that". Runs
    /// after the new command voided the running task, so what that task did is already remembered, and
    /// after the screen was read and no control on it carries the word's name.
    fn follow_up_work(&mut self, text: &str, now: u64, fx: &mut Vec<Effect>) -> FollowUpWork {
        let Some(follow) = parse_follow_up(text) else {
            return FollowUpWork::Not;
        };
        let has_memory = !self.memory.is_empty(now);
        match follow {
            // "undo" is the local shortcut (cmd+z) until there is something in the session to undo.
            FollowUp::Again if !has_memory && parse_utterance(text).is_some() => FollowUpWork::Not,
            FollowUp::Again if !has_memory => self.say_and_idle("Nothing to repeat yet.", fx),
            // The planner reads the session memory; the words go verbatim, never the local grammar.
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

    /// "undo" with nothing in the session to undo: the local grammar's cmd+z, not a follow-up.
    fn follow_up_is_local_shortcut(&mut self, text: &str, now: u64) -> bool {
        matches!(parse_follow_up(text), Some(FollowUp::Again))
            && self.memory.is_empty(now)
            && parse_utterance(text).is_some()
    }

    /// What a local action's memory line starts with: the user's own words, for what they said
    /// themselves or an approval of it (none for a planner line, which is not their words, or a desk
    /// tool's). Set at every way into a turn, for the receipt or the refusal that follows.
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

    /// A spoken or typed yes: approve the pending confirmation, the same as a click used to. Only when exactly one
    /// is pending: with two open (the planner is ended by the first, so this is rare) "yes" would be a guess, so it
    /// approves nothing and the person says "no" or stops and asks again. With nothing pending it does nothing.
    /// A question that only the main window shows whole stays: it is approved there (`Input::Confirm`).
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

    /// An utterance that changed nothing ends the "listening" look: back to what the UI shows when
    /// idle (the sheet, if one is up).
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
        // What was refused is no part of a sentence that goes on.
        self.last_spoken = None;
        self.settle(fx);
    }

    /// The next snapshot request; its answer is the only one accepted.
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

    /// Why `app` is neither looked at nor touched; `None`: it may be.
    fn off_limits(&self, app: &AppRef) -> Option<&'static str> {
        if app.pid == self.own_pid {
            Some("blocked_own_process")
        } else if self.policy.status(&app.bundle_id) == AppStatus::Denied {
            Some("blocked_denied_app")
        } else {
            None
        }
    }

    /// Start a local turn (it replaces any turn that was waiting).
    fn begin(&mut self, work: Work, now: u64, fx: &mut Vec<Effect>) {
        if self.killed {
            return;
        }
        // A new turn replaces the old one, but never an approval the human gave: that one is cancelled
        // out loud (a planner `Action` arrives here without the bump a command makes).
        self.void_approval(fx);
        self.turn = None;
        let mut turn = Turn {
            work,
            epoch: self.known_epoch,
            awaiting: false,
            retakes: 0,
        };
        if self.paused_now() {
            // Parked in place of the older one; the resume restarts it. Its refusal before then must be
            // remembered under its own words, not under those of an approval that was cancelled.
            self.set_local_words(&turn.work);
            self.turn = Some(turn);
            return;
        }
        self.refresh_frontmost();
        // What a local action's memory line starts with: the user's own words (none for a planner line).
        self.set_local_words(&turn.work);
        let off = self.frontmost.as_ref().and_then(|app| self.off_limits(app));
        let Some(app) = self.frontmost.clone().filter(|_| off.is_none()) else {
            // No screen to read, so no control on it can carry a follow-up word's name: the follow-up
            // rules alone decide.
            if let Work::FollowUp(text) = &turn.work {
                let text = text.clone();
                let next = match self.follow_up_work(&text, now, fx) {
                    FollowUpWork::Not => Work::Say(text),
                    FollowUpWork::Work(w) => w,
                    FollowUpWork::Answered => return,
                };
                return self.begin(next, now, fx);
            }
            // "open <app>" needs no target app, and only the user's own words may launch one without
            // a screen to vouch for them (a planner line was read off the screen: it needs a target).
            if let Work::Say(text) = &turn.work {
                if let Some(Intent::OpenApp { name }) = parse_utterance(text) {
                    return self.open_without_target(name, SnapshotId(0), turn.epoch, now, fx);
                }
                // A bare installed app name ("Notes") is "open Notes".
                if let Some(name) = self.bare_app_name(text) {
                    return self.open_without_target(name, SnapshotId(0), turn.epoch, now, fx);
                }
            }
            self.refuse(fx, off.unwrap_or("no_target_app"));
            return;
        };
        self.emit_state(fx, self.planner_state());
        // An app opened a moment ago may have been read while it was starting.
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

    /// Ask the probe which app is in front now (see `set_frontmost_probe`); an answer of none keeps the
    /// app already known. Asked on every way into a turn, not only while no target is known: the
    /// tracker only hears activations, and one it missed kept an app the user had left as the target
    /// for good ("what is on my screen" described Teams, which was not on it).
    /// Never for an approved action (`approved_app`). Emits no event (the state event of the step
    /// carries the name); a switch to another pid is logged so it is never silent.
    fn refresh_frontmost(&mut self) {
        if let Some(probe) = self.probe.as_mut() {
            if let Some(app) = probe() {
                self.front_seen = Some(app);
            }
        }
        self.retarget();
    }

    /// `frontmost` (the app commands aim at) from `front_seen`: while Atlas is in front, the app behind it. A task
    /// keeps the app it runs on when Atlas comes to the front.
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

    /// The app an approved action belongs to: the one it was asked in, whatever is in front now (the
    /// user's "yes" must not follow the focus to another app, where `rebind` would refuse it as
    /// `stale_target`). The name is only for display: the one the snapshot it was asked on carried.
    fn approved_app(&self, p: &Pending) -> AppRef {
        AppRef {
            pid: p.action.pid,
            bundle_id: p.action.bundle_id.clone(),
            name: p.app.name.clone(),
        }
    }

    /// Launch or raise an app by name with no snapshot behind it (`SnapshotId(0)` is "none"; the
    /// desk launches by name; `OPEN_EARLY` is none either). Safe-class like every launch: nothing is
    /// asked. The launched app becomes the target through the tracker's activation.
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

    /// Launch or raise the app that the user's own words name, over the screen `snap`.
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

    /// The newest snapshot when it is of the app in front, unspent, and fresh enough to act on.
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
        // Paused or killed: not acted on and not kept (a resume takes a new one).
        if self.killed || self.paused_now() {
            return;
        }
        // Only the answer to the latest request, issued after the last resume or perform.
        if self.want_req != Some(req) {
            return;
        }
        self.want_req = None;
        // Id 0 means "no snapshot": the desktop never hands it out, so it is a failed read.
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
                // A `done` that could not be checked: the planner looks for itself.
                if matches!(checks, Some(Work::EndCheck))
                    && matches!(e, SnapshotError::Failed(_))
                    && self.planner_active
                {
                    // An app that is quitting is in front for a moment: `on_tick` reads once more.
                    if self.ending.read_failed(now) {
                        return;
                    }
                    self.turn = None;
                    return self.ask_if_done("unread", now, fx);
                }
                // Nobody can look, and the task is done. The app may be gone, as below.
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
                        // The one thing the user must do themselves: say it, whoever asked.
                        if let Some(text) = plain_refusal("no_permission") {
                            self.say(fx, text, SayKind::Error);
                        }
                        self.emit_state(fx, UiState::NeedsPermission);
                    }
                    SnapshotError::OffLimits(why) => self.refuse(fx, why),
                    SnapshotError::Failed(_) => {
                        // The app may be gone (quit), and nothing tells the runtime that: forget it, so
                        // the next command asks the probe which app is in front instead of reading the
                        // dead one again.
                        self.frontmost = None;
                        self.front_seen = None;
                        self.refuse(fx, "snapshot_failed");
                    }
                }
            }
        }
    }

    /// The turn has a snapshot: freshness, then resolve, bind, classify and perform / ask / hand off.
    fn advance(&mut self, mut turn: Turn, snap: Snapshot, now: u64, fx: &mut Vec<Effect>) {
        if !self.cell.may_act() {
            // The user has the controls (the flags lag): park, the resume re-snapshots.
            turn.awaiting = false;
            self.turn = Some(turn);
            return;
        }
        if self.killed {
            return;
        }
        if turn.epoch != self.epoch.current() {
            // Not silently: somebody moved the epoch under the turn, and the turn says so.
            return self.refuse(fx, "interrupted");
        }
        // An approved action stays in its own app: the front app moving is no reason to re-target it.
        let approved_app = match &turn.work {
            Work::Approved(p) => Some(self.approved_app(p)),
            _ => None,
        };
        let moved = approved_app.is_none()
            && self
                .frontmost
                .as_ref()
                .is_some_and(|f| f.pid != snap.app.pid);
        // What a trigger is about is changing all the time.
        let changes = matches!(turn.work, Work::Watch(_));
        if moved || !changes && self.freshness.may_act(snap.taken_ms, now).is_err() {
            match approved_app.or_else(|| self.frontmost.clone()) {
                Some(app) if turn.retakes < MAX_RETAKES => {
                    turn.retakes += 1;
                    turn.awaiting = true;
                    self.turn = Some(turn);
                    self.request_snapshot(app, fx);
                }
                // The reading took too long to say anything about the `done`.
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
        // What a local action's memory line starts with (set again here: a parked turn comes through
        // `advance` after the resume, and `begin` may have been long ago).
        self.set_local_words(&turn.work);
        match turn.work {
            Work::FollowUp(text) => {
                // A control on the screen named like the word wins, memory or not: resolved the way
                // a one-word command is. "undo" with nothing to undo is the local shortcut instead.
                let shortcut = self.follow_up_is_local_shortcut(&text, now);
                // Without the spoken address: "Atlas, next" names the button "next", not "atlas next".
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
                // The follow-up became ordinary work: it takes this same snapshot.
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
                // Launching an app is safe-class whatever app is in front: the user's own words named
                // it, and nothing in the front app is touched, so its policy has no say.
                Resolution::Local(a) if matches!(&a.action, Action::OpenApp(n) if self.is_app(n)) =>
                {
                    log_resolved("local");
                    self.open_named(a, &snap, epoch, now, fx)
                }
                // Not an installed app by that name (or several that cannot be told apart): the planner
                // is told so and goes straight to Spotlight, as a person would, instead of searching.
                Resolution::Local(ResolvedAction {
                    action: Action::OpenApp(name),
                    ..
                }) => {
                    // The name as a JSON string, so the line is one the parser reads back for the same name.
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
                // The grammar understood it, the element table does not have it: web content, icons and
                // canvases are only in the screenshot, and free speech is not the grammar.
                Resolution::NoMatch if text.split_whitespace().count() > 1 => {
                    log_resolved("planner");
                    self.start_planner(text, epoch, snap, now, fx)
                }
                Resolution::NoMatch => {
                    log_resolved("not_understood");
                    self.stray_word(text, fx)
                }
                // One word the grammar does not know ("Clip") is a mishearing, not a task: the
                // planner would only guess, at the price of a call and seconds of "Thinking".
                // A word that names an on-screen control ("clear" in Calculator) is a press of it.
                Resolution::NeedsPlanner if text.split_whitespace().count() <= 1 => {
                    let click = format!("click {}", text.trim());
                    match resolve_utterance(&click, &snap) {
                        Resolution::Local(a) => {
                            log_resolved("local");
                            self.vet(a, Source::Say(click), &snap, epoch, now, fx)
                        }
                        // Failing that, a bare installed app name ("Safari") is "open Safari".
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
                // Named before it is relocated, so a refusal (stale_target) notes the real command.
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
                // Only a new look at the point (`ReadPoint`) says that the name is still true.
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
                // As for `AfterOpen`.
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
                // A pause or a stop may have ended the task while this waited for its snapshot.
                if !self.planner_active || epoch != self.planner_epoch {
                    return self.settle(fx);
                }
                let still = self.stands_still(&snap);
                if still == Some(Still::Again) {
                    return self.accept_unverified_done(fx);
                }
                // The earlier turns' lines, then the last turn's own notes. The last turn joins the
                // history for the replan after this one.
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

    /// The name of the task's own app when `front` is another that came to the front by itself. One that Atlas brought is
    /// the task's from then on.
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

    /// Whether the app in front came while an action of Atlas could bring one, not before that action and not later.
    fn brought(&self) -> bool {
        let (changes, until) = self.brings;
        self.front_awaited || (self.front_changes > changes && self.front_since <= until)
    }

    /// Atlas begins the command `id`: the app that it opens is coming, unless that is the one in front.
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

    /// `app` came to the front: it is the one of that name, else that of a page, else the first of them (the Mac may call
    /// it something else). A page is in the app that came with it. What comes soon after an awaited one came with it.
    fn has_come(&mut self, app: &AppRef) {
        let now = self.now_ms;
        self.coming.retain(|c| now <= c.at_ms + OPENS_MS);
        // Whether the command that still runs goes out is not known yet (`on_delivered`).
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

    /// Whether the planner only waited after a `done` that was not taken, and nothing has changed on the screen `now`.
    /// `None`: it did something, something has changed, or nobody can tell.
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
        // A look of the small model in between counts for nothing and takes nothing back.
        if !waited || now.taken_ms.saturating_sub(before.taken_ms) < STILL_MS {
            return None;
        }
        unseen.screen = Some(now.clone());
        Some(match std::mem::replace(&mut unseen.told, true) {
            true => Still::Again,
            false => Still::Once,
        })
    }

    /// What the HUD shows while the planner task goes on: Thinking until the task has acted, Acting
    /// from then on (between two turns the task is still working, not thinking).
    fn planner_state(&self) -> UiState {
        if self.planner_active && self.performed > self.planner_performed_at {
            UiState::Acting
        } else {
            UiState::Thinking
        }
    }

    /// The planner's turn ended with work done: take a fresh snapshot to show it.
    fn replan(&mut self, now: u64, fx: &mut Vec<Effect>) {
        if self.killed || self.paused_now() {
            return;
        }
        // The turn cap: the replan that would start one turn too many ends the task.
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

    /// The planner's task is over without it saying so (it could not get a screen, a confirmation was
    /// asked): the port is told to stop, nothing waits for it any more.
    fn end_planner(&mut self, fx: &mut Vec<Effect>) {
        self.end_planner_as(TaskOutcome::Failed, None, fx);
    }

    /// `end_planner`, remembering the task as `outcome` (`last`: the final thing it did or was asked).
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

    /// A command of the planner was refused: says what helps, and counts how often in a row it was the same.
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

    /// The cursor does not glide to this act: its moment is now.
    pub fn hurries(&self, action_id: u64) -> bool {
        self.hurries == Some(action_id)
    }

    /// Whether a key or the mouse button may stay down now: only between two commands of a planner's turn that goes
    /// on. What ends the turn itself is not seen here (`executor::Executor::drain`).
    pub fn may_hold(&self) -> bool {
        self.planner_active && !self.planner_halted && !self.killed && !self.paused_now()
    }

    /// One line for the planner's next turn about what happened to a command of this one.
    fn note(&mut self, line: String) {
        if !self.planner_active {
            return;
        }
        self.planner_notes.push(line);
        // Counted as the planner reads them: twenty presses of one key are one line.
        while collapse(&self.planner_notes).len() > MAX_NOTES {
            self.planner_notes.remove(0);
        }
    }

    /// The utterance is a task for the planner: it gets the words and this snapshot.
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

    /// `start_planner` with lines for the first turn's "last turn" section (what the grammar learned).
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

    /// The first turn of a task, new or (`from`) carried on: then it sees what the earlier turns did.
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
            // Why it stopped (an approved action that was done, an answered question) stays in the history:
            // every later turn may run in a process that has not seen it. As a line of the last turn: the
            // port shows those in a section of their own.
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
        // A new task: its words and what it delivers become a line of the memory when it ends. Not
        // a local action any more.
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

    /// Whether `text` asks for an app in the browser and for nothing else: no app of that name is installed, and no
    /// control on the screen is called so. In a longer sentence it may belong into the browser that was named before
    /// it ("open Chrome, go to YouTube"), and the planner sees which one that is.
    fn opens_web_app(&self, text: &str, snap: &Snapshot) -> bool {
        let named = web_app_named(text).filter(|_| !self.clauses.are_begun());
        named.is_some_and(|(_, open)| {
            // "Go to Drive" may mean a place in the app in front, which has to be read to its end to know.
            (snap.complete || !open.place)
                && !has_press_label(snap, &open.name)
                && !self.is_app(&open.name)
        })
    }

    /// Whether `name` is an installed app; without a probe every name is tried.
    fn is_app(&self, name: &str) -> bool {
        self.app_probe.as_ref().is_none_or(|p| p(name))
    }

    /// One word that is an installed app and nothing the grammar knows ("Safari", "Notes."), without
    /// its punctuation. Needs a probe: without one a one-word mishearing would open an app.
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

    /// A word that means nothing here. Without the key held it is most likely talk in the room, and that gets no answer.
    fn stray_word(&mut self, text: String, fx: &mut Vec<Effect>) {
        if self.final_at_ms.is_none() || self.spoken_yes_counts() {
            return self.not_understood(text, false, fx);
        }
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
        // What was heard goes into the sentence, so the user can tell a mishearing from a refusal. The
        // ambiguous one says how to be exact: the grammar takes an ordinal ("the second Reply").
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

    // ---- vetting, confirming and re-binding an action: runtime/vet.rs

    /// The only place a `Perform` is emitted. The epoch is compared with the shared cell right here,
    /// so a bump after this point is the executor's to catch. `snap` is the snapshot the action's
    /// target node id belongs to. A perform that cannot go out says so (receipt "interrupted").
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
            // A local action: its receipt makes a line of the session memory.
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
        // Our own action changes the screen: the snapshot it was based on is spent, and a read that
        // began before it cannot vouch for the screen afterwards.
        self.latest_used = true;
        self.want_req = None;
        self.performed += 1;
        // Before the perform: the executor is busy with that until the action is over. The user is still being
        // heard while an app is opened early, and nothing sounds done if nothing comes of the sentence.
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
            // A perform that was voided while the executor had it.
            _ => match self.voided.iter().position(|v| v.id == id) {
                Some(i) => (self.voided.remove(i), true),
                None => return,
            },
        };
        let shows = self.field_shows.take().filter(|(of, _)| *of == id);
        let (disposition, retry_safe) = receipt(result.delivery, result.verify);
        // The final of its own sentence moves the epoch on, and does not take an early open back.
        let interrupted = !self.early.ended(id, disposition) && interrupted;
        let unseen_select = f.kind == "SelectText" && disposition != Disposition::DeliveredVerified;
        if interrupted || disposition == Disposition::NotDelivered || unseen_select {
            self.planner_types_over = None;
        }
        let mut goes_on = None;
        // Interrupted: the disposition is what the actuation earned (the click may have landed), the
        // reason says the user's intent moved on, and nothing is ever retried.
        let (reason, retry_safe) = if interrupted {
            (Some("interrupted".to_string()), false)
        } else {
            (
                (disposition == Disposition::NotDelivered)
                    .then(|| delivery_reason(result.delivery)),
                retry_safe,
            )
        };
        // Codes only (the variant name, never its payload): what each perform did, for a log read later.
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
        // What the planner hears about its line.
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
                // A `type` whose echo did not match (`SentUncertain`) may have left part of the text
                // in the field (a Spotlight that lost the keyboard mid-query, likewise, in whatever has it now): a following `key enter` would send it truncated, so the turn stops.
                // Blind typing (`Sent`, no evidence) says nothing went wrong and carries on.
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
            // A local action: remembered by how it ended; a refusal the user can fix is said.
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
            // An approved action of a planner task: with it delivered, the task goes on.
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
        // A late receipt says nothing about what the UI is doing for the newer turn, and an early open ends
        // while the user is still being heard.
        if !interrupted && self.ui_state != UiState::Listening {
            self.settle(fx);
        }
        if let Some(resumed) = goes_on.filter(|_| self.turn.is_none() && !self.planner_active) {
            // An epoch of its own: nothing the ended planner still sends may count for this one.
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
        // Once, whatever number ran out: the same words the countdown in the bubble ends on.
        if let Some(text) = plain_refusal("confirm_timeout") {
            self.say(fx, text, SayKind::Error);
        }
        self.settle(fx);
    }

    // ---- bus, observer, status: runtime/voice.rs

    // ---- UI

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_action_id;
        self.next_action_id += 1;
        id
    }

    fn reason(&self) -> Option<String> {
        (self.ui_state == UiState::Paused && self.blind && !self.killed)
            .then(|| KEYBOARD_BLIND_REASON.to_string())
    }

    /// The display name of the app Atlas acts on, for the status line.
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

    /// Where the UI goes when nothing is happening.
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

    /// Words for the speech bubble.
    fn say(&mut self, fx: &mut Vec<Effect>, text: &str, kind: SayKind) {
        fx.push(Effect::Ui(UiEvent::Say {
            text: text.to_string(),
            kind,
        }));
    }

    /// A receipt for something that was never performed (it still takes an action id).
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

    /// End the turn with a `NotDelivered` receipt. Only transient causes are safe to retry.
    fn refuse(&mut self, fx: &mut Vec<Effect>, reason: &str) {
        self.refuse_with_hint(fx, reason, reason);
    }

    /// `refuse`, where the planner is told `hint` instead of the receipt's `reason` code.
    fn refuse_with_hint(&mut self, fx: &mut Vec<Effect>, reason: &str, hint: &str) {
        // The code only (never the hint, which is the planner's words): without it a refusal would
        // leave no trace and look as if nothing had been tried.
        crate::atlas::logfile::line(&format!("[atlas] refused {reason}"));
        // A refusal of the user's own (local) command is said in plain words; one of a planner
        // line is the planner's to handle in its next turn (the receipt note), not announced.
        if !self.planner_active {
            if let Some(text) = plain_refusal(reason) {
                self.say(fx, text, SayKind::Error);
            }
            // The command ends here with nothing performed: remembered as failed, by the code's label
            // (never the words said back to the user), so "try again" has something to retry.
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

/// The kinds of action that name what they bring to the front.
fn opens(kind: &str) -> bool {
    matches!(kind, "OpenApp" | "OpenUrl" | "Spotlight")
}

/// Bind and sanity-check a resolved action against the snapshot it will run on. `Err` is the
/// receipt reason; nothing is performed.
fn prepare(mut a: ResolvedAction, snap: &Snapshot) -> Result<ResolvedAction, &'static str> {
    if a.target.is_some_and(|t| t.0 as usize >= snap.nodes.len()) {
        return Err("stale_target");
    }
    // The secure field is never typed into, whichever way it is reached.
    let types = matches!(
        a.action,
        Action::TypeText(_) | Action::SetValue(_) | Action::ReplaceText(_) | Action::SelectText(_)
    );
    if types && snap.secure_focus {
        return Err("blocked_secure_field");
    }
    // "type X" with no target types into the live focused element.
    if matches!(
        a.action,
        Action::TypeText(_) | Action::ReplaceText(_) | Action::SelectText(_)
    ) && a.target.is_none()
    {
        a.target = Some(snap.focus.ok_or("no_focus")?);
    }
    // So does a key; the act-time focus check needs a target to enforce. With nothing focused
    // it stays unbound (and `classify` sees no facts).
    if matches!(a.action, Action::Key(_)) && a.target.is_none() {
        a.target = snap.focus;
    }
    if a.pid != snap.app.pid || a.bundle_id != snap.app.bundle_id {
        return Err("stale_target");
    }
    Ok(a)
}

/// The one node of `snap` that satisfies `anchor` (same identity and, among duplicates, the same
/// place). Zero or several: `None`.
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

/// An action made on another view of the screen (a planner line, a confirmation asked earlier): its
/// target node id means nothing here, so the target is re-found by its anchor. A target without
/// an anchor, or an anchor that is gone or ambiguous, is `stale_target`.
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
        // A pointer action on a named element goes where that element is now.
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

/// The innermost element of `snap` whose frame holds the global point: the smallest frame, the later
/// node (deeper in the tree) among equals. `None`: the point is inside no known element.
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

/// The point a `Press` or `ShowMenu` will be clicked at: the frame centre of a target that has a frame and
/// no such action in the snapshot (the actuator falls back to a click then). `None` for any other action.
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

/// What lies at the bare points of a pointer action: a click that names no element, the ends of a drag (the
/// start only when it names none). An approval holds only while the same things are there.
fn point_anchors(a: &ResolvedAction, snap: &Snapshot) -> Vec<Option<Anchor>> {
    let at = |p: &(f64, f64)| node_at(snap, p.0, p.1).map(|n| anchor_of(snap, n));
    match &a.action {
        Action::ClickAt { x, y, .. } if a.target.is_none() => {
            let mut on = at(&(*x, *y));
            // A name from outside the tree (`add_name`): what it is on counts too, and its words also where they
            // may not be shown.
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

/// Whether `a` is the name of a point that no element of the snapshot has.
fn is_read_name(a: &Anchor) -> bool {
    a.identity.identifier == SEEN
}

/// The name the question was about when it is such a one: only a new look at the point knows if it is still there.
fn read_name(p: &Pending) -> Option<Anchor> {
    let mut a = p.at_points.first()?.clone().filter(is_read_name)?;
    // Where the words may not be shown they are not in the title (`point_anchors`).
    if let Some(words) = a.row_text.take() {
        a.identity.title = words;
    }
    Some(a)
}

/// The same action, wherever the element it names is now (`relocate` moved the point along).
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

/// The names of an element, the one a person would use first; a value only where the planner may see it.
pub(super) fn names_of(n: &Node, secure_focus: bool) -> impl Iterator<Item = &str> {
    let value = super::serialize::value_as_name(n, secure_focus).unwrap_or("");
    [n.title.as_str(), n.desc.as_str(), value]
        .into_iter()
        .filter(|t| !t.trim().is_empty())
}

/// Elements that hold a whole view: what is in them is not at every point of them.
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

/// The names of the element `id` and of what is in it (a row's word is often only in the value of a text
/// inside it), nearest first. A container has only its own.
fn names_in(snap: &Snapshot, id: NodeId) -> Vec<String> {
    names_within(snap, id, snap.secure_focus)
}

/// `names_in`; `secure_focus`: values that the planner may not see are left out.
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

/// The names a person reads at a point, nearest first: those of the element there, of the row, cell or
/// button around it, and of what those are in, the window last.
fn names_at(snap: &Snapshot, (x, y): (f64, f64)) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = node_at(snap, x, y);
    // A parent chain is never longer than the tree, whatever the snapshot says.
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

/// The trash among the names at a drop point: why the drop asks, and what the question then says.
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

/// The text in a control without a name of its own, when a click on it has to be asked about. A row and a text field
/// only hold what somebody wrote.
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
    // A link or a group may hold a whole sentence that only mentions such a word; what is in a button is its name.
    is_risky_text(&name, role != "AXButton").then_some(name)
}

/// What the risk rules know of an element. A text is called what it shows when that has to be asked about, a control
/// without a name the same by the first text in it, all else by its title. Judged as it is also while a password field has the focus, when everything that is shown or
/// logged hides it: of the facts only the word of the lexicon ever leaves the rules.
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
