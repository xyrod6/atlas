// Refs. API: see the contract at the top of `refs.rs`.

use std::collections::BTreeMap;

use crate::atlas::model::*;
use crate::atlas::refs::*;

fn node(id: u32, parent: Option<u32>, role: &str, title: &str) -> Node {
    Node {
        id: NodeId(id),
        parent: parent.map(NodeId),
        children: vec![],
        role: role.into(),
        subrole: None,
        title: title.into(),
        desc: String::new(),
        identifier: String::new(),
        value: None,
        actions: vec!["press".into()],
        selected: false,
        frame: None,
    }
}

/// window(0) > [toolbar(1) > [save(3), unlabeled(4)], sidebar(2) > [unlabeled(5)]]
fn snap(id: u32) -> Snapshot {
    let mut nodes = vec![
        node(0, None, "AXWindow", "Doc"),
        node(1, Some(0), "AXGroup", "Toolbar"),
        node(2, Some(0), "AXGroup", "Sidebar"),
        node(3, Some(1), "AXButton", "Save"),
        node(4, Some(1), "AXButton", ""),
        node(5, Some(2), "AXButton", ""),
    ];
    nodes[0].children = vec![NodeId(1), NodeId(2)];
    nodes[1].children = vec![NodeId(3), NodeId(4)];
    nodes[2].children = vec![NodeId(5)];
    Snapshot {
        id: SnapshotId(id),
        app: AppRef {
            pid: 9,
            bundle_id: "com.example.doc".into(),
            name: "Doc".into(),
        },
        taken_ms: 1000,
        nodes,
        focus: None,
        secure_focus: false,
        default_button: None,
        complete: true,
        cut: false,
        view_cut: false,
        page: None,
    }
}

fn refs() -> BTreeMap<u32, NodeId> {
    BTreeMap::from([(1, NodeId(3)), (2, NodeId(4)), (3, NodeId(5))])
}

fn table(s: &Snapshot) -> RefTable {
    let mut t = RefTable::default();
    t.record(s, &refs());
    t
}

#[test]
fn identity_copies_the_labels_and_ignores_the_value() {
    let mut s = snap(41);
    s.nodes[3].subrole = Some("AXDefaultButton".into());
    s.nodes[3].desc = "save the file".into();
    s.nodes[3].identifier = "btn-save".into();
    let a = identity_of(&s, NodeId(3));
    assert_eq!(a.role, "AXButton");
    assert_eq!(a.subrole.as_deref(), Some("AXDefaultButton"));
    assert_eq!(a.title, "Save");
    assert_eq!(a.desc, "save the file");
    assert_eq!(a.identifier, "btn-save");
    assert_eq!(a.parent_hint, 0, "a labeled node needs no parent hint");
    s.nodes[3].value = Some("typed since".into());
    assert_eq!(
        identity_of(&s, NodeId(3)),
        a,
        "the value changes while typing and must not stale a ref"
    );
}

#[test]
fn unlabeled_nodes_carry_a_parent_hint_that_tells_parents_apart() {
    let s = snap(41);
    let a = identity_of(&s, NodeId(4)); // unlabeled under Toolbar
    let b = identity_of(&s, NodeId(5)); // unlabeled under Sidebar
    assert_ne!(a.parent_hint, 0);
    assert_ne!(b.parent_hint, 0);
    assert_ne!(a, b, "same role, no labels, different parents");
    assert_eq!(
        identity_of(&snap(42), NodeId(4)),
        a,
        "stable across snapshots"
    );
}

#[test]
fn a_fresh_ref_with_the_same_identity_resolves_to_its_node() {
    let s = snap(41);
    let t = table(&s);
    assert_eq!(t.latest(), Some(SnapshotId(41)));
    for (n, id) in refs() {
        assert_eq!(t.check(SnapshotId(41), n, &identity_of(&s, id)), Ok(id));
    }
}

#[test]
fn a_ref_from_an_older_snapshot_is_stale() {
    let s = snap(41);
    let t = table(&s);
    let live = identity_of(&s, NodeId(3));
    assert_eq!(t.check(SnapshotId(40), 1, &live), Err(RefError::StaleRef));
    assert_eq!(
        t.check(SnapshotId(42), 1, &live),
        Err(RefError::StaleRef),
        "a snapshot the table never saw"
    );

    // A newer render replaces the table: the old id is stale even though the number still exists.
    let mut t = t;
    t.record(&snap(42), &refs());
    assert_eq!(t.check(SnapshotId(41), 1, &live), Err(RefError::StaleRef));
    assert_eq!(t.check(SnapshotId(42), 1, &live), Ok(NodeId(3)));
}

#[test]
fn an_empty_table_is_stale_not_unknown() {
    let t = RefTable::default();
    assert_eq!(t.latest(), None);
    assert_eq!(
        t.check(SnapshotId(1), 1, &identity_of(&snap(1), NodeId(3))),
        Err(RefError::StaleRef)
    );
}

#[test]
fn an_unknown_number_is_unknown() {
    let s = snap(41);
    let t = table(&s);
    assert_eq!(
        t.check(SnapshotId(41), 99, &identity_of(&s, NodeId(3))),
        Err(RefError::Unknown)
    );
    assert_eq!(
        t.check(SnapshotId(41), 0, &identity_of(&s, NodeId(3))),
        Err(RefError::Unknown)
    );
}

#[test]
fn any_identity_field_mismatch_is_stale() {
    let s = snap(41);
    let t = table(&s);
    let live = identity_of(&s, NodeId(3));
    let mut cases: Vec<Identity> = vec![];
    for f in 0..5 {
        let mut i = live.clone();
        match f {
            0 => i.role = "AXCheckBox".into(),
            1 => i.subrole = Some("AXToggle".into()),
            2 => i.title = "Save As".into(),
            3 => i.desc = "other".into(),
            _ => i.identifier = "other-id".into(),
        }
        cases.push(i);
    }
    for i in cases {
        assert_eq!(
            t.check(SnapshotId(41), 1, &i),
            Err(RefError::StaleRef),
            "{i:?}"
        );
    }
}

#[test]
fn an_unlabeled_node_that_moved_to_another_parent_is_stale() {
    let s = snap(41);
    let t = table(&s);
    // ref 2 is the unlabeled button under Toolbar; the live element now answers with the
    // identity of the unlabeled button under Sidebar.
    let moved = identity_of(&s, NodeId(5));
    assert_eq!(t.check(SnapshotId(41), 2, &moved), Err(RefError::StaleRef));
    assert_eq!(
        t.check(SnapshotId(41), 2, &identity_of(&s, NodeId(4))),
        Ok(NodeId(4))
    );
}

#[test]
fn a_labeled_node_survives_a_reparent() {
    let s = snap(41);
    let t = table(&s);
    let mut moved = snap(41);
    moved.nodes[3].parent = Some(NodeId(2)); // Save now lives under Sidebar
    let live = identity_of(&moved, NodeId(3));
    assert_eq!(t.check(SnapshotId(41), 1, &live), Ok(NodeId(3)));
}
