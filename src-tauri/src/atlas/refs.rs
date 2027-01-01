//! The `[N]` numbers the planner sees. Before acting, `check` re-reads the live identity and fails closed.
//! The value is not part of an identity: typing changes it.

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
    Unknown,
    StaleRef,
}

/// FNV-1a: stable across runs and snapshots, unlike `DefaultHasher`.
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
    // 0 means "no hint".
    h.max(1)
}

pub fn identity_of(s: &Snapshot, id: NodeId) -> Identity {
    let n = &s.nodes[id.0 as usize];
    let unlabeled = n.title.is_empty() && n.desc.is_empty() && n.identifier.is_empty();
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
