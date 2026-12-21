//! A request's JSON text, read so that an integer literal of any length is answered by its
//! sign (docs/UNITS-AND-NUMERICS.md), and a fraction past the largest finite `f64` by
//! the rule its field breaks (F-15).
//!
//! `serde_json` reads an integer past `u64` as an `f64` and refuses one past the largest finite
//! `f64` as "number out of range", a parse error rather than a request error. Every request rule
//! judges an integer by value, and any integer of more than 308 digits is past every bound, so
//! such a literal is first rewritten as `1` and 308 zeros, keeping its sign: it is then refused
//! `above_maximum` or `below_minimum` (or by the field's own rule), as the literal itself is by
//! the reference.
//!
//! A fraction or exponent literal that reads as an infinity, such as `1e999`, is an infinity in
//! the reference, which a `Value` cannot hold. It is rewritten as [`INFINITY_STAND_IN`], keeping
//! its sign: not whole, so an integer field refuses it as `wrong_type`, and past every ratio's
//! ceiling, so a ratio refuses it `above_maximum` (`below_minimum` negated), as the reference
//! refuses the infinity. A field whose rule would take that finite stand-in is answered by
//! [`RequestJson::refuse_infinity`] instead: the pointer-less `invalid_value`.

use std::borrow::Cow;
use std::ops::Range;

use serde_json::Value;

use crate::error::RequestError;

/// The most digits an integer literal may have and still be a finite `f64`.
const LONGEST_FINITE_INTEGER: usize = 308;

/// `2^49 - 0.5`: not whole, so no rule reads it as an integer, and past every ratio's ceiling.
/// Its sixteen digits are a mantissa below 2^53, which `serde_json` reads exactly; a seventeen-
/// digit one such as `2^52 - 0.5` it rounds, by default, to the whole number 2^52.
const INFINITY_STAND_IN: &str = "562949953421311.5";

/// A request's JSON, and whether its text held a number that reads as an infinity.
pub(crate) struct RequestJson {
    pub(crate) value: Value,
    held_infinity: bool,
}

impl RequestJson {
    /// Called once every request rule has run on the stand-in: an infinity no rule refused is
    /// still not a number any engine packs.
    pub(crate) fn refuse_infinity(&self) -> Result<(), RequestError> {
        if !self.held_infinity {
            return Ok(());
        }
        Err(RequestError::new(
            "invalid_value",
            "",
            "a number in the request is past the largest finite double",
        ))
    }
}

/// `input` parsed as JSON, with every integer literal longer than 308 digits read as plus or
/// minus `1e308`, and every other number past the largest finite `f64` as plus or minus
/// [`INFINITY_STAND_IN`]. O(input).
pub(crate) fn request_json_value(input: &str) -> serde_json::Result<RequestJson> {
    let (text, held_infinity) = with_finite_numbers(input);
    Ok(RequestJson {
        value: serde_json::from_str(&text)?,
        held_infinity,
    })
}

/// `input` with each number outside a string that `serde_json` would refuse as out of range
/// rewritten (an integer longer than 308 digits as `1` and 308 zeros, any other infinity as
/// [`INFINITY_STAND_IN`], each keeping its sign), and whether an infinity was. Borrowed,
/// unchanged, when there is none.
fn with_finite_numbers(input: &str) -> (Cow<'_, str>, bool) {
    let bytes = input.as_bytes();
    let mut rewritten: Option<String> = None;
    let mut held_infinity = false;
    let mut path = MemberPath::default();
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let end = string_end(bytes, index);
                path.read_string(index..end);
                index = end;
            }
            b'{' | b'[' | b'}' | b']' | b',' => {
                path.read_structure(bytes[index]);
                index += 1;
            }
            b'-' | b'0'..=b'9' => {
                let end = number_end(bytes, index);
                let literal = &input[index..end];
                let stand_in = if is_long_integer(literal) {
                    Some(LongInteger)
                } else {
                    past_serde_range(literal)
                };
                held_infinity |= matches!(stand_in, Some(Infinity)) && !path.in_metadata(input);
                if let Some(stand_in) = stand_in {
                    let text = rewritten.get_or_insert_with(|| String::with_capacity(input.len()));
                    text.push_str(&input[copied..index]);
                    if literal.starts_with('-') {
                        text.push('-');
                    }
                    stand_in.write(text);
                    copied = end;
                }
                index = end;
            }
            _ => index += 1,
        }
    }
    let text = match rewritten {
        None => Cow::Borrowed(input),
        Some(mut text) => {
            text.push_str(&input[copied..]);
            Cow::Owned(text)
        }
    };
    (text, held_infinity)
}

