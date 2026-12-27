# Interface design system

## Typography

Use Segoe UI consistently, including both the GDI fallback and the DirectWrite renderer. Use text roles rather than inferring weight from the size or whether an item is selected.

| Role | Style | Examples |
| --- | --- | --- |
| Body and controls | Regular (400) | Buttons, menus, tabs, document titles in lists, fields, status messages |
| Headings | Medium (500) | Panel and dialog headings, section labels |
| Main product title | Semibold (600) | ScoreDraw on Home |
| Short explanatory note | Regular italic (400) | Optional hints and brief help, never commands |

Use size, spacing and contrast for hierarchy. Selected items remain in Regular; use a subtle accent tint and a visible selection marker instead of relying on weight alone.

## Buttons and selections

- Use a filled accent-green button for the main affirmative action in a context, such as Open PDF, Save, or Apply and save. No more than one per independent group or dialog.
- Use dark neutral buttons for tools, ordinary commands, alternatives, discard and cancel. A destructive-only confirmation can have no green primary button.
- Visibly distinguish disabled controls, without hover activation. Selection and pressed states use a subtle accent tint, check, border or rail rather than a full primary fill. Keep the existing tool-specific radial icon colors separate from action priority.
- In secondary windows, group affirmative and alternative actions at the left; place Cancel at the right. Group controls compactly with consistent spacing. The safe keyboard default is independent from color or alignment.

## Toasts

Every normal toast lasts 3 seconds, including the 180 ms fade-in, 2560 ms hold and 260 ms fade-out. A replacement may interrupt the previous toast. Keep essential information and decisions in persistent UI or dialogs, not in fleeting notifications.
