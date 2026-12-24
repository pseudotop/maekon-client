use super::*;

fn line(q: u64, p: u64) -> DocumentLine {
    DocumentLine {
        item_code: "item".into(),
        unit: QuantityUnit::Each,
        quantity: q,
        unit_price: p,
        source: LineSource {
            sheet: "s".into(),
            code: "A1".into(),
            quantity: "C1".into(),
            unit: "D1".into(),
            unit_price: "E1".into(),
            amount: "F1".into(),
        },
    }
}
#[test]
fn rounds_only_after_summing_and_preserves_zero_price() {
    assert_eq!(totals(&[line(1, 2), line(1, 3)]), Ok((5, 1, 6)));
    assert_eq!(totals(&[line(1, 4)]), Ok((4, 0, 4)));
    assert_eq!(totals(&[line(1, 0)]), Ok((0, 0, 0)));
}
#[test]
fn invalid_or_unrepresentable_values_cannot_wrap() {
    assert_eq!(totals(&[]), Err(ReviewFailure::MissingEvidence));
    assert_eq!(totals(&[line(0, 2)]), Err(ReviewFailure::InvalidNumber));
    for (q, p) in [
        (2, MAX_EXACT_INTEGER),
        (1, MAX_EXACT_INTEGER),
        (u64::MAX, 0),
    ] {
        assert_eq!(totals(&[line(q, p)]), Err(ReviewFailure::Overflow));
    }
}

#[test]
fn amount_preserves_each_exact_integer_at_the_ipc_boundary() {
    const MAX: u64 = 9_007_199_254_740_991;
    assert_eq!(MAX_EXACT_INTEGER, MAX);
    for (quantity, price, amount) in [(MAX, 0, 0), (MAX, 1, MAX), (1, MAX, MAX)] {
        assert_eq!(line(quantity, price).amount(), Ok(amount));
    }
    for (quantity, price) in [(MAX + 1, 0), (1, MAX + 1), (2, MAX)] {
        assert_eq!(line(quantity, price).amount(), Err(ReviewFailure::Overflow));
    }
}

fn document(case: &str, rows: &[(&str, u64, u64, QuantityUnit)]) -> ReviewedDocument {
    ReviewedDocument {
        case_id: case.into(),
        revision: "R1".into(),
        sha256: "source".into(),
        lines: rows
            .iter()
            .map(|&(code, quantity, price, unit)| DocumentLine {
                item_code: code.into(),
                unit,
                ..line(quantity, price)
            })
            .collect(),
    }
}

fn compare_documents(
    request: ReviewedDocument,
    quote: ReviewedDocument,
    claimed: u64,
) -> Result<QuoteReview, ReviewFailure> {
    let cell = |sheet: &str| CellSource {
        sheet: sheet.into(),
        cell: "F11".into(),
    };
    compare(request, cell("request"), quote, claimed, cell("quote"))
}

#[test]
fn compare_preserves_signed_differences_and_the_supplier_claim_boundary() {
    let rows = [("part", 1, 5, QuantityUnit::Each)];
    for (claimed, difference, status) in [
        (0, -6, ReviewStatus::Mismatch),
        (6, 0, ReviewStatus::Match),
        (9, 3, ReviewStatus::Mismatch),
        (
            MAX_EXACT_INTEGER,
            MAX_EXACT_INTEGER as i64 - 6,
            ReviewStatus::Mismatch,
        ),
    ] {
        let review =
            compare_documents(document("A", &rows), document("A", &rows), claimed).unwrap();
        assert_eq!(
            (review.total, review.request_total, review.claimed_total),
            (6, 6, claimed)
        );
        assert_eq!((review.difference, review.status), (difference, status));
        assert_eq!(
            (
                review.request_total_source.sheet.as_str(),
                review.claimed_total_source.sheet.as_str()
            ),
            ("request", "quote")
        );
    }
    assert_eq!(
        compare_documents(
            document("A", &rows),
            document("A", &rows),
            MAX_EXACT_INTEGER + 1
        )
        .unwrap_err(),
        ReviewFailure::Overflow
    );
}

