//! Adversarial controls for request-bound local course evidence (#12066).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use maekon_core::models::course_evidence::{
    CourseAccessDecision, CourseByteSpan, CourseEvidenceError as Error, CourseEvidenceReference,
    CourseEvidenceRequest, MAX_CONCURRENT_COURSE_READS, MAX_COURSE_BYTES, MAX_COURSE_DOCUMENTS,
    MAX_COURSE_EXCERPT_BYTES, MAX_COURSE_QUERY_BYTES, MAX_COURSE_SEARCH_RESULTS,
};
use maekon_core::ports::course_evidence::{CourseEvidenceAccess, CourseEvidenceReader};
use maekon_storage::course_evidence_reader::LocalCourseEvidenceReader;
use tempfile::TempDir;
use uuid::Uuid;

const ALLOWED: CourseAccessDecision = CourseAccessDecision::Allowed { access_epoch: 1 };

type Hook = Box<dyn FnOnce() + Send>;

/// Answers what the test sets. A hook runs once, right before the next answer of its kind.
struct Access {
    decision: Mutex<CourseAccessDecision>,
    stalled: AtomicBool,
    checks: AtomicUsize,
    fences: AtomicUsize,
    before_check: Mutex<Option<Hook>>,
    before_fence: Mutex<Option<Hook>>,
}

impl Access {
    fn decide(&self, decision: CourseAccessDecision) {
        *self.decision.lock().unwrap() = decision;
    }

    fn answer(&self, hook: &Mutex<Option<Hook>>) -> CourseAccessDecision {
        let hook = hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        *self.decision.lock().unwrap()
    }
}

#[async_trait]
impl CourseEvidenceAccess for Access {
    async fn check(&self, _: &CourseEvidenceRequest) -> CourseAccessDecision {
        if self.stalled.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.answer(&self.before_check)
    }

    fn check_current(&self, _: &CourseEvidenceRequest) -> CourseAccessDecision {
        self.fences.fetch_add(1, Ordering::SeqCst);
        self.answer(&self.before_fence)
    }
}

/// A course file, a request for it, and a reader that has not registered it yet.
struct Course {
    _directory: TempDir,
    path: PathBuf,
    request: CourseEvidenceRequest,
    access: Arc<Access>,
    reader: Arc<LocalCourseEvidenceReader>,
}

impl Course {
    fn new(text: impl AsRef<[u8]>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        // The reader takes the path a file dialog returns: no links, no short names.
        let root = directory.path().canonicalize().unwrap();
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        let path = root.join("private-course.md");
        std::fs::write(&path, text).unwrap();
        let access = Arc::new(Access {
            decision: Mutex::new(ALLOWED),
            stalled: AtomicBool::new(false),
            checks: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            before_check: Mutex::new(None),
            before_fence: Mutex::new(None),
        });
        Self {
            _directory: directory,
            path,
            request: request(),
            reader: Arc::new(LocalCourseEvidenceReader::new(access.clone())),
            access,
        }
    }

    async fn registered(text: impl AsRef<[u8]>) -> Self {
        let course = Self::new(text);
        course.register().await.unwrap();
        course
    }

    async fn register(&self) -> Result<(), Error> {
        self.reader
            .register(self.request.clone(), self.path.clone())
            .await
    }

    async fn read(&self, start: usize, end: usize) -> Result<String, Error> {
        self.reader
            .read(&self.request, CourseByteSpan { start, end })
            .await
            .map(|excerpt| excerpt.text)
    }

    async fn search(&self, query: &str) -> Result<usize, Error> {
        self.reader
            .search(&self.request, query)
            .await
            .map(|excerpts| excerpts.len())
    }

    async fn cite(&self, query: &str) -> CourseEvidenceReference {
        let mut excerpts = self.reader.search(&self.request, query).await.unwrap();
        assert_eq!(excerpts.len(), 1);
        excerpts.remove(0).reference
    }

    async fn open(&self, reference: &CourseEvidenceReference) -> Result<String, Error> {
        self.reader
            .dereference(reference)
            .await
            .map(|excerpt| excerpt.text)
    }

    /// Puts another file with the same bytes at the registered path.
    fn exchange_file(&self) -> Hook {
        let path = self.path.clone();
        Box::new(move || {
            let copy = path.with_file_name("copy.md");
            std::fs::copy(&path, &copy).unwrap();
            std::fs::rename(copy, path).unwrap();
        })
    }
}

fn request() -> CourseEvidenceRequest {
    CourseEvidenceRequest {
        request_id: Uuid::new_v4(),
        source_handle: Uuid::new_v4(),
        part_id: "private-Part-B".to_owned(),
        access_epoch: 1,
    }
}

