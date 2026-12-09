# Save, share, and recover

[← User guide](README.md)

**Goal:** keep a working score you can edit, send a readable copy to a colleague, and know exactly where ScoreDraw keeps changes that are not in the file yet.

<img src="images/save-workflow.svg" width="600" alt="Diagram: Save writes editable marks into the current PDF; Remember session keeps a local draft; Make permanent can create a new PDF with marks in the page content.">

## At a glance

| Action | The original PDF | Where the changes go |
| --- | --- | --- |
| **File → Save** (**Ctrl+S**) | Updated | Editable ScoreDraw annotations and native PDF bookmarks go into the current file. |
| **File → Save as** (**Ctrl+Shift+S**) | Unchanged | An editable copy gets the current annotations and bookmarks. Open that copy to work on it. The original tab's unsaved changes are not cleared. |
| **Remember session** on app close | Unchanged | ScoreDraw keeps its session and drafts on this device. Resume with the matching PDFs to continue. |
| **Edit → Annotations → Make permanent** | Your choice | A new copy or the original gets the marks as page content, plus PDF bookmarks. The permanent marks can no longer be edited separately. |

> [!IMPORTANT]
> If you're moving a file to another computer, first save changes into a PDF. Copying an unchanged PDF won't carry the draft, even if you see that draft when you resume ScoreDraw on your own PC.

## Example: send your pianist a readable rehearsal copy

Imagine you marked a breath and highlighted your entrance in Act I. You want your pianist to see them, but you still want to change the marks in your own copy next week.

1. Choose **File → Save** if you want to commit the latest marks to your working PDF in editable form.
2. Open **Edit → Annotations → Make permanent** and choose **Create a copy**. This applies to every page in the current PDF, not just the page on screen.
3. Pick a clearly different name, for example *Barbiere - pianist rehearsal copy.pdf*. Open it in the reader you plan to use for sharing and locate your mark. Check the bookmarks there too, if the reader provides a PDF outline.
4. Send that copy. Keep editing the working PDF, not the permanent one.

**What you should see:** both files show the same cues, but in the permanent copy the marks are page content. Bookmarks still provide page destinations. If you only need an editable duplicate, **Save as** is the better choice.

> [!WARNING]
> **Overwrite original** cannot be undone. It is not the same as a normal save. Create a separate copy when you may want to revise individual marks later.

## Close a file without losing work

A changed PDF tab shows an unsaved marker. This can mean annotations, bookmarks, or both. The confirmation lists the affected PDFs.

- **Close one tab:** save, discard or cancel. There is no **Remember session** choice for closing just one tab. Closing it through the bin has the same rules as **File → Close tab**.
- **Close the app:** **Save all** writes changes into the listed PDFs. **Don't save** discards unfinished changes. **Remember session** keeps them locally for later. **Cancel** returns to the workspace.
- **A PDF goes missing while open:** if ScoreDraw offers to save a recovered copy to a new location, save it before discarding anything.

## Recover after an interruption

1. If ScoreDraw finds recoverable work on launch, choose **Resume session**. Choosing **Not now** takes you to Home; **Resume previous session** lets you come back later.
2. Check both the tabs and the annotations or bookmarks you expected. Then use **File → Save** for the files that should carry those changes.
3. If the file has been moved, replaced, or edited externally since you made the draft, do not assume that the draft will match the current PDF. Save to a PDF before moving or replacing files, and keep the original around while you verify the new copy.

**Check once before rehearsal:** close your test copy with **Remember session**, reopen it from Home, and confirm the draft is visible. Then **Save** and open that PDF independently to confirm the marks travel with the file.

Next: [Settings and troubleshooting](troubleshooting.md)
