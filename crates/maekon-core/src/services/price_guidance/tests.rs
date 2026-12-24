use std::sync::Mutex;

use super::*;
use crate::models::gui::price_cell::{
    Access, Area, Cell, Month, Pointed, Row, Scene, Table, DWELL,
};
use crate::models::purchase_quote_review::QuantityUnit;
use crate::ports::cell_outline::OutlineError;

const WINDOW: u64 = 77;
const FIELD: Spot = Spot {
    table: 0,
    row: 0,
    column: 2,
};

/// Writes down what it is told and answers with the next prepared error, or with `Ok`.
#[derive(Default)]
struct Pen {
    log: Mutex<Vec<String>>,
    errors: Mutex<Vec<OutlineError>>,
}

impl Pen {
    fn answer(&self, line: String) -> Result<(), OutlineError> {
        self.log.lock().unwrap().push(line);
        self.errors.lock().unwrap().pop().map_or(Ok(()), Err)
    }

    /// What was asked since the last call.
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    fn fail_next(&self) {
        self.errors.lock().unwrap().push(OutlineError::TimedOut);
    }
}

impl CellOutline for Pen {
    fn show(&self, place: Place) -> Result<(), OutlineError> {
        let Place { window, area, dpi } = place;
        self.answer(format!("show {window} {},{} {dpi}", area.left, area.top))
    }

    fn hide(&self) -> Result<(), OutlineError> {
        self.answer("hide".into())
    }
}

/// One B-208 row whose December price cell starts at `left`, `top`.
fn scene(left: i32, top: i32) -> Scene {
    let area = Area {
        left,
        top,
        right: left + 100,
        bottom: top + 30,
    };
    let cell = |text: &str, access| Cell {
        id: format!("field {text}"),
        text: text.into(),
        access,
        area,
        visible: true,
    };
    let cells = vec![
        cell("B-208", Access::ReadOnly),
        cell("KRW/EA", Access::ReadOnly),
        cell("", Access::Editable),
    ];
    let columns = [
        &["Item"][..],
        &["Unit"],
        &["December 2026", "Confirmed price"],
    ];
    let columns = columns.map(|path| path.iter().map(|text| (*text).to_owned()).collect());
    Scene {
        document: "mock-erp".into(),
        dpi: 96,
        tables: vec![Table {
            columns: columns.into(),
            rows: vec![Row {
                id: "B-208".into(),
                cells,
            }],
            ..Table::default()
        }],
    }
}

fn reading(scene: Scene) -> Result<Reading, TableReadError> {
    let pointed = Some(Pointed {
        x: 5,
        y: 5,
        spot: FIELD,
    });
    Ok(Reading { scene, pointed })
}

struct Run {
    guidance: PriceGuidance,
    pen: Arc<Pen>,
    now: Instant,
}

impl Run {
    /// A run whose user rested the pointer on the cell at 10, 20 for one look too few.
    fn chosen() -> Self {
        let pen = Arc::new(Pen::default());
        let month = Month {
            year: 2026,
            month: 12,
        };
        let wanted = Wanted::new("B-208", "KRW", QuantityUnit::Each, month).unwrap();
        let guidance = PriceGuidance::new(wanted, WINDOW, pen.clone());
        let mut run = Self {
            guidance,
            pen,
            now: Instant::now(),
        };
        assert_eq!(run.look(scene(10, 20)), Outline::Off);
        run.now += DWELL;
        assert_eq!(run.look(scene(10, 20)), Outline::Waiting);
        assert!(run.pen.log().is_empty(), "outlined after a single look");
        run
    }

    /// The same, one look later.
    fn outlined() -> Self {
        let mut run = Self::chosen();
        assert_eq!(run.look(scene(10, 20)), Outline::On);
        assert_eq!(run.pen.log(), ["show 77 10,20 96"]);
        run
    }

    fn look(&mut self, scene: Scene) -> Outline {
        self.guidance.look(reading(scene), self.now).outline
    }
}

#[test]
fn every_look_confirms_the_outline() {
    let mut run = Run::outlined();
    for _ in 0..2 {
        assert_eq!(run.look(scene(10, 20)), Outline::On);
        assert_eq!(run.pen.log(), ["show 77 10,20 96"]);
    }
}

#[test]
fn a_cell_that_moved_loses_its_outline_at_once_and_gets_it_back_at_rest() {
    let mut run = Run::outlined();
    assert_eq!(run.look(scene(10, 50)), Outline::Waiting);
    assert_eq!(run.pen.log(), ["hide"]);
    // Still moving: nothing is drawn and there is nothing to remove.
    assert_eq!(run.look(scene(10, 80)), Outline::Waiting);
    assert_eq!(run.look(scene(10, 50)), Outline::Waiting);
    assert!(run.pen.log().is_empty());
    assert_eq!(run.look(scene(10, 50)), Outline::On);
    assert_eq!(run.pen.log(), ["show 77 10,50 96"]);
}