#[tokio::test]
async fn positive_read_search_and_citation_preserve_original_utf8_bytes() {
    let course = Course::registered("# 비용\r\ntotal_cost = 42\n").await;
    let found = course.reader.search(&course.request, "비용").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, "비용");
    assert_eq!(found[0].reference.span, CourseByteSpan { start: 2, end: 8 });
    let opened = course.reader.dereference(&found[0].reference).await;
    assert_eq!(opened.as_ref(), Ok(&found[0]));
    assert_eq!(course.read(8, 10).await.as_deref(), Ok("\r\n"));
    assert_eq!(course.search("Total_cost").await, Ok(0));

    // Every operation asks before it reads and again before it answers.
    assert_eq!(course.access.checks.load(Ordering::SeqCst), 5);
    assert_eq!(course.access.fences.load(Ordering::SeqCst), 5);

    let debug = format!("{opened:?}");
    for private in ["비용", "private-Part-B", "private-course.md", "sha256"] {
        assert!(!debug.contains(private), "{private}");
    }
}

#[tokio::test]
async fn forged_part_request_revision_span_hash_and_reader_revision_are_rejected() {
    let course = Course::registered("한글 quoted").await;
    let genuine = course.cite("한글").await;
    type Forge = fn(&mut CourseEvidenceReference);
    let forgeries: [(Error, Forge); 14] = [
        (Error::EvidenceMismatch, |r| {
            r.request.part_id = "wrong-Part".into()
        }),
        (Error::EvidenceMismatch, |r| {
            r.request.request_id = Uuid::new_v4()
        }),
        (Error::AccessRevoked, |r| {
            r.request.source_handle = Uuid::new_v4()
        }),
        (Error::AccessRevoked, |r| r.request.access_epoch = 2),
        (Error::EvidenceMismatch, |r| r.source_sha256[0] ^= 1),
        (Error::EvidenceMismatch, |r| r.quote_sha256[0] ^= 1),
        (Error::EvidenceMismatch, |r| r.approval_id = Uuid::new_v4()),
        (Error::EvidenceMismatch, |r| {
            r.reader_revision = "other-reader".into()
        }),
        // Inside a character, past the end, empty, reversed, and far too long.
        (Error::EvidenceMismatch, |r| r.span.start = 1),
        (Error::EvidenceMismatch, |r| r.span.end = 5),
        (Error::EvidenceMismatch, |r| r.span.end = 1_000),
        (Error::LimitExceeded, |r| r.span.end = r.span.start),
        (Error::EvidenceMismatch, |r| {
            r.span = CourseByteSpan { start: 6, end: 3 }
        }),
        (Error::LimitExceeded, |r| r.span.end = usize::MAX),
    ];
    for (index, (expected, forge)) in forgeries.into_iter().enumerate() {
        let mut forged = genuine.clone();
        forge(&mut forged);
        assert_eq!(course.open(&forged).await, Err(expected), "forgery {index}");
    }
    assert_eq!(course.open(&genuine).await.as_deref(), Ok("한글"));
}

#[tokio::test]
async fn changed_bytes_and_an_identical_replacement_invalidate_old_evidence() {
    let course = Course::registered("same bytes").await;
    let citation = course.cite("same").await;
    std::fs::write(&course.path, "evil bytes").unwrap();
    assert_eq!(course.open(&citation).await, Err(Error::Stale));
    std::fs::write(&course.path, "same bytes").unwrap();
    assert_eq!(course.open(&citation).await.as_deref(), Ok("same"));
    course.exchange_file()();
    assert_eq!(course.open(&citation).await, Err(Error::Stale));
}

#[tokio::test]
async fn nothing_survives_deletion_revocation_clearing_or_registering_again() {
    let course = Course::registered("private text").await;
    let old = course.cite("private").await;
    assert_eq!(course.register().await, Err(Error::EvidenceMismatch));

    course.reader.revoke(course.request.source_handle);
    assert_eq!(course.open(&old).await, Err(Error::AccessRevoked));
    course.register().await.unwrap();
    assert_eq!(course.open(&old).await, Err(Error::EvidenceMismatch));

    let fresh = course.cite("private").await;
    std::fs::remove_file(&course.path).unwrap();
    assert_eq!(course.open(&fresh).await, Err(Error::Unavailable));
    course.reader.clear();
    assert_eq!(course.open(&fresh).await, Err(Error::AccessRevoked));
}

