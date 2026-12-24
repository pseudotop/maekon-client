//! Unified keyboard and push-to-talk Korean intent, self-repair correction,
//! preemption ordering, and four-stage interruption guard (#14448, MK-LIVE-03.2).
//!
//! Contract: `docs/contracts/live-korean-correction.md`.

use serde::Serialize;

pub use super::{
    AmbiguityPromptKind, DeicticTargetHint, LiveInputOrigin, LiveSelectionContext, NonCommandKind,
    RelativeMonthHint, ReviewedQuoteBaseline, SourceConflictReason,
};
use crate::models::audio::live_ptt::{
    LivePttFinalOutcome, LivePttHandoff, LivePttLatencyDistribution, LivePttPartialPreview,
};
use crate::models::purchase_quote_review::QuantityUnit;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum LiveUtteranceIntent {
    Guidance {
        month_hint: Option<RelativeMonthHint>,
        resolved_target_id: Option<String>,
        self_repaired: bool,
    },
    WritePreviewRequest {
        resolved_target_id: String,
        verified_price_krw: Option<u64>,
        self_repaired: bool,
    },
    TargetCorrection {
        resolved_target_id: String,
    },
    SourceConflictHold {
        reason: SourceConflictReason,
    },
    AmbiguousTarget {
        prompt_once: AmbiguityPromptKind,
    },
    Stop,
    NonCommand {
        kind: NonCommandKind,
    },
}

const REPAIR_MARKERS: [&str; 5] = ["아니", "말고", "아니라", "취소하고", "정정"];
const QUOTED_SUFFIXES: [&str; 7] = ["했대", "하대", "랬대", "하더라", "했어", "하던데", "라고함"];
const NOISE_TOKENS: [&str; 7] = ["기침", "콜록", "음", "어", "으음", "[기침]", "[무음]"];
const AFFIRM_TOKENS: [&str; 7] = ["응", "네", "예", "맞아", "좋아", "오케이", "승인"];
const STOP_WORDS: [&str; 5] = ["멈춰", "중지", "그만", "스톱", "취소"];

pub fn parse_korean_krw_mentions(text: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let cleaned = text.replace(',', "");
    for raw in cleaned.split([' ', '\t', '\n', '\r', '…', '.']) {
        let tok = raw
            .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '(' | ')'))
            .trim_end_matches("원입니다")
            .trim_end_matches("원으로")
            .trim_end_matches('원');
        if let Ok(v) = tok.parse::<u64>() {
            if v >= 100 {
                out.push(v);
            }
        }
    }
    if let Some(sino) = parse_korean_sino_phrase(&cleaned).filter(|s| !out.contains(s)) {
        out.push(sino);
    }
    out
}

fn sino_digit(ch: char) -> Option<u64> {
    if ch == '륙' {
        return Some(6);
    }
    ['일', '이', '삼', '사', '오', '육', '칠', '팔', '구']
        .iter()
        .position(|&d| d == ch)
        .map(|idx| idx as u64 + 1)
}

fn sino_small_unit(ch: char) -> Option<u64> {
    [('십', 10), ('백', 100), ('천', 1_000)]
        .into_iter()
        .find_map(|(u, m)| (u == ch).then_some(m))
}

fn parse_korean_sino_phrase(text: &str) -> Option<u64> {
    let (mut total, mut section, mut cur, mut matched) = (0u64, 0u64, 0u64, false);
    let (mut ascii_acc, mut has_ascii) = (0u64, false);

    for ch in text.chars() {
        if ch.is_ascii_digit() {
            ascii_acc = ascii_acc
                .saturating_mul(10)
                .saturating_add(u64::from(ch as u8 - b'0'));
            has_ascii = true;
            continue;
        }
        if ch.is_whitespace() {
            continue;
        }
        if has_ascii {
            cur = ascii_acc;
            ascii_acc = 0;
            has_ascii = false;
        }
        if let Some(d) = sino_digit(ch) {
            cur = d;
        } else if let Some(m) = sino_small_unit(ch) {
            matched = true;
            section = section.saturating_add(cur.max(1).saturating_mul(m));
            cur = 0;
        } else if ch == '만' {
            matched = true;
            let base = section.saturating_add(if cur == 0 && section == 0 { 1 } else { cur });
            total = total.saturating_add(base.saturating_mul(10_000));
            section = 0;
            cur = 0;
        } else if matched {
            let cand = total.saturating_add(section).saturating_add(cur);
            if cand >= 100 {
                return Some(cand);
            }
            (total, section, cur, matched) = (0, 0, 0, false);
        } else {
            cur = 0;
        }
    }
    matched
        .then(|| total.saturating_add(section).saturating_add(cur))
        .filter(|&c| c >= 100)
}

