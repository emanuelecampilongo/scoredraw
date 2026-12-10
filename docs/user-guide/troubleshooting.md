# Settings and troubleshooting

[← User guide](README.md)

## Settings at a glance

Open **Edit → Settings**. Select **Save** after changing the options.

| Setting | What it controls |
| --- | --- |
| **Language** | Follow Windows with **Automatic**, or choose **Italiano** or **English**. |
| **On startup** | **Show the Home screen** is the default when you start the app normally. **Resume the previous session** lets ScoreDraw restore one if available. Opening a PDF from File Explorer is a separate startup path. |
| **Session on exit** | Choose **Ask every time**, **Keep session**, or **Don't keep the session**. Set it back to **Ask every time** to restore the prompt. This does not change the separate prompt for unsaved PDF edits. |
| **Edge tap** | Turn edge-tap page navigation on or off. |
| **Open from Recent PDFs** | Choose **First page** or **Last page read** for documents opened from the recent list. This does not reset a resumed session. |
| **Set as default PDF app** | Invokes Windows to manage the PDF association. Windows may require you to select ScoreDraw yourself. |
| **Create desktop shortcut** | Adds a ScoreDraw shortcut for quick access. |

## Diagnose the problem

> [!TIP]
> Before important changes, work on a copy of the score. That makes it easier to tell whether a problem belongs to the file, the input device, or the app.

**My pen moves the page instead of writing.** Check the active tool. Use **Pen**, not **Browse**. Conversely, choose **Browse** to move around a magnified score without making marks.

**I don't see my marks in another PDF reader.** First check that you opened the same file you saved, not the original after **Save as**. **Keep session** does not write annotations into the PDF. If the reader still does not display saved marks, use **Make permanent → Create a copy** and verify that copy.

**My bookmarks are missing on another computer.** Save the bookmarks with **File → Save** or create a copy using **Save as** before moving the file. Unsaved bookmarks are local drafts, just like unsaved markings.

**A recent PDF or setlist score no longer opens.** Check that the PDF still exists where ScoreDraw expects it and that its drive is connected. Re-add the PDF at its new location if necessary. If ScoreDraw still has a missing PDF open and offers a recovered copy when closing, save it before discarding anything.

**I cannot save over the original.** Check that the folder is writable and the file is not locked. Try **Save as** to a different writable folder, verify the copy, and only then discard unsaved work from the source tab.

**The tuner shows no usable pitch.** Check your Windows microphone input and desktop app microphone permissions. Use a single sustained note in a quiet space, rather than a chord or a recording with other instruments.

## Report a problem

Open this guide from the app with **? → User manual**. Use **? → About** to copy the ScoreDraw version and **? → Feedback** for the contact address. Include the Windows version, whether you used a mouse, touch or pen, the steps to reproduce the issue, and what you expected. For a slow interaction, mention the starting zoom and the sequence, for example: pen stroke → pan → zoom → page turn. Share a small example PDF only if you are allowed to share it.
