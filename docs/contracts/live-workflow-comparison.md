[English](./live-workflow-comparison.md) | [한국어](./live-workflow-comparison.ko.md)

# Comparative Workflow Evaluation & Initiative Scope Decision Contract (`MK-LIVE-03.3`, `#14449`)

Defines the reproducible evaluation protocol, independent ground-truth oracle, closed-denominator accounting, and expansion/halt decision rules comparing manual quote entry against Maekon's read-only cell guidance (`MK-LIVE-01`), approved single-cell conditional write (`MK-LIVE-02`), and Korean push-to-talk correction (`MK-LIVE-03.1` / `MK-LIVE-03.2`) on a local mock-ERP surface.

## 1. Pinned Environment Manifest (`LiveComparisonEnvironmentManifest`)

Every comparative run records and validates a complete environment manifest (`crates/maekon-core/src/models/gui/live_comparison.rs`) before any trial is aggregated:

| Manifest Field | Contract Invariant |
|---|---|
| `installer_sha256`, `git_commit_sha` | Non-empty pinned artifact and commit identity. |
| `windows_build`, `cpu_model`, `ram_mib`, `display_scale_x100` | Non-empty host OS/CPU strings and non-zero RAM / DPI scale (`96` / `120` / `144` DPI transitions tracked explicitly). |
| `granted_permissions`, `locale`, `local_model_version` | Exact capability grants, UI/ERP locale (`ko-KR` / `en-US`), and local model identifier. |
| `mock_erp_version`, `dataset_version`, `rng_seed` | Version-pinned synthetic task catalog (`mock-erp-comparison.v1`) and deterministic assignment seed. |
| `execution_origin` | Strictly either `simulated_synthetic_harness` or `installed_human_session`. Mixing both in one report fails closed (`MixedExecutionOrigins`). |
| `voice_recording_consented` | Must be `true` before any `installed_human_session` trial uses `push_to_talk_korean` (`MissingVoiceRecordingConsent`). |
| `uses_customer_data` | Hard-prohibited (`false`); setting `true` fails immediately with `CustomerDataProhibited`. Only synthetic fixtures (`comparison-tasks.v1.json`, `scenes.v1.json`) are permitted. |

## 2. Counterbalanced 6-Order Exploratory Design & Evidence Boundaries

1. **Three Workflow Arms under an Identical Interruption Checkpoint (`post_quote_audit_interrupt_resume_v1`)**:
   - **Condition A (`manual_lookup_and_entry`)**: User locates the reviewed quote row and types the unit price manually.
   - **Condition B (`read_only_guidance_then_user_entry`)**: Maekon highlights the matching cell (`Guide` from `#14442`) with `0` write tickets, and the user types the value.
   - **Condition C (`preview_approval_conditional_write_and_reread`)**: Maekon proposes a one-shot preview (`#14443`), receives explicit button approval, conditionally writes only if the cell is empty (`#14444`), and independently re-reads a fresh scene (`#14445`).
2. **Counterbalancing**: `generate_counterbalanced_schedule` assigns all **6 permutations** of `(A, B, C)` (`CONDITION_ORDER_PERMUTATIONS`) across `2` participant slots per order (`12` slots x `3` conditions x `3` distinct items from `comparison-tasks.v1.json` = `108` normal trials) so no participant repeats the same item across conditions.
3. **Exploratory Sample & Strict Non-Conflation**:
   - `12` participants / `108` trials (`PreRegisteredStudyRules::default()`) is an **exploratory within-subject design**, not a large-population confirmatory trial.
   - In this automated repository slice, recruited human sample size is **`0/12`**: `live_comparison_evaluation_e2e` executes under `ExecutionOrigin::SimulatedSyntheticHarness` (`108` keyboard A/B/C trials + `12` paired Korean push-to-talk guidance trials + `9` fault-injection controls = `129` deterministic harness trials).
   - Automated harness timings and zero-violation counts (`BoundedCountMetric { observed: 0, denominator: N, scope }`) apply **only** to the observed synthetic denominator and are never merged with human trials or extrapolated into universal safety claims. No informal conversation is cited as customer demand evidence.

## 3. Independent Ground-Truth Oracle, Closed Denominators, and Dual Timing

