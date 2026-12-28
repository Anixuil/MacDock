//! The UI thread publishes visible controls. COM providers carry only a window
//! incarnation and a node key, never a pointer into App, a flyout or a row.
use super::Element;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::RECT,
    UI::Accessibility::{
        NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_LastChild,
        NavigateDirection_NextSibling, NavigateDirection_Parent, NavigateDirection_PreviousSibling,
    },
};

const LIFETIME: Duration = Duration::from_secs(2);
const MAX_PENDING: usize = 32;
static NEXT: AtomicU64 = AtomicU64::new(1);
fn unique() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub window: isize,
    pub instance: u64,
    pub node: u64,
}
impl Key {
    pub fn root(self) -> Self {
        Self { node: 0, ..self }
    }
    pub fn is_root(self) -> bool {
        self.node == 0
    }
}

pub(super) struct Item {
    pub key: Key,
    pub data: Element,
}

pub(super) struct Tree {
    pub root: Key,
    pub name: String,
    pub items: Vec<Item>,
    pub bounds: RECT,
}

fn valid(bounds: RECT) -> bool {
    bounds.left < bounds.right && bounds.top < bounds.bottom
}
fn contains(bounds: RECT, x: f64, y: f64) -> bool {
    x >= bounds.left as f64 && x < bounds.right as f64 && y >= bounds.top as f64 && y < bounds.bottom as f64
}

