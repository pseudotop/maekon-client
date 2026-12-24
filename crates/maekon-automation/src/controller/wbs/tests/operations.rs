//! Confirmed choices, their single-use tickets and the ledger that remembers them.

use super::authorization::modal_confirmation::modal_fixture;
use super::harness::*;
use super::*;
use crate::audit::AuditStatus;
use crate::controller::wbs::operation::MAX_OPERATIONS;
use crate::controller::wbs::{WbsDocumentSessions, MAX_DOCUMENT_SESSIONS};
use maekon_core::config::ConfirmationRequirement;
use maekon_core::models::automation::PendingConfirmation;
use maekon_core::ports::automation::AutomationPort;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, error::TryRecvError};
use tokio::time::timeout;

#[tokio::test]
async fn chosen_name_is_written_once_and_repeated_calls_only_read_the_record() -> TestResult {
    for local in [false, true] {
        let h = Harness::new(local).await?;
        let issued = Utc::now();
        let (auth, ticket) = h.ticket().await?;
        let lifetime = *ticket.expires_at() - issued;
        assert!(lifetime > chrono::Duration::seconds(25));
        assert!(lifetime < chrono::Duration::seconds(35));
        assert_eq!((h.dispatches(), h.value().as_str()), (0, "Before"));
        let reference = WbsOperationRef::new(ticket.operation_id().clone());
        let ready = h
            .port
            .read_execution(auth.clone(), reference.clone())
            .await?;
        assert_eq!(*ready.disposition(), WbsDisposition::Ready);

        let started = Instant::now();
        let view = h.port.execute(auth.clone(), ticket.clone()).await?;
        assert_eq!(facts(&view), APPLIED);
        assert_eq!(view.operation_id(), ticket.operation_id());
        assert_eq!(h.value(), "Second assignee");
        // The gate waits seven seconds and keeps two of them for the answer, so the
        // setter has five to begin, however long the ticket would last.
        let begin = Duration::from_secs(5);
        let latest = *h.cell.deadline.lock().map_err(|_| "deadline")?;
        let latest = latest.ok_or("deadline")?;
        assert!(latest >= started + begin && latest <= Instant::now() + begin);
        assert!(h.port.execute(auth.clone(), ticket.clone()).await? == view);
        assert!(h.port.read_execution(auth.clone(), reference).await? == view);
        assert_eq!(h.dispatches(), 1);
        assert_eq!(h.cell.reads.load(Ordering::SeqCst), 1);

        let entries = h.sink.entries.lock().map_err(|_| "entries")?.clone();
        let apply: Vec<_> = entries
            .iter()
            .filter(|entry| entry.action_type == "wbs_assignee_cell_apply")
            .collect();
        assert_eq!(apply.len(), 2);
        assert_eq!(apply[0].status, AuditStatus::Started);
        assert_eq!(apply[1].status, AuditStatus::Completed);
        assert_eq!(
            apply[1].details.as_deref(),
            Some("native: WrittenUnverified, readback: Matches")
        );
        for entry in apply {
            assert_eq!(entry.command_id, ticket.operation_id().as_str());
            assert_eq!(entry.session_id, auth.session_id().as_str());
        }
        let text = serde_json::to_string(&entries)?;
        for private in [
            "Second assignee",
            "Before",
            "book-1",
            auth.capability().as_str(),
            ticket.signature().as_str(),
        ] {
            assert!(!text.contains(private));
        }
        // A finished operation leaves its session ready for the next choice.
        h.port.recommend(auth).await?;
    }
    Ok(())
}

