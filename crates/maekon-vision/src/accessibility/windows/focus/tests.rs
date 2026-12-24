//! Only the synthetic source supplies strings. The production guard owns
//! every decision, including when to discard a result already in flight.

use super::*;
use std::cell::{Cell, RefCell};
fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

const RECTANGLE: Bounds = Bounds {
    left: -230,
    top: 9,
    right: -10,
    bottom: 37,
};

struct SyntheticEdit {
    changes: Vec<(Property, Option<Flag>)>,
    lost_at: Option<usize>,
    switched: Option<(usize, usize, u32)>,
    protected_at: Option<usize>,
    checks: Cell<usize>,
    calls: RefCell<Vec<ReadKind>>,
    answer: RefCell<Option<Vec<u16>>>,
}

impl SyntheticEdit {
    fn new() -> Self {
        Self {
            changes: Vec::new(),
            lost_at: None,
            switched: None,
            protected_at: None,
            checks: Cell::new(0),
            calls: RefCell::new(Vec::new()),
            answer: RefCell::new(Some(utf16("USD -10.70 "))),
        }
    }

    fn read(&self, level: PiiFilterLevel) -> Option<String> {
        read_focused(self, EDIT, RECTANGLE, level)?
            .value
            .map(|v| v.to_string())
    }
}

impl FocusSource for SyntheticEdit {
    type Text = Vec<u16>;
    fn current(&self, kind: i32, _rect: Bounds) -> Option<FocusStamp> {
        let check = self.checks.get() + 1;
        self.checks.set(check);
        if self.lost_at == Some(check) {
            return None;
        }
        let (_, window, pid) = self
            .switched
            .filter(|(i, _, _)| *i == check)
            .unwrap_or((0, 11, 19));
        FocusStamp::checked(window, pid, kind, |property| {
            if self.protected_at == Some(check) && property == Property::Password {
                return Some(Flag::Yes);
            }
            if let Some((_, result)) = self.changes.iter().find(|(key, _)| *key == property) {
                return *result;
            }
            Some(
                if property == Property::Password || property == Property::Offscreen {
                    Flag::No
                } else {
                    Flag::Yes
                },
            )
        })
    }

    fn read(&self, kind: ReadKind) -> Option<Vec<u16>> {
        self.calls.borrow_mut().push(kind);
        match kind {
            ReadKind::Name => Some(utf16("Amount")),
            ReadKind::Text | ReadKind::Value => self.answer.borrow().clone(),
        }
    }
}

#[test]
fn rich_edit_prefers_live_text_and_retains_exact_separators() {
    let mut edit = SyntheticEdit::new();
    edit.changes
        .push((Property::Offscreen, Some(Flag::Unsupported)));
    assert_eq!(
        edit.read(PiiFilterLevel::Off).as_deref(),
        Some("USD -10.70 ")
    );
    edit.answer.replace(Some(utf16("첫 줄\r\n+10.07\r")));
    assert_eq!(
        edit.read(PiiFilterLevel::Off).as_deref(),
        Some("첫 줄\r\n+10.07\r")
    );
    assert_eq!(
        *edit.calls.borrow(),
        [
            ReadKind::Name,
            ReadKind::Text,
            ReadKind::Name,
            ReadKind::Text
        ]
    );
}

#[test]
fn edit_requires_a_positive_value_capability_without_text_support() {
    for signal in [Flag::No, Flag::Unsupported] {
        let mut edit = SyntheticEdit::new();
        edit.changes.push((Property::Text, Some(signal)));
        assert_eq!(
            edit.read(PiiFilterLevel::Basic).as_deref(),
            Some("USD -10.70 ")
        );
        assert_eq!(*edit.calls.borrow(), [ReadKind::Name, ReadKind::Value]);
        edit.changes
            .push((Property::Value, Some(Flag::Unsupported)));
        edit.calls.borrow_mut().clear();
        assert_eq!(edit.read(PiiFilterLevel::Standard), None);
        assert!(!edit.calls.borrow().contains(&ReadKind::Value));
    }
}

