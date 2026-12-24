//! Finds the on-screen table cell that holds the unit price the user asked for (#14442).
//!
//! Everything here is a judgement over one [`Scene`] that an adapter read from the
//! accessibility tree. Nothing here opens a window, draws, or grants a permission: the
//! session decides which window may be read, and a [`Target`] only describes the scene it
//! came from. A cell is offered only when the item, the month, the column and the unit are
//! all known and all match. One word that is not understood holds the guidance.
//!
//! Contract: `docs/contracts/price-cell-guidance.md`.

use std::fmt;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::models::purchase_quote_review::QuantityUnit;

/// How long the pointer stays on one cell before that cell counts as chosen.
pub const DWELL: Duration = Duration::from_millis(500);

// Headings and labels are compared without spaces and in lower case.
const CONFIRMED: [&str; 3] = ["확정단가", "confirmedunitprice", "confirmedprice"];
const ITEM: [&str; 12] = [
    "품목코드",
    "품목번호",
    "품번",
    "품목",
    "자재코드",
    "자재번호",
    "itemcode",
    "itemnumber",
    "itemno.",
    "item",
    "partnumber",
    "partno.",
];
const UNIT: [&str; 8] = [
    "단위",
    "통화/단위",
    "통화",
    "unit",
    "currency/unit",
    "currency",
    "unitofmeasure",
    "uom",
];
/// A row label that ends with one of these adds up other rows.
const SUM: [&str; 5] = ["소계", "합계", "총계", "누계", "total"];
const CURRENCIES: [(&str, &str); 6] = [
    ("krw", "KRW"),
    ("원", "KRW"),
    ("usd", "USD"),
    ("eur", "EUR"),
    ("jpy", "JPY"),
    ("cny", "CNY"),
];
const MEASURES: [(&str, &str); 6] = [
    ("ea", "EA"),
    ("개", "EA"),
    ("box", "BOX"),
    ("박스", "BOX"),
    ("kg", "KG"),
    ("set", "SET"),
];
const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// A rectangle in physical screen pixels. `right` and `bottom` lie outside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// What the application lets the user do with one cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Editable,
    #[default]
    ReadOnly,
    Password,
    /// The cell spans several rows or columns, so it belongs to no single price.
    Merged,
}

/// One body cell. A password cell has an empty `text`; the adapter drops what it read.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cell {
    /// The id the application gave the cell, or empty. It is compared, never interpreted.
    pub id: String,
    pub text: String,
    pub access: Access,
    pub area: Area,
    /// The whole cell can be seen: not scrolled away, not clipped, nothing on top of it.
    pub visible: bool,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub id: String,
    pub cells: Vec<Cell>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Table {
    pub id: String,
    pub name: String,
    /// The headings above each column, outermost first.
    pub columns: Vec<Vec<String>>,
    pub rows: Vec<Row>,
}

/// What one window showed at one moment.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scene {
    /// Opaque name of the document in the window, for example its address.
    pub document: String,
    /// Pixels per logical inch where the window is.
    pub dpi: u32,
    pub tables: Vec<Table>,
}

/// The place of one cell in one scene. It means nothing in any other scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spot {
    pub table: usize,
    pub row: usize,
    pub column: usize,
}

/// The cell the pointer is on, found by asking the window what is at that point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pointed {
    pub x: i32,
    pub y: i32,
    pub spot: Spot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Month {
    pub year: u16,
    pub month: u8,
}

/// The price line the user took from the reviewed quote, and the month they chose.
#[derive(Clone, PartialEq, Eq)]
pub struct Wanted {
    item: String,
    currency: String,
    unit: QuantityUnit,
    month: Month,
}

impl Wanted {
    /// `None` when the item or the currency is blank, because a blank would match blank cells.
    pub fn new(item: &str, currency: &str, unit: QuantityUnit, month: Month) -> Option<Self> {
        let (item, currency) = (item.trim(), currency.trim());
        (!item.is_empty() && !currency.is_empty()).then(|| Self {
            item: item.to_owned(),
            currency: currency.to_owned(),
            unit,
            month,
        })
    }
}

