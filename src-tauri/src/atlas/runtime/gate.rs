//! The part of the gate that needs more than the element an action names: the person's words, the window around the
//! element, and what was typed before. `weigh` is the verdict on an action; `safety::classify` is a part of it.
//!
//! - A key is judged like the click it stands for: Return and Space by the control with the focus and the chosen entry of
//!   an open menu, Return also by the button that is the default one of the window and in a form on a web page by the
//!   risky button of that page, Delete by what is selected.
//! - Return where it sends what was written, a command for a shell, an address with data in it and a program from
//!   outside the application folders are asked about, unless the person's words ask for it (`said.rs`). They allow one
//!   message for each request.
//! - A path to open that the person did not say, and the questions of macOS about permissions and passwords
//!   (`is_macos_question`, asked before all else): never.
//!
//! The person's words are those of the running request (`Gate::said`). An action that comes without one has none.

use url::Url;

use super::ending::MAX_MESSAGE_BOX_H;
use super::*;
use crate::atlas::model::Identity;
use crate::atlas::plan::steps::is_message_app;
use crate::atlas::risky_words::tokens;
use crate::atlas::said;
use crate::atlas::walk::is_browser;

/// An installed app as the launch finds it by a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundApp {
    /// Of the bundle ("/Applications/Notes.app").
    pub path: String,
    pub bundle_id: String,
}

/// The app that opening a name starts (see `Runtime::set_app_lookup`).
pub type AppLookup = Box<dyn Fn(&str) -> Option<FoundApp> + Send>;

/// Whether a spoken yes counts now (see `Runtime::set_spoken_yes_probe`).
pub type SpokenYesProbe = Box<dyn Fn() -> bool + Send>;

/// What a spoken yes is answered with when it does not count.
pub(super) const YES_BY_HAND: &str =
    "While I keep listening, a spoken yes doesn't count. Press Return or click Allow.";

/// What a yes by voice or by a key is answered with when the question is too long for the bubble.
pub(super) const YES_IN_THE_WINDOW: &str =
    "That is too long to show here. Read all of it in the Atlas window, and click Allow there.";

/// What a yes is answered with that began before the question was there.
pub(super) const YES_TOO_EARLY: &str =
    "You began to say that before I had asked. Say it again if you mean it.";

/// What Atlas has put on the command line of a terminal and not run yet.
#[derive(Clone, Debug, Default)]
struct Typed {
    text: String,
    /// More may be there: a line of the history, the clipboard, what the shell has completed.
    unsure: bool,
    /// Something was done there that may have put a text on the line: a click, a drag, a shortcut that is not known.
    touched: bool,
    /// Atlas itself has run or emptied the line in this request.
    emptied: bool,
}

/// The names of whom a message goes to, as the window tells them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Chat {
    /// Of the field for the message and of the chosen entry in a list.
    person: Vec<String>,
    title: Vec<String>,
}

impl Chat {
    fn of(snap: &Snapshot) -> Chat {
        let telling = |text: &str| -> Vec<String> {
            let words = tokens(text).into_iter().map(|t| t.plain);
            words
                .filter(|w| !said::is_common(w) && !w.chars().all(|c| c.is_ascii_digit()))
                .filter(|w| !MESSAGE.iter().any(|m| w.starts_with(m)))
                .collect()
        };
        let is_message = |n: &&Node| is_text_role(&n.role) && message_word(&words_of(n)).is_some();
        let fields = snap
            .nodes
            .iter()
            .filter(is_message)
            .flat_map(names_by_itself);
        let chosen = selected_items(snap).filter_map(|n| names_in(snap, n.id).into_iter().next());
        let mut title = snap.nodes.first().map_or(Vec::new(), |n| telling(&n.title));
        let app = telling(&snap.app.name);
        title.retain(|w| !app.contains(w));
        Chat {
            person: fields.chain(chosen).flat_map(|n| telling(&n)).collect(),
            title,
        }
    }

    /// Whether it is the same one, although a title may also count what is new.
    fn is(&self, other: &Chat) -> bool {
        let within = |a: &[String], b: &[String]| !a.is_empty() && a.iter().all(|w| b.contains(w));
        let same = |a: &[String], b: &[String]| a == b || within(a, b) || within(b, a);
        same(&self.person, &other.person)
            && (!self.person.is_empty() || same(&self.title, &other.title))
    }
}

#[derive(Default)]
pub(super) struct Gate {
    lookup: Option<AppLookup>,
    spoken_yes: Option<SpokenYesProbe>,
    /// The final transcript of the running request and of what was said about it since, oldest first.
    pub(super) said: Vec<String>,
    typed: Typed,
    /// What Atlas has typed into a field, and into which, when it can only be that.
    draft: Option<(Identity, String)>,
    /// A message went out in this request.
    pub(super) sent: bool,
    /// The chat that was open when the request began.
    chat: Option<Chat>,
    /// Something was pasted into a script that has not run since.
    script: bool,
}

impl Gate {
    /// The person has said something: a request of its own (`follows`: about the one before).
    pub(super) fn hear(&mut self, text: &str, follows: bool) {
        if !follows {
            self.said.clear();
            self.chat = None;
        }
        self.said.push(text.to_string());
        self.sent = false;
        self.typed.emptied = false;
    }
}

/// The verdict on an action, and the question when it is not simply what the action does.
pub(super) struct Weighed {
    pub(super) risk: Risk,
    pub(super) question: Option<String>,
}

fn asks(why: RiskReason, question: String) -> Option<Weighed> {
    Some(Weighed {
        risk: Risk::Confirm(why),
        question: Some(question),
    })
}

/// `text` on one line and whole, whatever its length: the person decides about every part of it.
fn whole(text: &str) -> String {
    let lines = text
        .trim_end_matches(['\n', '\r'])
        .replace(['\n', '\r'], " \u{23ce} ");
    describe::visible(&lines)
}

/// The text an action types, and whether it takes the place of what was there.
fn typed_by(action: &Action) -> Option<(&str, bool)> {
    match action {
        Action::TypeText(t) | Action::TypeOver { text: t, .. } => Some((t, false)),
        Action::SetValue(t) | Action::ReplaceText(t) => Some((t, true)),
        _ => None,
    }
}