#[tokio::test]
async fn document_sizes_and_excerpts_are_limited_in_bytes() {
    let mut text = "x".repeat(MAX_COURSE_BYTES - 1);
    text.push('!');
    let course = Course::registered(&text).await;
    let end = MAX_COURSE_BYTES;
    assert_eq!(course.read(end - 1, end).await.as_deref(), Ok("!"));
    assert_eq!(
        course.read(end, end + 1).await,
        Err(Error::EvidenceMismatch)
    );
    let longest = course.read(0, MAX_COURSE_EXCERPT_BYTES).await;
    assert_eq!(longest.map(|text| text.len()), Ok(MAX_COURSE_EXCERPT_BYTES));
    assert_eq!(
        course.read(0, MAX_COURSE_EXCERPT_BYTES + 1).await,
        Err(Error::LimitExceeded)
    );

    text.push('!');
    let course = Course::new(&text);
    assert_eq!(course.register().await, Err(Error::LimitExceeded));
}

#[tokio::test]
async fn queries_and_their_results_are_limited() {
    let course = Course::registered("word ".repeat(MAX_COURSE_SEARCH_RESULTS)).await;
    assert_eq!(course.search("word").await, Ok(MAX_COURSE_SEARCH_RESULTS));
    let course = Course::registered("word ".repeat(MAX_COURSE_SEARCH_RESULTS + 1)).await;
    assert_eq!(course.search("word").await, Err(Error::LimitExceeded));

    let longest = "q".repeat(MAX_COURSE_QUERY_BYTES);
    assert_eq!(course.search(&longest).await, Ok(0));
    for refused in [String::new(), format!("{longest}q")] {
        assert_eq!(course.search(&refused).await, Err(Error::LimitExceeded));
    }
}

#[tokio::test]
async fn a_reader_holds_a_limited_number_of_documents() {
    let course = Course::registered("text").await;
    for _ in 1..MAX_COURSE_DOCUMENTS {
        course
            .reader
            .register(request(), course.path.clone())
            .await
            .unwrap();
    }
    let next = || course.reader.register(request(), course.path.clone());
    assert_eq!(next().await, Err(Error::LimitExceeded));
    course.reader.revoke(course.request.source_handle);
    assert_eq!(next().await, Ok(()));
}

#[tokio::test]
async fn unusable_requests_files_and_paths_are_not_registered() {
    let course = Course::new([0xff, 0xfe]);
    assert_eq!(course.register().await, Err(Error::UnsupportedFormat));
    for (path, expected) in [
        (PathBuf::from("private-course.md"), Error::DisallowedPath),
        (course.path.with_extension("pdf"), Error::UnsupportedFormat),
        (course.path.with_file_name("absent.md"), Error::Unavailable),
    ] {
        let registered = course.reader.register(course.request.clone(), path).await;
        assert_eq!(registered, Err(expected));
    }
    let mut invalid = course.request.clone();
    invalid.request_id = Uuid::nil();
    let checks = course.access.checks.load(Ordering::SeqCst);
    let registered = course.reader.register(invalid, course.path.clone()).await;
    assert_eq!(registered, Err(Error::InvalidRequest));
    assert_eq!(course.access.checks.load(Ordering::SeqCst), checks);
    assert_eq!(course.search("text").await, Err(Error::AccessRevoked));
}

/// The four ways to obtain something from the reader.
async fn attempt(course: &Course, operation: usize, citation: &CourseEvidenceReference) -> Outcome {
    match operation {
        0 => course
            .reader
            .register(request(), course.path.clone())
            .await
            .map(|()| String::new()),
        1 => course.read(0, 4).await,
        2 => course.search("text").await.map(|count| count.to_string()),
        _ => course.open(citation).await,
    }
}

type Outcome = Result<String, Error>;

#[tokio::test]
async fn access_lost_before_or_during_a_read_suppresses_every_result() {
    let course = Course::registered("text").await;
    let citation = course.cite("text").await;
    for (decision, expected) in [
        (CourseAccessDecision::Denied, Error::AccessDenied),
        (CourseAccessDecision::Unknown, Error::AccessUnknown),
        (
            CourseAccessDecision::Allowed { access_epoch: 2 },
            Error::AccessRevoked,
        ),
    ] {
        for (operation, allowed) in ["", "text", "1", "text"].into_iter().enumerate() {
            let fences = course.access.fences.load(Ordering::SeqCst);
            course.access.decide(decision);
            let refused = attempt(&course, operation, &citation).await;
            assert_eq!(refused, Err(expected), "before operation {operation}");
            assert_eq!(course.access.fences.load(Ordering::SeqCst), fences);

            // The first check still allows; the owner changes its mind while the file is read.
            course.access.decide(ALLOWED);
            let access = course.access.clone();
            *course.access.before_fence.lock().unwrap() =
                Some(Box::new(move || access.decide(decision)));
            let refused = attempt(&course, operation, &citation).await;
            assert_eq!(refused, Err(expected), "during operation {operation}");

            course.access.decide(ALLOWED);
            let result = attempt(&course, operation, &citation).await;
            assert_eq!(result.as_deref(), Ok(allowed), "operation {operation}");
        }
    }
}