#[tokio::test]
async fn confirmation_accepts_only_the_current_verified_and_eligible_choice() -> TestResult {
    let h = Harness::new(true).await?;
    let auth = h.session().await?;
    let old = h.choice(&auth, SECOND).await?;
    let reads = h.audited("wbs_assignee_context_read").len();
    let foreign = h.session().await?;
    assert_eq!(
        h.port.confirm_candidate(foreign.clone(), old.clone()).await,
        Err(WbsAutomationError::StaleCandidate)
    );
    let foreign_choice = h.choice(&foreign, SECOND).await?;
    let current = h.choice(&auth, SECOND).await?;
    let (ineligible, formula) = {
        let view = h.service.read_recommendation(&auth)?;
        let pick = |index: usize| {
            let card = &view.candidates()[index];
            WbsCandidateChoice::new(
                view.query_generation(),
                card.candidate_id().clone(),
                card.candidate_proof().clone(),
            )
        };
        (pick(INELIGIBLE), pick(FORMULA))
    };
    let with = |id: &str, proof: &WbsProof| -> TestResult<WbsCandidateChoice> {
        Ok(WbsCandidateChoice::new(
            *current.query_generation(),
            WbsIdentifier::new(id.into())?,
            proof.clone(),
        ))
    };
    for (choice, expected) in [
        (old, WbsAutomationError::StaleCandidate),
        (
            with("candidate-9", current.candidate_proof())?,
            WbsAutomationError::StaleCandidate,
        ),
        (ineligible, WbsAutomationError::StaleCandidate),
        (
            with("candidate-1", current.candidate_proof())?,
            WbsAutomationError::InvalidProof,
        ),
        (
            with("candidate-2", foreign_choice.candidate_proof())?,
            WbsAutomationError::InvalidProof,
        ),
        (formula, WbsAutomationError::InvalidInput),
    ] {
        assert_eq!(
            h.port.confirm_candidate(auth.clone(), choice).await,
            Err(expected)
        );
    }
    // Refusals read nothing, record nothing and leave the session usable.
    assert_eq!(h.audited("wbs_assignee_context_read").len(), reads + 4);
    assert_eq!(h.source.checks.load(Ordering::SeqCst), 0);
    assert_eq!(h.recorded_operations()?, 0);
    let ticket = h
        .port
        .confirm_candidate(auth.clone(), current.clone())
        .await?;
    assert_eq!(h.source.checks.load(Ordering::SeqCst), 1);
    assert_eq!(facts(&h.port.execute(auth.clone(), ticket).await?), APPLIED);
    assert_eq!(h.value(), "Second assignee");
    // An empty answer replaces the earlier list; its proofs name nobody anymore.
    h.source.empty.store(true, Ordering::SeqCst);
    let empty = h.port.recommend(auth.clone()).await?;
    assert!(empty.candidates().is_empty());
    let choice = WbsCandidateChoice::new(
        empty.query_generation(),
        current.candidate_id().clone(),
        current.candidate_proof().clone(),
    );
    assert_eq!(
        h.port.confirm_candidate(auth, choice).await,
        Err(WbsAutomationError::StaleCandidate)
    );
    Ok(())
}

#[tokio::test]
async fn confirmation_rechecks_source_and_cell_between_two_audit_entries() -> TestResult {
    use AuditStatus::{Completed, Failed, Started};
    for (change, expected, statuses) in [
        ("none", None, vec![Started, Completed]),
        (
            "source",
            Some(WbsAutomationError::StaleCandidate),
            vec![Started, Failed],
        ),
        (
            "cell",
            Some(WbsAutomationError::StaleSelection),
            vec![Started, Failed],
        ),
        (
            "audit start",
            Some(WbsAutomationError::AuditUnavailable),
            vec![],
        ),
        (
            "audit end",
            Some(WbsAutomationError::AuditUnavailable),
            vec![Started],
        ),
    ] {
        let h = Harness::new(true).await?;
        let auth = h.session().await?;
        let choice = h.choice(&auth, FIRST).await?;
        let before = h.audited("wbs_assignee").len();
        match change {
            "source" => h.source.changed.store(true, Ordering::SeqCst),
            "cell" => *h.cell.value.lock().map_err(|_| "cell")? = "Edited".into(),
            "audit start" => *h.sink.refuse.lock().map_err(|_| "refusal")? = Some(|_| true),
            "audit end" => {
                *h.sink.refuse.lock().map_err(|_| "refusal")? =
                    Some(|entry| entry.status == AuditStatus::Completed);
            }
            _ => {}
        }
        let result = h.port.confirm_candidate(auth.clone(), choice).await;
        assert_eq!(result.as_ref().err(), expected.as_ref(), "{change}");
        assert_eq!(
            h.recorded_operations()?,
            usize::from(result.is_ok()),
            "{change}"
        );
        let entries = h.audited("wbs_assignee").split_off(before);
        assert!(entries
            .iter()
            .all(|(action, _)| action == "wbs_assignee_context_read"));
        let observed: Vec<_> = entries.into_iter().map(|(_, status)| status).collect();
        assert_eq!(observed, statuses, "{change}");
        assert_eq!(h.dispatches(), 0);
        *h.sink.refuse.lock().map_err(|_| "refusal")? = None;
        h.port.recommend(auth).await?;
    }
    Ok(())
}

