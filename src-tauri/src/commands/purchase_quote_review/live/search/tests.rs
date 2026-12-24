use super::super::{
    desktop::Eyes,
    execute, leave,
    tests::{assert_cleared, selected, session},
    Command, WindowEvent, REVIEW_WINDOW,
};
use super::*;
use async_trait::async_trait;
use maekon_core::{
    error::CoreError,
    models::{
        context::{WindowBounds, WindowInfo},
        gui::price_cell::{Access, Area, Cell, Pointed, Row, Scene, Table, DWELL},
        live_session::{IDLE, SWITCHING},
    },
    ports::{
        cell_outline::{CellOutline, OutlineError, Place},
        vision::{capture_denied, CaptureAccess, CaptureAuthority, CaptureGuard, CaptureWindow},
    },
};
use parking_lot::Mutex as Lock;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use tokio::time::{sleep, Instant};

const ERP: u64 = 40;
const MAIL: u64 = 41;
const HERE: Surface<'static> = Surface::Review(REVIEW_WINDOW);
const THERE: Surface<'static> = Surface::Chosen(ERP);
const PRICE: Spot = Spot {
    table: 0,
    row: 0,
    column: 2,
};

fn ms(count: u64) -> Duration {
    Duration::from_millis(count)
}

/// A table with the December price of B-208, and the pointer on that cell or nowhere.
fn table(price: &str, pointed: bool) -> Result<Reading, TableReadError> {
    let cell = |id: &str, text: &str, access| Cell {
        id: format!("native-{id}"),
        text: text.into(),
        access,
        area: Area {
            left: 10,
            top: 20,
            right: 110,
            bottom: 50,
        },
        visible: true,
    };
    let columns = [
        &["Item"][..],
        &["Unit"],
        &["December 2026", "Confirmed price"],
    ];
    let columns = columns.map(|path| path.iter().map(|text| (*text).to_owned()).collect());
    let cells = vec![
        cell("item", "B-208", Access::ReadOnly),
        cell("unit", "KRW/EA", Access::ReadOnly),
        cell("price", price, Access::Editable),
    ];
    Ok(Reading {
        scene: Scene {
            document: "https://erp.example/?token=secret".into(),
            dpi: 96,
            tables: vec![Table {
                columns: columns.into(),
                rows: vec![Row {
                    id: "native-row".into(),
                    cells,
                }],
                ..Table::default()
            }],
        },
        pointed: pointed.then_some(Pointed {
            x: 5,
            y: 5,
            spot: PRICE,
        }),
    })
}

struct State {
    front: Lock<Surface<'static>>,
    permitted: AtomicBool,
    can_read: AtomicBool,
    answer: Lock<Result<Reading, TableReadError>>,
    /// How long the other application takes to answer.
    delay: Lock<Duration>,
    reading: AtomicUsize,
    log: Lock<Vec<String>>,
}

/// A system with two windows of other applications. It writes down what is done to them and
/// fails the test when one is read while it must not be.
#[derive(Clone)]
struct Office(Arc<State>);

impl Office {
    fn go(&self, front: Surface<'static>) {
        *self.0.front.lock() = front;
    }

    fn shows(&self, answer: Result<Reading, TableReadError>) {
        *self.0.answer.lock() = answer;
    }

    fn note(&self, line: &str, window: u64) {
        self.0.log.lock().push(format!("{line} {window}"));
    }

    /// What happened since the last call.
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.log.lock())
    }

    fn reads(&self) -> usize {
        let log = self.log();
        log.iter().filter(|line| line.starts_with("read")).count()
    }
}

impl Desktop for Office {
    fn surface(&self, chosen: Option<u64>) -> Surface<'static> {
        match *self.0.front.lock() {
            Surface::Chosen(window) if chosen != Some(window) => Surface::Locked,
            Surface::Switching if chosen.is_none() => Surface::Locked,
            front => front,
        }
    }

    fn authority(&self) -> Option<Arc<dyn CaptureAuthority>> {
        Some(Arc::new(self.clone()))
    }

    fn eyes(&self) -> std::io::Result<Eyes> {
        if !self.0.can_read.load(SeqCst) {
            return Err(std::io::ErrorKind::Other.into());
        }
        Ok(Eyes {
            reader: Arc::new(self.clone()),
            outline: Arc::new(self.clone()),
        })
    }

    fn pointer(&self) -> Option<(i32, i32)> {
        Some((5, 5))
    }
}

