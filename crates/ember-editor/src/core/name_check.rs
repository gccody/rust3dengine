//! Script-checker warnings for names the engine looks up at run time: an
//! input action, an audio bus, an animation parameter or state, a
//! collision layer, or the path of a scene, prefab, sound or other file.
//!
//! `input.action_pressed("quiksave")` compiles (the argument is just a
//! `str`) and then fails every frame the line runs, cutting the rest of the
//! hook short — a HUD drawn after it vanishes. Tags and script fields were
//! already checked against the project ([`super::find_lint`]); this does
//! the same for every argument the engine declares as a name
//! (`ember_runtime::bindings_names`): the compiler lists the string
//! constants passed there ([`spark::Module::named_literals`]) and each is
//! compared with what the project defines, with the closest existing name
//! as a quick fix (when the argument is the literal itself, not a
//! constant). The same check runs in the script editor, the language
//! server (VS Code and others), `script.check` and `ember-editor check`.
//!
//! What the project defines comes from the name index's snapshot (files,
//! animation graphs; see [`super::find_lint`]) and from the editor's
//! settings (input map, audio buses, collision layers), gathered into
//! [`ProjectFacts`] only when a script passes such a name.

use std::collections::BTreeSet;

use ember_runtime::bindings_names as kinds;
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::spark::{self, NamedLiteral};
use ember_runtime::{ScriptDiagnostic, script_diagnostics};

use super::find_lint::ProjectNames;

/// The names the project's settings define (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct ProjectFacts {
    /// Actions of the input map (`None`: the map could not be read, so
    /// actions are not checked).
    pub(crate) actions: Option<BTreeSet<String>>,
    /// Contexts of the input map.
    pub(crate) contexts: Option<BTreeSet<String>>,
    /// Built-in and project audio buses.
    pub(crate) buses: BTreeSet<String>,
    /// Collision layer names.
    pub(crate) layers: BTreeSet<String>,
    /// File name of the input map (for messages).
    pub(crate) input_file: String,
}

/// The file extensions a path of asset `kind` must have, or `None` when
/// `kind` is not a file kind.
fn file_extensions(kind: &str) -> Option<&'static [&'static str]> {
    if kind == kinds::SEQUENCE {
        return Some(&[ember_runtime::core::sequence::SEQUENCE_EXTENSION]);
    }
    ember_runtime::bindings::asset_type_extensions(kind)
}

/// Does `path` end with one of `exts` (case-insensitively)?
fn has_extension(path: &str, exts: &[&str]) -> bool {
    let lower = path.to_ascii_lowercase();
    exts.is_empty() || exts.iter().any(|e| lower.ends_with(e))
}

/// What a missing name of `kind` is called in messages, and where the
/// project defines such names.
fn describe(kind: &str, facts: &ProjectFacts) -> (&'static str, String) {
    match kind {
        kinds::INPUT_ACTION => (
            "input action",
            format!(
                "add it with File → Input Actions… (the project's `{}`)",
                facts.input_file
            ),
        ),
        kinds::INPUT_CONTEXT => (
            "input context",
            "add it with File → Input Actions…".to_string(),
        ),
        kinds::AUDIO_BUS => (
            "audio bus",
            "add it in Project Settings → Audio".to_string(),
        ),
        kinds::ANIM_PARAM => (
            "animation parameter",
            "add it to the animation graph (open the `.animgraph.ron` file)".to_string(),
        ),
        kinds::ANIM_STATE => (
            "animation state",
            "add it to the animation graph (open the `.animgraph.ron` file)".to_string(),
        ),
        kinds::PHYSICS_LAYER => (
            "collision layer",
            "add it in Project Settings → Physics".to_string(),
        ),
        _ => ("name", String::new()),
    }
}

/// Warnings for the named literals of a script (at `path`, with `source`)
/// that the project does not define.
pub(crate) fn name_warnings(
    literals: &[NamedLiteral],
    source: &str,
    path: &str,
    project: &ProjectNames,
    facts: &ProjectFacts,
    assets: &dyn AssetSource,
) -> Vec<ScriptDiagnostic> {
    let mut diags = Vec::new();
    for l in literals {
        if let Some(d) = check_one(l, source, project, facts, assets) {
            diags.push(d);
        }
    }
    script_diagnostics(path, source, &diags)
}