impl Tree {
    pub fn item(&self, key: Key) -> Option<&Element> {
        self.items.iter().find(|e| e.key == key).map(|e| &e.data)
    }
    pub fn focus(&self) -> Option<Key> {
        self.items
            .iter()
            .find(|e| e.data.focused && e.data.id != 0)
            .map(|e| e.key)
    }
    pub fn at(&self, x: f64, y: f64) -> Option<Key> {
        if !contains(self.bounds, x, y) {
            return None;
        }
        Some(
            self.items
                .iter()
                .rev()
                .find(|i| contains(i.data.bounds, x, y))
                .map_or(self.root, |i| i.key),
        )
    }
    pub fn navigate(&self, key: Key, direction: NavigateDirection) -> Option<Key> {
        if self.root != key.root() {
            return None;
        }
        if key.is_root() {
            return match direction {
                NavigateDirection_FirstChild => self.items.first(),
                NavigateDirection_LastChild => self.items.last(),
                _ => None,
            }
            .map(|item| item.key);
        }
        let at = self.items.iter().position(|e| e.key == key)?;
        let index = match direction {
            NavigateDirection_Parent => return Some(self.root),
            NavigateDirection_PreviousSibling => at.checked_sub(1)?,
            NavigateDirection_NextSibling => at + 1,
            _ => return None,
        };
        self.items.get(index).map(|e| e.key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Invoke,
    Focus,
}

struct Pending {
    key: Key,
    id: u32,
    operation: Operation,
    checked: Option<bool>,
    issued: Instant,
}

#[derive(Default)]
pub(super) struct Registry {
    windows: HashMap<isize, Arc<Tree>>,
    pending: Vec<Pending>,
}

pub(super) struct Change {
    pub tree: Arc<Tree>,
    pub structure: bool,
    pub focus: Option<Key>,
    pub toggles: Vec<(Key, bool)>,
}

impl Registry {
    pub fn publish(&mut self, window: isize, title: &str, mut elements: Vec<Element>) -> Option<Change> {
        elements.retain(|e| valid(e.bounds) && !e.name.trim().is_empty());
        if elements.is_empty() {
            self.remove(window);
            return None;
        }
        let previous = self.windows.get(&window);
        let matching = previous.filter(|old| old.name == title);
        if let Some(old) = matching {
            if old.items.iter().map(|e| &e.data).eq(elements.iter()) {
                return None;
            }
        }

        // Duplicate action identifiers cannot be dispatched unambiguously.
        // Keep their names readable and expose no Invoke or Toggle pattern.
        let mut counts = HashMap::<u32, usize>::new();
        for e in &elements {
            *counts.entry(e.id).or_default() += 1;
        }
        let root = previous.map_or_else(
            || Key {
                window,
                instance: unique(),
                node: 0,
            },
            |old| old.root,
        );
        let mut items = Vec::with_capacity(elements.len());
        let mut bounds = elements[0].bounds;
        let mut toggles = Vec::new();
        let mut focused = false;
        for (index, mut data) in elements.into_iter().enumerate() {
            if counts[&data.id] != 1 {
                data.id = 0;
            }
            data.focused &= data.id != 0 && !focused;
            focused |= data.focused;
            bounds.left = bounds.left.min(data.bounds.left);
            bounds.top = bounds.top.min(data.bounds.top);
            bounds.right = bounds.right.max(data.bounds.right);
            bounds.bottom = bounds.bottom.max(data.bounds.bottom);
            // A reused hit-test slot must not let yesterday's provider invoke
            // today's new control. Geometry and focus changes keep identity.
            let prior = matching.and_then(|old| old.items.get(index)).filter(|old| {
                old.data.id == data.id
                    && old.data.name == data.name
                    && old.data.checked.is_some() == data.checked.is_some()
            });
            let key = prior.map_or_else(
                || Key {
                    node: unique(),
                    ..root
                },
                |old| old.key,
            );
            if let Some(new) = data.checked {
                if prior.is_some_and(|old| old.data.checked != data.checked) {
                    toggles.push((key, new));
                }
            }
            items.push(Item { key, data });
        }
        let tree = Arc::new(Tree {
            root,
            name: title.to_owned(),
            items,
            bounds,
        });
        let structure = previous.is_some_and(|old| {
            !old.items
                .iter()
                .map(|i| i.key)
                .eq(tree.items.iter().map(|i| i.key))
        });
        let focus = tree
            .focus()
            .filter(|key| previous.and_then(|old| old.focus()) != Some(*key));
        self.pending.retain(|ticket| {
            ticket.key.window != window
                || tree
                    .item(ticket.key)
                    .is_some_and(|e| e.id == ticket.id && e.checked == ticket.checked)
        });
        self.windows.insert(window, tree.clone());
        Some(Change {
            tree,
            structure,
            focus,
            toggles,
        })
    }

    pub fn remove(&mut self, window: isize) -> bool {
        self.pending.retain(|p| p.key.window != window);
        self.windows.remove(&window).is_some()
    }

    pub fn read(&self, window: isize) -> Option<Arc<Tree>> {
        self.windows.get(&window).cloned()
    }

    pub fn resolve(&self, key: Key) -> Option<Arc<Tree>> {
        self.read(key.window)
            .filter(|t| t.root == key.root() && (key.is_root() || t.item(key).is_some()))
    }

    pub fn issue(&mut self, key: Key, op: Operation, now: Instant) -> Option<u32> {
        let tree = self.resolve(key)?;
        let item = tree.item(key)?;
        if item.id == 0 {
            return None;
        }
        self.pending
            .retain(|p| now.saturating_duration_since(p.issued) < LIFETIME);
        if self.pending.len() >= MAX_PENDING || self.pending.iter().any(|p| p.key == key && p.operation == op)
        {
            return None;
        }
        self.pending.push(Pending {
            key,
            id: item.id,
            operation: op,
            checked: item.checked,
            issued: now,
        });
        Some(item.id)
    }

    pub fn withdraw(&mut self, key: Key, op: Operation) {
        self.pending.retain(|p| p.key != key || p.operation != op);
    }

    pub fn take(&mut self, window: isize, id: u32, op: Operation, now: Instant) -> bool {
        let Some(index) = self
            .pending
            .iter()
            .position(|p| p.key.window == window && p.id == id && p.operation == op)
        else {
            return false;
        };
        let p = self.pending.swap_remove(index);
        now.saturating_duration_since(p.issued) < LIFETIME
            && self.resolve(p.key).is_some_and(|t| {
                t.item(p.key)
                    .is_some_and(|e| e.id == id && e.checked == p.checked)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TARGET: isize = 33;
    fn item(id: u32, name: &str, x: i32) -> Element {
        Element {
            id,
            name: name.into(),
            bounds: RECT {
                left: x,
                top: -26,
                right: x + 30,
                bottom: 0,
            },
            checked: None,
            focused: false,
        }
    }

    #[test]
    fn navigation_uses_visible_items_screen_coordinates_and_correct_edges() {
        let mut registry = Registry::default();
        let mut invalid = item(2, "Hidden", 40);
        invalid.bounds.bottom = invalid.bounds.top;
        let mut right = item(3, "Right", -40);
        right.focused = true;
        let tree = registry
            .publish(TARGET, "Tools", vec![item(1, "Left", -70), invalid, right])
            .unwrap()
            .tree;
        assert_eq!(tree.items.len(), 2);
        let a = tree.navigate(tree.root, NavigateDirection_FirstChild).unwrap();
        let b = tree.navigate(tree.root, NavigateDirection_LastChild).unwrap();
        assert_eq!(tree.navigate(a, NavigateDirection_NextSibling), Some(b));
        assert_eq!(tree.navigate(b, NavigateDirection_PreviousSibling), Some(a));
        assert_eq!(tree.navigate(b, NavigateDirection_Parent), Some(tree.root));
        assert_eq!(tree.navigate(b, NavigateDirection_NextSibling), None);
        assert_eq!(tree.at(-40., -3.), Some(b));
        assert_eq!(tree.at(-10., -3.), None);
        assert_eq!(tree.at(f64::NAN, 0.), None);
        assert_eq!(tree.focus(), Some(b));
    }

    #[test]
    fn readonly_approval_and_duplicate_ids_never_generate_actions() {
        let mut registry = Registry::default();
        let tree = registry
            .publish(
                TARGET,
                "Approvals",
                vec![item(0, "Allow", 0), item(4, "A", 40), item(4, "B", 80)],
            )
            .unwrap()
            .tree;
        for kid in &tree.items {
            assert!(registry
                .issue(kid.key, Operation::Invoke, Instant::now())
                .is_none());
            assert!(registry
                .issue(kid.key, Operation::Focus, Instant::now())
                .is_none());
        }
        assert!(!registry.take(TARGET, 4, Operation::Invoke, Instant::now()));
    }

    #[test]
    fn actions_are_single_use_typed_expiring_and_bound_to_the_control() {
        let mut r = Registry::default();
        let key = r
            .publish(TARGET, "Page", vec![item(1, "First", 10)])
            .unwrap()
            .tree
            .items[0]
            .key;
        let now = Instant::now();
        assert_eq!(r.issue(key, Operation::Focus, now), Some(1));
        assert!(!r.take(TARGET, 1, Operation::Invoke, now));
        assert!(!r.take(TARGET + 1, 1, Operation::Focus, now));
        assert!(r.take(TARGET, 1, Operation::Focus, now));
        assert!(!r.take(TARGET, 1, Operation::Focus, now));
        r.issue(key, Operation::Invoke, now);
        assert!(!r.take(TARGET, 1, Operation::Invoke, now + LIFETIME));
        r.issue(key, Operation::Invoke, now);
        r.publish(TARGET, "Page", vec![item(1, "Replacement", 10)]);
        assert!(!r.take(TARGET, 1, Operation::Invoke, now));
        assert!(r.resolve(key).is_none());
        r.remove(TARGET);
        r.publish(TARGET, "Page", vec![item(1, "First", 10)]);
        assert!(r.resolve(key).is_none());
    }

    #[test]
    fn changing_check_state_invalidates_the_outstanding_toggle_only() {
        let mut r = Registry::default();
        let mut e = item(8, "Enabled", 0);
        e.checked = Some(false);
        let key = r.publish(TARGET, "Options", vec![e.clone()]).unwrap().tree.items[0].key;
        let now = Instant::now();
        r.issue(key, Operation::Invoke, now);
        e.checked = Some(true);
        let diff = r.publish(TARGET, "Options", vec![e]).unwrap();
        assert_eq!(diff.toggles, vec![(key, true)]);
        assert!(!diff.structure);
        assert!(!r.take(TARGET, 8, Operation::Invoke, now));
        assert!(r.resolve(key).is_some());
    }
}
