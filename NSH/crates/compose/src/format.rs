//! Markdown formatting operations for the compose body editor, re-exported from
//! `mailstream_nsh_core::shortcuts` so Compose and Quick Reply share one implementation.

pub use mailstream_nsh_core::shortcuts::{
    byte_to_utf16, insert_link, replace_selection, utf16_to_byte, wrap_selection,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_and_unwrap_bold_italic_strike_code() {
        let (s, sel) = wrap_selection("hello world", (6, 11), "**");
        assert_eq!(s, "hello **world**");
        assert_eq!(sel, (8, 13));

        // Unwrap surrounding markers
        let (s2, sel2) = wrap_selection(&s, sel, "**");
        assert_eq!(s2, "hello world");
        assert_eq!(sel2, (6, 11));

        // Italic inside bold does not confuse ** with *
        let (s3, sel3) = wrap_selection("hello **world**", (8, 13), "*");
        assert_eq!(s3, "hello ***world***");
        assert_eq!(sel3, (9, 14));
        let (s4, sel4) = wrap_selection(&s3, sel3, "*");
        assert_eq!(s4, "hello **world**");
        assert_eq!(sel4, (8, 13));

        // Empty selection inserts pair and toggles off
        let (e1, esel1) = wrap_selection("hi ", (3, 3), "`");
        assert_eq!(e1, "hi ``");
        assert_eq!(esel1, (4, 4));
        let (e2, esel2) = wrap_selection(&e1, esel1, "`");
        assert_eq!(e2, "hi ");
        assert_eq!(esel2, (3, 3));
    }

    #[test]
    fn insert_link_and_utf16_cjk_emoji() {
        let (s, sel) = insert_link("看这里 😀 文档", (4, 6)); // "😀" is 2 UTF-16 code units
        assert_eq!(s, "看这里 [😀](url) 文档");
        assert_eq!(sel, (9, 12));

        let (empty, esel) = insert_link("note ", (5, 5));
        assert_eq!(empty, "note [](url)");
        assert_eq!(esel, (6, 6));
    }
}
