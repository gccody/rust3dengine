//! The script editor driven like a keyboard: typing blocks line by line
//! with the user's own indentation, pasting indented code, and blank lines
//! typed while the completion list is (or was) open. Round-5 testers saw
//! typed code turn into a staircase and a typed blank line vanish; these
//! run the whole editor GUI ([`super::harness`]) with the events
//! egui-winit produces, at several typing speeds (characters per frame).

use egui::{Event, Key, Modifiers};

use super::harness::Harness;

const PATH: &str = "scripts/t.spk";
const FIRST: &str = "// typing test";

/// A harness with `PATH` open, the caret at the end of its only line.
fn editor() -> Harness {
    let mut h = Harness::new();
    h.core.write_script(PATH, FIRST, false).unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, PATH);
    h.idle();
    h.idle();
    let line = h.find_containing("typing test").expect("script text drawn");
    h.click(line.center());
    h.key(Key::End, Modifiers::NONE);
    h
}

fn text(h: &Harness) -> String {
    h.ui.scripts[PATH].text.clone()
}

fn press(key: Key) -> Event {
    Harness::key_event(key, Modifiers::NONE)
}

fn release(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// The events egui-winit sends for typing `s`: per character a key press,
/// its text and the release; Enter and Tab are keys without text.
fn keyboard(s: &str) -> Vec<Event> {
    let mut out = Vec::new();
    for c in s.chars() {
        let key = match c {
            '\n' => Some(Key::Enter),
            '\t' => Some(Key::Tab),
            ' ' => Some(Key::Space),
            c => Key::from_name(&c.to_ascii_uppercase().to_string()),
        };
        if let Some(k) = key {
            out.push(press(k));
        }
        if !matches!(c, '\n' | '\t') {
            out.push(Event::Text(c.to_string()));
        }
        if let Some(k) = key {
            out.push(release(k));
        }
    }
    out
}

/// Types `s` with `chars` characters per frame (3 events per character).
fn type_keys(h: &mut Harness, s: &str, chars: usize) {
    let events = keyboard(s);
    for chunk in events.chunks(chars.max(1) * 3) {
        h.burst(chunk.to_vec());
    }
    h.idle();
}

/// A block as a tutorial shows it, typed with its indentation.
const BLOCK: &str = "var score: entity\nvar total = 0\n\nfn on_start() {\n    score = world.find(\"Score\")\n    total = world.find_all(\"coin\").len()\n}\n\nfn on_update(dt: float) {\n    let left = world.find_all(\"coin\").len()\n    if left == 0 {\n        print(\"done\")\n    }\n}";

#[test]
fn a_block_typed_line_by_line_keeps_the_users_indentation() {
    for chars in [1, 2, 5, 40] {
        let mut h = editor();
        type_keys(&mut h, &format!("\n{BLOCK}"), chars);
        assert_eq!(text(&h), format!("{FIRST}\n{BLOCK}"), "{chars} per frame");
    }
}

#[test]
fn tab_after_enter_indents_further() {
    // Inside an `if` in a function the automatic indentation is 8: Tab
    // makes it 12, never less (it used to drop to 4, out of the block).
    for chars in [1, 40] {
        let mut h = editor();
        type_keys(&mut h, "\nfn f() {\nif a {\n\tx", chars);
        assert_eq!(
            text(&h),
            format!("{FIRST}\nfn f() {{\n    if a {{\n            x"),
            "{chars} per frame"
        );
    }
}

#[test]
fn a_block_copied_from_its_first_word_lands_as_it_was() {
    // A mouse selection starting at `if` inside a function: the first line
    // has no indentation, the others have theirs. Pasted after Enter in a
    // function it must not move right by the caret's column.
    let mut h = editor();
    type_keys(&mut h, "\nfn f() {\n", 1);
    h.clipboard = "if a {\n        b()\n    }".into();
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(
        text(&h),
        format!("{FIRST}\nfn f() {{\n    if a {{\n        b()\n    }}")
    );
}

#[test]
fn braces_typed_with_option_are_typing() {
    // German and French Mac layouts type `{` and `}` with Option: the key
    // arrives with `alt`, the character as text.
    let alt = |key| Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    };
    let mut ev = keyboard("\nfn f() ");
    ev.extend([alt(Key::Num8), Event::Text("{".into())]);
    ev.extend(keyboard("\nx\n"));
    ev.extend([alt(Key::Num9), Event::Text("}".into())]);
    ev.extend(keyboard("\nvar y = 1"));
    for per_frame in [1, 60] {
        let mut h = editor();
        for chunk in ev.chunks(per_frame * 3) {
            h.burst(chunk.to_vec());
        }
        h.idle();
        assert_eq!(
            text(&h),
            format!("{FIRST}\nfn f() {{\n    x\n}}\nvar y = 1"),
            "{per_frame}"
        );
    }
}

