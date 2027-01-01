//! AX tree walker: a bounded snapshot of a window, what is in view read first. Generic over `AxNodeSource`, so
//! the tests run it against a fake; `mac/ax.rs` is the real source.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::model::{AppRef, Node, NodeId, PageState, Rect, Snapshot, SnapshotId};

/// Upper bound for one AX read (`AXUIElementSetMessagingTimeout` on the reader).
pub const READ_SLICE_MS: u64 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadErr {
    Timeout,
    Gone,
    Unsupported,
    Denied,
    Other(i32),
}

/// `actions` holds the raw AX names (`AXPress`, ...).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawAttrs {
    pub role: String,
    pub subrole: Option<String>,
    pub title: String,
    pub desc: String,
    pub identifier: String,
    pub value: Option<String>,
    pub actions: Vec<String>,
    pub selected: bool,
    pub focused: bool,
    pub frame: Option<Rect>,
    /// The name or the actions got no answer in time, and are left out.
    pub late: bool,
}

pub trait AxNodeSource {
    type El: Clone;
    fn root(&self, pid: i32) -> Result<Self::El, ReadErr>;
    fn read(&self, el: &Self::El, deadline: Instant) -> Result<RawAttrs, ReadErr>;
    fn children(&self, el: &Self::El, deadline: Instant) -> Result<Vec<Self::El>, ReadErr>;
    /// Hash of the element (CFHash on macOS): one element always has one key.
    fn key(&self, el: &Self::El) -> u64;
    /// CFEqual on macOS: different elements can share a CFHash.
    fn same(&self, _a: &Self::El, _b: &Self::El) -> bool {
        true
    }
    fn focused(&self, pid: i32, deadline: Instant) -> FocusProbe<Self::El>;
    /// Only used to attach a focused element the walk did not reach.
    fn parent(&self, _el: &Self::El, _deadline: Instant) -> Option<Self::El> {
        None
    }
    /// Which children of `el` the app itself says are in view. Asked only of an element with more than
    /// `MANY_KIDS`, and not simply believed (`Walker::out_of_view`).
    fn in_view(&self, _el: &Self::El, _deadline: Instant) -> Result<InView<Self::El>, ReadErr> {
        Err(ReadErr::Unsupported)
    }
    /// All that is in view anywhere in the web page `page`, as the page itself says; no more than `most`. Not
    /// simply believed (`Walker::ask_pages`).
    fn seen_in_page(
        &self,
        _page: &Self::El,
        _most: usize,
        _deadline: Instant,
    ) -> Result<Vec<Self::El>, ReadErr> {
        Err(ReadErr::Unsupported)
    }
    /// Whether the web page `page` says that it is loaded, `false` also when it does not answer in time; `None` when it
    /// does not say.
    fn page_loaded(&self, _page: &Self::El, _deadline: Instant) -> Option<bool> {
        None
    }
    /// The button that Return presses in `window`, a window or a sheet; `None` also when it does not answer in time.
    fn default_button(&self, _window: &Self::El, _deadline: Instant) -> Option<Self::El> {
        None
    }
}

pub const MANY_KIDS: usize = 40;

/// The pages of a window get this long to say what is in view in them, the look at what was not read included.
pub const PAGE_SLICE_MS: u64 = 100;
/// More elements than this are not looked at when a page names ones that were not read.
const PAGE_LOOKS: usize = 40;

#[derive(Clone, Debug)]
pub struct InView<E> {
    /// The children the answer is about (the rows of a table, not its header); `None`: all of them.
    pub of: Option<Vec<E>>,
    pub shown: Vec<E>,
}

/// Slack on top of `WalkBudget::max_depth` for the `parent` calls spent climbing from the focused
/// element to a walked node (each is an AX round trip).
const FOCUS_CLIMB_SLACK: usize = 25;
/// The climb's own time budget, in read slices, on top of the per-call slice: a busy app answering
/// every `parent` call at the limit cannot hold the snapshot for dozens of slices.
const FOCUS_CLIMB_SLICES: u32 = 4;

/// How often `resolve_focus` asks for the focus before an unreadable one counts as secure.
const FOCUS_PROBES: usize = 3;

/// `RawAttrs::focused` is not used for this: windows expose `AXFocused = true` too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusProbe<E> {
    Nothing,
    /// `secure` is OR'd into `secure_focus`, so a probe that saw a password field can never be overruled
    /// by a later, failed or different read.
    Element {
        el: E,
        secure: bool,
    },
    /// The focused element could not be determined (any other error): fail closed.
    Unreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkBudget {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub total: Duration,
    pub read_slice: Duration,
}

impl Default for WalkBudget {
    fn default() -> Self {
        // A busy Mail or Finder window is a few hundred elements; 1500 nodes / 40 levels cover
        // dense web areas, and 2 s bounds a walk through an app that answers slowly.
        WalkBudget {
            max_nodes: 1500,
            max_depth: 40,
            total: Duration::from_millis(2_000),
            read_slice: Duration::from_millis(READ_SLICE_MS),
        }
    }
}

pub trait WalkClock {
    fn now(&self) -> Instant;
    fn now_ms(&self) -> u64;
}

pub struct SystemWalkClock;

impl WalkClock for SystemWalkClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

struct Met<E> {
    el: E,
    /// `None`: it could not be read, or it is in the snapshot already.
    attrs: Option<RawAttrs>,
    /// `None`: not asked.
    kids: Option<Vec<E>>,
    /// The kids were too deep to be read here, and may be in view.
    too_deep: bool,
    region: usize,
    /// It is in view, and holds nothing.
    seen: bool,
    /// Its name came too late, or nothing is known about what is in it.
    open: bool,
}

/// A part of the window that scrolls by itself or lies above the rest: what is seen in one says nothing about
/// the places in another. The first one is the window.
#[derive(Default)]
struct Region {
    outer: usize,
    page: Option<usize>,
    /// Something the app placed itself is in view, and holds nothing.
    saw: bool,
    missing: bool,
    /// Something that may be in view is missing.
    open: bool,
    /// Where the region itself was read, the first and the last thing seen in it, and the first and the last out
    /// of view: a header that stays does not show that a page moves.
    marks: [Option<(usize, Rect)>; 5],
}