/// The action pastes the clipboard. `role` and `name`: of what it is on.
fn pastes(action: &Action, role: &str, name: &str) -> bool {
    match action {
        Action::Key(k) => k.cmd && k.key.eq_ignore_ascii_case("v"),
        Action::MenuPath(path) => path.last().is_some_and(|p| begins_with(p, PASTE)),
        Action::Press | Action::ClickAt { .. } => role == "AXMenuItem" && begins_with(name, PASTE),
        _ => false,
    }
}

/// The action presses a button or an entry of a menu that runs something, by a click or a key, or cmd+R, which runs a
/// script.
fn presses_run(action: &Action, role: &str, name: &str) -> bool {
    match action {
        Action::Key(k) if k.cmd => k.key.eq_ignore_ascii_case("r"),
        Action::Key(k) => {
            let key = k.key.to_ascii_lowercase();
            (is_return(&key) || key == "space") && role == "AXButton" && begins_with(name, RUN)
        }
        Action::MenuPath(path) => path.last().is_some_and(|p| begins_with(p, RUN)),
        Action::Press | Action::ClickAt { .. } => {
            matches!(role, "AXMenuItem" | "AXButton") && begins_with(name, RUN)
        }
        _ => false,
    }
}

/// The element that an action is on: for a click on a point the one there, for a key the one with the focus.
fn on<'a>(a: &ResolvedAction, snap: &'a Snapshot) -> Option<&'a Node> {
    let id = match &a.action {
        Action::Key(_) => snap.focus,
        Action::ClickAt { x, y, .. } => a.target.or_else(|| node_at(snap, *x, *y)),
        _ => a.target,
    };
    id.and_then(|id| snap.nodes.get(id.0 as usize))
}

/// The text that an action types with a line break in it, which is a return. A value that is set presses no key.
fn typed_with_return(action: &Action) -> Option<&str> {
    let (text, _) = typed_by(action).filter(|_| !matches!(action, Action::SetValue(_)))?;
    text.contains(['\n', '\r']).then_some(text)
}

/// The key that is pressed, when cmd is not held: with it a key is a shortcut, which `safety` judges.
fn bare_key(action: &Action) -> Option<(&KeyCombo, String)> {
    match action {
        Action::Key(k) if !k.cmd => Some((k, k.key.to_ascii_lowercase())),
        _ => None,
    }
}

fn is_return(key: &str) -> bool {
    matches!(key, "return" | "enter")
}

impl Runtime {
    /// Install the lookup of the app behind a name: where it is, and which one. Unset: nothing is known of it.
    pub fn set_app_lookup(&mut self, lookup: AppLookup) {
        self.gate.lookup = Some(lookup);
    }

    /// Install the check whether a spoken yes counts: only while the key is held can nobody but the person say it.
    /// Unset: it always does.
    pub fn set_spoken_yes_probe(&mut self, probe: SpokenYesProbe) {
        self.gate.spoken_yes = Some(probe);
    }

    pub(super) fn spoken_yes_counts(&self) -> bool {
        self.gate.spoken_yes.as_ref().is_none_or(|p| p())
    }

    /// Whether the app that `name` opens is one the user has denied.
    pub(super) fn opens_denied_app(&self, name: &str) -> bool {
        let found = self.gate.lookup.as_ref().and_then(|l| l(name));
        found.is_some_and(|f| self.policy.status(&f.bundle_id) == AppStatus::Denied)
    }

    /// The words of the person that an action from `source` may lean on.
    pub(super) fn words_for(&self, source: &Source) -> &[String] {
        if self.planner_active || matches!(source, Source::Say(_)) {
            &self.gate.said
        } else {
            &[]
        }
    }

    /// The verdict on `a`, for a person who has said `words`.
    pub(super) fn weigh(
        &self,
        a: &ResolvedAction,
        source: &Source,
        words: &[String],
        snap: &Snapshot,
    ) -> Weighed {
        let plain = |risk| Weighed {
            risk,
            question: None,
        };
        let risk = self.risk_by_name(a, snap);
        if matches!(risk, Risk::Block(_)) {
            return plain(risk);
        }
        // Before the rest: its question shows the whole command, whatever else speaks for asking.
        if let Some(asked) = self.command(a, words, snap) {
            return asked;
        }
        if risk != Risk::Safe {
            return plain(risk);
        }
        let by_planner = matches!(source, Source::Do(_));
        self.program(a, by_planner, words)
            .or_else(|| file_program(a, by_planner, words, snap))
            .or_else(|| self.click_by_key(a, snap))
            .or_else(|| self.sending(a, words, snap))
            .or_else(|| address(a, by_planner, words))
            .unwrap_or(plain(Risk::Safe))
    }

    /// A key that does what a click on a control does, or the Delete command of the app.
    fn click_by_key(&self, a: &ResolvedAction, snap: &Snapshot) -> Option<Weighed> {
        let node = |id: NodeId| snap.nodes.get(id.0 as usize);
        let types = typed_with_return(&a.action);
        let (name, with, at) = match (bare_key(&a.action), types) {
            (Some((_, key)), _) => (key.clone(), format!("with the key {key}"), snap.focus),
            (_, Some(_)) => ("return".into(), "with a line break".into(), a.target),
            _ => return None,
        };
        let field = at.and_then(node);
        let is_text = field.is_some_and(|n| is_text_role(&n.role) || n.role == "AXSearchField");
        if matches!(name.as_str(), "delete" | "backspace" | "forwarddelete") {
            let keypad = a.bundle_id == "com.apple.calculator";
            let gone = selected_item(snap).filter(|_| !is_text && !keypad)?;
            return asks(
                RiskReason::Lexicon("delete".to_string()),
                format!("Delete \"{}\" ({with})", name_or_role(snap, gone)),
            );
        }
        if !is_return(&name) && name != "space" {
            return None;
        }
        // In a text of several lines return is a new line.
        let by_default = is_return(&name) && field.is_none_or(|n| n.role != "AXTextArea");
        let chosen = snap
            .nodes
            .iter()
            .find(|n| n.selected && n.role == "AXMenuItem")
            .map(|n| n.id);
        let focused = at.filter(|_| field.is_some_and(|n| !is_container(n)));
        let on_page = at.filter(|_| is_return(&name));
        let pressed = focused
            .into_iter()
            .chain(chosen)
            .chain(snap.default_button.filter(|_| by_default))
            .chain(on_page.map_or(Vec::new(), |f| buttons_of_the_form(snap, f)));
        pressed
            .filter_map(|id| {
                let click = ResolvedAction {
                    action: Action::Press,
                    target: Some(id),
                    ..a.clone()
                };
                let risk = self.risk_by_name(&click, snap);
                (risk != Risk::Safe).then(|| Weighed {
                    risk,
                    question: Some(format!("Press \"{}\" ({with})", name_or_role(snap, id))),
                })
            })
            .next()
    }

