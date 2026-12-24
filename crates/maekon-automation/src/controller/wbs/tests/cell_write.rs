//! The audited single write behind one consumed ticket: what may stop it, how each
//! native answer is reported, and what stays unknown.

use super::harness::*;
use super::*;
use crate::audit::{AuditLogger, AuditStatus};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Barrier;
use tokio::time::timeout;

const APPLY: &str = "wbs_assignee_cell_apply";
const READ: &str = "wbs_assignee_context_read";

const fn refused(audit: WbsAuditState) -> Facts {
    (
        WbsDisposition::Denied,
        WbsNativeOutcome::NotStarted,
        WbsReadbackState::NotRead,
        audit,
    )
}

const fn unknown(readback: WbsReadbackState, audit: WbsAuditState) -> Facts {
    (
        WbsDisposition::OutcomeUnknown,
        WbsNativeOutcome::OutcomeUnknown,
        readback,
        audit,
    )
}

/// Move the ticket's monotonic limit close enough to pass during the test.
fn shorten(h: &Harness, ticket: &WbsExecutionTicket) -> TestResult<Instant> {
    let until = Instant::now() + Duration::from_secs(1);
    let mut state = h.documents.runtime.state()?;
    let id = ticket.operation_id().as_str();
    state.operations.get_mut(id).ok_or("operation")?.until = until;
    Ok(until)
}

