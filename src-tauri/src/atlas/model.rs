//! Atlas plain data: ids, the AX snapshot tree, desktop events and user input.
//! Data only; no behaviour lives here.

use serde::{Deserialize, Serialize};

/// One accessibility snapshot of the target app. Rendered as `s<N>` in the world text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SnapshotId(pub u32);

/// Index of a node inside `Snapshot::nodes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u32);

/// Generation counter that every kill/takeover bumps; stale actions are refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Epoch(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRef {
    pub pid: i32,
    pub bundle_id: String,
    pub name: String,
}

/// What survives a re-read of the same element; the `STALE_REF` check compares these.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Identity {
    pub role: String,
    pub subrole: Option<String>,
    pub title: String,
    pub desc: String,
    pub identifier: String,
    /// Only filled when every other field is empty.
    pub parent_hint: u64,
}

/// One AX element.
///
/// Snapshot invariants (the walker guarantees them, the serializer may rely on them):
/// - `nodes[i].id == NodeId(i as u32)`;
/// - `nodes[0]` is the window root (role `AXWindow`, its `title` is the window title);
/// - `children` is the order the app reports them and `parent` is the inverse of `children`;
/// - `actions` holds the advertised actions already in short names (`press`, `confirm`, `menu`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub role: String,
    pub subrole: Option<String>,
    pub title: String,
    pub desc: String,
    pub identifier: String,
    pub value: Option<String>,
    pub actions: Vec<String>,
    pub selected: bool,
    pub frame: Option<Rect>,
}

/// Which document a browser shows, and whether that is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageState {
    /// The key of its element: another document has another element, also when a page is loaded again.
    pub id: u64,
    /// As it says itself; `None` when it does not. An old page is loaded until the next one is there.
    pub loaded: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: SnapshotId,
    pub app: AppRef,
    pub taken_ms: u64,
    pub nodes: Vec<Node>,
    pub focus: Option<NodeId>,
    /// The focused element is a secure (password) field.
    pub secure_focus: bool,
    /// The button that Return presses in this window, or in the sheet on it, wherever the focus is.
    #[serde(default)]
    pub default_button: Option<NodeId>,
    /// False when the walker hit its time, node or depth budget, or a read failed.
    pub complete: bool,
    /// The walker hit its time, node or depth budget, a read got no answer in time, or nothing could be read at
    /// all: what is not in `nodes` may still be on the screen. A read that failed otherwise is not that.
    #[serde(default)]
    pub cut: bool,
    /// Something that may be in view is not in `nodes`, whether it was cut or could not be read (so it can be true
    /// without `cut`). False with `cut`: all that is missing is taken to be out of view (`walk.rs`).
    #[serde(default = "unknown")]
    pub view_cut: bool,
    /// The first web page in it, when there is one.
    #[serde(default)]
    pub page: Option<PageState>,
}

/// An old snapshot does not say it.
fn unknown() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DeskEvent {
    Focus {
        pid: i32,
        at_ms: u64,
    },
    /// `el_hash` = `CFHash` of the changed element (0 when unknown). It only keys the observer's
    /// coalescer; no identity is read per notification.
    Value {
        pid: i32,
        el_hash: u64,
        at_ms: u64,
    },
    WindowCreated {
        pid: i32,
        at_ms: u64,
    },
    WindowClosed {
        pid: i32,
        at_ms: u64,
    },
    MenuOpened {
        pid: i32,
        at_ms: u64,
    },
    MenuClosed {
        pid: i32,
        at_ms: u64,
    },
    Layout {
        pid: i32,
        at_ms: u64,
    },
    SelectedText {
        pid: i32,
        at_ms: u64,
    },
    AppActivated {
        pid: i32,
        at_ms: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum UserInput {
    /// `down` is false for a key release.
    Key {
        code: u16,
        down: bool,
        tagged: bool,
    },
    MouseMove {
        dx: f64,
        dy: f64,
        tagged: bool,
    },
    Click {
        tagged: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    pub accessibility: bool,
    pub screen: bool,
}