    /// Return, or a line break in what is typed, where that sends it.
    fn sending(&self, a: &ResolvedAction, words: &[String], snap: &Snapshot) -> Option<Weighed> {
        let field = sends_by(a, snap)?;
        let n = snap.nodes.get(field.0 as usize)?;
        let (types, over) = typed_by(&a.action).map_or(("", false), |(t, over)| (t, over));
        let there = n.value.as_deref().filter(|v| !v.trim().is_empty());
        let drafted = || {
            let (at, text) = self.gate.draft.as_ref()?;
            (*at == anchor_of(snap, field).identity).then_some(text.as_str())
        };
        let before = there.or_else(drafted).filter(|_| !over).unwrap_or("");
        let text = format!("{before}{types}");
        let text = Some(text.as_str()).filter(|t| !t.trim().is_empty());
        if self.may_send(words, text, snap) {
            return None;
        }
        let name = name_or_role(snap, field);
        let question = match text {
            Some(text) => format!("Send in \"{name}\": {}", whole(text)),
            None => format!("Send what is written in \"{name}\""),
        };
        asks(RiskReason::Lexicon("send".to_string()), question)
    }

    /// Whether the person's words want `text` sent here: one message, which is theirs or goes to whom they named. Who
    /// names nobody means the chat that was open.
    fn may_send(&self, words: &[String], text: Option<&str>, snap: &Snapshot) -> bool {
        if self.gate.sent || !said::asks_to_send(words) {
            return false;
        }
        let chat = Chat::of(snap);
        let stayed = || self.gate.chat.as_ref().is_none_or(|c| c.is(&chat));
        text.is_some_and(|t| said::said_text(words, t))
            || said::said_one_of(words, &chat.person)
            || (chat.person.is_empty() && said::said_one_of(words, &chat.title))
            || (stayed() && (chat.person.is_empty() || !said::names_somebody(words)))
    }

    /// What is seen of the window before an action of a request is judged.
    pub(super) fn look(&mut self, a: &ResolvedAction, snap: &Snapshot) {
        if self.planner_active && self.gate.chat.is_none() {
            self.gate.chat = Some(Chat::of(snap));
        }
        // A click before the text only chose the window when the prompt is still empty.
        if typed_by(&a.action).is_some() && on(a, snap).is_some_and(at_prompt) {
            self.gate.typed.touched = false;
        }
    }

    /// An action that was found safe goes out: a message that the person's words allowed is used up.
    pub(super) fn note_sent(&mut self, a: &ResolvedAction, snap: &Snapshot) {
        self.gate.sent |= sends_by(a, snap).is_some();
    }

    /// A command for a shell or a script that would run now.
    fn command(&self, a: &ResolvedAction, words: &[String], snap: &Snapshot) -> Option<Weighed> {
        let types = typed_by(&a.action);
        let node = on(a, snap);
        let (role, name) = node.map_or(("", ""), |n| (&n.role, label_of(&n.title, &n.desc)));
        // A script is not typed line by line, and is run by a button that is the same for every script.
        if a.bundle_id == SCRIPT_EDITOR {
            let question = match types {
                Some((text, _)) => {
                    let free = text.trim().is_empty() || said::spoke_command(words, text);
                    (!free).then(|| format!("Write this script: {}", whole(text)))
                }
                None => (self.gate.script && presses_run(&a.action, role, name))
                    .then(|| "Run the script, with what was pasted into it".to_string()),
            };
            return asks(RiskReason::Command, question?);
        }
        let terminal = is_terminal(&a.bundle_id);
        let focus = snap.focus.and_then(|f| snap.nodes.get(f.0 as usize));
        let in_line = |n: &Node| is_command_line(&a.bundle_id, &Place::of(n));
        if pastes(&a.action, role, name) && (terminal || focus.is_some_and(in_line)) {
            return asks(
                RiskReason::Command,
                "Paste what was copied into the terminal (a line break in it runs it)".to_string(),
            )
            .filter(|_| !said::asks_to_paste(words));
        }
        let gate = &self.gate.typed;
        let by_button = terminal && role == "AXButton" && presses_run(&a.action, role, name);
        if !by_button && !node.map_or(terminal, in_line) {
            return None;
        }
        let clean = node.is_some_and(at_prompt);
        let before = self.still_typed(node.filter(|_| !by_button));
        let (line, unsure) = match types {
            Some((text, over)) if typed_with_return(&a.action).is_some() => {
                let before = before.filter(|_| !over);
                let line = before.map_or(String::new(), |b| b.text.clone()) + text;
                (line, gate.touched || before.is_some_and(|b| b.unsure))
            }
            None if by_button || runs_the_line(&a.action) => match before {
                Some(b) => (b.text.clone(), b.unsure || b.touched),
                None if by_button || clean => return None,
                None => {
                    let shown = node.and_then(|n| n.value.as_deref()).unwrap_or("");
                    if matches!(role, "AXTextField" | "AXComboBox") {
                        (shown.to_string(), false)
                    } else if gate.touched {
                        (String::new(), true)
                    } else {
                        let emptied = gate.emptied && shown.trim().is_empty();
                        (String::new(), !(emptied || said::wants_return(words)))
                    }
                }
            },
            _ => return None,
        };
        let question = match (unsure, line.trim().is_empty()) {
            (false, true) => return None,
            (false, false) if said::spoke_command(words, &line) => return None,
            (false, false) => format!("Run in the terminal: {}", whole(&line)),
            (true, false) => format!("Run in the terminal: {} (and more)", whole(&line)),
            (true, true) => "Run what stands on the command line".to_string(),
        };
        asks(RiskReason::Command, question)
    }

