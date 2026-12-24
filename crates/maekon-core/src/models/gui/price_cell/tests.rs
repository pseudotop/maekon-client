use super::*;

const DECEMBER: Month = Month {
    year: 2026,
    month: 12,
};

fn wanted() -> Wanted {
    Wanted::new("B-208", "KRW", QuantityUnit::Each, DECEMBER).unwrap()
}

fn headings(path: &[&str]) -> Vec<String> {
    path.iter().map(|text| (*text).to_owned()).collect()
}

fn cell(text: &str, access: Access) -> Cell {
    Cell {
        text: text.to_owned(),
        access,
        visible: true,
        ..Cell::default()
    }
}

/// Item, unit, the confirmed price of November and the one of December.
fn row(item: &str) -> Row {
    Row {
        id: format!("{item}@7"),
        cells: vec![
            cell(item, Access::ReadOnly),
            cell("원/EA", Access::ReadOnly),
            cell("14,500", Access::ReadOnly),
            cell("", Access::Editable),
        ],
    }
}

/// Gives every cell the id and the area a page laid out in this order would have.
fn place(mut scene: Scene) -> Scene {
    for (r, row) in scene
        .tables
        .iter_mut()
        .flat_map(|t| &mut t.rows)
        .enumerate()
    {
        for (c, cell) in row.cells.iter_mut().enumerate() {
            let (left, top) = (c as i32 * 100, r as i32 * 30);
            cell.id = format!("{}/{c}", row.id);
            cell.area = Area {
                left,
                top,
                right: left + 100,
                bottom: top + 30,
            };
        }
    }
    scene
}

fn scene(rows: &[&str]) -> Scene {
    place(Scene {
        document: "mock-erp".into(),
        dpi: 96,
        tables: vec![Table {
            id: "prices@3".into(),
            name: "Prices".into(),
            columns: vec![
                headings(&["품목 코드"]),
                headings(&["단위"]),
                headings(&["2026년 11월", "확정 단가"]),
                headings(&["2026년 12월", "확정 단가"]),
            ],
            rows: rows.iter().map(|item| row(item)).collect(),
        }],
    })
}

/// A scene with B-280 in row 0 and B-208 in row 1.
fn two_items() -> Scene {
    scene(&["B-280", "B-208"])
}

fn spot(row: usize, column: usize) -> Spot {
    Spot {
        table: 0,
        row,
        column,
    }
}

fn pointed(x: i32, y: i32, spot: Spot) -> Option<Pointed> {
    Some(Pointed { x, y, spot })
}

fn with(change: impl FnOnce(&mut Table)) -> Scene {
    let mut scene = two_items();
    change(&mut scene.tables[0]);
    scene
}

/// What the only B-208 row gives when its December column has these headings.
fn under(path: &[&str]) -> Result<Vec<Spot>, Reason> {
    with(|table| table.columns[3] = headings(path)).matches(&wanted())
}

/// A guide whose user rested the pointer on `spot` of `scene`.
fn guide_at(scene: &Scene, spot: Spot) -> (Guide, Instant, View) {
    let (mut guide, start) = (Guide::new(wanted()), Instant::now());
    guide.observe(scene.clone(), pointed(5, 5, spot), start);
    let now = start + DWELL;
    let view = guide.observe(scene.clone(), pointed(5, 5, spot), now);
    (guide, now, view)
}

#[test]
fn offers_only_the_confirmed_price_of_the_item_and_month() {
    assert_eq!(two_items().matches(&wanted()), Ok(vec![spot(1, 3)]));
    let reasons: Vec<_> = two_items()
        .spots()
        .map(|spot| two_items().check(spot, &wanted()))
        .collect();
    let (column, item) = (Some(Reason::OtherColumn), Some(Reason::OtherItem));
    assert_eq!(
        reasons,
        [
            [column, column, item, item],
            [column, column, Some(Reason::OtherMonth), None]
        ]
        .concat()
    );
}

#[test]
fn a_blank_item_or_currency_cannot_be_asked_for() {
    for (item, currency) in [("", "KRW"), (" ", "KRW"), ("B-208", ""), ("B-208", " ")] {
        assert!(Wanted::new(item, currency, QuantityUnit::Each, DECEMBER).is_none());
    }
    let trimmed = Wanted::new(" B-208 ", " KRW ", QuantityUnit::Each, DECEMBER);
    assert!(trimmed == Some(wanted()));
}