/// The warning for one literal, if its name is unknown.
fn check_one(
    l: &NamedLiteral,
    source: &str,
    project: &ProjectNames,
    facts: &ProjectFacts,
    assets: &dyn AssetSource,
) -> Option<spark::Diagnostic> {
    let call = l.function.trim_start_matches("entity.");
    // A quick fix replaces the literal itself, not a constant naming it.
    let literal = source
        .get(l.span.start as usize..l.span.end as usize)
        .is_some_and(|t| t.starts_with('"'));
    if let Some(exts) = file_extensions(&l.kind) {
        return check_file(l, call, exts, literal, project, assets);
    }
    let known: Option<&BTreeSet<String>> = match &*l.kind {
        kinds::INPUT_ACTION => facts.actions.as_ref(),
        kinds::INPUT_CONTEXT => facts.contexts.as_ref(),
        kinds::AUDIO_BUS => Some(&facts.buses),
        kinds::ANIM_PARAM => Some(&project.anim_params),
        kinds::ANIM_STATE => Some(&project.anim_states),
        kinds::PHYSICS_LAYER => Some(&facts.layers),
        _ => None,
    };
    let known = known?;
    if known.contains(&l.text) {
        return None;
    }
    let (what, fix) = describe(&l.kind, facts);
    let mut d = spark::Diagnostic::warning(
        format!(
            "no {what} is named \"{}\" in this project; `{call}` fails every time this line runs",
            l.text
        ),
        l.span,
    );
    if let Some(close) = spark::did_you_mean(&l.text, known.iter().map(String::as_str)) {
        d = d.with_note(format!("help: did you mean \"{close}\"?"));
        if literal {
            d = d.with_replacement(format!("{close:?}"));
        }
    } else if !known.is_empty() && known.len() <= 12 {
        let list: Vec<String> = known.iter().map(|n| format!("\"{n}\"")).collect();
        d = d.with_note(format!("help: the project's {what}s: {}", list.join(", ")));
    }
    if !fix.is_empty() {
        d = d.with_note(format!("help: {fix}"));
    }
    Some(d)
}