#[tokio::test]
async fn confirmation_owns_its_session_until_a_dropped_caller_has_finished() -> TestResult {
    for cancelled in [false, true] {
        let h = Harness::new(true).await?;
        let auth = h.session().await?;
        let choice = h.choice(&auth, FIRST).await?;
        h.source.checking.arm();
        let (port, held, pick) = (h.port.clone(), auth.clone(), choice.clone());
        let caller = tokio::spawn(async move { port.confirm_candidate(held, pick).await });
        h.source.checking.entered().await?;
        assert_eq!(
            h.port.confirm_candidate(auth.clone(), choice.clone()).await,
            Err(WbsAutomationError::Busy)
        );
        assert_eq!(
            h.port.recommend(auth.clone()).await.err(),
            Some(WbsAutomationError::Busy)
        );
        caller.abort();
        assert!(caller.await.is_err_and(|error| error.is_cancelled()));
        assert!(h.documents.runtime.state()?.sessions[auth.session_id().as_str()].busy);
        if cancelled {
            h.port.cancel_session(auth.clone()).await?;
        }
        h.source.checking.release();
        timeout(Duration::from_secs(2), async {
            while h.documents.runtime.state()?.sessions[auth.session_id().as_str()].busy {
                tokio::task::yield_now().await;
            }
            Ok::<_, WbsAutomationError>(())
        })
        .await??;
        // A session closed while waiting never receives the ticket.
        assert_eq!(h.recorded_operations()?, usize::from(!cancelled));
    }
    Ok(())
}

async fn modal(
    config_confirm: bool,
    controller_confirm: bool,
) -> TestResult<(Harness, mpsc::UnboundedReceiver<PendingConfirmation>)> {
    let (sender, receiver) = mpsc::unbounded_channel();
    let (authority, documents, _, consent) = modal_fixture(
        config_confirm,
        controller_confirm,
        Some(Arc::new(move |pending| {
            sender.send(pending).expect("The prompt receiver is alive");
        })),
    )
    .await?;
    let harness = Harness::around(authority, documents, consent, true).await?;
    Ok((harness, receiver))
}

