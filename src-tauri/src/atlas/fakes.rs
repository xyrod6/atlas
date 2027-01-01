//! Test doubles for the runtime core: a scripted desktop that stamps snapshots, and a planner
//! port that records what it is asked. `#[cfg(test)]` only.

use super::model::{AppRef, Node, NodeId, Snapshot, SnapshotId};
use super::runtime::{PlannerPort, PlannerRequest};

pub const OWN_PID: i32 = 1;
pub const MAIL_PID: i32 = 100;
pub const MAIL_BUNDLE: &str = "com.example.Mail";

pub fn mail_app() -> AppRef {
    AppRef {
        pid: MAIL_PID,
        bundle_id: MAIL_BUNDLE.into(),
        name: "Mail".into(),
    }
}

/// (role, title) of the children of the window root, in order.
pub const MAIL_ITEMS: [(&str, &str); 5] = [
    ("AXButton", "Get Mail"),
    ("AXButton", "Reply"),
    ("AXButton", "Send"),
    ("AXSearchField", "Search"),
    ("AXTextArea", "Body"),
];

fn actions_for(role: &str) -> Vec<String> {
    match role {
        "AXButton" => vec!["press".to_string()],
        "AXSearchField" | "AXTextField" => vec!["confirm".to_string()],
        _ => vec![],
    }
}

/// A window root `nodes[0]` ("Inbox") with one child per item.
pub fn window_with(items: &[(&str, &str)]) -> Vec<Node> {
    let mut nodes = vec![Node {
        id: NodeId(0),
        parent: None,
        children: (1..=items.len() as u32).map(NodeId).collect(),
        role: "AXWindow".into(),
        subrole: None,
        title: "Inbox".into(),
        desc: String::new(),
        identifier: String::new(),
        value: None,
        actions: vec![],
        selected: false,
        frame: None,
    }];
    for (i, (role, title)) in items.iter().enumerate() {
        let editor = matches!(
            *role,
            "AXSearchField" | "AXTextField" | "AXTextArea" | "AXSecureTextField"
        );
        nodes.push(Node {
            id: NodeId(i as u32 + 1),
            parent: Some(NodeId(0)),
            children: vec![],
            role: (*role).into(),
            subrole: None,
            title: (*title).into(),
            desc: String::new(),
            identifier: String::new(),
            value: editor.then(String::new),
            actions: actions_for(role),
            selected: false,
            frame: None,
        });
    }
    nodes
}

#[derive(Clone, Debug)]
pub struct FakeDesktop {
    pub app: AppRef,
    pub nodes: Vec<Node>,
    pub focus: Option<NodeId>,
    pub secure_focus: bool,
    pub default_button: Option<NodeId>,
    next_id: u32,
}

impl FakeDesktop {
    pub fn mail() -> FakeDesktop {
        FakeDesktop::with_items(&MAIL_ITEMS)
    }

    pub fn with_items(items: &[(&str, &str)]) -> FakeDesktop {
        FakeDesktop {
            app: mail_app(),
            nodes: window_with(items),
            focus: None,
            secure_focus: false,
            default_button: None,
            next_id: 1,
        }
    }

    pub fn id_of(&self, title: &str) -> NodeId {
        self.nodes
            .iter()
            .find(|n| n.title == title)
            .unwrap_or_else(|| panic!("no node titled {title:?}"))
            .id
    }

    pub fn ids_of(&self, title: &str) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter(|n| n.title == title)
            .map(|n| n.id)
            .collect()
    }

    /// Unlike building a new `FakeDesktop` this keeps the snapshot counter: the real `Desktop` never
    /// reuses an id.
    pub fn replace_items(&mut self, items: &[(&str, &str)]) {
        self.nodes = window_with(items);
        self.focus = None;
    }

    pub fn focus_on(&mut self, title: &str) {
        self.focus = Some(self.id_of(title));
    }

    pub fn snapshot(&mut self, taken_ms: u64) -> Snapshot {
        let id = SnapshotId(self.next_id);
        self.next_id += 1;
        Snapshot {
            id,
            app: self.app.clone(),
            taken_ms,
            nodes: self.nodes.clone(),
            focus: self.focus,
            secure_focus: self.secure_focus,
            default_button: self.default_button,
            complete: true,
            cut: false,
            // Like a snapshot that does not say it: a test that sets `cut` has something in view missing.
            view_cut: true,
            page: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct FakePlanner {
    pub started: Vec<PlannerRequest>,
    pub cancels: usize,
}

impl PlannerPort for FakePlanner {
    fn start(&mut self, req: PlannerRequest) {
        self.started.push(req);
    }

    fn cancel(&mut self) {
        self.cancels += 1;
    }
}

/// Tests that install the process-wide log (`logfile::install`) hold this for their whole body:
/// a second install would redirect the first one's lines.
pub static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
