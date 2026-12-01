//! "Did you mean ...?" suggestions for misspelled names.
//!
//! Typos are the most common compile error in an editor where scripts are
//! written by hand, and a precise suggestion fixes them faster than any
//! documentation. Candidates are ranked by the optimal-string-alignment
//! distance (Levenshtein plus adjacent transpositions, so `pisition` and
//! `posiiton` both find `position`); a candidate is only offered when it is
//! close relative to the name's length, so unrelated names are never
//! suggested. Ties are broken alphabetically to keep diagnostics
//! deterministic.

/// Names longer than this are not compared (bounds the work per lookup).
const MAX_LEN: usize = 64;

/// Returns the candidate closest to `name`, if any is close enough.
pub(crate) fn did_you_mean<'a, I>(name: &str, candidates: I) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    if name.is_empty() || name.len() > MAX_LEN {
        return None;
    }
    let limit = match name.chars().count() {
        0..=2 => 1,
        3..=5 => 2,
        n => (n / 3).max(2),
    };
    let lower = name.to_ascii_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for cand in candidates {
        if cand == name || cand.is_empty() || cand.len() > MAX_LEN {
            continue;
        }
        // A difference in case only is the best possible match.
        let d = if cand.eq_ignore_ascii_case(name) {
            0
        } else {
            distance(&lower, &cand.to_ascii_lowercase())
        };
        if d > limit {
            continue;
        }
        let better = match best {
            None => true,
            Some((bd, bc)) => d < bd || (d == bd && cand < bc),
        };
        if better {
            best = Some((d, cand));
        }
    }
    best.map(|(_, c)| c.to_string())
}

/// Optimal string alignment distance between two strings.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let w = b.len() + 1;
    let mut d = vec![0usize; (a.len() + 1) * w];
    for (i, row) in d.chunks_mut(w).enumerate() {
        row[0] = i;
    }
    for (j, cell) in d.iter_mut().take(w).enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[(i - 1) * w + j] + 1)
                .min(d[i * w + j - 1] + 1)
                .min(d[(i - 1) * w + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[(i - 2) * w + j - 2] + 1);
            }
            d[i * w + j] = v;
        }
    }
    d[a.len() * w + b.len()]
}

/// Common names from other languages for Spark's built-in types.
pub(crate) fn type_alias_hint(name: &str) -> Option<&'static str> {
    Some(match name {
        "string" | "String" | "text" => "str",
        "integer" | "i32" | "i64" | "long" | "usize" | "Int" => "int",
        "f32" | "f64" | "double" | "number" | "real" | "Float" => "float",
        "boolean" | "Bool" => "bool",
        "Vector2" | "Vec2" => "vec2",
        "Vector3" | "Vec3" | "vector" => "vec3",
        "Quaternion" | "Quat" | "quaternion" => "quat",
        "Entity" | "GameObject" | "Node" => "entity",
        "void" | "None" | "()" => "unit",
        _ => return None,
    })
}

/// Builtin functions people often call as free functions although Spark
/// spells them as methods.
pub(crate) fn method_hint(name: &str) -> Option<&'static str> {
    Some(match name {
        "len" | "length" | "size" | "count" => "x.len()",
        "push" | "append" => "array.push(value)",
        "keys" => "map.keys()",
        "abs" | "sqrt" | "sin" | "cos" | "floor" | "ceil" | "round" | "min" | "max" | "clamp"
        | "lerp" | "pow" | "random" => "math.<function>(...)",
        "normalize" => "v.normalized()",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_close_names() {
        let c = ["position", "rotation", "scale", "color"];
        assert_eq!(did_you_mean("colr", c), Some("color".into()));
        assert_eq!(did_you_mean("posiiton", c), Some("position".into()));
        assert_eq!(did_you_mean("pisition", c), Some("position".into()));
        assert_eq!(did_you_mean("Color", c), Some("color".into()));
        assert_eq!(did_you_mean("velocity", c), None);
        assert_eq!(did_you_mean("x", ["y", "xy"]), Some("xy".into()));
        assert_eq!(did_you_mean("", c), None);
        assert_eq!(did_you_mean("color", c), None, "exact names are not typos");
    }

    #[test]
    fn ties_are_deterministic() {
        assert_eq!(did_you_mean("ab", ["ac", "aa"]), Some("aa".into()));
        assert_eq!(did_you_mean("ab", ["aa", "ac"]), Some("aa".into()));
    }

    #[test]
    fn distance_metric() {
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("ab", "ba"), 1);
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("abc", ""), 3);
        assert_eq!(distance("same", "same"), 0);
    }

    #[test]
    fn hints() {
        assert_eq!(type_alias_hint("string"), Some("str"));
        assert_eq!(type_alias_hint("int"), None);
        assert_eq!(method_hint("len"), Some("x.len()"));
    }
}