impl CaptureAuthority for Office {
    fn authorize(&self, _: Option<&WindowInfo>) -> Result<CapturePermit, CoreError> {
        panic!("the price guidance takes no pictures")
    }

    fn choosable_windows(&self) -> Result<Vec<CaptureWindow>, CoreError> {
        self.check(CaptureAccess::Retain)?;
        let windows = [(ERP, "Purchasing"), (MAIL, "Mail")].map(|(native_id, title)| {
            let bounds = WindowBounds {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            };
            CaptureWindow {
                native_id,
                pid: 9,
                app_name: "Browser".into(),
                title: title.into(),
                bounds,
            }
        });
        Ok(windows.into())
    }

    fn authorize_window(&self, window: u64) -> Result<CapturePermit, CoreError> {
        self.note("permit", window);
        self.check(CaptureAccess::CurrentScene)?;
        Ok(CapturePermit::new(Arc::new(self.clone())))
    }
}

impl CaptureGuard for Office {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        match access {
            CaptureAccess::Retain => {}
            CaptureAccess::CurrentScene => {
                let between = matches!(*self.0.front.lock(), Surface::Switching);
                assert!(!between, "asked for the title between two windows");
            }
            _ => panic!("the price guidance needs no pictures"),
        }
        let permitted = self.0.permitted.load(SeqCst);
        permitted
            .then_some(())
            .ok_or_else(|| capture_denied("synthetic"))
    }
}

#[async_trait]
impl TableReader for Office {
    async fn read(
        &self,
        window: u64,
        pointer: Option<(i32, i32)>,
        _: &Wanted,
    ) -> Result<Reading, TableReadError> {
        assert_eq!(pointer, Some((5, 5)));
        assert!(self.0.permitted.load(SeqCst), "read without permission");
        let front = *self.0.front.lock();
        assert!(
            matches!(front, Surface::Review(_))
                || matches!(front, Surface::Chosen(id) if id == window),
            "read while the user was somewhere else"
        );
        self.note("read", window);
        struct InFlight<'a>(&'a AtomicUsize);
        impl Drop for InFlight<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, SeqCst);
            }
        }
        self.0.reading.fetch_add(1, SeqCst);
        let _in_flight = InFlight(&self.0.reading);
        let delay = *self.0.delay.lock();
        sleep(delay).await;
        self.0.answer.lock().clone()
    }
}

impl CellOutline for Office {
    fn show(&self, place: Place) -> Result<(), OutlineError> {
        self.note("outline", place.window);
        Ok(())
    }

    fn hide(&self) -> Result<(), OutlineError> {
        self.note("hide", 0);
        Ok(())
    }
}

/// Guidance that runs, and the window system around it.
struct Run {
    office: Office,
    desktop: Arc<dyn Desktop>,
    access: ReviewAccess,
    id: Uuid,
    dir: tempfile::TempDir,
}

impl Run {
    async fn started() -> Self {
        let office = Office(Arc::new(State {
            front: Lock::new(HERE),
            permitted: AtomicBool::new(true),
            can_read: AtomicBool::new(true),
            answer: Lock::new(table("", false)),
            delay: Lock::new(Duration::ZERO),
            reading: AtomicUsize::new(0),
            log: Lock::default(),
        }));
        let desktop: Arc<dyn Desktop> = Arc::new(office.clone());
        let (access, dir) = (ReviewAccess::default(), tempfile::tempdir().unwrap());
        let start = selected(&access, dir.path()).await;
        let id = session(execute(&access, start, &desktop).await);
        Self {
            office,
            desktop,
            access,
            id,
            dir,
        }
    }