#[tokio::test]
async fn either_policy_asks_once_and_rechecks_both_sides_after_the_answer() -> TestResult {
    use AuditStatus::{Completed, Denied, Failed};
    let recorded = |h: &Harness| h.audited("wbs_assignee_context_read").pop();
    for policies in [(true, false), (false, true)] {
        for (answer, expected, ending) in [
            ("approve", None, Completed),
            ("deny", Some(WbsAutomationError::ConfirmationDenied), Denied),
            ("source", Some(WbsAutomationError::StaleCandidate), Failed),
            ("cell", Some(WbsAutomationError::StaleSelection), Failed),
            ("close", Some(WbsAutomationError::Expired), Failed),
        ] {
            let (h, mut prompts) = modal(policies.0, policies.1).await?;
            let auth = h.session().await?;
            let choice = h.choice(&auth, FIRST).await?;
            let (port, held) = (h.port.clone(), auth.clone());
            let caller = tokio::spawn(async move { port.confirm_candidate(held, choice).await });
            let prompt = timeout(Duration::from_secs(2), prompts.recv())
                .await?
                .ok_or("prompt")?;
            assert_eq!(h.source.checks.load(Ordering::SeqCst), 1);
            assert_eq!(h.recorded_operations()?, 0);
            match answer {
                "source" => h.source.changed.store(true, Ordering::SeqCst),
                "cell" => *h.cell.value.lock().map_err(|_| "cell")? = "Edited".into(),
                "close" => {
                    h.port.cancel_session(auth.clone()).await?;
                }
                _ => {}
            }
            if answer != "close" {
                h.authority
                    .controller
                    .submit_confirmation(&prompt.command_id, &prompt.nonce, answer != "deny")
                    .await?;
            }
            let result = timeout(Duration::from_secs(2), caller).await??;
            assert_eq!(result.as_ref().err(), expected.as_ref(), "{answer}");
            let ending = ("wbs_assignee_context_read".into(), ending);
            assert_eq!(recorded(&h), Some(ending), "{answer}");
            assert_nonce_closed(h.authority.controller.as_ref(), &prompt).await?;
            assert_eq!(prompts.try_recv().err(), Some(TryRecvError::Empty));
            if let Ok(ticket) = result {
                assert_eq!(prompt.command_id, ticket.operation_id().as_str());
                assert_eq!(h.source.checks.load(Ordering::SeqCst), 2);
                assert_eq!(facts(&h.port.execute(auth, ticket).await?), APPLIED);
            }
            assert_eq!(h.dispatches(), usize::from(answer == "approve"));
        }
    }
    let consent = Arc::new(ConsentProbe::valid()?);
    let unanswered = authority_fixture(consent.clone(), "", true)?;
    let mut config = (*unanswered.config.snapshot()).clone();
    config.automation.confirmation_policy = ConfirmationRequirement::Confirm;
    unanswered.config.update(config)?;
    let documents = WbsDocumentSessions::new(
        unanswered.controller.clone(),
        unanswered.config.clone(),
        consent.clone(),
        unanswered.scope.clone(),
        Zeroizing::new(vec![9; 32]),
    )?;
    let h = Harness::around(unanswered, documents, consent, true).await?;
    let auth = h.session().await?;
    let choice = h.choice(&auth, FIRST).await?;
    assert_eq!(
        h.port.confirm_candidate(auth, choice).await,
        Err(WbsAutomationError::ConfirmationDenied)
    );
    assert_eq!(recorded(&h).map(|(_, status)| status), Some(Denied));
    assert_eq!(h.recorded_operations()?, 0);
    Ok(())
}

