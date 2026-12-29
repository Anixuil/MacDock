//! Animation and input are separate. A moving row can keep its position while a stale click
//! is disarmed. No title, path, image, command or message body is kept by the animation state.
use super::{Action, Page, Row, Target, View};
use std::{
    collections::HashMap,
    hash::{BuildHasher, Hash, RandomState},
};

thread_local! {
    static SALT: RandomState = RandomState::new();
}

pub(super) fn token(value: impl Hash) -> u64 {
    SALT.with(|state| state.hash_one(value))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Role {
    Header,
    Tile,
    Item,
    Toggle,
    Button,
    Quota,
    Track,
    Weather,
    Seek,
    Image,
    Progress,
    History,
    Label,
    Preview,
    Banner,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct Key(pub Role, pub u64);

impl Key {
    pub fn new(role: Role, identity: impl Hash) -> Self {
        Self(role, token(identity))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Binding {
    pub key: Key,
    pub proof: u64,
    pub access: u32,
}

pub(super) fn header_key(target: &Target) -> Key {
    let code = match target {
        Target::Open(page) => *page as u32,
        Target::Back => 100,
        Target::Close => 101,
        Target::Detach => 102,
        Target::PinWindow => 103,
        Target::ResizeWindow => 104,
        Target::Reorder(_, _) | Target::Invoke(_) => unreachable!("only navigation belongs in the header"),
    };
    Key(Role::Header, u64::from(code))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Identity {
    pub key: Key,
    pub proof: u64,
    pub movable: bool,
}

fn fingerprint(row: &Row) -> u64 {
    match row {
        Row::Heading(text) | Row::Text(text) => token(text),
        Row::Verbatim { caption, text } => token((caption, text)),
        Row::Item { id, title, detail } => token((id, title, detail)),
        Row::Toggle { id, title, on } => token((id, title, on)),
        Row::Buttons(entries) => token(entries),
        Row::NowPlaying(card) => token((card.key, card.playing, card.buttons)),
        Row::Weather(card) => token((&card.place, &card.checked, card.now.code, card.now.is_day,
            card.now.temperature.to_bits(), card.now.stale)),
        Row::Timeline { track, seek, .. } => token((track, seek)),
        Row::Quotas(items) => token(
            items
                .iter()
                .map(|q| (&q.source, &q.period, q.id))
                .collect::<Vec<_>>(),
        ),
        Row::Image { id, image, .. } => token((id, std::sync::Arc::as_ptr(image))),
        Row::Progress { title, fraction } => token((title, fraction.to_bits())),
        Row::BatteryHistory(_) => 0,
    }
}

// A page can contain nested readers without a navigation event. Link and attachment IDs inside
// a document are offsets. Associate them with that document, even when labels happen to match.
fn document(view: &View, parts: &[u64]) -> u64 {
    let rows = &view.rows;
    match view.page {
        // Approval actions already carry a request token. The ordinary text also contains a
        // once-per-second expiry countdown which must not move or disarm a live decision.
        Page::Approvals => token(
            rows.iter()
                .zip(parts)
                .filter_map(|(row, part)| match row {
                    Row::Verbatim { .. } => Some(*part),
                    Row::Item { id, .. } => Some(token(id)),
                    Row::Buttons(items) => Some(token(items.iter().map(|(id, _)| *id).collect::<Vec<_>>())),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        ),
        Page::Translate | Page::Notes => token(parts),
        Page::Clipboard if !view.page_scroll.iter().any(|(page, _)| *page == Page::Clipboard) => 0,
        Page::Mail | Page::Notifications | Page::Clipboard
            if rows
                .iter()
                .any(|r| matches!(r, Row::Verbatim { .. } | Row::Image { id: 0, .. } | Row::Text(_))) =>
        {
            token(
                rows.iter()
                    .zip(parts)
                    .filter_map(|(row, part)| {
                        matches!(
                            row,
                            Row::Heading(_) | Row::Verbatim { .. } | Row::Text(_) | Row::Image { id: 0, .. }
                        )
                        .then_some(*part)
                    })
                    .collect::<Vec<_>>(),
            )
        }
        _ => 0,
    }
}

fn signature(v: &View, parts: &[u64]) -> u64 {
    let home = if v.page == Page::Home { token(&v.tools) } else { 0 };
    token((
        v.page,
        v.revision,
        v.detached,
        v.step,
        v.page_scroll.len(),
        home,
        parts,
    ))
}

pub(super) fn current(v: &View) -> u64 {
    signature(v, &v.rows.iter().map(fingerprint).collect::<Vec<_>>())
}

pub(super) fn identities(v: &View) -> (Vec<Identity>, u64) {
    let parts: Vec<_> = v.rows.iter().map(fingerprint).collect();
    let doc = document(v, &parts);
    let mut result = Vec::with_capacity(v.rows.len());
    let mut counts = HashMap::new();
    let mut parent = 0;
    let mut parent_proof = 0;
    let mut sequence = 0u32;
    for (row, &part) in v.rows.iter().zip(&parts) {
        let (key, guard, movable) = match row {
            Row::Item { id, title, .. } => {
                let key = match v.page {
                    Page::Mail
                    | Page::Translate
                    | Page::Search
                    | Page::Capture
                    | Page::Links
                    | Page::Storage
                    | Page::Devices => token((doc, id, title)),
                    Page::Approvals => token((doc, id)),
                    _ => token(id),
                };
                // Composite list entries (including action rows and progress below them) move together.
                parent = key;
                sequence = 0;
                let guard = match v.page {
                    Page::Tasks
                    | Page::Devices
                    | Page::Weather
                    | Page::Countdown
                    | Page::Agents
                    | Page::Quotas => key,
                    _ => token((doc, part)),
                };
                parent_proof = guard;
                (Key(Role::Item, key), guard, true)
            }
            Row::Toggle { id, title, .. } => {
                let owner = if v.page == Page::Shelf { parent } else { 0 };
                (Key::new(Role::Toggle, (id, title, owner)), part, true)
            }
            Row::Buttons(items) => {
                let keys = items
                    .iter()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>();
                let key = Key::new(Role::Button, (doc, parent, keys));
                (key, token((doc, parent_proof, part)), true)
            }
            Row::Progress { title, .. } => {
                sequence += 1;
                // Battery names and quota periods have their own lifetimes. A removed device
                // must never cause the next device to animate from the old charge level.
                let label = match v.page {
                    Page::Quotas => title.split(" · ").next(),
                    Page::Devices | Page::Focus | Page::Countdown | Page::Tasks => title.split("  ").next(),
                    _ => None,
                };
                let key = match label {
                    Some(label) if !label.is_empty() => Key::new(Role::Progress, (parent, label)),
                    _ => Key::new(Role::Progress, (parent, sequence)),
                };
                (key, key.1, false)
            }
            Row::NowPlaying(card) => (Key(Role::Track, card.key), part, false),
            Row::Weather(_) => (Key(Role::Weather, part), part, false),
            Row::Timeline { track, .. } => (Key(Role::Seek, u64::from(*track)), part, false),
            Row::Quotas(_) => (Key(Role::Quota, part), part, false),
            Row::BatteryHistory(_) => (Key(Role::History, 0), 0, false),
            Row::Image { .. } => (Key(Role::Image, token((doc, part))), part, false),
            Row::Text(_) | Row::Verbatim { .. } | Row::Heading(_) => (Key(Role::Label, part), part, false),
        };
        *counts.entry(key).or_insert(0usize) += 1;
        result.push(Identity {
            key,
            proof: guard,
            movable,
        });
    }
    // Ambiguous rows are never paired by their list slot. One digest of the current order also
    // invalidates input on indistinguishable duplicates when the list changes underneath them.
    let mut list = None;
    for (index, row) in result.iter_mut().enumerate() {
        if counts[&row.key] > 1 {
            let order = *list.get_or_insert_with(|| token(&parts));
            row.key.1 = token((row.key.1, row.proof, order, index));
            row.proof = row.key.1;
            row.movable = false;
        }
    }
    (result, signature(v, &parts))
}

pub(super) fn compatible(a: &Target, b: &Target) -> bool {
    match (a, b) {
        (Target::Invoke(Action::Click(x)), Target::Invoke(Action::Click(y))) => x == y,
        (Target::Invoke(Action::Seek(a, _)), Target::Invoke(Action::Seek(b, _))) => a == b,
        (Target::Open(x), Target::Open(y)) => x == y,
        (Target::Close, Target::Close)
        | (Target::Back, Target::Back)
        | (Target::Detach, Target::Detach)
        | (Target::PinWindow, Target::PinWindow)
        | (Target::ResizeWindow, Target::ResizeWindow) => true,
        _ => false,
    }
}
