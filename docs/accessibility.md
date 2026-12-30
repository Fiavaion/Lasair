# Accessibility

Lasair works at any interface size, in a dark or a light theme, with colour-blind-safe wire
colours, and the Patch canvas and the output mapping editor can be used without a mouse (what
still needs one is listed under [Still needs a mouse](#still-needs-a-mouse)). View >
Accessibility shows the scale, the wire legend and the keys below. The same keys work on Windows
and macOS (Ctrl on Windows and Linux is Cmd on macOS).

## Interface scale

Ctrl/Cmd `+` (or `=`) makes everything larger, Ctrl/Cmd `-` smaller, Ctrl/Cmd `0` returns to
100% (20% to 500%). View > Accessibility has the same as buttons. The scale is kept for your user
account, for every project, in `ui.toml` in the app's settings folder:

| OS | Folder |
|---|---|
| Windows | `%APPDATA%\Lasair` |
| macOS | `~/Library/Application Support/Lasair` |
| Linux | `$XDG_CONFIG_HOME/lasair` (or `~/.config/lasair`) |

`lasair-app --smoke` ignores the file and never writes it.

## Keyboard

| Keys | What they do |
|---|---|
| Tab / Shift+Tab | Move keyboard focus to the next / previous control |
| F6 / Shift+F6 | Move focus to the next / previous panel's tab bar (then Tab walks into the panel) |
| Arrows (in a panel) | Move focus between nearby controls |
| Enter or Space | Press the focused button or tab |
| Ctrl/Cmd `+` / `-` / `0` | Interface larger / smaller / 100% |
| Ctrl/Cmd+Z, Ctrl/Cmd+Shift+Z (or Ctrl/Cmd+Y) | Undo, redo |
| Ctrl/Cmd+N, O, S, Shift+S | New, open, save, save as |

### Patch canvas

Tab to the canvas: a ring shows it has focus and a line at the top lists the keys. Nodes and
sockets are not tab stops, so Tab leaves the canvas in one press.

| Keys | What they do |
|---|---|
| Arrows | Select the nearest node or comment that way (within 45° first; a comment counts from the middle of its title bar). With nothing selected, start from the centre |
| Shift+arrows | Move the selected nodes 20 units (Shift+Ctrl/Cmd+arrows: 100); on a selected comment, move it with the nodes inside it. Each press is one undo step |
| W | Start a wire from the selected node's first output; W again picks the next output |
| then arrows | Choose the node to wire to (it is outlined, the wire is previewed) |
| then I | Cycle the target's inputs (inputs of the wire's type first, free ones before connected ones) |
| then Enter | Connect; the target becomes the selection, so W, arrows, Enter chain a patch |
| then Esc | Cancel the wire |
| D | Show the selected node's first wire (inputs first, in the operator's order, then outputs); D again shows the next |
| then Delete, Backspace or Enter | Disconnect the wire shown (one undo step, as right-clicking the input) |
| then Esc | Cancel |
| Enter (on a comment) | Edit its text (the first line is the title); Ctrl/Cmd+Enter keeps it, Esc cancels, Tab reaches OK and Cancel; focus returns to the canvas |
| Enter (on a Pack node) | Go inside the Pack, as double-clicking it does; the bar at the top says where you are |
| U (inside a Pack) | Go back up one level, as Leave does |
| N | Add an operator at the centre (type to search, Enter adds, Esc closes); focus returns to the canvas |
| Delete / Backspace | Delete the selection (nodes, or the selected comment) |
| Ctrl/Cmd+A, Ctrl/Cmd+D | Select all, duplicate |
| Ctrl/Cmd+C, X, V | Copy, cut, paste |
| C | Put the selection in a comment box |
| F | Frame the whole patch |
| Esc (no wire) | Leave the canvas |

The parameter panel is ordinary controls: Tab to a field and type, or use the arrows on a focused
slider.

### Output mapping editor

In the Outputs tab, Tab to the preview: a ring shows it has focus and a line at its foot names
the point.

| Keys | What they do |
|---|---|
| Space / Shift+Space | Select the next / previous point of the selected slice: its warp points, or its mask points with Edit mask on |
| Arrows | Move the point 1% of the output (with Shift: 0.1%). Presses less than 0.6 s apart are one undo step, as one drag is |

### Still needs a mouse

- Resizing a comment box (drag its corner).
- Adding and removing mask points (click, right-click); moving them works with the keys above.
- Box selection (Ctrl/Cmd+A selects everything, the arrows one node at a time).
- Binding a parameter by dropping a SIG output on it.
- The overview in the canvas corner (F frames the whole patch instead).

## Scrolling and zooming the canvas

