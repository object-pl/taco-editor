# Look: themes and measures

The look of Taco follows Phenome Volumetric, which draws its shell with `@object/kit-editor`. The numbers and rules below are
the ones that kit uses. They are written down here and implemented in `taco-ui` and `taco-app`; no CSS or React code is
copied. The source of each number is the kit's `structure.css` and the token sheets of `@object/themes`.

## Themes

Eight themes, in the order of the theme list: Light, Dark, Ember, Tidewater, Contrast Night, Dune, Parchment, Contrast Day.
Dark is the default. The setting is `theme = "<id>"` in `machine.toml`, `group.toml` or the project settings, with the ids
`light`, `dark`, `ember`, `tidewater`, `contrast-night`, `dune`, `parchment`, `contrast-day`. The older values `dark` and
`high-contrast` still work; `high-contrast` means Contrast Night.

- Palette: `Theme: Choose theme` lists the eight themes with their base (dark or light) and marks the current one.
- `Ctrl+Alt+H` (`Theme: Toggle high contrast`) switches to the matching contrast theme: Contrast Night for a dark base,
  Contrast Day for a light one. Pressed again it returns to the theme that was set before, or to Dark or Light when none
  is remembered.
- The values are in `crates/taco-ui/src/theme.rs`. Light and Dark are the neutral paper of the kit (`#f0f0f0` and `#1e1e1e`)
  with the Phenome binding of the roles (navy cue, saffron action). The other six are the table of Volumetric.

### Roles

| Field of `Theme` | Role in the kit | Use |
|---|---|---|
| `canvas` | page (`--bg-base`) | the page behind the cards |
| `on_canvas` | `--text-main` | a line drawn on the page: the splitter line |
| `paper` | `--paper` | every card and the editor |
| `raised`, `raised_hover` | `--surface-section`, `-hover` | a section in a card, a hovered tab |
| `hover`, `selection` | `--paper-fill-hover`, `-selected` | hovered and selected rows and tools, selected text, the current line |
| `line`, `line_strong` | `--paper-line`, `--paper-line-focus` | frames of cards and separators; frames of inputs and menus |
| `text`, `text_muted`, `disabled` | ink, muted ink, disabled ink | text |
| `cue` | `--paper-cue` | the line and icon of the selected tool; numbers, keywords and types in code |
| `note` | `--paper-orange` | warnings and problems; strings in code |
| `tabs`, `tab_active` | `--paper-tabs`, `--paper-tab-active` | the tab strip and the open tab |
| `accent`, `accent_hover`, `accent_active`, `on_accent` | action colours | the primary button |
| `focus` | ink | the focus outline |

**The page.** Light and Dark have no page colour of their own in the kit; Taco uses the page of the Object product,
teal 950 (`#0f2d28`), flat. The other six themes bring a page colour (Ember `#14100d`, Tidewater `#10161e`, Contrast Night
`#1a1a1a`, Dune `#1f3a40`, Parchment `#3a291b`, Contrast Day `#000000`), and Taco uses it. The gradient of the product page is
not drawn.

**Colour vision.** The owner reads red and green alike, so no role is a green or a red. The cue is blue, yellow or violet; the
note is orange, brown or saffron and always comes with an icon or a word ("error", "warning", the problem count). A state is
never told by colour alone: the focus is an outline in the ink, the open tab has the ink where the others have the muted ink,
a keyword is bold and a comment is italic, a drop target under the pointer is larger as well as brighter. The only red in the
window is the hover fill of the close button, which is the convention of Windows and has the cross glyph.

**Code colours** come from the roles, as the kit's code editor derives them (`crates/taco-app/src/syntax.rs`): comment muted
italic, string `note`, number and constant `cue`, keyword and type `cue` bold, function ink bold, operator and punctuation
muted, attribute and parameter ink italic, link `cue` underlined.

**Contrast checks** (`theme.rs`, `cargo test -p taco-ui`) run for every theme: text pairs 4.5:1 (ink and muted ink on paper,
section, selected and hover fills, note on paper and section, the button label on its three fills, text on the page, the tab
labels), frames and cues 3:1, 7:1 for the two contrast themes, fills at least 1.08 apart, no green among the action colours,
the note colour between orange and brown.

## Measures

A grid of 4 px. Checked by tests in `crates/taco-app/tests/ui.rs` (`every_gap_between_cards_is_4_px...`).

| What | Measure |
|---|---|
| Window padding, gap between cards | 4 px |
| Card | paper fill, 1 px frame in `line`, square corners, no shadow; the content sits inside the frame |
| Top bar | 40 px card; wordmark "taco" in Major Mono Display 14 px; menus; the document in mono muted; the status line at the right; on Windows the window buttons at the right end |
| Rail | 44 px card, 32 px icon buttons, 5 px padding, 4 px gap; an open panel has the selected fill, a 1 px frame and the icon in `cue` |
| Panel header | 32 px and a 1 px line under it: a 12 px icon, the title in mono 11 px semibold capitals, options (segmented control), counter in muted mono, a status slot, icon buttons; 12 px left padding, 8 px right, 8 px between parts |
| Text | 12 px sans on 16 px lines; 11 px mono for counters, status and key hints; code 12 px on 20 px lines |
| Controls | 24 px high; rows of trees and lists 24 px; a highlighted row stops 12 px inside the frame of the panel |
| Icons | Phosphor Thin: 16 px by default, 12 px in small controls (the icon before a title, the tab close button) |
| Window buttons (Windows) | 46 x 38 px inside the top bar card; glyphs 10 px, from Segoe Fluent Icons where installed |
| Splitter | the 4 px gap itself |
| Touch | rows and controls 36 and 40 px, panel headers 40 px, the grab area of a splitter 10 px each side |

