//! Refs: the `[N]` numbers the planner sees map to (snapshot, node, identity). Before acting, the
//! caller re-reads the live identity and `check` fails closed with `StaleRef`.
//!
//! Contract:
//! - `identity_of` copies role, subrole, title, desc and identifier. The value is NOT part of it
//!   (typing changes it). `parent_hint` is 0 for any node that has a title, desc or identifier,
//!   and a stable non-zero hash of the parent (role, title, identifier) for fully unlabeled nodes.
//! - `record` replaces the whole table: only the refs of the newest render are live.
//! - `check` order: snapshot mismatch (or nothing recorded) -> `StaleRef`; number not in the
//!   table -> `Unknown`; identity differs from the live one -> `StaleRef`; else the node id.

use std::collections::BTreeMap;

use super::model::{Identity, Node, NodeId, Snapshot, SnapshotId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefEntry {
    pub node: NodeId,
    pub identity: Identity,
}

#[derive(Clone, Debug, Default)]
pub struct RefTable {
    latest: Option<SnapshotId>,
    entries: BTreeMap<u32, RefEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefError {
    /// No such `[N]` in the newest render.
    Unknown,
    /// Older snapshot, or the element behind the number is no longer the same one.
    StaleRef,
}

/// FNV-1a over length-prefixed fields: stable across runs and snapshots, unlike `DefaultHasher`.
fn parent_hash(parent: &Node) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for field in [&parent.role, &parent.title, &parent.identifier] {
        for b in (field.len() as u64)
            .to_le_bytes()
            .iter()
            .chain(field.as_bytes())
        {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    // 0 means "no hint"; a hash that lands on it must stay distinguishable.
    h.max(1)
}

pub fn identity_of(s: &Snapshot, id: NodeId) -> Identity {
    let n = &s.nodes[id.0 as usize];
    let unlabeled = n.title.is_empty() && n.desc.is_empty() && n.identifier.is_empty();
    // A parent that is not in the snapshot hashes like a node with empty fields.
    let parent_hint = if unlabeled {
        n.parent
            .and_then(|p| s.nodes.get(p.0 as usize))
            .map_or(1, parent_hash)
    } else {
        0
    };
    Identity {
        role: n.role.clone(),
        subrole: n.subrole.clone(),
        title: n.title.clone(),
        desc: n.desc.clone(),
        identifier: n.identifier.clone(),
        parent_hint,
    }
}

impl RefTable {
    pub fn record(&mut self, s: &Snapshot, refs: &BTreeMap<u32, NodeId>) {
        self.latest = Some(s.id);
        self.entries = refs
            .iter()
            .filter(|(_, id)| (id.0 as usize) < s.nodes.len())
            .map(|(n, id)| {
                (
                    *n,
                    RefEntry {
                        node: *id,
                        identity: identity_of(s, *id),
                    },
                )
            })
            .collect();
    }

    pub fn latest(&self) -> Option<SnapshotId> {
        self.latest
    }

    pub fn check(&self, snap: SnapshotId, n: u32, live: &Identity) -> Result<NodeId, RefError> {
        if self.latest != Some(snap) {
            return Err(RefError::StaleRef);
        }
        let entry = self.entries.get(&n).ok_or(RefError::Unknown)?;
        if entry.identity == *live {
            Ok(entry.node)
        } else {
            Err(RefError::StaleRef)
        }
    }
}
