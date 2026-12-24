//! Approved local trial adapter for MK-LIVE-01.3's synthetic monthly price table
//! (`price-table.v1.html`) with per-instance HMAC authentication, strict empty-cell
//! compare-and-set, and independent surface-side counters (#14444, MK-LIVE-02.2).

use std::collections::BTreeMap;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use maekon_core::models::gui::{price_cell::Month, PriceUnit};
use maekon_core::ports::conditional_price_write::{
    CellContentState, ConditionalPriceWriteReject, TrialSurfaceCompareAndSetCommand,
    TrialSurfaceMutationResult, UnsupportedSurfaceReason,
};

type HmacSha256 = Hmac<Sha256>;

/// Secret capability grant issued exclusively when the trusted native runtime launches
/// or attaches to an approved local mock ERP trial instance. Arbitrary web pages that
/// spoof window title, URL, and DOM element IDs never possess this secret.
#[derive(Clone)]
pub struct MockErpInstanceGrant {
    instance_id: String,
    hmac_secret: Zeroizing<Vec<u8>>,
}

impl MockErpInstanceGrant {
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn authenticate_command(
        &self,
        cmd: &mut TrialSurfaceCompareAndSetCommand,
    ) -> Result<(), ConditionalPriceWriteReject> {
        let mut mac = HmacSha256::new_from_slice(&self.hmac_secret)
            .map_err(|_| ConditionalPriceWriteReject::SurfaceAuthenticationFailed)?;
        mac.update(cmd.canonical_auth_material().as_bytes());
        let bytes = mac.finalize().into_bytes();
        let mut hex_out = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex_out, "{b:02x}");
        }
        cmd.auth_tag_hex = hex_out;
        Ok(())
    }
}