#[test]
fn every_word_above_the_price_must_be_understood() {
    let found = Ok(vec![spot(1, 3)]);
    for path in [
        &["2026년 12월", "확정 단가"][..],
        &["2026-12", "확정단가"],
        &["2026년", "12월", "확정 단가"],
        &["2026년 12월", "확정 단가 (원/EA)"],
        &["확정 단가 (2026년 12월)"],
        &["Confirmed unit price (Dec 2026)"],
        &["2026년 12월 (확정 단가)"],
        &["2026년 12월", "KRW/EA", "확정 단가"],
        &["Dec 2026", "Confirmed unit price"],
        &["Confirmed price", "December 2026"],
    ] {
        assert_eq!(under(path), found, "{path:?}");
    }
    for path in [
        &["2026년 12월", "예산 단가"][..],
        &["2026년 12월", "미확정 단가"],
        &["2026년 12월", "확정 단가 합계"],
        &["2026년 12월"],
        &[],
    ] {
        // November stays the closest column that is a confirmed price at all.
        assert_eq!(under(path), Err(Reason::OtherMonth), "{path:?}");
    }
    for path in [
        &["2026년 12월", "취소분", "확정 단가"][..],
        &["2026년 12월", "확정 단가 (예정)"],
        &["2026년 12월 예정", "확정 단가"],
    ] {
        let scene = with(|table| table.columns[3] = headings(path));
        let reason = scene.check(spot(1, 3), &wanted());
        assert_eq!(reason, Some(Reason::HeadingUnclear), "{path:?}");
    }
}

#[test]
fn a_month_needs_one_year_and_one_month() {
    for path in [
        &["확정 단가"][..],
        &["12월", "확정 단가"],
        &["2026년", "확정 단가"],
        &["2026년 11월", "2026년 12월", "확정 단가"],
        &["2025년", "2026년 12월", "확정 단가"],
    ] {
        assert_eq!(under(path), Err(Reason::MonthUnknown), "{path:?}");
    }
    for path in [["2025년 12월", "확정 단가"], ["2026년 1월", "확정 단가"]] {
        assert_eq!(under(&path), Err(Reason::OtherMonth), "{path:?}");
    }
}

#[test]
fn reads_months_as_people_write_them() {
    let (year, full) = (Some(2026), Some((Some(2026), Some(12))));
    for (text, expected) in [
        ("2026-12", full),
        ("2026.12", full),
        ("2026/12", full),
        ("2026년 12월", full),
        (" Dec 2026 ", full),
        ("DECEMBER 2026", full),
        ("Dec. 2026", full),
        ("2026년 1월", Some((year, Some(1)))),
        ("Jan 2026", Some((year, Some(1)))),
        ("May 2026", Some((year, Some(5)))),
        ("2026년", Some((year, None))),
        ("12월", Some((None, Some(12)))),
        ("Sept", Some((None, Some(9)))),
        ("2000-01", Some((Some(2000), Some(1)))),
        ("2099-01", Some((Some(2099), Some(1)))),
        ("1999-12", None),
        ("2100-12", None),
        ("2026-13", None),
        ("2026-0", None),
        ("2026", None),
        ("De 2026", None),
        ("Decision 2026", None),
        ("2026-12-01", None),
        ("2026년 12월 예정", None),
        ("", None),
    ] {
        assert_eq!(month_words(text), expected, "{text}");
    }
}

#[test]
fn the_unit_must_be_complete_and_equal() {
    let unit = |text: &str, heading: &str| {
        with(|table| {
            table.rows[1].cells[1].text = text.into();
            table.columns[3][1] = heading.into();
        })
        .check(spot(1, 3), &wanted())
    };
    for text in ["KRW/EA", "원/EA", "krw / ea", "원 개", "EA KRW"] {
        assert_eq!(unit(text, "확정 단가"), None, "{text}");
    }
    for text in [
        "KRW/BOX",
        "원/박스",
        "USD/EA",
        "EUR/EA",
        "KRW/KG",
        "KRW/SET",
    ] {
        assert_eq!(unit(text, "확정 단가"), Some(Reason::OtherUnit), "{text}");
    }
    for text in ["", "EA", "원", "KRW/EA/BOX", "KRW/USD/EA", "KRW/pcs"] {
        assert_eq!(unit(text, "확정 단가"), Some(Reason::UnitUnknown), "{text}");
    }
    // The heading can complete the unit column, but not contradict it.
    assert_eq!(unit("EA", "확정 단가 (원)"), None);
    assert_eq!(unit("", "확정 단가 (원/EA)"), None);
    let conflict = unit("원/BOX", "확정 단가 (원/EA)");
    assert_eq!(conflict, Some(Reason::UnitUnknown));
}

