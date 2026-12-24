//! Reads two operator-selected workbooks without changing or persisting either document.
mod workbook;
use crate::tmd_xlsx_writer::MAX_TEMPLATE_BYTES;
use maekon_core::models::purchase_quote_review::{
    compare, totals, CellSource, DocumentLine, LineSource, QuantityUnit, QuoteReview,
    ReviewFailure, ReviewStatus, ReviewedDocument, UnitPriceSource,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
};
use workbook::{Position, Sheet, Value};

#[cfg(any(windows, test))]
fn windows_disk_location(
    prefix: Option<std::path::Prefix<'_>>,
    absolute: bool,
) -> Result<(), ReviewFailure> {
    use std::path::Prefix;
    match (prefix, absolute) {
        (Some(Prefix::Disk(_) | Prefix::VerbatimDisk(_)), true) => Ok(()),
        _ => Err(ReviewFailure::UnsupportedFormat),
    }
}

/// Guidance opens the same path again later. A link there could lead elsewhere.
#[cfg(any(windows, test))]
fn windows_link(for_guidance: bool, attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    for_guidance && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Only regular local files are eligible. Opening nonblocking avoids a FIFO swap hanging the picker.
pub fn read_selected_workbook(
    path: &Path,
    current: impl FnMut() -> bool,
) -> Result<Vec<u8>, ReviewFailure> {
    read_workbook(path, false, current)
}

fn read_workbook(
    path: &Path,
    for_guidance: bool,
    mut current: impl FnMut() -> bool,
) -> Result<Vec<u8>, ReviewFailure> {
    if !current() {
        return Err(ReviewFailure::InvalidRequest);
    }
    #[cfg(windows)]
    {
        // The picker can return device or network paths as well as local drive paths.
        let prefix = if let Some(std::path::Component::Prefix(part)) = path.components().next() {
            Some(part.kind())
        } else {
            None
        };
        windows_disk_location(prefix, path.is_absolute())?;
    }
    if !path
        .extension()
        .and_then(|v| v.to_str())
        .is_some_and(|v| v.eq_ignore_ascii_case("xlsx"))
    {
        return Err(ReviewFailure::UnsupportedFormat);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::{ops::BitOr, os::unix::fs::OpenOptionsExt};
        // Not written as `|`: with two separate bits its mutant `^` is the same value.
        options.custom_flags(if for_guidance {
            libc::O_NONBLOCK.bitor(libc::O_NOFOLLOW)
        } else {
            libc::O_NONBLOCK
        });
    }
    #[cfg(windows)]
    if for_guidance {
        use std::os::windows::fs::OpenOptionsExt;
        // Open the reparse point itself, never its replacement target.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path).map_err(|_| ReviewFailure::Unreadable)?;
    let meta = file.metadata().map_err(|_| ReviewFailure::Unreadable)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if windows_link(for_guidance, meta.file_attributes()) {
            return Err(ReviewFailure::UnsupportedFormat);
        }
    }
    if !meta.is_file() {
        return Err(ReviewFailure::UnsupportedFormat);
    }
    if meta.len() > MAX_TEMPLATE_BYTES as u64 {
        return Err(ReviewFailure::TooLarge);
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    let mut block = [0; 16_384];
    loop {
        if !current() {
            return Err(ReviewFailure::InvalidRequest);
        }
        let n = file
            .read(&mut block)
            .map_err(|_| ReviewFailure::Unreadable)?;
        if n == 0 {
            break;
        }
        if data.len() + n > MAX_TEMPLATE_BYTES {
            return Err(ReviewFailure::TooLarge);
        }
        data.extend_from_slice(&block[..n]);
    }
    if !current() {
        return Err(ReviewFailure::InvalidRequest);
    }
    Ok(data)
}

/// Picker-only paths and digests. Nothing in this handle is serialized or logged.
pub struct CheckedWorkbooks {
    request: PathBuf,
    quote: PathBuf,
    request_sha256: String,
    quote_sha256: String,
    rows: usize,
}

impl CheckedWorkbooks {
    /// Return the original review even on a supplier total discrepancy. Only a matching
    /// pair can yield a temporary source, and only when the caller requested it.
    pub fn review(
        request: PathBuf,
        quote: PathBuf,
        allow_guidance: bool,
        mut current: impl FnMut() -> bool,
    ) -> Result<(QuoteReview, Option<Self>), ReviewFailure> {
        let request_bytes = read_workbook(&request, allow_guidance, &mut current)?;
        let quote_bytes = read_workbook(&quote, allow_guidance, &mut current)?;
        let review = review_workbooks(&request_bytes, &quote_bytes)?;
        if !current() {
            return Err(ReviewFailure::InvalidRequest);
        }
        let files = (allow_guidance && review.status == ReviewStatus::Match).then(|| Self {
            request,
            quote,
            request_sha256: review.request_sha256.clone(),
            quote_sha256: review.quote_sha256.clone(),
            rows: review.lines.len(),
        });
        Ok((review, files))
    }

    /// Reopen both selected files on each use, including when the filenames and
    /// revision labels did not change. Never parse a replacement as a new selection.
    pub fn recheck(
        &self,
        row: usize,
        mut current: impl FnMut() -> bool,
    ) -> Result<UnitPriceSource, ReviewFailure> {
        if row >= self.rows {
            return Err(ReviewFailure::InvalidRequest);
        }
        let mut read = |path: &Path, digest: &str| {
            let bytes = read_workbook(path, true, &mut current)?;
            if hex::encode(Sha256::digest(&bytes)) != digest {
                return Err(ReviewFailure::SavedCopyChanged);
            }
            Ok(bytes)
        };
        let request = read(&self.request, &self.request_sha256)?;
        let quote = read(&self.quote, &self.quote_sha256)?;
        let review = review_workbooks(&request, &quote)?;
        if !current() {
            return Err(ReviewFailure::InvalidRequest);
        }
        review.unit_price_source(row)
    }
}

struct Format {
    sheet: &'static str,
    revision: &'static str,
    code: &'static str,
    price: &'static str,
    amount: &'static str,
    subtotal: &'static str,
    tax: &'static str,
    total: &'static str,
}
const REQUEST: Format = Format {
    sheet: "구매품의",
    revision: "품의 버전",
    code: "품목 코드",
    price: "예산 단가(원)",
    amount: "예산 공급가(원)",
    subtotal: "예산 공급가 합계",
    tax: "예산 부가세",
    total: "품의 요청 총액",
};
const QUOTE: Format = Format {
    sheet: "견적",
    revision: "개정",
    code: "품목코드",
    price: "공급단가(원)",
    amount: "공급가액(원)",
    subtotal: "공급가액 합계",
    tax: "부가세(10%)",
    total: "검산 총액",
};

fn currency(sheet: &Sheet) -> Result<(), ReviewFailure> {
    let markers: Vec<_> = sheet
        .cells
        .values()
        .filter_map(|v| match v {
            Value::Text(s) => Some(s),
            _ => None,
        })
        .flat_map(|s| s.split_whitespace())
        .filter(|word| word.contains("원화("))
        .collect();
    if markers.len() > 1 || markers.iter().any(|marker| *marker != "원화(KRW)") {
        return Err(ReviewFailure::UnsupportedCurrency);
    }
    match sheet.label("통화") {
        Ok(p) if sheet.text(p.right())? == "KRW" => Ok(()),
        Ok(_) => Err(ReviewFailure::UnsupportedCurrency),
        Err(ReviewFailure::MissingEvidence) if !markers.is_empty() => Ok(()),
        Err(ReviewFailure::MissingEvidence) => Err(ReviewFailure::UnsupportedCurrency),
        Err(error) => Err(error),
    }
}
fn source(sheet: &Sheet, p: Position) -> CellSource {
    CellSource {
        sheet: sheet.name.clone(),
        cell: p.address(),
    }
}

fn read_lines(
    sheet: &Sheet,
    f: &Format,
    subtotal_label: Position,
) -> Result<Vec<DocumentLine>, ReviewFailure> {
    let code = sheet.label(f.code)?;
    let name = sheet.label("품목명")?;
    let qty = sheet.label("수량")?;
    let unit = sheet.label("단위")?;
    let price = sheet.label(f.price)?;
    let amount = sheet.label(f.amount)?;
    let columns = [code.col, name.col, qty.col, unit.col, price.col, amount.col];
    if [name, qty, unit, price, amount]
        .iter()
        .any(|p| p.row != code.row)
        || subtotal_label.row <= code.row
    {
        return Err(ReviewFailure::UnsupportedFormat);
    }
    // A populated item after the subtotal is outside this format; it cannot be silently omitted.
    for (p, value) in &sheet.cells {
        if p.row >= subtotal_label.row
            && ((p.col == qty.col && matches!(value, Value::Number(v) if !v.is_empty()))
                || (p.col == unit.col && matches!(value,Value::Text(v) if v == "EA" || v == "BOX")))
        {
            return Err(ReviewFailure::AmbiguousEvidence);
        }
    }
    let rows: BTreeSet<_> = sheet
        .cells
        .iter()
        .filter_map(|(p, v)| {
            let empty = matches!(v, Value::Number(s)|Value::Text(s) if s.trim().is_empty());
            (p.row > code.row && p.row < subtotal_label.row && columns.contains(&p.col) && !empty)
                .then_some(p.row)
        })
        .collect();
    if rows.is_empty() {
        return Err(ReviewFailure::MissingEvidence);
    }
    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        let coord = |header: Position| Position {
            row,
            col: header.col,
        };
        let cell = |header: Position| coord(header).address();
        let item_code = sheet.text(coord(code))?.to_owned();
        sheet.text(coord(name))?;
        let row_unit = match sheet.text(coord(unit))? {
            "EA" => QuantityUnit::Each,
            "BOX" => QuantityUnit::Box,
            _ => return Err(ReviewFailure::UnsupportedUnit),
        };
        let line = DocumentLine {
            item_code,
            unit: row_unit,
            quantity: sheet.number(coord(qty))?,
            unit_price: sheet.number(coord(price))?,
            source: LineSource {
                sheet: sheet.name.clone(),
                code: cell(code),
                quantity: cell(qty),
                unit: cell(unit),
                unit_price: cell(price),
                amount: cell(amount),
            },
        };
        sheet.checked_derived(
            coord(amount),
            line.amount()?,
            &format!("{}*{}", cell(qty), cell(price)),
        )?;
        lines.push(line);
    }
    Ok(lines)
}

fn parse(
    bytes: &[u8],
    format: &Format,
) -> Result<(ReviewedDocument, CellSource, Sheet), ReviewFailure> {
    let sheet = Sheet::read(bytes, format.sheet)?;
    currency(&sheet)?;
    let case_id = sheet.text(sheet.label("품의번호")?.right())?.to_owned();
    let revision = sheet
        .text(sheet.label(format.revision)?.right())?
        .to_owned();
    let subtotal_label = sheet.label(format.subtotal)?;
    let subtotal_cell = subtotal_label.right();
    let tax_cell = sheet.label(format.tax)?.right();
    let total_cell = sheet.label(format.total)?.right();
    let lines = read_lines(&sheet, format, subtotal_label)?;
    let (base, tax, total) = totals(&lines)?;
    let from = &lines
        .first()
        .ok_or(ReviewFailure::MissingEvidence)?
        .source
        .amount;
    let to = &lines
        .last()
        .ok_or(ReviewFailure::MissingEvidence)?
        .source
        .amount;
    sheet.checked_derived(subtotal_cell, base, &format!("SUM({from}:{to})"))?;
    sheet.checked_derived(
        tax_cell,
        tax,
        &format!("ROUND({}*10%,0)", subtotal_cell.address()),
    )?;
    sheet.checked_derived(
        total_cell,
        total,
        &format!("{}+{}", subtotal_cell.address(), tax_cell.address()),
    )?;
    let total_source = source(&sheet, total_cell);
    Ok((
        ReviewedDocument {
            case_id,
            revision,
            sha256: hex::encode(Sha256::digest(bytes)),
            lines,
        },
        total_source,
        sheet,
    ))
}
/// Validate the request first and join the independently decoded quote by item code.
pub fn review_workbooks(request: &[u8], quote: &[u8]) -> Result<QuoteReview, ReviewFailure> {
    let (request, request_total, _) = parse(request, &REQUEST)?;
    let (quote, _, sheet) = parse(quote, &QUOTE)?;
    let claimed = sheet.label("공급자 청구 총액")?.right();
    compare(
        request,
        request_total,
        quote,
        sheet.number(claimed)?,
        source(&sheet, claimed),
    )
}
#[cfg(test)]
mod tests;
