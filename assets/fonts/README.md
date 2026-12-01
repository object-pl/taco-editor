# Bundled fonts

| File | What | Source | Licence |
|---|---|---|---|
| `Phosphor-Thin.ttf` | Phosphor Icons, thin weight (family `Phosphor-Thin`), the icon set of the Object design system (`ph-thin`) | https://github.com/phosphor-icons/web, `src/thin/Phosphor-Thin.ttf` | MIT, see `LICENSE-Phosphor.txt` |

Only the font file is bundled, not the CSS or the other weights. The editor registers it with the text system at start and draws the icons of the activity rail as glyphs, so they are antialiased vector shapes at every scale. The code points used are listed in `crates/taco-app/src/icons.rs`; the full list is the `ph-thin` stylesheet of the source package.

Phosphor Icons is MIT-licensed, a permissive licence the repository already allows (`deny.toml` checks crates, and this is an asset). The licence text stays next to the font.

## IBM Plex (the browser build)

| File | What | Source | Licence |
|---|---|---|---|
| `IBMPlexSans-Variable.ttf` | IBM Plex Sans, variable (width and weight), upright | https://github.com/IBM/plex, as Google Fonts ships it | SIL Open Font License 1.1, see `LICENSE-IBMPlex.txt` |
| `IBMPlexMono-Regular.ttf`, `-Medium`, `-SemiBold`, `-Bold`, `-Italic` | IBM Plex Mono | https://github.com/IBM/plex | SIL Open Font License 1.1 |

A browser has no system fonts the editor can use, so `scripts/build-web.sh` copies these files next to the bundle and the page fetches them before the first frame. The desktop and Android builds do not bundle them: they use the family when it is installed and fall back to a system font (`taco-render`, `Family`). The OFL allows bundling and redistributing the unmodified fonts with software; the fonts are not sold on their own and keep their name, and the licence text stays in this folder. `deny.toml` checks crates and the OFL is not a crate licence, so this is a decision made here: OFL 1.1 is a permissive licence for fonts, the same standing as MIT for Phosphor.