#[test]
fn a_box_price_is_found_when_a_box_price_is_wanted() {
    let wanted = Wanted::new("B-208", "KRW", QuantityUnit::Box, DECEMBER).unwrap();
    let scene = with(|table| table.rows[1].cells[1].text = "원/BOX".into());
    assert_eq!(scene.matches(&wanted), Ok(vec![spot(1, 3)]));
    assert_eq!(two_items().matches(&wanted), Err(Reason::OtherUnit));
}

#[test]
fn similar_items_and_sums_are_other_rows() {
    for item in ["B-280", "B-2080", "b-208", "B-208 A", "B 208", ""] {
        let found = scene(&[item]).matches(&wanted());
        assert_eq!(found, Err(Reason::OtherItem), "{item}");
    }
    assert_eq!(scene(&[" B-208 "]).matches(&wanted()), Ok(vec![spot(0, 3)]));
    for label in ["소계", "B-208 합계", "Subtotal", "Grand total"] {
        let scene = with(|table| table.rows[1].cells[1].text = label.into());
        let reason = scene.check(spot(1, 3), &wanted());
        assert_eq!(reason, Some(Reason::Subtotal), "{label}");
    }
    let scene = with(|table| table.columns[0] = headings(&["대체 품번"]));
    assert_eq!(scene.matches(&wanted()), Err(Reason::OtherItem));
}

#[test]
fn headings_split_over_two_rows_still_name_the_item_and_unit() {
    let scene = with(|table| {
        table.columns[0] = headings(&["품목", "코드"]);
        table.columns[1] = headings(&["Currency", "/ Unit"]);
    });
    assert_eq!(scene.matches(&wanted()), Ok(vec![spot(1, 3)]));
}

#[test]
fn only_a_visible_editable_cell_is_offered() {
    for (access, reason) in [
        (Access::Password, Reason::Password),
        (Access::ReadOnly, Reason::ReadOnly),
        (Access::Merged, Reason::Merged),
    ] {
        let scene = with(|table| table.rows[1].cells[3].access = access);
        assert_eq!(scene.matches(&wanted()), Err(reason));
    }
    let hidden = with(|table| table.rows[1].cells[3].visible = false);
    assert_eq!(hidden.matches(&wanted()), Err(Reason::NotVisible));
}

#[test]
fn a_scene_without_tables_or_cells_is_held() {
    let mut empty = two_items();
    empty.tables.clear();
    assert_eq!(empty.matches(&wanted()), Err(Reason::NoTable));
    assert_eq!(empty.check(spot(0, 0), &wanted()), Some(Reason::Changed));
    // A row with fewer cells than headings must not shift or panic.
    let short = with(|table| table.rows[1].cells.truncate(3));
    assert_eq!(short.matches(&wanted()), Err(Reason::OtherMonth));
    assert_eq!(short.check(spot(1, 3), &wanted()), Some(Reason::Changed));
    let long = with(|table| table.columns.truncate(3));
    assert_eq!(long.check(spot(1, 3), &wanted()), Some(Reason::Changed));
}

#[test]
fn nothing_is_outlined_before_the_user_points() {
    let mut guide = Guide::new(wanted());
    let view = guide.observe(two_items(), None, Instant::now());
    assert_eq!((view.target, view.reason), (None, None));
    let listed: Vec<_> = view.candidates.iter().map(|target| target.spot).collect();
    assert_eq!(listed, [spot(1, 3)]);
    assert!(*guide.wanted() == wanted());
}