#[test]
fn another_scale_is_another_place() {
    let mut run = Run::outlined();
    let mut larger = scene(10, 20);
    larger.dpi = 144;
    assert_eq!(run.look(larger.clone()), Outline::Waiting);
    assert_eq!(run.look(larger), Outline::On);
    assert_eq!(run.pen.log(), ["hide", "show 77 10,20 144"]);
}

#[test]
fn a_cell_that_no_longer_fits_loses_its_outline() {
    let mut covered = scene(10, 20);
    covered.tables[0].rows[0].cells[2].visible = false;
    let mut run = Run::outlined();
    assert_eq!(run.look(covered.clone()), Outline::Off);
    assert_eq!(run.look(covered), Outline::Off);
    assert_eq!(run.pen.log(), ["hide"]);
}

#[test]
fn an_error_or_a_pause_removes_the_outline_and_what_was_listed() {
    let mut run = Run::outlined();
    let failed = run.guidance.look(Err(TableReadError::TimedOut), run.now);
    let mut other = Run::outlined();
    let paused = other.guidance.look_away();
    for (shown, pen) in [(failed, &run.pen), (paused, &other.pen)] {
        assert_eq!(shown.outline, Outline::Off);
        assert_eq!(shown.view.reason, Some(Reason::Unreadable));
        assert!(shown.view.target.is_none() && shown.view.candidates.is_empty());
        assert_eq!(pen.log(), ["hide"]);
    }
    // The choice itself stays: the same field is outlined again once it can be seen.
    assert_eq!(other.look(scene(10, 20)), Outline::Waiting);
    assert_eq!(other.look(scene(10, 20)), Outline::On);
}

#[test]
fn the_list_chooses_only_for_the_scene_it_belongs_to() {
    let mut run = Run::outlined();
    let nowhere = Ok(Reading {
        scene: scene(40, 20),
        pointed: None,
    });
    let seen = run.guidance.look(nowhere, run.now).view.scene;
    run.pen.log();
    assert!(run.guidance.choose(seen - 1, FIELD).is_none());
    assert!(run.pen.log().is_empty());
    assert_eq!(run.guidance.picks(), 1, "the pointer chose once before");
    // The look before the choice and the choice itself agree on the place.
    let shown = run.guidance.choose(seen, FIELD).unwrap();
    assert_eq!(shown.outline, Outline::On);
    assert_eq!(shown.view.target.unwrap().area.left, 40);
    assert_eq!(run.pen.log(), ["show 77 40,20 96"]);
    assert_eq!(run.guidance.picks(), 2);
}

#[test]
fn an_outline_that_stays_is_removed_at_the_next_look() {
    let mut run = Run::outlined();
    run.pen.fail_next();
    assert_eq!(run.look(scene(10, 50)), Outline::Waiting);
    let covered = Err(TableReadError::Unavailable);
    assert_eq!(run.guidance.look(covered, run.now).outline, Outline::Off);
    assert_eq!(run.pen.log(), ["hide", "hide"]);
    run.guidance.look_away();
    assert!(run.pen.log().is_empty(), "removed an outline that was gone");
}

#[test]
fn an_outline_that_cannot_be_drawn_is_reported_tried_again_and_still_removed() {
    let mut run = Run::chosen();
    run.pen.fail_next();
    assert_eq!(run.look(scene(10, 20)), Outline::Failed);
    assert_eq!(run.look(scene(10, 20)), Outline::On);
    run.pen.fail_next();
    assert_eq!(run.look(scene(10, 20)), Outline::Failed);
    run.pen.log();
    drop(run.guidance);
    assert_eq!(run.pen.log(), ["hide"]);
}

#[test]
fn the_outline_ends_with_the_run() {
    let run = Run::outlined();
    drop(run.guidance);
    assert_eq!(run.pen.log(), ["hide"]);
    let run = Run::chosen();
    drop(run.guidance);
    assert!(run.pen.log().is_empty());
}

#[test]
fn looks_come_sooner_after_a_move_and_later_after_an_error() {
    let mut run = Run::outlined();
    let mut pause = |answer| run.guidance.look(answer, run.now).pause();
    assert_eq!(pause(reading(scene(10, 20))), EVERY);
    assert_eq!(pause(reading(scene(10, 50))), SOON);
    assert_eq!(pause(Err(TableReadError::TooLarge)), AFTER_ERROR);
    assert_eq!(pause(reading(Scene::default())), EVERY);
}

#[test]
fn the_app_gets_one_flat_answer() {
    let mut run = Run::outlined();
    let answer = serde_json::to_value(run.guidance.look(reading(scene(10, 20)), run.now)).unwrap();
    assert_eq!(answer["outline"], "on");
    assert_eq!(answer["target"]["field"], "field ");
    assert_eq!(answer["reason"], serde_json::Value::Null);
    assert_eq!(answer["candidates"].as_array().map(Vec::len), Some(1));
}
