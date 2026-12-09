//! Markdown formatting operations for the compose body editor, matching `GPUI/src/input.rs`
//! (`wrap_selection` and `insert_link`) with UTF-16 ↔ UTF-8 index conversion for NSH `Input`.

/// Converts a UTF-16 code unit offset into a valid UTF-8 byte offset in `text`, clamping to end.
pub fn utf16_to_byte(text: &str, utf16_offset: u32) -> usize {
    let target = utf16_offset as usize;
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if u16_pos >= target {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    text.len()
}

/// Converts a UTF-8 byte offset in `text` into a UTF-16 code unit offset.
pub fn byte_to_utf16(text: &str, byte_offset: usize) -> u32 {
    let clamped = byte_offset.min(text.len());
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if byte_idx >= clamped {
            break;
        }
        u16_pos += ch.len_utf16();
    }
    u16_pos as u32
}

/// Wraps (or unwraps) the selection `sel` (UTF-16 `(start, end)`) in `marker`
/// (`**`, `*`, `~~`, `` ` ``), returning the updated text and updated UTF-16 selection.
pub fn wrap_selection(text: &str, sel: (u32, u32), marker: &str) -> (String, (u32, u32)) {
    let (s_u16, e_u16) = if sel.0 <= sel.1 { sel } else { (sel.1, sel.0) };
    let start = utf16_to_byte(text, s_u16);
    let end = utf16_to_byte(text, e_u16);
    let m = marker.len();

    if start == end {
        let pos = start;
        // Toggle off empty marker pair around caret: `**|` + `**` -> `|`
        if pos >= m
            && text.get(pos - m..pos) == Some(marker)
            && text.get(pos..pos + m) == Some(marker)
        {
            let mut out = String::with_capacity(text.len() - 2 * m);
            out.push_str(&text[..pos - m]);
            out.push_str(&text[pos + m..]);
            let caret = byte_to_utf16(&out, pos - m);
            return (out, (caret, caret));
        }
        let mut out = String::with_capacity(text.len() + 2 * m);
        out.push_str(&text[..pos]);
        out.push_str(marker);
        out.push_str(marker);
        out.push_str(&text[pos..]);
        let caret = byte_to_utf16(&out, pos + m);
        return (out, (caret, caret));
    }

    let selected = &text[start..end];
    let surrounding_match = if marker == "*" {
        let left = text[..start].bytes().rev().take_while(|&b| b == b'*').count();
        let right = text[end..].bytes().take_while(|&b| b == b'*').count();
        matches!(left.min(right), 1 | 3)
    } else {
        start >= m
            && text.get(start - m..start) == Some(marker)
            && text.get(end..end + m) == Some(marker)
    };

    if surrounding_match {
        let mut out = String::with_capacity(text.len() - 2 * m);
        out.push_str(&text[..start - m]);
        out.push_str(selected);
        out.push_str(&text[end + m..]);
        let new_start = byte_to_utf16(&out, start - m);
        let new_end = byte_to_utf16(&out, end - m);
        (out, (new_start, new_end))
    } else if selected.len() > 2 * m
        && selected.starts_with(marker)
        && selected.ends_with(marker)
        && !selected[m..selected.len() - m].contains(marker)
    {
        let inner = &selected[m..selected.len() - m];
        let mut out = String::with_capacity(text.len() - 2 * m);
        out.push_str(&text[..start]);
        out.push_str(inner);
        out.push_str(&text[end..]);
        let new_start = byte_to_utf16(&out, start);
        let new_end = byte_to_utf16(&out, start + inner.len());
        (out, (new_start, new_end))
    } else {
        let mut out = String::with_capacity(text.len() + 2 * m);
        out.push_str(&text[..start]);
        out.push_str(marker);
        out.push_str(selected);
        out.push_str(marker);
        out.push_str(&text[end..]);
        let new_start = byte_to_utf16(&out, start + m);
        let new_end = byte_to_utf16(&out, end + m);
        (out, (new_start, new_end))
    }
}

/// Inserts a Markdown link `[label](url)`: wraps the selection as `[selected](url)` with `url`
/// selected, or inserts `[](url)` with the caret inside `[]` when nothing is selected.
pub fn insert_link(text: &str, sel: (u32, u32)) -> (String, (u32, u32)) {
    let (s_u16, e_u16) = if sel.0 <= sel.1 { sel } else { (sel.1, sel.0) };
    let start = utf16_to_byte(text, s_u16);
    let end = utf16_to_byte(text, e_u16);

    if start == end {
        let mut out = String::with_capacity(text.len() + 7);
        out.push_str(&text[..start]);
        out.push_str("[](url)");
        out.push_str(&text[end..]);
        let caret = byte_to_utf16(&out, start + 1);
        (out, (caret, caret))
    } else {
        let selected = &text[start..end];
        let link = format!("[{selected}](url)");
        let url_start = start + 1 + selected.len() + 2;
        let mut out = String::with_capacity(text.len() + 7);
        out.push_str(&text[..start]);
        out.push_str(&link);
        out.push_str(&text[end..]);
        let new_start = byte_to_utf16(&out, url_start);
        let new_end = byte_to_utf16(&out, url_start + 3);
        (out, (new_start, new_end))
    }
}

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