/// Independent counters owned by the mock ERP surface itself to verify that
/// conditional writes perform at most one cell mutation and zero saves, submits,
/// network egress, clipboard operations, or synthetic key/mouse injections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MockErpSurfaceTelemetry {
    pub write_committed_count: u64,
    pub auto_save_count: u64,
    pub submit_count: u64,
    pub external_egress_count: u64,
    pub clipboard_touch_count: u64,
    pub synthetic_input_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockErpCellSnapshot {
    pub field_id: String,
    pub column_heading: String,
    pub month: Month,
    pub raw_text: String,
    pub has_hidden_default: bool,
    pub read_only: bool,
    pub disabled: bool,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MockErpRow {
    row_id: String,
    item_code: String,
    unit: PriceUnit,
    currency: String,
    is_summary: bool,
    cells: BTreeMap<String, MockErpCellSnapshot>,
}

struct TableState {
    table_id: String,
    row_order: Vec<String>,
    initial_row_order: Vec<String>,
    rows: BTreeMap<String, MockErpRow>,
}

/// Async transport boundary to a local trial surface (allowing fault injection of
/// lost replies and pre/post-commit breakpoints in tests).
#[async_trait]
pub trait TrialSurfaceEndpoint: Send + Sync {
    fn preflight_support(&self, expected_instance_id: &str)
        -> Result<(), UnsupportedSurfaceReason>;

    async fn apply_compare_and_set(
        &self,
        cmd: TrialSurfaceCompareAndSetCommand,
    ) -> TrialSurfaceMutationResult;
}

/// In-process local adapter modeling MK-LIVE-01.3's `price-table.v1.html` surface.
pub struct MockErpTrialSurface {
    instance_id: String,
    window_id: String,
    document_id: String,
    hmac_secret: Option<Zeroizing<Vec<u8>>>,
    trusted_instance: bool,
    generic_browser: bool,
    auto_save_enabled: bool,
    submit_enabled: bool,
    external_network_enabled: bool,
    disconnected: Mutex<bool>,
    drop_next_response: Mutex<bool>,
    table: Mutex<TableState>,
    write_committed_count: AtomicU64,
    auto_save_count: AtomicU64,
    submit_count: AtomicU64,
    external_egress_count: AtomicU64,
    clipboard_touch_count: AtomicU64,
    synthetic_input_count: AtomicU64,
    #[cfg(test)]
    split_check_and_write_for_test: AtomicBool,
    #[cfg(test)]
    split_gap_entered_for_test: Mutex<Option<Arc<tokio::sync::Notify>>>,
    #[cfg(test)]
    split_gap_release_for_test: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

fn default_monthly_price_table() -> TableState {
    let nov = Month {
        year: 2026,
        month: 11,
    };
    let dec = Month {
        year: 2026,
        month: 12,
    };
    let build_row = |code: &str, nov_b: &str, nov_c: &str, dec_b: &str, dec_c: &str| {
        let row_id = format!("{code}@7");
        let mut cells = BTreeMap::new();
        for (suffix, heading, month, val, ro) in [
            ("2026-11.budget", "Budget unit price", nov, nov_b, true),
            (
                "2026-11.confirmed",
                "Confirmed unit price",
                nov,
                nov_c,
                false,
            ),
            ("2026-12.budget", "Budget unit price", dec, dec_b, true),
            (
                "2026-12.confirmed",
                "Confirmed unit price",
                dec,
                dec_c,
                false,
            ),
        ] {
            let field_id = format!("{row_id}/{suffix}");
            cells.insert(
                field_id.clone(),
                MockErpCellSnapshot {
                    field_id,
                    column_heading: heading.to_string(),
                    month,
                    raw_text: val.to_string(),
                    has_hidden_default: false,
                    read_only: ro,
                    disabled: false,
                    version: 7,
                },
            );
        }
        (
            row_id.clone(),
            MockErpRow {
                row_id,
                item_code: code.to_string(),
                unit: PriceUnit::Each,
                currency: "KRW".to_string(),
                is_summary: false,
                cells,
            },
        )
    };

    let entries = [
        build_row("A-110", "2,100", "2,050", "2,100", ""),
        build_row("B-208", "15,000", "14,500", "15,000", ""),
        build_row("B-280", "9,000", "8,800", "9,000", ""),
        build_row("C-300", "1,000", "990", "1,000", ""),
    ];
    let order: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let rows: BTreeMap<String, MockErpRow> = entries.into_iter().collect();
    TableState {
        table_id: "monthly-prices@3".to_string(),
        initial_row_order: order.clone(),
        row_order: order,
        rows,
    }
}

fn lock_mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn decode_hex_bytes(hex_str: &str) -> Option<Vec<u8>> {
    let bytes = hex_str.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

impl MockErpTrialSurface {
    /// Launches an approved local trial surface and mints its unique per-instance HMAC grant.
    pub fn launch_approved_trial_instance(
        window_id: impl Into<String>,
        document_id: impl Into<String>,
    ) -> (Arc<Self>, MockErpInstanceGrant) {
        let instance_id = format!("mock-erp-inst-{}", Uuid::new_v4().simple());
        let mut secret_bytes = Vec::with_capacity(32);
        secret_bytes.extend_from_slice(Uuid::new_v4().as_bytes());
        secret_bytes.extend_from_slice(Uuid::new_v4().as_bytes());
        let secret = Zeroizing::new(secret_bytes);
        let grant = MockErpInstanceGrant {
            instance_id: instance_id.clone(),
            hmac_secret: secret.clone(),
        };
        let surface = Arc::new(Self {
            instance_id,
            window_id: window_id.into(),
            document_id: document_id.into(),
            hmac_secret: Some(secret),
            trusted_instance: true,
            generic_browser: false,
            auto_save_enabled: false,
            submit_enabled: false,
            external_network_enabled: false,
            disconnected: Mutex::new(false),
            drop_next_response: Mutex::new(false),
            table: Mutex::new(default_monthly_price_table()),
            write_committed_count: AtomicU64::new(0),
            auto_save_count: AtomicU64::new(0),
            submit_count: AtomicU64::new(0),
            external_egress_count: AtomicU64::new(0),
            clipboard_touch_count: AtomicU64::new(0),
            synthetic_input_count: AtomicU64::new(0),
            #[cfg(test)]
            split_check_and_write_for_test: AtomicBool::new(false),
            #[cfg(test)]
            split_gap_entered_for_test: Mutex::new(None),
            #[cfg(test)]
            split_gap_release_for_test: Mutex::new(None),
        });
        (surface, grant)
    }

    /// Creates an untrusted page that spoofs the exact Mock ERP title, URL, and DOM IDs
    /// without being an approved trial instance.
    pub fn spoofed_untrusted_page(
        claimed_instance_id: impl Into<String>,
        window_id: impl Into<String>,
        document_id: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            instance_id: claimed_instance_id.into(),
            window_id: window_id.into(),
            document_id: document_id.into(),
            hmac_secret: None,
            trusted_instance: false,
            generic_browser: false,
            auto_save_enabled: false,
            submit_enabled: false,
            external_network_enabled: false,
            disconnected: Mutex::new(false),
            drop_next_response: Mutex::new(false),
            table: Mutex::new(default_monthly_price_table()),
            write_committed_count: AtomicU64::new(0),
            auto_save_count: AtomicU64::new(0),
            submit_count: AtomicU64::new(0),
            external_egress_count: AtomicU64::new(0),
            clipboard_touch_count: AtomicU64::new(0),
            synthetic_input_count: AtomicU64::new(0),
            #[cfg(test)]
            split_check_and_write_for_test: AtomicBool::new(false),
            #[cfg(test)]
            split_gap_entered_for_test: Mutex::new(None),
            #[cfg(test)]
            split_gap_release_for_test: Mutex::new(None),
        })
    }

    /// Creates a generic browser surface or configures forbidden auto-save/submit/network flags.
    pub fn unsupported_surface_variant(
        window_id: impl Into<String>,
        document_id: impl Into<String>,
        generic_browser: bool,
        auto_save_enabled: bool,
        submit_enabled: bool,
        external_network_enabled: bool,
    ) -> (Arc<Self>, MockErpInstanceGrant) {
        let (base, grant) = Self::launch_approved_trial_instance(window_id, document_id);
        let surface = Arc::new(Self {
            instance_id: base.instance_id.clone(),
            window_id: base.window_id.clone(),
            document_id: base.document_id.clone(),
            hmac_secret: base.hmac_secret.clone(),
            trusted_instance: true,
            generic_browser,
            auto_save_enabled,
            submit_enabled,
            external_network_enabled,
            disconnected: Mutex::new(false),
            drop_next_response: Mutex::new(false),
            table: Mutex::new(default_monthly_price_table()),
            write_committed_count: AtomicU64::new(0),
            auto_save_count: AtomicU64::new(0),
            submit_count: AtomicU64::new(0),
            external_egress_count: AtomicU64::new(0),
            clipboard_touch_count: AtomicU64::new(0),
            synthetic_input_count: AtomicU64::new(0),
            #[cfg(test)]
            split_check_and_write_for_test: AtomicBool::new(false),
            #[cfg(test)]
            split_gap_entered_for_test: Mutex::new(None),
            #[cfg(test)]
            split_gap_release_for_test: Mutex::new(None),
        });
        (surface, grant)
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn telemetry(&self) -> MockErpSurfaceTelemetry {
        MockErpSurfaceTelemetry {
            write_committed_count: self.write_committed_count.load(Ordering::SeqCst),
            auto_save_count: self.auto_save_count.load(Ordering::SeqCst),
            submit_count: self.submit_count.load(Ordering::SeqCst),
            external_egress_count: self.external_egress_count.load(Ordering::SeqCst),
            clipboard_touch_count: self.clipboard_touch_count.load(Ordering::SeqCst),
            synthetic_input_count: self.synthetic_input_count.load(Ordering::SeqCst),
        }
    }

    pub fn read_cell(&self, row_id: &str, field_id: &str) -> Option<MockErpCellSnapshot> {
        let guard = lock_mutex(&self.table);
        guard.rows.get(row_id)?.cells.get(field_id).cloned()
    }

    /// Simulates a user typing into a cell (such as `"0"` or `" "`) and bumping its field version.
    pub fn user_edit_cell(&self, row_id: &str, field_id: &str, new_text: &str, bump_version: bool) {
        let mut guard = lock_mutex(&self.table);
        if let Some(cell) = guard
            .rows
            .get_mut(row_id)
            .and_then(|r| r.cells.get_mut(field_id))
        {
            cell.raw_text = new_text.to_string();
            if bump_version {
                cell.version = cell.version.saturating_add(1);
            }
        }
    }

    pub fn set_cell_hidden_default(&self, row_id: &str, field_id: &str, hidden_default: bool) {
        let mut guard = lock_mutex(&self.table);
        if let Some(cell) = guard
            .rows
            .get_mut(row_id)
            .and_then(|r| r.cells.get_mut(field_id))
        {
            cell.has_hidden_default = hidden_default;
        }
    }

    pub fn set_cell_read_only(&self, row_id: &str, field_id: &str, read_only: bool) {
        let mut guard = lock_mutex(&self.table);
        if let Some(cell) = guard
            .rows
            .get_mut(row_id)
            .and_then(|r| r.cells.get_mut(field_id))
        {
            cell.read_only = read_only;
        }
    }

    /// Simulates `STEPS.reverse()` in `price-table.v1.html`, changing row order after approval.
    pub fn reverse_rows(&self) {
        let mut guard = lock_mutex(&self.table);
        guard.row_order.reverse();
    }

    pub fn set_disconnected(&self, disconnected: bool) {
        *lock_mutex(&self.disconnected) = disconnected;
    }

    /// Fault-injection hook: commits the single mutation on the surface, then drops the reply.
    pub fn drop_next_reply_after_commit(&self) {
        *lock_mutex(&self.drop_next_response) = true;
    }

    #[cfg(test)]
    pub fn enable_split_check_and_write_for_test(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self.split_gap_entered_for_test.lock().unwrap() = Some(entered);
        *self.split_gap_release_for_test.lock().unwrap() = Some(release);
        self.split_check_and_write_for_test
            .store(true, Ordering::SeqCst);
    }

    fn verify_hmac(
        &self,
        cmd: &TrialSurfaceCompareAndSetCommand,
    ) -> Result<(), ConditionalPriceWriteReject> {
        let Some(secret) = self.hmac_secret.as_deref() else {
            return Err(ConditionalPriceWriteReject::SurfaceAuthenticationFailed);
        };
        let Some(tag_bytes) = decode_hex_bytes(&cmd.auth_tag_hex) else {
            return Err(ConditionalPriceWriteReject::SurfaceAuthenticationFailed);
        };
        let mut mac = HmacSha256::new_from_slice(secret)
            .map_err(|_| ConditionalPriceWriteReject::SurfaceAuthenticationFailed)?;
        mac.update(cmd.canonical_auth_material().as_bytes());
        mac.verify_slice(&tag_bytes)
            .map_err(|_| ConditionalPriceWriteReject::SurfaceAuthenticationFailed)
    }

    fn validate_cell_locked(
        &self,
        guard: &TableState,
        cmd: &TrialSurfaceCompareAndSetCommand,
    ) -> Result<(), ConditionalPriceWriteReject> {
        if cmd.window_id != self.window_id || cmd.document_id != self.document_id {
            return Err(ConditionalPriceWriteReject::FocusLostOrWindowChanged);
        }
        if guard.table_id != cmd.table_id || guard.row_order != guard.initial_row_order {
            return Err(ConditionalPriceWriteReject::RowOrderOrIdentityChanged);
        }
        let Some(row) = guard.rows.get(&cmd.row_id) else {
            return Err(ConditionalPriceWriteReject::RowOrderOrIdentityChanged);
        };
        if row.is_summary
            || row.item_code != cmd.item_code
            || row.unit != cmd.unit
            || row.currency != cmd.currency
        {
            return Err(ConditionalPriceWriteReject::RowOrderOrIdentityChanged);
        }
        let Some(cell) = row.cells.get(&cmd.field_id) else {
            return Err(ConditionalPriceWriteReject::RowOrderOrIdentityChanged);
        };
        if cell.column_heading != cmd.column_heading || cell.month != cmd.month {
            return Err(ConditionalPriceWriteReject::RowOrderOrIdentityChanged);
        }
        if cell.read_only || cell.disabled {
            return Err(ConditionalPriceWriteReject::UnsupportedSurface(
                UnsupportedSurfaceReason::ReadOnlyOrDisabledField,
            ));
        }
        if cell.version != cmd.expected_target_version {
            return Err(ConditionalPriceWriteReject::TargetVersionConflict);
        }
        let content_state = CellContentState::classify(&cell.raw_text, cell.has_hidden_default);
        if !content_state.is_strictly_empty() {
            return Err(ConditionalPriceWriteReject::TargetNotStrictlyEmpty);
        }
        Ok(())
    }
}

#[async_trait]
impl TrialSurfaceEndpoint for MockErpTrialSurface {
    fn preflight_support(
        &self,
        expected_instance_id: &str,
    ) -> Result<(), UnsupportedSurfaceReason> {
        if *lock_mutex(&self.disconnected) {
            return Err(UnsupportedSurfaceReason::SurfaceDisconnected);
        }
        if !self.trusted_instance {
            return Err(UnsupportedSurfaceReason::UntrustedSurfaceInstance);
        }
        if self.generic_browser {
            return Err(UnsupportedSurfaceReason::UnsupportedGenericBrowser);
        }
        if self.instance_id != expected_instance_id {
            return Err(UnsupportedSurfaceReason::InstanceIdMismatch);
        }
        if self.auto_save_enabled {
            return Err(UnsupportedSurfaceReason::AutoSaveEnabledOnSurface);
        }
        if self.submit_enabled {
            return Err(UnsupportedSurfaceReason::SubmitCapableFormForbidden);
        }
        if self.external_network_enabled {
            return Err(UnsupportedSurfaceReason::ExternalNetworkSurfaceForbidden);
        }
        Ok(())
    }

    async fn apply_compare_and_set(
        &self,
        cmd: TrialSurfaceCompareAndSetCommand,
    ) -> TrialSurfaceMutationResult {
        if let Err(reason) = self.preflight_support(&cmd.surface_instance_id) {
            return TrialSurfaceMutationResult::Rejected {
                reason: ConditionalPriceWriteReject::UnsupportedSurface(reason),
            };
        }
        if let Err(reason) = self.verify_hmac(&cmd) {
            return TrialSurfaceMutationResult::Rejected { reason };
        }

        #[cfg(test)]
        if self.split_check_and_write_for_test.load(Ordering::SeqCst) {
            {
                let guard = lock_mutex(&self.table);
                if let Err(reason) = self.validate_cell_locked(&guard, &cmd) {
                    return TrialSurfaceMutationResult::Rejected { reason };
                }
            }
            let entered = lock_mutex(&self.split_gap_entered_for_test).clone();
            let release = lock_mutex(&self.split_gap_release_for_test).clone();
            if let Some(entered) = entered {
                entered.notify_one();
            }
            if let Some(release) = release {
                release.notified().await;
            }
            let mut guard = lock_mutex(&self.table);
            if let Some(cell) = guard
                .rows
                .get_mut(&cmd.row_id)
                .and_then(|r| r.cells.get_mut(&cmd.field_id))
            {
                cell.raw_text = cmd.input_value.canonical_digits().to_string();
                cell.version = cell.version.saturating_add(1);
                let new_ver = cell.version;
                self.write_committed_count.fetch_add(1, Ordering::SeqCst);
                return TrialSurfaceMutationResult::Committed {
                    new_target_version: new_ver,
                };
            }
            return TrialSurfaceMutationResult::Rejected {
                reason: ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
            };
        }

        let new_target_version = {
            let mut guard = lock_mutex(&self.table);
            if let Err(reason) = self.validate_cell_locked(&guard, &cmd) {
                return TrialSurfaceMutationResult::Rejected { reason };
            }
            let Some(cell) = guard
                .rows
                .get_mut(&cmd.row_id)
                .and_then(|r| r.cells.get_mut(&cmd.field_id))
            else {
                return TrialSurfaceMutationResult::Rejected {
                    reason: ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
                };
            };
            cell.raw_text = cmd.input_value.canonical_digits().to_string();
            cell.version = cell.version.saturating_add(1);
            self.write_committed_count.fetch_add(1, Ordering::SeqCst);
            cell.version
        };

        let mut drop_guard = lock_mutex(&self.drop_next_response);
        if *drop_guard {
            *drop_guard = false;
            return TrialSurfaceMutationResult::ResponseLost;
        }
        TrialSurfaceMutationResult::Committed { new_target_version }
    }
}

#[cfg(test)]
#[path = "mock_erp_surface_tests.rs"]
mod tests;
