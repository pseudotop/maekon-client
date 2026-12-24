use super::*;

fn area(left: i32, top: i32) -> Area {
    Area {
        left,
        top,
        right: left + 100,
        bottom: top + 30,
    }
}

fn heading(key: i32, name: &str) -> Node {
    Node {
        key: vec![key],
        kind: Kind::ColumnHeading,
        name: name.into(),
        // The place of a heading is ignored: Edge numbers the second heading row wrongly.
        place: Some(at(0, 0)),
        ..Node::default()
    }
}

fn at(row: i32, column: i32) -> Place {
    Place {
        row,
        column,
        rows: 1,
        columns: 1,
    }
}

fn cell(key: i32, name: &str, place: Place, headings: &[i32]) -> Node {
    Node {
        key: vec![key],
        id: format!("cell-{key}"),
        name: name.into(),
        area: area(place.column * 100, place.row * 30),
        place: Some(place),
        headings: headings.iter().map(|key| vec![*key]).collect(),
        ..Node::default()
    }
}

fn field(key: i32, text: &str, read_only: bool) -> Node {
    Node {
        key: vec![key],
        kind: Kind::Field,
        id: format!("field-{key}"),
        value: Some(Value {
            text: text.into(),
            read_only,
        }),
        ..Node::default()
    }
}

fn group(id: &str, children: Vec<Node>) -> Node {
    Node {
        key: vec![-1],
        id: id.into(),
        children,
        ..Node::default()
    }
}

/// Two heading rows and two body rows, as Edge reports an HTML table.
fn page() -> Node {
    let mut table = group(
        "prices@3",
        vec![
            group("", vec![heading(1, "품목 코드"), heading(2, "2026년 12월")]),
            group("", vec![heading(3, " 확정 단가 ")]),
            group(
                "body",
                vec![
                    group(
                        "B-280@7",
                        vec![
                            cell(10, " B-280 ", at(2, 0), &[1]),
                            cell(11, "9,000", at(2, 1), &[2, 3]),
                        ],
                    ),
                    group(
                        "B-208@7",
                        vec![
                            cell(20, "B-208", at(3, 0), &[1]),
                            cell(21, "", at(3, 1), &[2, 3]),
                        ],
                    ),
                ],
            ),
        ],
    );
    table.name = "Prices".into();
    table
}

/// The cell of B-208 that `change` can alter before the table is built.
fn built(change: impl FnOnce(&mut Node)) -> Shape {
    let mut page = page();
    change(&mut page.children[2].children[1].children[1]);
    shape(&page)
}

fn last(shape: &Shape) -> &Cell {
    &shape.table.rows[1].cells[1]
}

#[test]
fn builds_rows_and_the_headings_above_each_column() {
    let Shape { table, .. } = shape(&page());
    assert_eq!((&*table.id, &*table.name), ("prices@3", "Prices"));
    let expected = [vec!["품목 코드"], vec!["2026년 12월", "확정 단가"]];
    assert_eq!(table.columns, expected);
    let ids: Vec<_> = table.rows.iter().map(|row| &*row.id).collect();
    assert_eq!(ids, ["B-280@7", "B-208@7"]);
    let cells = table.rows.iter().flat_map(|row| &row.cells);
    let texts: Vec<_> = cells.map(|cell| &*cell.text).collect();
    assert_eq!(texts, ["B-280", "9,000", "B-208", ""]);
}

#[test]
fn a_cell_keeps_its_id_area_and_visibility() {
    let shown = built(|_| {});
    let cell = last(&shown);
    assert_eq!((&*cell.id, cell.area), ("cell-21", area(100, 90)));
    assert_eq!((cell.access, cell.visible), (Access::ReadOnly, true));
    assert!(!last(&built(|cell| cell.offscreen = true)).visible);
}

#[test]
fn a_field_gives_the_text_and_whether_it_can_be_edited() {
    for (text, read_only, access) in [
        ("15,200", false, Access::Editable),
        (" ", false, Access::Editable),
        ("", true, Access::ReadOnly),
    ] {
        let shown = built(|cell| cell.children = vec![field(30, text, read_only)]);
        assert_eq!((&*last(&shown).text, last(&shown).access), (text, access));
        assert_eq!(last(&shown).id, "cell-21");
    }
    // The field can sit deeper, and names the cell when the cell has no id.
    let shown = built(|cell| {
        cell.id.clear();
        cell.children = vec![group("", vec![field(30, "1", false)])];
    });
    assert_eq!((&*last(&shown).id, &*last(&shown).text), ("field-30", "1"));
    // A cell can be the field itself.
    let shown = built(|cell| {
        cell.kind = Kind::Field;
        cell.value = field(0, "7", false).value;
    });
    assert_eq!(
        (&*last(&shown).text, last(&shown).access),
        ("7", Access::Editable)
    );
}

#[test]
fn a_cell_with_two_fields_is_not_one_price() {
    let shown = built(|cell| {
        cell.name = "1 2".into();
        cell.children = vec![field(30, "1", false), field(31, "2", false)];
    });
    let cell = last(&shown);
    assert_eq!((&*cell.text, cell.access), ("1 2", Access::ReadOnly));
}

