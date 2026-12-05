//! Bounded read-only projection of typed cells. Formula caches are never authoritative.
use crate::tmd_xlsx_writer as xlsx;
use maekon_core::models::purchase_quote_review::{ReviewFailure, MAX_EXACT_INTEGER};
use quick_xml::events::Event;
use std::{collections::BTreeMap, io::Cursor};
use zip::ZipArchive;

const MAX_CELLS: usize = 24_000;
const MAX_XML: usize = 2 * 1024 * 1024;
#[derive(Debug)]
pub(super) enum Value {
    Text(String),
    Number(String),
    Formula(String),
    Other,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Position {
    pub row: u32,
    pub col: u32,
}
impl Position {
    pub fn address(self) -> String {
        format!("{}{}", xlsx::column_name(self.col), self.row)
    }
    pub fn right(self) -> Self {
        Self {
            col: self.col + 1,
            ..self
        }
    }
}

pub(super) struct Sheet {
    pub name: String,
    pub cells: BTreeMap<Position, Value>,
}

fn failure(err: xlsx::XlsxWriterError) -> ReviewFailure {
    use xlsx::XlsxWriterError::*;
    match err {
        TemplateTooLarge { .. } | DecompressedTooLarge { .. } | TooManyEntries { .. } => {
            ReviewFailure::TooLarge
        }
        DuplicateZipMember(_) => ReviewFailure::AmbiguousEvidence,
        _ => ReviewFailure::UnsupportedFormat,
    }
}
fn bounded(xml: &[u8]) -> Result<&[u8], ReviewFailure> {
    if xml.len() > MAX_XML {
        return Err(ReviewFailure::TooLarge);
    }
    Ok(xml)
}
fn typed_cell(
    start: &quick_xml::events::BytesStart<'_>,
    body: &[Event<'static>],
    strings: &[String],
) -> Result<Value, ReviewFailure> {
    let mut depth = 0usize;
    let mut formula = false;
    let mut cached = false;
    let mut inline = false;
    for event in body {
        match event {
            Event::Start(s) | Event::Empty(s) => {
                let name = s.name();
                let tag = xlsx::local_name(name.as_ref());
                if depth == 0 {
                    let seen = match tag {
                        "f" => &mut formula,
                        "v" => &mut cached,
                        "is" => &mut inline,
                        _ => return Err(ReviewFailure::UnsupportedFormat),
                    };
                    if *seen {
                        return Err(ReviewFailure::AmbiguousEvidence);
                    }
                    *seen = true;
                } else if !inline || matches!(tag, "c" | "f" | "v" | "is") {
                    return Err(ReviewFailure::UnsupportedFormat);
                }
                depth += usize::from(matches!(event, Event::Start(_)));
            }
            Event::End(_) => {
                depth = depth
                    .checked_sub(1)
                    .ok_or(ReviewFailure::UnsupportedFormat)?;
            }
            _ => {}
        }
    }
    if inline && (cached || formula) {
        return Err(ReviewFailure::AmbiguousEvidence);
    }
    if formula {
        return Ok(Value::Formula(
            xlsx::text_nodes(body, "f").map_err(failure)?,
        ));
    }
    let kind = xlsx::event_attribute(start, "t")
        .map_err(failure)?
        .unwrap_or_default();
    if inline && kind != "inlineStr" {
        return Err(ReviewFailure::UnsupportedFormat);
    }
    let value = xlsx::cell_text(start, body, strings).map_err(failure)?;
    Ok(match kind.as_str() {
        "s" | "inlineStr" | "str" => Value::Text(value),
        "" | "n" => Value::Number(value),
        _ => Value::Other,
    })
}
impl Sheet {
    pub fn read(bytes: &[u8], sheet: &str) -> Result<Self, ReviewFailure> {
        if bytes.is_empty() {
            return Err(ReviewFailure::MissingEvidence);
        }
        xlsx::validate_archive(bytes).map_err(failure)?;
        let mut archive =
            ZipArchive::new(Cursor::new(bytes)).map_err(|_| ReviewFailure::UnsupportedFormat)?;
        let mut budget = xlsx::PartReadBudget::new();
        let book = xlsx::read_required_part(&mut archive, "xl/workbook.xml", &mut budget)
            .map_err(failure)?;
        let rels =
            xlsx::read_required_part(&mut archive, "xl/_rels/workbook.xml.rels", &mut budget)
                .map_err(failure)?;
        let names = xlsx::workbook_sheet_names(bounded(&book)?).map_err(failure)?;
        if names.iter().filter(|n| *n == sheet).count() != 1 {
            return Err(ReviewFailure::UnsupportedFormat);
        }
        let path = xlsx::resolve_worksheet_part(&book, bounded(&rels)?, sheet).map_err(failure)?;
        let shared = xlsx::read_optional_part(&mut archive, "xl/sharedStrings.xml", &mut budget)
            .map_err(failure)?;
        let strings = match shared {
            Some(s) => xlsx::parse_shared_strings(bounded(&s)?).map_err(failure)?,
            None => Vec::new(),
        };
        let xml = xlsx::read_required_part(&mut archive, &path, &mut budget).map_err(failure)?;
        Self::from_xml(sheet, bounded(&xml)?, &strings)
    }
    fn from_xml(name: &str, xml: &[u8], strings: &[String]) -> Result<Self, ReviewFailure> {
        let events = xlsx::parse_xml_events(xml, "worksheet").map_err(failure)?;
        let mut cells = BTreeMap::new();
        let mut expanded_bytes = 0usize;
        let mut remaining = events.as_slice();
        let mut depth = 0usize;
        let mut worksheet_seen = false;
        let mut data_seen = false;
        let mut in_data = false;
        let mut row_number = None;
        while let Some((event, tail)) = remaining.split_first() {
            let elements = remaining;
            remaining = tail;
            let start = match event {
                Event::Start(start) | Event::Empty(start) => start,
                Event::End(end) => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or(ReviewFailure::UnsupportedFormat)?;
                    match xlsx::local_name(end.name().as_ref()) {
                        "row" => row_number = None,
                        "sheetData" => in_data = false,
                        _ => {}
                    }
                    continue;
                }
                _ => continue,
            };
            let element = start.name();
            let tag = xlsx::local_name(element.as_ref());
            let empty = matches!(event, Event::Empty(_));
            if depth == 0 {
                if tag != "worksheet" || worksheet_seen {
                    return Err(ReviewFailure::UnsupportedFormat);
                }
                worksheet_seen = true;
            }
            match tag {
                "sheetData" => {
                    if depth != 1 || data_seen {
                        return Err(ReviewFailure::UnsupportedFormat);
                    }
                    data_seen = true;
                    in_data = !empty;
                }
                "row" => {
                    if depth != 2 || !in_data {
                        return Err(ReviewFailure::UnsupportedFormat);
                    }
                    let raw = xlsx::event_attribute(start, "r").map_err(failure)?;
                    let number = raw
                        .as_deref()
                        .and_then(|n| n.parse::<u32>().ok())
                        .filter(|n| (1..=1_048_576).contains(n))
                        .ok_or(ReviewFailure::UnsupportedFormat)?;
                    row_number = (!empty).then_some(number);
                }
                "c" if depth != 3 || row_number.is_none() => {
                    return Err(ReviewFailure::UnsupportedFormat);
                }
                _ => {}
            }
            if tag != "c" {
                depth += usize::from(!empty);
                continue;
            }
            if cells.len() >= MAX_CELLS {
                return Err(ReviewFailure::TooLarge);
            }
            let addr = xlsx::event_attribute(start, "r")
                .map_err(failure)?
                .ok_or(ReviewFailure::MissingEvidence)?;
            let (col, row) = xlsx::parse_cell_reference(&addr).map_err(failure)?;
            if Some(row) != row_number {
                return Err(ReviewFailure::UnsupportedFormat);
            }
            let body: &[_] = if empty {
                &[]
            } else {
                let end = xlsx::matching_end(elements, 0, "c").map_err(failure)?;
                // The tail starts after the open tag. Its first 'end' events include the close tag.
                let (cell, after) = tail.split_at(end);
                remaining = after;
                cell.split_last().ok_or(ReviewFailure::UnsupportedFormat)?.1
            };
            let value = typed_cell(start, body, strings)?;
            if let Value::Text(text) | Value::Number(text) | Value::Formula(text) = &value {
                if text.len() > 4096 {
                    return Err(ReviewFailure::TooLarge);
                }
                expanded_bytes += text.len();
                if expanded_bytes > MAX_XML {
                    return Err(ReviewFailure::TooLarge);
                }
            }
            if cells.insert(Position { row, col }, value).is_some() {
                return Err(ReviewFailure::AmbiguousEvidence);
            }
        }
        if depth != 0 || !data_seen {
            return Err(ReviewFailure::UnsupportedFormat);
        }
        Ok(Self {
            name: name.to_owned(),
            cells,
        })
    }
    pub fn label(&self, label: &str) -> Result<Position, ReviewFailure> {
        let mut matches = self.cells.iter().filter_map(|(p, v)| match v {
            Value::Text(t) if t.trim() == label => Some(*p),
            _ => None,
        });
        let pos = matches.next().ok_or(ReviewFailure::MissingEvidence)?;
        if matches.next().is_some() {
            return Err(ReviewFailure::AmbiguousEvidence);
        }
        Ok(pos)
    }
    pub fn value(&self, at: Position) -> Result<&Value, ReviewFailure> {
        self.cells.get(&at).ok_or(ReviewFailure::MissingEvidence)
    }
    pub fn text(&self, at: Position) -> Result<&str, ReviewFailure> {
        match self.value(at)? {
            Value::Text(s)
                if !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control) =>
            {
                Ok(s.trim())
            }
            Value::Formula(_) => Err(ReviewFailure::UntrustedFormula),
            _ => Err(ReviewFailure::MissingEvidence),
        }
    }
    pub fn number(&self, at: Position) -> Result<u64, ReviewFailure> {
        let raw = match self.value(at)? {
            Value::Number(s) if s.is_empty() => return Err(ReviewFailure::MissingEvidence),
            Value::Number(s) => s,
            Value::Formula(_) => return Err(ReviewFailure::UntrustedFormula),
            _ => return Err(ReviewFailure::InvalidNumber),
        };
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ReviewFailure::InvalidNumber);
        }
        raw.parse::<u64>()
            .ok()
            .filter(|v| *v <= MAX_EXACT_INTEGER)
            .ok_or(ReviewFailure::Overflow)
    }
    pub fn checked_derived(
        &self,
        at: Position,
        expected: u64,
        formula: &str,
    ) -> Result<(), ReviewFailure> {
        match self.value(at)? {
            Value::Formula(expr) => {
                // Only the displayed, bounded formula grammar is supported; never evaluate workbook code.
                let actual = expr
                    .trim()
                    .strip_prefix('=')
                    .unwrap_or(expr.trim())
                    .to_ascii_uppercase();
                if actual == formula {
                    Ok(())
                } else {
                    Err(ReviewFailure::UntrustedFormula)
                }
            }
            _ if self.number(at)? == expected => Ok(()),
            _ => Err(ReviewFailure::ArithmeticMismatch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_xml(xml: &str) -> Result<Sheet, ReviewFailure> {
        Sheet::from_xml("test", xml.as_bytes(), &[])
    }

    fn row(body: &str) -> String {
        format!(r#"<worksheet><sheetData><row r="1">{body}</row></sheetData></worksheet>"#)
    }

    #[test]
    fn typed_cells_preserve_text_numbers_formulas_and_empty_or_unknown_kinds() {
        let xml = row(r#"<c r="A1" t="inlineStr"><is><r><t>hello</t></r></is></c>
            <c r="B1"><v>7</v></c><c r="C1"><f>1+2</f><v>89</v></c>
            <c r="D1" t="s"><v>0</v></c><c r="E1" t="b"><v>1</v></c><c r="F1"/>"#);
        let sheet = Sheet::from_xml("test", xml.as_bytes(), &["shared".into()]).unwrap();
        let at = |col| Position { row: 1, col };
        assert_eq!(sheet.text(at(1)), Ok("hello"));
        assert_eq!(sheet.number(at(2)), Ok(7));
        assert_eq!(sheet.text(at(3)), Err(ReviewFailure::UntrustedFormula));
        assert_eq!(sheet.number(at(3)), Err(ReviewFailure::UntrustedFormula));
        assert_eq!(sheet.checked_derived(at(3), 3, "1+2"), Ok(()));
        assert_eq!(sheet.text(at(4)), Ok("shared"));
        assert!(matches!(sheet.value(at(5)), Ok(Value::Other)));
        assert_eq!(sheet.number(at(6)), Err(ReviewFailure::MissingEvidence));
        assert_eq!(sheet.text(at(7)), Err(ReviewFailure::MissingEvidence));
    }

    #[test]
    fn ambiguous_and_misnested_cell_values_have_distinct_failures() {
        for (kind, body, err) in [
            ("n", "<v>1</v><v>2</v>", ReviewFailure::AmbiguousEvidence),
            ("n", "<f>A1</f><f>B1</f>", ReviewFailure::AmbiguousEvidence),
            ("inlineStr", "<is/><is/>", ReviewFailure::AmbiguousEvidence),
            (
                "inlineStr",
                "<is/><v>1</v>",
                ReviewFailure::AmbiguousEvidence,
            ),
            (
                "inlineStr",
                "<f>A1</f><is/>",
                ReviewFailure::AmbiguousEvidence,
            ),
            ("n", "<is><t>1</t></is>", ReviewFailure::UnsupportedFormat),
            ("n", "<v><t>1</t></v>", ReviewFailure::UnsupportedFormat),
            (
                "inlineStr",
                "<is><v>1</v></is>",
                ReviewFailure::UnsupportedFormat,
            ),
            ("n", "<unrecognized/>", ReviewFailure::UnsupportedFormat),
        ] {
            let xml = row(&format!(r#"<c r="A1" t="{kind}">{body}</c>"#));
            assert_eq!(check_xml(&xml).err(), Some(err), "{body}");
        }
    }

    #[test]
    fn worksheet_rows_and_cells_belong_to_their_declared_parent() {
        let empty =
            check_xml("<worksheet><sheetData/></worksheet>").expect("valid empty worksheet");
        assert_eq!(empty.name, "test");
        assert!(empty.cells.is_empty());
        for (xml, err) in [
            (
                "<other><sheetData/></other>",
                ReviewFailure::UnsupportedFormat,
            ),
            ("<worksheet/>", ReviewFailure::UnsupportedFormat),
            (
                "<worksheet><sheetData/></worksheet><worksheet/>",
                ReviewFailure::UnsupportedFormat,
            ),
            (
                "<worksheet><ext><sheetData/></ext></worksheet>",
                ReviewFailure::UnsupportedFormat,
            ),
            (
                "<worksheet><sheetData/><sheetData/></worksheet>",
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><row r="1"/></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData></sheetData><ext><row r="1"/></ext></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><ext><row r="1"/></ext></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1"></row><ext><c r="A1"/></ext></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1"/><ext><c r="A1"/></ext></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1"><ext><c r="A1"/></ext></row></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1"><c r="A2"/></row></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1"><c/></row></sheetData></worksheet>"#,
                ReviewFailure::MissingEvidence,
            ),
            (
                r#"<worksheet><sheetData><row r="0"/></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1048577"/></sheetData></worksheet>"#,
                ReviewFailure::UnsupportedFormat,
            ),
            (
                r#"<worksheet><sheetData><row r="1"><c r="A1"/><c r="A1"/></row></sheetData></worksheet>"#,
                ReviewFailure::AmbiguousEvidence,
            ),
            ("<worksheet><sheetData>", ReviewFailure::UnsupportedFormat),
        ] {
            assert_eq!(check_xml(xml).err(), Some(err), "{xml}");
        }
    }

    #[test]
    fn bounded_parts_and_expanded_shared_strings_allow_the_exact_limit() {
        let bytes = vec![40; 2_097_153];
        assert_eq!(bounded(&bytes[..2_097_152]).unwrap().len(), 2_097_152);
        assert_eq!(bounded(&bytes[2_097_152..]).unwrap(), &[40]);
        assert_eq!(bounded(&bytes).err(), Some(ReviewFailure::TooLarge));
        let shared = vec!["x".repeat(4096)];
        let cell = |n| format!(r#"<c r="{}1" t="s"><v>0</v></c>"#, xlsx::column_name(n));
        let mut cells = (1..=512).map(cell).collect::<String>();
        assert_eq!(
            Sheet::from_xml("test", row(&cells).as_bytes(), &shared)
                .unwrap()
                .cells
                .len(),
            512
        );
        cells.push_str(&cell(513));
        assert_eq!(
            Sheet::from_xml("test", row(&cells).as_bytes(), &shared).err(),
            Some(ReviewFailure::TooLarge)
        );
        assert_eq!(
            Sheet::from_xml("test", row(&cell(1)).as_bytes(), &["x".repeat(4097)]).err(),
            Some(ReviewFailure::TooLarge)
        );
    }

    #[test]
    fn fields_enforce_text_numeric_and_literal_total_contracts() {
        let at = Position { row: 1, col: 1 };
        let mut sheet = Sheet {
            name: "test".into(),
            cells: BTreeMap::new(),
        };
        for (text, expected) in [
            (" x ".into(), true),
            ("x".repeat(256), true),
            ("x".repeat(257), false),
            (" ".into(), false),
            ("a\nb".into(), false),
        ] {
            sheet.cells.insert(at, Value::Text(text.clone()));
            if expected {
                assert_eq!(sheet.text(at), Ok(text.trim()));
            } else {
                assert_eq!(sheet.text(at), Err(ReviewFailure::MissingEvidence));
            }
            assert_eq!(sheet.number(at), Err(ReviewFailure::InvalidNumber));
        }
        for (raw, result) in [
            ("0009", Ok(9)),
            ("", Err(ReviewFailure::MissingEvidence)),
            ("2.0", Err(ReviewFailure::InvalidNumber)),
            ("9007199254740991", Ok(9_007_199_254_740_991)),
            ("9007199254740992", Err(ReviewFailure::Overflow)),
        ] {
            sheet.cells.insert(at, Value::Number(raw.into()));
            assert_eq!(sheet.number(at), result);
        }
        sheet.cells.insert(at, Value::Number("9".into()));
        assert_eq!(sheet.checked_derived(at, 9, "A1+B1"), Ok(()));
        assert_eq!(
            sheet.checked_derived(at, 8, "A1+B1"),
            Err(ReviewFailure::ArithmeticMismatch)
        );
        sheet.cells.insert(at, Value::Formula(" =a1+b1 ".into()));
        assert_eq!(sheet.checked_derived(at, 9, "A1+B1"), Ok(()));
        assert_eq!(
            sheet.checked_derived(at, 9, "A1+C1"),
            Err(ReviewFailure::UntrustedFormula)
        );
    }

    #[test]
    fn archive_errors_retain_their_review_categories() {
        use xlsx::XlsxWriterError::*;
        for error in [
            TemplateTooLarge {
                actual: 2,
                limit: 1,
            },
            DecompressedTooLarge {
                actual: 2,
                limit: 1,
            },
            TooManyEntries {
                actual: 2,
                limit: 1,
            },
        ] {
            assert_eq!(failure(error), ReviewFailure::TooLarge);
        }
        assert_eq!(
            failure(DuplicateZipMember("xl/workbook.xml".into())),
            ReviewFailure::AmbiguousEvidence
        );
        assert_eq!(
            failure(MissingPart("xl/workbook.xml".into())),
            ReviewFailure::UnsupportedFormat
        );
    }
}
