//! Display comparison deliberately preserves case, separators, signs and units.

use super::{FieldKey, Hold, Kind, Reading};
use maekon_core::ports::ocr_provider::OcrResult;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    Application,
    Document,
    Recognition,
}

/// A trusted adapter must establish provenance independently of this reader.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub key: FieldKey,
    pub provenance: Provenance,
    pub value: &'a str,
}

impl Reading {
    /// Recheck the original permit and live field on a worker. A match never
    /// authorizes an action. The caller still needs fresh action-time evidence.
    pub fn compare(&self, source: Source<'_>) -> Result<(), Hold> {
        self.authority.check()?;
        if source.key != self.authority.key
            || source.provenance == Provenance::Recognition
            || source.value != self.text.as_str()
        {
            return Err(Hold::Mismatch);
        }
        Ok(())
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn integral(s: &str) -> bool {
    let Some((head, rest)) = s.split_once(',') else {
        return digits(s);
    };
    (1..=3).contains(&head.len())
        && digits(head)
        && rest.split(',').all(|part| part.len() == 3 && digits(part))
}

fn amount(text: &str) -> bool {
    let Some((code, body)) = text.split_once(' ') else {
        return false;
    };
    let body = match body.split_once('/') {
        Some((number, "kg" | "g" | "ea" | "h")) => number,
        Some(_) => return false,
        None => body,
    };
    let unsigned = body.strip_prefix(['-', '+']).unwrap_or(body);
    match code {
        "KRW" => integral(unsigned),
        "USD" | "EUR" => unsigned
            .split_once('.')
            .is_some_and(|(whole, cents)| integral(whole) && cents.len() == 2 && digits(cents)),
        _ => false,
    }
}

fn valid_text(s: &str) -> bool {
    (1..=256).contains(&s.len()) && s.trim()==s && !s.chars().any(|c| {
        c.is_control() || matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
    })
}

fn valid_kind(kind: Kind, text: &str) -> bool {
    match kind {
        Kind::Amount=>amount(text),
        Kind::Digits=> digits(text),
        Kind::Identifier=>text.bytes().all(|b| matches!(b, b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'Z' | b'0'..=b'9' | b'-'))
            && text.split('-').all(|part|!part.is_empty()),
        Kind::English | Kind::Korean | Kind::Code | Kind::Mixed=>true,
    }
}

fn inside(word: &OcrResult, (width, height): (u32, u32)) -> bool {
    let (Ok(x), Ok(y)) = (u32::try_from(word.x), u32::try_from(word.y)) else {
        return false;
    };
    word.width != 0
        && word.height != 0
        && x.checked_add(word.width).is_some_and(|r| r <= width)
        && y.checked_add(word.height).is_some_and(|b| b <= height)
}

fn same_line(left: &OcrResult, right: &OcrResult) -> bool {
    let a = i64::from(left.y);
    let b = i64::from(right.y);
    let overlap = (a + i64::from(left.height)).min(b + i64::from(right.height)) - a.max(b);
    i64::from(left.x) + i64::from(left.width) <= i64::from(right.x)
        && overlap * 2 >= i64::from(left.height.max(right.height))
}

pub(super) struct Words<T: AsMut<[OcrResult]> = Vec<OcrResult>>(pub T);

impl<T: AsMut<[OcrResult]>> Drop for Words<T> {
    fn drop(&mut self) {
        for word in self.0.as_mut() {
            word.text.zeroize();
        }
    }
}

impl Words {
    pub(super) fn parse(&self, kind: Kind, size: (u32, u32)) -> Result<Zeroizing<String>, Hold> {
        if self.0.is_empty() {
            return Err(Hold::Empty);
        }
        if self.0.len() > 2
            || !self
                .0
                .iter()
                .all(|w| inside(w, size) && valid_text(&w.text))
        {
            return Err(Hold::Ambiguous);
        }
        let text = match self.0.as_slice() {
            [only] => only.text.clone(),
            [left, right] if kind == Kind::Amount && same_line(left, right) => {
                format!("{} {}", left.text, right.text)
            }
            _ => return Err(Hold::Ambiguous),
        };
        let text = Zeroizing::new(text);
        if !valid_text(&text) || !valid_kind(kind, &text) {
            return Err(Hold::Ambiguous);
        }
        Ok(text)
    }
}