#[tokio::test]
async fn a_source_revoked_during_a_read_suppresses_the_result() {
    for operation in 1..4 {
        let course = Course::registered("text").await;
        let citation = course.cite("text").await;
        let (reader, handle) = (course.reader.clone(), course.request.source_handle);
        *course.access.before_fence.lock().unwrap() = Some(Box::new(move || reader.revoke(handle)));
        let refused = attempt(&course, operation, &citation).await;
        assert_eq!(refused, Err(Error::AccessRevoked), "operation {operation}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_registered_again_during_a_read_is_not_the_one_that_was_read() {
    let course = Course::registered("text").await;
    let (reader, request, path) = (
        course.reader.clone(),
        course.request.clone(),
        course.path.clone(),
    );
    *course.access.before_fence.lock().unwrap() = Some(Box::new(move || {
        reader.revoke(request.source_handle);
        let registration = reader.register(request, path);
        let runtime = tokio::runtime::Handle::current();
        tokio::task::block_in_place(|| runtime.block_on(registration)).unwrap();
    }));
    assert_eq!(course.read(0, 4).await, Err(Error::Stale));
    assert_eq!(course.read(0, 4).await.as_deref(), Ok("text"));
}

#[tokio::test]
async fn a_revocation_during_registration_prevents_it() {
    for clear_all in [false, true] {
        for during_read in [false, true] {
            let course = Course::new("text");
            let reader = course.reader.clone();
            let revoke: Hook = Box::new(move || {
                if clear_all {
                    reader.clear();
                } else {
                    // Any revocation counts, also one of a source that is not registered yet.
                    reader.revoke(Uuid::new_v4());
                }
            });
            let hook = if during_read {
                &course.access.before_fence
            } else {
                &course.access.before_check
            };
            *hook.lock().unwrap() = Some(revoke);
            assert_eq!(course.register().await, Err(Error::AccessRevoked));
            assert_eq!(course.search("text").await, Err(Error::AccessRevoked));
            assert_eq!(course.register().await, Ok(()));
        }
    }
}

#[tokio::test]
async fn a_file_exchanged_or_deleted_during_the_access_check_is_noticed() {
    let course = Course::registered("text").await;
    *course.access.before_check.lock().unwrap() = Some(course.exchange_file());
    assert_eq!(course.read(0, 4).await, Err(Error::Stale));

    let course = Course::registered("text").await;
    let path = course.path.clone();
    *course.access.before_check.lock().unwrap() =
        Some(Box::new(move || std::fs::remove_file(path).unwrap()));
    assert_eq!(course.read(0, 4).await, Err(Error::Unavailable));
}

#[tokio::test]
async fn stalled_operations_end_at_the_deadline_and_never_exceed_the_limit() {
    assert_eq!(MAX_CONCURRENT_COURSE_READS, 2);
    let course = Course::registered("text").await;
    course.access.stalled.store(true, Ordering::SeqCst);
    // All three are polled in this order, so the first two hold every slot.
    let (first, second, third) = tokio::join!(
        course.read(0, 4),
        course.reader.register(request(), course.path.clone()),
        course.search("text"),
    );
    assert_eq!(first, Err(Error::DeadlineExceeded));
    assert_eq!(second, Err(Error::DeadlineExceeded));
    assert_eq!(third, Err(Error::LimitExceeded));

    course.access.stalled.store(false, Ordering::SeqCst);
    assert_eq!(course.read(0, 4).await.as_deref(), Ok("text"));
}

#[test]
fn a_read_that_outlives_its_caller_keeps_its_slot() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let course = Course::registered("text").await;
        let (release, released) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || released.recv());
        let (first, second) = tokio::join!(course.read(0, 4), course.read(0, 4));
        assert_eq!(first, Err(Error::DeadlineExceeded));
        assert_eq!(second, Err(Error::DeadlineExceeded));
        // Both callers are gone, but their reads are still queued behind the blocked thread.
        assert_eq!(course.read(0, 4).await, Err(Error::LimitExceeded));

        release.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert_eq!(course.read(0, 4).await.as_deref(), Ok("text"));
    });
}
