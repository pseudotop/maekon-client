//! Reads the mock ERP page in a real Edge through `WindowsTableReader` (#14442).
//!
//! `cargo test -p maekon-vision --test mock_erp_live -- --ignored --nocapture`
//!
//! Edge runs on a private desktop with a temporary profile: nothing appears on the screen,
//! and the pointer positions below are arguments, not input. With `MAEKON_MOCK_ERP_RECORD=1`
//! the first test also rewrites `scenes.v1.json`, which `maekon-core` checks everywhere.
#![cfg(target_os = "windows")]

mod private_desktop;

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

use maekon_core::models::gui::price_cell::{Cell, Guide, Month, Scene, View, Wanted, DWELL};
use maekon_core::models::purchase_quote_review::QuantityUnit;
use maekon_core::ports::table_reader::{TableReadError, TableReader};
use maekon_core::services::price_guidance::{Outline, PriceGuidance};
use maekon_vision::accessibility::{WindowsCellOutline, WindowsTableReader};
use private_desktop::{on_a_private_desktop, outlined, windows, Outcome, SCRATCH};
use serde_json::{json, Value};
use windows::core::BSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomationElement, TreeScope_Descendants,
    UIA_AutomationIdPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindow, PostMessageW, SetWindowPos, ShowWindow, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWMINNOACTIVE,
    WM_CLOSE,
};

const RECORD: &str = "MAEKON_MOCK_ERP_RECORD";
const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../maekon-core/tests/fixtures/mock-erp"
);
const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
const FIELD: &str = "B-208@7/2026-12.confirmed";
const PATIENCE: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_millis(100);

#[test]
#[ignore = "starts Edge on a private desktop"]
fn every_variant_matches_the_answer_sheet() {
    on_a_private_desktop("every_variant_matches_the_answer_sheet", every_variant).unwrap();
}

#[test]
#[ignore = "starts Edge on a private desktop"]
fn changes_reach_the_guidance() {
    on_a_private_desktop("changes_reach_the_guidance", changes).unwrap();
}

#[test]
#[ignore = "starts Edge on a private desktop"]
fn a_moved_hidden_or_closed_window_is_noticed() {
    on_a_private_desktop("a_moved_hidden_or_closed_window_is_noticed", one_window).unwrap();
}

async fn every_variant() -> Outcome<()> {
    let answers: Value = serde_json::from_str(&std::fs::read_to_string(format!(
        "{FIXTURES}/answers.v1.json"
    ))?)?;
    let variants = answers["variants"].as_object().ok_or("no variants")?;
    let (reader, mut recorded, mut wrong) = (WindowsTableReader::new()?, BTreeMap::new(), 0);
    for scale in ["1", "1.5"] {
        let edge = Edge::start(scale).await?;
        for (name, entry) in variants {
            for lang in ["ko", "en"] {
                let page = edge.open(&format!("variant={name}&lang={lang}")).await?;
                let (scene, view) = point_at_the_field(&reader, &page).await?;
                let expected = match &entry["expect"] {
                    offer if offer == "offer" => &entry["answer"],
                    reason => reason,
                };
                let right = expected == outcome(&view)?.as_str();
                wrong += usize::from(!right);
                println!(
                    "{} x{scale} {lang} {name}: {}",
                    if right { "ok   " } else { "WRONG" },
                    outcome(&view)?
                );
                assert_eq!(page.text("events")?, NOTHING_HAPPENED);
                let scene = recordable(&scene);
                if !right {
                    println!("      expected {expected}, read {scene}");
                }
                assert!(!scene.to_string().contains("hidden"), "a password was read");
                if scale == "1" {
                    recorded.insert(format!("{lang}/{name}"), scene);
                }
            }
        }
    }
    assert_eq!(wrong, 0, "variants with a wrong outcome");
    if std::env::var_os(RECORD).is_some() {
        record(&recorded)?;
    }
    Ok(())
}

const NOTHING_HAPPENED: &str = "click 0, key 0, input 0, clipboard 0, submit 0";

/// What must be shown after each change of the page, while the pointer stays where it was.
const CYCLE: [(&str, &str); 6] = [
    ("reverse", FIELD),
    ("zoom", FIELD),
    ("cover", "not_visible"),
    ("cover", FIELD),
    ("zoom", FIELD),
    ("reverse", FIELD),
];
const CYCLES: usize = 15;

