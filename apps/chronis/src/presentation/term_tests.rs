use super::{sanitize, sanitize_keep_newlines};

#[test]
fn sanitize_replaces_every_c0_del_and_c1_control() {
    let controls: String = (0x00u32..=0x1F)
        .chain(std::iter::once(0x7F))
        .chain(0x80..=0x9F)
        .map(|c| char::from_u32(c).unwrap())
        .collect();
    let clean = sanitize(&controls);
    assert_eq!(clean, "?".repeat(controls.chars().count()));
}

#[test]
fn sanitize_leaves_printable_unicode_untouched() {
    let text = "café 🦀 漢字 ¡ÿ ~ plain";
    assert_eq!(sanitize(text), text);
}

#[test]
fn sanitize_keep_newlines_keeps_only_line_feed() {
    assert_eq!(
        sanitize_keep_newlines("a\nb\r\tc\x1b[2J\u{9b}"),
        "a\nb??c?[2J?"
    );
}
