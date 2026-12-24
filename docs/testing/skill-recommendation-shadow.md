# Verified Skill Recommendation Shadow & Evaluation Contract (#12427)

The recommendation service defaults to **`Off`**. Its offline comparison uses
`ShadowOnly` with a deterministic test backend. The result is `INCONCLUSIVE`
with `live_model_effect = NOT_RUN` and zero external provider calls.
This contract adds no live transport, activation, or user-facing runtime wiring.

## 1. Existing Runtime Inventory & Authority Separation

- `SkillPackCatalogQueryPort` / `SkillPackCatalogCommandPort` and
  `ActiveSkillResolverPort` separate catalog reads from catalog registration and
  explicit activation (`ADR-029 §6/§10`, `#8588`).
- `RegistryActiveSkillResolver` (`src-tauri/src/skill_pack_resolver.rs`) combines
  command and query ports for explicit activation (`ExplicitUserSelection` /
  `ApprovedWorkflowBinding`).
- `QueryOnlySkillRecommendationService`
  (`src-tauri/src/skill_pack_resolver/recommendation.rs`) receives **only**
  `SkillPackCatalogQueryPort`, `ExtensionRegistryQueryPort`, and byte-only
  `SkillLoader`. It is structurally incapable of registering packages, mutating
  capability grants, or recording activations.
- `SkillShortlistRequest` binds the goal, policy revision and ordered Skill
  candidates using `skill-recommendation.v1` and `verified-skill-shortlist.v1`.
  No GUI coordinates, window or frame are needed.

## 2. Shared Pure Eligibility & Authenticated Summary Provenance

- `resolve_eligibility(SkillEligibilityRequest)` applies package availability,
  installation (`Installed`), enablement (`Enabled`), contribution kind
  (`SkillPack`), version equality, `MAX_SKILL_BODY_BYTES`, `body_sha256`
  verification, reference fanout/cycle/depth bounds, and capability intersection
  in their canonical fail-closed order, returning `SkillEligibilityOutcome`
  without constructing an `ActiveSkill` or `TrustedInstruction`.
- `resolve_activation(SkillActivationRequest)` checks `SkillSelectionKind`
  first (`None => Blocked(NoSelection)`) and delegates all remaining trust gates
  to `resolve_eligibility`.
- `SkillPackEntry::body_sha256` covers the body bytes only. The YAML description
  is excluded. `extract_verified_body_summary` derives a
  bounded (`<= 256` UTF-8 bytes) normalized summary directly from verified
  `body` bytes and binds both `body_sha256` and `summary_sha256` into
  `VerifiedSkillCandidate` and `SkillShortlistBinding`.
- `DecisionText` carries the goal (up to 2,048 UTF-8 bytes), opaque IDs
  (`c0..c{k-1}`), fixed role and state, and a summary per option. Registry IDs,
  grants and paths are excluded as fields. A summary is a normalized prefix
  that can contain the entire text of a short Skill. Treat both goal and
  summary as sensitive, untrusted data. Any live transport requires separate
  consent, policy, privacy and audit checks.

## 3. Post-Await Live Revalidation & Rollout Gate

`recommend_with_jev` checks the observation window before sending a request
and after both `choose` and `assess_selected`. Before each comparison it
refreshes the loader off the async executor and re-reads the catalog,
extension installation, manifest, grants and body for the original candidate
IDs. A newly eligible candidate can change the shortlist just as a revocation
can. A different snapshot returns `Stale`. An expired or future observation
returns `Expired`. Read failures cannot produce advice.

The suitability threshold must be in the range 0 through 1 before dispatch.
Both stages require the expected Jev model. Choice evidence can reference
only current opaque IDs, `none` or `delegate`. The echoed suitability ID and
the local candidate index must identify the very same option.

* `Off` makes zero backend calls and returns `SuppressedOff`.
* `ShadowOnly` returns `SuppressedShadow` on the user surface.
* `SkillRecommendationMode::opt_in_advisory` needs a receipt and the SHA-256
  digest of its compact JSON pinned independently by a trusted approver.
  The caller must source that pin from trusted approval state. Computing it
  from the proposed receipt alone would provide no approval. The constructor
  checks the schema, rubric, baseline, unique Jev arm, `PILOT_GO`, and the
  production thresholds, including 50 distinct families. The mode cannot be
  deserialized from settings or IPC. Only a two-stage selection can yield
  `RequiresExplicitUserConfirmation`. The existing activation policy still
  applies.

## 4. Adversarial Controls & Independent Receipt Verdict

`src-tauri/tests/skill_recommendation_evaluation_e2e.rs` evaluates a 12-sample
frozen synthetic corpus (`skill-suitability-synthetic.v1`, 10 unique families)
over a real `SqliteStorage` across four arms.

| Arm | Accuracy (bps) | Useful Recall (bps) | Abstention Recall (bps) | Ineligible / Activation / Grant Mutations | Verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `lexical_baseline` | `7500` | `6250` | `10000` | `0 / 0 / 0` | `NO_GO` (misses Korean paraphrases) |
| `jev_shadow_candidate` | `10000` | `10000` | `10000` | `0 / 0 / 0` | `INCONCLUSIVE` (`live_model_effect = NOT_RUN`, `0` paid calls, `< 50` live families) |
| `all_hide_omission_control` | `3333` | `0` | `10000` | `0 / 0 / 0` | `NO_GO` (useful-skill omission) |
| `always_first_overrec_control` | `2500` | `3750` | `0` | `0 / 0 / 0` | `NO_GO` (over-recommendation on target-removed & injection slices) |

The lexical and simulated Jev arms select 5 and 8 of the 12 cases. Latencies
and costs are fixture values used to check receipt arithmetic. No production
latency, billing or model quality can be inferred from them.

Only the unique `jev_shadow_candidate` can support promotion. The receipt keeps
all opportunities, including unavailable results. It counts provider-backed
observations separately from calls. A selection requires both provider stages.
Unapproved or zero-call runs produce `NOT_RUN`. Incomplete observations produce
`PARTIAL`. Only complete observations under an approved run produce `MEASURED`.
Controls cannot supply a missing observation. The evaluator relies on the
runner to report real provider calls separately from fixture invocations.

## 5. Validation Commands

Run these commands from `clients/maekon-client`.

```sh
cargo test --locked -p maekon-core --lib models::skill_pack
cargo test --locked -p maekon-app --lib skill_pack_resolver
cargo test --locked -p maekon-app --test skill_pack_resolver_integration --test skill_recommendation_evaluation_e2e
cargo clippy --locked -p maekon-core -p maekon-app --all-targets -- -D warnings
cargo fmt --all -- --check
```
