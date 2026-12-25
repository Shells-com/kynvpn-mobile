//! Text that wraps, its lines lined up where they are asked to be.
//!
//! Stipple wraps a text where its script breaks, and lines the lines up at
//! the start. Text with centred lines is laid out here instead, as a
//! wrapping row of the pieces a line may break between, which screen
//! readers still get as one text.
//!
//! Japanese and Chinese break between any two characters, bar a few rules
//! about punctuation. Thai breaks between words, which the catalog marks
//! with U+200B (`tools/thai-breaks.swift`).

use stipple::prelude::*;

/// Where a text says a line may break, drawing nothing: Thai's words.
const BREAK: char = '\u{200B}';

/// Whether a line may break on either side of `c` with no space there:
/// ideographs, kana and the full-width forms.
fn breaks_freely(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2FDF      // radicals
        | 0x3000..=0x30FF    // CJK punctuation, hiragana, katakana
        | 0x3400..=0x4DBF    // ideographs, extension A
        | 0x4E00..=0x9FFF    // ideographs
        | 0xF900..=0xFAFF    // compatibility ideographs
        | 0xFF00..=0xFFEF    // full-width and half-width forms
        | 0x20000..=0x3FFFF) // ideographs, the later extensions
}

/// What doesn't start a line: closing punctuation, small kana, the long
/// vowel mark.
fn stays_with_previous(c: char) -> bool {
    "、。，．：；！？）］｝」』】〕〉》’”…‥・ーぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮ々.,:;!?)]}%"
        .contains(c)
}

/// What doesn't end a line: opening punctuation.
fn stays_with_next(c: char) -> bool {
    "（［｛「『【〔〈《‘“([{".contains(c)
}

/// `text` cut where a line may break. A piece keeps the spaces that follow
/// it. Text with nothing but spaces to break at comes back as its words.
pub fn pieces(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut piece = String::new();
    for i in 0..chars.len() {
        let c = chars[i];
        if i > 0 && c != ' ' && c != BREAK {
            let p = chars[i - 1];
            let breaks = p == ' '
                || p == BREAK
                || ((breaks_freely(p) || breaks_freely(c))
                    && !stays_with_previous(c)
                    && !stays_with_next(p));
            if breaks {
                out.push(std::mem::take(&mut piece));
            }
        }
        piece.push(c);
    }
    if !piece.is_empty() {
        out.push(piece);
    }
    out
}

/// `text` wrapping to the width it gets, its lines lined up at `align`.
pub fn flowing(text: impl Into<String>, size: f64, color: Color, align: Align) -> Element {
    let text = text.into();
    // In a right-to-left language every text reads from the right, also one
    // that starts with a number or a Latin name ("0 B received"), which
    // would otherwise be taken for left-to-right and put in the wrong order.
    let direction = if crate::i18n::is_rtl() {
        TextDirection::Rtl
    } else {
        TextDirection::Auto
    };
    if align == Align::Start {
        return Element::text(text, size, color).wrap().direction(direction);
    }
    let pieces = pieces(&text)
        .into_iter()
        .map(|p| Element::text(p, size, color))
        .collect();
    row(pieces)
        .gap(0.0)
        .wrap()
        .align(align, Align::Start)
        .direction(direction)
        .role(Role::Text)
        .a11y_label(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_text_breaks_at_its_spaces() {
        assert_eq!(pieces("Connected to Tokyo"), ["Connected ", "to ", "Tokyo"]);
        assert_eq!(pieces("a  b"), ["a  ", "b"]);
    }

    #[test]
    fn japanese_breaks_between_characters_but_not_before_punctuation() {
        assert_eq!(
            pieces("接続しました。"),
            ["接", "続", "し", "ま", "し", "た。"]
        );
        // Small kana and the long vowel mark stay with what they follow;
        // an opening bracket with what it opens.
        assert_eq!(pieces("サーバー"), ["サー", "バー"]);
        assert_eq!(pieces("キャスト"), ["キャ", "ス", "ト"]);
        assert_eq!(pieces("「常時」と"), ["「常", "時」", "と"]);
    }

    #[test]
    fn latin_words_inside_stay_whole() {
        assert_eq!(
            pieces("Kyn VPN の DNS を使用"),
            ["Kyn ", "VPN ", "の ", "DNS ", "を", "使", "用"]
        );
        assert_eq!(
            pieces("已连接到Tokyo。"),
            ["已", "连", "接", "到", "Tokyo。"]
        );
    }

    #[test]
    fn thai_breaks_where_the_catalog_marks_it() {
        assert_eq!(
            pieces("กำลัง\u{200B}เชื่อมต่อ\u{200B}กับ Tokyo…"),
            ["กำลัง\u{200B}", "เชื่อมต่อ\u{200B}", "กับ ", "Tokyo…"]
        );
        // Unmarked, it stays whole.
        assert_eq!(pieces("กำลังเชื่อมต่อ"), ["กำลังเชื่อมต่อ"]);
    }

    #[test]
    fn the_pieces_are_the_text() {
        for text in [
            "",
            " ",
            "a",
            "  a b ",
            "接続 しました。",
            "「A」B",
            "กับ\u{200B}เรา Tokyo แล้ว",
        ] {
            assert_eq!(pieces(text).concat(), text);
        }
    }
}