/// Why a cell is not offered. Later reasons are closer to a match: the reason given for a
/// whole scene is the latest one any of its cells reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The window could not be read.
    Unreadable,
    /// The window has no table in its accessibility tree, for example only a picture.
    NoTable,
    OtherColumn,
    Subtotal,
    OtherItem,
    /// A word above the price column is not understood.
    HeadingUnclear,
    OtherMonth,
    MonthUnknown,
    OtherUnit,
    UnitUnknown,
    Password,
    ReadOnly,
    Merged,
    NotVisible,
    SeveralRows,
    SeveralColumns,
    /// The chosen cell is no longer on the screen.
    Changed,
}

/// A read-only reference to one cell of the current scene.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Target {
    /// The scene this reference belongs to. See [`Guide::choose`].
    pub scene: u64,
    pub spot: Spot,
    /// Not passed on: an address may carry a session token.
    #[serde(skip)]
    pub document: String,
    pub table: String,
    pub row: String,
    pub field: String,
    pub item: String,
    pub headings: Vec<String>,
    /// What the cell shows now. An empty string is an empty cell.
    pub current: String,
    pub area: Area,
    pub dpi: u32,
}

/// Everything the user may be shown at this moment.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct View {
    pub scene: u64,
    /// The one cell to outline.
    pub target: Option<Target>,
    /// Why nothing is outlined.
    pub reason: Option<Reason>,
    /// Every cell that matches, in reading order, for choosing one with the keyboard.
    pub candidates: Vec<Target>,
}

// Tables come from another application. Their contents stay out of logs.
impl fmt::Debug for Scene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Scene({} tables)", self.tables.len())
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Target(scene {}, {:?})", self.scene, self.spot)
    }
}

impl fmt::Debug for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "View({:?}, {:?})", self.target, self.reason)
    }
}

/// How the current content of the target compares with the price from the quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "price", rename_all = "snake_case")]
pub enum Current {
    Empty,
    Same,
    Other(u64),
    /// Not a plain whole number. A blank or a placeholder is not an empty cell.
    NotANumber,
}

impl Current {
    pub fn compare(text: &str, price: u64) -> Self {
        if text.is_empty() {
            return Self::Empty;
        }
        match whole_number(text) {
            Some(value) if value == price => Self::Same,
            Some(value) => Self::Other(value),
            None => Self::NotANumber,
        }
    }
}

/// Digits, or digits in groups of three: `14800`, `14,800`.
fn whole_number(text: &str) -> Option<u64> {
    let mut groups = text.split(',');
    let first = groups.next()?;
    let digits = |group: &str| group.bytes().all(|b| b.is_ascii_digit());
    let mut number = first.to_owned();
    let mut grouped = false;
    for group in groups {
        if group.len() != 3 {
            return None;
        }
        grouped = true;
        number.push_str(group);
    }
    if !digits(&number) || first.is_empty() || (grouped && first.len() > 3) {
        return None;
    }
    number.parse().ok()
}

fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_heading(path: &[String], words: &[&str]) -> bool {
    words.contains(&plain(&path.concat()).as_str())
}

/// `Confirmed price (KRW/EA)` and `Confirmed price (Dec 2026)` are a heading and a note.
fn split_note(text: &str) -> [&str; 2] {
    text.trim()
        .strip_suffix(')')
        .and_then(|text| text.rsplit_once('('))
        .map_or([text, ""], |(name, note)| [name, note])
}

/// A year, a month or both, as a number or a name, or with the Korean words for them.
fn month_words(text: &str) -> Option<(Option<u16>, Option<u8>)> {
    let text = plain(text);
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    let mut prev_digit: Option<bool> = None;
    for (idx, ch) in text.char_indices() {
        let is_digit = ch.is_ascii_digit();
        if prev_digit.is_some_and(|prev| prev != is_digit) {
            parts.push(&text[start..idx]);
            start = idx;
        }
        prev_digit = Some(is_digit);
    }
    if !text.is_empty() {
        parts.push(&text[start..]);
    }
    let year = |text: &str| text.parse().ok().filter(|y| (2000..2100).contains(y));
    let month = |text: &str| text.parse().ok().filter(|m| (1..=12).contains(m));
    let named = |text: &str| {
        let text = text.trim_end_matches('.');
        let found = MONTHS
            .iter()
            .zip(1..)
            .find(|(name, _)| name.starts_with(text));
        found.filter(|_| text.len() >= 3).map(|(_, number)| number)
    };
    match parts[..] {
        [y, "년", m, "월"] | [y, "-" | "." | "/", m] => Some((Some(year(y)?), Some(month(m)?))),
        [y, "년"] => Some((Some(year(y)?), None)),
        [m, "월"] => Some((None, Some(month(m)?))),
        [name, y] => Some((Some(year(y)?), Some(named(name)?))),
        [name] => Some((None, Some(named(name)?))),
        _ => None,
    }
}