| Input | What it does |
|---|---|
| Two-finger scroll on a trackpad | Pan |
| Pinch | Zoom about the pointer |
| Mouse wheel | Zoom about the pointer |
| Shift + mouse wheel, or a sideways wheel tilt | Pan sideways |
| Ctrl/Cmd + scroll (wheel or trackpad) | Zoom about the pointer |
| Drag the background (left or middle button) | Pan |

macOS tells a trackpad from a wheel. Windows reports a precision touchpad's two-finger scroll as
wheel steps, so on Windows a touchpad scroll zooms like a wheel, and its pinch arrives as Ctrl +
wheel and zooms. Turn on **Mouse wheel pans the canvas** in File, Settings to make that scroll pan
instead (Ctrl + scroll and the pinch still zoom). Linux trackpads that report pixel deltas pan.

## Screen readers

The Patch canvas reports itself to screen readers (through AccessKit: Narrator and NVDA on
Windows, VoiceOver on macOS) as a list box, "Patch, *n* nodes". Each node on screen is an option
in it, read as its name, operator, wires in and out, then any error, capability warning and
status, for example "blur1, Blur, 0 wires in, 1 wire out. Error: …"; each comment is read as
"Comment: " and its title. The selected node or comment is marked selected and is the list's
active item, so moving with the arrows is announced. Nodes scrolled off the canvas are not in the
list; selecting one with the arrows brings it on screen. The output preview is read as "Output
preview" with its keys. Nothing is built for screen readers while none is running.

The Panel in its own window (**View > Panel Window**) is not read: only the editor's window is.
Use the same Panel in the Viewer or in perform mode with a screen reader.

## Errors

A node in error has a red outline and a "!" mark on its header (at far zoom, at its corner), so
the error does not rely on colour. Hovering the node shows "Error: " and the message, and screen
readers read it. A node whose operator runs in a reduced form on this machine already carries a
"! *flag*" badge above it.

## Light and dark

The canvas, nodes, comments, the output editor's handles and the coloured text of the other views
follow the interface's dark or light mode, from one set of named colours
(`crates/lsr-app/src/theme.rs`). Every text colour there is tested against the fill it is drawn on
for at least 4.5:1 contrast in both sets, and so are the plain and the grey help text of the panels
and windows. Text of controls that are switched off is fainter. The light set has not yet been
checked by eye.

## What is met, and what is not known

Lasair is made with the Web Content Accessibility Guidelines (WCAG) 2.2, level AA, as its measure,
as far as they apply to a desktop program. This is the project's own account: nobody outside it has
audited Lasair, and no one who works with a screen reader every day has tried it.

| | State |
|---|---|
| Text contrast of 4.5:1, marks and wires of 3:1 | Met, tested on every change |
| Not by colour alone (wires, errors, badges) | Met |
| Larger text and controls, to 500% | Met; a very large scale needs a large window |
| Everything by keyboard | Mostly: [Still needs a mouse](#still-needs-a-mouse) lists the rest |
| Focus that can be seen | Met |
| Screen readers | Partly: the canvas, controls and output preview are read; the Stage grid, the Timeline and the Panel in its own window have not been checked with one |
| No flashing by itself | Lasair's own interface does not flash. What you make can: test a strobe with care, and warn your audience |
| Less motion | The interface has no moving decoration. It does not read the system's Reduce Motion setting |

If something stops you, please open an issue on the project's page and say what you use
(screen reader, switch, scale).

## Wire colours

Wires are coloured by type with six colours of the Okabe–Ito palette, chosen as the six that stay
furthest apart under simulated protanopia, deuteranopia and tritanopia. Colour is never the only
cue: each type has its own socket shape, socket tooltips name the type, and View > Accessibility >
"Label every wire with its type" draws the type on every wire.

| Type | Colour | Socket | Label |
|---|---|---|---|
| Image | sky blue `#56B4E9` | circle | IMG |
| Signal (channels) | yellow `#F0E442` | square | SIG |
| Geometry | blue `#0072B2` | triangle | GEO |
| Data | orange `#E69F00` | diamond | DAT |
| Material | vermillion `#D55E00` | hexagon | MAT |
| Composition | grey `#BBBBBB` | ring | CMP |

The colours are the same in the light theme, where each wire and socket also gets a dark casing
so it stands out from the light canvas.

`crates/lsr-app/src/wires.rs` tests the palette: with the Machado, Oliveira & Fernandes (2009)
simulation at full severity, every pair stays at least 15 ΔE\*ab apart in normal vision and under
each dichromacy (the closest pair is yellow and orange under deuteranopia, 17).
`crates/lsr-app/src/theme.rs` tests that every wire (or, in the light theme, its casing) has at
least 3:1 contrast against the canvas and that labels have at least 4.5:1 on their wire.
Feedback inputs keep their extra ring, and channel bindings and feedback wires stay dashed.