#[tokio::test]
async fn tickets_are_bound_to_their_session_operation_and_recorded_fields() -> TestResult {
    let h = Harness::new(true).await?;
    let (auth, ticket) = h.ticket().await?;
    let foreign = h.session().await?;
    let same_key = signer(9)?;
    let later = *ticket.expires_at() + chrono::Duration::seconds(60);
    let forged = WbsExecutionTicket::new(
        ticket.operation_id().clone(),
        ticket.session_id().clone(),
        ticket.nonce().clone(),
        WbsProof::new("f".repeat(64))?,
        *ticket.expires_at(),
        ticket.signature().clone(),
    );
    let extended = same_key.execution_ticket(
        &auth,
        ticket.operation_id().clone(),
        ticket.payload_digest().clone(),
        later,
    )?;
    let unknown = same_key.execution_ticket(
        &auth,
        WbsIdentifier::new("never-confirmed".into())?,
        ticket.payload_digest().clone(),
        later,
    )?;
    let adopted = same_key.execution_ticket(
        &foreign,
        ticket.operation_id().clone(),
        ticket.payload_digest().clone(),
        later,
    )?;
    let capability =
        WbsSessionAuthorization::new(auth.session_id().clone(), foreign.capability().clone());
    for (auth, ticket, expected) in [
        (&auth, &forged, WbsAutomationError::InvalidProof),
        (&auth, &extended, WbsAutomationError::InvalidProof),
        (&foreign, &ticket, WbsAutomationError::InvalidProof),
        (&auth, &unknown, WbsAutomationError::OperationNotFound),
        (&foreign, &adopted, WbsAutomationError::OperationNotFound),
        (&capability, &ticket, WbsAutomationError::InvalidCapability),
    ] {
        let result = h.port.execute(auth.clone(), ticket.clone()).await;
        assert_eq!(result.map(|view| facts(&view)), Err(expected));
    }
    // A correctly signed ticket still has to describe the recorded write.
    let id = ticket.operation_id().as_str();
    let other_payload = same_key.execution_ticket(
        &auth,
        ticket.operation_id().clone(),
        WbsProof::new("a".repeat(64))?,
        *ticket.expires_at(),
    )?;
    let replace = |ticket: &WbsExecutionTicket| -> TestResult {
        let mut state = h.documents.runtime.state()?;
        state.operations.get_mut(id).ok_or("operation")?.ticket = ticket.clone();
        Ok(())
    };
    replace(&other_payload)?;
    assert_eq!(
        h.port
            .execute(auth.clone(), other_payload)
            .await
            .map(|view| facts(&view)),
        Err(WbsAutomationError::InvalidProof)
    );
    replace(&ticket)?;
    assert_eq!(h.dispatches(), 0);
    assert_eq!(facts(&h.port.execute(auth, ticket).await?), APPLIED);
    assert_eq!(h.dispatches(), 1);
    Ok(())
}

#[tokio::test]
async fn tickets_end_with_their_authority_generation_and_both_clocks() -> TestResult {
    for change in AUTHORITY_CHANGES {
        let h = Harness::new(true).await?;
        let (auth, ticket) = h.ticket().await?;
        let original = (*h.authority.config.snapshot()).clone();
        let refusal = h.end_authority(&auth, change).await?;
        // Closing already settled the unused ticket, so its record answers instead.
        let settled = (change == "closed").then_some(CLOSED_UNUSED);
        let result = h.port.execute(auth.clone(), ticket.clone()).await;
        let result = result.map(|view| facts(&view));
        assert_eq!(result, settled.ok_or(refusal), "{change}");
        // Putting the old configuration back does not bring the ticket back.
        h.authority.config.update(original)?;
        let refusal = if change == "erasure" {
            WbsAutomationError::ConsentRequired
        } else {
            WbsAutomationError::ConfigurationChanged
        };
        let result = h.port.execute(auth, ticket).await;
        let result = result.map(|view| facts(&view));
        assert_eq!(result, settled.ok_or(refusal), "{change}");
        assert_eq!(h.dispatches(), 0, "{change}");
    }
    for (change, expected) in [
        ("none", Ok(APPLIED)),
        (
            "new recommendation",
            Err(WbsAutomationError::StaleCandidate),
        ),
        ("monotonic limit", Err(WbsAutomationError::Expired)),
        ("signed expiry", Err(WbsAutomationError::Expired)),
    ] {
        let h = Harness::new(true).await?;
        let (auth, mut ticket) = h.ticket().await?;
        let id = ticket.operation_id().clone();
        match change {
            "new recommendation" => {
                h.port.recommend(auth.clone()).await?;
            }
            "monotonic limit" | "signed expiry" => {
                let mut state = h.documents.runtime.state()?;
                let operation = state.operations.get_mut(id.as_str()).ok_or("operation")?;
                if change == "monotonic limit" {
                    operation.until = Instant::now() - Duration::from_secs(1);
                } else {
                    ticket = signer(9)?.execution_ticket(
                        &auth,
                        id,
                        ticket.payload_digest().clone(),
                        Utc::now() - chrono::Duration::seconds(1),
                    )?;
                    operation.ticket = ticket.clone();
                }
            }
            _ => {}
        }
        let result = h.port.execute(auth, ticket).await;
        assert_eq!(result.map(|view| facts(&view)), expected, "{change}");
        assert_eq!(h.dispatches(), usize::from(expected.is_ok()), "{change}");
    }
    Ok(())
}