/// The distinct values seen for one fact. Only a single value settles it.
#[derive(Clone)]
struct Seen<T>(Vec<T>);

impl<T> Default for Seen<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: PartialEq> Seen<T> {
    fn add(&mut self, value: T) {
        if !self.0.contains(&value) {
            self.0.push(value);
        }
    }

    fn only(&self) -> Option<&T> {
        match &self.0[..] {
            [one] => Some(one),
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
struct Units {
    currency: Seen<&'static str>,
    measure: Seen<&'static str>,
}

impl Units {
    /// False when a word is neither a known currency nor a known measure.
    fn add(&mut self, text: &str) -> bool {
        let code = |words: &[(&str, &'static str)], word: &str| {
            let found = words.iter().find(|(name, _)| *name == word);
            found.map(|(_, code)| *code)
        };
        text.split(['/', ' ']).map(plain).all(|word| {
            if let Some(currency) = code(&CURRENCIES, &word) {
                self.currency.add(currency);
            } else if let Some(measure) = code(&MEASURES, &word) {
                self.measure.add(measure);
            } else {
                return word.is_empty();
            }
            true
        })
    }
}

/// What the headings above one column say.
#[derive(Default)]
struct Heading {
    confirmed: bool,
    unclear: bool,
    year: Seen<u16>,
    month: Seen<u8>,
    units: Units,
}

impl Heading {
    fn read(path: &[String]) -> Self {
        let mut heading = Self::default();
        for text in path.iter().flat_map(|text| split_note(text)) {
            if CONFIRMED.contains(&plain(text).as_str()) {
                heading.confirmed = true;
            } else if let Some((year, month)) = month_words(text) {
                year.into_iter().for_each(|year| heading.year.add(year));
                month.into_iter().for_each(|month| heading.month.add(month));
            } else if !heading.units.add(text) {
                heading.unclear = true;
            }
        }
        heading
    }

    fn month(&self) -> Option<Month> {
        let (year, month) = (*self.year.only()?, *self.month.only()?);
        Some(Month { year, month })
    }
}

/// What makes a cell the same field in another scene: everything but its place and content.
#[derive(Clone, PartialEq, Eq)]
struct Key {
    document: String,
    table: (String, String),
    row: String,
    field: String,
    headings: Vec<String>,
    items: Vec<String>,
}

impl Table {
    /// The texts of `row` in the columns whose heading is one of `words`.
    fn texts<'a>(&'a self, row: &'a Row, words: &'a [&str]) -> impl Iterator<Item = &'a str> {
        let cells = self.columns.iter().zip(&row.cells);
        cells
            .filter(|(path, _)| is_heading(path, words))
            .map(|(_, cell)| cell.text.trim())
    }

    fn check(&self, row: &Row, heading: &Heading, cell: &Cell, wanted: &Wanted) -> Option<Reason> {
        if !heading.confirmed {
            return Some(Reason::OtherColumn);
        }
        let sums = |cell: &Cell| SUM.iter().any(|word| plain(&cell.text).ends_with(word));
        if row.cells.iter().any(sums) {
            return Some(Reason::Subtotal);
        }
        if !self.texts(row, &ITEM).any(|text| text == wanted.item) {
            return Some(Reason::OtherItem);
        }
        if heading.unclear {
            return Some(Reason::HeadingUnclear);
        }
        match heading.month() {
            None => return Some(Reason::MonthUnknown),
            Some(month) if month != wanted.month => return Some(Reason::OtherMonth),
            Some(_) => {}
        }
        let mut units = heading.units.clone();
        if !self.texts(row, &UNIT).all(|text| units.add(text)) {
            return Some(Reason::UnitUnknown);
        }
        let measure = match wanted.unit {
            QuantityUnit::Each => "EA",
            QuantityUnit::Box => "BOX",
        };
        match (units.currency.only(), units.measure.only()) {
            (Some(currency), Some(found)) if *currency == wanted.currency && *found == measure => {}
            (Some(_), Some(_)) => return Some(Reason::OtherUnit),
            _ => return Some(Reason::UnitUnknown),
        }
        match cell.access {
            Access::Password => Some(Reason::Password),
            Access::ReadOnly => Some(Reason::ReadOnly),
            Access::Merged => Some(Reason::Merged),
            Access::Editable => (!cell.visible).then_some(Reason::NotVisible),
        }
    }
}

impl Scene {
    fn spots(&self) -> impl Iterator<Item = Spot> + '_ {
        self.tables.iter().enumerate().flat_map(|(table, t)| {
            t.rows.iter().enumerate().flat_map(move |(row, r)| {
                (0..r.cells.len()).map(move |column| Spot { table, row, column })
            })
        })
    }

    fn at(&self, spot: Spot) -> Option<(&Table, &Row, &[String], &Cell)> {
        let table = self.tables.get(spot.table)?;
        let row = table.rows.get(spot.row)?;
        let path = table.columns.get(spot.column)?;
        Some((table, row, path, row.cells.get(spot.column)?))
    }

    /// `None` when the cell is the one the user asked for.
    fn check(&self, spot: Spot, wanted: &Wanted) -> Option<Reason> {
        self.at(spot)
            .map_or(Some(Reason::Changed), |(table, row, path, cell)| {
                table.check(row, &Heading::read(path), cell, wanted)
            })
    }

    /// Every matching cell, or the reason the closest one does not match.
    pub fn matches(&self, wanted: &Wanted) -> Result<Vec<Spot>, Reason> {
        let mut found = Vec::new();
        let mut closest = Reason::NoTable;
        for (table, t) in self.tables.iter().enumerate() {
            let headings: Vec<_> = t.columns.iter().map(|path| Heading::read(path)).collect();
            for (row, r) in t.rows.iter().enumerate() {
                for (column, (cell, heading)) in r.cells.iter().zip(&headings).enumerate() {
                    match t.check(r, heading, cell, wanted) {
                        None => found.push(Spot { table, row, column }),
                        Some(reason) => closest = closest.max(reason),
                    }
                }
            }
        }
        if found.is_empty() {
            return Err(closest);
        }
        Ok(found)
    }

    fn key(&self, spot: Spot) -> Option<Key> {
        let (table, row, path, cell) = self.at(spot)?;
        Some(Key {
            document: self.document.clone(),
            table: (table.id.clone(), table.name.clone()),
            row: row.id.clone(),
            field: cell.id.clone(),
            headings: path.to_vec(),
            items: table.texts(row, &ITEM).map(str::to_owned).collect(),
        })
    }

    /// The place of `key`, unless it is gone or two cells cannot be told apart.
    fn find(&self, key: &Key) -> Option<Spot> {
        let mut same = self
            .spots()
            .filter(|spot| self.key(*spot).as_ref() == Some(key));
        same.next().filter(|_| same.next().is_none())
    }

    fn describe(&self, scene: u64, spot: Spot, wanted: &Wanted) -> Option<Target> {
        let (table, row, path, cell) = self.at(spot)?;
        Some(Target {
            scene,
            spot,
            document: self.document.clone(),
            table: table.name.clone(),
            row: row.id.clone(),
            field: cell.id.clone(),
            item: wanted.item.clone(),
            headings: path.to_vec(),
            current: cell.text.clone(),
            area: cell.area,
            dpi: self.dpi,
        })
    }
}

struct Pick {
    key: Key,
    spot: Spot,
    /// Chosen from the list, where the user saw every match.
    listed: bool,
}

/// Where the pointer is and since when it has stayed on that cell.
struct Rest {
    at: (i32, i32),
    key: Key,
    since: Option<Instant>,
}

/// The guidance for one wanted price, from the first look at the window until it ends.
/// Dropping it drops everything that was read.
pub struct Guide {
    wanted: Wanted,
    /// Names the current scene. Any change to the tables, the document or the display scale
    /// starts a new one, so whatever was answered or agreed for an earlier one is void.
    number: u64,
    scene: Option<Scene>,
    pick: Option<Pick>,
    picks: u64,
    rest: Option<Rest>,
    lost: bool,
}

impl Guide {
    pub fn new(wanted: Wanted) -> Self {
        Self {
            wanted,
            number: 0,
            scene: None,
            pick: None,
            picks: 0,
            rest: None,
            lost: false,
        }
    }

