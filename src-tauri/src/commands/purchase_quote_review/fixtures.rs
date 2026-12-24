//! A completely local, synthetic request/quote for command and session integration tests.
use super::{handle_request, selection, ReviewAccess, ReviewRequest, ReviewResponse, Uuid};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use zip::{write::SimpleFileOptions, ZipWriter};

pub(super) fn pair(dir: &Path) -> [PathBuf; 2] {
    let paths = [dir.join("request.xlsx"), dir.join("quote.xlsx")];
    for (file, sheet, labels) in [
        (
            &paths[0],
            "구매품의",
            [
                "품의 버전",
                "품목 코드",
                "예산 단가(원)",
                "예산 공급가(원)",
                "예산 공급가 합계",
                "예산 부가세",
                "품의 요청 총액",
            ],
        ),
        (
            &paths[1],
            "견적",
            [
                "개정",
                "품목코드",
                "공급단가(원)",
                "공급가액(원)",
                "공급가액 합계",
                "부가세(10%)",
                "검산 총액",
            ],
        ),
    ] {
        let mut zip = ZipWriter::new(std::fs::File::create(file).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file("xl/workbook.xml", options).unwrap();
        write!(zip, r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="{sheet}" r:id="rId1"/></sheets></workbook>"#).unwrap();
        zip.start_file("xl/_rels/workbook.xml.rels", options)
            .unwrap();
        zip.write_all(br#"<Relationships><Relationship Id="rId1" Target="worksheets/demo.xml"/></Relationships>"#).unwrap();
        zip.start_file("xl/worksheets/demo.xml", options).unwrap();
        zip.write_all(b"<worksheet><sheetData>").unwrap();
        let rows: &[(u8, &str, &[&str])] = &[
            (2, "BC", &["품의번호", "case-1"]),
            (3, "BC", &[labels[0], "v3"]),
            (4, "BC", &["통화", "KRW"]),
            (
                7,
                "BCDEFG",
                &[labels[1], "품목명", "수량", "단위", labels[2], labels[3]],
            ),
            (8, "BCDEFG", &["B-208", "item", "3", "EA", "14800", "44400"]),
            (10, "FG", &[labels[4], "44400"]),
            (11, "FG", &[labels[5], "4440"]),
            (12, "FG", &[labels[6], "48840"]),
            (13, "FG", &["공급자 청구 총액", "48840"]),
        ];
        for &(row, columns, values) in rows {
            if row == 13 && sheet != "견적" {
                continue;
            }
            write!(zip, r#"<row r="{row}">"#).unwrap();
            for (column, value) in columns.chars().zip(values) {
                if value.parse::<u64>().is_ok() {
                    write!(zip, r#"<c r="{column}{row}"><v>{value}</v></c>"#).unwrap();
                } else {
                    write!(
                        zip,
                        r#"<c r="{column}{row}" t="inlineStr"><is><t>{value}</t></is></c>"#
                    )
                    .unwrap();
                }
            }
            zip.write_all(b"</row>").unwrap();
        }
        zip.write_all(b"</sheetData></worksheet>").unwrap();
        zip.finish().unwrap();
    }
    paths
}

pub(super) async fn select(access: &ReviewAccess, attempt_id: Uuid, dir: &Path) -> Uuid {
    let mut files = pair(dir).into_iter();
    let review = handle_request(
        access,
        ReviewRequest::SelectForGuidance { attempt_id },
        |id, enabled| async move { selection(&access.attempts, id, enabled, || Ok(files.next())) },
    )
    .await;
    assert!(matches!(
        review,
        ReviewResponse::Reviewed {
            guidance_ms: Some(_),
            ..
        }
    ));
    let choice = handle_request(
        access,
        ReviewRequest::ChoosePrice {
            attempt_id,
            row_index: 0,
        },
        |_, _| async { panic!("choosing a unit price must not reopen the picker") },
    )
    .await;
    let ReviewResponse::PriceReady {
        source_id,
        row_index: 0,
    } = choice
    else {
        panic!("expected a verified unit price");
    };
    source_id
}

/// Why the command boundary refused a request. Panics if it was accepted.
pub(super) fn rejection(request: serde_json::Value) -> String {
    match serde_json::from_value::<ReviewRequest>(request) {
        Ok(_) => panic!("the request must be refused"),
        Err(error) => error.to_string(),
    }
}