    /// The ERP window was chosen a moment ago.
    async fn searching() -> Self {
        let run = Self::started().await;
        run.search(0).await;
        run
    }

    /// The user rested the pointer on the cell, and it is outlined.
    async fn outlined() -> Self {
        let run = Self::searching().await;
        run.office.shows(table("", true));
        sleep(DWELL + ms(400)).await;
        assert_eq!(run.view().await["outline"], "on");
        run.office.log();
        run
    }

    async fn ask(&self, command: Command) -> Reply {
        execute(&self.access, command, &self.desktop).await
    }

    async fn list(&self) -> Value {
        let session_id = self.id;
        serde_json::to_value(self.ask(Command::Windows { session_id }).await).unwrap()
    }

    async fn find(&self, window: Uuid) -> Reply {
        let month = Month {
            year: 2026,
            month: 12,
        };
        self.ask(Command::Find {
            session_id: self.id,
            window,
            month,
        })
        .await
    }

    /// Asks for the list and starts to search one of its windows.
    async fn search(&self, index: usize) {
        let window = ids(&self.list().await)[index];
        assert!(matches!(
            self.find(window).await,
            Reply::Searching {
                seen: 0,
                view: None,
                ..
            }
        ));
    }

    async fn look(&self, seen: u64) -> Reply {
        let session_id = self.id;
        self.ask(Command::Look { session_id, seen }).await
    }

    /// What the app shows now.
    async fn view(&self) -> Value {
        let mut answer = serde_json::to_value(self.look(0).await).unwrap();
        assert_eq!(answer["state"], "searching");
        answer["view"].take()
    }

    async fn pick(&self, scene: u64) -> Value {
        let command = Command::Pick {
            session_id: self.id,
            scene,
            spot: PRICE,
        };
        serde_json::to_value(self.ask(command).await).unwrap()
    }
}

fn ids(list: &Value) -> Vec<Uuid> {
    let windows = list["windows"].as_array().unwrap();
    let id = |window: &Value| serde_json::from_value(window["id"].clone()).unwrap();
    windows.iter().map(id).collect()
}

#[test]
fn the_renderer_names_a_listed_window_a_month_and_a_place_and_nothing_else() {
    let id = Uuid::new_v4();
    let find = json!({"action": "find", "session_id": id, "window": id,
        "month": {"year": 2026, "month": 12}});
    let pick = json!({"action": "pick", "session_id": id, "scene": 3,
        "spot": {"table": 0, "row": 1, "column": 2}});
    assert!(matches!(
        serde_json::from_value(find.clone()),
        Ok(Command::Find { month, .. }) if month == Month { year: 2026, month: 12 }
    ));
    assert!(matches!(
        serde_json::from_value(pick.clone()),
        Ok(Command::Pick { scene: 3, spot, .. }) if spot == Spot { table: 0, row: 1, column: 2 }
    ));
    let forged = [
        (&find, "", "price"),
        (&find, "", "item"),
        (&find, "", "native_id"),
        (&find, "/month", "day"),
        (&pick, "", "area"),
        (&pick, "/spot", "text"),
    ];
    for (command, at, field) in forged {
        let mut command = command.clone();
        command.pointer_mut(at).unwrap()[field] = json!(1);
        let error = serde_json::from_value::<Command>(command).err().unwrap();
        let expected = format!("unknown field `{field}`");
        assert!(error.to_string().contains(&expected), "{error}");
    }
    let mut native = find.clone();
    native["window"] = json!(ERP);
    let error = serde_json::from_value::<Command>(native).err().unwrap();
    assert!(error.to_string().contains("invalid type"), "{error}");
}

