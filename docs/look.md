# Look: themes and measures

The look of Taco follows Phenome Volumetric, which draws its shell with `@object/kit-editor`. The numbers and rules below are
the ones that kit uses. They are written down here and implemented in `taco-ui` and `taco-app`; no CSS or React code is
copied. The source of each number is the kit's `structure.css` and the token sheets of `@object/themes`.

## Themes

Eight themes, in the order of the theme list: Light, Dark, Ember, Tidewater, Contrast Night, Dune, Parchment, Contrast Day.
Dark is the default. The setting is `theme = "<id>"` in `machine.toml`, `group.toml` or the project settings, with the ids
`light`, `dark`, `ember`, `tidewater`, `contrast-night`, `dune`, `parchment`, `contrast-day`. The older values `dark` and
`high-contrast` still work; `high-contrast` means Contrast Night.

- Palette: `Theme: Choose theme` lists the eight themes with their base (dark or light) and marks the current one, followed by the themes of the person's own files (see "Your own themes").
- `Ctrl+Alt+H` (`Theme: Toggle high contrast`) switches to the matching contrast theme: Contrast Night for a dark base,
  Contrast Day for a light one. Pressed again it returns to the theme that was set before, or to Dark or Light when none
  is remembered.
- None of the values is written in Taco. They are the named app themes of `@object/themes` (`app-palettes.json`, 1.12.0), which the kit generates as `tokens::PALETTES` (object-kit-apps 0.4.0) and which Phenome Volumetric uses too; `crates/taco-ui/src/themes.rs` only lists them and applies Taco's rules. Light and Dark are the neutral paper of the kit (`#f0f0f0` and `#1e1e1e`)
  with the Phenome binding of the roles (navy cue, saffron action), on the Object page. The other six are the palettes of the kit.

### Roles

| Field of `Theme` | Role in the kit | Use |
|---|---|---|
| `canvas` | page (`--bg-base`) | the page behind the cards |
| `on_canvas` | `--text-main` | a line drawn on the page: the splitter line |
| `paper` | `--paper` | every card and the editor |
| `raised`, `raised_hover` | `--surface-section`, `-hover` | a section in a card, a hovered tab |
| `hover`, `selection` | `--paper-fill-hover`, `-selected` | hovered rows and controls, selected rows, the chosen option of a segmented control, selected text, the current line |
| `control` | `--paper-card-hover` | the fill of a button that is not the primary one |
| `line`, `line_strong` | `--paper-line`, `--paper-line-focus` | frames of cards and separators; frames of inputs and menus |
| `text`, `text_muted`, `disabled` | ink, muted ink, disabled ink | text |
| `cue` | `--paper-cue` | the fill of a button that is on (a panel in the rail, "Aa", Wrap, a filter, a template); numbers, keywords and types in code |
| `note` | `--paper-orange` | warnings and problems; strings in code |
| `tabs`, `tab_active` | `--paper-tabs`, `--paper-tab-active` | the tab strip and the open tab |
| `accent`, `accent_hover`, `accent_active`, `on_accent` | action colours | the primary button |
| `focus` | ink | the focus outline |

## Your own themes

A theme is one JSON file in the `themes` folder next to `machine.toml` (`%APPDATA%\Taco\themes` on Windows, `~/.config/taco/themes` on Linux, the configuration folder of the app on Android; `TACO_CONFIG_DIR` moves the whole folder). The format is the palette format of `@object/themes`, described by `app-palettes.schema.json`:

```json
{
  "id": "night-owl",
  "name": "Night Owl",
  "base": "dark",
  "tokens": {
    "paper": "#101820",
    "text-dark": "#e6edf3",
    "color-accent": "#7fb4f0",
    "color-on-accent": "#101820"
  }
}
```

`id` (lowercase letters, digits and hyphens) and `base` (`light` or `dark`) are required, `name` and `highContrast` are not. `tokens` maps a role to `#rrggbb`; the roles are the custom properties of `@object/themes` without `--` (`paper`, `surface-section`, `paper-card-hover`, `paper-fill-selected`, `paper-line-focus`, `text-dark`, `paper-text-muted`, `text-main`, `bg-base`, `paper-cue`, `paper-orange`, `color-accent`, `color-accent-light`, `color-accent-active`, `color-on-accent` and the rest of the schema). A role left out is the one of Light or Dark by `base`.