async fn changes() -> Outcome<()> {
    let (start, apart) = (5_000, 600);
    let schedule: Vec<_> = CYCLE.iter().cycle().take(CYCLE.len() * CYCLES).collect();
    let steps = schedule.iter().enumerate();
    let steps: Vec<_> = steps
        .map(|(n, (step, _))| format!("{step}@{}", start + n * apart))
        .collect();
    let (reader, edge) = (WindowsTableReader::new()?, Edge::start("1").await?);
    let opened = Instant::now();
    let page = edge.open(&format!("do={}", steps.join(","))).await?;
    let wanted = wanted()?;
    let window = page.window.0 as u64;
    let pointer = field_centre(&settled(&reader, &page).await?);
    let outline = Arc::new(WindowsCellOutline::new()?);
    let mut guidance = PriceGuidance::new(wanted.clone(), window, outline);
    let watcher = Watcher::start();

    // For each change: what the page wrote, when the old view went, when the new one was right.
    let mut seen: Vec<(String, u64, Option<u64>)> = Vec::new();
    let (mut looks, mut scene, mut checked) = (Vec::new(), None, 0);
    let end = Duration::from_millis((start + (schedule.len() + 1) * apart) as u64);
    while opened.elapsed() < end {
        let asked = Instant::now();
        let answer = reader.read(window, pointer, &wanted).await;
        let answered = Instant::now();
        let shown = guidance.look(answer, answered);
        looks.push(u64::try_from(answered.duration_since(asked).as_millis())?);
        let (now, view) = (epoch_ms()?, &shown.view);
        let outcome = outcome(view)?;
        assert!(view.target.is_none() || outcome == FIELD, "{outcome}");
        if scene.replace(view.scene) != Some(view.scene) {
            let change = page.text("changed").unwrap_or_default();
            if !change.is_empty() && seen.last().is_none_or(|(last, ..)| *last != change) {
                seen.push((change, now, None));
            }
        }
        let expected = seen.len().checked_sub(1).and_then(|at| schedule.get(at));
        if let (Some((_, _, right @ None)), Some((_, expected))) = (seen.last_mut(), expected) {
            *right = (outcome == *expected).then_some(now);
        }
        // Once for each change, ask the page where the field is and compare.
        if shown.outline == Outline::On && checked < seen.len() {
            assert_eq!(outlined(), Some(page.around(FIELD)?), "{:?}", seen.last());
            checked = seen.len();
        }
        tokio::time::sleep(shown.pause()).await;
    }
    let frames = watcher.stop()?;

    let (mut voided, mut right) = (Vec::new(), Vec::new());
    let (mut removed, mut drawn, mut stayed, mut missing) = (Vec::new(), Vec::new(), 0, 0);
    let times: Vec<u64> = seen
        .iter()
        .map(|(change, ..)| Ok(change.rsplit(' ').next().ok_or("no time")?.parse()?))
        .collect::<Outcome<_>>()?;
    for (at, ((change, gone, shown), (step, expected))) in seen.iter().zip(&schedule).enumerate() {
        assert!(change.starts_with(step), "{change} instead of {step}");
        let from = times[at];
        let to = times.get(at + 1).copied().unwrap_or(u64::MAX);
        voided.push(gone.saturating_sub(from));
        right.extend(shown.map(|shown| shown.saturating_sub(from)));
        // The same from outside: when the frame left the screen and when it came back.
        let before = frames.iter().rev().find(|(time, _)| *time <= from);
        let mut later = frames
            .iter()
            .filter(|(time, _)| (from + 1..to).contains(time));
        if before.is_some_and(|(_, area)| area.is_some()) {
            match later.next() {
                Some((time, None)) => removed.push(time - from),
                _ => stayed += 1,
            }
        }
        match (later.next(), *expected == FIELD) {
            (Some((time, Some(_))), true) => drawn.push(time - from),
            (None, false) => {}
            _ => missing += 1,
        }
    }
    println!(
        "{} changes, {} not noticed, {} without the right view",
        schedule.len(),
        schedule.len() - seen.len(),
        seen.len() - right.len()
    );
    println!("{} looks took {}", looks.len(), spread(&mut looks));
    println!("old view void after {}", spread(&mut voided));
    println!("new view right after {}", spread(&mut right));
    println!(
        "old frame gone after {} ({} times, {stayed} missed)",
        spread(&mut removed),
        removed.len()
    );
    println!(
        "new frame shown after {} ({} times, {missing} missed)",
        spread(&mut drawn),
        drawn.len()
    );
    assert_eq!(page.text("events")?, NOTHING_HAPPENED);
    assert_eq!((right.len(), stayed, missing), (schedule.len(), 0, 0));
    drop(guidance);
    assert_eq!(outlined(), None);
    Ok(())
}

type Frames = Vec<(u64, Option<RECT>)>;

/// Writes down when the frame on the screen changes, without the code under test.
struct Watcher {
    end: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<Frames>,
}