    pub fn wanted(&self) -> &Wanted {
        &self.wanted
    }

    /// How often the user has chosen a cell. Looking alone never raises it, so it tells a
    /// user at work from a window that is only open.
    pub fn picks(&self) -> u64 {
        self.picks
    }

    /// Takes what the window shows now. The choice follows its field to a new place, but
    /// only when exactly one cell there is still that field.
    pub fn observe(&mut self, scene: Scene, pointed: Option<Pointed>, now: Instant) -> View {
        if self.scene.as_ref() != Some(&scene) {
            self.number += 1;
            if let Some(pick) = self.pick.take() {
                let spot = scene.find(&pick.key);
                self.lost = spot.is_none();
                self.pick = spot.map(|spot| Pick { spot, ..pick });
            }
        }
        self.follow(&scene, pointed, now);
        self.scene = Some(scene);
        self.view()
    }

    /// The window could not be read, so nothing that was shown may stay.
    pub fn unreadable(&mut self) -> View {
        if self.scene.take().is_some() {
            self.number += 1;
        }
        self.rest = None;
        self.view()
    }

    /// Chooses a listed cell. `None` when the list belongs to an earlier scene or the cell
    /// does not match, whoever suggested it.
    pub fn choose(&mut self, scene: u64, spot: Spot) -> Option<View> {
        let current = self.scene.as_ref().filter(|_| scene == self.number)?;
        if current.check(spot, &self.wanted).is_some() {
            return None;
        }
        let key = current.key(spot)?;
        self.pick = Some(Pick {
            key,
            spot,
            listed: true,
        });
        self.picks += 1;
        self.lost = false;
        Some(self.view())
    }