#[test]
fn the_pointer_chooses_after_it_rested() {
    let (mut guide, start) = (Guide::new(wanted()), Instant::now());
    let mut look = |ms, at| {
        let now = start + Duration::from_millis(ms);
        guide.observe(two_items(), at, now).target.map(|t| t.spot)
    };
    let here = spot(1, 3);
    assert_eq!(look(0, pointed(1, 1, here)), None);
    assert_eq!(look(499, pointed(1, 1, here)), None);
    // Small movements inside the cell do not start over.
    assert_eq!(look(500, pointed(2, 1, here)), Some(here));
    // The choice stays when the pointer goes to the Maekon window.
    assert_eq!(look(600, None), Some(here));
    // A short visit to another cell changes nothing, a rest there does.
    assert_eq!(look(700, pointed(9, 9, spot(0, 3))), Some(here));
    assert_eq!(look(1199, pointed(9, 9, spot(0, 3))), Some(here));
    assert_eq!(look(1200, pointed(9, 9, spot(0, 3))), None);
    // Staying there is not another choice.
    look(5000, pointed(9, 9, spot(0, 3)));
    assert_eq!(guide.picks(), 2);
}

#[test]
fn moving_on_to_another_cell_starts_the_rest_over() {
    let (mut guide, start) = (Guide::new(wanted()), Instant::now());
    for (ms, at, chosen) in [
        (0, pointed(9, 9, spot(0, 3)), false),
        (400, pointed(1, 1, spot(1, 3)), false),
        (899, pointed(1, 1, spot(1, 3)), false),
        (900, pointed(1, 1, spot(1, 3)), true),
    ] {
        let view = guide.observe(two_items(), at, start + Duration::from_millis(ms));
        assert_eq!(view.target.is_some(), chosen, "{ms}");
    }
}

#[test]
fn leaving_the_table_starts_the_rest_over() {
    let (mut guide, start) = (Guide::new(wanted()), Instant::now());
    let at = pointed(1, 1, spot(1, 3));
    for (ms, at, chosen) in [
        (0, at, false),
        (400, None, false),
        (450, at, false),
        (949, at, false),
        (950, at, true),
    ] {
        let view = guide.observe(two_items(), at, start + Duration::from_millis(ms));
        assert_eq!(view.target.is_some(), chosen, "{ms}");
    }
}

#[test]
fn pointing_at_another_cell_says_why_it_is_not_the_one() {
    for (place, reason) in [
        (spot(0, 3), Reason::OtherItem),
        (spot(1, 2), Reason::OtherMonth),
        (spot(1, 0), Reason::OtherColumn),
    ] {
        let (_, _, view) = guide_at(&two_items(), place);
        assert_eq!((view.target, view.reason), (None, Some(reason)));
        assert_eq!(view.candidates.len(), 1);
    }
}

#[test]
fn the_outline_describes_the_chosen_cell() {
    let mut shown = two_items();
    shown.tables[0].rows[1].cells[3].text = "15,200".into();
    let (_, _, view) = guide_at(&shown, spot(1, 3));
    let target = view.target.unwrap();
    assert_eq!(view.reason, None);
    assert_eq!((target.scene, target.spot), (1, spot(1, 3)));
    assert_eq!(target.document, "mock-erp");
    assert_eq!(target.table, "Prices");
    assert_eq!((&*target.row, &*target.field), ("B-208@7", "B-208@7/3"));
    assert_eq!(target.item, "B-208");
    assert_eq!(target.headings, ["2026년 12월", "확정 단가"]);
    assert_eq!((&*target.current, target.dpi), ("15,200", 96));
    assert_eq!(target.area, shown.tables[0].rows[1].cells[3].area);
}

#[test]
fn a_sorted_table_moves_the_outline_with_its_field() {
    let (mut guide, now, before) = guide_at(&two_items(), spot(1, 3));
    let sorted = scene(&["B-208", "B-280"]);
    // The pointer did not move, so the cell that slid under it is not a new choice.
    let mut look = |ms| {
        let now = now + Duration::from_millis(ms);
        guide.observe(sorted.clone(), pointed(5, 5, spot(1, 3)), now)
    };
    let (first, later) = (look(100), look(5_000));
    let (old, new) = (before.target.unwrap(), first.target.clone().unwrap());
    assert_eq!((old.spot, new.spot), (spot(1, 3), spot(0, 3)));
    assert_eq!(new.area, sorted.tables[0].rows[0].cells[3].area);
    assert_ne!(new.area, old.area);
    assert!(new.scene > old.scene);
    assert!(first == later);
}

#[test]
fn a_cell_that_slid_under_the_pointer_is_chosen_once_the_pointer_moves() {
    let (mut guide, now, _) = guide_at(&two_items(), spot(1, 3));
    let sorted = scene(&["B-208", "B-280"]);
    let mut look = |ms, x| {
        let now = now + Duration::from_millis(ms);
        let view = guide.observe(sorted.clone(), pointed(x, 5, spot(1, 3)), now);
        view.reason
    };
    assert_eq!(look(100, 5), None);
    assert_eq!(look(200, 6), None);
    assert_eq!(look(699, 6), None);
    assert_eq!(look(700, 6), Some(Reason::OtherItem));
}

