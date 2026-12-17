// SPDX-License-Identifier: MIT

pub fn is_han(character: char) -> bool {
    matches!(character, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
}

pub fn char_width(character: char) -> usize {
    // Approximate East Asian Width: CJK, kana, hangul, fullwidth forms and emoji
    // occupy two terminal columns; IPA and other extended Latin stay narrow.
    if matches!(
        character,
        '\u{1100}'..='\u{115f}'
            | '\u{2014}'
            | '\u{2026}'
            | '\u{2e80}'..='\u{303e}'
            | '\u{3041}'..='\u{33ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{a000}'..='\u{a4cf}'
            | '\u{ac00}'..='\u{d7a3}'
            | '\u{f900}'..='\u{faff}'
            | '\u{fe30}'..='\u{fe4f}'
            | '\u{ff00}'..='\u{ff60}'
            | '\u{ffe0}'..='\u{ffe6}'
            | '\u{1f300}'..='\u{1f64f}'
            | '\u{1f900}'..='\u{1f9ff}'
            | '\u{20000}'..='\u{3fffd}'
    ) {
        2
    } else {
        1
    }
}

pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

pub fn shorten_width(text: &str, max_width: usize) -> String {
    let mut width = 0;
    let mut shortened = String::new();
    for character in text.chars() {
        let character_width = char_width(character);
        if width + character_width > max_width.saturating_sub(2) {
            shortened.push('…');
            return shortened;
        }
        shortened.push(character);
        width += character_width;
    }
    shortened
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_han_characters() {
        assert!(is_han('好'));
        assert!(is_han('㐀'));
        assert!(!is_han('a'));
        assert!(!is_han('，'));
    }

    #[test]
    fn counts_display_width_with_wide_han_characters() {
        assert_eq!(display_width("apple"), 5);
        assert_eq!(display_width("苹果"), 4);
        assert_eq!(display_width("n. 苹果"), 7);
    }

    #[test]
    fn shortens_by_display_width_only_when_needed() {
        assert_eq!(shorten_width("苹果", 10), "苹果");
        assert_eq!(shorten_width("苹果树果园", 8), "苹果树…");
        assert_eq!(shorten_width("abcdefgh", 10), "abcdefgh");
        assert_eq!(shorten_width("abcdefghij", 8), "abcdef…");
    }
}