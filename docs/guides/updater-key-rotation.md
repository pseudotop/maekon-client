# Updater Key Rotation Runbook

**Audience**: release engineering / security responders.
**Purpose**: procedure for rotating the Ed25519 signing key used by the auto-updater, with distinct flows for scheduled (low urgency) vs compromise (urgent) scenarios.

---

## What ships today

The release job in `.github/workflows/release.yml` decodes `UPDATE_SIGNING_PRIVATE_KEY_B64`
as a 32-byte Ed25519 seed and checks its public key against `TRUSTED_PUBLIC_KEYS`.
After packaging and stapling, it signs the final bytes of each payload. Each
`<artifact>.sig` contains the base64 encoding of a 64-byte detached Ed25519
signature and a newline. There is no algorithm or key identifier on the wire.

Both download paths in `src-tauri/src/updater/install/download.rs` read the first
whitespace-delimited base64 token. In `install/verification.rs`,
`verify_signature_source_with_keys` tries the compiled keys in order. If all fail,
a distinct, nonempty `signature_public_key` from user configuration can also
authorize the update. The v1 and v2 labels in `trusted_keys.rs` identify key
generations. Both use this same legacy format.

The scheduled procedure below rotates keys within this format. The following
design requires separate implementation and review before any release uses it.

## Signature migration decision

**The release-signing owner confirmed the design on 2026-12-12.**
Keep platform signing, notarization, manifest and SHA-256 checks in place.
This decision changes no key, release job or deployed verifier.

### Versioned envelope

Publish a separate binary `<artifact>.sig.v2`. Limit the response to 16 KiB
while streaming, including when the server omits a length. Parse exactly one
envelope. All integers are unsigned and big-endian. Concatenate the fields in
table order without padding. The signed message is every byte through the last
signer descriptor. Append only the signature bytes, in descriptor order.

| Field | Encoding |
|---|---|
| Domain and version | ASCII `MAEKON-UPD`, one zero byte, then `0x02` |
| Profile | One byte, `0x01` for dual or `0x02` for ML-DSA only |
| Release identity | Four strings in order, release tag, release channel (`stable` or `prerelease`), target and artifact basename |
| Payload | 8-byte length followed by the 48-byte SHA-384 digest of the final artifact bytes |
| Signers | One-byte count followed by exactly that many descriptors. Each descriptor contains a one-byte algorithm and a 48-byte key ID. |
| Signatures | Fixed widths from the table below. No suffix or other fields. |

Each string is a 2-byte length in bytes followed by 1–255 ASCII bytes.
Use the exact tag, release classification and platform target selected for
this update. The build and reader share a fixed target-to-filename mapping,
including universal installers. Use the exact basename from that mapping.
Reject path components, control characters, whitespace and alternate encodings.
Compare all four values byte for byte against the expected release. Never
derive the expected target or channel from the envelope itself.

| Algorithm byte | Operation on the signed message | Raw public key | Signature |
|---|---|---|---|
| `0x01` | Ed25519, pure | 32 bytes | 64 bytes |
| `0x02` | ML-DSA-65, pure with empty context | 1,952 bytes | 3,309 bytes |