#[test]
fn strict_and_uncertain_or_protected_controls_never_request_strings() {
    let strict = SyntheticEdit::new();
    assert_eq!(strict.read(PiiFilterLevel::Strict), None);
    assert!(strict.calls.borrow().is_empty());
    for (key, blocked) in [
        (Property::Password, Flag::Yes),
        (Property::Enabled, Flag::No),
        (Property::Focused, Flag::No),
        (Property::Offscreen, Flag::Yes),
    ] {
        for value in [Some(blocked), None, Some(Flag::Unsupported)] {
            if key == Property::Offscreen && value == Some(Flag::Unsupported) {
                continue;
            }
            let mut edit = SyntheticEdit::new();
            edit.changes.push((key, value));
            assert_eq!(edit.read(PiiFilterLevel::Off), None);
            assert!(edit.calls.borrow().is_empty());
        }
    }
}

#[test]
fn identity_and_protection_must_hold_for_the_entire_read() {
    for at in [2, 3] {
        for (window, pid) in [(11, 99), (12, 19), (0, 19), (11, 0)] {
            let mut edit = SyntheticEdit::new();
            edit.switched = Some((at, window, pid));
            assert!(read_focused(&edit, EDIT, RECTANGLE, PiiFilterLevel::Basic).is_none());
            assert_eq!(edit.calls.borrow().len(), at - 1);
        }
        let mut edit = SyntheticEdit::new();
        edit.protected_at = Some(at);
        assert!(read_focused(&edit, EDIT, RECTANGLE, PiiFilterLevel::Off).is_none());
        assert_eq!(edit.calls.borrow().len(), at - 1);
    }
}

#[test]
fn invalid_or_unrepresentable_geometry_cannot_start_a_read() {
    for rect in [
        Bounds {
            right: RECTANGLE.left,
            ..RECTANGLE
        },
        Bounds {
            top: 88,
            ..RECTANGLE
        },
        Bounds {
            left: i32::MIN,
            right: i32::MAX,
            ..RECTANGLE
        },
        Bounds {
            top: i32::MIN,
            bottom: 3,
            ..RECTANGLE
        },
    ] {
        let edit = SyntheticEdit::new();
        assert!(read_focused(&edit, EDIT, rect, PiiFilterLevel::Basic).is_none());
        assert!(edit.calls.borrow().is_empty());
    }
}

#[test]
fn loss_of_identity_discards_the_name_and_any_started_read() {
    for lost_at in 1..=3 {
        let mut edit = SyntheticEdit::new();
        edit.lost_at = Some(lost_at);
        assert!(read_focused(&edit, EDIT, RECTANGLE, PiiFilterLevel::Off).is_none());
        assert_eq!(edit.calls.borrow().len(), lost_at - 1);
    }
}

#[test]
fn failed_or_malformed_text_never_falls_back_to_another_provider_value() {
    for value in [
        None,
        Some(utf16("")),
        Some(utf16("secret\0tail")),
        Some(vec![0xd811]),
    ] {
        let edit = SyntheticEdit::new();
        edit.answer.replace(value);
        assert_eq!(edit.read(PiiFilterLevel::Off), None);
        assert_eq!(*edit.calls.borrow(), [ReadKind::Name, ReadKind::Text]);
    }
    let mut edit = SyntheticEdit::new();
    edit.changes.push((Property::Text, None));
    assert_eq!(edit.read(PiiFilterLevel::Off), None);
    assert!(!edit.calls.borrow().contains(&ReadKind::Value));
}

