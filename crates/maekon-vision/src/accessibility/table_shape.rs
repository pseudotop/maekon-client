//! Builds a [`Table`] from the accessibility tree of one on-screen table (#14442).
//!
//! A platform reader fills in [`Node`]s. The rules are here, apart from any platform call,
//! so that the mutation gates measure them on Linux.

use std::collections::{BTreeMap, HashMap};

use maekon_core::models::gui::price_cell::{Access, Area, Cell, Row, Table};

/// Names one element for as long as it exists.
pub type Key = Vec<i32>;

/// Above this, a table is not what a person reads row by row.
pub const MAX_COLUMNS: usize = 256;

/// Stands for a heading that cannot be read. It is no known word, so the column stays unclear.
const UNKNOWN: &str = "?";

/// How far inside a corner a point is checked: past the border line, before the text.
const INSET: i32 = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    ColumnHeading,
    /// A field the user types or picks a value in.
    Field,
    #[default]
    Other,
}

/// Where the application says a cell is. `rows` and `columns` are how many it spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub row: i32,
    pub column: i32,
    pub rows: i32,
    pub columns: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value {
    pub text: String,
    pub read_only: bool,
}

/// One element as the platform reported it. `name` and `value` of a password field are
/// left empty by the reader.
#[derive(Clone, Default)]
pub struct Node {
    pub key: Key,
    pub kind: Kind,
    pub id: String,
    pub name: String,
    pub area: Area,
    pub offscreen: bool,
    pub password: bool,
    pub place: Option<Place>,
    pub value: Option<Value>,
    /// The column headings of a cell, outermost first.
    pub headings: Vec<Key>,
    pub children: Vec<Node>,
}

/// A table and the way back from an element on the screen to its cell.
pub struct Shape {
    pub table: Table,
    cells: HashMap<Key, (usize, usize)>,
}

impl Shape {
    /// The row and column of the body cell that is, or contains, the element `key`.
    pub fn find(&self, key: &[i32]) -> Option<(usize, usize)> {
        self.cells.get(key).copied()
    }
}

/// The points that must all belong to a cell before it counts as fully visible: its centre
/// and just inside its corners. `None` when the cell is too small to tell.
pub fn probes(area: Area) -> Option<[(i32, i32); 5]> {
    let (left, top) = (area.left + INSET, area.top + INSET);
    let (right, bottom) = (area.right - 1 - INSET, area.bottom - 1 - INSET);
    let centre = ((area.left + area.right) / 2, (area.top + area.bottom) / 2);
    (left < right && top < bottom).then_some([
        centre,
        (left, top),
        (right, top),
        (left, bottom),
        (right, bottom),
    ])
}

/// Headings are kept apart from body cells, and what several columns or rows share is
/// copied to each of them and marked as merged.
pub fn shape(root: &Node) -> Shape {
    let (mut names, mut found) = (HashMap::new(), Vec::new());
    collect(root, "", &mut names, &mut found);
    let mut rows: BTreeMap<i32, Row> = BTreeMap::new();
    let mut columns: Vec<Option<Vec<String>>> = Vec::new();
    for (row_id, node, place) in &found {
        let merged = place.rows > 1 || place.columns > 1;
        let cell = read(node, merged);
        for r in 0..place.rows.max(1) {
            let row = rows.entry(place.row + r).or_default();
            if r == 0 {
                row.id = (*row_id).to_owned();
            }
            for c in 0..place.columns.max(1) {
                let Some(at) = column(place.column + c) else {
                    continue;
                };
                if row.cells.len() <= at {
                    row.cells.resize_with(at + 1, Cell::default);
                }
                row.cells[at] = cell.clone();
                if columns.len() <= at {
                    columns.resize(at + 1, None);
                }
            }
        }
        if let Some(at) = column(place.column).filter(|_| !merged) {
            let name = |key| names.get(key).copied().unwrap_or(UNKNOWN).to_owned();
            let path: Vec<String> = node.headings.iter().map(name).collect();
            let known = columns[at].get_or_insert_with(|| path.clone());
            if *known != path {
                *known = vec![UNKNOWN.to_owned()];
            }
        }
    }
    let index: HashMap<i32, usize> = rows.keys().copied().zip(0..).collect();
    let mut cells = HashMap::new();
    for (_, node, place) in &found {
        if let Some(at) = column(place.column) {
            claim(node, (index[&place.row], at), &mut cells);
        }
    }
    let mut rows: Vec<Row> = rows.into_values().collect();
    for row in &mut rows {
        row.cells.resize_with(columns.len(), Cell::default);
    }
    Shape {
        table: Table {
            id: root.id.clone(),
            name: root.name.clone(),
            columns: columns.into_iter().map(Option::unwrap_or_default).collect(),
            rows,
        },
        cells,
    }
}

fn column(number: i32) -> Option<usize> {
    usize::try_from(number).ok().filter(|at| *at < MAX_COLUMNS)
}

/// Finds headings and body cells. A cell belongs to the row that holds it in the tree.
fn collect<'a>(
    node: &'a Node,
    row: &'a str,
    names: &mut HashMap<&'a Key, &'a str>,
    cells: &mut Vec<(&'a str, &'a Node, Place)>,
) {
    for child in &node.children {
        match child.place {
            _ if child.kind == Kind::ColumnHeading => {
                names.insert(&child.key, child.name.trim());
            }
            Some(place) => cells.push((row, child, place)),
            None => collect(child, &child.id, names, cells),
        }
    }
}

fn read(node: &Node, merged: bool) -> Cell {
    let (mut fields, mut password) = (Vec::new(), node.password);
    look_inside(node, &mut fields, &mut password);
    // Two fields in one cell leave open which of them the price would go into.
    let field = match fields[..] {
        [one] => Some(one),
        _ => None,
    };
    let (text, access) = match field.and_then(|field| field.value.as_ref()) {
        // The name of the cell repeats the masked characters of the field inside it.
        _ if password => (String::new(), Access::Password),
        Some(value) if value.read_only => (value.text.clone(), Access::ReadOnly),
        Some(value) => (value.text.clone(), Access::Editable),
        None => (node.name.trim().to_owned(), Access::ReadOnly),
    };
    let own_id = Some(&node.id).filter(|id| !id.is_empty());
    let id = own_id.or(field.map(|field| &field.id));
    Cell {
        id: id.cloned().unwrap_or_default(),
        text,
        access: if merged && !password {
            Access::Merged
        } else {
            access
        },
        area: node.area,
        visible: !node.offscreen,
    }
}

fn look_inside<'a>(node: &'a Node, fields: &mut Vec<&'a Node>, password: &mut bool) {
    *password |= node.password;
    if node.kind == Kind::Field {
        fields.push(node);
    }
    for child in &node.children {
        look_inside(child, fields, password);
    }
}

/// Everything inside a cell leads back to it.
fn claim(node: &Node, place: (usize, usize), cells: &mut HashMap<Key, (usize, usize)>) {
    cells.insert(node.key.clone(), place);
    for child in &node.children {
        claim(child, place, cells);
    }
}

#[cfg(test)]
#[path = "table_shape/tests.rs"]
mod tests;
