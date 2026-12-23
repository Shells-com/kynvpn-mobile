//! Text that wraps in every language the app is in.
//!
//! Stipple breaks a line at spaces only (stipple#109), which Japanese and
//! Chinese don't have and Thai has few of. Such text is laid out here as a wrapping row
//! of the pieces a line may break between, which screen readers still get
//! as one text. Text of the other languages goes to Stipple as it is.
//!
//! Japanese and Chinese break between any two characters, bar a few rules
//! about punctuation. Thai breaks between words, and telling them apart
//! takes a dictionary: `i18n/th.words` has the words of the app's own Thai
//! (made from the catalog by `tools/thai-words.swift`), which is all the
//! Thai the app shows.

use std::collections::HashSet;
use std::sync::OnceLock;
use stipple::prelude::*;

/// The Thai words the catalog is made of, and the longest's length.
fn thai_words() -> &'static (HashSet<Vec<char>>, usize) {
    static WORDS: OnceLock<(HashSet<Vec<char>>, usize)> = OnceLock::new();
    WORDS.get_or_init(|| {
        let words: HashSet<Vec<char>> = include_str!("../../i18n/th.words")
            .lines()
            .map(|w| w.trim().chars().collect::<Vec<char>>())
            .filter(|w| !w.is_empty())
            .collect();
        let longest = words.iter().map(Vec::len).max().unwrap_or(0);
        (words, longest)
    })
}

fn is_thai(c: char) -> bool {
    matches!(c as u32, 0x0E00..=0x0E7F)
}

/// Where the words start inside `run`, a stretch of Thai (never at 0): the
/// way of cutting it into the fewest known words, leaving out as little as
/// possible. What isn't a known word stays in one piece with the word
/// before it.
fn thai_word_starts(run: &[char]) -> Vec<usize> {
    let (words, longest) = thai_words();
    let n = run.len();
    // best[i]: (letters in no word, words) for run[i..], and the length of
    // the word that starts at i (0: none does).
    let mut best = vec![((0usize, 0usize), 0usize); n + 1];
    for i in (0..n).rev() {
        let skipped = best[i + 1].0;
        let mut choice = ((skipped.0 + 1, skipped.1), 0);
        for len in 1..=(*longest).min(n - i) {
            if words.contains(&run[i..i + len]) {
                let rest = best[i + len].0;
                let cost = (rest.0, rest.1 + 1);
                if cost < choice.0 {
                    choice = (cost, len);
                }
            }
        }
        best[i] = choice;
    }
    let mut starts = Vec::new();
    let mut i = 0;
    while i < n {
        let len = best[i].1;
        if len > 0 && i > 0 {
            starts.push(i);
        }
        i += len.max(1);
    }
    starts
}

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
    let mut breaks = vec![false; chars.len()];
    for i in 1..chars.len() {
        let (p, c) = (chars[i - 1], chars[i]);
        breaks[i] = c != ' '
            && (p == ' '
                || ((breaks_freely(p) || breaks_freely(c))
                    && !stays_with_previous(c)
                    && !stays_with_next(p)));
    }
    let mut i = 0;
    while i < chars.len() {
        if !is_thai(chars[i]) {
            i += 1;
            continue;
        }
        let end = (i..chars.len())
            .find(|&j| !is_thai(chars[j]))
            .unwrap_or(chars.len());
        for start in thai_word_starts(&chars[i..end]) {
            breaks[i + start] = true;
        }
        i = end;
    }
    let mut out = Vec::new();
    let mut piece = String::new();
    for (i, c) in chars.into_iter().enumerate() {
        if breaks[i] {
            out.push(std::mem::take(&mut piece));
        }
        piece.push(c);
    }
    if !piece.is_empty() {
        out.push(piece);
    }
    out
}

/// Whether `text` needs [`pieces`]: Stipple's own wrapping (at spaces)
/// would leave lines that can't break.
fn needs_pieces(text: &str) -> bool {
    text.chars().any(|c| breaks_freely(c) || is_thai(c))
}