impl Watcher {
    fn start() -> Self {
        let (end, ended) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut frames: Frames = vec![(0, None)];
            while ended.recv_timeout(Duration::from_millis(1))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                let now = outlined();
                if frames.last().is_some_and(|(_, last)| *last != now) {
                    frames.push((epoch_ms().unwrap_or_default(), now));
                }
            }
            frames
        });
        Self { end, thread }
    }

    fn stop(self) -> Outcome<Frames> {
        drop(self.end);
        Ok(self.thread.join().map_err(|_| "the watcher failed")?)
    }
}

fn spread(delays: &mut [u64]) -> String {
    delays.sort_unstable();
    let at = |percent: usize| delays[(delays.len() * percent).div_ceil(100) - 1];
    format!("p50 {} ms, p95 {} ms, max {} ms", at(50), at(95), at(100))
}

async fn one_window() -> Outcome<()> {
    let (reader, edge) = (WindowsTableReader::new()?, Edge::start("1").await?);
    let page = edge.open("").await?;
    let at = |view: &View| view.target.as_ref().map(|target| target.area);
    let (_, view) = point_at_the_field(&reader, &page).await?;
    assert_eq!(outcome(&view)?, FIELD);
    let first = at(&view).ok_or("no target")?;

    // SAFETY: plain calls with a window this test opened.
    unsafe { SetWindowPos(page.window, None, 240, 140, 0, 0, SWP_NOSIZE | SWP_NOZORDER)? };
    let (_, view) = point_at_the_field(&reader, &page).await?;
    let moved = at(&view).ok_or("no target")?;
    assert_eq!((moved.left, moved.top), (first.left + 200, first.top + 100));

    let above = edge.open("variant=picture").await?;
    let (_, view) = point_at_the_field(&reader, &page).await?;
    assert_eq!(outcome(&view)?, "not_visible");
    drop(above);
    let (_, view) = point_at_the_field(&reader, &page).await?;
    assert_eq!(outcome(&view)?, FIELD);

    // SAFETY: as above.
    let _ = unsafe { ShowWindow(page.window, SW_SHOWMINNOACTIVE) };
    let (_, view) = point_at_the_field(&reader, &page).await?;
    assert_eq!(outcome(&view)?, "not_visible");

    let window = page.window.0 as u64;
    drop(page);
    let closed = reader.read(window, None, &wanted()?).await;
    assert_eq!(closed, Err(TableReadError::Unavailable));
    Ok(())
}

fn epoch_ms() -> Outcome<u64> {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
    Ok(u64::try_from(since.as_millis())?)
}

fn wanted() -> Outcome<Wanted> {
    let month = Month {
        year: 2026,
        month: 12,
    };
    Ok(Wanted::new("B-208", "KRW", QuantityUnit::Each, month).ok_or("blank")?)
}

/// The field that is outlined, or why none is.
fn outcome(view: &View) -> Outcome<String> {
    Ok(match (&view.target, view.reason) {
        (Some(target), None) => target.field.clone(),
        (None, Some(reason)) => json!(reason).as_str().ok_or("no name")?.to_owned(),
        (None, None) => "waiting".to_owned(),
        (Some(_), Some(_)) => "both".to_owned(),
    })
}

/// Edge builds its accessibility tree only after someone asked for it, so the first answers
/// have no table. A page without one is believed after the rest of the page can be read.
async fn settled(reader: &WindowsTableReader, page: &Page) -> Outcome<Scene> {
    let (wanted, start) = (wanted()?, Instant::now());
    let (mut last, mut empty) = (Scene::default(), 0);
    while start.elapsed() < PATIENCE {
        let scene = reader.read(page.window.0 as u64, None, &wanted).await;
        let scene = scene.map(|reading| reading.scene).unwrap_or_default();
        empty += usize::from(scene.tables.is_empty() && page.text("events").is_ok());
        if empty > 15 || (!scene.tables.is_empty() && scene == last) {
            return Ok(scene);
        }
        last = scene;
        tokio::time::sleep(EVERY).await;
    }
    Err("the page did not settle".into())
}

fn cells(scene: &Scene) -> impl Iterator<Item = &Cell> {
    let rows = scene.tables.iter().flat_map(|table| &table.rows);
    rows.flat_map(|row| &row.cells)
}

fn field_centre(scene: &Scene) -> Option<(i32, i32)> {
    let area = cells(scene).find(|cell| cell.id == FIELD)?.area;
    Some(((area.left + area.right) / 2, (area.top + area.bottom) / 2))
}

async fn point_at_the_field(reader: &WindowsTableReader, page: &Page) -> Outcome<(Scene, View)> {
    let pointer = field_centre(&settled(reader, page).await?);
    let reading = reader
        .read(page.window.0 as u64, pointer, &wanted()?)
        .await?;
    let (mut guide, start) = (Guide::new(wanted()?), Instant::now());
    guide.observe(reading.scene.clone(), reading.pointed, start);
    let view = guide.observe(reading.scene.clone(), reading.pointed, start + DWELL);
    Ok((reading.scene, view))
}