    /// What Atlas has typed on the command line, unless the screen shows that it is gone: the person ran it, say.
    fn still_typed(&self, field: Option<&Node>) -> Option<&Typed> {
        /// How much of the end of a terminal is the last line and what the shell shows around it.
        const END: usize = 400;
        let typed = &self.gate.typed;
        if typed.unsure {
            return Some(typed);
        }
        let dense = |t: &str| -> Vec<char> { t.chars().filter(|c| !c.is_whitespace()).collect() };
        let text: String = dense(&typed.text).into_iter().collect();
        let gone = field.and_then(|n| n.value.as_deref()).is_some_and(|v| {
            let shown = dense(v);
            let from = shown.len().saturating_sub(END + 2 * text.chars().count());
            !shown.is_empty() && !shown[from..].iter().collect::<String>().contains(&text)
        });
        (!text.is_empty() && !gone).then_some(typed)
    }

    /// What the action that goes out now does to the command line and to a message that is being written. `on`: the
    /// element it goes to.
    pub(super) fn note_typed(&mut self, a: &ResolvedAction, on: Option<&Anchor>) {
        self.note_draft(a, on);
        let place = on.map_or(Place::default(), |a| Place::by(&a.identity));
        let (role, name) = (place.role, place.name);
        if a.bundle_id == SCRIPT_EDITOR {
            let pasted = pastes(&a.action, role, name);
            self.gate.script = pasted || (self.gate.script && !presses_run(&a.action, role, name));
            return;
        }
        let in_line = is_command_line(&a.bundle_id, &place);
        // Its command in the menu is no part of the command line, but puts something there.
        if pastes(&a.action, role, name) && (is_terminal(&a.bundle_id) || in_line) {
            self.gate.typed.unsure = true;
            return;
        }
        let control = CONTROLS.contains(&role);
        let touches = match &a.action {
            Action::ClickAt { .. } | Action::DragAt { .. } => !control,
            Action::Press => !control && !is_text_role(role),
            Action::Key(k) => {
                k.cmd && !USUAL_SHORTCUTS.contains(&k.key.to_ascii_lowercase().as_str())
            }
            _ => false,
        };
        if touches && (in_line || (is_terminal(&a.bundle_id) && !control)) {
            self.gate.typed.touched = true;
            return;
        }
        if !in_line {
            return;
        }
        let typed = &mut self.gate.typed;
        if let Some((text, over)) = typed_by(&a.action) {
            if over {
                *typed = Typed::default();
            }
            let ran = typed_with_return(&a.action).and_then(|t| t.rfind(['\n', '\r']));
            match ran {
                // What stands behind the last line break waits.
                Some(end) => {
                    *typed = Typed {
                        text: text[end + 1..].to_string(),
                        emptied: true,
                        ..Typed::default()
                    }
                }
                None => typed.text.push_str(text),
            }
            return;
        }
        let Action::Key(k) = &a.action else { return };
        let key = k.key.to_ascii_lowercase();
        if runs_the_line(&a.action) || (k.ctrl && matches!(key.as_str(), "c" | "u")) {
            *typed = Typed {
                emptied: true,
                ..Typed::default()
            };
            return;
        }
        match key.as_str() {
            _ if k.cmd => {}
            "escape" | "esc" | "pageup" | "pagedown" => {}
            "space" if !k.ctrl => typed.text.push(' '),
            "delete" | "backspace" if !(k.ctrl || k.opt) => {
                typed.text.pop();
            }
            c if c.chars().count() == 1 && !(k.ctrl || k.opt || k.shift) => typed.text.push_str(c),
            // The history, a completion, or something in the middle of the line.
            _ => typed.unsure = true,
        }
    }

    /// What is being written in a field, as long as Atlas alone writes there.
    fn note_draft(&mut self, a: &ResolvedAction, on: Option<&Anchor>) {
        if let (Some((text, over)), Some(on)) = (typed_by(&a.action), on) {
            let sent = typed_with_return(&a.action).is_some();
            let before = self.gate.draft.take();
            let same = before.filter(|(at, _)| !over && *at == on.identity);
            let all = same.map_or(String::new(), |(_, t)| t) + text;
            self.gate.draft = (!sent).then(|| (on.identity.clone(), all));
        } else if !matches!(
            a.action,
            Action::Screenshot { .. } | Action::Hover { .. } | Action::Raise | Action::Release(_)
        ) {
            self.gate.draft = None;
        }
    }

    /// A program that is started by its path, or one that the user has denied, or from a folder where a download is.
    fn program(&self, a: &ResolvedAction, by_planner: bool, words: &[String]) -> Option<Weighed> {
        let (Action::OpenApp(name) | Action::Spotlight(name)) = &a.action else {
            return None;
        };
        let refused = |why| {
            Some(Weighed {
                risk: Risk::Block(why),
                question: None,
            })
        };
        if by_planner && name.contains('/') && !said::holds_path(words, name) {
            return refused(BlockReason::Path);
        }
        let lookup = self.gate.lookup.as_ref()?;
        let Some(app) = lookup(name) else {
            // Spotlight opens files too, and a file may be a program.
            let plain = plain_words(name);
            let known = said::said_text(words, name) || SETTINGS_PANES.contains(&plain.as_str());
            let asked = by_planner && matches!(a.action, Action::Spotlight(_)) && !known;
            let question = format!("Open what Spotlight finds for \"{}\"", whole(name));
            return asks(RiskReason::OutsideApps, question).filter(|_| asked);
        };
        if self.policy.status(&app.bundle_id) == AppStatus::Denied {
            return refused(BlockReason::DeniedApp);
        }
        let file = app.path.rsplit('/').next().unwrap_or("");
        let called = file.strip_suffix(".app").unwrap_or(file);
        let named = said::names_program(words, name) || said::names_program(words, called);
        if is_in_app_folder(&app.path) || named {
            return None;
        }
        asks(
            RiskReason::OutsideApps,
            format!("Open the program {}", whole(&app.path)),
        )
    }
}

/// Whether `path` is that of an app where apps are installed.
fn is_in_app_folder(path: &str) -> bool {
    let of_a_user = |p: &str| {
        let mut parts = p.splitn(3, '/');
        parts.next().is_some_and(|user| user != "Shared") && parts.next() == Some("Applications")
    };
    path.starts_with("/Applications/")
        || path.starts_with("/System/")
        || path.strip_prefix("/Users/").is_some_and(of_a_user)
}

/// Names of the settings of macOS, which Spotlight finds although they are no apps.
#[rustfmt::skip]
const SETTINGS_PANES: [&str; 30] = [
    "displays", "display", "sound", "wi fi", "wifi", "network", "bluetooth", "battery", "keyboard", "mouse", "trackpad",
    "printers scanners", "notifications", "focus", "screen time", "general", "appearance", "accessibility",
    "control center", "desktop dock", "wallpaper", "screen saver", "lock screen", "date time", "language region",
    "software update", "storage", "sharing", "spotlight", "siri",
];