async fn in_progress(
    h: &Harness,
    auth: &WbsSessionAuthorization,
    ticket: &WbsExecutionTicket,
) -> TestResult {
    timeout(Duration::from_secs(2), async {
        while *h.read(auth, ticket).await?.disposition() != WbsDisposition::InProgress {
            tokio::task::yield_now().await;
        }
        Ok::<_, WbsAutomationError>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn native_answers_are_reported_as_they_are_and_never_retried() -> TestResult {
    use AuditStatus::{Completed, Denied, Failed, Timeout};
    use WbsCellTargetError as Refusal;
    use WbsCellWriteOutcome::{AlreadyAttempted, WrittenUnverified};
    use WbsDisposition as As;
    use WbsNativeOutcome as Native;
    use WbsReadbackState::{Matches, Mismatch, NotRead, Unavailable};
    let written = Native::WrittenUnverified;
    let lost = |readback| {
        (
            As::OutcomeUnknown,
            Native::OutcomeUnknown,
            readback,
            Timeout,
        )
    };
    let mut cases = vec![
        (
            (true, Ok(WrittenUnverified), Read::Value),
            (As::AppliedVerified, written, Matches, Completed),
        ),
        (
            (false, Ok(WrittenUnverified), Read::Value),
            (As::ReadbackMismatch, written, Mismatch, Failed),
        ),
        (
            (true, Ok(WrittenUnverified), Read::Fails),
            (As::ReadbackMismatch, written, Unavailable, Failed),
        ),
        (
            (true, Ok(WrittenUnverified), Read::OtherCell),
            (As::ReadbackMismatch, written, Unavailable, Failed),
        ),
        (
            (true, Ok(AlreadyAttempted), Read::Value),
            (
                As::AlreadyAttempted,
                Native::AlreadyAttempted,
                Matches,
                Timeout,
            ),
        ),
        (
            (false, Err(Refusal::CancelledBeforeStart), Read::Value),
            (
                As::CancelledBeforeStart,
                Native::CancelledBeforeStart,
                NotRead,
                Failed,
            ),
        ),
        (
            (true, Err(Refusal::OutcomeUnknown), Read::Value),
            lost(Matches),
        ),
        (
            (false, Err(Refusal::OutcomeUnknown), Read::Value),
            lost(Mismatch),
        ),
        (
            (true, Err(Refusal::Unavailable), Read::Fails),
            lost(Unavailable),
        ),
        (
            (true, Err(Refusal::ReadbackMismatch), Read::Value),
            lost(Matches),
        ),
    ];
    // The port allows these only when the setter did not change the cell.
    let rejected = [
        Refusal::Unsupported,
        Refusal::InvalidInput,
        Refusal::StaleTarget,
        Refusal::ReadOnly,
        Refusal::Protected,
        Refusal::UnsupportedSelection,
        Refusal::FormulaCell,
        Refusal::WriteFailed,
    ];
    cases.extend(rejected.map(|refusal| {
        (
            (false, Err(refusal), Read::Value),
            (As::Denied, Native::Rejected, NotRead, Denied),
        )
    }));
    for ((writes, answer, read), (disposition, native, readback, status)) in cases {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        *h.cell.script.lock().map_err(|_| "script")? = (writes, answer);
        *h.cell.read.lock().map_err(|_| "read")? = read;
        let view = h.port.execute(auth.clone(), ticket.clone()).await?;
        let completed = WbsAuditState::CompletionAccepted;
        assert_eq!(facts(&view), (disposition, native, readback, completed));
        assert_eq!(h.cell.reads.load(Ordering::SeqCst), {
            usize::from(readback != NotRead)
        });
        let unproven = status == Timeout;
        let ending = if unproven {
            "wbs_assignee_cell_apply_outcome_unknown"
        } else {
            APPLY
        };
        assert_eq!(
            h.audited(APPLY),
            [
                (APPLY.to_string(), AuditStatus::Started),
                (ending.to_string(), status)
            ]
        );
        assert_eq!(
            h.last_details(),
            Some(format!("native: {native:?}, readback: {readback:?}"))
        );
        // The ticket is spent whatever the answer was.
        assert!(h.port.execute(auth.clone(), ticket).await? == view);
        assert_eq!(h.dispatches(), 1);
        let next = h.port.recommend(auth).await.err();
        assert_eq!(next, unproven.then_some(WbsAutomationError::Busy));
    }
    Ok(())
}

#[tokio::test]
async fn nothing_is_written_without_an_accepted_audit_start() -> TestResult {
    for missing in ["sink", "acceptance"] {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        let logger = h.authority.controller.audit_logger.clone();
        if missing == "sink" {
            *logger.write().await = AuditLogger::new(1024, 16);
        } else {
            *h.sink.refuse.lock().map_err(|_| "refusal")? =
                Some(|entry| entry.status == AuditStatus::Started);
        }
        let checks = h.source.checks.load(Ordering::SeqCst);
        let view = h.port.execute(auth.clone(), ticket.clone()).await?;
        let expected = refused(WbsAuditState::NotStarted);
        assert_eq!(facts(&view), expected, "{missing}");
        assert!(h.audited(APPLY).is_empty());
        assert_eq!(h.source.checks.load(Ordering::SeqCst), checks);
        // A working audit does not bring the consumed ticket back.
        *h.sink.refuse.lock().map_err(|_| "refusal")? = None;
        *logger.write().await = AuditLogger::new(1024, 16).with_persistence(h.sink.clone());
        assert!(h.port.execute(auth.clone(), ticket).await? == view);
        assert_eq!((h.dispatches(), h.value().as_str()), (0, "Before"));
        h.port.recommend(auth).await?;
    }
    Ok(())
}

#[tokio::test]
async fn lost_completion_entry_keeps_the_native_facts_but_is_not_a_success() -> TestResult {
    let rejected = WbsAuditState::CompletionRejected;
    for (missing, answer, native) in [
        (
            "acceptance",
            Ok(WbsCellWriteOutcome::WrittenUnverified),
            WbsNativeOutcome::WrittenUnverified,
        ),
        (
            "sink",
            Ok(WbsCellWriteOutcome::WrittenUnverified),
            WbsNativeOutcome::WrittenUnverified,
        ),
        (
            "acceptance",
            Err(WbsCellTargetError::OutcomeUnknown),
            WbsNativeOutcome::OutcomeUnknown,
        ),
    ] {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        *h.cell.script.lock().map_err(|_| "script")? = (true, answer);
        h.cell.applying.arm();
        let running = h.start(&auth, &ticket);
        h.cell.applying.entered().await?;
        if missing == "sink" {
            let logger = &h.authority.controller.audit_logger;
            *logger.write().await = AuditLogger::new(1024, 16);
        } else {
            *h.sink.refuse.lock().map_err(|_| "refusal")? = Some(|_| true);
        }
        h.cell.applying.release();
        let view = timeout(Duration::from_secs(2), running).await???;
        let expected = (
            WbsDisposition::AuditCompletionFailed,
            native,
            WbsReadbackState::Matches,
            rejected,
        );
        assert_eq!(facts(&view), expected, "{missing}");
        assert_eq!(h.audited(APPLY), [(APPLY.into(), AuditStatus::Started)]);
        *h.sink.refuse.lock().map_err(|_| "refusal")? = None;
        assert!(h.port.execute(auth.clone(), ticket).await? == view);
        assert_eq!(h.dispatches(), 1);
        // Only the native fact decides whether the session may go on.
        let next = h.service.read_recommendation(&auth)?;
        let card = &next.candidates()[FIRST];
        let choice = WbsCandidateChoice::new(
            next.query_generation(),
            card.candidate_id().clone(),
            card.candidate_proof().clone(),
        );
        let logger = &h.authority.controller.audit_logger;
        *logger.write().await = AuditLogger::new(1024, 16).with_persistence(h.sink.clone());
        let expected = if native == WbsNativeOutcome::OutcomeUnknown {
            WbsAutomationError::Busy
        } else {
            WbsAutomationError::StaleSelection
        };
        let result = h.port.confirm_candidate(auth, choice).await;
        assert_eq!(result.err(), Some(expected));
    }
    Ok(())
}

#[tokio::test]
async fn changes_after_the_audit_start_stop_the_write_before_dispatch() -> TestResult {
    let others = ["none", "source", "cell", "ticket time"];
    for change in others.into_iter().chain(AUTHORITY_CHANGES) {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        let audit = h.authority.controller.audit_logger.clone();
        let held = audit.write().await;
        let until = if change == "ticket time" {
            shorten(&h, &ticket)?
        } else {
            Instant::now()
        };
        let checks = h.source.checks.load(Ordering::SeqCst);
        let running = h.start(&auth, &ticket);
        in_progress(&h, &auth, &ticket).await?;
        match change {
            "source" => h.source.changed.store(true, Ordering::SeqCst),
            "cell" => *h.cell.value.lock().map_err(|_| "cell")? = "Edited".into(),
            "none" | "ticket time" => {}
            _ => {
                h.end_authority(&auth, change).await?;
            }
        }
        tokio::time::sleep_until((until + Duration::from_millis(50)).into()).await;
        drop(held);
        let view = timeout(Duration::from_secs(2), running).await???;
        let expected = if change == "none" {
            APPLIED
        } else {
            refused(WbsAuditState::CompletionAccepted)
        };
        assert_eq!(facts(&view), expected, "{change}");
        assert_eq!(h.dispatches(), usize::from(change == "none"), "{change}");
        let (ending, details) = if change == "none" {
            (
                AuditStatus::Completed,
                "native: WrittenUnverified, readback: Matches",
            )
        } else {
            (AuditStatus::Denied, "native: NotStarted, readback: NotRead")
        };
        let entries = [(APPLY.into(), AuditStatus::Started), (APPLY.into(), ending)];
        assert_eq!(h.audited(APPLY), entries, "{change}");
        assert_eq!(h.last_details().as_deref(), Some(details), "{change}");
        // Neither side is asked once the session or the ticket has ended.
        let asked = matches!(change, "none" | "source" | "cell");
        assert_eq!(
            h.source.checks.load(Ordering::SeqCst) - checks,
            usize::from(asked),
            "{change}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn ticket_time_limits_the_start_of_the_setter_not_the_wait_for_its_answer() -> TestResult {
    let late_check = async {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        h.cell.validating.arm();
        let until = shorten(&h, &ticket)?;
        let view = h.port.execute(auth, ticket).await?;
        assert_eq!(facts(&view), refused(WbsAuditState::CompletionAccepted));
        assert!(Instant::now() >= until);
        assert_eq!(h.dispatches(), 0);
        TestResult::Ok(())
    };
    let late_answer = async {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        h.cell.applying.arm();
        let until = shorten(&h, &ticket)?;
        let running = h.start(&auth, &ticket);
        h.cell.applying.entered().await?;
        assert_eq!(
            *h.cell.deadline.lock().map_err(|_| "deadline")?,
            Some(until)
        );
        tokio::time::sleep_until((until + Duration::from_millis(50)).into()).await;
        h.cell.applying.release();
        let view = timeout(Duration::from_secs(2), running).await???;
        assert_eq!(facts(&view), APPLIED);
        TestResult::Ok(())
    };
    tokio::try_join!(late_check, late_answer)?;
    Ok(())
}

async fn stalled(wait: &str, expected: Facts) -> TestResult {
    let h = Harness::new(true).await?;
    let (auth, ticket) = h.ticket().await?;
    let audit = h.authority.controller.audit_logger.clone();
    let mut held = None;
    match wait {
        "audit" => held = Some(audit.write().await),
        "source" => h.source.checking.arm(),
        "cell" => h.cell.validating.arm(),
        "setter" => h.cell.applying.arm(),
        _ => h.cell.reading.arm(),
    }
    let started = Instant::now();
    let view = h.port.execute(auth, ticket).await?;
    let elapsed = started.elapsed();
    drop(held);
    assert_eq!(facts(&view), expected, "{wait}");
    assert!(elapsed >= Duration::from_secs(7), "{wait}");
    assert!(elapsed < Duration::from_secs(14), "{wait}");
    let dispatched = usize::from(matches!(wait, "setter" | "readback"));
    assert_eq!(h.dispatches(), dispatched, "{wait}");
    if wait == "setter" {
        // A write still queued in the adapter has been too late for two seconds.
        let latest = h.cell.deadline.lock().map_err(|_| "deadline")?;
        let latest = latest.ok_or("deadline")?;
        assert!(latest + Duration::from_secs(2) <= started + elapsed);
    }
    Ok(())
}

#[tokio::test]
async fn every_wait_ends_after_seven_seconds_without_claiming_a_success() -> TestResult {
    let accepted = WbsAuditState::CompletionAccepted;
    let unread = (
        WbsDisposition::ReadbackMismatch,
        WbsNativeOutcome::WrittenUnverified,
        WbsReadbackState::Unavailable,
        accepted,
    );
    tokio::try_join!(
        stalled("audit", refused(WbsAuditState::NotStarted)),
        stalled("source", refused(accepted)),
        stalled("cell", refused(accepted)),
        stalled("setter", unknown(WbsReadbackState::Matches, accepted)),
        stalled("readback", unread),
    )?;
    Ok(())
}

#[tokio::test]
async fn losing_the_session_during_a_write_is_unknown_and_stays_readable() -> TestResult {
    for change in AUTHORITY_CHANGES {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        h.cell.applying.arm();
        let running = h.start(&auth, &ticket);
        h.cell.applying.entered().await?;
        h.end_authority(&auth, change).await?;
        let view = h.read(&auth, &ticket).await?;
        assert_eq!(*view.disposition(), WbsDisposition::InProgress);
        let view = timeout(Duration::from_secs(2), running).await???;
        let expected = unknown(WbsReadbackState::NotRead, WbsAuditState::CompletionAccepted);
        assert_eq!(facts(&view), expected, "{change}");
        // The cell did change, which is exactly why nothing may claim otherwise.
        assert_eq!(h.value(), "Second assignee");
        assert!(h.read(&auth, &ticket).await? == view);
        assert!(h.port.execute(auth.clone(), ticket).await? == view);
        assert_eq!(h.dispatches(), 1);
        assert_eq!(h.cell.reads.load(Ordering::SeqCst), 0);
        let closed = h.port.cancel_session(auth).await?;
        assert!(closed.operations() == [view]);
    }
    Ok(())
}

#[tokio::test]
async fn losing_the_session_around_the_readback_never_confirms_the_write() -> TestResult {
    for (moment, readback, reads) in [
        ("answer", WbsReadbackState::NotRead, 0),
        ("readback", WbsReadbackState::Unavailable, 1),
    ] {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        let hold = if moment == "answer" {
            &h.cell.applying
        } else {
            &h.cell.reading
        };
        hold.arm();
        let running = h.start(&auth, &ticket);
        hold.entered().await?;
        h.port.cancel_session(auth.clone()).await?;
        hold.release();
        let view = timeout(Duration::from_secs(2), running).await???;
        let expected = (
            WbsDisposition::ReadbackMismatch,
            WbsNativeOutcome::WrittenUnverified,
            readback,
            WbsAuditState::CompletionAccepted,
        );
        assert_eq!(facts(&view), expected, "{moment}");
        assert_eq!(h.cell.reads.load(Ordering::SeqCst), reads, "{moment}");
        assert_eq!(h.value(), "Second assignee");
    }
    Ok(())
}

#[tokio::test]
async fn write_finishes_and_is_recorded_after_its_caller_went_away() -> TestResult {
    let h = Harness::new(true).await?;
    let (auth, ticket) = h.ticket().await?;
    h.cell.applying.arm();
    let running = h.start(&auth, &ticket);
    h.cell.applying.entered().await?;
    let repeated = h.port.execute(auth.clone(), ticket.clone()).await?;
    assert_eq!(*repeated.disposition(), WbsDisposition::InProgress);
    assert_eq!(
        h.port.recommend(auth.clone()).await.err(),
        Some(WbsAutomationError::Busy)
    );
    running.abort();
    assert!(running.await.is_err_and(|error| error.is_cancelled()));
    h.cell.applying.release();
    let view = timeout(Duration::from_secs(2), async {
        loop {
            let view = h.read(&auth, &ticket).await?;
            if *view.disposition() != WbsDisposition::InProgress {
                return Ok::<_, WbsAutomationError>(view);
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;
    assert_eq!(facts(&view), APPLIED);
    assert_eq!(h.dispatches(), 1);
    assert_eq!(
        h.audited(APPLY),
        [
            (APPLY.into(), AuditStatus::Started),
            (APPLY.into(), AuditStatus::Completed)
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_calls_with_one_ticket_dispatch_a_single_write() -> TestResult {
    let h = Harness::new(true).await?;
    let (auth, ticket) = h.ticket().await?;
    let barrier = Arc::new(Barrier::new(9));
    let calls: Vec<_> = (0..8)
        .map(|_| {
            let (port, barrier) = (h.port.clone(), barrier.clone());
            let (auth, ticket) = (auth.clone(), ticket.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                port.execute(auth, ticket).await
            })
        })
        .collect();
    barrier.wait().await;
    let mut finished = 0;
    for call in calls {
        let view = timeout(Duration::from_secs(2), call).await???;
        if *view.disposition() != WbsDisposition::InProgress {
            assert_eq!(facts(&view), APPLIED);
            finished += 1;
        }
    }
    assert!(finished >= 1);
    assert_eq!(h.dispatches(), 1);
    assert_eq!(h.cell.reads.load(Ordering::SeqCst), 1);
    assert_eq!(h.audited(APPLY).len(), 2);
    assert_eq!(facts(&h.read(&auth, &ticket).await?), APPLIED);
    Ok(())
}

#[tokio::test]
async fn stopped_worker_leaves_an_unknown_outcome_and_a_blocked_session() -> TestResult {
    let h = Harness::new(true).await?;
    let auth = h.session().await?;
    let choice = h.choice(&auth, SECOND).await?;
    let ticket = h
        .port
        .confirm_candidate(auth.clone(), choice.clone())
        .await?;
    let spare = h
        .port
        .confirm_candidate(auth.clone(), choice.clone())
        .await?;
    h.cell.panics.store(true, Ordering::SeqCst);
    let view = h.port.execute(auth.clone(), ticket.clone()).await?;
    let lost = WbsAuditState::CompletionRejected;
    assert_eq!(facts(&view), unknown(WbsReadbackState::Unavailable, lost));
    assert_eq!(h.audited(APPLY), [(APPLY.into(), AuditStatus::Started)]);
    h.cell.panics.store(false, Ordering::SeqCst);
    assert!(h.port.execute(auth.clone(), ticket.clone()).await? == view);
    let busy = Some(WbsAutomationError::Busy);
    assert_eq!(h.port.recommend(auth.clone()).await.err(), busy);
    let again = h.port.confirm_candidate(auth.clone(), choice).await;
    assert_eq!(again.err(), busy);
    let other = h.port.execute(auth.clone(), spare).await;
    assert_eq!(
        other.map(|view| facts(&view)),
        Err(WbsAutomationError::Busy)
    );
    assert_eq!(h.dispatches(), 1);
    let view = h.read(&auth, &ticket).await?;
    assert_eq!(facts(&view), unknown(WbsReadbackState::Mismatch, lost));
    // Only a new session with a new choice may write again.
    h.port.cancel_session(auth).await?;
    let (fresh, ticket) = h.ticket().await?;
    assert_eq!(facts(&h.port.execute(fresh, ticket).await?), APPLIED);
    Ok(())
}

#[tokio::test]
async fn looking_again_updates_only_the_readback_of_an_unproven_write() -> TestResult {
    let h = Harness::new(true).await?;
    let accepted = WbsAuditState::CompletionAccepted;
    let (auth, ticket) = h.ticket().await?;
    *h.cell.script.lock().map_err(|_| "script")? = (true, Err(WbsCellTargetError::OutcomeUnknown));
    *h.cell.read.lock().map_err(|_| "read")? = Read::Fails;
    let view = h.port.execute(auth.clone(), ticket.clone()).await?;
    let unavailable = unknown(WbsReadbackState::Unavailable, accepted);
    assert_eq!(facts(&view), unavailable);
    let set = |read, value: &str| -> TestResult {
        *h.cell.read.lock().map_err(|_| "read")? = read;
        *h.cell.value.lock().map_err(|_| "cell")? = value.into();
        Ok(())
    };
    for (read, value, readback, ending) in [
        (
            Read::Fails,
            "Second assignee",
            WbsReadbackState::Unavailable,
            AuditStatus::Failed,
        ),
        (
            Read::Value,
            "Second assignee",
            WbsReadbackState::Matches,
            AuditStatus::Completed,
        ),
        (
            Read::Value,
            "Someone else",
            WbsReadbackState::Mismatch,
            AuditStatus::Completed,
        ),
    ] {
        set(read, value)?;
        let audited = h.audited(READ).len();
        let view = h.read(&auth, &ticket).await?;
        assert_eq!(facts(&view), unknown(readback, accepted));
        assert_eq!(
            h.audited(READ).split_off(audited),
            [(READ.into(), AuditStatus::Started), (READ.into(), ending)]
        );
        assert!(h.port.execute(auth.clone(), ticket.clone()).await? == view);
    }
    let recorded = unknown(WbsReadbackState::Mismatch, accepted);
    set(Read::Value, "Second assignee")?;

    // A look that cannot be audited does not happen, or is not recorded.
    let reads = h.cell.reads.load(Ordering::SeqCst);
    for (refuse, extra) in [
        ((|entry| entry.status == AuditStatus::Started) as Refuse, 0),
        (|entry| entry.status == AuditStatus::Completed, 1),
    ] {
        *h.sink.refuse.lock().map_err(|_| "refusal")? = Some(refuse);
        assert_eq!(
            h.read(&auth, &ticket).await.map(|view| facts(&view)),
            Err(WbsAutomationError::AuditUnavailable)
        );
        assert_eq!(h.cell.reads.load(Ordering::SeqCst), reads + extra);
        let view = h.port.execute(auth.clone(), ticket.clone()).await?;
        assert_eq!(facts(&view), recorded);
    }
    *h.sink.refuse.lock().map_err(|_| "refusal")? = None;

    // A second look waits for nobody and starts nothing while one is running.
    h.cell.reading.arm();
    let (port, held) = (h.port.clone(), auth.clone());
    let operation = WbsOperationRef::new(ticket.operation_id().clone());
    let running = tokio::spawn(async move { port.read_execution(held, operation).await });
    h.cell.reading.entered().await?;
    assert_eq!(facts(&h.read(&auth, &ticket).await?), recorded);
    assert_eq!(h.cell.reads.load(Ordering::SeqCst), reads + 2);
    h.cell.reading.release();
    let view = timeout(Duration::from_secs(2), running).await???;
    assert_eq!(facts(&view), unknown(WbsReadbackState::Matches, accepted));

    let foreign = h.session().await?;
    let missing = Err(WbsAutomationError::OperationNotFound);
    let result = h.read(&foreign, &ticket).await;
    assert_eq!(result.map(|view| facts(&view)), missing);
    let other = WbsOperationRef::new(WbsIdentifier::new("never-confirmed".into())?);
    let result = h.port.read_execution(auth.clone(), other).await;
    assert_eq!(result.map(|view| facts(&view)), missing);

    // Without authority the record stays readable but the cell is left alone.
    let reads = h.cell.reads.load(Ordering::SeqCst);
    h.consent.deletion.store(true, Ordering::SeqCst);
    assert!(h.read(&auth, &ticket).await? == view);
    assert_eq!(h.cell.reads.load(Ordering::SeqCst), reads);
    assert_eq!(h.dispatches(), 1);
    Ok(())
}
