//! Host-independent checks for each new focused control observation.

use maekon_core::{config::PiiFilterLevel, models::focused_element::ElementRect};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const EDIT: i32 = 50004;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Property {
    Password,
    Enabled,
    Focused,
    Offscreen,
    Text,
    Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Bounds {
    fn size(self) -> Option<(i32, i32)> {
        let width = self.right.checked_sub(self.left)?;
        let height = self.bottom.checked_sub(self.top)?;
        if width <= 0 || height <= 0 {
            return None;
        }
        Some((width, height))
    }

    pub(super) fn center(self) -> Option<(i32, i32)> {
        let (width, height) = self.size()?;
        Some((self.left + width / 2, self.top + height / 2))
    }

    pub(super) fn position(self) -> Option<ElementRect> {
        let (width, height) = self.size()?;
        Some(ElementRect {
            x: self.left as f32,
            y: self.top as f32,
            width: width as f32,
            height: height as f32,
        })
    }
}

/// The provider's off-screen flag alone does not prove visibility. Cross-check
/// the hit-tested pixel, native focus and foreground with the cached element.
#[derive(Clone, Copy)]
pub(super) struct WindowState {
    pub window: usize,
    pub process: u32,
    pub owner: u32,
    pub root: usize,
    pub foreground: usize,
    pub focus: usize,
    pub hit: usize,
    pub visible: bool,
    pub iconic: bool,
    pub same_element: bool,
    pub control: i32,
    pub bounds: Bounds,
}

impl WindowState {
    pub(super) fn agrees(&self, kind: i32, bounds: Bounds) -> bool {
        self.owner == self.process
            && self.root != 0
            && self.root == self.foreground
            && self.focus == self.window
            && self.hit == self.window
            && self.visible
            && !self.iconic
            && self.same_element
            && self.control == kind
            && self.bounds == bounds
    }
}

impl Flag {
    pub(super) fn from_bool(value: i16) -> Option<Self> {
        match value {
            -1 => Some(Self::Yes),
            0 => Some(Self::No),
            _ => None,
        }
    }
}

pub(super) const MAX_FOCUS_UNITS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Flag {
    Yes,
    No,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadKind {
    Name,
    Text,
    Value,
}

#[derive(PartialEq, Eq)]
pub(super) struct FocusStamp {
    window: usize,
    process: u32,
    pattern: Option<ReadKind>,
}

impl FocusStamp {
    pub(super) fn checked(
        window: usize,
        process: u32,
        kind: i32,
        flag: impl Fn(Property) -> Option<Flag>,
    ) -> Option<Self> {
        if window == 0
            || process == 0
            || flag(Property::Password)? != Flag::No
            || flag(Property::Enabled)? != Flag::Yes
            || flag(Property::Focused)? != Flag::Yes
            || flag(Property::Offscreen)? == Flag::Yes
        {
            return None;
        }
        let pattern = if kind == EDIT {
            match flag(Property::Text) {
                Some(Flag::Yes) => Some(ReadKind::Text),
                Some(Flag::No | Flag::Unsupported) if flag(Property::Value) == Some(Flag::Yes) => {
                    Some(ReadKind::Value)
                }
                _ => None,
            }
        } else {
            None
        };
        Some(Self {
            window,
            process,
            pattern,
        })
    }
}

#[derive(Default)]
pub(super) struct FocusFields {
    pub(super) name: Option<Zeroizing<String>>,
    pub(super) value: Option<Zeroizing<String>>,
}

pub(super) trait FocusSource {
    type Text: std::ops::Deref<Target = [u16]>;
    fn current(&self, kind: i32, rect: Bounds) -> Option<FocusStamp>;
    fn read(&self, kind: ReadKind) -> Option<Self::Text>;
}

fn bounded(text: impl std::ops::Deref<Target = [u16]>) -> Option<Zeroizing<String>> {
    if text.is_empty() || text.len() > MAX_FOCUS_UNITS || text.contains(&0) {
        return None;
    }
    let mut result = Zeroizing::new(String::with_capacity(text.len().saturating_mul(3)));
    for c in char::decode_utf16(text.iter().copied()) {
        result.push(c.ok()?);
    }
    Some(result)
}

pub(super) fn read_focused(
    source: &impl FocusSource,
    kind: i32,
    rect: Bounds,
    level: PiiFilterLevel,
) -> Option<FocusFields> {
    if level == PiiFilterLevel::Strict || kind <= 0 {
        return None;
    }
    rect.center()?;
    let check = || source.current(kind, rect);
    let first = check()?;
    let name = source.read(ReadKind::Name).and_then(bounded);
    if check()? != first {
        return None;
    }
    let value = if let Some(pattern) = first.pattern {
        let result = source.read(pattern).and_then(bounded);
        if check()? != first {
            return None;
        }
        result
    } else {
        None
    };
    Some(FocusFields { name, value })
}
