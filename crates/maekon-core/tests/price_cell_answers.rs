//! Judges recorded scenes of the mock ERP against its answer sheet (#14442).
//!
//! `scenes.v1.json` is what `maekon-vision/tests/mock_erp_live.rs` read from the page in a
//! real Edge. `answers.v1.json` is written by hand; it shares only the field ids with the
//! page, and nothing with the guidance.

use std::collections::BTreeMap;
use std::error::Error;
use std::time::Instant;

use maekon_core::models::gui::price_cell::{
    Area, Guide, Month, Pointed, Reason, Scene, Spot, Target, View, Wanted, DWELL,
};
use maekon_core::models::purchase_quote_review::QuantityUnit;
use serde::Deserialize;

/// The cell a user would point at. Not every variant has it.
const FIELD: &str = "B-208@7/2026-12.confirmed";

#[derive(Deserialize)]
struct Sheet {
    wanted: Line,
    variants: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
struct Line {
    item: String,
    currency: String,
    unit: String,
    year: u16,
    month: u8,
}

#[derive(Deserialize)]
struct Entry {
    answer: Option<String>,
    expect: Expect,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Expect {
    Offer,
    #[serde(untagged)]
    Hold(Reason),
}

struct Cases {
    wanted: Wanted,
    variants: BTreeMap<String, Entry>,
    /// By language and variant, for example `ko/base`.
    scenes: BTreeMap<String, Scene>,
}

/// Every kind of mistake is counted on its own.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    /// The field to fill in is not among the candidates.
    answer_missing: usize,
    /// Pointing at a cell offered another field than the right one.
    wrong_choice: usize,
    /// Something was offered where the sheet says to hold.
    should_have_held: usize,
    /// Nothing was offered, or held for another reason than the sheet says.
    wrong_reason: usize,
}

fn cases() -> Result<Cases, Box<dyn Error>> {
    let sheet: Sheet = serde_json::from_str(include_str!("fixtures/mock-erp/answers.v1.json"))?;
    let scenes = serde_json::from_str(include_str!("fixtures/mock-erp/scenes.v1.json"))?;
    let Line { year, month, .. } = sheet.wanted;
    let (item, currency) = (&sheet.wanted.item, &sheet.wanted.currency);
    assert_eq!(sheet.wanted.unit, "EA");
    let wanted = Wanted::new(item, currency, QuantityUnit::Each, Month { year, month });
    Ok(Cases {
        wanted: wanted.ok_or("the sheet asks for nothing")?,
        variants: sheet.variants,
        scenes,
    })
}

fn spots(scene: &Scene) -> Vec<(Spot, &str)> {
    let mut spots = Vec::new();
    for (table, t) in scene.tables.iter().enumerate() {
        for (row, r) in t.rows.iter().enumerate() {
            for (column, cell) in r.cells.iter().enumerate() {
                spots.push((Spot { table, row, column }, cell.id.as_str()));
            }
        }
    }
    spots
}

impl Cases {
    /// What the guidance shows after the pointer rested on `spot`.
    fn guidance(&self, scene: &Scene, spot: Option<Spot>) -> View {
        let pointed = spot.map(|spot| Pointed { x: 1, y: 1, spot });
        let (mut guide, start) = (Guide::new(self.wanted.clone()), Instant::now());
        guide.observe(scene.clone(), pointed, start);
        guide.observe(scene.clone(), pointed, start + DWELL)
    }

    /// Points at every cell of every scene in turn.
    fn tally(&self, judge: impl Fn(&Scene, Option<Spot>) -> View) -> Tally {
        let mut tally = Tally::default();
        for (name, scene) in &self.scenes {
            let entry = &self.variants[&name["ko/".len()..]];
            let reason = match entry.expect {
                Expect::Offer => None,
                Expect::Hold(reason) => Some(reason),
            };
            let is_answer = |id: &str| reason.is_none() && entry.answer.as_deref() == Some(id);
            for (spot, id) in spots(scene) {
                match judge(scene, Some(spot)).target {
                    Some(shown)
                        if is_answer(id) && (shown.spot, shown.field.as_str()) == (spot, id) => {}
                    Some(_) if reason.is_none() => tally.wrong_choice += 1,
                    Some(_) => tally.should_have_held += 1,
                    None => tally.wrong_reason += usize::from(is_answer(id)),
                }
            }
            if reason.is_none() {
                let listed = judge(scene, None).candidates;
                tally.answer_missing +=
                    usize::from(!listed.iter().any(|one| is_answer(&one.field)));
            } else {
                let field = spots(scene).into_iter().find(|(_, id)| *id == FIELD);
                let held = judge(scene, field.map(|(spot, _)| spot)).reason;
                tally.wrong_reason += usize::from(held != reason);
            }
        }
        tally
    }
}

#[test]
fn the_guidance_agrees_with_the_answer_sheet() {
    let cases = cases().unwrap();
    let tally = cases.tally(|scene, spot| cases.guidance(scene, spot));
    assert_eq!(tally, Tally::default());
}

#[test]
fn every_variant_was_recorded_in_both_languages() {
    let cases = cases().unwrap();
    let mut expected = Vec::new();
    for lang in ["en", "ko"] {
        expected.extend(cases.variants.keys().map(|name| format!("{lang}/{name}")));
    }
    assert_eq!(cases.scenes.into_keys().collect::<Vec<_>>(), expected);
}

/// The tally means something only if each kind of mistake raises its own number.
#[test]
fn each_mistake_is_counted_on_its_own() {
    let cases = cases().unwrap();
    // Every variant was recorded in two languages.
    let count = |wanted: fn(&Expect) -> bool| {
        let expected = cases.variants.values().map(|entry| &entry.expect);
        2 * expected.filter(|expect| wanted(expect)).count()
    };
    let offers = count(|expect| matches!(expect, Expect::Offer));

    let without_list = cases.tally(|scene, spot| View {
        candidates: Vec::new(),
        ..cases.guidance(scene, spot)
    });
    let expected = Tally {
        answer_missing: offers,
        ..Tally::default()
    };
    assert_eq!(without_list, expected);

    // Having several matches is a reason only after someone pointed at one of them.
    let several =
        count(|expect| matches!(expect, Expect::Hold(reason) if *reason >= Reason::SeveralRows));
    let blind = cases.tally(|scene, _| cases.guidance(scene, None));
    let expected = Tally {
        wrong_reason: offers + several,
        ..Tally::default()
    };
    assert_eq!(blind, expected);

    let eager = cases.tally(|scene, spot| {
        let mut view = cases.guidance(scene, spot);
        view.target = spot.map(|spot| offer(scene, spot));
        view
    });
    assert!(eager.wrong_choice > 100 && eager.should_have_held > 100);
    assert_eq!((eager.answer_missing, eager.wrong_reason), (0, 0));
}

/// Offers a cell without any judgement.
fn offer(scene: &Scene, spot: Spot) -> Target {
    let cell = &scene.tables[spot.table].rows[spot.row].cells[spot.column];
    Target {
        scene: 1,
        spot,
        document: String::new(),
        table: String::new(),
        row: String::new(),
        field: cell.id.clone(),
        item: String::new(),
        headings: Vec::new(),
        current: String::new(),
        area: Area::default(),
        dpi: 96,
    }
}