/// Full-width punctuation that sits in the left half of its square, and
/// in the right half: where Stipple loses its width. (The marks that sit in
/// the middle, `：` and `？`, it moves as well: the catalogs use the narrow
/// ones.)
const CLOSING: &str = "、。，．）］｝」』】〕〉》";
const OPENING: &str = "（［｛「『【〔〈《";

/// Whether Stipple squeezes full-width punctuation to no width at all
/// (and draws the opening kind a square to the left), which makes what
/// follows overlap it. It does with the fonts whose proportional forms it
/// applies (stipple#108); measured once, with the font it falls back to
/// for such text, so this stops by itself when that is fixed.
fn punctuation_is_squeezed() -> bool {
    static SQUEEZED: OnceLock<bool> = OnceLock::new();
    *SQUEEZED.get_or_init(|| {
        use stipple::render::{Font, FontStyle};
        Font::from_family("cjk", FontStyle::NORMAL)
            .is_ok_and(|font| font.measure("。", 16.0).width < 4.0)
    })
}

/// One piece as it is drawn: a text, or (see [`punctuation_is_squeezed`])
/// its punctuation marks each given their square back, in a row that
/// doesn't break.
fn piece(text: String, size: f64, color: Color, squeezed: bool) -> Element {
    let special = |c: char| CLOSING.contains(c) || OPENING.contains(c);
    if !squeezed || !text.chars().any(special) {
        return Element::text(text, size, color);
    }
    let mut parts = Vec::new();
    let mut plain = String::new();
    for c in text.chars() {
        if !special(c) {
            plain.push(c);
            continue;
        }
        if !plain.is_empty() {
            parts.push(Element::text(std::mem::take(&mut plain), size, color));
        }
        let mark = Element::text(c.to_string(), size, color);
        parts.push(if OPENING.contains(c) {
            mark.padding(Insets {
                left: size,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
            })
        } else {
            mark.width(size)
        });
    }
    if !plain.is_empty() {
        parts.push(Element::text(plain, size, color));
    }
    if parts.len() == 1 {
        return parts.remove(0);
    }
    row(parts).gap(0.0)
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
    // Centred lines are laid out here too: Stipple lines wrapped text up at
    // the start.
    if !needs_pieces(&text) && align == Align::Start {
        return Element::text(text, size, color).wrap().direction(direction);
    }
    let squeezed = punctuation_is_squeezed();
    let pieces = pieces(&text)
        .into_iter()
        .map(|p| piece(p, size, color, squeezed))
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
        assert!(!needs_pieces("Connected to Tokyo"));
    }

    #[test]
    fn japanese_breaks_between_characters_but_not_before_punctuation() {
        assert!(needs_pieces("接続しました。"));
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
    fn thai_breaks_between_its_words() {
        assert!(needs_pieces("เชื่อมต่อแล้ว"));
        assert_eq!(
            pieces("กำลังเชื่อมต่อกับ Tokyo…"),
            ["กำลัง", "เชื่อมต่อ", "กับ ", "Tokyo…"]
        );
        // A word the dictionary hasn't stays whole, with what is before it.
        assert_eq!(pieces("กับกขค"), ["กับกขค"]);
    }

    /// The word list is the catalog's: every stretch of Thai in it is made
    /// of those words, and nothing else. (Otherwise:
    /// `swift tools/thai-words.swift app/i18n/th.txt > app/i18n/th.words`.)
    #[test]
    fn the_thai_catalog_is_made_of_the_listed_words() {
        let (words, _) = thai_words();
        for line in include_str!("../../i18n/th.txt").lines() {
            let Some((key, value)) = line.split_once(" = ") else {
                continue;
            };
            let chars: Vec<char> = value.chars().collect();
            for run in chars.split(|c| !is_thai(*c)).filter(|r| !r.is_empty()) {
                let mut bounds = vec![0];
                bounds.extend(thai_word_starts(run));
                bounds.push(run.len());
                for w in bounds.windows(2) {
                    let word = &run[w[0]..w[1]];
                    assert!(
                        words.contains(word),
                        "{key}: {:?} isn't in th.words",
                        word.iter().collect::<String>()
                    );
                }
            }
        }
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
            "กับ Tokyo แล้ว",
        ] {
            assert_eq!(pieces(text).concat(), text);
        }
    }
}