impl Region {
    fn mark(&mut self, at: usize, frame: Option<Rect>, out: bool) {
        let first = if out { 3 } else { 1 };
        let n = first + usize::from(self.marks[first].is_some());
        self.marks[n] = frame.map(|f| (at, f));
    }
}

/// Where the children of an element are.
#[derive(Clone, Copy)]
struct Place {
    depth: usize,
    /// The part of the screen they can be seen in; `None`: not known.
    clip: Option<Rect>,
    /// Out of view, as far as is known: read later.
    hidden: bool,
    /// The element itself is out of view by its own frame.
    out: bool,
    /// The element itself is in view by its own frame, and the app placed it.
    shown: bool,
    /// Its children are out of view, read or not.
    known: bool,
    region: usize,
}

/// Left for when all that is in view was read.
enum Later<E> {
    Inside(usize, Place),
    /// An element the app says is out of view, with the place it is in, and whether that is known (a row).
    Unread(E, Place, bool),
}

/// These hide what reaches beyond them.
const CLIPS: [&str; 2] = ["AXScrollArea", "AXWebArea"];
/// These open above the window and may reach beyond it.
pub(super) const FLOATS: [&str; 5] = ["AXSheet", "AXDialog", "AXPopover", "AXMenu", "AXWindow"];
/// The parts of a list: nothing in them is seen when they are not. Not on a web page: the head of a table may
/// stay in view.
const ROWS: [&str; 2] = ["AXRow", "AXCell"];
/// Drawn by the system, which places them right even when the app does not know its places.
const WINDOW_CONTROLS: [&str; 4] = [
    "AXCloseButton",
    "AXMinimizeButton",
    "AXZoomButton",
    "AXFullScreenButton",
];

/// How often the app was asked which children are in view, for the log. Numbers only.
#[derive(Default)]
struct Asked {
    asked: usize,
    answered: usize,
    used: usize,
    pages: usize,
    named: usize,
    left_out: usize,
    looked: usize,
    pages_used: usize,
    pages_ms: u128,
}

fn sized(frame: Option<Rect>) -> Option<Rect> {
    frame.filter(|f| f.w > 0.0 && f.h > 0.0)
}

/// The part of `a` inside `b`. An edge of one point is nothing: nobody can see or click that.
fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (w, h) = (
        (a.x + a.w).min(b.x + b.w) - x,
        (a.y + a.h).min(b.y + b.h) - y,
    );
    (w > 1.0 && h > 1.0).then_some(Rect { x, y, w, h })
}

/// `None`: not known. An element without a size may still hold something that has one.
fn is_in_view(frame: Option<Rect>, clip: Option<Rect>) -> Option<bool> {
    Some(overlap(sized(frame)?, clip?).is_some())
}

/// `is_in_view` for something on a web page. Chrome cuts what lies below the view to no height, at its lower edge. No
/// height anywhere else is that of a box around something in view, such as a link around a picture.
pub(super) fn is_in_page_view(frame: Option<Rect>, clip: Option<Rect>) -> Option<bool> {
    let below = |f: Rect, c: Rect| f.w > 0.0 && f.h == 0.0 && (f.y - c.y - c.h).abs() <= 1.0;
    if frame.zip(clip).is_some_and(|(f, c)| below(f, c)) {
        return Some(false);
    }
    is_in_view(frame, clip)
}

pub(super) fn clip_inside(role: &str, frame: Option<Rect>, clip: Option<Rect>) -> Option<Rect> {
    let clips = CLIPS.contains(&role);
    match (sized(frame), clip) {
        (own, _) if FLOATS.contains(&role) => own,
        (Some(own), Some(outer)) if clips => overlap(own, outer).or(clip),
        (Some(own), None) if clips => Some(own),
        _ => clip,
    }
}

struct Walker<'a, S: AxNodeSource> {
    source: &'a S,
    budget: &'a WalkBudget,
    clock: &'a dyn WalkClock,
    deadline: Instant,
    nodes: Vec<Node>,
    /// The element behind each node, same index as `nodes` (the actuator acts on these).
    elements: Vec<S::El>,
    /// Every element whose read was attempted (also failed ones: never retried), in the order of reading.
    met: Vec<Met<S::El>>,
    met_of_key: HashMap<u64, Vec<usize>>,
    /// What may still hold something in view.
    doubtful: VecDeque<Later<S::El>>,
    /// What does not.
    later: VecDeque<Later<S::El>>,
    /// All that may be in view was read: the rest is read depth-first.
    rest: bool,
    asked: Asked,
    /// The app did not answer in time what is in view: not asked again.
    silent: bool,
    reads: usize,
    full: bool,
    node_of_key: HashMap<u64, Vec<NodeId>>,
    focus: Option<NodeId>,
    secure_focus: bool,
    complete: bool,
    /// The node or depth budget, or a read that got no answer in time, left something out.
    cut: bool,
    regions: Vec<Region>,
    /// The app was wrong about its rows. It counts when something is missing.
    doubt: bool,
    /// The walk did not come to the focus, which may be in view: what is around it may be missing as well.
    focus_unreached: bool,
    out_of_time: bool,
    /// `walk_in_time`: the deadline holds for the focus too.
    in_time: bool,
}