/// Endings of files that are programs, or that install or start one.
#[rustfmt::skip]
const PROGRAMS: [&str; 17] = [
    "app", "command", "tool", "pkg", "mpkg", "dmg", "scpt", "scptd", "applescript", "workflow", "action", "terminal",
    "sh", "jar", "prefpane", "fileloc", "inetloc",
];
/// "Open" in the menus of Finder.
#[rustfmt::skip]
const OPEN: &[(&str, &str)] = &[
    ("en", "open"), ("de", "offnen"), ("fr", "ouvrir"), ("es", "abrir"), ("it", "apri"), ("pt", "abrir"), ("nl", "open"),
    ("pl", "otworz"), ("hu", "megnyitas"), ("sv", "oppna"), ("da", "abn"), ("no", "apne"), ("fi", "avaa"),
    ("cs", "otevrit"), ("ro", "deschide"), ("el", "ανοιγμα"), ("ru", "открыть"), ("uk", "відкрити"),
];
/// The folder for apps, as the title of its window.
const APP_FOLDERS: [&str; 7] = [
    "applications",
    "programme",
    "aplicaciones",
    "applicazioni",
    "aplicacoes",
    "programma s",
    "apps",
];

/// A program that is opened in Finder, and that the person has not named.
fn file_program(
    a: &ResolvedAction,
    by_planner: bool,
    words: &[String],
    snap: &Snapshot,
) -> Option<Weighed> {
    if !by_planner || a.bundle_id != "com.apple.finder" {
        return None;
    }
    let (role, label) = on(a, snap).map_or(("", ""), |n| (&n.role, label_of(&n.title, &n.desc)));
    let chosen = match &a.action {
        Action::Key(k) => {
            k.cmd && !k.shift && matches!(k.key.to_ascii_lowercase().as_str(), "o" | "down")
        }
        Action::MenuPath(path) => path.last().is_some_and(|p| begins_with(p, OPEN)),
        Action::Press => role == "AXMenuItem" && begins_with(label, OPEN),
        Action::ClickAt { count: 1, .. } => role == "AXMenuItem" && begins_with(label, OPEN),
        _ => false,
    };
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    let files: Vec<String> = match &a.action {
        _ if chosen => selected_items(snap)
            .flat_map(|n| names_in(snap, n.id))
            .collect(),
        Action::ClickAt { count, .. } if *count > 1 => {
            let up = std::iter::successors(on(a, snap), |n| n.parent.and_then(node));
            up.take(snap.nodes.len())
                .take_while(|n| !is_container(n))
                .flat_map(|n| names_in(snap, n.id))
                .collect()
        }
        _ => return None,
    };
    let title = node(NodeId(0)).map_or(String::new(), |n| plain_words(&n.title));
    let installed = APP_FOLDERS.contains(&title.as_str());
    let file = files.iter().find(|f| {
        f.rsplit_once('.').is_some_and(|(stem, ending)| {
            let ending = ending.to_lowercase();
            PROGRAMS.contains(&ending.as_str())
                && !(installed && ending == "app")
                && !said::names_program(words, stem)
        })
    })?;
    asks(
        RiskReason::OutsideApps,
        format!("Open the program {}", whole(file)),
    )
}

fn address(a: &ResolvedAction, by_planner: bool, words: &[String]) -> Option<Weighed> {
    let Action::OpenUrl(text) = &a.action else {
        return None;
    };
    // The actuator opens nothing that is no address.
    let url = Url::parse(text).ok().filter(|_| by_planner)?;
    let free = !said::carries_data(words, &url)
        || said::names_site(words, &url)
        || said::is_plain_search(&url);
    asks(
        RiskReason::Address,
        format!("Open the link {}", whole(text)),
    )
    .filter(|_| !free)
}

// ---- keys ---------------------------------------------------------------------------------

fn is_container(n: &Node) -> bool {
    CONTAINER_ROLES.contains(&n.role.as_str())
}

/// The selected files, mails, notes or rows.
fn selected_items(snap: &Snapshot) -> impl Iterator<Item = &Node> {
    let is_item = |n: &&Node| {
        let control = CONTROLS.contains(&n.role.as_str())
            || matches!(n.role.as_str(), "AXColumn" | "AXSearchField");
        n.selected && !control && !is_text_role(&n.role) && !is_container(n)
    };
    snap.nodes.iter().filter(is_item)
}

/// The one of them that the delete key would take: one that has to do with the focus.
fn selected_item(snap: &Snapshot) -> Option<NodeId> {
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    let inside = |id: NodeId, outer: NodeId| {
        let up = std::iter::successors(Some(id), |id| node(*id)?.parent);
        up.take(snap.nodes.len()).any(|id| id == outer)
    };
    let of_focus =
        |n: &&Node| (snap.focus).is_none_or(|f| f == n.id || inside(f, n.id) || inside(n.id, f));
    selected_items(snap).find(of_focus).map(|n| n.id)
}

/// The web page that `id` is on, the outermost one: a form can have its fields in frames.
fn page_of(snap: &Snapshot, id: NodeId) -> Option<NodeId> {
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    let up = std::iter::successors(node(id), |n| n.parent.and_then(node));
    let pages = up.take(snap.nodes.len()).filter(|n| n.role == "AXWebArea");
    pages.last().map(|n| n.id)
}

/// A button whose name is on the page this often belongs to the rows of a list, and not to a form.
const OF_ROWS: usize = 3;