#[test]
fn escape_keeps_the_keyboard_in_the_editor() {
    // Escape closes popups but the editor keeps the keyboard: what is
    // typed after it lands in the script, also within the same frame.
    let mut h = editor();
    type_keys(&mut h, "\nab", 40);
    let mut ev = vec![press(Key::Escape)];
    ev.extend(keyboard("cd"));
    h.burst(ev);
    h.idle();
    assert_eq!(text(&h), format!("{FIRST}\nabcd"));
    h.key(Key::Escape, Modifiers::NONE);
    type_keys(&mut h, "e", 1);
    assert_eq!(text(&h), format!("{FIRST}\nabcde"));
    // With the completion list open, Escape closes it and typing goes on.
    let mut h = editor();
    type_keys(&mut h, "\nvar done = fal", 1);
    assert!(h.ui.scripts[PATH].completion.is_some(), "list open");
    let mut ev = vec![press(Key::Escape)];
    ev.extend(keyboard("x"));
    h.burst(ev);
    h.idle();
    assert_eq!(text(&h), format!("{FIRST}\nvar done = falx"));
}

#[test]
fn enter_in_a_comment_is_a_newline() {
    // `an` in a comment: no list, Enter is a line break (it used to insert
    // `and` and join the lines).
    let mut h = editor();
    type_keys(&mut h, " an", 1);
    assert!(
        h.ui.scripts[PATH].completion.is_none(),
        "no list in comments"
    );
    type_keys(&mut h, "\nvar x = 1", 1);
    assert_eq!(text(&h), format!("{FIRST} an\nvar x = 1"));
    // In code a list pops up, but Enter is still a newline unless an item
    // was picked with the arrows; Tab takes it.
    let mut h = editor();
    type_keys(&mut h, "\nvar ok = tr", 1);
    assert!(h.ui.scripts[PATH].completion.is_some(), "list open");
    type_keys(&mut h, "\n", 1);
    assert_eq!(text(&h), format!("{FIRST}\nvar ok = tr\n"));
    let mut h = editor();
    type_keys(&mut h, "\nvar ok = tr", 1);
    type_keys(&mut h, "\t", 1);
    assert_eq!(text(&h), format!("{FIRST}\nvar ok = true"));
}

#[test]
fn a_completed_call_and_a_typed_parenthesis_make_one_pair() {
    let mut h = editor();
    type_keys(&mut h, "\nfn on_start() {\naudio.pl", 1);
    assert!(h.ui.scripts[PATH].completion.is_some(), "list open");
    type_keys(&mut h, "\t", 1);
    type_keys(&mut h, "(\"a.wav\")", 1);
    assert_eq!(
        text(&h),
        format!("{FIRST}\nfn on_start() {{\n    audio.play(\"a.wav\")")
    );
}

#[test]
fn a_block_typed_without_indentation_is_indented() {
    let bare: String = BLOCK
        .lines()
        .map(str::trim_start)
        .collect::<Vec<_>>()
        .join("\n");
    let mut h = editor();
    type_keys(&mut h, &format!("\n{bare}"), 1);
    assert_eq!(text(&h), format!("{FIRST}\n{BLOCK}"));
}

#[test]
fn pasted_code_keeps_its_indentation() {
    // Paste at the start of an empty line: verbatim.
    let mut h = editor();
    h.key(Key::Enter, Modifiers::NONE);
    h.clipboard = BLOCK.to_string();
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(text(&h), format!("{FIRST}\n{BLOCK}"));

    // Paste into a block (after Enter indented the line): the whole block
    // moves to that indentation, nothing more.
    let mut h = editor();
    type_keys(&mut h, "\nfn on_start() {\n", 1);
    h.clipboard = "let a = 1\nif a > 0 {\n    print(a)\n}".into();
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(
        text(&h),
        format!(
            "{FIRST}\nfn on_start() {{\n    let a = 1\n    if a > 0 {{\n        print(a)\n    }}"
        )
    );

    // Copied from deeper in another script, with Windows line breaks.
    let mut h = editor();
    type_keys(&mut h, "\nfn f() {\n", 1);
    h.clipboard = "        x = 1\r\n        y = 2\r\n".into();
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(
        text(&h),
        format!("{FIRST}\nfn f() {{\n    x = 1\n    y = 2\n")
    );
}

