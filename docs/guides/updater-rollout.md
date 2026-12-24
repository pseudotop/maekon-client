# Staged Rollout Convention for Release Authors

**Audience**: the maintainer cutting a new `v*` tag via `release.sh`, `publish-rc-tag.sh`, or `publish-stable-tag.sh`.
**Purpose**: explain how to control what percentage of installed Maekon clients receive a new release, so a regression is contained rather than reaching every user at once.

---

## TL;DR

Add exactly one HTML comment to the GitHub Release body:

```
<!-- rollout:5 -->
```

Clients see the percentage at their next update check. Increase it as
confidence grows (5 → 25 → 50 → 100). Set `<!-- rollout:0 -->` to stop new
offers. An update already offered or downloaded can still proceed.

---

## How it works

Every client maintains a stable per-install UUID, `installation_id`, generated on first launch and persisted in the user's config file. When the updater polls GitHub Releases, it:

1. Parses the release body for the first `<!-- rollout:N -->` HTML comment.
2. Hashes `installation_id + version_string` with FNV-1a.
3. Takes `hash % 100` as the bucket number.
4. If `bucket < N`, the installation is eligible; otherwise, the updater returns "up to date" and the user never sees the update.

**Determinism**: the same `(installation_id, version)` pair always maps to the same bucket. Cohort membership does not change across checks — only by bumping `N`.

Client code: `src-tauri/src/updater/mod.rs::is_eligible_for_rollout` (FNV-1a hash) + `parse_rollout_percent` (body parser).

---

## Recommended progression

| Stage | Percent | Observation window | Typical trigger to advance |
|-------|---------|---------------------|----------------------------|
| Canary | **5** | 24-48 h | No crash-rate spike, no rollback-rate spike in telemetry |
| Early | **25** | 3-5 days | User reports steady, no regressions in issue tracker |
| Broad | **50** | 3-5 days | Continued stability |
| Full | **100** | — | Release is considered safe for everyone |

You may skip stages for trivial changes (docs, packaging-only), but every release should at minimum touch Early (25%) for 24 hours before jumping to 100.

---

## Where to place the comment

Anywhere in the GitHub Release body. The updater's regex-style parser looks for the first `<!-- rollout:N -->` substring. Example body:

```markdown
## Maekon v0.4.40 — Released May 8, 2026

**Release Date:** May 8, 2026 UTC
**Since v0.4.39:** 42 commits · 7 contributors

<!-- rollout:5 -->

### Added

- Phase 4 Updater Hardening (D9 + D10 + D11).

### Fixed

- ...
```

---

## Editing after publish

GitHub Releases are editable. To advance the percentage:

1. Open the release in the GitHub UI.
2. Click **Edit release**.
3. Change `<!-- rollout:5 -->` to `<!-- rollout:25 -->` (etc.).
4. Click **Update release**.

Automatic checks default to a 24-hour interval and skip a recheck while an
update is pending, downloading or installing. A user can request an earlier
check with `CheckNow`. Editing the release body does not push a refresh.

---

## Emergency stop

Set `<!-- rollout:0 -->` to stop new offers. A client with a pending offer
can still use the saved download URL without reading the release body again.
If the artifact is unsafe, pause distribution at its source and notify the
affected users. Automatic rollback is conditional and can fail.

---

## Behavior when the comment is absent

A release body with no `<!-- rollout:... -->` comment defaults to **0%** (no automatic rollout). This fail-closed default prevents a generated or manually edited release note from exposing a new build to the full stable cohort by accident.

---

## Behavior on malformed values

| Body contains | Parsed percent |
|---------------|----------------|
| `<!-- rollout:5 -->`   | 5 |
| `<!-- rollout:100 -->` | 100 |
| `<!-- rollout:150 -->` | 100 (capped) |
| `<!-- rollout:abc -->` | 0 (fail-closed) |
| (no comment at all) | 0 |

---

## Interactions with the PreRelease channel

The effective `Stable` channel selects non-prerelease tags. A prerelease
build or the legacy `include_prerelease` flag promotes a saved `Stable`
setting to `PreRelease`. That channel can select both candidates and stable
builds. Rollout eligibility applies to both channels.

The Nightly channel enum variant exists in code but is not currently cut as a release flow. For now, do not rely on it.

---

## Interaction with signature verification

Rollout controls eligibility. A client still has to authenticate the final
artifact. Today it verifies a legacy `.sig` against compiled Ed25519 keys and
can fall back to a distinct configured public key.

The release-signing owner confirmed the
[signature migration decision](updater-key-rotation.md#signature-migration-decision)
on 2026-12-12. After implementation, publish both sidecars for B and B+1,
including their candidates. Readers installed by a B candidate or later
require both signatures in `.sig.v2` until the final switch. P candidates
retain the dual reader through promotion. Installing **stable P** switches
subsequent updates to ML-DSA-65 alone, starting with the first candidate
for P+1. Do not advance a client from a P candidate directly to a P+1
candidate. Hold the next release until all supported cohorts have a tested
path across the bridge. Rollout comments cannot change the required profile,
extend legacy acceptance or authorize an invalid signature.

---

## Interaction with D11 automatic rollback

With the default threshold, the startup probe requests rollback on the
third launch after two unsuccessful starts while the pending update marker
is valid. Recovery requires a usable backup and a successful restore.
Under the migration design, the restored reader must enforce the persisted
version, signing and revocation floors. If it cannot, keep it disabled and
use independently authenticated recovery.

See the internal updater hardening design record for the full auto-rollback spec.

---

## Troubleshooting

**Q: I set rollout:5 but every colleague on the team is reporting they got the update.**

Likely cause: your team's `installation_id`s happen to cluster in the low-bucket range due to small sample size. With 5% rollout and a small team, a handful of devices may still be inside the cohort by chance. The hash is deterministic — check that each device's config file has a distinct `installation_id` UUID.

**Q: A user on PreRelease channel says they can't install an RC even though I set rollout:100.**

Check that the RC artifact has the sidecar required by the installed reader.
Today that is `.sig`. During migration, verify the envelope, channel, target,
required signing keys and bridge version as well. Increasing the rollout
percentage cannot repair missing or invalid signatures.

**Q: I edited the rollout percentage but no new users are picking it up.**

Check when the client last polled and whether it has a pending offer. The
default automatic interval is 24 hours. A manual check can fetch the new
percentage sooner.

---

## References

- Spec: internal updater hardening design record
- Implementation: `src-tauri/src/updater/mod.rs::is_eligible_for_rollout`, `parse_rollout_percent`
- Tests: `update_check_respects_rollout_exclusion`, `update_check_without_installation_id_is_excluded`, plus 5 unit tests on the hash + parser functions
- Adjacent docs: `docs/guides/updater-key-rotation.md` and the internal updater hardening design record
