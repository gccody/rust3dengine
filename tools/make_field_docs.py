#!/usr/bin/env python3
"""Generate the inspector's field tooltips from the engine's doc comments.

Every component field in `crates/ember-core` carries a `///` doc comment
(AGENTS.md requires it). The editor's generic inspector only sees a
component's JSON form, so this script turns those comments into a table
keyed like the inspector draws fields: `(path, field)`, where the path is
the component's JSON name (`nav_mesh_surface`) followed by the fields
holding a nested object (`collider.shape`), plus a fallback entry keyed by
the holding field's name alone (`shape`) for objects the inspector draws
on their own; for enums with data, `(path, variant)` and
`(path, variant field)`.

Writes `crates/ember-editor/src/gui/field_docs_table.rs`. Run it after
adding or documenting component fields; the unit test
`every_component_field_has_a_tooltip` fails while a field has no entry
(hand-written entries in `field_docs.rs` take precedence).

    python3 tools/make_field_docs.py
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORE = ROOT / "crates" / "ember-core" / "src"
OUT = ROOT / "crates" / "ember-editor" / "src" / "gui" / "field_docs_table.rs"
MAX_LEN = 420


def clean_doc(lines):
    text = " ".join(l.strip() for l in lines).strip()
    # Intra-doc links: [`Foo`] / [`Foo`](path) / [text](url) -> the text.
    text = re.sub(r"\[`([^`\]]+)`\]\([^)]*\)", r"\1", text)
    text = re.sub(r"\[`([^`\]]+)`\]", r"\1", text)
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = text.replace("`", "")
    text = re.sub(r"\s+", " ", text)
    # The first paragraph is the meaning; keep tooltips short.
    if len(text) > MAX_LEN:
        cut = text.rfind(". ", 0, MAX_LEN)
        text = text[: cut + 1] if cut > 80 else text[:MAX_LEN].rstrip() + "…"
    return text


def block_end(src, start):
    """Index just past the `}` matching the `{` at `start`."""
    depth = 0
    i = start
    while i < len(src):
        c = src[i]
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return i + 1
        elif c == '"':
            i += 1
            while i < len(src) and src[i] != '"':
                i += 2 if src[i] == "\\" else 1
        i += 1
    return len(src)


def split_items(body):
    """Splits a struct or enum body into items at top-level commas,
    keeping each item's leading doc comments and attributes."""
    items, cur, depth = [], [], 0
    i = 0
    while i < len(body):
        c = body[i]
        if body.startswith("//", i):
            j = body.find("\n", i)
            j = len(body) if j < 0 else j
            cur.append(body[i:j])
            i = j
            continue
        if c in "<([{":
            depth += 1
        elif c in ">)]}":
            depth -= 1
        if c == "," and depth == 0:
            items.append("".join(cur))
            cur = []
        else:
            cur.append(c)
        i += 1
    if "".join(cur).strip():
        items.append("".join(cur))
    return items


def parse_item(item):
    """(docs, attrs, rest) of one field or variant."""
    docs, attrs, rest = [], [], []
    for line in item.split("\n"):
        s = line.strip()
        if s.startswith("///"):
            docs.append(s[3:])
        elif s.startswith("//"):
            continue
        elif s.startswith("#[") or (attrs and attrs[-1].count("[") > attrs[-1].count("]")):
            if attrs and attrs[-1].count("[") > attrs[-1].count("]"):
                attrs[-1] += s
            else:
                attrs.append(s)
        elif s:
            rest.append(s)
    return docs, " ".join(attrs), " ".join(rest)


def serde_name(name, attrs):
    m = re.search(r'rename\s*=\s*"([^"]+)"', attrs)
    return m.group(1) if m else name


def base_type(ty):
    ty = ty.strip()
    for wrapper in ("Option", "Vec", "Box", "Arc"):
        m = re.fullmatch(wrapper + r"<(.*)>", ty)
        if m:
            return base_type(m.group(1))
    m = re.fullmatch(r"\[(.*);.*\]", ty)
    if m:
        return base_type(m.group(1))
    return ty.split("::")[-1]