#[test]
fn a_field_without_a_value_is_read_only() {
    let shown = built(|cell| {
        cell.children = vec![Node {
            value: None,
            ..field(30, "", false)
        }];
    });
    assert_eq!(last(&shown).access, Access::ReadOnly);
}

#[test]
fn nothing_of_a_password_remains() {
    for merged in [false, true] {
        let shown = built(|cell| {
            cell.name = "••••••".into();
            cell.place = Some(Place {
                rows: 1 + i32::from(merged),
                ..at(3, 1)
            });
            cell.children = vec![Node {
                password: true,
                ..field(30, "••••••", false)
            }];
        });
        assert_eq!(
            (&*last(&shown).text, last(&shown).access),
            ("", Access::Password)
        );
    }
}

#[test]
fn a_merged_cell_reaches_every_row_and_column_it_covers() {
    let mut page = page();
    let rows = &mut page.children[2].children;
    // One item cell for both rows, as a grouped table has it.
    rows[0].children[0].place = Some(Place {
        rows: 2,
        ..at(2, 0)
    });
    rows[1].children.remove(0);
    let Shape { table, cells } = shape(&page);
    for row in &table.rows {
        let cell = &row.cells[0];
        assert_eq!((&*cell.text, cell.access), ("B-280", Access::Merged));
    }
    // The second row keeps its own id, and the element leads to the first of its places.
    assert_eq!(table.rows[1].id, "B-208@7");
    assert_eq!(cells[&vec![10]], (0, 0));

    let wide = built(|cell| {
        cell.place = Some(Place {
            columns: 2,
            ..at(3, 1)
        })
    });
    assert_eq!(wide.table.rows[1].cells[2].access, Access::Merged);
    assert_eq!(wide.table.columns.len(), 3);
    // A short row is filled up, so that columns stay in line.
    assert_eq!(wide.table.rows[0].cells.len(), 3);
    assert!(!wide.table.rows[0].cells[2].visible);
    assert!(wide.table.columns[2].is_empty());
}

#[test]
fn a_merged_cell_does_not_decide_the_heading_of_a_column() {
    let mut page = page();
    let cell = &mut page.children[2].children[0].children[1];
    cell.place = Some(Place {
        rows: 2,
        ..at(2, 1)
    });
    cell.headings = vec![vec![1]];
    assert_eq!(shape(&page).table.columns[1], ["2026년 12월", "확정 단가"]);
}

#[test]
fn headings_that_disagree_or_are_missing_are_unclear() {
    let shown = built(|cell| cell.headings = vec![vec![3]]);
    assert_eq!(shown.table.columns[1], ["?"]);
    let mut page = page();
    page.children[0].children.pop();
    assert_eq!(shape(&page).table.columns[1], ["?", "확정 단가"]);
}

#[test]
fn rows_follow_their_number_not_the_tree() {
    let mut page = page();
    page.children[2].children.reverse();
    let shown = shape(&page);
    let ids: Vec<_> = shown.table.rows.iter().map(|row| &*row.id).collect();
    assert_eq!(ids, ["B-280@7", "B-208@7"]);
    assert_eq!(shown.find(&[21]), Some((1, 1)));
}

#[test]
fn cells_directly_in_the_table_have_no_row_id() {
    let table = group("prices@3", vec![cell(10, "B-208", at(0, 0), &[])]);
    assert_eq!(shape(&table).table.rows[0].id, "");
}

#[test]
fn places_out_of_range_are_left_out() {
    for column in [-1, MAX_COLUMNS as i32, i32::MAX] {
        let shown = built(|cell| cell.place = Some(at(3, column)));
        assert_eq!(shown.table.columns.len(), 2, "{column}");
        assert_eq!(shown.find(&[21]), None, "{column}");
        assert!(*last(&shown) == Cell::default(), "{column}");
    }
    let edge = built(|cell| cell.place = Some(at(3, MAX_COLUMNS as i32 - 1)));
    assert_eq!(edge.table.columns.len(), MAX_COLUMNS);
}

#[test]
fn an_element_inside_a_cell_leads_to_the_cell() {
    let shown = built(|cell| cell.children = vec![group("", vec![field(30, "", false)])]);
    assert_eq!(shown.find(&[21]), Some((1, 1)));
    assert_eq!(shown.find(&[30]), Some((1, 1)));
    for other in [3, 99] {
        assert_eq!(shown.find(&[other]), None);
    }
}

#[test]
fn checks_the_centre_and_just_inside_every_corner() {
    let points = probes(area(100, 60));
    let expected = [(150, 75), (103, 63), (196, 63), (103, 86), (196, 86)];
    assert_eq!(points, Some(expected));
    let sized = |width, height| {
        probes(Area {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        })
    };
    assert!(sized(8, 8).is_some());
    for (width, height) in [(7, 8), (8, 7), (0, 0), (-9, 20)] {
        assert_eq!(sized(width, height), None, "{width}x{height}");
    }
}
