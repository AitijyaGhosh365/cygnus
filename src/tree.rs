//! Client-side session tree: groups, ordering, collapse state.
//!
//! Sessions themselves live in the daemon; this tree stores only ids and
//! group metadata, persisted so the layout survives a client restart.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    Slot {
        id: u64,
    },
    Group {
        name: String,
        #[serde(default)]
        collapsed: bool,
        #[serde(default)]
        children: Vec<Item>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlatKind {
    Slot(u64),
    Group,
}

#[derive(Clone, Debug)]
pub struct FlatEntry {
    pub path: Vec<usize>,
    pub indent: usize,
    pub kind: FlatKind,
}

pub fn flatten(items: &[Item]) -> Vec<FlatEntry> {
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item {
            Item::Slot { id } => out.push(FlatEntry {
                path: vec![i],
                indent: 0,
                kind: FlatKind::Slot(*id),
            }),
            Item::Group {
                collapsed,
                children,
                ..
            } => {
                out.push(FlatEntry {
                    path: vec![i],
                    indent: 0,
                    kind: FlatKind::Group,
                });
                if !collapsed {
                    for (j, child) in children.iter().enumerate() {
                        if let Item::Slot { id } = child {
                            out.push(FlatEntry {
                                path: vec![i, j],
                                indent: 1,
                                kind: FlatKind::Slot(*id),
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn find_flat(flat: &[FlatEntry], path: &[usize]) -> Option<usize> {
    flat.iter().position(|entry| entry.path == path)
}

pub fn at<'a>(items: &'a [Item], path: &[usize]) -> Option<&'a Item> {
    match path {
        [i] => items.get(*i),
        [i, j] => match items.get(*i) {
            Some(Item::Group { children, .. }) => children.get(*j),
            _ => None,
        },
        _ => None,
    }
}

pub fn group(item: &Item) -> Option<(&str, bool, &[Item])> {
    match item {
        Item::Group {
            name,
            collapsed,
            children,
        } => Some((name, *collapsed, children)),
        _ => None,
    }
}

pub fn slot_ids(items: &[Item]) -> Vec<u64> {
    let mut out = Vec::new();
    fn walk(items: &[Item], out: &mut Vec<u64>) {
        for item in items {
            match item {
                Item::Slot { id } => out.push(*id),
                Item::Group { children, .. } => walk(children, out),
            }
        }
    }
    walk(items, &mut out);
    out
}

pub fn prune(items: &mut Vec<Item>, alive: &HashSet<u64>) {
    // keep groups; dead children are dropped below
    items.retain(|item| match item {
        Item::Slot { id } => alive.contains(id),
        Item::Group { .. } => true,
    });
    for item in items.iter_mut() {
        if let Item::Group { children, .. } = item {
            children.retain(|child| match child {
                Item::Slot { id } => alive.contains(id),
                Item::Group { .. } => false,
            });
        }
    }
}

pub fn append_missing(items: &mut Vec<Item>, known: &mut HashSet<u64>, ids: &[u64]) {
    for id in ids {
        if known.insert(*id) {
            items.push(Item::Slot { id: *id });
        }
    }
}

pub fn add_slot(items: &mut Vec<Item>, path: &[usize], id: u64) -> Vec<usize> {
    match path {
        [] => {
            items.push(Item::Slot { id });
            vec![items.len() - 1]
        }
        [i] => match items.get_mut(*i) {
            Some(Item::Group { children, .. }) => {
                children.push(Item::Slot { id });
                vec![*i, children.len() - 1]
            }
            _ => {
                items.insert(i + 1, Item::Slot { id });
                vec![i + 1]
            }
        },
        [i, j] => {
            if let Some(Item::Group { children, .. }) = items.get_mut(*i) {
                children.insert((j + 1).min(children.len()), Item::Slot { id });
                vec![*i, (j + 1).min(children.len() - 1)]
            } else {
                items.push(Item::Slot { id });
                vec![items.len() - 1]
            }
        }
        _ => {
            items.push(Item::Slot { id });
            vec![items.len() - 1]
        }
    }
}

pub fn add_group(items: &mut Vec<Item>, name: String) -> Vec<usize> {
    items.push(Item::Group {
        name,
        collapsed: false,
        children: Vec::new(),
    });
    vec![items.len() - 1]
}

pub fn remove(items: &mut Vec<Item>, path: &[usize]) {
    match path {
        [i] => {
            if *i < items.len() {
                items.remove(*i);
            }
        }
        [i, j] => {
            if let Some(Item::Group { children, .. }) = items.get_mut(*i) {
                if *j < children.len() {
                    children.remove(*j);
                }
            }
        }
        _ => {}
    }
}

pub fn rename_group(items: &mut [Item], index: usize, name: String) {
    if let Some(Item::Group { name: slot, .. }) = items.get_mut(index) {
        *slot = name;
    }
}

pub fn toggle_group(items: &mut [Item], index: usize) {
    if let Some(Item::Group { collapsed, .. }) = items.get_mut(index) {
        *collapsed = !*collapsed;
    }
}

pub fn collapse_all(items: &mut [Item]) {
    for item in items.iter_mut() {
        if let Item::Group { collapsed, .. } = item {
            *collapsed = true;
        }
    }
}

pub fn move_up(items: &mut Vec<Item>, path: &[usize]) -> Option<Vec<usize>> {
    match path {
        [i] if *i > 0 => {
            let i = *i;
            let current = items.get(i)?.clone();
            let prev = items.get(i - 1)?.clone();
            if let Item::Group {
                collapsed: false,
                children,
                name,
            } = prev
            {
                if matches!(current, Item::Slot { .. }) {
                    items.remove(i);
                    let mut new_children = children;
                    new_children.push(current);
                    let child_idx = new_children.len() - 1;
                    items[i - 1] = Item::Group {
                        name,
                        collapsed: false,
                        children: new_children,
                    };
                    return Some(vec![i - 1, child_idx]);
                }
            }
            items.swap(i, i - 1);
            Some(vec![i - 1])
        }
        [g, c] if *g < items.len() => {
            let (g, c) = (*g, *c);
            let group = items.get_mut(g)?;
            match group {
                Item::Group { children, .. } => {
                    if c > 0 && c < children.len() {
                        children.swap(c, c - 1);
                        Some(vec![g, c - 1])
                    } else if c == 0 {
                        let slot = children.remove(0);
                        items.insert(g, slot);
                        Some(vec![g])
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn move_down(items: &mut Vec<Item>, path: &[usize]) -> Option<Vec<usize>> {
    match path {
        [i] if *i + 1 < items.len() => {
            let i = *i;
            let current = items.get(i)?.clone();
            let next = items.get(i + 1)?.clone();
            if let Item::Group {
                collapsed: false,
                children,
                name,
            } = next
            {
                if matches!(current, Item::Slot { .. }) {
                    items.remove(i);
                    let mut new_children = Vec::with_capacity(children.len() + 1);
                    new_children.push(current);
                    new_children.extend(children);
                    items[i] = Item::Group {
                        name,
                        collapsed: false,
                        children: new_children,
                    };
                    return Some(vec![i, 0]);
                }
            }
            items.swap(i, i + 1);
            Some(vec![i + 1])
        }
        [g, c] if *g < items.len() => {
            let (g, c) = (*g, *c);
            let group = items.get_mut(g)?;
            match group {
                Item::Group { children, .. } => {
                    if c + 1 < children.len() {
                        children.swap(c, c + 1);
                        Some(vec![g, c + 1])
                    } else if c < children.len() {
                        let slot = children.remove(c);
                        items.insert(g + 1, slot);
                        Some(vec![g + 1])
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}