impl<S: AxNodeSource> Walker<'_, S> {
    fn next_deadline(&mut self) -> Option<Instant> {
        let now = self.clock.now();
        if self.out_of_time || now >= self.deadline {
            self.out_of_time = true;
            self.complete = false;
            return None;
        }
        Some(now + self.budget.read_slice.min(self.deadline - now))
    }

    fn is_same(&self, a: &S::El, b: &S::El) -> bool {
        self.source.key(a) == self.source.key(b) && self.source.same(a, b)
    }

    fn met_at(&self, el: &S::El) -> Option<usize> {
        let at = self.met_of_key.get(&self.source.key(el))?;
        at.iter()
            .copied()
            .find(|i| self.source.same(&self.met[*i].el, el))
    }

    fn node_of(&self, el: &S::El) -> Option<NodeId> {
        let ids = self.node_of_key.get(&self.source.key(el))?;
        ids.iter()
            .copied()
            .find(|id| self.source.same(&self.elements[id.0 as usize], el))
    }

    /// `known`: it is out of view.
    fn lost(&mut self, known: bool, region: usize) {
        self.cut = true;
        self.missing(known, region);
    }

    fn missing(&mut self, known: bool, region: usize) {
        self.complete = false;
        self.regions[region].missing = true;
        self.regions[region].open |= !known;
    }

    fn view_cut(&self) -> bool {
        self.regions.iter().any(|r| r.open)
    }

    fn read(&mut self, el: &S::El, known: bool, region: usize) -> Option<usize> {
        if self.reads >= self.budget.max_nodes {
            self.full = true;
            self.lost(known, region);
            return None;
        }
        let Some(deadline) = self.next_deadline() else {
            self.lost(known, region);
            return None;
        };
        let attrs = match self.source.read(el, deadline) {
            Ok(a) => Some(a),
            Err(e) => {
                self.cut |= e == ReadErr::Timeout;
                self.missing(known, region);
                None
            }
        };
        if attrs.as_ref().is_some_and(|a| a.late) {
            self.lost(known, region);
        }
        let (at, got) = (self.met.len(), attrs.is_some());
        let key = self.source.key(el);
        self.met_of_key.entry(key).or_default().push(at);
        self.met.push(Met {
            el: el.clone(),
            attrs,
            kids: None,
            too_deep: false,
            region,
            seen: false,
            open: true,
        });
        self.reads += usize::from(got);
        got.then_some(at)
    }

    fn push_node(&mut self, el: &S::El, attrs: RawAttrs, parent: Option<NodeId>) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        let key = self.source.key(el);
        self.node_of_key.entry(key).or_default().push(id);
        let mut actions: Vec<String> = Vec::new();
        for raw in &attrs.actions {
            if let Some(short) = short_action(raw) {
                if !actions.iter().any(|a| a == short) {
                    actions.push(short.to_string());
                }
            }
        }
        self.nodes.push(Node {
            id,
            parent,
            children: Vec::new(),
            role: attrs.role,
            subrole: attrs.subrole,
            title: attrs.title,
            desc: attrs.desc,
            identifier: attrs.identifier,
            value: attrs.value,
            actions,
            selected: attrs.selected,
            frame: attrs.frame,
        });
        self.elements.push(el.clone());
        if let Some(p) = parent {
            self.nodes[p.0 as usize].children.push(id);
        }
        id
    }

    fn focus_until(&self, most: Duration) -> Instant {
        let end = self.clock.now() + most;
        if self.in_time {
            end.min(self.deadline)
        } else {
            end
        }
    }

    fn is_late(&self) -> bool {
        self.in_time && self.clock.now() >= self.deadline
    }

    fn default_button(&self) -> Option<NodeId> {
        let sheets = self.nodes.iter().rev().filter(|n| n.role == "AXSheet");
        let window = self.nodes.first()?;
        let in_front = sheets.map(|n| n.id).next().unwrap_or(window.id);
        let until = self.focus_until(self.budget.read_slice);
        let button = self
            .source
            .default_button(&self.elements[in_front.0 as usize], until)?;
        self.node_of(&button)
    }

    /// Deliberately outside the global deadline: not knowing whether the focus is a password field is worse than
    /// overrunning by one slice, and an unanswered read fails closed. `walk_in_time` keeps to the deadline.
    fn resolve_focus(&mut self, pid: i32) {
        // An app that is busy opening a sheet does not answer in time: asked again before it counts.
        let mut probe = FocusProbe::Unreadable;
        for _ in 0..FOCUS_PROBES {
            if self.is_late() {
                break;
            }
            let slice = self.focus_until(self.budget.read_slice);
            probe = self.source.focused(pid, slice);
            if !matches!(probe, FocusProbe::Unreadable) {
                break;
            }
        }
        match probe {
            FocusProbe::Nothing => {}
            FocusProbe::Unreadable => self.secure_focus = true,
            FocusProbe::Element { el, secure } => {
                if let Some(id) = self.node_of(&el) {
                    let n = &self.nodes[id.0 as usize];
                    let subrole = n
                        .subrole
                        .clone()
                        .map_or(AttrProbe::Missing, AttrProbe::Text);
                    self.focus = Some(id);
                    self.secure_focus =
                        secure || secure_role_decision(&AttrProbe::Text(n.role.clone()), &subrole);
                } else {
                    // A password field outside the snapshot must still block typing.
                    match self.read_with_one_retry(&el) {
                        Ok(attrs) => {
                            let window = self.regions[0].marks[0].map(|(_, f)| f);
                            let in_view = is_in_view(attrs.frame, window) != Some(false);
                            let subrole = attrs
                                .subrole
                                .clone()
                                .map_or(AttrProbe::Missing, AttrProbe::Text);
                            self.secure_focus = secure
                                || secure_role_decision(
                                    &AttrProbe::Text(attrs.role.clone()),
                                    &subrole,
                                );
                            let alone = self.attach_focus_chain(el, attrs);
                            self.focus_unreached = in_view && !alone;
                        }
                        Err(_) => {
                            self.secure_focus = true;
                            self.focus_unreached = true;
                        }
                    }
                }
            }
        }
    }

    /// A `Timeout` is a busy app, not a verdict.
    fn read_with_one_retry(&self, el: &S::El) -> Result<RawAttrs, ReadErr> {
        let mut result = Err(ReadErr::Timeout);
        for _ in 0..2 {
            if self.is_late() {
                break;
            }
            let slice = self.focus_until(self.budget.read_slice);
            result = self.source.read(el, slice);
            if result != Err(ReadErr::Timeout) {
                break;
            }
        }
        result
    }

    /// Nothing is added unless the whole chain resolves, so there are never orphan nodes.
    /// True when nothing is missing around the focus: it is Finder's rename box.
    fn attach_focus_chain(&mut self, focus: S::El, attrs: RawAttrs) -> bool {
        self.try_attach_focus_chain(focus, attrs)
            .unwrap_or_else(|why| {
                // The focus stays out of the snapshot: say why, since a typing refusal follows from it.
                crate::atlas::logfile::line(&format!("[atlas-ax] focus chain not attached: {why}"));
                false
            })
    }

    fn try_attach_focus_chain(
        &mut self,
        focus: S::El,
        attrs: RawAttrs,
    ) -> Result<bool, &'static str> {
        let mut rename_box = false;
        let mut chain: Vec<S::El> = vec![focus];
        let climb_deadline = self.focus_until(self.budget.read_slice * FOCUS_CLIMB_SLICES);
        let max_steps = self.budget.max_depth + FOCUS_CLIMB_SLACK;
        let attach_to = loop {
            if chain.len() > max_steps {
                return Err("too many levels");
            }
            let now = self.clock.now();
            if now >= climb_deadline {
                return Err("out of time");
            }
            let slice = now + self.budget.read_slice.min(climb_deadline - now);
            let Some(parent) = self.source.parent(chain.last().unwrap(), slice) else {
                // Finder's rename box hangs on the application itself, outside every window: it goes under the
                // window.
                let top = chain.last().unwrap();
                if chain.len() > 1
                    && matches!(self.read_with_one_retry(top), Ok(a) if a.role == "AXApplication")
                {
                    chain.pop();
                    // More than the focus itself: it is in another window.
                    if chain.len() > 1 {
                        return Err("in another window");
                    }
                    rename_box = true;
                    break NodeId(0);
                }
                return Err("a parent could not be read");
            };
            if let Some(id) = self.node_of(&parent) {
                break id;
            }
            if chain.iter().any(|c| self.is_same(c, &parent)) {
                return Err("a parent cycle");
            }
            chain.push(parent);
        };
        let mut all_attrs: Vec<RawAttrs> = Vec::with_capacity(chain.len());
        for el in chain.iter().skip(1).rev() {
            match self.read_with_one_retry(el) {
                Ok(a) => all_attrs.push(a),
                Err(_) => return Err("an ancestor could not be read"),
            }
        }
        all_attrs.push(attrs);
        let mut parent = attach_to;
        for (el, a) in chain
            .iter()
            .skip(1)
            .rev()
            .chain(chain.first())
            .zip(all_attrs)
        {
            parent = self.push_node(el, a, Some(parent));
        }
        self.focus = Some(parent);
        Ok(rename_box)
    }

    /// When the node budget is used up, a list of children is still asked for while it decides `view_cut`:
    /// an empty one hides nothing.
    fn expand(&mut self, at: usize, place: Place) {
        self.met[at].region = place.region;
        if self.full && (place.known || self.view_cut()) {
            self.regions[place.region].open |= !place.known;
            return;
        }
        let Some(deadline) = self.next_deadline() else {
            self.lost(place.known, place.region);
            return;
        };
        let mut open = self.met[at].attrs.as_ref().is_some_and(|a| a.late);
        let kids = match self.source.children(&self.met[at].el, deadline) {
            Ok(k) => k,
            Err(e) => {
                self.cut |= e == ReadErr::Timeout;
                self.missing(place.known, place.region);
                open = true;
                Vec::new()
            }
        };
        self.met[at].kids = Some(kids.clone());
        if kids.is_empty() && place.shown {
            let frame = self.met[at].attrs.as_ref().and_then(|a| a.frame);
            self.met[at].seen = true;
            self.regions[place.region].saw = true;
            self.regions[place.region].mark(at, frame, false);
        }
        if place.depth >= self.budget.max_depth {
            // Whether that lost something is known when the snapshot is made (`put`).
            self.met[at].too_deep = !place.known;
            return;
        }
        let mut read = Vec::new();
        let unseen = if place.hidden || kids.len() <= MANY_KIDS {
            None
        } else {
            self.out_of_view(at, &kids, place, &mut read)
        };
        for (n, kid) in kids.iter().enumerate() {
            let met = self.met_at(kid);
            if let (None, Some((unseen, known_from))) = (met, &unseen) {
                if unseen[n] {
                    let known = n >= *known_from;
                    let list = if known {
                        &mut self.later
                    } else {
                        &mut self.doubtful
                    };
                    list.push_back(Later::Unread(kid.clone(), place, known));
                    continue;
                }
            }
            let kid = match met {
                // Met before: skipped, unless `out_of_view` has just read it.
                Some(k) => read.iter().position(|r| *r == k).map(|r| read.remove(r)),
                None => self.read(kid, place.known, place.region),
            };
            if self.full || self.out_of_time {
                self.regions[place.region].open |= !place.known;
                self.met[at].open = open || n == 0;
                return;
            }
            if let Some(kid) = kid {
                self.enter(kid, place);
            }
        }
        self.met[at].open = open;
    }

    fn enter(&mut self, at: usize, place: Place) {
        let Some(a) = &self.met[at].attrs else {
            return;
        };
        let role = a.role.as_str();
        let clips = CLIPS.contains(&role);
        let floats = FLOATS.contains(&role);
        let page = self.regions[place.region].page;
        let seen = if floats {
            Some(true)
        } else if page.is_some() {
            is_in_page_view(a.frame, place.clip)
        } else {
            is_in_view(a.frame, place.clip)
        };
        let clip = clip_inside(role, a.frame, place.clip);
        let out = seen == Some(false);
        // A part of the window itself that is out of view may just have a wrong place: nothing is seen in it.
        let in_window = place.region == 0;
        let region = if floats || role == "AXScrollBar" || (clips && (!out || in_window)) {
            let new = self.regions.len();
            self.regions.push(Region {
                outer: place.region,
                page: (role == "AXWebArea").then_some(new).or(page),
                marks: [sized(a.frame).map(|f| (at, f)), None, None, None, None],
                ..Region::default()
            });
            new
        } else {
            place.region
        };
        if out {
            self.regions[place.region].mark(at, a.frame, true);
        }
        let window_control = (a.subrole.as_deref()).is_some_and(|s| WINDOW_CONTROLS.contains(&s));
        let title = place.depth == 0 && role == "AXStaticText";
        let hides = (clips && !in_window) || (ROWS.contains(&role) && page.is_none());
        let inside = Place {
            depth: place.depth + 1,
            clip,
            hidden: out || (seen.is_none() && place.hidden),
            out,
            shown: seen == Some(true) && !floats && !window_control && !title,
            known: match seen {
                Some(true) => false,
                Some(false) => place.known || place.out || hides,
                None => place.known,
            },
            region,
        };
        if !inside.hidden || (self.rest && inside.known) {
            self.expand(at, inside);
        } else if inside.known {
            self.later.push_back(Later::Inside(at, inside));
        } else {
            self.doubtful.push_back(Later::Inside(at, inside));
        }
    }

    /// Which `kids` the app says are out of view, and from which one on that is known: only rows below the view,
    /// since a row above may float over the others and a web row may be a footer. The app is not simply believed:
    /// `None` when neither the first nor the last it names is in view by its frame.
    fn out_of_view(
        &mut self,
        at: usize,
        kids: &[S::El],
        place: Place,
        read: &mut Vec<usize>,
    ) -> Option<(Vec<bool>, usize)> {
        if self.silent {
            return None;
        }
        let deadline = self.next_deadline()?;
        self.asked.asked += 1;
        let said = match self.source.in_view(&self.met[at].el, deadline) {
            Ok(said) => said,
            Err(e) => {
                self.silent = e == ReadErr::Timeout;
                return None;
            }
        };
        self.asked.answered += 1;
        let shown = self.which_of(kids, &said.shown);
        let mut unseen = match &said.of {
            Some(of) => self.which_of(kids, of),
            None => vec![true; kids.len()],
        };
        let first = shown.iter().position(|s| *s)?;
        let last = shown.iter().rposition(|s| *s)?;
        unseen[first..=last].fill(false);
        if !unseen.contains(&true) {
            return None;
        }
        let web = self.regions[place.region].page.is_some();
        let mut frame = |n: usize| {
            let met = self.met_at(&kids[n]).or_else(|| {
                let new = self.read(&kids[n], place.known, place.region);
                read.extend(new);
                new
            });
            met.and_then(|m| self.met[m].attrs.as_ref()?.frame)
        };
        let in_view = if web { is_in_page_view } else { is_in_view };
        let ends = [frame(first), frame(last)].map(|f| in_view(f, place.clip));
        if !ends.contains(&Some(true)) {
            return None;
        }
        let sides: [Vec<usize>; 2] = [
            (0..first).rev().filter(|n| unseen[*n]).collect(),
            (last + 1..kids.len()).filter(|n| unseen[*n]).collect(),
        ];
        let mut known_from = kids.len();
        for side in sides {
            for n in side {
                let f = frame(n);
                if in_view(f, place.clip) != Some(false) {
                    unseen[n] = false;
                    continue;
                }
                let below = f
                    .zip(place.clip)
                    .is_some_and(|(f, c)| f.y + 1.0 >= c.y + c.h);
                if n > last && below && said.of.is_some() && !web {
                    known_from = n;
                }
                break;
            }
        }
        self.asked.used += 1;
        Some((unseen, known_from))
    }

    fn which_of(&self, kids: &[S::El], list: &[S::El]) -> Vec<bool> {
        let mut by_key: HashMap<u64, Vec<&S::El>> = HashMap::new();
        for el in list {
            by_key.entry(self.source.key(el)).or_default().push(el);
        }
        kids.iter()
            .map(|kid| {
                let of_key = by_key.get(&self.source.key(kid));
                of_key.is_some_and(|els| els.iter().any(|el| self.source.same(el, kid)))
            })
            .collect()
    }

    fn read_all(&mut self, root: usize) {
        let clip = self.met[root].attrs.as_ref().and_then(|a| sized(a.frame));
        let place = Place {
            depth: 0,
            clip,
            hidden: false,
            out: false,
            shown: false,
            known: false,
            region: 0,
        };
        self.regions[0].marks[0] = clip.map(|c| (root, c));
        self.expand(root, place);
        loop {
            let doubtful = self.doubtful.pop_front();
            self.rest = doubtful.is_none();
            match doubtful.or_else(|| self.later.pop_front()) {
                None => break,
                Some(Later::Inside(at, place)) => self.expand(at, place),
                Some(Later::Unread(el, place, known)) => {
                    if self.met_at(&el).is_none() {
                        if let Some(at) = self.read(&el, known, place.region) {
                            let frame = self.met[at].attrs.as_ref().and_then(|a| a.frame);
                            self.doubt |= known && is_in_view(frame, place.clip) == Some(true);
                            self.enter(at, place);
                        }
                    }
                }
            }
        }
    }

    fn put(&mut self, at: usize, parent: Option<NodeId>, depth: usize) {
        let Some(attrs) = self.met[at].attrs.take() else {
            return;
        };
        let id = self.push_node(&self.met[at].el.clone(), attrs, parent);
        let region = self.met[at].region;
        let Some(kids) = self.met[at].kids.take() else {
            self.lost(true, region);
            return;
        };
        for kid in &kids {
            match self.met_at(kid) {
                // A duplicate loses no information, so it is skipped before any budget check.
                Some(k) if self.met[k].attrs.is_none() => {}
                Some(k) if depth < self.budget.max_depth => self.put(k, Some(id), depth + 1),
                // It was read below another parent, less deep.
                Some(_) => self.lost(false, region),
                // Not read; when it was not for the depth, `view_cut` is set already.
                None => self.lost(!self.met[at].too_deep, region),
            }
        }
    }

    /// Asks each web page in which something in view may be missing what is in view in it. When all of that is in the
    /// snapshot, what is missing there is out of view.
    fn ask_pages(&mut self) {
        if self.in_time {
            return;
        }
        let end = self
            .deadline
            .min(self.clock.now() + Duration::from_millis(PAGE_SLICE_MS));
        for page in 0..self.regions.len() {
            let inside: Vec<usize> = (page..self.regions.len())
                .filter(|r| self.regions[*r].open && self.regions[*r].page == Some(page))
                .collect();
            let Some((at, frame)) = self.regions[page].marks[0] else {
                continue;
            };
            if inside.is_empty() {
                continue;
            }
            let began = self.clock.now();
            if self.page_was_read(page, at, frame, end) {
                self.asked.pages_used += 1;
                inside.iter().for_each(|r| self.regions[*r].open = false);
            }
            self.asked.pages_ms += (self.clock.now() - began).as_millis();
        }
    }

    fn page_state(&self) -> Option<PageState> {
        let page = self.nodes.iter().position(|n| n.role == "AXWebArea")?;
        let now = self.clock.now();
        let end = self
            .deadline
            .min(now + Duration::from_millis(PAGE_SLICE_MS));
        let el = &self.elements[page];
        let ask = !self.in_time && now < end;
        Some(PageState {
            id: self.source.key(el),
            loaded: ask.then(|| self.source.page_loaded(el, end)).flatten(),
        })
    }

    /// The answer must name everything in view that was read and holds nothing: one that is old, or only a part,
    /// does not. What it names and was not read, such as text for screen readers, may have no size to be seen.
    fn page_was_read(&mut self, page: usize, at: usize, frame: Rect, end: Instant) -> bool {
        let seen: Vec<S::El> = (self.met.iter())
            .filter(|m| m.seen && self.regions[m.region].page == Some(page))
            .map(|m| m.el.clone())
            .collect();
        if seen.is_empty() || self.clock.now() >= end {
            return false;
        }
        self.asked.pages += 1;
        let most = self.budget.max_nodes;
        let Ok(said) = self.source.seen_in_page(&self.met[at].el, most + 1, end) else {
            return false;
        };
        self.asked.named += said.len();
        let named = self.which_of(&seen, &said);
        let left_out = named.iter().filter(|n| !**n).count();
        self.asked.left_out += left_out;
        if left_out > 0 || said.len() > most {
            return false;
        }
        let window = self.regions[0].marks[0].map(|(_, f)| f);
        let clip = window.and_then(|w| overlap(frame, w));
        let floats = |n: &&Node| FLOATS.contains(&n.role.as_str());
        let menus: Vec<Rect> = (self.regions.iter())
            .filter(|r| r.page == Some(page))
            .filter_map(|r| self.node_of(&self.met[r.marks[0]?.0].el))
            .map(|id| &self.nodes[id.0 as usize])
            .filter(floats)
            .filter_map(|n| n.frame)
            .collect();
        for el in &said {
            let (frame, menu) = match self.node_of(el) {
                Some(_) if self.met_at(el).is_some_and(|m| !self.met[m].open) => continue,
                Some(id) => {
                    let n = &self.nodes[id.0 as usize];
                    (n.frame, floats(&n))
                }
                None => {
                    self.asked.looked += 1;
                    if self.asked.looked > PAGE_LOOKS || self.clock.now() >= end {
                        return false;
                    }
                    match self.source.read(el, end) {
                        Ok(a) => (a.frame, FLOATS.contains(&a.role.as_str())),
                        Err(_) => return false,
                    }
                }
            };
            let hidden = |place| is_in_page_view(frame, place) == Some(false);
            if !hidden(clip) || (menu && !hidden(frame)) || menus.iter().any(|m| !hidden(Some(*m)))
            {
                return false;
            }
        }
        true
    }

    fn lost_from_view(&mut self) -> Option<&'static str> {
        if self.doubt {
            Some("rows")
        } else if self.regions.iter().any(|r| r.missing && !r.saw) {
            Some("unseen")
        } else {
            self.moved().then_some("moved")
        }
    }

    /// Also true when that cannot be read in time. `walk_in_time` has no time for this: nobody acts on its tree.
    fn moved(&mut self) -> bool {
        for r in (1..self.regions.len()).rev() {
            if self.regions[r].missing {
                let outer = self.regions[r].outer;
                self.regions[outer].missing = true;
            }
        }
        let end = self.deadline.min(self.clock.now() + self.budget.read_slice);
        let still = |(at, frame): &(usize, Rect)| {
            let el = &self.met[*at].el;
            self.clock.now() < end
                && matches!(self.source.read(el, end), Ok(a) if a.frame == Some(*frame))
        };
        let missing = self.regions.iter().filter(|r| r.missing);
        let mut marks = missing.flat_map(|r| r.marks.iter().flatten());
        self.in_time || self.clock.now() >= end || !marks.all(still)
    }
}