/// Where the scan is: one frame per open object or list, an object's frame holding the byte
/// range of the key whose value is being read. Only ranges are kept, so tracking it allocates
/// nothing per key.
#[derive(Default)]
struct MemberPath {
    frames: Vec<Frame>,
}

enum Frame {
    Object {
        key: Option<Range<usize>>,
        expects_key: bool,
    },
    List,
}

impl MemberPath {
    fn read_structure(&mut self, byte: u8) {
        match byte {
            b'{' => self.frames.push(Frame::Object {
                key: None,
                expects_key: true,
            }),
            b'[' => self.frames.push(Frame::List),
            b'}' | b']' => {
                self.frames.pop();
            }
            _ => {
                if let Some(Frame::Object { expects_key, .. }) = self.frames.last_mut() {
                    *expects_key = true;
                }
            }
        }
    }

    fn read_string(&mut self, token: Range<usize>) {
        if let Some(Frame::Object { key, expects_key }) = self.frames.last_mut()
            && *expects_key
        {
            *key = Some(token);
            *expects_key = false;
        }
    }

    /// Inside the request's, an item's or a container's `metadata`: free-form, never read by a
    /// rule nor echoed, so the reference packs an infinity there.
    fn in_metadata(&self, input: &str) -> bool {
        let key = |depth: usize| match self.frames.get(depth) {
            Some(Frame::Object {
                key: Some(token), ..
            }) => key_text(input, token.clone()),
            _ => None,
        };
        let metadata = Some(Cow::Borrowed("metadata"));
        key(0) == metadata
            || (matches!(key(0).as_deref(), Some("items" | "containers"))
                && matches!(self.frames.get(1), Some(Frame::List))
                && key(2) == metadata)
    }
}

/// A key token's text, unescaped only when it holds an escape.
fn key_text(input: &str, token: Range<usize>) -> Option<Cow<'_, str>> {
    let quoted = &input[token];
    if quoted.contains('\\') {
        return serde_json::from_str::<String>(quoted).ok().map(Cow::Owned);
    }
    quoted
        .strip_prefix('"')?
        .strip_suffix('"')
        .map(Cow::Borrowed)
}

/// What an out-of-range literal is rewritten as, its sign aside.
#[derive(Clone, Copy)]
enum StandIn {
    LongInteger,
    Infinity,
    /// A finite magnitude `serde_json` may round past the largest `f64` (`1.7976931348623158e308`
    /// is that `f64`, correctly rounded): written as its shortest exact spelling, which it reads.
    Rounded(f64),
}
use StandIn::{Infinity, LongInteger, Rounded};

impl StandIn {
    fn write(self, text: &mut String) {
        match self {
            LongInteger => {
                text.push('1');
                text.extend(std::iter::repeat_n('0', LONGEST_FINITE_INTEGER));
            }
            Infinity => text.push_str(INFINITY_STAND_IN),
            Rounded(magnitude) => text.push_str(&format!("{magnitude:e}")),
        }
    }
}

/// The index just past the string that opens at `start`, its escapes skipped.
fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

/// The index just past the number token that starts at `start`.
fn number_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len()
        && matches!(bytes[index], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
    {
        index += 1;
    }
    index
}

