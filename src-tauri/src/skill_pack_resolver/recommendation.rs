//! Query-only composition adapter for verified Skill shortlist recommendation (#12427).
//!
//! Holds read-only query ports exclusively (`SkillPackCatalogQueryPort`,
//! `ExtensionRegistryQueryPort`, and byte-only `SkillLoader`). Every async stage
//! re-reads live catalog, registry, manifest, and body truth before continuing.

use std::collections::BTreeSet;
use std::sync::Arc;

use maekon_core::error::CoreError;
use maekon_core::models::candidate_decision::{DecisionUnavailable, JEV_MODEL};
use maekon_core::models::extension::{Availability, UnavailableReason};
use maekon_core::models::skill_pack::recommendation::{
    recommend_skill_lexical_baseline, resolve_jev_choice_stage, resolve_jev_suitability_stage,
    JevStageOneOutcome, SkillAdvisoryOutcome, SkillRecommendationMode, SkillShortlistRequest,
    SkillUserVisibleAdvice, VerifiedSkillCandidate,
};
use maekon_core::models::skill_pack::{
    resolve_eligibility, SkillEligibilityOutcome, SkillEligibilityRequest,
};
use maekon_core::ports::candidate_decision::CandidateDecisionBackendPort;
use maekon_core::ports::extension_registry::ExtensionRegistryQueryPort;
use maekon_core::ports::skill_loader::SkillLoader;
use maekon_core::ports::skill_pack_registry::SkillPackCatalogQueryPort;