The key ID is SHA-384 of the algorithm byte followed by the raw public key.
It selects one authorized key for that algorithm, product, channel and target.
Reject an unknown, ambiguous or revoked ID. Trust no key supplied by a download.
Dual means exactly two descriptors, Ed25519 then ML-DSA-65, and **both**
signatures must verify over the same message. ML-DSA only means exactly one
ML-DSA-65 descriptor. Reject unknown versions, profiles, algorithms, counts,
orders, duplicate descriptors, wrong lengths and trailing data before install.
See [FIPS 204, Table 2 and Algorithms 2–3](https://nvlpubs.nist.gov/nistpubs/fips/NIST.FIPS.204.pdf)
and [RFC 8032, section 5.1](https://www.rfc-editor.org/rfc/rfc8032#section-5.1).

### Compatibility and cutover

The installed verifier selects the required profile before fetching signatures.
The release body, server response and rollout percentage cannot relax it.
`B` and `P` are stable release milestones. Each `+1` means the next stable
release. A release candidate (RC) uses the sidecars for its intended stable
version and never advances the stable count.

| Milestone | Release signing | Installed reader behavior |
|---|---|---|
| Before B | Publish the unchanged `.sig`. | Legacy readers verify the raw artifact as today. |
| B and B+1 | Publish both the legacy `.sig` and the dual `.sig.v2` for two stable releases. B installs the first dual reader and its pins. | Pre-B readers use `.sig`. Readers from B require the dual envelope on every subsequent update, even during overlap. |
| B+2 through P | Stop publishing legacy signatures. Publish dual envelopes. P is the last dual-signed bridge and installs the ML-DSA-only policy for subsequent releases. | A dual reader must install P before crossing the final cutover. It cannot accept ML-DSA alone. |
| P+1 onward | Publish ML-DSA-only envelopes. | A reader installed by stable P or later requires exactly the ML-DSA-only profile. |

The first B candidate installs the dual rule. Every P candidate still
installs a dual reader, so it accepts the next dual-signed candidate and
stable P. **Only installing stable P raises the reader's floor to ML-DSA
only.** The first candidate for P+1 already requires that floor. Select the
reader policy from the trusted local build version and persisted floor,
never the candidate's metadata. Bind each artifact to its own tag and
classification, even when a prerelease user installs a stable build.

Choose P no earlier than B+2. Hold the next release if supported clients lack
a tested route across a boundary. Before retiring either format, record the
supported installed versions, bridge availability, successful upgrades and
rollback rehearsals for every platform and channel. Require release-signing
and security approval for each cutover. Retain verified bridge packages for
offline clients. A legacy binary cannot enforce the sunset itself. The current
updater fetches only the latest candidate. It cannot discover a skipped B or P
automatically. Publish a version-specific recovery path and test an explicit
install of each still-trusted bridge when a later release is already current.
If that is impossible, require an independently authenticated reinstall.
Never bootstrap from a compromised signing key.

For a migrated reader, a missing, invalid or unsupported envelope stops the
update. Do not retry with `.sig`, a weaker profile or another key. Enforce a
strictly newer release under the channel's version order and persist the
highest installed version, minimum policy generation and revocations outside
the application rollback image. D11 may restore a verified local backup only
if it can enforce those floors. Otherwise keep the older reader disabled and
require independent recovery. Test rollback across both bridge boundaries.

### Trust anchors

From B, ignore user-supplied `signature_public_key` for authorization, including
values inherited from an older installation. The default keyring is compiled
into the reader. Only an independently authenticated, admin-controlled managed
policy may provision alternate pins for its designated enterprise feed.
Keep that keyring separate from the public feed. Require both roles during the
dual phase. Local configuration, IPC and downloaded metadata cannot add pins,
disable verification, restore a revoked key or lower a policy floor. Block
the managed update if its required policy is invalid, stale or missing.
Require an independent policy verification key. A user-supplied updater key
must never authenticate the policy that provisions its own replacement.

### Release and verification work before activation

1. Add the bounded parser, keyring and version checks to both download paths.
   Verify the bytes actually installed, including the final output of delta
   reconstruction. Preserve existing checksum and download-origin checks.
2. Provision independent signing keys. Update `release.yml` to sign a fixed
   payload list after all byte changes. Exclude checksums and both signature
   sidecars from that list. Sign the raw artifact separately during overlap.
   The envelope's Ed25519 signature covers a different message.
3. Extend `scripts/verify-release-final-bytes.py` and the installer, publisher
   and smoke checks. Independently recompute metadata and digests, check pins
   and every required signature, then compare the uploaded bytes. Before
   the first B candidate, extend the RC asset allowlist and promotion checks
   to handle both sidecars and authenticate the RC under its own profile.
   From B+2, verify the RC envelope without requiring a legacy `.sig`.
   Sign the final stable bytes and identity separately. Stop publication on
   any discrepancy. Keep test keys separate from release keys.
4. Exercise these cases with shared signer and reader fixtures before enabling
   either transition. Record the tested tags and results with the release.

| Test | Required result |
|---|---|
| Valid B and B+1 artifacts, both sidecars | A legacy reader accepts the raw signature. A migrated reader verifies both envelope signatures. |
| Only an unlabelled 64-byte legacy signature, missing envelope or HTTP error | Only a legacy reader with a valid `.sig` can install. Migrated readers stop without fallback. |
| Change a signed algorithm byte, substitute an unknown algorithm or swap signer order | Reject each case, even with an intact legacy signature. |
| Wrong profile, duplicate signer, truncated, oversized or appended bytes | Reject each malformed envelope. |
| Remove or corrupt either dual signature, substitute a key ID or revoke its key | Reject even when the other signature verifies. |
| Change tag, release channel, target, basename, byte count or payload after signing | Reject each mismatch, including a swapped valid envelope from another release. |
| User override, unsigned management policy or enterprise key on the public feed | Reject. Exercise authorized enterprise pins separately as a positive control. |
| ML-DSA only before stable P, dual after stable P, older tag or policy reset after rollback | Reject. Verify stable P to P+1 with ML-DSA only as the positive control. |
| P-rc.1 → P-rc.2 → stable P → (P+1)-rc.1 | Accept two dual-signed updates followed by one ML-DSA-only update. Reject an early switch at either P candidate and a direct jump from a P candidate to a P+1 candidate. |

The release-signing owner confirmed the two-release overlap, dual verification
followed by ML-DSA-65 only, and the managed-key restriction for #14314 on
2026-12-12. Record operational approvals and test evidence before each cutover.

---

## Scheduled rotation (planned, low urgency)

Trigger: periodic hygiene (annual), pre-release of a stable branch, or deprecating an old key that's been in production long enough.

Window: 2 release cycles (~4-6 weeks typical).

### Step 1 — Generate new keypair

Provision the new key pair through the approved signing process. Keep the
seed in the release vault. Never commit it. The rehearsal script generates
disposable test keys and exports only public keys and fixture signatures.

### Step 2 — Add new public key to trusted array

Create a PR that inserts the new key at **position [0]** (top) of `TRUSTED_PUBLIC_KEYS` in `src-tauri/src/updater/trusted_keys.rs`. Keep the old key at position [1]. Comment both entries with introduction date and a unique label for tracking.

Example:

```rust
pub(crate) const TRUSTED_PUBLIC_KEYS: &[&str] = &[
    // Replacement key, record the actual introduction date.
    "BASE64_NEW_KEY_GOES_HERE==",
    // Current production key retained during the overlap.
    "BASE64_OLD_KEY_GOES_HERE==",
];
```

Ship the two-key build signed with the current key so existing installations
can verify it. Confirm acceptance of both keys on that build.

### Step 3 — Switch the CI signing pair

After at least one full cycle of the two-key release, check adoption and
pause publication. Before the first RC signed with the new key, update the
default public key in both `scripts/install.sh` and `scripts/install.ps1`.
Promoting an RC permits only version and release metadata changes, so these
edits must already be in that RC. Keep both public keys in the bridge reader.

Update `UPDATE_SIGNING_PRIVATE_KEY_B64` and `MAEKON_UPDATE_PUBLIC_KEY` together.
Run `scripts/verify-update-signing-keypair.py` to check the pair. Separately
check the compiled pins and both installer defaults. Test the final assets
without any public-key environment override, using `--require-signature`
for the shell installer and `-RequireSignature` for PowerShell. Stop
publication if either rejects the new signature. Keep the same signing pair
from the candidate through stable promotion, which rechecks the candidate.
An old-only reader needs the still-trusted, old-signed bridge or a separately
authenticated installer.

### Step 4 — Remove old key

After ≥ 1 release cycle with the new key active in production, cut a PR removing the old key from the array. Example:

```rust
pub(crate) const TRUSTED_PUBLIC_KEYS: &[&str] = &[
    // Replacement key after retirement checks.
    "BASE64_NEW_KEY_GOES_HERE==",
];
```

Before publishing, test an installation migrated from a configuration with
the old key in `signature_public_key`. The shipped fallback can reauthorize
a key absent from the compiled array. Require the reader to reject the retired
key through both sources and accept the replacement. Hold retirement until
the implementation enforces this rule. Removing the array entry alone is
insufficient.

### Timeline

| Release | Compiled keys | Signing key |
|---|---|---|
| Baseline | Old | Old |
| Bridge | Old and new | Old |
| First switch | Old and new | New |
| After retirement checks | New | New |

---

## Compromise response (urgent)

Trigger: the `UPDATE_SIGNING_PRIVATE_KEY_B64` secret is suspected or confirmed exposed (credential leak, accidental commit to public repo, ex-employee access, etc.). Old-key-signed updates are now untrustworthy, even if the old release assets were authentic at the time of publication.

### Step 1 — Immediate secret rotation

Pause publication, revoke access to the exposed secret and provision a fresh
Ed25519 seed through the approved signing process. Replacing the repository
secret does not invalidate a copied key. Treat every client that still
trusts it as exposed until that trust anchor is removed.

### Step 2 — Prepare a revocation build

Prepare a reviewed change against `main` with the replacement public key as
the sole entry in `TRUSTED_PUBLIC_KEYS`. Require explicit rejection of the
compromised key even when configured as a user override. Verify that a
restored configuration and rollback cannot restore that trust. Until this is
enforced, keep automatic distribution paused and use independent recovery.

```rust
pub(crate) const TRUSTED_PUBLIC_KEYS: &[&str] = &[
    // Sole replacement key after revocation.
    "BASE64_NEW_KEY_GOES_HERE==",
];
```

### Step 3 — Ship the hotfix signed with the new key

Apply the installer pin and verification checks from scheduled step 3,
without the overlap or waiting period. Never promote a candidate signed
by the compromised key. Cut a fresh RC with the replacement pair and keep
that pair through promotion. Use verified signed tags at the approved
`main` tip in the accepted formats (`vX.Y.Z-rc.N` and `vX.Y.Z`). Verify
the published final bytes independently. Only clients that already trust
the replacement can authenticate this release through the updater.

### Step 4 — Stranded-client notification

A client without a previously trusted replacement key cannot authenticate the
hotfix through the compromised key. Verify a fresh installer through an
independent authenticated channel before reinstalling. A checksum published
beside a download can check integrity only. Verify the expected publisher
through platform signing or a verified build attestation bound to the expected
repository, workflow and tag. If neither is available, obtain the digest
through a separately authenticated release contact. Stop if independent
verification is unavailable.

Notify via:
- Release notes on the hotfix (explain the rotation in plain language).
- External channels: GitHub Discussions, Discord/Slack if the project has one, email list if users opted in.
- In-app: if an older client can reach the update check but rejects the signature, display a banner linking to the re-install instructions.

### Step 5 — Audit + post-mortem

- Audit all releases signed with the compromised key between the leak date and Step 1 rotation. Compare artifact checksums against a known-good source (e.g., internal build server) to detect any malicious artifacts.
- Revoke the compromised key at the GitHub repo-secret level (already done in Step 1 but double-check that the old seed is not in any backup location).
- Rotate GitHub token access for any account with repository-secret write permission.
- Document the incident in the internal security review log with timeline, scope, and remediations.

### Key differences from scheduled rotation

| Dimension | Scheduled | Compromise |
|---|---|---|
| Timing | 2 release cycle window | Immediate (hours, not weeks) |
| Old key retention | One overlap with both keys | Revoke immediately, verify all trust sources |
| User impact | Older installations may need a bridge | Stranded clients need independent recovery |
| Coordination | Engineering-led release flow | Security-led incident response |
| Notification | Release notes mention only | Release notes + external channels |

---

## Rehearsal

Run `scripts/rehearse-key-rotation.sh` at least annually with disposable keys.
It outputs a policy fixture, two public keys and two signatures. Independently
verify each signature against the original fixture and its corresponding
32-byte public key. Check that swapped keys and a modified fixture fail.
A successful generator exit alone does not verify the signatures.

Document the rehearsal outcome in a run-log (date, tester, artifact hashes) so the first real rotation isn't the first time the procedure is exercised.

---

## References

- Trust array: `src-tauri/src/updater/trusted_keys.rs`
- Verification in `src-tauri/src/updater/install/verification.rs`
- Final-byte signing and checks in `.github/workflows/release.yml` and `scripts/verify-release-final-bytes.py`
- Rehearsal script: `scripts/rehearse-key-rotation.sh`
- Implementation record: internal updater hardening design and key-rotation plan
- Adjacent: `docs/guides/updater-rollout.md`, `docs/guides/updater-rollback-windows.md`
