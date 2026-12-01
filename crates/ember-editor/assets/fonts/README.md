# Editor fonts

| File | Font | License |
|------|------|---------|
| `Inter-Regular.ttf`, `Inter-SemiBold.ttf` | Inter 4.1 (rsms/inter) | SIL OFL 1.1 (`Inter-LICENSE.txt`) |
| `JetBrainsMono-Regular.ttf` | JetBrains Mono 2.304 | SIL OFL 1.1 (`JetBrainsMono-LICENSE.txt`) |
| `Phosphor.ttf` | Phosphor Icons (regular), from egui-phosphor 0.14 | MIT (`Phosphor-LICENSE.txt`) |

The fonts are subset with fontTools so they never compete for the same
code points: the text fonts drop the Unicode private-use area
(U+E000–U+F8FF) and the icon font keeps only that area. egui picks the
first font in a family that has a glyph, so without the subsetting Inter's
own private-use glyphs would replace icons and Phosphor's placeholder Latin
glyphs would replace text.

```sh
pyftsubset Inter-Regular.ttf --unicodes="U+0000-DFFF,U+F900-FFFF,U+10000-10FFFF" --layout-features='*' --glyph-names --notdef-outline --name-IDs='*'
pyftsubset Phosphor.ttf --unicodes="U+E000-F8FF" --notdef-outline --name-IDs='*'
```