The theme is listed in `Theme: Choose theme` after the built-in ones, and `theme = "night-owl"` in `machine.toml` selects it. The folder is looked at about once a second: an edit, a new file or a removed file is applied while Taco runs. A file that cannot be read (not JSON, no `id`, a `base` that is neither `light` nor `dark`, an id that belongs to a built-in theme or to another file) is left out, and one line in the status bar names the file and the reason; the count shows with the settings problems. A file whose colours miss the checks of the kit (text 4.5:1, frames 3:1, 7:1 with `highContrast`) is still shown, with one line that names the file, the first failed check and how many more there are. A typo in a file that is being edited keeps the last good theme on screen.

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
| Card | paper fill, 1 px frame in `line` (1 px lines keep one thickness at any scale: a line is rounded by its width, not by its two edges), square corners (the four outermost corners of the window's content are the one exception, see Window corners), no shadow; the content sits inside the frame, and the frame is painted after the content, so a body that fills the card (tab strip, text area, terminal, lists) cannot cover it |
| Top bar | 40 px card; the Taco mark (24 by 18 px, centred over the rail); menus (the open file is named by its tab, not here); the status line at the right; on Windows the window buttons at the right end |
| Rail | 42 px card, one 32 px icon button with a 20 px icon for each panel, 5 px from the edge of the card to a button, 4 px gap; a shown panel has the `cue` fill and its icon in the paper colour, without a frame, in every theme |
| Panel header | 32 px and a 1 px line under it: a 12 px icon, the title in mono 11 px semibold capitals, options (segmented control), counter in muted mono, a status slot, icon buttons; 8 px from the frame to the icon and to text, 4 px to an icon button at the right end, 8 px between parts |
| Text | 12 px sans on 16 px lines; 11 px mono for counters, status and key hints; code 12 px on 20 px lines |
| Controls | 24 px high; rows of trees and lists 24 px; a highlighted row stops 4 px inside the frame of the panel and its text 8 px inside the row, 8 px more on every level of a tree |
| Buttons | a fill or nothing, never a frame; the label in the regular weight; hover and pressed are shades of the fill; a button that is on has the `cue` fill and its label or icon in the paper colour; the focus outline stands 1 px outside a button with a fill. The same holds for badges, chips and key hints. Fields, cards and drop-downs (also the session and mode pickers of a chat) keep a fill and a frame, and so do the chips of the marks an agent makes, whose frame is the colour of the tone of the mark, or `line_strong` while the mark is off screen |
| Text in a panel | 8 px from the left and right frame; the messages of a chat 10 px; the title and the body of a dialog 16 px |
| Icons | Phosphor Thin: 16 px by default, 20 px in the rail, 12 px in small controls (the icon before a title, the tab close button) |
| Window buttons (Windows) | 46 x 38 px inside the top bar card; glyphs 10 px, from Segoe Fluent Icons where installed |
| Splitter | the 4 px gap itself |
| Touch | rows and controls 36 and 40 px, panel headers 40 px, the grab area of a splitter 10 px each side |

There is no bottom status bar. The caret position, the language, the indent and the count of unsaved files are in the
right end of the tab strip of the editor; what happens (a task finished, a session changed, an agent asks, a problem in the
settings files) is the status line in the top bar, which is the polite live region for screen readers. The accessible
node "Status" still carries every value, as the bar did.

### Focus

The focus is a 1 px outline in the ink on the focused element: the button, the input, the current row of a tree or a list.
It shows after a key and not after a press of the pointer; a text field and the current row of a tree or a list show it
either way. The tab strip of an editor is
one stop for the focus and has the outline around the whole strip; the frame of the panel covers its sides, so a line above
and a line below show. The open tab in it is marked by its fill and the close button, with or without the focus (Ctrl+Tab
and Ctrl+Shift+Tab step through the tabs, Ctrl+W closes one). Inside a frame the outline sits 1 px further in, so both lines show. A panel
never gets a ring around it; the frame of every panel is the same 1 px line whether it has the focus or not.

Cursors: an open hand over the handle of a panel header (a closed hand while it is dragged), the resize arrows over a
splitter.

### Window corners

On Windows 11 the frameless window has rounded corners drawn by DWM (the window manager). The cards that touch the corners
of the window follow them: the radius of the window less 2 px, since the content lies 4 px inside the window. Only those
four corners are round, and every other corner of every card stays square (radius 0, as above): the top-left and top-right
corners of the top bar, the bottom-left corner of the rail, and the bottom-right corner of the card that sits in the bottom
right corner of the work area, whichever panel that is (a maximized panel fills it). The 1 px frame of the card follows the
curve, and the colour of the page is painted over what the curve leaves out of the corner, so a header or a text area that
squares the corner does not show there.

The radius comes from the window, as `corner_radius` in logical px of `WindowChrome`; `taco-ui` takes 2 px off it
(`WindowChrome::outer_radius`) and rounds nothing for 0. There is no call that returns the radius, so
`crates/taco-platform-winit/src/corner.rs` derives it the way DWM decides it:

| Window | Radius at 96 DPI |
|---|---|
| Windows 11 (build 22000 and later), `DWMWCP_DEFAULT` or `DWMWCP_ROUND` (read with `DwmGetWindowAttribute`) | 8 px |
| `DWMWCP_ROUNDSMALL` | 4 px |
| `DWMWCP_DONOTROUND` | 0 |
| Windows 10 (the attribute is unknown there and the call fails) | 0 |
| Maximized or fullscreen | 0 |
| A window with the system frame, Linux, macOS, the browser, Android | 0 |

The radius scales linearly with the DPI of the window (8, 12 and 16 px at 100, 150 and 200 percent), so in logical px it is
8 at every DPI; with a larger text size, which makes a logical px larger, it is fewer. It is read at every event and every frame
(a few microseconds), so maximizing, restoring or a new DPI is picked up at once. A snapped window is not rounded by Windows
either, but Windows does not say so and Taco does not detect it: it keeps the radius. The same holds where DWM does not
round at all although the preference says it may (the Windows 11 test VM, which has no GPU composition, draws a square
window around round content); the preference is all there is to read.

The renderer draws a rounded rectangle for the fill, the frame and the corner mask (`Scene::rounded_quad`,
`rounded_border`, `corner_mask`; `Element::rounded`): a signed distance to the shape in the fragment shader, a radius per
corner, antialiased over one pixel; the frame is as thick as a square one (one physical px for a 1 px line at any scale) and
the rectangle is snapped the same way. A shape without a radius is a plain quad on the quad pipeline and costs nothing more.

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

The menu bar is `widgets::menu_bar` of the kit, with titles as tall as the room inside the top bar (38 px). While a menu
is open, another title opens its menu at once for a mouse moved onto it, a finger slid onto it and a tap on it; with every
menu closed, the pointer over a title opens nothing. Left and Right in a menu go to the neighbouring menu. Escape closes
it and leaves the focus on its title, as desktop menu bars do, so a second Escape or Tab moves on from there; a chosen
item or a press outside gives the focus back to where it was before the menu opened. The kit does both; Taco keeps no
focus of its own for the bar. For screen readers and automation the bar is a
MenuBar "Menu bar" and each title a MenuItem with a popup (it was a Button before).

The menu bar has File, View, Go and Settings. An item shows the name of the action without the category: the command "View: Toggle
side bar" is "Toggle side bar" in the View menu. A command of another category goes into a submenu named after the category,
made at the first command of that category: View > Theme > Toggle high contrast. The Settings menu has Open project settings, Open machine settings, Open group settings, a separator and Reload settings files; File has no settings items.
A command without a category ("Go to file...") is a plain item.

The View menu is kept short, five items: Panels (a submenu with a check box for every panel and its key), Editor (a submenu:
Split right, Split down, Focus next, Focus previous, Move file to next panel, Close panel; inside it the word "editor" is
left out of the labels), Theme, then Find in files and Reset layout as plain items (a category with one command in this
menu is an item, not a submenu of one). The command palette keeps the whole title, "Search: Find in files", as VS Code does.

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

### Panels and the dock

The window is a set of panels in a split tree, as in Phenome Volumetric: Explorer, Editor, Terminal, Problems, Tasks, Test
explorer, Agents, Group, Source control and References. Each is a card with a 32 px header. The Terminal, Problems, Tasks, Tests,
Agents, Group, Source control and References panels are separate cards, not views of one bottom panel: two of them can be open next
to each other, and each keeps its own place and size. The price is one more button in the rail for each. At the start
the Explorer is a column at the left, the Editor sits above a row that holds the other eight (hidden), and only the Explorer
and the Editor are shown. There are no tabs between panels and no floating windows.

**Showing and hiding.** The rail has one 32 px button for every panel; it is on (the `cue` fill, the icon in the paper colour) while the
panel is shown, and a press shows or hides it. The buttons of the Test explorer and the Agents say what they hold in their labels ("Test explorer, 1 failed", "Agents, 2 to answer"), and the Group says how many devices answer ("Group, 2 of 3 online"), shown or not. View > Panels lists the same panels with a check mark in front of the shown
ones, and the keys of the commands (Ctrl+B Explorer, Ctrl+J Terminal, Ctrl+Shift+M Problems, Ctrl+Shift+B Tasks,
Ctrl+Alt+T Test explorer, Ctrl+Shift+A Agents, Ctrl+Alt+G Group) toggle them. A hidden panel keeps its place in the tree and its weight, and
what it holds (the terminal, the lists, the open files) lives on in the application, so showing it again gives it back as it
was. Opening a panel moves the focus into it; F6 and Shift+F6 go to the next and previous shown panel in layout order.
When every panel is hidden the work area says so.

**Layout.** The tree has panel nodes and split nodes (row or column); every child has a weight and the children of a split share
its room in proportion. Hiding a panel keeps its weight; a split with one shown child gives way to the child. Moving or
hiding a panel gives its room to its neighbour, so the others keep their size, and a split inside a split of the same
direction is merged into it. The model is `src/dock.rs` of object-kit-apps, tested without a window.

**Moving.** A press on the header that is not on a control (the icon, the title, the free space and the counter are the handle; the
options and the buttons are not) and that moves 4 px starts a drag. A 220 x 120 px card with the panel's icon and title follows the
pointer, with grey lines for a body. Drop dots show the targets: 10 px squares in the muted ink, at the middle of the four 24 px
bands along the edges of the work area, and, over a panel, at the middle of its four zones (the outer 30% on each side; the
middle of a panel is no target). The dot of the target under the pointer is 20 px, in the `cue` colour with a 1 px ink frame:
size, colour and frame, so it does not depend on colour. A rectangle in the cue colour (a 1 px frame and a 14% fill) shows
where the panel will go: for an edge a slice of 22% of the work area, at most 360 px, and for a panel half of it. A drop on an edge
makes a new column or row of a quarter of the weights of the others; a drop on a zone puts the panel beside the other and
gives it half of the other's room. Escape cancels the drag, and so does a release outside every target. Moving a panel shows it.

**Several editors.** The Editor panel can exist more than once. "View: Split editor right" (Ctrl+\) and "View: Split editor down"
make a new panel `editor-2` (then `editor-3` up to `editor-6`; the title says "Editor 2") beside the one the keys act on, with half
of its room, and open its file in it. Each editor panel is an ordinary card of the dock: it has its own 32 px header, tab strip
and text area, and is moved, docked on an edge, resized and maximized like the others; there is no second split tree. The
file is one buffer: the text, the undo history and the marks are shared, so an edit shows in both panels, and each panel has
its own carets and scroll. A file that is open in two panels closes in one without asking while the other keeps it.
The active editor is the panel that had the focus last. Its tab strip looks as a single editor's does. The open tab of
the other strips has the muted ink and a muted close button, one step down in luminance, and only the active editor shows
the caret position in its strip; nothing depends on colour. Files opened from the explorer, a search, the references or a go to
definition open in the active editor. Ctrl+1, Ctrl+2 and Ctrl+3 focus the editor with that number, "Focus next editor" and
"Focus previous editor" go in layout order, "Move editor to next panel" moves the open tab to the next editor in layout order,
and "Close editor panel" (also "Close panel" in the "..." menu of an extra editor) removes the panel; its files move to the
editor before it, none is closed. Closing the last tab of an extra editor removes its panel; the first editor stays, empty
if need be. The rail has one Editor button for all of them: it hides every editor panel, or shows them all again. On a
work area narrower than 720 px, "Split editor right" stacks the new editor below instead. Dragging a tab out to an edge is
not implemented; "Move editor to next panel" and dragging the panel's header do the same job. Each editor panel is a region
labelled with its title ("Editor 2"), and its tab list is labelled "Open files in Editor 2".

**Editors in the layout and the session.** `layout.json` keeps the panels `editor-2`... in the tree like any panel, so the
split survives a restart; a layout without them (every older file) is one editor. The session keeps which tabs are in which
editor panel, the open tab of each, where a split panel was made (beside which panel, on which side) and the active editor,
so a split follows the session to another device and is made there beside the panel it was split from, if that device's
layout lacks it. A session from before editor panels has no such list and comes back as one editor with all its tabs. The
carets of a file in the session are a single entry; every panel that shows the file starts there.

**The "..." menu** at the right of every header has Maximize panel (Restore panel) and Hide panel (Close panel in an extra editor); the menu of an editor panel starts with
Split right and Split down, which split that panel as the View commands split the active one. There are no "move to an edge"
items: a panel is moved by dragging its header (above). The button announces a menu and its expanded state. **Maximize:** a double press on the header or the menu item
gives the panel the whole work area; Escape or a second double press restores. The other panels are not built meanwhile (they
are not sized to 0 and resized: their state is in the application and they come back at their old size), the splitters
are gone, and the layout file does not know about it. The status line says "Explorer maximized" and "Explorer restored".

**Weights fill the area.** The shown children of a row or column always share its whole width or height in proportion to their
weights, whatever the weights add up to (hidden panels keep their weights, so the shown ones may add up to far less than the
split had, and a stored layout may hold small numbers). The dock scales the weights of the shown children so that they add up
to their count before it hands them to the layout, since a flex container given weights that add up to less than 1 only
distributes that fraction of its free room.

**Splitters** are the 4 px gap between two cards (see above). Dragging keeps both neighbours at 160 px across and 96 px down at
least, or half of what they share when that is less. Arrow keys move 8 px, with Shift 32 px, Home and End to the limits (each side
keeps its minimum); the role is separator with the size of the first neighbour as its value.

**Where it is kept.** The layout of a device is `layout.json` next to `machine.toml` (the configuration folder), written
when the layout has changed and nothing is being dragged, at most once a second. It is state and not a setting: it changes at every
drag, it is a tree of weights that nobody edits, and `machine.toml` is hand-written and rewritten by the settings
commands and reloaded when it changes. It is per device because the screens differ. A host without a machine file (the browser)
keeps nothing. A file that is not a layout, or has another version, gives the defaults. A file written by another version of Taco
is fitted panel by panel: a panel it no longer has is removed (its room goes to its neighbour); a panel it lacks is put back next to
the panel that is its neighbour in the defaults and is shown if the defaults show it; every other panel keeps its place, weight
and state. "View: Reset layout" puts the defaults back at once. The session snapshot (hand-over to another device) carries only which
panels are open.

### Phone layout

A window whose short side is under 600 logical px (the split Android makes between phones and tablets) is a phone and has a
different layout; tablets and desktops keep the dock. The rule looks at the window and not at the platform: a phone turned
sideways (915 x 412) and a desktop window dragged narrow are phones too, a tablet in either orientation is not. The height it uses is the
greatest the window has had at its present width, so the soft keyboard, which halves the height of a tablet, does not turn it into a
phone. The dock and its layout file are not touched: when the window grows again the panels are where they were.

The top bar is 40 px with, from the left, a burger button (three thin lines, label "Menu"), a button with the icon and the name of the
panel on the screen (label "Panel: Explorer", a caret after the name) and the status line. The Taco mark, the rail and the four menu titles are not
shown. The burger opens a list of File, View, Go and Settings, and a choice opens that menu, the same one the titles of the desktop open,
under the burger (Left and Right still go to the neighbour menu). The panel button opens a menu of every panel in the order of the rail
(Explorer, Editor, Source control, Terminal, Problems, Tasks, Test explorer, References, Agents, Group), with the notes of the rail in the
labels and a check mark on the one on the screen; the editors made by splitting follow the Editor in it.

One panel fills the window under the bar, as a card with the header of the panel. The Editor panel is the editor with its tabs and the open file, and opening a file (the tree, the
palette, a search hit) shows it. Escape in a panel goes back to the file, and F6 goes to the next panel and round the end. A panel that reads a list when it is
shown (Tasks, Tests, Group, Agents, Source control) does so when it comes to the screen. On a touch screen going to a panel does not move the focus into the text area or the
terminal, which would raise the soft keyboard on the way past; the other panels get the focus as on the desktop.

**Swipe.** A swipe of a finger to the left shows the next panel and to the right the previous one; at the first and the last panel it stops. It
is a sideways move of 48 px that is at least twice as long as its vertical part. It starts in a strip 28 px wide along either edge of the panel, or on the status line of the
top bar. A touch anywhere else belongs to the panel: the text area has its selection and scrolling, the lists their scrolling, the terminal its
own gestures, so none of them can be taken for a swipe. The price is that a tap or a drag in the 28 px strips does not reach the panel (the strips hold the scroll bar and the margin of the text, not the content). The strips
are no part of the accessibility tree; the panel button is the way to change panel without the gesture. Where Android's gesture navigation takes a swipe that starts at
the very edge of the screen for "back", that swipe never arrives; one that starts a few px inside does.

Checked by `crates/taco-app/tests/phone.rs` (the layout, one panel, the panel list, the swipe from either strip and its limits, the
burger's menus against the desktop's, the rule for the window) and the unit tests of `phone.rs`. Not checked on a phone: there was none; the swipe is tested as touches on the strips and the screenshots are
rendered offscreen.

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