#[test]
fn length_limit_counts_utf16_units_and_never_returns_a_prefix() {
    let mut edit = SyntheticEdit::new();
    let exact = "🧾".repeat(MAX_FOCUS_UNITS / 2);
    for support in [Flag::Yes, Flag::No] {
        edit.changes = vec![(Property::Text, Some(support))];
        edit.answer.replace(Some(utf16(exact.as_str())));
        assert_eq!(
            edit.read(PiiFilterLevel::Off).as_deref(),
            Some(exact.as_str())
        );
        edit.answer
            .replace(Some(utf16(format!("{exact}1").as_str())));
        assert_eq!(edit.read(PiiFilterLevel::Off), None);
    }
}

#[test]
fn a_document_cannot_be_read_as_an_edit() {
    let edit = SyntheticEdit::new();
    let fields =
        read_focused(&edit, 50030, RECTANGLE, PiiFilterLevel::Standard).expect("checked label");
    assert_eq!(fields.name.as_deref().map(String::as_str), Some("Amount"));
    assert!(fields.value.is_none());
    assert_eq!(*edit.calls.borrow(), [ReadKind::Name]);
}

#[test]
fn empty_handles_and_invalid_kinds_prevent_the_first_read() {
    for (window, pid) in [(0, 19), (11, 0)] {
        let mut edit = SyntheticEdit::new();
        edit.switched = Some((1, window, pid));
        assert!(read_focused(&edit, EDIT, RECTANGLE, PiiFilterLevel::Standard).is_none());
        assert!(edit.calls.borrow().is_empty());
    }
    for kind in [-1, 0] {
        let edit = SyntheticEdit::new();
        assert!(read_focused(&edit, kind, RECTANGLE, PiiFilterLevel::Basic).is_none());
        assert!(edit.calls.borrow().is_empty());
    }
}

#[test]
fn hit_test_uses_the_correct_screen_pixel_and_rejects_degenerate_edges() {
    assert_eq!(RECTANGLE.center(), Some((-120, 23)));
    assert_eq!(
        Bounds {
            left: -1,
            top: -1,
            right: 0,
            bottom: 0
        }
        .center(),
        Some((-1, -1))
    );
    assert_eq!(
        Bounds {
            right: RECTANGLE.left - 1,
            ..RECTANGLE
        }
        .center(),
        None
    );
    assert_eq!(
        Bounds {
            bottom: RECTANGLE.top,
            ..RECTANGLE
        }
        .center(),
        None
    );
    assert_eq!(
        RECTANGLE.position().map(|r| (r.x, r.y, r.width, r.height)),
        Some((-230.0, 9.0, 220.0, 28.0))
    );
    assert!(Bounds {
        top: i32::MIN,
        ..RECTANGLE
    }
    .position()
    .is_none());
}

#[test]
fn only_strict_variant_bool_values_define_true_and_false() {
    assert_eq!(Flag::from_bool(-1), Some(Flag::Yes));
    assert_eq!(Flag::from_bool(0), Some(Flag::No));
    assert_eq!(Flag::from_bool(1), None);
    assert_eq!(Flag::from_bool(i16::MIN), None);
}

#[test]
fn native_observations_must_each_confirm_the_same_visible_target() {
    let state = WindowState {
        window: 41,
        process: 71,
        owner: 71,
        root: 3,
        foreground: 3,
        focus: 41,
        hit: 41,
        visible: true,
        iconic: false,
        same_element: true,
        control: EDIT,
        bounds: RECTANGLE,
    };
    assert!(state.agrees(EDIT, RECTANGLE));
    for change in [
        WindowState { owner: 7, ..state },
        WindowState {
            root: 0,
            foreground: 0,
            ..state
        },
        WindowState {
            foreground: 5,
            ..state
        },
        WindowState { focus: 4, ..state },
        WindowState { hit: 8, ..state },
        WindowState {
            visible: false,
            ..state
        },
        WindowState {
            iconic: true,
            ..state
        },
        WindowState {
            same_element: false,
            ..state
        },
        WindowState {
            control: 50030,
            ..state
        },
        WindowState {
            bounds: Bounds {
                left: 1,
                ..RECTANGLE
            },
            ..state
        },
    ] {
        assert!(!change.agrees(EDIT, RECTANGLE));
    }
}