There is no bottom status bar. The caret position, the language, the indent and the count of unsaved files are in the
right end of the tab strip of the editor; what happens (a task finished, a session changed, an agent asks, a problem in the
settings files) is the status line in the top bar, which is the polite live region for screen readers. The accessible
node "Status" still carries every value, as the bar did.

### Focus

The focus is a 1 px outline in the ink on the focused element: the button, the input, the current row of a tree or a list,
the open tab while the tab strip has the focus. Inside a frame the outline sits 1 px further in, so both lines show. A panel
never gets a ring around it; the frame of every panel is the same 1 px line whether it has the focus or not.

### Splitter

A splitter is the 4 px gap between two cards and draws nothing at rest. A 1 px line in the middle of the gap, in the colour
of text on the page, shows while the pointer is over it, while it is dragged and while it has keyboard focus. The grab area
reaches 3 px over the edges of the cards (10 px on touch). Arrow keys move it 8 px, Shift 32 px, Home and End to the ends.

### Find in files

The field sits at the bottom of the Explorer card, in an 8 px frame of padding: 24 px high (40 px on touch), a 1 px frame in
`line_strong`, the magnifier (16 px) at the left and the hint in mono 11 px, "Find in files...  Ctrl+Shift+F". At rest its
frame, icon and text are drawn at 50% strength. It is at full strength while the pointer is over the field and the 8 px around
it, while it has the focus, while it holds text, and always on a touch screen, which has no pointer to wake it. The dimming
is a choice for calm; the label "Search in files" and the full strength under the focus keep it usable for a screen reader
and a keyboard.

Ctrl+Shift+F focuses the field and opens the side bar if it is closed. Enter runs the search; the results then take the place
of the tree in the card, with a line "N results in M files" above them, and the header counter reads "N results". Escape in the
field, Escape in the results, an emptied field and "View: Show explorer" end the search and bring the tree back. Escape with no
search on moves the focus to the open file, as in every panel. Down in the field moves into the results.

### Menus

The menu bar has File, View and Go. An item shows the name of the action without the category: the command "View: Toggle
side bar" is "Toggle side bar" in the View menu. A command of another category goes into a submenu named after the category,
made at the first command of that category: View > Theme > Toggle high contrast, View > Search > Find in files, File >
Settings > Open project settings. A submenu with one command is still a submenu. A command without a category ("Go to file...")
is a plain item. The command palette keeps the whole title, "Search: Find in files", as VS Code does.

An item with a submenu has a 12 px caret at the right in place of a shortcut; the submenu is a second card (1 px frame in
`line_strong`, same row height) to the right of the item, to the left when it does not fit, aligned with the item's row.
Keys: Right or Enter on the item opens it and moves the highlight into it; Up and Down move in it; Left closes it and
keeps the menu; Escape closes the submenu first and the menu second; Enter on an item of the submenu runs it. Right on an item
without a submenu goes to the next menu of the bar, Left (with no submenu open) to the previous one. Pointer: the pointer
staying 200 ms on an item opens its submenu, or closes the open one when the item has none. The submenu is a child of its
item, so a pointer that crosses other items on its way to the submenu is back on the item before the 200 ms are over and
finds the submenu still open. A click opens a submenu at once, a tap does the same on a touch screen. Choosing an item closes the menu, then runs the
command, so a command that moves the focus (Find in files) keeps it.

Screen readers: an item with a submenu is a menu item with "has popup menu" and an expanded state; the open submenu is a menu
inside it; shortcuts are the keyboard shortcut property of the items.

### Tabs

The strip has the `tabs` colour; the open tab has the `tab_active` colour, the colour of the editor under it, so the tab
joins the editor. No line under the strip, no accent line, no frame. The open tab has the ink, the others the muted ink. The
close button shows on the open tab and on the tab under the pointer (on every tab on a touch screen); a tab with unsaved
changes shows a dot in its place until the pointer is over it.

## Fonts

`assets/fonts` holds IBM Plex Sans and Mono (SIL OFL 1.1), Major Mono Display (SIL OFL 1.1, the wordmark) and Phosphor Thin
(MIT, icons). The desktop and Android builds bundle all of them and register them at start, so the look does not depend on
what is installed; the web build loads the Plex files as separate downloads. The licence texts are in the folder and go into
`licenses/` of every release archive.

## Checking the look on Windows

`scripts/windows-vm-look.sh` builds `taco.exe`, starts it in the Windows VM at 100% and 125% display scaling in a chosen
theme and takes a screenshot of each (see `scripts/windows-vm/README.md` for the VM). The display of that VM is 1280 x 800 and
Windows allows 125% at most at that size; 150% comes from `apps/taco/examples/screenshot.rs`, which renders the same view
offscreen at any scale.
