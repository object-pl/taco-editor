# Bundled fonts

| File | What | Source | Licence |
|---|---|---|---|
| `Phosphor-Thin.ttf` | Phosphor Icons, thin weight (family `Phosphor-Thin`), the icon set of the Object design system (`ph-thin`) | https://github.com/phosphor-icons/web, `src/thin/Phosphor-Thin.ttf` | MIT, see `LICENSE-Phosphor.txt` |

Only the font file is bundled, not the CSS or the other weights. The editor registers it with the text system at start and draws the icons of the activity rail as glyphs, so they are antialiased vector shapes at every scale. The code points used are listed in `crates/taco-app/src/icons.rs`; the full list is the `ph-thin` stylesheet of the source package.

Phosphor Icons is MIT-licensed, a permissive licence the repository already allows (`deny.toml` checks crates, and this is an asset). The licence text stays next to the font.
