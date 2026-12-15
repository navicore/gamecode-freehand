use gamecode_edit::{
    DisplayLine, TextEdit, apply_edits_to_normalized_content, apply_replacements_to_original,
    intra_line_diff, preview_edits,
};

fn edit(old: &str, new: &str) -> TextEdit {
    TextEdit {
        old_text: old.into(),
        new_text: new.into(),
    }
}

#[test]
fn exact_replacement_produces_numbered_display_diff() {
    let original = "fn main() {\n    old();\n}\n";
    let (outcome, diff) = preview_edits(original, &[edit("old();", "new();")], "main.rs").unwrap();
    assert_eq!(outcome.new_content, "fn main() {\n    new();\n}\n");
    assert!(diff.lines.contains(&DisplayLine::Removed {
        old_line: 2,
        text: "    old();".into(),
    }));
    assert!(diff.lines.contains(&DisplayLine::Added {
        new_line: 2,
        text: "    new();".into(),
    }));
    assert!(diff.lines.contains(&DisplayLine::Context {
        line: 1,
        text: "fn main() {".into(),
    }));
    assert!(diff.lines.contains(&DisplayLine::Context {
        line: 3,
        text: "}".into(),
    }));
    assert_eq!(diff.first_changed_line, Some(2));
}

#[test]
fn missing_duplicate_empty_overlap_and_no_change_are_explicit_errors() {
    let base = "same\nsame\n";
    assert!(apply_edits_to_normalized_content(base, &[edit("missing", "x")], "a.rs").is_err());
    assert!(apply_edits_to_normalized_content(base, &[edit("same", "x")], "a.rs").is_err());
    assert!(apply_edits_to_normalized_content(base, &[edit("", "x")], "a.rs").is_err());
    assert!(apply_edits_to_normalized_content(base, &[edit("same", "same")], "a.rs").is_err());

    let overlapping = "abcdef";
    let edits = [edit("abc", "x"), edit("bcd", "y")];
    assert!(apply_edits_to_normalized_content(overlapping, &edits, "a.rs").is_err());
}

#[test]
fn fuzzy_unicode_normalization_preserves_original_crlf() {
    let original = "fn demo() {\r\n    let x = \u{201c}hello\u{201d};\r\n}\r\n";
    let normalized = gamecode_edit::normalize_to_lf(original);
    let (outcome, _) = preview_edits(
        &normalized,
        &[edit("let x = \"hello\";", "let x = \"world\";")],
        "demo.rs",
    )
    .unwrap();
    assert!(outcome.new_content.contains("let x = \"world\";"));
    let final_content = apply_replacements_to_original(original, &outcome.replacements);
    assert!(final_content.contains("\r\n"));
    assert!(final_content.contains("let x = \"world\";"));
    assert!(final_content.contains("fn demo() {\r\n"));
}

#[test]
fn disjoint_edits_elide_long_unchanged_regions() {
    let original = "a1\na2\na3\na4\na5\na6\na7\na8\na9\na10\na11\na12\na13\na14\na15\n";
    let edits = [edit("a2", "b2"), edit("a14", "b14")];
    let (_, diff) = preview_edits(original, &edits, "long.rs").unwrap();
    assert!(diff.lines.contains(&DisplayLine::Elided));
    assert!(diff.lines.contains(&DisplayLine::Added {
        new_line: 2,
        text: "b2".into(),
    }));
    assert!(diff.lines.contains(&DisplayLine::Added {
        new_line: 14,
        text: "b14".into(),
    }));
}

#[test]
fn intra_line_diff_marks_changed_tokens_and_preserves_indent() {
    let (removed, added) = intra_line_diff("    let x = old_value;", "    let x = new_value;");
    assert!(
        removed
            .iter()
            .any(|s| s.changed && s.text.contains("old_value"))
    );
    assert!(
        added
            .iter()
            .any(|s| s.changed && s.text.contains("new_value"))
    );
    assert_eq!(removed[0].text, "    ");
    assert_eq!(added[0].text, "    ");
    assert!(removed.iter().any(|s| !s.changed && s.text == "let"));
    assert!(removed.iter().any(|s| !s.changed && s.text == "x"));
    assert!(removed.iter().any(|s| !s.changed && s.text == "="));
}

#[test]
fn normalized_newline_helpers_cover_crlf_and_special_spaces() {
    assert_eq!(gamecode_edit::normalize_to_lf("a\r\nb\rc\n"), "a\nb\nc\n");
    let fuzzy = gamecode_edit::normalize_for_fuzzy_match("a\u{00a0}\u{2014}b  \n");
    assert_eq!(fuzzy, "a -b");
}