#[test]
fn any_change_starts_a_new_scene() {
    let changes: [fn(&mut Scene); 5] = [
        |s| s.document = "another".into(),
        |s| s.dpi = 144,
        |s| s.tables[0].rows[0].cells[0].text = "B-281".into(),
        |s| s.tables[0].rows[1].cells[3].area.top += 1,
        |s| s.tables[0].columns[2][0] = "2026년 10월".into(),
    ];
    for change in changes {
        let (mut guide, now, before) = guide_at(&two_items(), spot(1, 3));
        assert_eq!(guide.observe(two_items(), None, now).scene, before.scene);
        let mut changed = two_items();
        change(&mut changed);
        let after = guide.observe(changed, None, now);
        assert_eq!(after.scene, before.scene + 1);
        // The old list entry no longer chooses anything, and neither does a late answer.
        assert!(guide.choose(before.scene, spot(1, 3)).is_none());
        assert!(guide.choose(after.scene, spot(1, 3)).is_some());
    }
}

#[test]
fn a_new_version_of_the_page_row_or_field_drops_the_choice() {
    let changes: [fn(&mut Scene); 5] = [
        |s| s.document = "another".into(),
        |s| s.tables[0].id = "prices@4".into(),
        |s| s.tables[0].name = "Old prices".into(),
        |s| s.tables[0].rows[1].id = "B-208@8".into(),
        |s| s.tables[0].rows[1].cells[3].id = "B-208@7/x".into(),
    ];
    for change in changes {
        let (mut guide, now, _) = guide_at(&two_items(), spot(1, 3));
        let mut changed = two_items();
        change(&mut changed);
        let view = guide.observe(changed.clone(), None, now);
        assert_eq!((view.target, view.reason), (None, Some(Reason::Changed)));
        // It stays dropped until the user chooses again.
        let view = guide.observe(changed, None, now);
        assert_eq!((view.target, view.reason), (None, Some(Reason::Changed)));
        let view = guide.choose(view.scene, spot(1, 3)).unwrap();
        assert_eq!(
            (view.target.map(|t| t.spot), view.reason),
            (Some(spot(1, 3)), None)
        );
    }
}

#[test]
fn another_item_or_month_in_the_same_place_is_not_followed() {
    let (mut guide, now, _) = guide_at(&two_items(), spot(1, 3));
    let mut reused = two_items();
    reused.tables[0].rows[1].cells[0].text = "B-209".into();
    assert_eq!(
        guide.observe(reused, None, now).reason,
        Some(Reason::OtherItem)
    );
    let (mut guide, now, _) = guide_at(&two_items(), spot(1, 3));
    let mut next = two_items();
    next.tables[0].columns[2][0] = "2026년 12월".into();
    next.tables[0].columns[3][0] = "2027년 1월".into();
    next.tables[0].rows[1].cells[2].access = Access::Editable;
    let view = guide.observe(next, None, now);
    assert_eq!((view.target, view.reason), (None, Some(Reason::Changed)));
    assert_eq!(view.candidates.len(), 1);
}

#[test]
fn scrolling_away_hides_and_scrolling_back_shows_again() {
    let (mut guide, now, before) = guide_at(&two_items(), spot(1, 3));
    let away = with(|table| table.rows[1].cells[3].visible = false);
    let view = guide.observe(away, None, now);
    assert_eq!((view.target, view.reason), (None, Some(Reason::NotVisible)));
    let back = guide.observe(two_items(), None, now);
    assert_eq!(back.reason, None);
    assert_eq!(back.target.unwrap().scene, before.scene + 2);
}