#[test]
fn compare_requires_the_same_case_and_one_matching_quote_line_per_request_item() {
    let each = QuantityUnit::Each;
    let first = ("part", 2, 5, each);
    let second = ("other", 1, 7, each);
    let pair = [first, second];
    let receipt =
        compare_documents(document("A", &pair), document("A", &[second, first]), 19).unwrap();
    assert_eq!(
        receipt
            .lines
            .iter()
            .map(|line| line.item_code.as_str())
            .collect::<Vec<_>>(),
        ["other", "part"]
    );
    for (case, request, quote, err) in [
        ("B", vec![first], vec![first], ReviewFailure::CaseMismatch),
        (
            "A",
            vec![first, first],
            vec![first],
            ReviewFailure::AmbiguousEvidence,
        ),
        (
            "A",
            vec![first],
            vec![first, first],
            ReviewFailure::AmbiguousEvidence,
        ),
        ("A", pair.to_vec(), vec![first], ReviewFailure::ItemMismatch),
        ("A", vec![first], vec![second], ReviewFailure::ItemMismatch),
        (
            "A",
            vec![first],
            vec![("part", 2, 5, QuantityUnit::Box)],
            ReviewFailure::ItemMismatch,
        ),
        (
            "A",
            vec![first],
            vec![("part", 1, 5, each)],
            ReviewFailure::ItemMismatch,
        ),
        (
            "A",
            vec![first],
            vec![("part", 2, 4, each)],
            ReviewFailure::ItemMismatch,
        ),
    ] {
        assert_eq!(
            compare_documents(document("A", &request), document(case, &quote), 11).unwrap_err(),
            err
        );
    }
}

#[test]
fn unit_price_binding_uses_only_the_matching_supplier_cell() {
    let rows = [("B-208", 3, 14_800, QuantityUnit::Each)];
    let request = document("case-1", &rows);
    let mut quote = document("case-1", &rows);
    quote.revision = "v3".into();
    quote.sha256 = "quote-digest".into();
    quote.lines[0].source.sheet = "견적".into();
    quote.lines[0].source.unit_price = "H18".into();
    let review = compare_documents(request, quote, 48_840).unwrap();
    let source = review.unit_price_source(0).unwrap();
    assert_eq!(review.lines[0].amount, 44_400);
    assert_eq!(source.unit_price, 14_800);
    assert_eq!(source.quantity, 3);
    assert_eq!(source.item_code, "B-208");
    assert_eq!(source.currency, "KRW");
    assert_eq!(source.unit, QuantityUnit::Each);
    assert_eq!(source.cell.sheet, "견적");
    assert_eq!(source.cell.cell, "H18");
    assert_eq!(source.case_id, "case-1");
    assert_eq!(source.request_revision, "R1");
    assert_eq!(source.quote_revision, "v3");
    assert_eq!(source.request_sha256, "source");
    assert_eq!(source.quote_sha256, "quote-digest");
    assert!(matches!(
        review.unit_price_source(1),
        Err(ReviewFailure::InvalidRequest)
    ));
    let mismatch = compare_documents(document("A", &rows), document("A", &rows), 44_400).unwrap();
    assert!(matches!(
        mismatch.unit_price_source(0),
        Err(ReviewFailure::ArithmeticMismatch)
    ));
    // Either sign of a discrepancy is enough on its own.
    let contradict: [fn(&mut QuoteReview); 2] = [
        |review| review.status = ReviewStatus::Mismatch,
        |review| review.claimed_total += 1,
    ];
    for change in contradict {
        let mut review =
            compare_documents(document("A", &rows), document("A", &rows), 48_840).unwrap();
        change(&mut review);
        assert!(matches!(
            review.unit_price_source(0),
            Err(ReviewFailure::ArithmeticMismatch)
        ));
    }
}