#[test]
fn a_typed_blank_line_survives() {
    let vars = "\nvar total = 0\nvar done = false\nvar elapsed = 0.0";
    let rest = "\n\nfn on_start() {\n    total = 1\n}";
    let want = format!("{FIRST}{vars}{rest}");
    for chars in [1, 2, 3, 40] {
        let mut h = editor();
        type_keys(&mut h, vars, chars);
        type_keys(&mut h, rest, chars);
        assert_eq!(text(&h), want, "{chars} per frame");
    }
    // Both Enters in one frame, right after the last letter.
    let mut h = editor();
    type_keys(&mut h, vars, 1);
    h.burst(vec![press(Key::Enter), press(Key::Enter)]);
    type_keys(&mut h, "fn on_start() {\n    total = 1\n}", 1);
    assert_eq!(text(&h), want);
}

#[test]
fn a_blank_line_typed_while_the_completion_list_is_open() {
    // `fals` + `e`: the list is open on a complete word; Enter, Enter is a
    // blank line, also when everything arrives in one frame.
    for split in [false, true] {
        let mut h = editor();
        type_keys(&mut h, "\nvar done = fals", 1);
        assert!(h.ui.scripts[PATH].completion.is_some(), "list open");
        if split {
            type_keys(&mut h, "e\n\nfn on_start() {", 1);
        } else {
            let mut ev = keyboard("e");
            ev.extend([press(Key::Enter), press(Key::Enter)]);
            ev.extend(keyboard("fn on_start() {"));
            h.burst(ev);
        }
        assert_eq!(
            text(&h),
            format!("{FIRST}\nvar done = false\n\nfn on_start() {{"),
            "split {split}"
        );
    }
    // Tab that takes a suggestion, then Enter, Enter: both newlines stay.
    let mut h = editor();
    type_keys(&mut h, "\nvar done = fal", 1);
    assert!(h.ui.scripts[PATH].completion.is_some(), "list open");
    h.burst(vec![press(Key::Tab), press(Key::Enter), press(Key::Enter)]);
    type_keys(&mut h, "fn on_start() {", 1);
    assert_eq!(
        text(&h),
        format!("{FIRST}\nvar done = false\n\nfn on_start() {{")
    );
}

#[test]
fn backspace_in_a_burst_keeps_the_order() {
    let mut h = editor();
    let mut ev = keyboard("\nvar ab");
    ev.push(press(Key::Backspace));
    ev.extend(keyboard("c\nvar d = 1"));
    h.burst(ev);
    h.idle();
    assert_eq!(text(&h), format!("{FIRST}\nvar ac\nvar d = 1"));
}

#[test]
fn undo_after_typing_restores_the_text() {
    let mut h = editor();
    type_keys(&mut h, "\nfn on_start() {\n    total = 1\n}", 1);
    assert_ne!(text(&h), FIRST);
    for _ in 0..40 {
        h.key(Key::Z, Modifiers::COMMAND);
    }
    assert_eq!(text(&h), FIRST, "undo walks back to the file");
}

#[test]
fn the_problems_strip_is_resized_by_dragging_its_handle() {
    // Enough problems to fill a taller strip (without any, it is one line).
    let source: String = (0..9)
        .map(|i| format!("fn f{i}() {{\n    let unused_{i} = {i}\n}}\n"))
        .collect();
    let mut h = Harness::new();
    h.core.write_script(PATH, &source, false).unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, PATH);
    for _ in 0..4 {
        h.idle();
    }
    let before = super::script_editor::problems_height(&h.ctx, 900.0);
    let strip = h
        .find_containing("unused variable `unused_0`")
        .expect("problems strip drawn");
    // The handle sits right above the strip's frame.
    let handle = egui::pos2(strip.center().x, strip.min.y - 4.0 - 3.0);
    h.drag(handle, handle - egui::vec2(0.0, 120.0), 6);
    h.idle();
    let after = super::script_editor::problems_height(&h.ctx, 900.0);
    assert!(
        after > before + 100.0,
        "dragging up grew the strip: {before} -> {after}"
    );
    let moved = h
        .find_containing("unused variable `unused_0`")
        .expect("problems strip drawn");
    assert!(moved.min.y < strip.min.y - 100.0, "the strip starts higher");
    assert_eq!(text(&h), source, "the drag typed nothing");
}