/// The buttons that return may press in the form with `field`, a field of one line or a box to tick on a web page: a
/// browser sends the form off as its button does. Those after the field come first.
fn buttons_of_the_form(snap: &Snapshot, field: NodeId) -> Vec<NodeId> {
    let Some((n, page)) = snap.nodes.get(field.0 as usize).zip(page_of(snap, field)) else {
        return Vec::new();
    };
    let in_form = matches!(
        n.role.as_str(),
        "AXTextField" | "AXComboBox" | "AXCheckBox" | "AXRadioButton"
    );
    if !in_form || Place::of(n).searches() || sends_there(snap, field) {
        return Vec::new();
    }
    let on_page = |n: &&Node| page_of(snap, n.id) == Some(page);
    // In a mail return takes the address or goes on to the text.
    let is_called =
        |n: &Node, list: &[&str]| words_of(n).iter().any(|w| list.contains(&w.as_str()));
    let in_mail = is_called(n, &RECIPIENT)
        && (snap.nodes.iter())
            .filter(on_page)
            .any(|n| is_text_role(&n.role) && is_called(n, &SUBJECT));
    if in_mail {
        return Vec::new();
    }
    let label = |n: &Node| {
        let names = names_in(snap, n.id);
        names.first().map_or(String::new(), |n| plain_words(n))
    };
    let buttons: Vec<(NodeId, String)> = (snap.nodes.iter())
        .filter(|n| n.role == "AXButton")
        .filter(on_page)
        .map(|n| (n.id, label(n)))
        .collect();
    let alone = |l: &String| buttons.iter().filter(|(_, other)| other == l).count() < OF_ROWS;
    let (after, before): (Vec<_>, Vec<_>) = (buttons.iter())
        .filter(|(_, l)| alone(l))
        .map(|(id, _)| *id)
        .partition(|id| id.0 > field.0);
    after.into_iter().chain(before).collect()
}

// ---- return that sends --------------------------------------------------------------------

/// Apps for mail: return is a new line there.
const MAIL_APPS: [&str; 4] = [
    "com.apple.mail",
    "com.microsoft.Outlook",
    "org.mozilla.thunderbird",
    "com.readdle.",
];

/// What a field for a message is called, without accents; the beginning of a word is enough.
#[rustfmt::skip]
const MESSAGE: [&str; 27] = [
    "message", "messages", "imessage", "chat", "reply", // English, French
    "nachricht", "antworten", // German
    "repondre", "mensaje", "responder", "messaggio", "rispondi", "mensagem", // French, Spanish, Italian, Portuguese
    "beantwoorden", "wiadomosc", "uzenet", "meddelande", "besked", "viesti", // Dutch to Finnish
    "zprav", "mesaj", "μηνυμα", "сообщени", "ответить", "повідомленн", "відповісти", "compose",
];
/// A field for a search.
#[rustfmt::skip]
const SEARCH: [&str; 36] = [
    "search", "find", "filter", "suche", "suchen", "durchsuchen", "recherche", "rechercher", "buscar", "busca", "cerca",
    "cercare", "pesquisar", "zoek", "zoeken", "szukaj", "wyszukaj", "kereses", "keres", "sok", "søg", "søk", "haku", "hae",
    "hledat", "hledani", "cauta", "cautare", "αναζητηση", "поиск", "наити", "пошук", "знаити", "filtrer", "filtrar",
    "filtro",
];
/// The line for what a mail or a form is about.
#[rustfmt::skip]
const SUBJECT: [&str; 17] = [
    "subject", "betreff", "objet", "asunto", "oggetto", "assunto", "onderwerp", "temat", "targy", "amne", "emne", "aihe",
    "predmet", "subiect", "θεμα", "тема", "title",
];
/// The line for whom a mail goes to.
#[rustfmt::skip]
const RECIPIENT: [&str; 20] = [
    "to", "cc", "bcc", "recipients", "recipient", "an", "empfanger", "a", "destinataires", "destinatarios",
    "destinatari", "para", "aan", "do", "cimzett", "till", "til", "komu", "catre", "кому",
];
/// What another field of a form asks for.
#[rustfmt::skip]
const FORM: [&str; 33] = [
    "name", "nom", "prenom", "nombre", "nome", "cognome", "naam", "imie", "nazwisko", "nev", "namn", "navn", "nimi",
    "jmeno", "nume", "ονομα", "имя", "імя", "nachname", "vorname", "email", "mail", "courriel", "correo", "phone",
    "telephone", "telefon", "telefono", "telefone", "telefoon", "телефон", "company", "firma",
];

/// The names that an element has itself.
fn names_by_itself(n: &Node) -> impl Iterator<Item = String> + '_ {
    [&n.title, &n.desc].into_iter().cloned()
}

fn words_of(n: &Node) -> Vec<String> {
    let name = format!("{} {}", n.title, n.desc);
    tokens(&name).into_iter().map(|t| t.plain).collect()
}

/// Where among `words` the one is that makes them the name of a field for messages.
fn message_word(words: &[String]) -> Option<usize> {
    let is_one = |w: &String| MESSAGE.iter().any(|m| w.starts_with(m));
    words.iter().position(is_one)
}

/// Whether a field with this name is for something else than a message, although it speaks of messages: "Search
/// messages", "Message body". Whoever a message goes to can be called anything: "Message Search Team".
fn is_another_field(name: &str, words: &[String]) -> bool {
    let other = |w: &String| {
        let w = w.as_str();
        SEARCH.contains(&w) || SUBJECT.contains(&w) || matches!(w, "body" | "name" | "address")
    };
    let Some(at) = message_word(words) else {
        return words.iter().any(other);
    };
    let behind = words.len() == at + 2 && !name.contains(['#', '@']) && other(&words[at + 1]);
    let reply_to = words.len() <= 3 && words.starts_with(&["reply".into(), "to".into()]);
    words[..at].iter().any(other) || behind || reply_to
}

/// The field where `a` presses return, by the key or by a line break, when that sends what was written there.
fn sends_by(a: &ResolvedAction, snap: &Snapshot) -> Option<NodeId> {
    // With shift or option it is a new line everywhere.
    let by_key =
        bare_key(&a.action).is_some_and(|(k, name)| is_return(&name) && !(k.shift || k.opt));
    let field = if by_key {
        snap.focus
    } else {
        typed_with_return(&a.action).and(a.target)
    };
    field.filter(|f| sends_there(snap, *f))
}

/// Whether return in `field` sends what was written there.
fn sends_there(snap: &Snapshot, field: NodeId) -> bool {
    let Some(n) = snap.nodes.get(field.0 as usize) else {
        return false;
    };
    let name = format!("{} {}", n.title, n.desc);
    let words = words_of(n);
    let (lines, line) = (n.role == "AXTextArea", n.role == "AXTextField");
    let searches = n.subrole.as_deref() == Some("AXSearchField");
    if !(lines || line) || searches || is_another_field(&name, &words) {
        return false;
    }
    let message = message_word(&words);
    let app = &snap.app;
    let for_mail = MAIL_APPS.iter().any(|m| app.bundle_id.starts_with(m));
    if is_message_app(app) && !for_mail {
        return lines || message.is_some() || words.is_empty();
    }
    // "Message Kim" is no field of a form, whatever is beside it.
    let to_somebody = || {
        let next = message.and_then(|at| tokens(&name).into_iter().nth(at + 1));
        next.is_some_and(|t| t.is_a_name() || name.contains(['#', '@']))
    };
    let on_page = is_browser(&app.bundle_id);
    !for_mail
        && ((message.is_some() && (to_somebody() || !is_in_a_form(snap, field)))
            || (on_page && lines && send_button_beside(snap, n)))
}