const SECURE_FIELD: &str = "AXSecureTextField";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttrProbe {
    Text(String),
    Missing,
    NonString,
    Failed,
}

impl AttrProbe {
    /// `-25212` is NoValue, `-25205` AttributeUnsupported.
    pub fn from_ax_code(code: i32) -> AttrProbe {
        match code {
            -25212 | -25205 => AttrProbe::Missing,
            _ => AttrProbe::Failed,
        }
    }
}

/// Fails closed: a `Failed` or `NonString` read counts as secure.
pub fn secure_role_decision(role: &AttrProbe, subrole: &AttrProbe) -> bool {
    let side = |p: &AttrProbe| match p {
        AttrProbe::Text(t) => t == SECURE_FIELD,
        AttrProbe::Missing => false,
        AttrProbe::NonString | AttrProbe::Failed => true,
    };
    side(role) || side(subrole)
}

/// `TimedOut` is AX `CannotComplete`, which says nothing about the element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoleRead {
    Probed { role: AttrProbe, subrole: AttrProbe },
    TimedOut,
}

/// A busy app (Teams) can miss one slice, and failing closed on that blocks typing into an ordinary box.
/// Two timeouts are secure.
pub fn secure_with_one_retry(mut read: impl FnMut() -> RoleRead) -> bool {
    for _ in 0..2 {
        if let RoleRead::Probed { role, subrole } = read() {
            return secure_role_decision(&role, &subrole);
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttrAttempt {
    Accepted,
    Declined,
    NoAnswer,
}

pub fn attr_attempt_from_codes(set_code: i32, read_back: Option<bool>) -> AttrAttempt {
    match set_code {
        0 => match read_back {
            Some(true) => AttrAttempt::Accepted,
            Some(false) => AttrAttempt::Declined,
            None => AttrAttempt::NoAnswer,
        },
        // AttributeUnsupported, IllegalArgument, Failure, NotImplemented: the app answered "no".
        -25205 | -25201 | -25200 | -25208 => AttrAttempt::Declined,
        // CannotComplete (timeout), InvalidUIElement, APIDisabled, NoValue, unknown: not an answer.
        _ => AttrAttempt::NoAnswer,
    }
}

/// `None` is not cached: a timeout must never be remembered as a refusal.
pub fn classify_enable_attempt(attempts: &[AttrAttempt]) -> Option<EnableOutcome> {
    if attempts.contains(&AttrAttempt::Accepted) {
        Some(EnableOutcome::Enabled)
    } else if !attempts.is_empty() && attempts.iter().all(|a| *a == AttrAttempt::Declined) {
        Some(EnableOutcome::Refused)
    } else {
        None
    }
}

/// A web area in the tree means accessibility is really on, whatever the switches answered.
pub fn enable_outcome(attempts: &[AttrAttempt], web_area_seen: bool) -> Option<EnableOutcome> {
    if web_area_seen {
        Some(EnableOutcome::Enabled)
    } else {
        classify_enable_attempt(attempts)
    }
}

/// After an answer the web tree may still be building; a no-answer gives nothing to wait for.
pub fn poll_after(attempts: &[AttrAttempt]) -> bool {
    attempts
        .iter()
        .any(|a| matches!(a, AttrAttempt::Accepted | AttrAttempt::Declined))
}

/// A retry that is refused again must not stall the walk by waiting out the poll every minute.
pub fn poll_after_attempt(attempts: &[AttrAttempt], is_retry: bool) -> bool {
    !is_retry && poll_after(attempts)
}

pub fn action_names_from_items(items: &[Option<String>]) -> Vec<String> {
    items.iter().flatten().cloned().collect()
}

pub fn walk<S: AxNodeSource>(
    source: &S,
    pid: i32,
    budget: &WalkBudget,
    clock: &dyn WalkClock,
) -> Snapshot {
    walk_with_elements(source, pid, budget, clock).0
}

pub fn walk_with_elements<S: AxNodeSource>(
    source: &S,
    pid: i32,
    budget: &WalkBudget,
    clock: &dyn WalkClock,
) -> (Snapshot, Vec<S::El>) {
    walk_inner(source, pid, budget, clock, false)
}

/// Must not take longer than the budget, the focus included.
pub fn walk_in_time<S: AxNodeSource>(
    source: &S,
    pid: i32,
    budget: &WalkBudget,
    clock: &dyn WalkClock,
) -> Option<Snapshot> {
    let end = clock.now() + budget.total;
    let (snapshot, _) = walk_inner(source, pid, budget, clock, true);
    (clock.now() < end && !snapshot.nodes.is_empty()).then_some(snapshot)
}

fn walk_inner<S: AxNodeSource>(
    source: &S,
    pid: i32,
    budget: &WalkBudget,
    clock: &dyn WalkClock,
    in_time: bool,
) -> (Snapshot, Vec<S::El>) {
    let start = clock.now();
    let mut w = Walker {
        source,
        budget,
        clock,
        deadline: start + budget.total,
        nodes: Vec::new(),
        elements: Vec::new(),
        met: Vec::new(),
        met_of_key: HashMap::new(),
        doubtful: VecDeque::new(),
        later: VecDeque::new(),
        rest: false,
        asked: Asked::default(),
        silent: false,
        reads: 0,
        full: false,
        node_of_key: HashMap::new(),
        focus: None,
        secure_focus: false,
        complete: true,
        cut: false,
        regions: vec![Region::default()],
        doubt: false,
        focus_unreached: false,
        out_of_time: false,
        in_time,
    };
    let taken_ms = clock.now_ms();
    let mut page = None;
    match source.root(pid) {
        Ok(root) if budget.max_nodes > 0 => {
            if let Some(root) = w.read(&root, false, 0) {
                w.read_all(root);
                w.put(root, None, 0);
                page = w.page_state();
                w.ask_pages();
            }
        }
        _ => w.complete = false,
    }
    // Also when it was the last read that got no answer in time.
    let late = clock.now() >= w.deadline;
    let mut default_button = None;
    if !w.nodes.is_empty() && !w.is_late() {
        w.resolve_focus(pid);
        default_button = w.default_button();
    }
    let cut = w.cut || late || w.nodes.is_empty();
    let missing = cut || !w.complete;
    let why = if w.nodes.is_empty() {
        Some("empty")
    } else if w.view_cut() {
        Some("in_view")
    } else if w.focus_unreached {
        Some("focus")
    } else if missing {
        w.lost_from_view()
    } else {
        None
    };
    if cut && !in_time {
        crate::atlas::logfile::line(&format!(
            "[atlas-ax] cut nodes={} asked={} answered={} used={} view_cut={} why={} pages={} named={} left_out={} looked={} pages_used={} pages_ms={}",
            w.nodes.len(),
            w.asked.asked,
            w.asked.answered,
            w.asked.used,
            u8::from(why.is_some()),
            why.unwrap_or("0"),
            w.asked.pages,
            w.asked.named,
            w.asked.left_out,
            w.asked.looked,
            w.asked.pages_used,
            w.asked.pages_ms
        ));
    }
    let snapshot = Snapshot {
        id: SnapshotId(0),
        app: AppRef {
            pid,
            bundle_id: String::new(),
            name: String::new(),
        },
        taken_ms,
        focus: w.focus,
        secure_focus: w.secure_focus,
        default_button,
        complete: w.complete && !w.nodes.is_empty(),
        cut,
        view_cut: why.is_some(),
        page,
        nodes: w.nodes,
    };
    (snapshot, w.elements)
}

/// The position of `me` among the `live` children, counting only those in `kept`.
pub fn position_among<'a, S: AxNodeSource>(
    src: &S,
    kept: impl Iterator<Item = &'a S::El>,
    live: &[S::El],
    me: &S::El,
) -> Option<usize>
where
    S::El: 'a,
{
    let mut by_key: HashMap<u64, Vec<&S::El>> = HashMap::new();
    for el in kept {
        by_key.entry(src.key(el)).or_default().push(el);
    }
    let mine = src.key(me);
    live.iter()
        .filter_map(|el| {
            let key = src.key(el);
            let of_key = by_key.get(&key)?;
            of_key.iter().any(|k| src.same(k, el)).then_some((key, el))
        })
        .position(|(key, el)| key == mine && src.same(el, me))
}

const LOST_CLIMB_STEPS: usize = 4;
const LOST_READS: usize = 40;

/// macOS 27 keeps the content of only some sidebar rows out of view: reading the next ones drops the first, while
/// their cells stay. Reading the cell again brings the content back as a new element, which must be the only one
/// in that row with the role and name of the lost one.
pub fn find_again<S: AxNodeSource>(
    src: &S,
    nodes: &[Node],
    elements: &[S::El],
    n: NodeId,
    until: Instant,
) -> Option<S::El> {
    let lost = nodes.get(n.0 as usize)?;
    let same = |a: &RawAttrs| {
        let named = !lost.title.is_empty() || !lost.desc.is_empty();
        a.role == lost.role
            && a.title == lost.title
            && a.desc == lost.desc
            && (named || (lost.value.is_some() && a.value == lost.value))
    };
    let up = |n: &Node| nodes.get(n.parent?.0 as usize);
    std::iter::successors(up(lost), |n| up(n)).find(|n| n.role == "AXRow")?;
    let mut at = lost;
    let mut open = None;
    for _ in 0..LOST_CLIMB_STEPS {
        if at.role == "AXRow" {
            break;
        }
        at = up(at)?;
        let el = elements.get(at.id.0 as usize)?;
        if src.read(el, until).is_ok() {
            open = src.children(el, until).ok();
            break;
        }
    }
    let mut open = open?;
    let mut found = None;
    let mut reads = 0;
    while let Some(el) = open.pop() {
        reads += 1;
        if reads > LOST_READS || Instant::now() >= until {
            return None;
        }
        let Ok(a) = src.read(&el, until) else {
            continue;
        };
        if same(&a) {
            if found.is_some() {
                return None;
            }
            found = Some(el.clone());
        }
        open.extend(src.children(&el, until).unwrap_or_default());
    }
    found
}

pub fn short_action(raw: &str) -> Option<&'static str> {
    Some(match raw {
        "AXPress" => "press",
        "AXConfirm" => "confirm",
        "AXShowMenu" => "menu",
        "AXIncrement" => "increment",
        "AXDecrement" => "decrement",
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppKind {
    #[default]
    Native,
    Chromium,
    Electron,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppFacts {
    pub pid: i32,
    /// Process start time (any monotonic-per-process u64, e.g. `proc_bsdinfo` start seconds).
    pub start_time: u64,
    pub bundle_id: String,
    /// File names in `Contents/Frameworks` of the app bundle (`Electron Framework.framework`).
    pub frameworks: Vec<String>,
}

const CHROMIUM_BUNDLES: [&str; 7] = [
    "com.google.Chrome",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "org.chromium.Chromium",
    "company.thebrowser.Browser",
    "com.operasoftware.Opera",
    "com.vivaldi.Vivaldi",
];

const OTHER_BROWSERS: [&str; 3] = [
    "com.apple.Safari",
    "com.apple.SafariTechnologyPreview",
    "org.mozilla.firefox",
];

fn is_one_of(bundle_id: &str, ids: &[&str]) -> bool {
    ids.iter()
        .any(|b| bundle_id == *b || bundle_id.starts_with(&format!("{b}.")))
}

/// The window of a browser in which no web page was found: it may be there and not be told yet.
pub fn without_its_page(s: &Snapshot) -> bool {
    is_browser(&s.app.bundle_id) && !s.nodes.iter().any(|n| n.role == "AXWebArea")
}

/// A web browser we know: cmd+l selects the whole address there.
pub fn is_browser(bundle_id: &str) -> bool {
    is_one_of(bundle_id, &CHROMIUM_BUNDLES) || is_one_of(bundle_id, &OTHER_BROWSERS)
}

/// `WebView2` is Chromium (Teams); `WebKit.framework` / `WebView.framework` are Apple's.
pub fn classify_app(f: &AppFacts) -> AppKind {
    if f.frameworks
        .iter()
        .any(|n| n == "Electron Framework.framework")
    {
        return AppKind::Electron;
    }
    if is_one_of(&f.bundle_id, &CHROMIUM_BUNDLES) {
        return AppKind::Chromium;
    }
    if f.frameworks.iter().any(|n| {
        n == "Chromium Embedded Framework.framework"
            || (n.ends_with(".framework") && n.contains("WebView2"))
    }) {
        return AppKind::Chromium;
    }
    AppKind::Native
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnablePlan {
    NotNeeded,
    AlreadyEnabled,
    Refused,
    Attempt(Vec<&'static str>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnableOutcome {
    Enabled,
    Refused,
}

/// A refusal is asked again after this long (a Chromium may only turn accessibility on once its
/// first window has settled); an enablement is never asked again.
pub const ENABLE_RETRY_MS: u64 = 60_000;

pub struct EnableCache {
    seen: HashMap<(i32, u64), (EnableOutcome, u64)>,
}

impl Default for EnableCache {
    fn default() -> Self {
        Self::new()
    }
}

impl EnableCache {
    pub fn new() -> Self {
        EnableCache {
            seen: HashMap::new(),
        }
    }

    pub fn plan(&mut self, f: &AppFacts, now_ms: u64) -> EnablePlan {
        let kind = classify_app(f);
        if kind == AppKind::Native {
            return EnablePlan::NotNeeded;
        }
        match self.seen.get(&(f.pid, f.start_time)) {
            Some((EnableOutcome::Enabled, _)) => return EnablePlan::AlreadyEnabled,
            // A clock that ran backwards reads as "just refused".
            Some((EnableOutcome::Refused, at)) if now_ms.saturating_sub(*at) < ENABLE_RETRY_MS => {
                return EnablePlan::Refused
            }
            _ => {}
        }
        // Electron honours the side-effect free switch; Chromium browsers may need the
        // heavier `AXEnhancedUserInterface` as a second step.
        if kind == AppKind::Electron {
            EnablePlan::Attempt(vec!["AXManualAccessibility"])
        } else {
            EnablePlan::Attempt(vec!["AXManualAccessibility", "AXEnhancedUserInterface"])
        }
    }

    /// Read before `record`ing the new outcome.
    pub fn is_retry(&self, pid: i32, start_time: u64) -> bool {
        matches!(
            self.seen.get(&(pid, start_time)),
            Some((EnableOutcome::Refused, _))
        )
    }

    pub fn record(&mut self, pid: i32, start_time: u64, outcome: EnableOutcome, now_ms: u64) {
        self.seen.insert((pid, start_time), (outcome, now_ms));
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetValueFacts {
    pub role: String,
    pub subrole: Option<String>,
    pub app_kind: AppKind,
    pub in_web_area: bool,
    pub settable: bool,
}

/// `AXSetValue` on Chromium/Electron web content is silently ignored or lies, so refuse it.
pub fn may_set_value(f: &SetValueFacts) -> bool {
    if !f.settable || f.role == "AXWebArea" {
        return false;
    }
    if f.role == SECURE_FIELD || f.subrole.as_deref() == Some(SECURE_FIELD) {
        return false;
    }
    !(f.in_web_area && f.app_kind != AppKind::Native)
}

pub fn inside_web_area(s: &Snapshot, id: NodeId) -> bool {
    let mut cur = Some(id);
    while let Some(c) = cur {
        let Some(n) = s.nodes.get(c.0 as usize) else {
            return false;
        };
        if n.role == "AXWebArea" {
            return true;
        }
        cur = n.parent;
    }
    false
}