#[test]
fn soft_wrap_keeps_long_lines_inside_the_editor() {
    let mut h = Harness::new();
    let long = format!("// {} end_of_the_long_line", "word ".repeat(80));
    h.core.write_script(PATH, &long, false).unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, PATH);
    h.idle();
    h.idle();
    let panel = h.panel(&super::state::Tab::Script(PATH.into()));
    let code = h.find_containing("end_of_the_long_line").unwrap();
    assert!(
        code.width() > panel.width(),
        "off: the line runs past the edge"
    );

    let ctx = h.ctx.clone();
    super::commands::run(
        super::commands::Command::ToggleSoftWrap,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    assert!(h.ui.prefs.code_soft_wrap);
    h.idle();
    h.idle();
    let code = h.find_containing("end_of_the_long_line").unwrap();
    assert!(
        code.right() <= panel.right() + 1.0,
        "on: wrapped inside the panel ({code:?} in {panel:?})"
    );
    assert!(code.height() > 3.0 * 13.0, "on several rows: {code:?}");
}

/// VS Code's line keys work in the editor: Alt+Down moves the line (the
/// caret does not move to the next line), Shift+Alt+Down copies it,
/// Ctrl+Shift+K deletes it, each one Ctrl+Z, and Ctrl+D picks the word and
/// then its next occurrence, after which typing edits both.
/// Puts the caret of the editor at char `at`.
fn set_caret(h: &mut Harness, at: usize) {
    let id = super::script_editor::editor_id(PATH);
    let mut st = egui::TextEdit::load_state(&h.ctx, id).unwrap();
    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(
        egui::text::CCursor::new(at),
    )));
    st.store(&h.ctx, id);
}

#[test]
fn vs_code_line_keys_edit_lines_and_add_cursors() {
    let mut h = Harness::new();
    h.core
        .write_script(
            PATH,
            "var hp = 1\nvar speed = 2\nvar total = hp + hp",
            false,
        )
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, PATH);
    h.idle();
    h.idle();
    h.click(h.find_containing("var hp").expect("the code").center());
    set_caret(&mut h, 0);
    h.key(Key::ArrowDown, Modifiers::ALT);
    h.idle();
    assert_eq!(text(&h), "var speed = 2\nvar hp = 1\nvar total = hp + hp");
    // The caret followed the line: moving it back restores the text.
    h.key(Key::ArrowUp, Modifiers::ALT);
    h.idle();
    assert_eq!(text(&h), "var hp = 1\nvar speed = 2\nvar total = hp + hp");
    h.key(Key::ArrowDown, Modifiers::ALT | Modifiers::SHIFT);
    h.idle();
    assert_eq!(
        text(&h),
        "var hp = 1\nvar hp = 1\nvar speed = 2\nvar total = hp + hp"
    );
    h.key(Key::K, Modifiers::COMMAND | Modifiers::SHIFT);
    h.idle();
    assert_eq!(text(&h), "var hp = 1\nvar speed = 2\nvar total = hp + hp");
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    assert_eq!(
        text(&h),
        "var hp = 1\nvar hp = 1\nvar speed = 2\nvar total = hp + hp",
        "one undo step per line command"
    );
    h.key(Key::K, Modifiers::COMMAND | Modifiers::SHIFT);
    h.idle();
    // Ctrl+D on `hp` of the last line, twice, then type over both.
    let at = text(&h).find("hp +").unwrap();
    set_caret(&mut h, at);
    h.key(Key::D, Modifiers::COMMAND);
    h.idle();
    h.key(Key::D, Modifiers::COMMAND);
    h.idle();
    assert_eq!(h.ui.scripts[PATH].extra_cursors.len(), 1, "two cursors");
    type_keys(&mut h, "life", 1);
    let both = "var hp = 1\nvar speed = 2\nvar total = life + life";
    assert_eq!(text(&h), both);
    // Typed over several frames, it is still one Ctrl+Z (and Ctrl+Y).
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    assert_eq!(text(&h), "var hp = 1\nvar speed = 2\nvar total = hp + hp");
    h.key(Key::Y, Modifiers::COMMAND);
    h.idle();
    assert_eq!(text(&h), both);
    // Esc leaves one cursor; typing goes there only.
    let end = text(&h).chars().count();
    set_caret(&mut h, end);
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    assert!(h.ui.scripts[PATH].extra_cursors.is_empty());
    type_keys(&mut h, "!", 1);
    assert_eq!(
        text(&h),
        "var hp = 1\nvar speed = 2\nvar total = life + life!"
    );
    // Ctrl+L selects the line; typing replaces it.
    h.key(Key::L, Modifiers::COMMAND);
    h.idle();
    type_keys(&mut h, "x", 1);
    assert_eq!(text(&h), "var hp = 1\nvar speed = 2\nx");
}