/// Whether the page has fields that a form has, a name or an address: then a button sends what is in `field`.
fn is_in_a_form(snap: &Snapshot, field: NodeId) -> bool {
    let here = page_of(snap, field);
    snap.nodes.iter().any(|n| {
        let asks_for = |w: &String| FORM.contains(&w.as_str()) || SUBJECT.contains(&w.as_str());
        n.id != field
            && n.role == "AXTextField"
            && !Place::of(n).searches()
            && words_of(n).iter().any(asks_for)
            && page_of(snap, n.id) == here
    })
}

/// Whether a button that sends stands on the line of the low box `field`.
fn send_button_beside(snap: &Snapshot, field: &Node) -> bool {
    /// Points between the two at most.
    const NEAR: f64 = 120.0;
    let Some(f) = field.frame.filter(|f| f.h <= MAX_MESSAGE_BOX_H) else {
        return false;
    };
    snap.nodes.iter().any(|n| {
        let Some(b) = n.frame.filter(|_| n.role == "AXButton") else {
            return false;
        };
        let middle = b.y + b.h / 2.0;
        let apart = (b.x - f.x - f.w).max(f.x - b.x - b.w);
        let on_line = middle >= f.y && middle <= f.y + f.h && apart <= NEAR;
        on_line
            && facts_of(snap, Some(n.id))
                .is_some_and(|f| is_risky_label(&f.title) || is_risky_label(&f.desc))
    })
}

// ---- commands -----------------------------------------------------------------------------

const SCRIPT_EDITOR: &str = "com.apple.ScriptEditor2";

fn label_of<'a>(title: &'a str, desc: &'a str) -> &'a str {
    if title.trim().is_empty() {
        desc
    } else {
        title
    }
}

fn is_terminal(bundle_id: &str) -> bool {
    TERMINALS.iter().any(|t| bundle_id.starts_with(t))
}

/// "Paste" in a menu, by language.
#[rustfmt::skip]
const PASTE: &[(&str, &str)] = &[
    ("en", "paste"), ("de", "einsetzen"), ("de", "einfugen"), ("fr", "coller"), ("es", "pegar"), ("it", "incolla"),
    ("pt", "colar"), ("nl", "plak"), ("pl", "wklej"), ("hu", "beillesztes"), ("sv", "klistra"), ("da", "indsæt"),
    ("no", "lim"), ("fi", "sijoita"), ("cs", "vlozit"), ("ro", "lipeste"), ("el", "επικολληση"), ("ru", "вставить"),
    ("uk", "вставити"),
];
/// "Run" on a button or in a menu.
#[rustfmt::skip]
const RUN: &[(&str, &str)] = &[
    ("en", "run"), ("de", "ausfuhren"), ("de", "skript"), ("fr", "executer"), ("fr", "lancer"), ("es", "ejecutar"),
    ("it", "esegui"), ("pt", "executar"), ("nl", "voer"), ("pl", "uruchom"), ("hu", "futtatas"), ("sv", "kor"),
    ("da", "kør"), ("no", "kjør"), ("fi", "suorita"), ("cs", "spustit"), ("ro", "executa"), ("ro", "ruleaza"),
    ("el", "εκτελεση"), ("ru", "запустить"), ("ru", "выполнить"), ("uk", "запустити"), ("uk", "виконати"),
];
/// "Terminal", as the pane of an editor is called.
const TERMINAL_PANE: [&str; 5] = ["terminal", "терминал", "термінал", "τερματικο", "paate"];

/// Whether the first word of `name` is one of `list`.
fn begins_with(name: &str, list: &[(&str, &str)]) -> bool {
    let first = tokens(name).into_iter().next();
    first.is_some_and(|t| list.iter().any(|(_, w)| t.plain == *w))
}

/// Elements that do what they are called, and put nothing on a command line.
#[rustfmt::skip]
const CONTROLS: [&str; 9] = [
    "AXButton", "AXCheckBox", "AXMenuItem", "AXMenuBarItem", "AXMenuButton", "AXPopUpButton", "AXRadioButton", "AXTab",
    "AXScrollBar",
];

/// Shortcuts with cmd that put nothing on a command line: copy, tabs and windows, find, clear, the size of the text.
#[rustfmt::skip]
const USUAL_SHORTCUTS: [&str; 30] = [
    "c", "t", "n", "w", "k", "f", "g", "a", "s", "q", "h", "m", "tab", "space", "return", "enter", "+", "-", "=", "0", "1",
    "2", "3", "4", "5", "6", "7", "8", "9", ",",
];

/// What tells a command line from another field.
#[derive(Default)]
struct Place<'a> {
    role: &'a str,
    subrole: Option<&'a str>,
    name: &'a str,
}

