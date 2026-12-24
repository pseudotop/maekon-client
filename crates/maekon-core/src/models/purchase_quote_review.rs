//! Local purchase review contract. Money is expressed in whole Korean won.
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// IPC numbers must remain exactly representable in JavaScript.
pub const MAX_EXACT_INTEGER: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFailure {
    Unreadable,
    TooLarge,
    UnsupportedFormat,
    UnsupportedCurrency,
    UnsupportedUnit,
    MissingEvidence,
    AmbiguousEvidence,
    UntrustedFormula,
    InvalidNumber,
    Overflow,
    CaseMismatch,
    ItemMismatch,
    ArithmeticMismatch,
    InvalidRequest,
    SavedCopyChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum QuantityUnit {
    #[serde(rename = "EA")]
    Each,
    #[serde(rename = "BOX")]
    Box,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CellSource {
    pub sheet: String,
    pub cell: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineSource {
    pub sheet: String,
    pub code: String,
    pub quantity: String,
    pub unit: String,
    pub unit_price: String,
    pub amount: String,
}

#[derive(Debug)]
pub struct DocumentLine {
    pub item_code: String,
    pub unit: QuantityUnit,
    pub quantity: u64,
    pub unit_price: u64,
    pub source: LineSource,
}

impl DocumentLine {
    pub fn amount(&self) -> Result<u64, ReviewFailure> {
        if self.quantity == 0 {
            return Err(ReviewFailure::InvalidNumber);
        }
        if self.quantity > MAX_EXACT_INTEGER || self.unit_price > MAX_EXACT_INTEGER {
            return Err(ReviewFailure::Overflow);
        }
        self.quantity
            .checked_mul(self.unit_price)
            .filter(|v| *v <= MAX_EXACT_INTEGER)
            .ok_or(ReviewFailure::Overflow)
    }
}

#[derive(Debug)]
pub struct ReviewedDocument {
    pub case_id: String,
    pub revision: String,
    pub sha256: String,
    pub lines: Vec<DocumentLine>,
}

#[derive(Debug, Serialize)]
pub struct ReviewedLine {
    pub item_code: String,
    pub unit: QuantityUnit,
    pub quantity: u64,
    pub unit_price: u64,
    pub amount: u64,
    pub request_source: LineSource,
    pub quote_source: LineSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Match,
    Mismatch,
}

#[derive(Debug, Serialize)]
pub struct QuoteReview {
    pub case_id: String,
    pub request_revision: String,
    pub quote_revision: String,
    pub request_sha256: String,
    pub quote_sha256: String,
    pub currency: &'static str,
    pub lines: Vec<ReviewedLine>,
    pub subtotal: u64,
    pub tax: u64,
    pub total: u64,
    pub request_total: u64,
    pub request_total_source: CellSource,
    pub claimed_total: u64,
    pub claimed_total_source: CellSource,
    pub difference: i64,
    pub status: ReviewStatus,
}

/// Native evidence for a single supplier unit price. Never accept this from a renderer.
#[derive(PartialEq, Eq)]
pub struct UnitPriceSource {
    pub case_id: String,
    pub request_revision: String,
    pub quote_revision: String,
    pub request_sha256: String,
    pub quote_sha256: String,
    pub item_code: String,
    pub quantity: u64,
    pub unit: QuantityUnit,
    pub currency: &'static str,
    pub unit_price: u64,
    pub cell: CellSource,
}

impl QuoteReview {
    /// The row index addresses the reviewed quote order, independent of worksheet layout.
    pub fn unit_price_source(&self, index: usize) -> Result<UnitPriceSource, ReviewFailure> {
        if self.status != ReviewStatus::Match || self.claimed_total != self.total {
            return Err(ReviewFailure::ArithmeticMismatch);
        }
        let row = self.lines.get(index).ok_or(ReviewFailure::InvalidRequest)?;
        if self
            .lines
            .iter()
            .filter(|l| l.item_code == row.item_code)
            .count()
            != 1
        {
            return Err(ReviewFailure::AmbiguousEvidence);
        }
        Ok(UnitPriceSource {
            case_id: self.case_id.clone(),
            request_revision: self.request_revision.clone(),
            quote_revision: self.quote_revision.clone(),
            request_sha256: self.request_sha256.clone(),
            quote_sha256: self.quote_sha256.clone(),
            item_code: row.item_code.clone(),
            quantity: row.quantity,
            unit: row.unit,
            currency: self.currency,
            unit_price: row.unit_price,
            cell: CellSource {
                sheet: row.quote_source.sheet.clone(),
                cell: row.quote_source.unit_price.clone(),
            },
        })
    }
}

/// Independently sum source quantities and prices, then round 10% VAT half up.
pub fn totals(lines: &[DocumentLine]) -> Result<(u64, u64, u64), ReviewFailure> {
    if lines.is_empty() {
        return Err(ReviewFailure::MissingEvidence);
    }
    let mut subtotal = 0_u64;
    for line in lines {
        subtotal = subtotal
            .checked_add(line.amount()?)
            .filter(|v| *v <= MAX_EXACT_INTEGER)
            .ok_or(ReviewFailure::Overflow)?;
    }
    let tax = subtotal / 10 + u64::from(subtotal % 10 >= 5);
    let total = subtotal
        .checked_add(tax)
        .filter(|v| *v <= MAX_EXACT_INTEGER)
        .ok_or(ReviewFailure::Overflow)?;
    Ok((subtotal, tax, total))
}

pub fn compare(
    request: ReviewedDocument,
    request_source: CellSource,
    quote: ReviewedDocument,
    claimed: u64,
    claimed_source: CellSource,
) -> Result<QuoteReview, ReviewFailure> {
    if request.case_id != quote.case_id {
        return Err(ReviewFailure::CaseMismatch);
    }
    if claimed > MAX_EXACT_INTEGER {
        return Err(ReviewFailure::Overflow);
    }
    let (_, _, request_total) = totals(&request.lines)?;
    let (subtotal, tax, total) = totals(&quote.lines)?;
    let mut budget = BTreeMap::new();
    for row in request.lines {
        if budget.insert(row.item_code.clone(), row).is_some() {
            return Err(ReviewFailure::AmbiguousEvidence);
        }
    }
    let mut seen = BTreeSet::new();
    let mut lines = Vec::with_capacity(quote.lines.len());
    for row in quote.lines {
        if !seen.insert(row.item_code.clone()) {
            return Err(ReviewFailure::AmbiguousEvidence);
        }
        let original = budget
            .remove(&row.item_code)
            .ok_or(ReviewFailure::ItemMismatch)?;
        if (original.unit, original.quantity, original.unit_price)
            != (row.unit, row.quantity, row.unit_price)
        {
            return Err(ReviewFailure::ItemMismatch);
        }
        lines.push(ReviewedLine {
            amount: row.amount()?,
            item_code: row.item_code,
            unit: row.unit,
            quantity: row.quantity,
            unit_price: row.unit_price,
            request_source: original.source,
            quote_source: row.source,
        });
    }
    if !budget.is_empty() {
        return Err(ReviewFailure::ItemMismatch);
    }
    let difference = claimed as i64 - total as i64;
    Ok(QuoteReview {
        case_id: request.case_id,
        request_revision: request.revision,
        quote_revision: quote.revision,
        request_sha256: request.sha256,
        quote_sha256: quote.sha256,
        currency: "KRW",
        lines,
        subtotal,
        tax,
        total,
        request_total,
        request_total_source: request_source,
        claimed_total: claimed,
        claimed_total_source: claimed_source,
        difference,
        status: if difference == 0 {
            ReviewStatus::Match
        } else {
            ReviewStatus::Mismatch
        },
    })
}

#[cfg(test)]
mod tests;