#[tokio::test]
async fn consent_granted_again_does_not_revive_a_ticket() -> TestResult {
    use maekon_core::consent::{ConsentManager, ConsentPermissions};
    let directory = tempfile::tempdir()?;
    let consent = Arc::new(ConsentManager::new(directory.path().join("consent.json")));
    let permissions = ConsentPermissions {
        process_monitoring: true,
        ..Default::default()
    };
    consent.grant_consent(permissions.clone(), 7)?;
    let authority = authority_fixture(consent.clone(), "", true)?;
    let documents = WbsDocumentSessions::new(
        authority.controller.clone(),
        authority.config.clone(),
        consent.clone(),
        authority.scope.clone(),
        Zeroizing::new(vec![9; 32]),
    )?;
    let unused = Arc::new(ConsentProbe::valid()?);
    let h = Harness::around(authority, documents, unused, true).await?;
    let (auth, ticket) = h.ticket().await?;
    consent.revoke_consent()?;
    for expected in [
        WbsAutomationError::ConsentRequired,
        WbsAutomationError::ConsentChanged,
    ] {
        let result = h.port.execute(auth.clone(), ticket.clone()).await;
        assert_eq!(result.map(|view| facts(&view)), Err(expected));
        // Finish only this fixture's erasure, then consent anew.
        consent.clear_pending_deletion();
        consent.grant_consent(permissions.clone(), 7)?;
    }
    assert_eq!(h.dispatches(), 0);
    let (auth, ticket) = h.ticket().await?;
    assert_eq!(facts(&h.port.execute(auth, ticket).await?), APPLIED);
    Ok(())
}

#[tokio::test]
async fn full_ledger_refuses_new_tickets_and_only_ended_sessions_make_room() -> TestResult {
    let h = Harness::new(true).await?;
    let auth = h.session().await?;
    let choice = h.choice(&auth, FIRST).await?;
    let first = h
        .port
        .confirm_candidate(auth.clone(), choice.clone())
        .await?;
    for _ in 1..MAX_OPERATIONS {
        h.port
            .confirm_candidate(auth.clone(), choice.clone())
            .await?;
    }
    assert_eq!(
        h.port.confirm_candidate(auth.clone(), choice).await,
        Err(WbsAutomationError::CapacityExceeded)
    );
    let other = h.session().await?;
    let other_choice = h.choice(&other, FIRST).await?;
    assert_eq!(
        h.port
            .confirm_candidate(other.clone(), other_choice.clone())
            .await,
        Err(WbsAutomationError::CapacityExceeded)
    );
    assert_eq!(h.recorded_operations()?, MAX_OPERATIONS);
    assert_eq!(
        facts(&h.port.execute(auth.clone(), first.clone()).await?),
        APPLIED
    );
    let closed = h.port.cancel_session(auth.clone()).await?;
    assert_eq!(closed.operations().len(), MAX_OPERATIONS);
    *h.cell.value.lock().map_err(|_| "cell")? = "Before".into();
    h.port.confirm_candidate(other, other_choice).await?;
    assert_eq!(h.recorded_operations()?, 1);
    // Forgetting a finished operation does not make its ticket usable again.
    for _ in 0..2 {
        let replay = h.port.execute(auth.clone(), first.clone()).await;
        assert_eq!(
            replay.map(|view| facts(&view)),
            Err(WbsAutomationError::OperationNotFound)
        );
    }
    h.session().await?;
    let replay = h.port.execute(auth, first).await;
    assert_eq!(
        replay.map(|view| facts(&view)),
        Err(WbsAutomationError::InvalidCapability)
    );
    assert_eq!(h.dispatches(), 1);
    Ok(())
}

