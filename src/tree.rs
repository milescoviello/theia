//! Turning the snapshot's parent links into the rows the browser draws.

use crate::model::{Item, Kind, Snapshot};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    /// Nodes by name, guests by VMID, everything else by name.
    Natural,
    Cpu,
    Mem,
}

impl Sort {
    pub fn next(self) -> Sort {
        match self {
            Sort::Natural => Sort::Cpu,
            Sort::Cpu => Sort::Mem,
            Sort::Mem => Sort::Natural,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Sort::Natural => "name",
            Sort::Cpu => "cpu",
            Sort::Mem => "memory",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub idx: usize,
    pub depth: usize,
    pub has_children: bool,
}

fn kind_rank(k: Kind) -> u8 {
    match k {
        Kind::Node => 0,
        Kind::Host => 1,
        Kind::Vm | Kind::Lxc => 2,
        Kind::Container => 3,
    }
}

fn cmp(a: &Item, b: &Item, sort: Sort) -> std::cmp::Ordering {
    let natural = || {
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then(a.vmid.cmp(&b.vmid))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    };
    let desc = |x: Option<f64>, y: Option<f64>| y.unwrap_or(-1.0).total_cmp(&x.unwrap_or(-1.0));
    match sort {
        Sort::Natural => natural(),
        Sort::Cpu => desc(a.cpu, b.cpu).then_with(natural),
        Sort::Mem => desc(a.mem.map(|m| m as f64), b.mem.map(|m| m as f64)).then_with(natural),
    }
}

/// Every item in tree order, skipping the children of collapsed items.
/// An item whose parent is missing (its source is gone) becomes a root
/// rather than disappearing.
pub fn rows(snap: &Snapshot, collapsed: &HashSet<String>, sort: Sort, keep: &dyn Fn(usize) -> bool) -> Vec<Row> {
    let ids: HashMap<&str, usize> = snap.items.iter().enumerate().map(|(i, it)| (it.id.as_str(), i)).collect();
    let mut kids: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (i, it) in snap.items.iter().enumerate() {
        let parent = it.parent.as_deref().and_then(|p| ids.get(p).copied()).filter(|p| *p != i);
        kids.entry(parent).or_default().push(i);
    }
    for v in kids.values_mut() {
        v.sort_by(|a, b| cmp(&snap.items[*a], &snap.items[*b], sort));
    }
    let mut out = Vec::new();
    let mut stack: Vec<(usize, usize)> = kids.get(&None).map(|v| v.iter().rev().map(|i| (*i, 0)).collect()).unwrap_or_default();
    let mut visited = HashSet::new();
    while let Some((i, depth)) = stack.pop() {
        if !visited.insert(i) {
            continue;
        }
        let children: Vec<usize> = kids.get(&Some(i)).cloned().unwrap_or_default();
        let shown: Vec<usize> = children.iter().copied().filter(|c| subtree_keeps(snap, &kids, *c, keep)).collect();
        if !keep(i) && shown.is_empty() {
            continue;
        }
        out.push(Row { idx: i, depth, has_children: !shown.is_empty() });
        if !collapsed.contains(&snap.items[i].id) {
            for c in shown.iter().rev() {
                stack.push((*c, depth + 1));
            }
        }
    }
    out
}

fn subtree_keeps(snap: &Snapshot, kids: &HashMap<Option<usize>, Vec<usize>>, i: usize, keep: &dyn Fn(usize) -> bool) -> bool {
    keep(i) || kids.get(&Some(i)).is_some_and(|v| v.iter().any(|c| subtree_keeps(snap, kids, *c, keep)))
}

/// `node › vm › container`, for showing where a search hit lives.
pub fn path(snap: &Snapshot, idx: usize) -> Vec<usize> {
    let ids: HashMap<&str, usize> = snap.items.iter().enumerate().map(|(i, it)| (it.id.as_str(), i)).collect();
    let mut chain = vec![idx];
    let mut cur = idx;
    while let Some(p) = snap.items[cur].parent.as_deref().and_then(|p| ids.get(p).copied()) {
        if chain.contains(&p) {
            break;
        }
        chain.push(p);
        cur = p;
    }
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Item, State};

    fn item(id: &str, kind: Kind, parent: Option<&str>) -> Item {
        let mut it = Item::new(id, kind, id, "t", 0);
        it.parent = parent.map(str::to_string);
        it.state = State::Up;
        it
    }

    fn snap() -> Snapshot {
        Snapshot {
            taken: 0,
            notes: vec![],
            items: vec![
                item("b-node", Kind::Node, None),
                item("a-node", Kind::Node, None),
                item("vm", Kind::Vm, Some("a-node")),
                item("ctr", Kind::Container, Some("vm")),
                item("orphan", Kind::Container, Some("gone")),
            ],
        }
    }

    #[test]
    fn tree_order_and_collapse() {
        let s = snap();
        let names = |rows: Vec<Row>| rows.iter().map(|r| (s.items[r.idx].id.clone(), r.depth)).collect::<Vec<_>>();
        let all = rows(&s, &HashSet::new(), Sort::Natural, &|_| true);
        assert_eq!(
            names(all),
            vec![("a-node".into(), 0), ("vm".into(), 1), ("ctr".into(), 2), ("b-node".into(), 0), ("orphan".into(), 0)]
        );
        let collapsed: HashSet<String> = ["vm".to_string()].into();
        let some = rows(&s, &collapsed, Sort::Natural, &|_| true);
        assert!(!some.iter().any(|r| s.items[r.idx].id == "ctr"));
    }

    #[test]
    fn filter_keeps_ancestors() {
        let s = snap();
        let r = rows(&s, &HashSet::new(), Sort::Natural, &|i| s.items[i].id == "ctr");
        let ids: Vec<&str> = r.iter().map(|r| s.items[r.idx].id.as_str()).collect();
        assert_eq!(ids, vec!["a-node", "vm", "ctr"]);
        assert_eq!(path(&s, 3), vec![1, 2, 3]);
    }
}