use super::RegistryActiveSkillResolver;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRejectedCandidate {
    pub skill_id: String,
    pub reason_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillShortlistInspection {
    pub eligible: Vec<VerifiedSkillCandidate>,
    pub rejected: Vec<SkillRejectedCandidate>,
}

pub struct JevSkillRecommendationParams<'a> {
    pub goal: &'a str,
    pub policy_revision: &'a str,
    pub candidate_skill_ids: &'a [String],
    pub mode: &'a SkillRecommendationMode,
    pub min_suitability: f64,
    pub api_key: &'a str,
    pub observed_at_ms: u64,
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkillRecommendationExecution {
    pub advisory: SkillAdvisoryOutcome,
    pub user_advice: SkillUserVisibleAdvice,
    pub shortlisted_skill_ids: Vec<String>,
    pub rejected: Vec<SkillRejectedCandidate>,
    pub backend_calls: u32,
    pub total_tokens: u64,
}

/// Query-only Skill shortlist recommender. Owns zero mutation or activation ports.
pub struct QueryOnlySkillRecommendationService {
    catalog: Arc<dyn SkillPackCatalogQueryPort>,
    registry: Arc<dyn ExtensionRegistryQueryPort>,
    bodies: Arc<dyn SkillLoader>,
}

impl QueryOnlySkillRecommendationService {
    pub fn new(
        catalog: Arc<dyn SkillPackCatalogQueryPort>,
        registry: Arc<dyn ExtensionRegistryQueryPort>,
        bodies: Arc<dyn SkillLoader>,
    ) -> Self {
        Self {
            catalog,
            registry,
            bodies,
        }
    }

    pub async fn inspect_shortlist(
        &self,
        candidate_skill_ids: &[String],
    ) -> Result<SkillShortlistInspection, CoreError> {
        // FileSkillLoader::get_skill reads a cache. Refresh it once per inspection,
        // including both response barriers, and keep directory I/O off the async executor.
        let bodies = Arc::clone(&self.bodies);
        tokio::task::spawn_blocking(move || bodies.reload())
            .await
            .map_err(|err| CoreError::Internal {
                code: maekon_core::error_codes::InternalCode::Generic,
                message: format!("Skill refresh task failed: {err}"),
            })??;
        let reference_graph = self.catalog.reference_graph().await?;
        let mut seen = BTreeSet::new();
        let mut eligible = Vec::new();
        let mut rejected = Vec::new();

        for raw_id in candidate_skill_ids {
            let skill_id = raw_id.trim();
            if skill_id.is_empty() || !seen.insert(skill_id.to_string()) {
                continue;
            }
            let Some(entry) = self.catalog.get_skill_pack(skill_id).await? else {
                rejected.push(SkillRejectedCandidate {
                    skill_id: skill_id.to_string(),
                    reason_code: "unregistered_skill".into(),
                });
                continue;
            };
            let Some(install) = self.registry.get_install(&entry.install_id).await? else {
                rejected.push(SkillRejectedCandidate {
                    skill_id: skill_id.to_string(),
                    reason_code: "package_not_installed".into(),
                });
                continue;
            };
            let availability = match self.registry.get_manifest(&entry.install_id).await? {
                Some(manifest) => manifest.evaluate_availability(),
                None => Availability::Unavailable {
                    reason: UnavailableReason::SignatureUnverified,
                },
            };
            let Ok(loaded) = self.bodies.get_skill(&entry.skill_id) else {
                rejected.push(SkillRejectedCandidate {
                    skill_id: skill_id.to_string(),
                    reason_code: "body_unavailable".into(),
                });
                continue;
            };

            let grants = RegistryActiveSkillResolver::effective_grants(&entry, install.grant);
            let verdict = resolve_eligibility(SkillEligibilityRequest {
                entry: &entry,
                install: &install,
                availability: &availability,
                presented_body: &loaded.body,
                effective_grants: &grants,
                reference_graph: &reference_graph,
            });
            match &verdict {
                SkillEligibilityOutcome::Eligible { .. } => {
                    match VerifiedSkillCandidate::from_eligible(
                        &entry,
                        &install,
                        &loaded.body,
                        &verdict,
                    ) {
                        Ok(cand) => eligible.push(cand),
                        Err(_) => rejected.push(SkillRejectedCandidate {
                            skill_id: skill_id.to_string(),
                            reason_code: "empty_verified_summary".into(),
                        }),
                    }
                }
                SkillEligibilityOutcome::Blocked { reason, .. } => {
                    rejected.push(SkillRejectedCandidate {
                        skill_id: skill_id.to_string(),
                        reason_code: reason.code().into(),
                    });
                }
            }
        }
        Ok(SkillShortlistInspection { eligible, rejected })
    }

    pub async fn recommend_lexical(
        &self,
        goal: &str,
        policy_revision: &str,
        candidate_skill_ids: &[String],
        mode: &SkillRecommendationMode,
        observed_at_ms: u64,
        ttl_ms: u64,
    ) -> Result<SkillRecommendationExecution, CoreError> {
        if matches!(mode, SkillRecommendationMode::Off) {
            return Ok(Self::finish(
                mode,
                SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Off),
                vec![],
                vec![],
                0,
                0,
            ));
        }
        let insp = self.inspect_shortlist(candidate_skill_ids).await?;
        let ids: Vec<String> = insp.eligible.iter().map(|c| c.skill_id.clone()).collect();
        if insp.eligible.is_empty() {
            return Ok(Self::finish(
                mode,
                SkillAdvisoryOutcome::None,
                ids,
                insp.rejected,
                0,
                0,
            ));
        }
        let advisory = match SkillShortlistRequest::new(
            goal.into(),
            policy_revision.into(),
            insp.eligible,
            observed_at_ms,
            ttl_ms,
        ) {
            Ok(req) => recommend_skill_lexical_baseline(&req),
            Err(r) => SkillAdvisoryOutcome::Unavailable(r),
        };
        Ok(Self::finish(mode, advisory, ids, insp.rejected, 0, 0))
    }

    pub async fn recommend_with_jev(
        &self,
        params: &JevSkillRecommendationParams<'_>,
        backend: &dyn CandidateDecisionBackendPort,
        now_fn: &(dyn Fn() -> u64 + Send + Sync),
    ) -> Result<SkillRecommendationExecution, CoreError> {
        if matches!(params.mode, SkillRecommendationMode::Off) {
            return Ok(Self::finish(
                params.mode,
                SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Off),
                vec![],
                vec![],
                0,
                0,
            ));
        }
        let insp = self.inspect_shortlist(params.candidate_skill_ids).await?;
        let ids = insp.eligible.iter().map(|c| c.skill_id.clone()).collect();
        let finish = |advisory, calls, tokens| {
            Self::finish(params.mode, advisory, ids, insp.rejected, calls, tokens)
        };
        if !(0.0..=1.0).contains(&params.min_suitability) {
            return Ok(finish(
                SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::InvalidInput),
                0,
                0,
            ));
        }
        if insp.eligible.is_empty() {
            return Ok(finish(SkillAdvisoryOutcome::None, 0, 0));
        }
        let request = match SkillShortlistRequest::new(
            params.goal.into(),
            params.policy_revision.into(),
            insp.eligible,
            params.observed_at_ms,
            params.ttl_ms,
        ) {
            Ok(req) => req,
            Err(r) => return Ok(finish(SkillAdvisoryOutcome::Unavailable(r), 0, 0)),
        };
        let wire = match request.to_wire_decision_text() {
            Ok(w) => w,
            Err(r) => return Ok(finish(SkillAdvisoryOutcome::Unavailable(r), 0, 0)),
        };
        if let Err(r) = request.check_time(now_fn()) {
            return Ok(finish(SkillAdvisoryOutcome::Unavailable(r), 0, 0));
        }
        let verify = |live: &SkillShortlistInspection, model: &str| {
            request.verify_live_snapshot(&live.eligible, now_fn())?;
            if model != JEV_MODEL {
                return Err(DecisionUnavailable::InvalidResponse);
            }
            Ok(())
        };

        let choice = match backend.choose(&wire, params.api_key).await {
            Ok(resp) => resp,
            Err(fail) => {
                let tokens = fail
                    .usage
                    .map_or(0, |u| u.input_tokens.saturating_add(u.output_tokens));
                return Ok(finish(
                    SkillAdvisoryOutcome::Unavailable(fail.reason),
                    u32::from(fail.attempted),
                    tokens,
                ));
            }
        };
        let tokens = choice
            .usage
            .input_tokens
            .saturating_add(choice.usage.output_tokens);
        let live = self.inspect_shortlist(params.candidate_skill_ids).await?;
        if let Err(r) = verify(&live, &choice.observed_model) {
            return Ok(finish(SkillAdvisoryOutcome::Unavailable(r), 1, tokens));
        }

        let (index, wire_id, probability) = match resolve_jev_choice_stage(&request, &choice.value)
        {
            Ok(JevStageOneOutcome::None) => {
                return Ok(finish(SkillAdvisoryOutcome::None, 1, tokens))
            }
            Ok(JevStageOneOutcome::Delegate) => {
                return Ok(finish(SkillAdvisoryOutcome::Delegate, 1, tokens))
            }
            Ok(JevStageOneOutcome::Candidate {
                index,
                wire_id,
                probability,
            }) => (index, wire_id, probability),
            Err(r) => return Ok(finish(SkillAdvisoryOutcome::Unavailable(r), 1, tokens)),
        };

        let suitability = match backend
            .assess_selected(&wire, &wire_id, params.api_key)
            .await
        {
            Ok(resp) => resp,
            Err(fail) => {
                let extra = fail
                    .usage
                    .map_or(0, |u| u.input_tokens.saturating_add(u.output_tokens));
                let calls = 1 + u32::from(fail.attempted);
                return Ok(finish(
                    SkillAdvisoryOutcome::Unavailable(fail.reason),
                    calls,
                    tokens.saturating_add(extra),
                ));
            }
        };
        let tokens = tokens
            .saturating_add(suitability.usage.input_tokens)
            .saturating_add(suitability.usage.output_tokens);
        let live = self.inspect_shortlist(params.candidate_skill_ids).await?;
        if let Err(r) = verify(&live, &suitability.observed_model) {
            return Ok(finish(SkillAdvisoryOutcome::Unavailable(r), 2, tokens));
        }

        let advisory = resolve_jev_suitability_stage(
            &request,
            index,
            &wire_id,
            probability,
            &suitability.value,
            params.min_suitability,
        )
        .unwrap_or_else(SkillAdvisoryOutcome::Unavailable);
        Ok(finish(advisory, 2, tokens))
    }

    fn finish(
        mode: &SkillRecommendationMode,
        advisory: SkillAdvisoryOutcome,
        shortlisted_skill_ids: Vec<String>,
        rejected: Vec<SkillRejectedCandidate>,
        backend_calls: u32,
        total_tokens: u64,
    ) -> SkillRecommendationExecution {
        let user_advice = mode.project_user_advice(&advisory);
        SkillRecommendationExecution {
            advisory,
            user_advice,
            shortlisted_skill_ids,
            rejected,
            backend_calls,
            total_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::Utc;
    use maekon_core::models::candidate_decision::{
        BackendFailure, BackendResponse, ChoiceEvidence, DecisionText, DecisionUsage,
        SuitabilityEvidence, JEV_MODEL,
    };
    use maekon_core::models::extension::{
        CapabilityGrant, Contribution, ContributionKind, ExecutionLocation, ExtensionManifest,
        RuntimeKind, SignatureState, SourceKind,
    };
    use maekon_core::models::skill::{Skill, SkillMeta};
    use maekon_core::models::skill_pack::{body_digest, SkillBlockedReason, SkillPackEntry};
    use maekon_core::ports::extension_registry::{
        ExtensionRegistryCommandPort, InstallRequest, RegisterPackageRequest, SetEnablementRequest,
        SetGrantRequest,
    };
    use maekon_core::ports::skill_pack_registry::{
        ActiveSkillResolverPort, RegisterSkillPackRequest, SkillPackCatalogCommandPort,
    };
    use maekon_storage::sqlite::SqliteStorage;
    use parking_lot::Mutex;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tempfile::TempDir;

    #[derive(Default)]
    struct MapLoader(Mutex<BTreeMap<String, String>>);

    impl SkillLoader for MapLoader {
        fn list_skills(&self) -> Vec<SkillMeta> {
            vec![]
        }
        fn get_skill(&self, name: &str) -> Result<Skill, CoreError> {
            self.0
                .lock()
                .get(name)
                .cloned()
                .map(|body| Skill {
                    meta: SkillMeta {
                        name: name.into(),
                        description: "untrusted".into(),
                    },
                    body,
                    source_path: format!("{name}.md"),
                })
                .ok_or_else(|| CoreError::NotFound {
                    code: maekon_core::error_codes::NotFoundCode::ResourceMissing,
                    resource_type: "Skill".into(),
                    id: name.into(),
                })
        }
        fn reload(&self) -> Result<(), CoreError> {
            Ok(())
        }
    }

    type HookFn = Box<dyn Fn() + Send + Sync>;

    struct StubBackend {
        selected: String,
        prob: f64,
        suit_score: f64,
        choose_err: Option<DecisionUnavailable>,
        suit_err: Option<DecisionUnavailable>,
        attempted: bool,
        on_choose: Option<HookFn>,
        on_suit: Option<HookFn>,
    }

    impl StubBackend {
        fn ok(sel: &str, prob: f64, suit: f64) -> Self {
            Self {
                selected: sel.into(),
                prob,
                suit_score: suit,
                choose_err: None,
                suit_err: None,
                attempted: true,
                on_choose: None,
                on_suit: None,
            }
        }
    }

    fn usage(i: u64, o: u64) -> DecisionUsage {
        DecisionUsage {
            input_tokens: i,
            output_tokens: o,
        }
    }

    #[async_trait]
    impl CandidateDecisionBackendPort for StubBackend {
        async fn choose(
            &self,
            _t: &DecisionText,
            _k: &str,
        ) -> Result<BackendResponse<ChoiceEvidence>, BackendFailure> {
            if let Some(h) = &self.on_choose {
                h();
            }
            if let Some(reason) = self.choose_err {
                return Err(BackendFailure {
                    request_hash: None,
                    usage: self.attempted.then(|| usage(10, 2)),
                    reason,
                    attempted: self.attempted,
                });
            }
            Ok(BackendResponse {
                request_hash: "r1".into(),
                value: ChoiceEvidence {
                    selected: self.selected.clone(),
                    probabilities: BTreeMap::from([(self.selected.clone(), self.prob)]),
                    confidence: self.prob,
                },
                observed_model: JEV_MODEL.into(),
                usage: usage(40, 5),
            })
        }

        async fn assess_selected(
            &self,
            _t: &DecisionText,
            sel: &str,
            _k: &str,
        ) -> Result<BackendResponse<SuitabilityEvidence>, BackendFailure> {
            if let Some(h) = &self.on_suit {
                h();
            }
            if let Some(reason) = self.suit_err {
                return Err(BackendFailure {
                    request_hash: None,
                    usage: self.attempted.then(|| usage(15, 3)),
                    reason,
                    attempted: self.attempted,
                });
            }
            Ok(BackendResponse {
                request_hash: "r2".into(),
                value: SuitabilityEvidence {
                    selected: sel.into(),
                    score: self.suit_score,
                },
                observed_model: JEV_MODEL.into(),
                usage: usage(30, 4),
            })
        }
    }

    fn mk_params<'a>(
        ids: &'a [String],
        mode: &'a SkillRecommendationMode,
    ) -> JevSkillRecommendationParams<'a> {
        JevSkillRecommendationParams {
            goal: "Review pull request",
            policy_revision: "pol.1",
            candidate_skill_ids: ids,
            mode,
            min_suitability: 0.7,
            api_key: "key",
            observed_at_ms: 1_000,
            ttl_ms: 5_000,
        }
    }

    async fn seed(
        st: &SqliteStorage,
        ld: &MapLoader,
        inst_id: &str,
        sk_id: &str,
        body: &str,
        enabled: bool,
        granted: bool,
    ) {
        let now = Utc::now();
        let ext = format!("com.maekon.{sk_id}");
        let manifest = ExtensionManifest {
            extension_id: ext.clone(),
            version: "1.0.0".into(),
            publisher_id: "maekon".into(),
            package_digest: "sha256:abc".into(),
            source_kind: SourceKind::AppBundle,
            signature_state: SignatureState::AppBundleTrusted,
            signature_key_id: None,
            signed_manifest_digest: None,
            manifest_schema: 1,
            host_api_min: 1,
            host_api_max: 2,
            runtime_kind: RuntimeKind::FirstPartyBuiltin,
            execution_location: ExecutionLocation::Local,
            entry_point: "builtin:p".into(),
            contributions: vec![Contribution {
                contribution_id: "p.ctx".into(),
                kind: ContributionKind::ContextSource,
                api_version: 1,
                requested_capabilities: vec!["context.read".into()],
            }],
            permission_profile_id: None,
            external_egress: vec![],
            data_classification: None,
            retention_class: None,
            update_channel: None,
            rollback_window: None,
            minimum_allowed_version: None,
            uninstall_cleanup: vec![],
        };
        let _ = st
            .register_package(RegisterPackageRequest {
                install_id: inst_id.into(),
                manifest,
                now,
            })
            .await;
        let _ = st
            .install(InstallRequest {
                install_id: inst_id.into(),
                expected_revision: 1,
                now,
            })
            .await;
        if enabled {
            let _ = st
                .set_enablement(SetEnablementRequest {
                    install_id: inst_id.into(),
                    enabled: true,
                    expected_revision: 2,
                    now,
                })
                .await;
        }
        let grant = if granted {
            CapabilityGrant::Granted
        } else {
            CapabilityGrant::Revoked
        };
        if let Ok(Some(cur)) = st.get_install(inst_id).await {
            let _ = st
                .set_grant(SetGrantRequest {
                    install_id: inst_id.into(),
                    grant,
                    expected_revision: cur.revision,
                    now,
                })
                .await;
        }
        ld.0.lock().insert(sk_id.into(), body.into());
        let _ = st
            .register_skill_pack(RegisterSkillPackRequest {
                entry: SkillPackEntry {
                    skill_id: sk_id.into(),
                    install_id: inst_id.into(),
                    extension_id: ext,
                    contribution_id: format!("{sk_id}.p"),
                    contribution_kind: ContributionKind::SkillPack,
                    version: "1.0.0".into(),
                    publisher_id: "maekon".into(),
                    body_sha256: body_digest(body),
                    required_capabilities: vec!["context.read".into()],
                    optional_capabilities: vec![],
                    references: vec![],
                },
                now,
            })
            .await;
    }

    async fn run(
        svc: &QueryOnlySkillRecommendationService,
        ids: &[String],
        mode: &SkillRecommendationMode,
        backend: &StubBackend,
        clock: &(dyn Fn() -> u64 + Send + Sync),
    ) -> SkillRecommendationExecution {
        match svc
            .recommend_with_jev(&mk_params(ids, mode), backend, clock)
            .await
        {
            Ok(exec) => exec,
            Err(e) => panic!("run: {e}"),
        }
    }

    #[tokio::test]
    async fn shortlist_filters_ineligible_states_and_keeps_activation_blocked() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("dir: {e}"));
        let Ok(raw) = SqliteStorage::open(&dir.path().join("t1.db"), 30, None) else {
            panic!("db");
        };
        let st = Arc::new(raw);
        let ld = Arc::new(MapLoader::default());
        seed(&st, &ld, "i_ok", "sk.review", "Review diffs.", true, true).await;
        seed(&st, &ld, "i_dis", "sk.dis", "Disabled body.", false, true).await;
        seed(&st, &ld, "i_rev", "sk.rev", "Revoked body.", true, false).await;
        seed(&st, &ld, "i_nob", "sk.nob", "Missing body.", true, true).await;
        ld.0.lock().remove("sk.nob");
        seed(&st, &ld, "i_emp", "sk.emp", "#   \n  ", true, true).await;

        let svc = QueryOnlySkillRecommendationService::new(st.clone(), st.clone(), ld.clone());
        let ids: Vec<String> = [
            " ",
            "sk.ghost",
            "sk.review",
            "sk.review",
            "sk.dis",
            "sk.rev",
            "sk.nob",
            "sk.emp",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let Ok(insp) = svc.inspect_shortlist(&ids).await else {
            panic!("inspect");
        };
        assert_eq!(insp.eligible.len(), 1);
        assert_eq!(insp.eligible[0].skill_id, "sk.review");
        assert_eq!(insp.rejected.len(), 5);

        let clock = || 1_200_u64;
        let b_ok = StubBackend::ok("c0", 0.9, 0.9);
        let off = run(&svc, &ids, &SkillRecommendationMode::Off, &b_ok, &clock).await;
        assert_eq!(off.backend_calls, 0);
        assert_eq!(off.user_advice, SkillUserVisibleAdvice::SuppressedOff);

        let lexical = svc
            .recommend_lexical(
                "Review",
                "p",
                &ids,
                &SkillRecommendationMode::Off,
                1_000,
                5_000,
            )
            .await
            .unwrap_or_else(|e| panic!("lexical: {e}"));
        assert_eq!(lexical.user_advice, SkillUserVisibleAdvice::SuppressedOff);

        let ghost = vec!["sk.ghost".to_string()];
        let emp = run(
            &svc,
            &ghost,
            &SkillRecommendationMode::ShadowOnly,
            &b_ok,
            &clock,
        )
        .await;
        assert_eq!(emp.backend_calls, 0);
        assert_eq!(emp.advisory, SkillAdvisoryOutcome::None);

        let sh = run(
            &svc,
            &ids,
            &SkillRecommendationMode::ShadowOnly,
            &b_ok,
            &clock,
        )
        .await;
        assert_eq!(sh.backend_calls, 2);
        assert_eq!(sh.total_tokens, 79);
        assert_eq!(sh.user_advice, SkillUserVisibleAdvice::SuppressedShadow);

        let resolver = RegistryActiveSkillResolver::new(st.clone(), st.clone(), st, ld);
        let Ok(act) = resolver.resolve_active_skill().await else {
            panic!("act");
        };
        assert_eq!(act.blocked_reason(), Some(&SkillBlockedReason::NoSelection));
    }

    #[tokio::test]
    async fn file_loader_observes_disk_edits_and_removal_without_manual_reload(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::skill_loader::FileSkillLoader;
        use std::fs;

        let dir = TempDir::new()?;
        let folder = dir.path().join(".agents/skills");
        fs::create_dir_all(&folder)?;
        let file = folder.join("review.md");
        let original = "---\nname: sk.review\n---\nReview diffs.";
        fs::write(&file, original)?;
        let db = SqliteStorage::open(&dir.path().join("disk.db"), 30, None)?;
        let storage = Arc::new(db);
        seed(
            &storage,
            &MapLoader::default(),
            "i_disk",
            "sk.review",
            "Review diffs.",
            true,
            true,
        )
        .await;
        let loader = Arc::new(FileSkillLoader::new(vec![dir.path().to_owned()]));
        let svc = QueryOnlySkillRecommendationService::new(storage.clone(), storage, loader);
        let ids = ["sk.review".to_string()];
        let mode = SkillRecommendationMode::ShadowOnly;
        let clock = || 1_200;
        let clean = StubBackend::ok("c0", 0.9, 0.9);
        let ok = run(&svc, &ids, &mode, &clean, &clock).await;
        assert!(matches!(ok.advisory, SkillAdvisoryOutcome::Selected { .. }));

        let mut changed = StubBackend::ok("c0", 0.9, 0.9);
        let path = file.clone();
        changed.on_choose = Some(Box::new(move || {
            fs::write(&path, "---\nname: sk.review\n---\nChanged.")
                .unwrap_or_else(|e| panic!("edit: {e}"));
        }));
        let stale = SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Stale);
        let after_choice = run(&svc, &ids, &mode, &changed, &clock).await;
        assert_eq!(after_choice.advisory, stale);
        assert_eq!(after_choice.backend_calls, 1);
        assert_eq!(
            run(&svc, &ids, &mode, &clean, &clock).await.backend_calls,
            0
        );

        fs::write(&file, original)?;
        let mut removed = StubBackend::ok("c0", 0.9, 0.9);
        removed.on_suit = Some(Box::new(move || {
            fs::remove_file(&file).unwrap_or_else(|e| panic!("remove: {e}"))
        }));
        let after_score = run(&svc, &ids, &mode, &removed, &clock).await;
        assert_eq!(after_score.advisory, stale);
        assert_eq!(after_score.backend_calls, 2);
        Ok(())
    }

    #[tokio::test]
    async fn post_await_revalidation_and_error_paths_fail_closed() {
        let dir = TempDir::new().unwrap_or_else(|e| panic!("dir: {e}"));
        let Ok(raw) = SqliteStorage::open(&dir.path().join("t2.db"), 30, None) else {
            panic!("db");
        };
        let st = Arc::new(raw);
        let ld = Arc::new(MapLoader::default());
        seed(&st, &ld, "i_1", "sk.review", "Review diffs.", true, true).await;
        let svc = QueryOnlySkillRecommendationService::new(st.clone(), st, ld.clone());
        let ids = vec!["sk.review".to_string()];
        let mode = SkillRecommendationMode::ShadowOnly;
        let clock = || 1_200_u64;

        let ready = StubBackend::ok("c0", 0.9, 0.9);
        for now in [999, 6_000] {
            let expired = run(&svc, &ids, &mode, &ready, &|| now).await;
            assert_eq!(expired.backend_calls, 0);
            assert_eq!(
                expired.advisory,
                SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Expired)
            );
        }

        let ld1 = ld.clone();
        let mut s1_tamp = StubBackend::ok("c0", 0.9, 0.9);
        s1_tamp.on_choose = Some(Box::new(move || {
            ld1.0.lock().insert("sk.review".into(), "Tampered!".into());
        }));
        let r1 = run(&svc, &ids, &mode, &s1_tamp, &clock).await;
        assert_eq!(r1.backend_calls, 1);
        assert_eq!(
            r1.advisory,
            SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Stale)
        );

        ld.0.lock()
            .insert("sk.review".into(), "Review diffs.".into());
        let ld2 = ld.clone();
        let mut s2_tamp = StubBackend::ok("c0", 0.9, 0.9);
        s2_tamp.on_suit = Some(Box::new(move || {
            ld2.0
                .lock()
                .insert("sk.review".into(), "Tampered 2!".into());
        }));
        let r2 = run(&svc, &ids, &mode, &s2_tamp, &clock).await;
        assert_eq!(r2.backend_calls, 2);
        assert_eq!(
            r2.advisory,
            SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Stale)
        );

        ld.0.lock()
            .insert("sk.review".into(), "Review diffs.".into());
        let now_a = Arc::new(AtomicU64::new(1_200));
        let now_s = now_a.clone();
        let mut exp_b = StubBackend::ok("c0", 0.9, 0.9);
        exp_b.on_suit = Some(Box::new(move || now_s.store(6_000, Ordering::SeqCst)));
        let dyn_clock = move || now_a.load(Ordering::SeqCst);
        let rexp = run(&svc, &ids, &mode, &exp_b, &dyn_clock).await;
        assert_eq!(
            rexp.advisory,
            SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Expired)
        );

        for (sel, exp) in [
            ("none", SkillAdvisoryOutcome::None),
            ("delegate", SkillAdvisoryOutcome::Delegate),
        ] {
            let b = StubBackend::ok(sel, 0.9, 0.9);
            let rx = run(&svc, &ids, &mode, &b, &clock).await;
            assert_eq!(rx.backend_calls, 1);
            assert_eq!(rx.advisory, exp);
        }

        let mut f1 = StubBackend::ok("c0", 0.9, 0.9);
        f1.choose_err = Some(DecisionUnavailable::Timeout);
        let rf1 = run(&svc, &ids, &mode, &f1, &clock).await;
        assert_eq!(rf1.backend_calls, 1);
        assert_eq!(rf1.total_tokens, 12);
        assert_eq!(
            rf1.advisory,
            SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::Timeout)
        );

        let mut f2 = StubBackend::ok("c0", 0.9, 0.9);
        f2.suit_err = Some(DecisionUnavailable::RateLimited);
        let rf2 = run(&svc, &ids, &mode, &f2, &clock).await;
        assert_eq!(rf2.backend_calls, 2);
        assert_eq!(rf2.total_tokens, 63);
        assert_eq!(
            rf2.advisory,
            SkillAdvisoryOutcome::Unavailable(DecisionUnavailable::RateLimited)
        );

        f1.attempted = false;
        f2.attempted = false;
        let local = run(&svc, &ids, &mode, &f1, &clock).await;
        assert_eq!((local.backend_calls, local.total_tokens), (0, 0));
        let second_denied = run(&svc, &ids, &mode, &f2, &clock).await;
        assert_eq!(
            (second_denied.backend_calls, second_denied.total_tokens),
            (1, 45)
        );
    }
}