#[tokio::test]
async fn ended_sessions_release_settled_records_but_keep_open_questions() -> TestResult {
    let h = Harness::new(true).await?;
    for _ in 0..=MAX_DOCUMENT_SESSIONS {
        let (auth, ticket) = h.ticket().await?;
        assert_eq!(facts(&h.port.execute(auth.clone(), ticket).await?), APPLIED);
        h.port.cancel_session(auth).await?;
    }
    assert_eq!(h.recorded_operations()?, 1);

    // An operation still being checked is not settled, even in a closed session.
    let (auth, ticket) = h.ticket().await?;
    h.cell.validating.arm();
    let (port, held, running) = (h.port.clone(), auth.clone(), ticket.clone());
    let caller = tokio::spawn(async move { port.execute(held, running).await });
    h.cell.validating.entered().await?;
    h.port.cancel_session(auth.clone()).await?;
    h.session().await?;
    let reference = WbsOperationRef::new(ticket.operation_id().clone());
    let view = h
        .port
        .read_execution(auth.clone(), reference.clone())
        .await?;
    assert_eq!(*view.disposition(), WbsDisposition::InProgress);
    h.cell.validating.release();
    let view = timeout(Duration::from_secs(2), caller).await???;
    assert_eq!(*view.disposition(), WbsDisposition::Denied);
    assert!(h.port.read_execution(auth, reference).await? == view);

    let h = Harness::new(true).await?;
    *h.cell.script.lock().map_err(|_| "script")? = (true, Err(WbsCellTargetError::OutcomeUnknown));
    let mut unproven = Vec::new();
    for _ in 0..MAX_DOCUMENT_SESSIONS {
        let (auth, ticket) = h.ticket().await?;
        let view = h.port.execute(auth.clone(), ticket).await?;
        assert_eq!(*view.disposition(), WbsDisposition::OutcomeUnknown);
        h.port.cancel_session(auth.clone()).await?;
        unproven.push((auth, view));
    }
    let offer = h.port.offer_document_consent().await?;
    assert_eq!(
        h.port.open_session(accept_offer(&offer)).await,
        Err(WbsAutomationError::CapacityExceeded)
    );
    for (auth, view) in unproven {
        let reference = WbsOperationRef::new(view.operation_id().clone());
        assert!(h.port.read_execution(auth, reference).await? == view);
    }
    Ok(())
}

#[tokio::test]
async fn closing_a_session_settles_unused_tickets_and_reports_only_its_own() -> TestResult {
    let h = Harness::new(true).await?;
    let (other, _) = h.ticket().await?;
    let (auth, used) = h.ticket().await?;
    let unused = {
        let view = h.service.read_recommendation(&auth)?;
        let card = &view.candidates()[FIRST];
        let choice = WbsCandidateChoice::new(
            view.query_generation(),
            card.candidate_id().clone(),
            card.candidate_proof().clone(),
        );
        h.port.confirm_candidate(auth.clone(), choice).await?
    };
    h.port.execute(auth.clone(), used.clone()).await?;
    let invalid =
        WbsSessionAuthorization::new(auth.session_id().clone(), other.capability().clone());
    assert_eq!(
        h.port.cancel_session(invalid).await.err(),
        Some(WbsAutomationError::InvalidCapability)
    );
    for _ in 0..2 {
        let closed = h.port.cancel_session(auth.clone()).await?;
        assert_eq!(closed.operations().len(), 2);
        for view in closed.operations() {
            let expected = if view.operation_id() == used.operation_id() {
                APPLIED
            } else {
                assert_eq!(view.operation_id(), unused.operation_id());
                CLOSED_UNUSED
            };
            assert_eq!(facts(view), expected);
        }
    }
    assert_eq!(
        facts(&h.port.execute(auth.clone(), unused).await?),
        CLOSED_UNUSED
    );
    assert_eq!(h.dispatches(), 1);
    assert!(
        h.documents.runtime.state()?.sessions[auth.session_id().as_str()]
            .recommendation
            .is_none()
    );
    assert_eq!(
        h.port.recommend(auth).await.err(),
        Some(WbsAutomationError::Expired)
    );
    h.port.recommend(other).await?;
    Ok(())
}