#[tokio::test]
async fn a_list_gives_names_without_handles_and_only_the_last_one_counts() {
    let run = Run::started().await;
    let first = run.list().await;
    assert_eq!(first["state"], "windows");
    assert_eq!(first["session_id"], json!(run.id));
    let [erp, mail] = ids(&first)[..] else {
        panic!("two windows are open");
    };
    assert_eq!(
        first["windows"],
        json!([
            {"id": erp, "app": "Browser", "title": "Purchasing"},
            {"id": mail, "app": "Browser", "title": "Mail"},
        ])
    );
    let second = ids(&run.list().await);
    assert!(!second.contains(&erp) && !second.contains(&mail));
    assert!(matches!(run.find(erp).await, Reply::Refused));
    assert!(run.office.log().is_empty());
    assert!(matches!(run.find(second[0]).await, Reply::Searching { .. }));
}

#[tokio::test]
async fn a_window_that_may_not_be_read_leaves_the_guidance_as_it_is() {
    let run = Run::started().await;
    let window = ids(&run.list().await)[0];
    run.office.0.can_read.store(false, SeqCst);
    assert!(matches!(run.find(window).await, Reply::Refused));
    run.office.0.permitted.store(false, SeqCst);
    assert!(matches!(run.find(window).await, Reply::Refused));
    assert_eq!(run.office.log(), ["permit 40", "permit 40"]);
    assert_eq!(run.list().await, json!({"state": "refused"}));
    let status = Command::Status { session_id: run.id };
    assert_eq!(session(run.ask(status).await), run.id);
    // Without a search there is nothing to wait for.
    assert_eq!(session(run.look(0).await), run.id);
}

#[tokio::test(start_paused = true)]
async fn both_files_are_checked_again_before_the_window_is_read() {
    let run = Run::started().await;
    let window = ids(&run.list().await)[0];
    std::fs::write(run.dir.path().join("quote.xlsx"), b"replaced").unwrap();
    assert!(matches!(run.find(window).await, Reply::Changed));
    sleep(ms(500)).await;
    assert_eq!(run.office.log(), ["permit 40"]);
    assert_cleared(&run.access);
}

#[tokio::test(start_paused = true)]
async fn the_cell_is_outlined_and_described_in_words() {
    let run = Run::outlined().await;
    run.office.shows(table("15,200", true));
    sleep(ms(200)).await;
    let mut view = run.view().await;
    assert!(view["scene"].take().is_u64());
    let cell = json!({
        "spot": {"table": 0, "row": 0, "column": 2},
        "item": "B-208",
        "headings": ["December 2026", "Confirmed price"],
        // The quote says 14800.
        "now": {"kind": "other", "price": 15200},
    });
    assert_eq!(
        view,
        json!({
            "scene": null,
            "outline": "on",
            "reason": null,
            "target": cell,
            "candidates": [cell],
        })
    );
}

#[tokio::test(start_paused = true)]
async fn the_guidance_follows_the_user_into_the_chosen_window_and_back() {
    let run = Run::outlined().await;
    for front in [THERE, HERE] {
        run.office.go(front);
        sleep(ms(1000)).await;
        assert!(run.office.reads() > 5);
        assert_eq!(run.view().await["outline"], "on");
        for command in [
            Command::Status { session_id: run.id },
            Command::Refresh { session_id: run.id },
        ] {
            assert_eq!(session(run.ask(command).await), run.id);
        }
    }
    // The list shows the titles of all windows, so it takes a click in the main window.
    run.office.go(THERE);
    assert_eq!(run.list().await, json!({"state": "refused"}));
}