impl<'a> Place<'a> {
    fn of(n: &'a Node) -> Place<'a> {
        Place {
            role: &n.role,
            subrole: n.subrole.as_deref(),
            name: label_of(&n.title, &n.desc),
        }
    }

    fn by(id: &'a Identity) -> Place<'a> {
        Place {
            role: &id.role,
            subrole: id.subrole.as_deref(),
            name: label_of(&id.title, &id.desc),
        }
    }

    fn searches(&self) -> bool {
        self.role == "AXSearchField"
            || self.subrole == Some("AXSearchField")
            || tokens(self.name)
                .iter()
                .any(|t| SEARCH.contains(&t.plain.as_str()))
    }
}

/// Whether what is typed there goes to a shell: in an app for that everything but a control and a search, and in an
/// editor the pane called after one.
fn is_command_line(bundle_id: &str, place: &Place) -> bool {
    if is_terminal(bundle_id) {
        return !CONTROLS.contains(&place.role)
            && (place.role == "AXTextArea" || !place.searches());
    }
    let mut first = tokens(place.name).into_iter().take(2);
    place.role == "AXTextArea"
        && !is_browser(bundle_id)
        && first.any(|t| TERMINAL_PANE.contains(&t.plain.as_str()))
}

/// Whether a terminal shows an empty line behind its prompt.
fn at_prompt(n: &Node) -> bool {
    let shown = n.value.as_deref().unwrap_or("").trim_end();
    n.role == "AXTextArea" && shown.ends_with(['$', '%', '#', '>', '❯', '➜', '✗', '→', 'λ', '»'])
}

/// Return, by any of its keys.
fn runs_the_line(action: &Action) -> bool {
    bare_key(action).is_some_and(|(k, key)| {
        is_return(&key) || (k.ctrl && matches!(key.as_str(), "m" | "j" | "o"))
    })
}

// ---- the questions of macOS ---------------------------------------------------------------

/// The processes that show them.
const MACOS_ASKS: [&str; 6] = [
    "com.apple.SecurityAgent",
    "com.apple.UserNotificationCenter",
    "com.apple.accessibility.universalAccessAuthWarn",
    "com.apple.coreservices.uiagent",
    "com.apple.LocalAuthentication.UIAgent",
    "com.apple.loginwindow",
];
const SETTINGS: &str = "com.apple.systempreferences";

/// "Privacy & Security" in the settings, one line per language.
#[rustfmt::skip]
const PRIVACY: &[(&str, &str)] = &[
    ("en", "privacy security"),
    ("en", "security privacy"),
    ("de", "datenschutz sicherheit"),
    ("fr", "confidentialite et securite"),
    ("es", "privacidad y seguridad"),
    ("it", "privacy e sicurezza"),
    ("pt", "privacidade e seguranca"),
    ("nl", "privacy en beveiliging"),
    ("pl", "prywatnosc i ochrona"),
    ("hu", "adatvedelem es biztonsag"),
    ("sv", "integritet och sakerhet"),
    ("da", "anonymitet og sikkerhed"),
    ("no", "personvern og sikkerhet"),
    ("fi", "tietosuoja ja suojaus"),
    ("cs", "soukromi a zabezpeceni"),
    ("ro", "confidentialitate si securitate"),
    ("el", "απορρητο και ασφαλεια"),
    ("ru", "конфиденциальность и безопасность"),
    ("uk", "приватність і безпека"),
];
/// The buttons there that let something in.
#[rustfmt::skip]
const LETS_IN: &[(&str, &str)] = &[
    ("en", "allow"), ("en", "open anyway"), ("en", "add"),
    ("de", "erlauben"), ("de", "dennoch offnen"), ("de", "trotzdem offnen"), ("de", "hinzufugen"),
    ("fr", "autoriser"), ("fr", "ouvrir quand meme"), ("fr", "ajouter"),
    ("es", "permitir"), ("es", "abrir igualmente"), ("es", "anadir"),
    ("it", "consenti"), ("it", "apri comunque"), ("it", "aggiungi"),
    ("pt", "permitir"), ("pt", "abrir mesmo assim"), ("pt", "adicionar"),
    ("nl", "sta toe"), ("nl", "open toch"), ("nl", "voeg toe"),
    ("pl", "pozwalaj"), ("pl", "otworz mimo to"), ("pl", "dodaj"),
    ("hu", "engedelyezes"), ("hu", "megnyitas mindenkeppen"), ("hu", "hozzaadas"),
    ("sv", "tillat"), ("sv", "oppna anda"), ("sv", "lagg till"),
    ("da", "tillad"), ("no", "tillat"), ("fi", "salli"), ("cs", "povolit"), ("ro", "permiteti"),
    ("el", "επιτρεπεται"), ("ru", "разрешить"), ("uk", "дозволити"),
];

fn plain_words(text: &str) -> String {
    let words: Vec<String> = tokens(text).into_iter().map(|t| t.plain).collect();
    words.join(" ")
}

/// Whether the settings show the switches for what an app may do.
fn is_privacy_pane(snap: &Snapshot) -> bool {
    let called = |n: &str| {
        let n = plain_words(n).replace(" and ", " ");
        PRIVACY.iter().any(|(_, p)| n.starts_with(p))
    };
    snap.nodes.iter().enumerate().any(|(i, n)| {
        let names_the_pane = i == 0 || n.role == "AXWindow" || n.selected;
        names_the_pane
            && (n.identifier.contains("PrivacySecurity")
                || names_in(snap, n.id).iter().any(|n| called(n)))
    })
}

/// Whether `a` would answer a question of macOS about a permission or a password, or turn one of its switches.
pub(super) fn is_macos_question(a: &ResolvedAction, snap: &Snapshot) -> bool {
    let only_looks = matches!(
        a.action,
        Action::OpenApp(_)
            | Action::OpenUrl(_)
            | Action::Spotlight(_)
            | Action::Screenshot { .. }
            | Action::Hover { .. }
            | Action::Release(_)
            | Action::Scroll { .. }
            | Action::ScrollBy { .. }
    );
    if only_looks {
        return false;
    }
    let app = snap.app.bundle_id.as_str();
    if MACOS_ASKS.contains(&app) {
        return true;
    }
    if app != SETTINGS || !is_privacy_pane(snap) {
        return false;
    }
    let presses = |k: &str| is_return(k) || k == "space";
    let at = match &a.action {
        Action::Key(_) => match bare_key(&a.action) {
            Some((_, key)) if presses(&key) => snap.focus,
            _ => return false,
        },
        Action::ClickAt { x, y, .. } => a.target.or_else(|| node_at(snap, *x, *y)),
        Action::DragAt { from, .. } => node_at(snap, from.0, from.1),
        _ => a.target,
    };
    let node = |id: NodeId| snap.nodes.get(id.0 as usize);
    // Where it is not known what is hit it may be a switch.
    let Some(n) = at.and_then(node) else {
        return !matches!(a.action, Action::MenuPath(_));
    };
    let by_default = snap
        .default_button
        .filter(|_| matches!(a.action, Action::Key(_)));
    let hit = [Some(n), n.parent.and_then(node), by_default.and_then(node)];
    hit.into_iter().flatten().any(|n| match n.role.as_str() {
        "AXCheckBox" | "AXSwitch" | "AXRadioButton" | "AXPopUpButton" => true,
        "AXButton" => names_in(snap, n.id).iter().any(|name| {
            let name = format!("{} ", plain_words(name));
            LETS_IN
                .iter()
                .any(|(_, w)| name.starts_with(&format!("{w} ")))
        }),
        _ => false,
    })
}