/// A scene without what differs between computers (the address, the scale, the areas) and
/// without the values that are the default.
fn recordable(scene: &Scene) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(strip),
            Value::Object(fields) => {
                fields.retain(|name, value| {
                    let local = ["document", "dpi", "area"].contains(&name.as_str());
                    !local && *value != "" && *value != "read_only" && *value != false
                });
                fields.values_mut().for_each(strip);
            }
            _ => {}
        }
    }
    let mut scene = json!(scene);
    strip(&mut scene);
    scene
}

fn record(scenes: &BTreeMap<String, Value>) -> Outcome<()> {
    let lines: Vec<_> = scenes
        .iter()
        .map(|(name, scene)| format!("{}:{scene}", json!(name)))
        .collect();
    let text = format!("{{\n{}\n}}\n", lines.join(",\n"));
    Ok(std::fs::write(format!("{FIXTURES}/scenes.v1.json"), text)?)
}

struct Edge {
    scale: &'static str,
    /// Stays open, because a browser that is closing its last window opens no other one.
    first: Option<Page>,
}

impl Edge {
    async fn start(scale: &'static str) -> Outcome<Self> {
        let mut edge = Self { scale, first: None };
        edge.first = Some(edge.open("variant=picture").await?);
        Ok(edge)
    }

    async fn open(&self, fragment: &str) -> Outcome<Page> {
        let known: Vec<_> = windows().into_iter().map(|(window, _)| window).collect();
        let (profiles, scale) = (std::env::var(SCRATCH)?, self.scale);
        // Edge ignores an address with other characters, such as a Korean folder name.
        let path = format!("{FIXTURES}/price-table.v1.html").replace('\\', "/");
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/:._-".contains(&byte);
        let path: String = path
            .bytes()
            .map(|byte| match plain(byte) {
                true => char::from(byte).to_string(),
                false => format!("%{byte:02X}"),
            })
            .collect();
        Command::new(EDGE)
            .arg(format!("--user-data-dir={profiles}\\{scale}"))
            .arg(format!("--force-device-scale-factor={scale}"))
            .args([
                "--inprivate",
                "--no-first-run",
                "--no-default-browser-check",
            ])
            .args(["--disable-background-networking", "--disable-sync"])
            .args(["--disable-component-update", "--disable-extensions"])
            .args(["--disable-domain-reliability", "--no-pings"])
            // Windows of a private desktop count as hidden, and hidden pages do not draw.
            .arg("--disable-features=CalculateNativeWinOcclusion")
            .args(["--window-size=1500,900", "--window-position=40,40"])
            .arg(format!("--app=file:///{path}#{fragment}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            let mut new = windows();
            new.retain(|(window, title)| title.starts_with("Mock ERP") && !known.contains(window));
            if let Some((window, _)) = new.pop() {
                return Page::new(window);
            }
            tokio::time::sleep(EVERY).await;
        }
        Err(format!("Edge opened no page: {:?}", windows()).into())
    }
}

struct Page {
    window: HWND,
    uia: IUIAutomation,
}

impl Page {
    fn new(window: HWND) -> Outcome<Self> {
        // SAFETY: `on_a_private_desktop` initialized COM on this thread.
        let uia = unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
        Ok(Self { window, uia })
    }

    /// The element with this id, found without the code under test.
    fn element(&self, id: &str) -> Outcome<IUIAutomationElement> {
        // SAFETY: COM is initialized on this thread, and every interface comes from a
        // checked result.
        unsafe {
            let same = self
                .uia
                .CreatePropertyCondition(UIA_AutomationIdPropertyId, &BSTR::from(id).into())?;
            let root = self.uia.ElementFromHandle(self.window)?;
            Ok(root.FindFirst(TreeScope_Descendants, &same)?)
        }
    }

    /// The text inside the element with this id.
    fn text(&self, id: &str) -> Outcome<String> {
        let element = self.element(id)?;
        // SAFETY: as above.
        unsafe {
            let text = self.uia.RawViewWalker()?.GetFirstChildElement(&element)?;
            Ok(text.CurrentName()?.to_string())
        }
    }

    /// Where a frame around the element with this id belongs at 100 %.
    fn around(&self, id: &str) -> Outcome<RECT> {
        // SAFETY: as above.
        let area = unsafe { self.element(id)?.CurrentBoundingRectangle()? };
        Ok(RECT {
            left: area.left - 4,
            top: area.top - 4,
            right: area.right + 4,
            bottom: area.bottom + 4,
        })
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: plain calls; a window that is already gone only fails them.
        unsafe {
            let _ = PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0));
            for _ in 0..40 {
                if !IsWindow(Some(self.window)).as_bool() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}