def parse_sources():
    structs, enums = {}, {}
    for path in sorted(CORE.rglob("*.rs")):
        src = path.read_text()
        for m in re.finditer(r"pub struct (\w+)(?:<[^>{]*>)?\s*\{", src):
            body = src[m.end() : block_end(src, m.end() - 1) - 1]
            fields = []
            for item in split_items(body):
                docs, attrs, rest = parse_item(item)
                fm = re.match(r"pub(?:\([^)]*\))?\s+(\w+)\s*:\s*(.+)$", rest)
                if not fm or re.search(r"serde\([^)]*\bskip\b", attrs):
                    continue
                fields.append((serde_name(fm.group(1), attrs), fm.group(2), clean_doc(docs)))
            structs.setdefault(m.group(1), fields)
        for m in re.finditer(r"pub enum (\w+)(?:<[^>{]*>)?\s*\{", src):
            body = src[m.end() : block_end(src, m.end() - 1) - 1]
            variants = []
            for item in split_items(body):
                # The variant's own docs come before its `{`; the docs of
                # its fields are inside the braces.
                head, brace, tail = item, "", ""
                code = "\n".join(
                    l for l in item.split("\n") if not l.strip().startswith("//")
                )
                if "{" in code:
                    k = item.index("{", item.index(code.strip()[:1]) if code.strip() else 0)
                    head, brace, tail = item[:k], "{", item[k + 1 : item.rindex("}")]
                docs, attrs, rest = parse_item(head)
                vm = re.match(r"(\w+)", rest)
                if not vm:
                    continue
                name = serde_name(vm.group(1), attrs)
                vfields = []
                if brace:
                    for f in split_items(tail):
                        fdocs, fattrs, frest = parse_item(f)
                        fm = re.match(r"(\w+)\s*:\s*(.+)$", frest)
                        if fm:
                            vfields.append(
                                (serde_name(fm.group(1), fattrs), fm.group(2), clean_doc(fdocs))
                            )
                variants.append((name, clean_doc(docs), vfields))
            enums.setdefault(m.group(1), variants)
    return structs, enums


def components():
    src = (CORE / "world.rs").read_text()
    m = re.search(r"define_components!\s*\{(.*?)\n\}", src, re.S)
    return re.findall(r"\w+\s*=>\s*(\w+)\s*:\s*([\w:]+)", m.group(1))


def main():
    structs, enums = parse_sources()
    table = {}
    # Fields of enum variants sharing a name (a Wall's and a Ramp's
    # `length`) are drawn at the same path: their tooltip names each.
    variant_docs = {}

    def add(owner, key, doc, variant=None):
        if not doc:
            return
        if variant is not None:
            entries = variant_docs.setdefault((owner, key), [])
            if (variant, doc) not in entries:
                entries.append((variant, doc))
            return
        if (owner, key) not in table:
            table[(owner, key)] = doc

    def nested(path, field_name, ty, stack):
        """Entries for the object held by field `field_name` (at `path`):
        keyed by its full path and, as a fallback, by the field name."""
        t = base_type(ty)
        if t in stack or len(stack) > 6:
            return
        inner = f"{path}.{field_name}"
        if t in structs:
            for key, fty, doc in structs[t]:
                add(inner, key, doc)
                add(field_name, key, doc)
                nested(inner, key, fty, stack + [t])
        elif t in enums:
            for vname, vdoc, vfields in enums[t]:
                add(inner, vname, vdoc)
                add(field_name, vname, vdoc)
                for key, fty, doc in vfields:
                    add(inner, key, doc, vname)
                    add(field_name, key, doc, vname)
                    nested(inner, key, fty, stack + [t])

    for json_name, ty in components():
        t = base_type(ty)
        for key, fty, doc in structs.get(t, []):
            add(json_name, key, doc)
            nested(json_name, key, fty, [t])
        for vname, vdoc, vfields in enums.get(t, []):
            add(json_name, vname, vdoc)
    for (owner, key), entries in variant_docs.items():
        if (owner, key) in table:
            continue
        docs = {d for _, d in entries}
        if len(docs) == 1:
            table[(owner, key)] = entries[0][1]
        else:
            table[(owner, key)] = "\n".join(f"{v}: {d}" for v, d in entries)
    lines = [
        "// @generated by tools/make_field_docs.py from the doc comments of",
        "// crates/ember-core: do not edit by hand (hand-written tooltips go",
        "// in field_docs.rs, which takes precedence).",
        "",
        "/// `(owner, field, tooltip)`, sorted by owner and field.",
        "pub(super) const FIELD_DOCS: &[(&str, &str, &str)] = &[",
    ]
    for (owner, key), doc in sorted(table.items()):
        esc = doc.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")
        lines.append(f'    ("{owner}", "{key}", "{esc}"),')
    lines.append("];")
    OUT.write_text("\n".join(lines) + "\n")
    print(f"wrote {len(table)} entries to {OUT.relative_to(ROOT)}", file=sys.stderr)


if __name__ == "__main__":
    main()