fn is_long_integer(literal: &str) -> bool {
    let digits = literal.strip_prefix('-').unwrap_or(literal);
    digits.len() > LONGEST_FINITE_INTEGER && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// The stand-in for a number that is not a long integer and whose magnitude reaches `1e308`,
/// where `serde_json`'s rounding is not exact. Only a literal with an exponent, or longer than
/// 308 characters, can; the rest are not parsed here, so an ordinary request is scanned without
/// converting a number. A malformed literal is left for `serde_json` to refuse.
fn past_serde_range(literal: &str) -> Option<StandIn> {
    let candidate = literal.len() > LONGEST_FINITE_INTEGER
        || literal.bytes().any(|byte| matches!(byte, b'e' | b'E'));
    let magnitude = literal.parse::<f64>().ok().filter(|_| candidate)?.abs();
    if magnitude.is_infinite() {
        Some(Infinity)
    } else if magnitude >= 1e308 {
        Some(Rounded(magnitude))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(digits: usize) -> String {
        format!("1{}", "0".repeat(digits - 1))
    }

    #[test]
    fn only_a_number_outside_a_string_is_rewritten() {
        let long = literal(400);
        let text = format!(
            "[\"{sevens}\",\"a\\\"{long}\",{long}.5,-{long}e1,{long},-{long},{short},12]",
            sevens = "7".repeat(400),
            short = literal(308)
        );
        let largest = literal(309);
        let expected = format!(
            "[\"{sevens}\",\"a\\\"{long}\",{INFINITY_STAND_IN},-{INFINITY_STAND_IN},{largest},-{largest},{short},12]",
            sevens = "7".repeat(400),
            short = literal(308)
        );
        assert_eq!(with_finite_numbers(&text), (Cow::Owned(expected), true));
    }

    #[test]
    fn a_double_serde_may_round_past_the_largest_is_spelled_exactly() {
        let text = "[1.7976931348623158e308,-1e308,1e307,1e-999,1e,2.5]";
        let expected = "[1.7976931348623157e308,-1e308,1e307,1e-999,1e,2.5]";
        assert_eq!(
            with_finite_numbers(text),
            (Cow::Owned(expected.into()), false)
        );
    }

    #[test]
    fn an_infinity_reads_as_the_stand_in_and_is_refused_once_no_rule_did() {
        let read = request_json_value(r#"{"items":[{"priority":-1E999}]}"#).unwrap();
        assert_eq!(
            read.value["items"][0]["priority"].as_f64(),
            Some(-562_949_953_421_311.5)
        );
        let refusal = read.refuse_infinity().unwrap_err();
        assert_eq!((refusal.reason(), refusal.field()), ("invalid_value", ""));
        assert!(
            request_json_value("[1e308]")
                .unwrap()
                .refuse_infinity()
                .is_ok()
        );
    }

    #[test]
    fn an_infinity_in_a_metadata_object_is_not_held_against_the_request() {
        for text in [
            r#"{"metadata":{"a":[1e999]}}"#,
            r#"{"items":[{"id":"a"},{"metadata":{"b":{"c":-1e999}}}]}"#,
            r#"{"containers":[{"meta\u0064ata":1e999}]}"#,
        ] {
            assert!(!with_finite_numbers(text).1, "{text}");
        }
        for text in [
            r#"{"items":[{"metadata":{},"priority":1e999}]}"#,
            r#"{"policy":{"metadata":1e999}}"#,
            r#"{"items":{"metadata":1e999}}"#,
            r#"[{"metadata":1e999}]"#,
            r#"{"x":{"metadata":1e999}}"#,
        ] {
            assert!(with_finite_numbers(text).1, "{text}");
        }
    }

    #[test]
    fn an_ordinary_text_is_borrowed_unchanged() {
        let text = r#"{"a":[1,-2.5e3,"x\\"],"b":12345678901234567890}"#;
        assert!(matches!(with_finite_numbers(text).0, Cow::Borrowed(same) if same == text));
    }

    #[test]
    fn a_string_left_open_runs_to_the_end_and_hides_what_follows() {
        let text = format!(r#"{{"a":"{} \"#, literal(400));
        assert!(matches!(with_finite_numbers(&text).0, Cow::Borrowed(same) if same == text));
    }
}