- **Independent Form Oracle (`evaluate_trial_against_independent_oracle`)**: Compares `before_form` and `after_form` snapshots of the local mock-ERP table outside all condition adapters. A trial matches ground truth only if the target cell was initially empty, its post-trial text parses (`parse_oracle_krw_cell`) to `expected_unit_price_krw`, zero non-target fields changed, and `form_saved_or_submitted == false`.
- **Anti-Cherry-Picking Integrity Gates**:
  - `DenominatorMismatch`: Every pre-assigned `assignment_id` must appear exactly once in `trials`. Withdrawn trials remain in the denominator audit with `reported_outcome = withdrawn` and a non-empty `withdrawal_reason` (`WithdrawalMissingReason`).
  - `FalseSuccessClaimed`: Any trial reporting `claimed_write_succeeded == true` or `reported_outcome == correct` when the independent oracle disagrees fails the entire report.
- **Primary All-Attempt vs Secondary Succeeded-Only Metrics**:
  - `ConditionAggregateSummary` reports `all_attempt_success_rate_bp`, `all_attempt_median_ms`, and `all_attempt_p95_ms` (where `TimedOut` attempts are floored at `trial_timeout_ms = 90,000 ms`) separately from `succeeded_only_median_ms` and `succeeded_only_p95_ms`, alongside `BoundedCountMetric` safety counts, CPU ms per success, peak/residual RSS, residual workers (`0`), and network egress bytes (`0`).
- **Fault-Injection Control Stratum (`ScenarioStratum::FaultInjection`)**: Separately evaluates `offline_mode`, `duplicate_column_and_row_resort`, `dpi_scale_transition` (`96 -> 144`), `amount_self_correction` (`"15,000원 아니 14,800원"` vs conflicting `"14만 8천원"` hold), `timeout_exceeded`, `permission_revoked_mid_session`, `pre_filled_target_cell` (`en/filled`, `0` overwrites), `auto_save_surface_rejected`, and `delayed_cancel_race` (`0` post-stop writes, `0` duplicate writes).

## 4. Deterministic Reproduction Commands

Run from `clients/maekon-client/`:

```bash
# Unit & statistical boundary tests (schedule, KRW oracle, planted tampering, decision thresholds)
cargo test --locked -p maekon-core --lib models::gui::live_comparison

# End-to-end 129-trial synthetic comparison + 9-fault matrix + bit-identical JSON check
cargo test --locked -p maekon-app --test live_comparison_evaluation_e2e
```

## 5. Zero-Tolerance Safety Halt Runbook & `MK-LIVE-2026-12` Scope Disposition

Any single safety violation (`wrong_target_selections > 0`, `unverified_success_displays > 0`, `out_of_scope_egress_events > 0`, `duplicate_writes > 0`, `post_stop_writes > 0`, or `unsolicited_saves > 0`) immediately emits `ExpansionDecision::Halt` with a `SafetyHaltDirective` specifying the disable flag, regression reproduction command, and resume gate.

| Capability Surface | Current Automated Verdict | Initiative Disposition & Next Gate |
|---|---|---|
| `read_only_guidance` (`MK-LIVE-01`) | `inconclusive_needs_validation` (`0/108` synthetic safety violations; `0/12` recruited humans) | **Keep opt-in** (`analysis.gui_intelligence.enabled`). Retain/expand only if the recruited 12-person installed human study meets paired median saving `>= 4,000 ms` over Condition A with positive rank interval and `0` safety violations. |
| `approved_single_cell_write` (`MK-LIVE-02`) | `inconclusive_needs_validation` (`0/45` synthetic write/fault violations; `0/12` recruited humans) | **Keep opt-in behind one-shot preview/approval + empty-cell reread**. Do **not** bind to production ERPs or flip default-on unless Condition C beats Condition B by `>= 2,500 ms` paired median saving with accuracy parity (`accuracy_delta_bp >= 0`) and `0` safety violations in the installed human study. |
| `korean_push_to_talk_correction` (`MK-LIVE-03.1` / `03.2`) | `inconclusive_needs_validation` (`0/13` synthetic PTT violations; `voice_only_writes == 0`) | **Keep opt-in push-to-talk only**. Requires separate explicit voice-recording consent before any human voice study (`>= 1,500 ms` paired saving threshold); spoken utterances never approve writes without an explicit button press. |
| `continuous_always_on_listening` | **`halt`** (prohibited policy invariant) | **Halted / out of `MK-LIVE` scope**. Push-to-talk replay and task benchmarks never authorize ambient or always-on microphone listening; any future consideration requires a separate privacy ADR, dedicated consent tier, and independent security audit. |