/// The warning for a file path that is invalid, missing or of the wrong
/// kind.
fn check_file(
    l: &NamedLiteral,
    call: &str,
    exts: &[&str],
    literal: bool,
    project: &ProjectNames,
    assets: &dyn AssetSource,
) -> Option<spark::Diagnostic> {
    let kind_list = exts.join(", ");
    let Ok(path) = normalize_path(&l.text) else {
        return Some(spark::Diagnostic::warning(
            format!(
                "\"{}\" is not a project path (use a path relative to the project folder, with `/`)",
                l.text
            ),
            l.span,
        ));
    };
    let exists = project.files.contains(&path) || assets.exists(&path);
    if exists {
        if has_extension(&path, exts) {
            return None;
        }
        return Some(
            spark::Diagnostic::warning(
                format!(
                    "\"{}\" is not a {} file; `{call}` expects {kind_list}",
                    l.text, l.kind
                ),
                l.span,
            )
            .with_note(format!("help: pass a {kind_list} file")),
        );
    }
    let candidates = project.files.iter().filter(|f| has_extension(f, exts));
    let mut d = spark::Diagnostic::warning(
        format!(
            "no file \"{}\" in this project; `{call}` fails every time this line runs",
            l.text
        ),
        l.span,
    );
    if let Some(close) = spark::did_you_mean(&path, candidates.map(String::as_str)) {
        d = d.with_note(format!("help: did you mean \"{close}\"?"));
        if literal {
            d = d.with_replacement(format!("{close:?}"));
        }
    } else {
        d = d.with_note(format!(
            "help: drag the {} file from the Assets panel into the script to insert its path",
            l.kind
        ));
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::spark::Span;

    #[derive(Debug)]
    struct NoFiles;
    impl AssetSource for NoFiles {
        fn read(&self, path: &str) -> Result<Vec<u8>, ember_runtime::core::assets::AssetError> {
            Err(ember_runtime::core::assets::AssetError::NotFound(
                path.to_string(),
            ))
        }
        fn exists(&self, _path: &str) -> bool {
            false
        }
        fn list(&self) -> Vec<String> {
            Vec::new()
        }
    }

    fn lit(kind: &str, text: &str, source: &str) -> NamedLiteral {
        let start = source.find(&format!("\"{text}\"")).unwrap();
        NamedLiteral {
            kind: kind.into(),
            text: text.into(),
            span: Span::new(
                start as u32,
                (start + text.len() + 2) as u32,
                1,
                start as u32 + 1,
            ),
            function: "input.action_pressed".into(),
        }
    }

    fn facts() -> ProjectFacts {
        ProjectFacts {
            actions: Some(["quicksave", "jump"].map(String::from).into()),
            contexts: Some(BTreeSet::new()),
            buses: ["master", "sfx"].map(String::from).into(),
            layers: ["default", "player"].map(String::from).into(),
            input_file: "input.ron".into(),
        }
    }

    #[test]
    fn an_unknown_action_gets_the_closest_one_as_a_quick_fix() {
        let src = "if input.action_pressed(\"quiksave\") { }";
        let l = lit(kinds::INPUT_ACTION, "quiksave", src);
        let d = check_one(&l, src, &ProjectNames::default(), &facts(), &NoFiles).unwrap();
        assert!(d.message.contains("no input action is named \"quiksave\""));
        assert_eq!(d.suggestion.as_deref(), Some("\"quicksave\""));
        // Known names pass.
        let src = "input.action_pressed(\"jump\")";
        let l = lit(kinds::INPUT_ACTION, "jump", src);
        assert!(check_one(&l, src, &ProjectNames::default(), &facts(), &NoFiles).is_none());
        // An unreadable input map checks nothing.
        let none = ProjectFacts::default();
        let l = lit(kinds::INPUT_ACTION, "jump", src);
        assert!(check_one(&l, src, &ProjectNames::default(), &none, &NoFiles).is_none());
    }

    #[test]
    fn a_constant_gets_the_hint_but_no_replacement() {
        let src = "const A = \"quiksave\"\nfn f() { input.action_pressed(A) }";
        let mut l = lit(kinds::INPUT_ACTION, "quiksave", src);
        let at = src.rfind('A').unwrap() as u32;
        l.span = Span::new(at, at + 1, 2, 1);
        let d = check_one(&l, src, &ProjectNames::default(), &facts(), &NoFiles).unwrap();
        assert!(d.suggestion.is_none());
        assert!(d.notes.iter().any(|n| n.contains("quicksave")));
    }

    #[test]
    fn paths_must_exist_and_be_of_the_right_kind() {
        let project = ProjectNames {
            files: [
                "prefabs/enemy.prefab.ron",
                "sounds/hit.wav",
                "textures/hit.png",
            ]
            .map(String::from)
            .into(),
            ..ProjectNames::default()
        };
        let src = "world.instantiate(\"prefabs/enmy.prefab.ron\", p)";
        let l = lit("prefab", "prefabs/enmy.prefab.ron", src);
        let d = check_one(&l, src, &project, &facts(), &NoFiles).unwrap();
        assert!(d.message.contains("no file"), "{}", d.message);
        assert_eq!(
            d.suggestion.as_deref(),
            Some("\"prefabs/enemy.prefab.ron\"")
        );
        let src = "audio.play(\"textures/hit.png\")";
        let l = lit("sound", "textures/hit.png", src);
        let d = check_one(&l, src, &project, &facts(), &NoFiles).unwrap();
        assert!(d.message.contains("is not a sound file"), "{}", d.message);
        let src = "audio.play(\"sounds/hit.wav\")";
        let l = lit("sound", "sounds/hit.wav", src);
        assert!(check_one(&l, src, &project, &facts(), &NoFiles).is_none());
        let src = "audio.play(\"../x.wav\")";
        let l = lit("sound", "../x.wav", src);
        let d = check_one(&l, src, &project, &facts(), &NoFiles).unwrap();
        assert!(d.message.contains("not a project path"), "{}", d.message);
    }

    #[test]
    fn buses_layers_and_animation_names_are_checked() {
        let project = ProjectNames {
            anim_params: ["speed".to_string()].into(),
            anim_states: ["Run".to_string()].into(),
            ..ProjectNames::default()
        };
        for (kind, good, bad) in [
            (kinds::AUDIO_BUS, "sfx", "sxf"),
            (kinds::PHYSICS_LAYER, "player", "playr"),
            (kinds::ANIM_PARAM, "speed", "sped"),
            (kinds::ANIM_STATE, "Run", "Rnu"),
        ] {
            let src = format!("f(\"{good}\") f(\"{bad}\")");
            let l = lit(kind, good, &src);
            assert!(check_one(&l, &src, &project, &facts(), &NoFiles).is_none());
            let l = lit(kind, bad, &src);
            let d = check_one(&l, &src, &project, &facts(), &NoFiles).unwrap();
            assert_eq!(d.suggestion, Some(format!("{good:?}")), "{kind}");
        }
    }
}
