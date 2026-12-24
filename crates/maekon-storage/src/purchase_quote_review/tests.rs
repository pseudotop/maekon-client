use super::*;
use std::io::Write;

#[test]
fn rejects_missing_corrupt_and_oversized_archives() {
    for (input, issue) in [
        (vec![], ReviewFailure::MissingEvidence),
        (b"not XLSX".to_vec(), ReviewFailure::UnsupportedFormat),
        (vec![0; MAX_TEMPLATE_BYTES + 1], ReviewFailure::TooLarge),
    ] {
        assert_eq!(review_workbooks(&input, &[]).unwrap_err(), issue);
    }
}
#[test]
fn selected_input_must_be_a_regular_xlsx_within_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.XLSX");
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(b"demo").unwrap();
    assert_eq!(read_selected_workbook(&path, || true).unwrap(), b"demo");
    f.set_len(MAX_TEMPLATE_BYTES as u64 + 1).unwrap();
    assert_eq!(
        read_selected_workbook(&path, || true).unwrap_err(),
        ReviewFailure::TooLarge
    );
    assert_eq!(
        read_selected_workbook(&dir.path().join("quote.csv"), || true).unwrap_err(),
        ReviewFailure::UnsupportedFormat
    );
}

struct WorkbookInput<'a> {
    format: &'a Format,
    declared: u64,
    prices: Vec<u64>,
    case_id: &'a str,
    corrupt_formula: bool,
}
fn workbook(input: WorkbookInput<'_>) -> Vec<u8> {
    use std::io::Cursor;
    use zip::{write::SimpleFileOptions, ZipWriter};
    let f = input.format;
    let text = |r: &str, v: &str| format!(r#"<c r="{r}" t="inlineStr"><is><t>{v}</t></is></c>"#);
    let number = |r: &str, v: u64| format!(r#"<c r="{r}"><v>{v}</v></c>"#);
    let formula = |r: &str, v: &str| format!(r#"<c r="{r}"><f>{v}</f><v>999999</v></c>"#);
    let mut values = vec![
        text("B2", "품의번호"),
        text("C2", input.case_id),
        text("F3", f.revision),
        text("G3", "rev-9"),
        text("C4", "통화"),
        text("D4", "KRW"),
    ];
    for (col, val) in [
        ("B", f.code),
        ("C", "품목명"),
        ("D", "수량"),
        ("E", "단위"),
        ("F", f.price),
        ("G", f.amount),
    ] {
        values.push(text(&format!("{col}7"), val));
    }
    for (idx, price) in input.prices.iter().enumerate() {
        let r = 8 + idx;
        values.extend([
            text(&format!("B{r}"), &format!("part-{idx}")),
            text(&format!("C{r}"), "item"),
            number(&format!("D{r}"), 1),
            text(&format!("E{r}"), "EA"),
            number(&format!("F{r}"), *price),
            formula(
                &format!("G{r}"),
                &format!("D{r}*F{}", if input.corrupt_formula { r + 1 } else { r }),
            ),
        ]);
    }
    let last = 7 + input.prices.len();
    let base = last + 2;
    let tax = base + 1;
    let total = base + 2;
    values.extend([
        text(&format!("F{base}"), f.subtotal),
        formula(&format!("G{base}"), &format!("SUM(G8:G{last})")),
        text(&format!("F{tax}"), f.tax),
        formula(&format!("G{tax}"), &format!("ROUND(G{base}*10%,0)")),
        text(&format!("F{total}"), f.total),
        formula(&format!("G{total}"), &format!("G{base}+G{tax}")),
    ]);
    if f.sheet == QUOTE.sheet {
        values.push(text(&format!("F{}", total + 1), "공급자 청구 총액"));
        values.push(number(&format!("G{}", total + 1), input.declared));
    }
    let mut rows = std::collections::BTreeMap::<u32, String>::new();
    for cell in values {
        let address = cell.split('"').nth(1).unwrap();
        let row = address
            .trim_start_matches(char::is_alphabetic)
            .parse()
            .unwrap();
        rows.entry(row).or_default().push_str(&cell);
    }
    let worksheet = rows
        .into_iter()
        .map(|(row, cells)| format!(r#"<row r="{row}">{cells}</row>"#))
        .collect::<String>();
    let mut z = ZipWriter::new(Cursor::new(Vec::new()));
    let parts=[("xl/workbook.xml",format!(r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="{}" r:id="rId1"/></sheets></workbook>"#,f.sheet)),("xl/_rels/workbook.xml.rels",r#"<Relationships><Relationship Id="rId1" Target="worksheets/test.xml"/></Relationships>"#.into()),("xl/worksheets/test.xml",format!("<worksheet><sheetData>{}</sheetData></worksheet>",worksheet))];
    for (part, value) in parts {
        z.start_file(part, SimpleFileOptions::default()).unwrap();
        z.write_all(value.as_bytes()).unwrap();
    }
    z.finish().unwrap().into_inner()
}
#[test]
fn dynamic_rows_are_recomputed_from_original_cells_even_if_all_formula_caches_are_wrong() {
    let input = |format, declared| {
        workbook(WorkbookInput {
            format,
            declared,
            prices: vec![11, 22, 22],
            case_id: "DEMO",
            corrupt_formula: false,
        })
    };
    let request = input(&REQUEST, 0);
    let first = input(&QUOTE, 57);
    let second = input(&QUOTE, 61);
    let a = review_workbooks(&request, &first).unwrap();
    let b = review_workbooks(&request, &second).unwrap();
    assert_eq!(
        (a.subtotal, a.tax, a.total, a.claimed_total, a.difference),
        (55, 6, 61, 57, -4)
    );
    assert_eq!(b.lines.len(), 3);
    assert_eq!(b.lines[2].quote_source.unit_price, "F10");
    assert_eq!(b.claimed_total_source.cell, "G15");
    assert_eq!(
        b.status,
        maekon_core::models::purchase_quote_review::ReviewStatus::Match
    );
    assert_eq!(b.request_total, 61);
    assert_ne!(a.quote_sha256, b.quote_sha256);
}
#[test]
fn mismatched_case_items_and_formula_are_distinguishable() {
    let input = |f, prices, case_id, corrupt_formula| {
        workbook(WorkbookInput {
            format: f,
            declared: 6,
            prices,
            case_id,
            corrupt_formula,
        })
    };
    let request = input(&REQUEST, vec![5], "A", false);
    for (quote, reason) in [
        (
            input(&QUOTE, vec![5], "B", false),
            ReviewFailure::CaseMismatch,
        ),
        (
            input(&QUOTE, vec![5, 7], "A", false),
            ReviewFailure::ItemMismatch,
        ),
        (
            input(&QUOTE, vec![5], "A", true),
            ReviewFailure::UntrustedFormula,
        ),
    ] {
        assert_eq!(review_workbooks(&request, &quote).unwrap_err(), reason);
    }
}

#[test]
fn a_withdrawn_selection_cannot_finish_a_multi_block_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example.xlsx");
    let bytes = vec![42; 64 * 1024];
    std::fs::write(&path, &bytes).unwrap();
    let mut checks = 0;
    let interrupted = read_selected_workbook(&path, || {
        checks += 1;
        checks < 3
    });
    assert_eq!(interrupted, Err(ReviewFailure::InvalidRequest));
    assert_eq!(checks, 3);
    assert_eq!(read_selected_workbook(&path, || true).unwrap(), bytes);
}

fn rewrite_sheet(workbook: &[u8], before: &str, after: &str) -> Vec<u8> {
    use std::io::Cursor;
    use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};
    let mut from = ZipArchive::new(Cursor::new(workbook)).unwrap();
    let mut target = ZipWriter::new(Cursor::new(Vec::new()));
    for idx in 0..from.len() {
        let mut member = from.by_index(idx).unwrap();
        let name = member.name().unwrap().into_owned();
        let mut src = String::new();
        member.read_to_string(&mut src).unwrap();
        if name == "xl/worksheets/test.xml" {
            assert_eq!(src.matches(before).count(), 1);
            src = src.replace(before, after);
        }
        target
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        target.write_all(src.as_bytes()).unwrap();
    }
    target.finish().unwrap().into_inner()
}
#[test]
fn form_errors_do_not_drop_or_guess_source_lines() {
    let input = |f| {
        workbook(WorkbookInput {
            format: f,
            declared: 6,
            prices: vec![5],
            case_id: "A",
            corrupt_formula: false,
        })
    };
    let request = input(&REQUEST);
    let quote = input(&QUOTE);
    for (before, after, reason) in [
        ("<v>5</v>", "<v></v>", ReviewFailure::MissingEvidence),
        ("<t>EA</t>", "<t>kg</t>", ReviewFailure::UnsupportedUnit),
        (
            "<t>KRW</t>",
            "<t>USD</t>",
            ReviewFailure::UnsupportedCurrency,
        ),
        ("D8*F8", "D8*F 8", ReviewFailure::UntrustedFormula),
        (
            "</sheetData>",
            "<row r=\"28\"><c r=\"D28\"><v>1</v></c></row></sheetData>",
            ReviewFailure::AmbiguousEvidence,
        ),
        ("<t>A</t>", "<t> </t>", ReviewFailure::MissingEvidence),
        (
            r#"<row r="8">"#,
            r#"<row r="80">"#,
            ReviewFailure::UnsupportedFormat,
        ),
        (
            "</sheetData>",
            r#"</sheetData><ext><c r="A44"><v>1</v></c></ext>"#,
            ReviewFailure::UnsupportedFormat,
        ),
    ] {
        let changed = rewrite_sheet(&quote, before, after);
        assert_eq!(review_workbooks(&request, &changed).unwrap_err(), reason);
    }
}

fn price_files() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let request = dir.path().join("purchase.xlsx");
    let quote = dir.path().join("quote.xlsx");
    for (path, format) in [(&request, &REQUEST), (&quote, &QUOTE)] {
        let bytes = workbook(WorkbookInput {
            format,
            declared: 48_840,
            prices: vec![14_800],
            case_id: "case-1",
            corrupt_formula: false,
        });
        let bytes = rewrite_sheet(&bytes, "<t>part-0</t>", "<t>B-208</t>");
        let bytes = rewrite_sheet(&bytes, "<t>rev-9</t>", "<t>v3</t>");
        let bytes = rewrite_sheet(&bytes, "<v>1</v>", "<v>3</v>");
        std::fs::write(path, bytes).unwrap();
    }
    (dir, request, quote)
}

#[test]
fn guidance_requires_opt_in_and_never_changes_either_file() {
    let (_dir, request, quote) = price_files();
    let snapshot = || {
        [&request, &quote].map(|path| {
            (
                std::fs::read(path).unwrap(),
                std::fs::metadata(path).unwrap().modified().unwrap(),
            )
        })
    };
    let before = snapshot();
    for enabled in [false, true] {
        let (review, files) =
            CheckedWorkbooks::review(request.clone(), quote.clone(), enabled, || true).unwrap();
        assert_eq!(review.total, 48_840);
        assert_eq!(review.subtotal, 44_400);
        assert_eq!(files.is_some(), enabled);
        if let Some(files) = files {
            let source = files.recheck(0, || true).unwrap();
            assert_eq!(source.unit_price, 14_800);
            assert_eq!(source.cell.cell, "F8");
            assert_eq!(source.quote_revision, "v3");
            assert!(matches!(
                files.recheck(1, || panic!("invalid row opened a file")),
                Err(ReviewFailure::InvalidRequest)
            ));
            assert!(matches!(
                files.recheck(0, || false),
                Err(ReviewFailure::InvalidRequest)
            ));
        }
        assert_eq!(snapshot(), before);
    }
    let bytes = rewrite_sheet(&before[1].0, "<v>48840</v>", "<v>48839</v>");
    std::fs::write(&quote, bytes).unwrap();
    let (review, files) = CheckedWorkbooks::review(request, quote, true, || true).unwrap();
    assert_eq!(review.status, ReviewStatus::Mismatch);
    assert!(files.is_none());
}

#[test]
fn saved_copy_change_in_either_document_invalidates_the_pair_even_with_identical_prices() {
    for replace_quote in [true, false] {
        let (_dir, request, quote) = price_files();
        let check =
            || CheckedWorkbooks::review(request.clone(), quote.clone(), true, || true).unwrap();
        let (original, Some(pair)) = check() else {
            panic!("missing source")
        };
        let path = if replace_quote { &quote } else { &request };
        let replacement =
            rewrite_sheet(&std::fs::read(path).unwrap(), "<t>item</t>", "<t>part</t>");
        std::fs::write(path, replacement).unwrap();
        // The metadata, unit price, and all totals still agree. Only the digest distinguishes it.
        let (updated, _) = check();
        assert_eq!(updated.quote_revision, original.quote_revision);
        assert_eq!(updated.lines[0].unit_price, original.lines[0].unit_price);
        assert_eq!(updated.status, ReviewStatus::Match);
        assert!(matches!(
            pair.recheck(0, || true),
            Err(ReviewFailure::SavedCopyChanged)
        ));
        std::fs::remove_file(path).unwrap();
        assert!(matches!(
            pair.recheck(0, || true),
            Err(ReviewFailure::Unreadable)
        ));
    }
}

#[test]
fn fresh_review_tracks_a_relocated_price_column() {
    let (_dir, request, quote) = price_files();
    let mut bytes = std::fs::read(&quote).unwrap();
    for (from, to) in [
        (r#"r="F7""#, r#"r="H7""#),
        (r#"r="F8""#, r#"r="H8""#),
        ("D8*F8", "D8*H8"),
    ] {
        bytes = rewrite_sheet(&bytes, from, to);
    }
    std::fs::write(&quote, bytes).unwrap();
    let (_, files) = CheckedWorkbooks::review(request, quote, true, || true).unwrap();
    let source = files.unwrap().recheck(0, || true).unwrap();
    assert_eq!(source.cell.cell, "H8");
    assert_eq!(source.unit_price, 14_800);
}

#[cfg(unix)]
#[test]
fn recheck_never_follows_a_symlink_swapped_in_for_a_selected_file() {
    let (dir, request, quote) = price_files();
    let (_, files) = CheckedWorkbooks::review(request, quote.clone(), true, || true).unwrap();
    let target = dir.path().join("other.xlsx");
    std::fs::rename(&quote, &target).unwrap();
    std::os::unix::fs::symlink(&target, &quote).unwrap();
    assert!(matches!(
        files.unwrap().recheck(0, || true),
        Err(ReviewFailure::Unreadable)
    ));
}

#[test]
fn windows_guidance_refuses_a_link_in_place_of_a_file() {
    let (link, archive) = (0x400, 0x20);
    for (for_guidance, attributes, refused) in [
        (true, link, true),
        (true, link | archive, true),
        (true, archive, false),
        (true, 0, false),
        (false, link, false),
    ] {
        assert_eq!(windows_link(for_guidance, attributes), refused);
    }
}

#[test]
fn windows_file_selection_accepts_only_absolute_local_disks() {
    use std::{ffi::OsStr, path::Prefix};
    let a = OsStr::new("host");
    let b = OsStr::new("share");
    for prefix in [Prefix::Disk(b'C'), Prefix::VerbatimDisk(b'D')] {
        assert_eq!(windows_disk_location(Some(prefix), true), Ok(()));
        assert_eq!(
            windows_disk_location(Some(prefix), false),
            Err(ReviewFailure::UnsupportedFormat)
        );
    }
    for prefix in [
        None,
        Some(Prefix::UNC(a, b)),
        Some(Prefix::VerbatimUNC(a, b)),
        Some(Prefix::DeviceNS(a)),
        Some(Prefix::Verbatim(a)),
    ] {
        assert_eq!(
            windows_disk_location(prefix, true),
            Err(ReviewFailure::UnsupportedFormat)
        );
    }
}

#[test]
fn selection_enforces_the_file_limit_after_open_and_checks_consent_at_eof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("limit.xlsx");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_TEMPLATE_BYTES as u64).unwrap();
    assert_eq!(
        read_selected_workbook(&path, || true).unwrap().len(),
        MAX_TEMPLATE_BYTES
    );
    let mut calls = 0;
    let grown = read_selected_workbook(&path, || {
        calls += 1;
        if calls == 2 {
            file.set_len(MAX_TEMPLATE_BYTES as u64 + 1).unwrap();
        }
        true
    });
    assert_eq!(grown, Err(ReviewFailure::TooLarge));
    file.set_len(0).unwrap();
    let mut calls = 0;
    let revoked = read_selected_workbook(&path, || {
        calls += 1;
        calls < 3
    });
    assert_eq!(revoked, Err(ReviewFailure::InvalidRequest));
    assert_eq!(calls, 3);
    let folder = dir.path().join("folder.xlsx");
    std::fs::create_dir(&folder).unwrap();
    // Windows rejects directories on open. Unix exposes their file type through metadata.
    let directory_error = if cfg!(windows) {
        ReviewFailure::Unreadable
    } else {
        ReviewFailure::UnsupportedFormat
    };
    assert_eq!(
        read_selected_workbook(&folder, || true),
        Err(directory_error)
    );
}

#[test]
fn currency_requires_an_unambiguous_won_declaration() {
    let unsupported = Err(ReviewFailure::UnsupportedCurrency);
    for (explicit, markers, expected) in [
        (None, vec![], unsupported),
        (None, vec!["세금 원화(KRW)"], Ok(())),
        (Some("KRW"), vec!["원화(KRW)"], Ok(())),
        (Some("USD"), vec!["원화(KRW)"], unsupported),
        (Some("KRW"), vec!["원화(USD)"], unsupported),
        (Some("KRW"), vec!["원화(KRW)", "원화(KRW)"], unsupported),
    ] {
        let mut sheet = Sheet {
            name: "test".into(),
            cells: Default::default(),
        };
        if let Some(currency) = explicit {
            sheet
                .cells
                .insert(Position { row: 1, col: 1 }, Value::Text("통화".into()));
            sheet
                .cells
                .insert(Position { row: 1, col: 2 }, Value::Text(currency.into()));
        }
        for (i, text) in markers.iter().enumerate() {
            sheet.cells.insert(
                Position {
                    row: 2,
                    col: 1 + i as u32,
                },
                Value::Text((*text).into()),
            );
        }
        assert_eq!(currency(&sheet), expected);
    }
}

#[test]
fn quote_rows_follow_the_header_and_subtotal_even_with_extra_annotations() {
    let bytes = workbook(WorkbookInput {
        format: &QUOTE,
        declared: 6,
        prices: vec![5],
        case_id: "A",
        corrupt_formula: false,
    });
    let base = Sheet::read(&bytes, QUOTE.sheet).unwrap();
    let subtotal = base.label(QUOTE.subtotal).unwrap();
    let parse = |sheet: &Sheet| read_lines(sheet, &QUOTE, subtotal);
    let get = || Sheet::read(&bytes, QUOTE.sheet).unwrap();
    let mut boxed = get();
    boxed
        .cells
        .insert(Position { row: 8, col: 5 }, Value::Text("BOX".into()));
    assert_eq!(parse(&boxed).unwrap()[0].unit, QuantityUnit::Box);
    let mut annotated = get();
    for (row, col, value) in [
        (9, 10, Value::Number("3".into())),
        (9, 4, Value::Number(" ".into())),
        (subtotal.row, 4, Value::Number(String::new())),
        (subtotal.row, 5, Value::Text("notes".into())),
        (subtotal.row + 1, 10, Value::Text("EA".into())),
    ] {
        annotated.cells.insert(Position { row, col }, value);
    }
    assert_eq!(parse(&annotated).unwrap().len(), 1);
    for (row, col, value) in [
        (subtotal.row, 4, Value::Number("1".into())),
        (subtotal.row + 1, 5, Value::Text("BOX".into())),
        (subtotal.row, 5, Value::Text("EA".into())),
    ] {
        let mut extra = get();
        extra.cells.insert(Position { row, col }, value);
        assert_eq!(parse(&extra).unwrap_err(), ReviewFailure::AmbiguousEvidence);
    }
    let mut misaligned = get();
    let header = misaligned
        .cells
        .remove(&Position { row: 7, col: 4 })
        .unwrap();
    misaligned.cells.insert(Position { row: 6, col: 4 }, header);
    assert_eq!(
        parse(&misaligned).unwrap_err(),
        ReviewFailure::UnsupportedFormat
    );
    assert_eq!(
        read_lines(&base, &QUOTE, Position { row: 7, col: 6 }).unwrap_err(),
        ReviewFailure::UnsupportedFormat
    );
}