#[test]
fn several_equal_cells_need_a_choice_from_the_list() {
    let twice = scene(&["B-208", "B-280", "B-208"]);
    let (mut guide, _, view) = guide_at(&twice, spot(0, 3));
    assert_eq!(
        (view.target, view.reason),
        (None, Some(Reason::SeveralRows))
    );
    let listed: Vec<_> = view.candidates.iter().map(|target| target.spot).collect();
    assert_eq!(listed, [spot(0, 3), spot(2, 3)]);
    let view = guide.choose(view.scene, spot(2, 3)).unwrap();
    assert_eq!(view.target.map(|t| t.spot), Some(spot(2, 3)));

    let mut same_month = two_items();
    same_month.tables[0].columns[2][0] = "2026년 12월".into();
    same_month.tables[0].rows[1].cells[2].access = Access::Editable;
    let (_, _, view) = guide_at(&same_month, spot(1, 3));
    assert_eq!(view.reason, Some(Reason::SeveralColumns));
    assert_eq!(view.candidates.len(), 2);
}

#[test]
fn equal_rows_that_cannot_be_told_apart_lose_the_choice_when_anything_moves() {
    let mut twice = scene(&["B-208", "B-280", "B-208"]);
    for row in &mut twice.tables[0].rows {
        row.id.clear();
        row.cells.iter_mut().for_each(|cell| cell.id.clear());
    }
    let (mut guide, now, view) = guide_at(&twice, spot(0, 3));
    guide.choose(view.scene, spot(2, 3)).unwrap();
    // Unchanged tables keep it.
    let view = guide.observe(twice.clone(), None, now);
    assert_eq!(view.target.map(|t| t.spot), Some(spot(2, 3)));
    twice.tables[0].rows.reverse();
    let moved = place(twice);
    let view = guide.observe(moved, None, now);
    assert_eq!((view.target, view.reason), (None, Some(Reason::Changed)));
}

#[test]
fn the_list_offers_only_what_matches_now() {
    let mut guide = Guide::new(wanted());
    assert!(guide.choose(0, spot(1, 3)).is_none());
    let view = guide.observe(two_items(), None, Instant::now());
    for other in [spot(0, 3), spot(1, 2), spot(9, 9)] {
        assert!(guide.choose(view.scene, other).is_none());
    }
    assert_eq!(guide.picks(), 0);
    let view = guide.choose(view.scene, spot(1, 3)).unwrap();
    assert_eq!(view.target.map(|t| t.spot), Some(spot(1, 3)));
    assert_eq!(guide.picks(), 1);
}

#[test]
fn an_unreadable_window_shows_nothing_and_starts_a_new_scene() {
    let (mut guide, now, before) = guide_at(&two_items(), spot(1, 3));
    let view = guide.unreadable();
    assert_eq!(view.reason, Some(Reason::Unreadable));
    assert!(view.target.is_none() && view.candidates.is_empty());
    assert!(guide.choose(view.scene, spot(1, 3)).is_none());
    // As long as it stays like that there is nothing new to tell.
    assert!(guide.unreadable() == view);
    let back = guide.observe(two_items(), None, now);
    assert_eq!(back.target.unwrap().scene, before.scene + 2);
}

#[test]
fn a_rest_that_was_interrupted_by_an_unreadable_window_starts_over() {
    let (mut guide, start) = (Guide::new(wanted()), Instant::now());
    let at = pointed(1, 1, spot(1, 3));
    guide.observe(two_items(), at, start);
    guide.unreadable();
    let view = guide.observe(two_items(), at, start + DWELL);
    assert_eq!(view.target, None);
}

#[test]
fn compares_what_the_cell_shows_with_the_quote() {
    for (text, expected) in [
        ("", Current::Empty),
        ("14,800", Current::Same),
        ("14800", Current::Same),
        ("15,200", Current::Other(15_200)),
        ("0", Current::Other(0)),
        ("123,456", Current::Other(123_456)),
        ("1,234,567", Current::Other(1_234_567)),
        (" ", Current::NotANumber),
        ("-", Current::NotANumber),
        (",800", Current::NotANumber),
        ("14,80", Current::NotANumber),
        ("1480,000", Current::NotANumber),
        ("14.8", Current::NotANumber),
        ("14,800원", Current::NotANumber),
        ("99999999999999999999", Current::NotANumber),
    ] {
        assert_eq!(Current::compare(text, 14_800), expected, "{text}");
    }
}

#[test]
fn logs_show_places_but_no_table_content() {
    let (_, _, view) = guide_at(&two_items(), spot(1, 3));
    let text = format!("{view:?} {:?}", two_items());
    for private in ["B-208", "mock-erp", "Prices", "확정"] {
        assert!(!text.contains(private), "{text}");
    }
    assert!(
        text.contains("scene 1") && text.contains("1 tables"),
        "{text}"
    );
}