    /// Only a pointer the user moved chooses a cell. A table that scrolls or sorts under a
    /// resting pointer does not.
    fn follow(&mut self, scene: &Scene, pointed: Option<Pointed>, now: Instant) {
        let place = pointed.and_then(|p| Some((p, scene.key(p.spot)?)));
        let Some((pointed, key)) = place else {
            self.rest = None;
            return;
        };
        let at = (pointed.x, pointed.y);
        let since = match &self.rest {
            Some(rest) if rest.at == at => rest.since.filter(|_| rest.key == key),
            Some(rest) if rest.key == key => rest.since.or(Some(now)),
            _ => Some(now),
        };
        let rested = since.is_some_and(|since| now.duration_since(since) >= DWELL);
        if rested {
            self.picks += 1;
            self.lost = false;
            self.pick = Some(Pick {
                key: key.clone(),
                spot: pointed.spot,
                listed: false,
            });
        }
        self.rest = Some(Rest {
            at,
            key,
            since: since.filter(|_| !rested),
        });
    }

    fn view(&self) -> View {
        let scene = self.number;
        let Some(current) = &self.scene else {
            return View {
                scene,
                target: None,
                reason: Some(Reason::Unreadable),
                candidates: Vec::new(),
            };
        };
        let (spots, closest) = match current.matches(&self.wanted) {
            Ok(spots) => (spots, None),
            Err(reason) => (Vec::new(), Some(reason)),
        };
        let reason = match &self.pick {
            None => closest.or(self.lost.then_some(Reason::Changed)),
            Some(pick) => current
                .check(pick.spot, &self.wanted)
                .or_else(|| several(&spots).filter(|_| !pick.listed)),
        };
        let describe = |spot: Spot| current.describe(scene, spot, &self.wanted);
        let chosen = self.pick.as_ref().filter(|_| reason.is_none());
        View {
            scene,
            target: chosen.and_then(|pick| describe(pick.spot)),
            reason,
            candidates: spots.into_iter().filter_map(describe).collect(),
        }
    }
}

/// Pointing at one of several equal cells does not say which one is right.
fn several(spots: &[Spot]) -> Option<Reason> {
    let [first, rest @ ..] = spots else {
        return None;
    };
    let same_row = |spot: &Spot| (spot.table, spot.row) == (first.table, first.row);
    if rest.is_empty() {
        None
    } else if rest.iter().all(same_row) {
        Some(Reason::SeveralColumns)
    } else {
        Some(Reason::SeveralRows)
    }
}

#[cfg(test)]
#[path = "price_cell/tests.rs"]
mod tests;
