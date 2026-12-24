//! Shadow baseline and capture summary aggregation helpers.

use std::collections::{BTreeMap, HashSet};

use maekon_core::models::suggestion::{
    SuggestionShadowBaselineSummary, SuggestionShadowOpportunity, SuggestionShadowValidationError,
};
use maekon_core::models::suggestion_shadow_capture::{
    SuggestionShadowBatchError, SuggestionShadowCaptureBinding, SuggestionShadowCaptureReceipt,
    SuggestionShadowCaptureSummary,
};

/// Summarize complete caller-supplied opportunities without changing scoring or admission.
/// No runtime collector, provider/model effect, UI exposure, or GO evidence is supplied.
/// Unknown observations remain separate from observed rejection and explicit false labels.
pub fn summarize_shadow_baseline(
    opportunities: &[SuggestionShadowOpportunity],
) -> Result<SuggestionShadowBaselineSummary, SuggestionShadowValidationError> {
    SuggestionShadowOpportunity::validate_population(opportunities)?;
    let mut summary = SuggestionShadowBaselineSummary {
        rubric_revision: opportunities[0].rubric_revision.clone(),
        opportunity_count: opportunities.len(),
        ..Default::default()
    };
    for row in opportunities {
        let generated = row.generated_candidate_ids.len();
        summary.generated_count += generated;
        let admitted = row
            .baseline_admitted_candidate_ids
            .as_ref()
            .map(|ids| ids.iter().collect::<HashSet<_>>());
        match &admitted {
            Some(ids) => {
                summary.admitted_count += ids.len();
                summary.not_admitted_count += generated - ids.len();
            }
            None => summary.admission_unknown_count += generated,
        }
        let Some(labels) = &row.independent_usefulness else {
            summary.oracle_unknown_count += generated;
            continue;
        };
        summary.oracle_labelled_count += generated;
        for (id, useful) in labels {
            if *useful {
                summary.useful_count += 1;
                match &admitted {
                    Some(ids) if ids.contains(id) => summary.useful_admitted_count += 1,
                    Some(_) => summary.useful_not_admitted_count += 1,
                    None => summary.useful_admission_unknown_count += 1,
                }
            }
        }
    }
    Ok(summary)
}

/// Summarize every declared receipt after current-binding and population validation.
/// Subtotals cover observed original generation only; missing observations stay unknown.
/// Caller-supplied data does not prove actual population, oracle or billing authority,
/// consent, additional Jev costs, savings, exposure, adoption, or an experiment verdict.
pub fn summarize_shadow_capture(
    receipts: &[SuggestionShadowCaptureReceipt],
    expected: &BTreeMap<String, SuggestionShadowCaptureBinding>,
) -> Result<SuggestionShadowCaptureSummary, SuggestionShadowBatchError> {
    let population = SuggestionShadowCaptureReceipt::validated_population(receipts, expected)?;
    let mut summary = SuggestionShadowCaptureSummary {
        protocol_revision: receipts[0].binding().protocol_revision.clone(),
        baseline: summarize_shadow_baseline(&population)?,
        ..Default::default()
    };
    for receipt in receipts {
        let generation = receipt.generation();
        let usage = generation.usage.as_ref();
        summary.elapsed_ms.add_observation(generation.elapsed_ms)?;
        summary
            .input_tokens
            .add_observation(usage.map(|u| u.input_tokens))?;
        summary
            .output_tokens
            .add_observation(usage.map(|u| u.output_tokens))?;
        match &generation.paid_cost {
            Some(cost) => {
                let subtotal = summary
                    .paid_cost
                    .subtotals_minor
                    .entry(cost.currency.clone())
                    .or_default();
                *subtotal = subtotal
                    .checked_add(cost.amount_minor)
                    .ok_or(SuggestionShadowBatchError::ObservationOverflow)?;
                summary.paid_cost.observed_opportunities += 1;
            }
            None => summary.paid_cost.unknown_opportunities += 1,
        }
    }
    Ok(summary)
}