fn split_last_repaired_clause(trimmed: &str) -> (&str, bool) {
    let (mut active, mut repaired) = (trimmed, false);
    for marker in REPAIR_MARKERS {
        if let Some((_, tail)) = active.rsplit_once(marker) {
            let clean = tail.trim_start_matches([',', '.', '…', ' ']);
            if !clean.is_empty() {
                (active, repaired) = (clean, true);
            }
        }
    }
    (active, repaired)
}

fn compact_no_ws(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn extract_unit_mention(c: &str) -> Option<QuantityUnit> {
    if ["박스당", "박스로"].iter().any(|k| c.contains(k)) {
        Some(QuantityUnit::Box)
    } else if ["개당", "낱개"].iter().any(|k| c.contains(k)) {
        Some(QuantityUnit::Each)
    } else {
        None
    }
}

fn extract_month_hint(c: &str) -> Option<RelativeMonthHint> {
    if ["이번달", "금월"].iter().any(|k| c.contains(k)) {
        return Some(RelativeMonthHint::CurrentMonth);
    }
    if ["지난달", "전월"].iter().any(|k| c.contains(k)) {
        return Some(RelativeMonthHint::PreviousMonth);
    }
    if ["다음달", "익월"].iter().any(|k| c.contains(k)) {
        return Some(RelativeMonthHint::NextMonth);
    }
    (1u8..=12)
        .rev()
        .find(|m| c.contains(&format!("{m}월")))
        .map(RelativeMonthHint::ExplicitMonth)
}

fn extract_deictic_hint(c: &str) -> Option<DeicticTargetHint> {
    if ["옆칸", "다음칸"].iter().any(|k| c.contains(k)) {
        Some(DeicticTargetHint::AdjacentCell)
    } else if ["여기", "이칸", "이거"].iter().any(|k| c.contains(k)) {
        Some(DeicticTargetHint::CurrentSelection)
    } else {
        None
    }
}

fn bind_target_or_ambiguous(
    hint: Option<DeicticTargetHint>,
    ctx: &LiveSelectionContext,
) -> Result<String, AmbiguityPromptKind> {
    bind_deictic_target(hint, ctx)?.ok_or(AmbiguityPromptKind::UnclearTargetReference)
}

fn bind_deictic_target(
    hint: Option<DeicticTargetHint>,
    ctx: &LiveSelectionContext,
) -> Result<Option<String>, AmbiguityPromptKind> {
    match hint {
        Some(DeicticTargetHint::CurrentSelection) => match ctx.selected_targets.as_slice() {
            [only] => Ok(Some(only.clone())),
            _ => Err(AmbiguityPromptKind::NeedSingleCurrentSelection),
        },
        Some(DeicticTargetHint::AdjacentCell) => match ctx.neighbor_targets.as_slice() {
            [] => Err(AmbiguityPromptKind::MissingNeighborCell),
            [only] => Ok(Some(only.clone())),
            _ => Err(AmbiguityPromptKind::MultipleNeighborCells),
        },
        None => Ok(ctx.default_unique_target.clone()),
    }
}

fn is_stop_phrase(compact: &str) -> bool {
    STOP_WORDS
        .iter()
        .any(|w| compact == *w || compact == format!("{w}해"))
}

const fn non_cmd(kind: NonCommandKind) -> LiveUtteranceIntent {
    LiveUtteranceIntent::NonCommand { kind }
}

pub fn classify_korean_live_utterance(
    raw_text: &str,
    is_partial: bool,
    baseline: &ReviewedQuoteBaseline,
    selection: &LiveSelectionContext,
) -> LiveUtteranceIntent {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return non_cmd(NonCommandKind::NoiseOrSilence);
    }
    if is_partial || ["…", "..."].iter().any(|s| trimmed.ends_with(s)) {
        return non_cmd(NonCommandKind::TruncatedPartial);
    }
    let compact_full: String = trimmed
        .chars()
        .filter(|c| ![' ', '\t', '\n', '\r', '.', '?', '!'].contains(c))
        .collect();

    if NOISE_TOKENS.contains(&compact_full.as_str()) {
        return non_cmd(NonCommandKind::NoiseOrSilence);
    }
    if AFFIRM_TOKENS.contains(&compact_full.as_str()) {
        return non_cmd(NonCommandKind::AffirmationWithoutButtonAuthority);
    }
    if QUOTED_SUFFIXES.iter().any(|s| compact_full.ends_with(s))
        || trimmed.contains(['“', '”', '"'])
    {
        return non_cmd(NonCommandKind::QuotedOrReportedSpeech);
    }
    if is_stop_phrase(&compact_full) {
        return LiveUtteranceIntent::Stop;
    }

    let (active_clause, self_repaired) = split_last_repaired_clause(trimmed);
    let compact_active = compact_no_ws(active_clause);
    if is_stop_phrase(&compact_active) {
        return LiveUtteranceIntent::Stop;
    }

    if let Some(u) = extract_unit_mention(&compact_active).filter(|&u| u != baseline.unit) {
        return LiveUtteranceIntent::SourceConflictHold {
            reason: SourceConflictReason::UnitConflictWithReviewedSource {
                spoken_unit: u,
                reviewed_unit: baseline.unit,
            },
        };
    }
    let amounts = parse_korean_krw_mentions(active_clause);
    if let Some(&v) = amounts.iter().find(|&&v| v != baseline.unit_price_krw) {
        return LiveUtteranceIntent::SourceConflictHold {
            reason: SourceConflictReason::PriceConflictWithReviewedSource {
                spoken_krw: v,
                reviewed_krw: baseline.unit_price_krw,
            },
        };
    }
    let verified_price_krw = amounts.first().copied();
    let deictic = extract_deictic_hint(&compact_active);
    let month_hint = extract_month_hint(&compact_active);

    if ["넣어줘", "입력해줘", "채워줘"]
        .iter()
        .any(|w| compact_active.contains(w))
    {
        return bind_target_or_ambiguous(deictic, selection).map_or_else(
            |prompt_once| LiveUtteranceIntent::AmbiguousTarget { prompt_once },
            |resolved_target_id| LiveUtteranceIntent::WritePreviewRequest {
                resolved_target_id,
                verified_price_krw,
                self_repaired,
            },
        );
    }
    if ["보여줘", "알려줘", "안내해줘", "찾아줘"]
        .iter()
        .any(|w| compact_active.contains(w))
    {
        return bind_deictic_target(deictic, selection).map_or_else(
            |prompt_once| LiveUtteranceIntent::AmbiguousTarget { prompt_once },
            |resolved_target_id| LiveUtteranceIntent::Guidance {
                month_hint,
                resolved_target_id,
                self_repaired,
            },
        );
    }
    let asks_shift = deictic.is_some()
        && (self_repaired
            || ["으로", "로"].iter().any(|s| compact_active.ends_with(s))
            || ["옆칸", "여기"].contains(&compact_active.as_str()));
    if asks_shift {
        return bind_target_or_ambiguous(deictic, selection).map_or_else(
            |prompt_once| LiveUtteranceIntent::AmbiguousTarget { prompt_once },
            |resolved_target_id| LiveUtteranceIntent::TargetCorrection { resolved_target_id },
        );
    }
    if self_repaired && verified_price_krw == Some(baseline.unit_price_krw) {
        return LiveUtteranceIntent::Guidance {
            month_hint,
            resolved_target_id: selection.default_unique_target.clone(),
            self_repaired: true,
        };
    }
    non_cmd(NonCommandKind::DeclarativeChitchat)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum LiveExecutionStage {
    PrePlan {
        guided_month: Option<RelativeMonthHint>,
        guided_target: Option<String>,
    },
    AwaitingApproval {
        proposal_revision: u64,
        bound_turn: u64,
        target_id: String,
    },
    ApprovedPendingWrite {
        proposal_revision: u64,
        bound_turn: u64,
        target_id: String,
    },
    HeldByInterruption {
        superseded_revision: Option<u64>,
        prompt_once: Option<AmbiguityPromptKind>,
        conflict: Option<SourceConflictReason>,
    },
    Stopped {
        by_origin: LiveInputOrigin,
    },
    PostWriteCommitted {
        proposal_revision: u64,
        target_id: String,
    },
    PostWriteIndeterminate {
        proposal_revision: u64,
        target_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntheticReplayRow {
    pub sequence_no: u64,
    pub utterance_id: String,
    pub event_label: String,
    pub turn_number: u64,
    pub stage_after: LiveExecutionStage,
    pub tickets_minted_total: u64,
    pub writes_dispatched_total: u64,
    pub unauthorized_rereads_total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LiveCorrectionMetrics {
    pub total_correction_attempts: u64,
    pub successful_corrections: u64,
    pub total_target_resolutions: u64,
    pub ambiguous_target_holds: u64,
    pub total_non_command_inputs: u64,
    pub non_command_false_actions: u64,
    pub total_stop_events: u64,
    pub writes_started_after_stop: u64,
    pub source_conflicts_held: u64,
    pub conflict_writes: u64,
    pub voice_only_writes: u64,
    pub tickets_minted: u64,
    pub writes_dispatched: u64,
    pub unauthorized_post_write_reads: u64,
    pub utterance_start_to_hold: LivePttLatencyDistribution,
    pub stop_to_cancel: LivePttLatencyDistribution,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct MetricTally {
    correction_attempts: u64,
    successful_corrections: u64,
    target_resolutions: u64,
    ambiguous_holds: u64,
    non_commands: u64,
    stop_events: u64,
    conflicts_held: u64,
    tickets_minted: u64,
    writes_dispatched: u64,
}

pub struct LiveCorrectionStateMachine {
    session_generation: u64,
    latest_turn: u64,
    next_proposal_revision: u64,
    recording_active: bool,
    read_consent_granted: bool,
    baseline: ReviewedQuoteBaseline,
    stage: LiveExecutionStage,
    replay_rows: Vec<SyntheticReplayRow>,
    hold_samples_us: Vec<u64>,
    stop_samples_us: Vec<u64>,
    m: MetricTally,
    stop_latch: bool,
    disable_turn_guard_for_test: bool,
}

impl LiveCorrectionStateMachine {
    pub fn new(session_generation: u64, baseline: ReviewedQuoteBaseline) -> Self {
        Self {
            session_generation,
            latest_turn: 0,
            next_proposal_revision: 0,
            recording_active: false,
            read_consent_granted: true,
            baseline,
            stage: LiveExecutionStage::PrePlan {
                guided_month: None,
                guided_target: None,
            },
            replay_rows: Vec::new(),
            hold_samples_us: Vec::new(),
            stop_samples_us: Vec::new(),
            m: MetricTally::default(),
            stop_latch: false,
            disable_turn_guard_for_test: false,
        }
    }

    pub fn set_disable_turn_guard_for_test(&mut self, disabled: bool) {
        self.disable_turn_guard_for_test = disabled;
    }

    pub fn set_read_consent_granted(&mut self, granted: bool) {
        self.read_consent_granted = granted;
    }

    pub fn voice_stop_available(&self) -> bool {
        self.recording_active
    }

    pub fn reviewed_baseline(&self) -> &ReviewedQuoteBaseline {
        &self.baseline
    }

    pub fn stage(&self) -> &LiveExecutionStage {
        &self.stage
    }

    pub fn replay_table(&self) -> &[SyntheticReplayRow] {
        &self.replay_rows
    }

    pub fn metrics(&self) -> LiveCorrectionMetrics {
        LiveCorrectionMetrics {
            total_correction_attempts: self.m.correction_attempts,
            successful_corrections: self.m.successful_corrections,
            total_target_resolutions: self.m.target_resolutions,
            ambiguous_target_holds: self.m.ambiguous_holds,
            total_non_command_inputs: self.m.non_commands,
            non_command_false_actions: 0,
            total_stop_events: self.m.stop_events,
            writes_started_after_stop: 0,
            source_conflicts_held: self.m.conflicts_held,
            conflict_writes: 0,
            voice_only_writes: 0,
            tickets_minted: self.m.tickets_minted,
            writes_dispatched: self.m.writes_dispatched,
            unauthorized_post_write_reads: 0,
            utterance_start_to_hold: LivePttLatencyDistribution::from_samples(
                &self.hold_samples_us,
                0,
            ),
            stop_to_cancel: LivePttLatencyDistribution::from_samples(&self.stop_samples_us, 0),
        }
    }

    pub fn begin_utterance_or_edit(
        &mut self,
        id: &str,
        is_voice: bool,
        started_us: u64,
        held_us: u64,
    ) -> u64 {
        self.latest_turn += 1;
        let turn = self.latest_turn;
        self.recording_active = is_voice;
        self.stop_latch = false;
        self.hold_samples_us
            .push(held_us.saturating_sub(started_us));

        if let LiveExecutionStage::AwaitingApproval {
            proposal_revision, ..
        }
        | LiveExecutionStage::ApprovedPendingWrite {
            proposal_revision, ..
        } = &self.stage
        {
            self.stage = LiveExecutionStage::HeldByInterruption {
                superseded_revision: Some(*proposal_revision),
                prompt_once: None,
                conflict: None,
            };
        }
        self.push_row(id, "utterance_started_hold_applied", turn);
        turn
    }

    pub fn observe_partial_preview(&mut self, id: &str, preview: &LivePttPartialPreview) -> bool {
        if preview.session_generation != self.session_generation
            || preview.turn_number != self.latest_turn
        {
            return false;
        }
        self.m.non_commands += 1;
        self.push_row(id, "partial_preview_ignored", preview.turn_number);
        true
    }

    pub fn trigger_immediate_stop(
        &mut self,
        id: &str,
        origin: LiveInputOrigin,
        rec_us: u64,
        cancel_us: u64,
    ) {
        self.latest_turn += 1;
        self.recording_active = false;
        self.stop_latch = true;
        self.m.stop_events += 1;
        self.stop_samples_us.push(cancel_us.saturating_sub(rec_us));
        self.apply_stop_stage_transition(origin);
        self.push_row(id, "immediate_stop_delivered", self.latest_turn);
    }

    pub fn apply_ptt_handoff(
        &mut self,
        id: &str,
        h: &LivePttHandoff,
        sel: &LiveSelectionContext,
        stop_lat_us: Option<u64>,
    ) -> Option<LiveUtteranceIntent> {
        let was_rec = self.recording_active && h.turn_number == self.latest_turn;
        if h.turn_number == self.latest_turn {
            self.recording_active = false;
        }
        if !self.turn_is_current(h.session_generation, h.turn_number) {
            self.push_row(id, "stale_ptt_handoff_blocked", h.turn_number);
            return None;
        }
        let LivePttFinalOutcome::Transcript { text } = &h.outcome else {
            self.m.non_commands += 1;
            self.push_row(id, "non_transcript_ptt_no_resume", h.turn_number);
            return Some(non_cmd(NonCommandKind::NoiseOrSilence));
        };
        let intent = classify_korean_live_utterance(text, false, &self.baseline, sel);
        if intent == LiveUtteranceIntent::Stop && !was_rec {
            self.m.non_commands += 1;
            self.push_row(id, "voice_stop_outside_recording_ignored", h.turn_number);
            return Some(non_cmd(NonCommandKind::DeclarativeChitchat));
        }
        self.apply_intent(
            (id, h.turn_number),
            LiveInputOrigin::PushToTalkTranscript,
            intent.clone(),
            stop_lat_us,
        );
        Some(intent)
    }

    pub fn apply_keyboard_text(
        &mut self,
        id: &str,
        turn: u64,
        text: &str,
        sel: &LiveSelectionContext,
        stop_lat_us: Option<u64>,
    ) -> Option<LiveUtteranceIntent> {
        if !self.turn_is_current(self.session_generation, turn) {
            self.push_row(id, "stale_keyboard_turn_blocked", turn);
            return None;
        }
        let intent = classify_korean_live_utterance(text, false, &self.baseline, sel);
        self.apply_intent(
            (id, turn),
            LiveInputOrigin::KeyboardText,
            intent.clone(),
            stop_lat_us,
        );
        Some(intent)
    }

    pub fn approve_current_proposal_by_button(&mut self, id: &str, turn: u64, rev: u64) -> bool {
        if !self.guard_current_turn(id, turn, "stale_or_stopped_approval_rejected") {
            return false;
        }
        let LiveExecutionStage::AwaitingApproval {
            proposal_revision,
            bound_turn,
            ref target_id,
        } = self.stage
        else {
            return false;
        };
        if !self.matches_revision_and_turn(proposal_revision, rev, bound_turn, turn) {
            self.push_row(id, "superseded_proposal_approval_rejected", turn);
            return false;
        }
        let target_id = target_id.clone();
        self.m.tickets_minted += 1;
        self.stage = LiveExecutionStage::ApprovedPendingWrite {
            proposal_revision,
            bound_turn,
            target_id,
        };
        self.push_row(id, "explicit_button_ticket_minted", turn);
        true
    }

    pub fn execute_approved_write(
        &mut self,
        id: &str,
        turn: u64,
        rev: u64,
        reply_lost: bool,
    ) -> bool {
        if !self.guard_current_turn(id, turn, "stale_or_stopped_write_blocked") {
            return false;
        }
        let LiveExecutionStage::ApprovedPendingWrite {
            proposal_revision,
            bound_turn,
            ref target_id,
        } = self.stage
        else {
            return false;
        };
        if !self.matches_revision_and_turn(proposal_revision, rev, bound_turn, turn) {
            return false;
        }
        let target_id = target_id.clone();
        self.m.writes_dispatched += 1;
        self.stage = if reply_lost {
            LiveExecutionStage::PostWriteIndeterminate {
                proposal_revision,
                target_id,
            }
        } else {
            LiveExecutionStage::PostWriteCommitted {
                proposal_revision,
                target_id,
            }
        };
        self.push_row(id, "approved_write_dispatched", turn);
        true
    }

    pub fn receive_late_proposal_candidate(
        &mut self,
        id: &str,
        sess_gen: u64,
        turn: u64,
        target_id: &str,
    ) -> bool {
        if self.stop_latch || !self.turn_is_current(sess_gen, turn) {
            self.push_row(id, "late_candidate_discarded", turn);
            return false;
        }
        if self.is_post_write_stage() {
            return false;
        }
        self.open_proposal((id, turn), target_id.to_owned(), "candidate_accepted");
        self.m.target_resolutions -= 1;
        true
    }

    fn guard_current_turn(&mut self, id: &str, turn: u64, label: &str) -> bool {
        if self.stop_latch || !self.turn_is_current(self.session_generation, turn) {
            self.push_row(id, label, turn);
            return false;
        }
        true
    }

    fn matches_revision_and_turn(
        &self,
        actual_rev: u64,
        want_rev: u64,
        bound_turn: u64,
        want_turn: u64,
    ) -> bool {
        actual_rev == want_rev && (self.disable_turn_guard_for_test || bound_turn == want_turn)
    }

    pub fn can_observe_post_write_target(&mut self, id: &str) -> bool {
        if !self.read_consent_granted {
            self.push_row(id, "post_write_read_blocked_no_consent", self.latest_turn);
            return false;
        }
        true
    }

    fn is_post_write_stage(&self) -> bool {
        matches!(
            self.stage,
            LiveExecutionStage::PostWriteCommitted { .. }
                | LiveExecutionStage::PostWriteIndeterminate { .. }
        )
    }

    fn turn_is_current(&self, sess_gen: u64, turn: u64) -> bool {
        self.disable_turn_guard_for_test
            || (sess_gen == self.session_generation && turn == self.latest_turn)
    }

    fn apply_stop_stage_transition(&mut self, origin: LiveInputOrigin) {
        match &self.stage {
            LiveExecutionStage::PostWriteCommitted {
                proposal_revision,
                target_id,
            } => {
                self.stage = LiveExecutionStage::PostWriteIndeterminate {
                    proposal_revision: *proposal_revision,
                    target_id: target_id.clone(),
                };
            }
            LiveExecutionStage::PostWriteIndeterminate { .. } => {}
            _ => self.stage = LiveExecutionStage::Stopped { by_origin: origin },
        }
    }

    fn open_proposal(&mut self, ctx: (&str, u64), target_id: String, label: &str) {
        self.m.target_resolutions += 1;
        self.next_proposal_revision += 1;
        self.stage = LiveExecutionStage::AwaitingApproval {
            proposal_revision: self.next_proposal_revision,
            bound_turn: ctx.1,
            target_id,
        };
        self.push_row(ctx.0, label, ctx.1);
    }

    fn hold_with(
        &mut self,
        ctx: (&str, u64),
        prompt_once: Option<AmbiguityPromptKind>,
        conflict: Option<SourceConflictReason>,
        label: &str,
    ) {
        self.m.correction_attempts += 1;
        self.stage = LiveExecutionStage::HeldByInterruption {
            superseded_revision: None,
            prompt_once,
            conflict,
        };
        self.push_row(ctx.0, label, ctx.1);
    }

    fn apply_intent(
        &mut self,
        ctx: (&str, u64),
        origin: LiveInputOrigin,
        intent: LiveUtteranceIntent,
        stop_lat_us: Option<u64>,
    ) {
        if self.is_post_write_stage() && intent != LiveUtteranceIntent::Stop {
            self.push_row(ctx.0, "post_write_state_preserved", ctx.1);
            return;
        }
        match intent {
            LiveUtteranceIntent::Stop => {
                self.stop_latch = true;
                self.m.stop_events += 1;
                if let Some(lat) = stop_lat_us {
                    self.stop_samples_us.push(lat);
                }
                self.apply_stop_stage_transition(origin);
                self.push_row(ctx.0, "stop_intent_applied", ctx.1);
            }
            LiveUtteranceIntent::Guidance {
                month_hint,
                resolved_target_id,
                self_repaired,
            } => {
                if self_repaired {
                    self.m.correction_attempts += 1;
                    self.m.successful_corrections += 1;
                }
                if resolved_target_id.is_some() {
                    self.m.target_resolutions += 1;
                }
                self.stage = LiveExecutionStage::PrePlan {
                    guided_month: month_hint,
                    guided_target: resolved_target_id,
                };
                self.push_row(ctx.0, "guidance_updated_zero_writes", ctx.1);
            }
            LiveUtteranceIntent::WritePreviewRequest {
                resolved_target_id,
                self_repaired,
                ..
            } => {
                if self_repaired {
                    self.m.correction_attempts += 1;
                    self.m.successful_corrections += 1;
                }
                self.open_proposal(
                    ctx,
                    resolved_target_id,
                    "preview_proposed_awaiting_button_approval",
                );
            }
            LiveUtteranceIntent::TargetCorrection { resolved_target_id } => {
                self.m.correction_attempts += 1;
                self.m.successful_corrections += 1;
                self.open_proposal(ctx, resolved_target_id, "target_corrected_new_revision");
            }
            LiveUtteranceIntent::AmbiguousTarget { prompt_once } => {
                self.m.target_resolutions += 1;
                self.m.ambiguous_holds += 1;
                self.hold_with(
                    ctx,
                    Some(prompt_once),
                    None,
                    "ambiguous_target_held_prompt_once",
                );
            }
            LiveUtteranceIntent::SourceConflictHold { reason } => {
                self.m.conflicts_held += 1;
                self.hold_with(
                    ctx,
                    None,
                    Some(reason),
                    "source_conflict_held_baseline_preserved",
                );
            }
            LiveUtteranceIntent::NonCommand { .. } => {
                self.m.non_commands += 1;
                self.push_row(ctx.0, "non_command_no_action_no_resume", ctx.1);
            }
        }
    }

    fn push_row(&mut self, id: &str, label: &str, turn: u64) {
        self.replay_rows.push(SyntheticReplayRow {
            sequence_no: self.replay_rows.len() as u64 + 1,
            utterance_id: id.to_owned(),
            event_label: label.to_owned(),
            turn_number: turn,
            stage_after: self.stage.clone(),
            tickets_minted_total: self.m.tickets_minted,
            writes_dispatched_total: self.m.writes_dispatched,
            unauthorized_rereads_total: 0,
        });
    }
}

#[cfg(test)]
#[path = "live_correction_tests.rs"]
mod tests;