#[tokio::test(start_paused = true)]
async fn going_anywhere_else_ends_the_guidance_at_the_next_look() {
    for elsewhere in [
        Surface::Chosen(MAIL),
        Surface::Locked,
        Surface::Sensitive,
        Surface::Unknown,
    ] {
        let run = Run::outlined().await;
        run.office.go(THERE);
        sleep(ms(300)).await;
        run.office.log();
        run.office.go(elsewhere);
        sleep(ms(101)).await;
        assert_eq!(run.office.log(), ["hide 0"]);
        assert_cleared(&run.access);
        assert!(matches!(run.look(0).await, Reply::Blocked));
        run.office.go(HERE);
        assert!(matches!(run.look(0).await, Reply::Blocked));
        assert!(run.office.log().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_is_read_or_shown_between_the_two_windows() {
    let run = Run::outlined().await;
    run.office.go(Surface::Switching);
    sleep(ms(101)).await;
    assert_eq!(run.office.log(), ["hide 0"]);
    sleep(SWITCHING - ms(300)).await;
    assert!(run.office.log().is_empty());
    let view = run.view().await;
    assert_eq!(view["target"], Value::Null);
    assert_eq!(view["candidates"], json!([]));
    assert_eq!(view["outline"], "off");
    // The same field is outlined again on arrival, without another choice.
    run.office.go(THERE);
    sleep(ms(300)).await;
    assert_eq!(run.view().await["outline"], "on");
    run.office.go(Surface::Switching);
    sleep(SWITCHING + ms(200)).await;
    assert_cleared(&run.access);
    assert!(matches!(run.look(0).await, Reply::Ended));
}

#[tokio::test(start_paused = true)]
async fn what_was_read_before_the_user_left_is_not_shown_afterwards() {
    for front in [Surface::Locked, Surface::Switching, HERE] {
        let run = Run::started().await;
        run.office.shows(table("", false));
        *run.office.0.delay.lock() = ms(50);
        run.search(0).await;
        sleep(ms(20)).await;
        assert_eq!(run.office.reads(), 1);
        match front {
            // The user stays, but the permission is withdrawn.
            Surface::Review(_) => run.office.0.permitted.store(false, SeqCst),
            _ => run.office.go(front),
        }
        sleep(ms(40)).await;
        if matches!(front, Surface::Switching) {
            assert_eq!(run.view().await["candidates"], json!([]));
        } else {
            assert_cleared(&run.access);
            assert!(matches!(run.look(0).await, Reply::Blocked));
        }
        assert!(run.office.log().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_window_that_does_not_answer_cannot_delay_the_end() {
    for withdrawn in [true, false] {
        let run = Run::outlined().await;
        *run.office.0.delay.lock() = Duration::from_secs(3);
        sleep(ms(500)).await;
        run.office.log();
        if withdrawn {
            run.office.0.permitted.store(false, SeqCst);
        } else {
            run.office.go(Surface::Locked);
        }
        sleep(ms(101)).await;
        assert_eq!(run.office.log(), ["hide 0"]);
        assert_cleared(&run.access);
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_finds_nobody_after_a_stop() {
    let run = Run::outlined().await;
    *run.office.0.delay.lock() = ms(50);
    sleep(ms(120)).await;
    run.office.log();
    let stop = Command::Stop { session_id: run.id };
    assert!(matches!(run.ask(stop).await, Reply::Ended));
    sleep(ms(500)).await;
    assert_eq!(run.office.log(), ["hide 0"]);
    assert_cleared(&run.access);
    assert!(matches!(run.look(0).await, Reply::Ended));
}

#[tokio::test(start_paused = true)]
async fn another_choice_leaves_the_first_window_alone() {
    let run = Run::outlined().await;
    run.search(1).await;
    sleep(ms(50)).await;
    let log = run.office.log();
    let turned = log.iter().position(|line| line == "hide 0").unwrap();
    assert_eq!(log[turned..], ["hide 0", "read 41"]);
    // The new window needs a choice of its own, although the pointer did not move.
    assert_eq!(run.view().await["target"], Value::Null);
    sleep(ms(1000)).await;
    assert!(run.office.log().iter().all(|line| line.ends_with(" 41")));
    run.office.go(THERE);
    sleep(ms(101)).await;
    assert_cleared(&run.access);
}

#[tokio::test(start_paused = true)]
async fn a_look_answers_soon_when_something_is_new_and_otherwise_after_a_while() {
    let run = Run::searching().await;
    let Reply::Searching {
        seen,
        view: Some(_),
        ..
    } = run.look(0).await
    else {
        panic!("the first look is news");
    };
    let start = Instant::now();
    assert!(matches!(run.look(seen).await, Reply::Searching { seen: same, .. } if same == seen));
    assert_eq!(start.elapsed(), NEWS);
    assert!(matches!(run.look(seen + 7).await, Reply::Searching { .. }));
    assert_eq!(start.elapsed(), NEWS + PACE);
    let change = async {
        sleep(ms(250)).await;
        run.office.shows(table("14,800", false));
    };
    let (answer, ()) = tokio::join!(run.look(seen), change);
    assert!(matches!(answer, Reply::Searching { seen: new, .. } if new == seen + 1));
    assert!((NEWS + ms(300)..NEWS + ms(450)).contains(&start.elapsed()));
    // A window that cannot be read is news once, not at every attempt.
    run.office.shows(Err(TableReadError::TimedOut));
    sleep(ms(200)).await;
    let Reply::Searching { seen, .. } = run.look(0).await else {
        panic!("the search goes on");
    };
    sleep(ms(5000)).await;
    assert!(matches!(run.look(0).await, Reply::Searching { seen: same, .. } if same == seen));
}

#[tokio::test(start_paused = true)]
async fn the_list_of_cells_chooses_only_for_the_scene_it_came_with() {
    let run = Run::searching().await;
    let view = run.view().await;
    assert_eq!(view["target"], Value::Null);
    assert_eq!(view["candidates"][0]["spot"], json!(PRICE));
    let scene = view["scene"].as_u64().unwrap();
    let outdated = run.pick(scene - 1).await;
    assert_eq!(outdated["view"], view);
    let chosen = run.pick(scene).await;
    assert_eq!(chosen["state"], "searching");
    assert_eq!(chosen["view"]["target"], view["candidates"][0]);
    assert!(chosen["seen"].as_u64() > outdated["seen"].as_u64());
    sleep(ms(200)).await;
    assert_eq!(run.view().await["outline"], "on");
}

#[tokio::test(start_paused = true)]
async fn only_a_choice_of_the_user_starts_the_idle_time_again() {
    let run = Run::searching().await;
    sleep(Duration::from_secs(40)).await;
    let scene = run.view().await["scene"].as_u64().unwrap();
    assert!(run.pick(scene + 1).await["remaining_ms"].as_u64().unwrap() <= 20_000);
    assert_eq!(run.pick(scene).await["remaining_ms"], 60_000);
    // The pointer chooses as well.
    sleep(Duration::from_secs(40)).await;
    run.office.shows(table("", true));
    sleep(DWELL + ms(200)).await;
    let Reply::Searching { remaining_ms, .. } = run.look(0).await else {
        panic!("the search goes on");
    };
    assert!((59_000..60_000).contains(&remaining_ms));
    run.office.log();
    sleep(IDLE - ms(1000)).await;
    assert!(run.office.reads() > 500);
    sleep(ms(1000)).await;
    assert_cleared(&run.access);
    assert!(matches!(run.look(0).await, Reply::Ended));
}

#[tokio::test(start_paused = true)]
async fn losing_the_focus_ends_nothing_while_the_search_follows_the_user() {
    for (event, ends) in [
        (WindowEvent::Focused(false), false),
        (WindowEvent::Destroyed, true),
    ] {
        let run = Run::outlined().await;
        leave(&run.access, &event);
        assert_eq!(run.access.sessions.owner(run.id).is_err(), ends);
        assert_eq!(run.office.log().contains(&"hide 0".into()), ends);
    }
}

#[tokio::test(start_paused = true)]
async fn the_search_ends_with_the_app() {
    let run = Run::outlined().await;
    *run.office.0.delay.lock() = Duration::from_secs(3);
    for _ in 0..200 {
        if run.office.0.reading.load(SeqCst) == 1 {
            break;
        }
        sleep(ms(1)).await;
    }
    assert_eq!(run.office.0.reading.load(SeqCst), 1);
    run.office.log();
    let Run { office, access, .. } = run;
    drop(access);
    sleep(ms(5)).await;
    assert_eq!(office.0.reading.load(SeqCst), 0);
    sleep(ms(1000)).await;
    let log = office.log();
    assert!(
        log.len() <= 1 && log.iter().all(|line| line == "hide 0"),
        "{log:?}"
    );
}
