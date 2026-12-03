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
fn a_block_typed_with_tabs_keeps_its_shape() {
    let tabs = BLOCK.replace("    ", "\t");
    let mut h = editor();
    type_keys(&mut h, &format!("\n{tabs}"), 1);
    assert_eq!(text(&h), format!("{FIRST}\n{BLOCK}"));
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
    // Enter that takes a suggestion, then Enter, Enter: both newlines stay.
    let mut h = editor();
    type_keys(&mut h, "\nvar done = fal", 1);
    assert!(h.ui.scripts[PATH].completion.is_some(), "list open");
    h.burst(vec![
        press(Key::Enter),
        press(Key::Enter),
        press(Key::Enter),
    ]);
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
