# Save, share, and recover

[← User guide](README.md)

**Goal:** keep a working score you can edit, send a readable copy to a colleague, and know exactly where ScoreDraw keeps changes that are not in the file yet.

<img src="images/save-workflow.svg" width="600" alt="Diagram: Save writes editable marks into the current PDF; Keep session remembers the workspace; Make permanent can create a new PDF with marks in the page content.">

## At a glance

| Action | The original PDF | Where the changes go |
| --- | --- | --- |
| **File → Save** (**Ctrl+S**) | Updated | Editable ScoreDraw annotations and native PDF bookmarks go into the current file. |
| **File → Save as** (**Ctrl+Shift+S**) | Unchanged | An editable copy gets the current annotations and bookmarks. Open that copy to work on it. The original tab's unsaved changes are not cleared. |
| **Keep session** on app close | Unchanged by this choice | ScoreDraw remembers the open scores, reading positions and setlists on this device. It does not keep edits you chose to discard. |
| **Edit → Annotations → Make permanent** | Your choice | A new copy or the original gets the marks as page content, plus PDF bookmarks. The permanent marks can no longer be edited separately. |

> [!IMPORTANT]
> If you're moving a file to another computer, first save changes into a PDF. Copying an unchanged PDF won't carry the draft, even if ScoreDraw can recover a local draft after an interruption.

## Example: send your pianist a readable rehearsal copy

Imagine you marked a breath and highlighted your entrance in Act I. You want your pianist to see them, but you still want to change the marks in your own copy next week.

1. Choose **File → Save** if you want to commit the latest marks to your working PDF in editable form.
2. Open **Edit → Annotations → Make permanent** and choose **Create a copy**. This applies to every page in the current PDF, not just the page on screen.
3. Pick a clearly different name, for example *Barbiere - pianist rehearsal copy.pdf*. Open it in the reader you plan to use for sharing and locate your mark. Check the bookmarks there too, if the reader provides a PDF outline.
4. Send that copy. Keep editing the working PDF, not the permanent one.

**What you should see:** both files show the same cues, but in the permanent copy the marks are page content. Bookmarks still provide page destinations. If you only need an editable duplicate, **Save as** is the better choice.

> [!WARNING]
> **Overwrite original** cannot be undone. It is not the same as a normal save. Create a separate copy when you may want to revise individual marks later.

## Close a file or the app without losing work

A changed PDF tab shows an unsaved marker. This can mean annotations, bookmarks, or both. The save prompt lists the affected PDFs.

1. **Decide what to do with PDF edits.** Choose **Save all** when quitting the app (or **Save** when closing a single changed PDF) to write changes into the files, **Don't save** or **Discard** to discard those changes, or **Cancel** to return to the workspace. If there are no unsaved changes, this step is skipped.
2. **When closing the app with open tabs, decide whether to keep the session.** **Keep session** remembers your open tabs, reading positions and open setlists on this device. **Don't keep** closes without storing the current workspace and leaves any separately stored session intact. **Cancel** returns to the workspace without carrying out either decision.

**Remember my choice** applies only to the session prompt, never to PDF edits. To see the prompt again, open **Edit → Settings → Session on exit** and select **Ask every time**.

**Closing a single tab** only asks about unsaved edits in that tab; it does not ask whether to remember the session. Middle-clicking a tab or choosing **Close tab** from its right-click menu follows the same rule. Dragging the tab to the bin follows the same rules as **File → Close tab**.

If a PDF goes missing while open and ScoreDraw offers to save a recovered copy to a new location, save it before discarding anything.

If closing several PDFs stops partway through saving, the report lists the originals already updated and any copies created. The tabs remain open; only successfully completed original saves clear their corresponding drafts. Unsaved or unreadable drafts are retained so that you can resolve the error and retry. ScoreDraw also waits for pending page-draft writes before updating an original PDF.

If ScoreDraw reports **Damaged draft. Open page ... to recover the annotations, then try again.**, leave the affected PDF open and visit the indicated page. Check the recovered annotations before trying **Save** or **Save all** again. The recovery may be an earlier version of the draft; do not discard it without checking what was recovered.

## If another app changes the same PDF

If ScoreDraw reports **The PDF has changed. Reopen it before continuing.**, the file it opened no longer matches the current file on disk. ScoreDraw blocks the write rather than overwriting the newer file. Leave the tab open and make a backup of the current file before deciding which version to use. Check what is saved in each version before you close, reload or discard anything. Reopen the current PDF before making further changes to it; do not assume an older draft can be applied to a newer file.

## Recover after an interruption

1. If ScoreDraw finds recoverable work on launch, choose **Resume session**. Choosing **Not now** takes you to Home; **Resume session** lets you come back later.
2. Check both the tabs and the annotations or bookmarks you expected. Then use **File → Save** for the files that should carry those changes.
3. If the file has been moved, replaced, or edited externally since you made the draft, do not assume that the draft will match the current PDF. Save to a PDF before moving or replacing files, and keep the original around while you verify the new copy.

**Check once before rehearsal:** add a mark to a test copy, close the app with **Save all** and **Keep session**, and reopen it from Home. Check that the open score and reading position return. Then open the same PDF independently to confirm the mark travels with the file.

Next: [Settings and troubleshooting](troubleshooting.md)
